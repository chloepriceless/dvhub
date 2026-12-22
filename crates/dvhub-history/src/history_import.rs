//! `history-import.js` @84694cce – `createHistoryImportManager`: Import mitgegebener Proben, VRM-Import und
//! -Nachimport (Lücken/voll), automatischer Lücken-Nachimport beim Start, Nachfüllen fehlender Day-Ahead-Preise
//! (DVhub-Preis-API, dann Energy-Charts). Abrufe, Ablage, Uhr, Pausen und Protokoll kommen über [`ImportDeps`] –
//! in Tests Attrappen, im Betrieb `ctx.http`, `ctx.ports` und die Datenbank.

pub mod vrm;

use crate::jsv::{iso, jn, number, truthy};
use async_trait::async_trait;
use dvhub_core::Severity;
use dvhub_core::ports::VrmSiteResolver;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const VRM_HISTORY_TYPES: [&str; 3] = ["venus", "consumption", "kwh"];
pub const VRM_HISTORY_INTERVAL: &str = "15mins";
const VRM_SUPPORTED_INTERVALS: [&str; 4] = ["15mins", "hours", "2hours", "days"];
const VRM_HISTORY_SLOT_SECONDS: f64 = 900.0;
const VRM_BACKFILL_CHUNK_DAYS: f64 = 7.0;
const VRM_GAP_BACKFILL_LOOKBACK_DAYS: f64 = 7.0;
const VRM_GAP_BACKFILL_CHUNK_DAYS: f64 = 1.0;
const VRM_BACKFILL_EMPTY_WINDOW_LIMIT: f64 = 2.0;
const VRM_FULL_BACKFILL_MAX_LOOKBACK_DAYS: f64 = 365.0;
const VRM_BACKFILL_DELAY_MS: u64 = 500;
const VRM_BACKFILL_RETRY_ATTEMPTS: u32 = 3;
const VRM_BACKFILL_RETRY_DELAY_MS: u64 = 1000;
const VRM_STATS_TIMEOUT_MS: u64 = 60_000;
/// `VRM_AUTO_BACKFILL_RETRY_DELAYS_MS` (5/15/60 min).
pub const VRM_AUTO_BACKFILL_RETRY_DELAYS_MS: [u64; 3] = [5 * 60_000, 15 * 60_000, 60 * 60_000];
pub const VRM_COVERAGE_JOB_TYPES: [&str; 4] =
    ["vrm_history_import", "vrm_history_backfill", "vrm_history_full_backfill", "vrm_history_gap_backfill"];
pub const VRM_API_BASE: &str = "https://vrmapi.victronenergy.com";
pub const ENERGY_CHARTS_PRICE_API_BASE: &str = "https://api.energy-charts.info/price";
const PRICE_BUCKET_SECONDS: f64 = 900.0;
const PRICE_BACKFILL_FETCH_CHUNK_DAYS: usize = 30;
/// `listMissingPriceBuckets` – Vorgabe der Messreihen.
pub const MISSING_PRICE_SERIES: [&str; 5] = ["grid_import_w", "grid_export_w", "grid_total_w", "pv_total_w", "battery_power_w"];

/// Geworfener Fehler (JS `Error` mit `code`/`status`).
#[derive(Debug, Clone, PartialEq)]
pub struct ImportError {
    pub message: String,
    pub code: Option<String>,
    pub status: u16,
}

impl ImportError {
    pub fn msg(m: impl Into<String>) -> Self {
        Self { message: m.into(), code: None, status: 0 }
    }
    /// `isTransientVrmError(e)`.
    pub fn transient(&self) -> bool {
        self.code.as_deref() == Some("network") || self.status == 429 || self.status >= 500
    }
}

impl From<String> for ImportError {
    fn from(m: String) -> Self {
        Self::msg(m)
    }
}

type R<T> = Result<T, ImportError>;

/// Antwort eines Abrufs (Status + Körper als Text).
#[derive(Debug, Clone)]
pub struct FetchReply {
    pub status: u16,
    pub text: String,
}

/// Abbruch vor einer Antwort: `code` = `cause.code` (ECONNREFUSED …), `timeout` = AbortSignal, `message` = JS-Text.
#[derive(Debug, Clone, Default)]
pub struct FetchFailure {
    pub code: Option<String>,
    pub timeout: bool,
    pub message: String,
}

/// Abrufe des Imports. `checked` = Node `outboundFetch` (Ziel aus der Konfiguration, Namen beim Verbinden prüfen);
/// sonst `globalThis.fetch` an feste Adressen (VRM, Energy-Charts).
#[async_trait]
pub trait ImportFetch: Send + Sync {
    async fn get(&self, url: &str, headers: &[(&str, String)], timeout_ms: Option<u64>, checked: bool) -> Result<FetchReply, FetchFailure>;
}

/// Ablage des Imports (Node `telemetryStore`: `writeSamples`, `writeImportJob`, `listImportJobRanges`,
/// `getTelemetryBounds`, `listMissingPriceBuckets`). Fehler = Meldung.
#[async_trait]
pub trait ImportStore: Send + Sync {
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), String>;
    async fn write_import_job(&self, job: Value) -> Result<i64, String>;
    async fn list_import_job_ranges(
        &self,
        job_types: &[&str],
        statuses: &[&str],
        source_account: Option<String>,
        from: Option<String>,
        to: Option<String>,
    ) -> Result<Vec<Value>, String>;
    async fn telemetry_bounds(&self) -> Result<Value, String>;
    async fn list_missing_price_buckets(&self, start: &str, end: &str) -> Result<Vec<String>, String>;
}

pub type WaitFn = Arc<dyn Fn(u64) -> BoxFuture<'static, ()> + Send + Sync>;
pub type ScheduleFn = Arc<dyn Fn(u64, BoxFuture<'static, ()>) + Send + Sync>;

/// Abhängigkeiten (Node `createHistoryImportManager({...})`).
pub struct ImportDeps {
    pub store: Arc<dyn ImportStore>,
    pub fetch: Arc<dyn ImportFetch>,
    /// `resolveVrmSiteId` (Port `ctx.ports.vrm_site`).
    pub site: Arc<dyn Fn() -> Arc<dyn VrmSiteResolver> + Send + Sync>,
    /// `getTelemetryConfig()` (`cfg.telemetry || {}`).
    pub telemetry_cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    /// `getEpexConfig()` (`cfg.epex || {}`).
    pub epex_cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// `waitImpl` (Betrieb: `sleepMs`).
    pub wait: WaitFn,
    /// `log(event, details, {severity})`.
    pub log: Arc<dyn Fn(&str, Value, Severity) + Send + Sync>,
    /// `scheduleImpl(fn, ms)` (Wiederholung des automatischen Nachimports).
    pub schedule: ScheduleFn,
}

// ── Zeit ──────────────────────────────────────────────────────────────────────

/// `new Date(value).getTime()` für Werte aus Anfrage/Konfiguration (Zahl = ms, Text = `Date.parse`).
pub fn date_ms(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && x.abs() <= 8.64e15).map(f64::trunc),
        Value::String(s) => dvhub_types::jsdate::date_parse(s).map(|x| x as f64),
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// `new Date(value).toISOString()`; ungültig → RangeError.
fn to_iso(v: &Value) -> R<String> {
    date_ms(v).map(|ms| iso(ms as i64)).ok_or_else(|| ImportError::msg("Invalid time value"))
}

fn ms_of(s: &str) -> f64 {
    crate::jsv::parse_ms(s).map_or(f64::NAN, |x| x as f64)
}

fn iso_f(ms: f64) -> R<String> {
    if ms.is_finite() && ms.abs() <= 8.64e15 { Ok(iso(ms as i64)) } else { Err(ImportError::msg("Invalid time value")) }
}

/// `shiftIsoByDays(value, days)`.
fn shift_days(s: &str, days: f64) -> R<String> {
    iso_f(ms_of(s) + days * 86_400_000.0)
}

/// `startOfUtcDayIso(value)`.
fn start_of_utc_day(ms: f64) -> R<String> {
    iso_f((ms / 86_400_000.0).floor() * 86_400_000.0)
}

/// `bucketIso(value, seconds)`.
fn bucket_iso_ms(ms: f64, seconds: f64) -> R<String> {
    let b = seconds * 1000.0;
    iso_f((ms / b).floor() * b)
}

fn interval_seconds(interval: &str) -> f64 {
    match interval {
        "15mins" => 900.0,
        "hours" => 3600.0,
        "2hours" => 7200.0,
        "days" => 86400.0,
        _ => 900.0,
    }
}

/// `normalizeVrmInterval(interval)`.
fn normalize_vrm_interval(v: &Value) -> &'static str {
    let s = if truthy(Some(v)) { dvhub_config::js::to_js_string(Some(v)) } else { VRM_HISTORY_INTERVAL.into() };
    VRM_SUPPORTED_INTERVALS.iter().find(|i| **i == s).copied().unwrap_or(VRM_HISTORY_INTERVAL)
}

/// `normalizeVrmRange({start, end, interval})` → (Intervall, Beginn, Ende).
fn normalize_vrm_range(start: &Value, end: &Value, interval: &Value) -> R<(&'static str, String, String)> {
    let iv = normalize_vrm_interval(interval);
    let secs = interval_seconds(iv);
    let s = bucket_iso_ms(date_ms(start).unwrap_or(f64::NAN), secs)?;
    let b = secs.max(1.0) * 1000.0;
    let mut e = iso_f((date_ms(end).unwrap_or(f64::NAN) / b).ceil() * b)?;
    if ms_of(&e) - ms_of(&s) <= 0.0 {
        e = iso_f(ms_of(&s) + secs * 1000.0)?;
    }
    Ok((iv, s, e))
}

/// `mergeCoverageRanges(ranges)`.
fn merge_coverage(ranges: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> =
        ranges.into_iter().filter(|(s, e)| !s.is_empty() && !e.is_empty() && ms_of(s) - ms_of(e) < 0.0).collect();
    v.sort_by(|a, b| (ms_of(&a.0)).partial_cmp(&ms_of(&b.0)).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(String, String)> = Vec::new();
    for r in v {
        match out.last_mut() {
            Some(last) if ms_of(&r.0) - ms_of(&last.1) <= 0.0 => {
                if ms_of(&r.1) - ms_of(&last.1) > 0.0 {
                    last.1 = r.1;
                }
            }
            _ => out.push(r),
        }
    }
    out
}

/// `buildBackfillWindows({start, end, chunkDays})`.
fn backfill_windows(start: &str, end: &str, chunk_days: f64) -> R<Vec<(String, String)>> {
    let step = if chunk_days.is_nan() || chunk_days == 0.0 { 1.0 } else { chunk_days }.max(1.0);
    let mut out = Vec::new();
    let mut cursor = start.to_string();
    while ms_of(&cursor) - ms_of(end) < 0.0 {
        let next = shift_days(&cursor, step)?;
        let w_end = if ms_of(&next) - ms_of(end) < 0.0 { next } else { end.to_string() };
        out.push((cursor, w_end.clone()));
        cursor = w_end;
    }
    Ok(out)
}

// ── Preise ────────────────────────────────────────────────────────────────────

/// Preiszeile `{ts (ms), eur_mwh, ct_kwh}`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceRow {
    pub ts: f64,
    pub eur_mwh: f64,
    pub ct_kwh: f64,
}

/// Preiswert einer Antwort. Abweichung S13-Historie: `null` und leere Texte sind „kein Preis“ (NaN) statt `Number(null)` = 0
/// wie in Node; sonst würde ein fehlender Börsenpreis dauerhaft als echter Nullpreis gespeichert.
fn price_number(v: &Value) -> f64 {
    match v {
        Value::Null => f64::NAN,
        Value::String(s) if s.trim().is_empty() => f64::NAN,
        v => number(Some(v)),
    }
}

/// `parseEnergyChartsPriceRows(payload)`.
pub fn parse_energy_charts_price_rows(payload: &Value) -> Vec<PriceRow> {
    let empty = Vec::new();
    let unix = payload.get("unix_seconds").and_then(Value::as_array).unwrap_or(&empty);
    let prices = payload.get("price").and_then(Value::as_array).unwrap_or(&empty);
    unix.iter()
        .zip(prices.iter())
        .filter_map(|(u, p)| {
            let (s, e) = (number(Some(u)), price_number(p));
            (s.is_finite() && e.is_finite()).then_some(PriceRow { ts: s * 1000.0, eur_mwh: e, ct_kwh: e / 10.0 })
        })
        .collect()
}

/// `parseDvhubApiPriceRows(payload)`.
pub fn parse_dvhub_api_price_rows(payload: &Value) -> Vec<PriceRow> {
    let Some(data) = payload.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter()
        .filter(|e| truthy(Some(e)))
        .filter_map(|e| {
            let ts = e.get("ts").map_or(f64::NAN, |t| date_ms(t).unwrap_or(f64::NAN));
            let eur = e.get("price").map_or(f64::NAN, price_number);
            (ts.is_finite() && eur.is_finite()).then_some(PriceRow { ts, eur_mwh: eur, ct_kwh: eur / 10.0 })
        })
        .collect()
}

/// `priceRowSpacingSeconds(rows)` aus `telemetry-runtime.js`.
pub fn price_row_spacing_seconds(rows: &[PriceRow]) -> Vec<f64> {
    let mut sorted: Vec<f64> = rows.iter().map(|r| r.ts).filter(|x| x.is_finite()).collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted.dedup();
    rows.iter()
        .map(|r| {
            let Ok(i) = sorted.binary_search_by(|x| x.partial_cmp(&r.ts).unwrap_or(std::cmp::Ordering::Equal)) else { return 900.0 };
            let mut gaps = Vec::new();
            if i > 0 {
                gaps.push(r.ts - sorted[i - 1]);
            }
            if i + 1 < sorted.len() {
                gaps.push(sorted[i + 1] - r.ts);
            }
            if gaps.is_empty() {
                return 900.0;
            }
            let min = gaps.iter().copied().fold(f64::INFINITY, f64::min);
            if min >= 3_600_000.0 && r.ts % 3_600_000.0 == 0.0 { 3600.0 } else { 900.0 }
        })
        .collect()
}

/// `buildHistoricalPriceTelemetrySamples(rows)` (`resolutionSeconds` je Zeile).
pub fn historical_price_samples(rows: &[(PriceRow, f64)]) -> Vec<Value> {
    let mut out = Vec::new();
    for (r, res) in rows {
        let ts = iso(r.ts as i64);
        let res = if *res == 0.0 || res.is_nan() { 900.0 } else { *res };
        for (key, v, unit) in [("price_eur_mwh", r.eur_mwh, "EUR/MWh"), ("price_ct_kwh", r.ct_kwh, "ct/kWh")] {
            if !v.is_finite() {
                continue;
            }
            out.push(json!({
                "seriesKey": key,
                "value": jn(v),
                "unit": unit,
                "scope": "history",
                "source": "price_backfill",
                "quality": "backfilled",
                "ts": ts,
                "resolutionSeconds": jn(res),
                "meta": null,
            }));
        }
    }
    out
}

/// Ein Abruf-Fenster `{startDay, endDayExclusive, days}`.
#[derive(Debug, Clone, PartialEq)]
pub struct DayWindow {
    pub start_day: String,
    pub end_day_exclusive: String,
    pub days: Vec<String>,
}

/// `buildPriceBackfillDayWindows(days, maxDays)`.
pub fn price_backfill_day_windows(days: &[String], max_days: usize) -> Vec<DayWindow> {
    let mut n: Vec<String> = days.iter().filter(|d| !d.is_empty()).cloned().collect();
    n.sort();
    if n.is_empty() {
        return Vec::new();
    }
    let next = |d: &str| crate::jsv::add_days(d, 1).unwrap_or_default();
    let mut out = Vec::new();
    let (mut start, mut prev, mut count) = (n[0].clone(), n[0].clone(), 1usize);
    for i in 1..n.len() {
        let day = &n[i];
        if next(&prev) == *day && count < max_days {
            prev = day.clone();
            count += 1;
            continue;
        }
        out.push(DayWindow { start_day: start, end_day_exclusive: next(&prev), days: n[i - count..i].to_vec() });
        start = day.clone();
        prev = day.clone();
        count = 1;
    }
    out.push(DayWindow { start_day: start, end_day_exclusive: next(&prev), days: n[n.len() - count..].to_vec() });
    out
}

/// `URLSearchParams`-Kodierung eines Werts.
pub(crate) fn form_enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `encodeURIComponent`.
pub(crate) fn uri_enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `response.json()` – kaputtes JSON wirft einen SyntaxError (Text nicht V8-genau, siehe Abweichungen).
fn parse_json(text: &str) -> R<Value> {
    serde_json::from_str(text)
        .map_err(|_| ImportError::msg(if text.trim().is_empty() { "Unexpected end of JSON input" } else { "Unexpected token in JSON" }))
}

fn range_label(start_day: &str, end_excl: &str) -> String {
    let last = crate::jsv::add_days(end_excl, -1).unwrap_or_default();
    if start_day == last { start_day.to_string() } else { format!("{start_day}..{last}") }
}

/// Lauf-Optionen von `runVrmFullBackfill`/`runVrmGapBackfill` (Node-Vorgaben über [`Default`]).
#[derive(Debug, Clone)]
pub struct RunOpts {
    pub now: Option<f64>,
    pub chunk_days: Option<f64>,
    pub lookback_days: Option<f64>,
    pub delay_ms: u64,
    pub max_empty_windows: f64,
    pub max_lookback_days: f64,
    pub interval: &'static str,
    pub auto: bool,
    pub allow_interval_fallback: bool,
}

impl Default for RunOpts {
    fn default() -> Self {
        Self {
            now: None,
            chunk_days: None,
            lookback_days: None,
            delay_ms: VRM_BACKFILL_DELAY_MS,
            max_empty_windows: VRM_BACKFILL_EMPTY_WINDOW_LIMIT,
            max_lookback_days: VRM_FULL_BACKFILL_MAX_LOOKBACK_DAYS,
            interval: VRM_HISTORY_INTERVAL,
            auto: false,
            allow_interval_fallback: true,
        }
    }
}

/// Ergebnis von `fetchConfiguredVrmRows`.
struct Fetched {
    interval: &'static str,
    requested_from: String,
    requested_to: String,
    rows: Vec<Value>,
    series_count: usize,
}

/// `createHistoryImportManager(...)`.
pub struct HistoryImportManager {
    d: ImportDeps,
    /// `vrmBackfillPromise` läuft.
    running: AtomicBool,
}

/// Setzt `running` beim Verlassen zurück (`finally`).
struct RunGuard<'a>(&'a AtomicBool);
impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k)
}

impl HistoryImportManager {
    pub fn new(d: ImportDeps) -> Arc<Self> {
        Arc::new(Self { d, running: AtomicBool::new(false) })
    }

    /// Gebotszone der automatischen Preisnachladung: `epex.bzn` der Konfiguration, sonst `DE-LU` (wie der ausdrückliche
    /// Aufruf in `import_routes.rs`). Abweichung S13-Historie: Node nimmt hier fest `DE-LU`.
    fn auto_bzn(&self) -> String {
        match (self.d.epex_cfg)().get("bzn").filter(|v| truthy(Some(v))) {
            Some(v) => dvhub_config::js::to_js_string(Some(v)),
            None => "DE-LU".to_string(),
        }
    }

    fn import_cfg(&self) -> Value {
        (self.d.telemetry_cfg)().get("historyImport").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!({}))
    }

    fn now(&self) -> f64 {
        (self.d.now_ms)() as f64
    }

    /// `getStatus()`.
    pub fn get_status(&self) -> Value {
        let c = self.import_cfg();
        let ready = truthy(get(&c, "vrmPortalId")) && truthy(get(&c, "vrmToken"));
        json!({
            "enabled": truthy(get(&c, "enabled")),
            "provider": "vrm",
            "mode": "vrm_only",
            "ready": ready,
            "vrmPortalId": get(&c, "vrmPortalId").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!("")),
            "backfillRunning": self.running.load(Ordering::SeqCst),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// `validateConfiguredVrmImport({start, end, requireRange})` → `Some({ok:false, error})` bei Fehler.
    fn validate(&self, start: Option<&Value>, end: Option<&Value>, require_range: bool) -> Option<Value> {
        let s = self.get_status();
        let err = |e: &str| Some(json!({ "ok": false, "error": e }));
        if s["enabled"] != json!(true) {
            return err("history import disabled");
        }
        if s["ready"] != json!(true) {
            return err("history import not configured");
        }
        if require_range && (!truthy(start) || !truthy(end)) {
            return err("start and end are required for configured imports");
        }
        None
    }

    /// `listCompletedCoverageRanges({start, end, runConfig})`.
    async fn completed_coverage(&self, start: &str, end: &str, run_cfg: &Value) -> R<Vec<(String, String)>> {
        let account = get(run_cfg, "vrmPortalId").filter(|v| truthy(Some(v))).map(|v| dvhub_config::js::to_js_string(Some(v)));
        let rows = self
            .d
            .store
            .list_import_job_ranges(&VRM_COVERAGE_JOB_TYPES, &["completed"], account, Some(start.into()), Some(end.into()))
            .await?;
        let s = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").to_string();
        Ok(merge_coverage(rows.iter().map(|r| (s(r.get("requestedFrom")), s(r.get("requestedTo")))).collect()))
    }

    /// `collectGapWindows({now, lookbackDays, chunkDays, runConfig})` → (Beginn, Ende, Fenster, Lücken).
    #[allow(clippy::type_complexity)]
    async fn collect_gap_windows(
        &self,
        now: Option<f64>,
        lookback_days: f64,
        chunk_days: f64,
        run_cfg: &Value,
    ) -> R<(String, String, Vec<(String, String)>, Vec<(String, String)>)> {
        let range_end = iso_f(now.unwrap_or_else(|| self.now()))?;
        let lb = if lookback_days.is_nan() || lookback_days == 0.0 { VRM_GAP_BACKFILL_LOOKBACK_DAYS } else { lookback_days };
        let range_start = shift_days(&range_end, -lb.max(1.0))?;
        let coverage = self.completed_coverage(&range_start, &range_end, run_cfg).await?;
        let windows = backfill_windows(&range_start, &range_end, chunk_days)?;
        let gaps = windows
            .iter()
            .filter(|w| !coverage.iter().any(|c| ms_of(&c.0) - ms_of(&w.0) <= 0.0 && ms_of(&c.1) - ms_of(&w.1) >= 0.0))
            .cloned()
            .collect();
        Ok((range_start, range_end, windows, gaps))
    }

    /// `importSamples({provider, rows, requestedFrom, requestedTo, sourceAccount})`.
    pub async fn import_samples(&self, provider: &str, rows: &[Value], from: Value, to: Value, account: Value) -> R<Value> {
        let cleaned: Vec<Value> = rows
            .iter()
            .filter(|r| {
                truthy(Some(r))
                    && truthy(r.get("seriesKey"))
                    && !r.get("ts").is_none_or(Value::is_null)
                    && !r.get("value").is_none_or(Value::is_null)
            })
            .map(|r| {
                let res = r.get("resolutionSeconds").filter(|v| truthy(Some(v))).map_or(3600.0, |v| number(Some(v)));
                json!({
                    "seriesKey": r["seriesKey"],
                    "ts": r["ts"],
                    "value": r["value"],
                    "unit": r.get("unit").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
                    "resolutionSeconds": jn(res),
                    "scope": r.get("scope").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!("history")),
                    "source": format!("{provider}_import"),
                    "quality": "backfilled",
                    "meta": r.get("meta").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        if cleaned.is_empty() {
            return Ok(json!({ "ok": false, "importedRows": 0, "error": "rows array with valid samples required" }));
        }
        let n = cleaned.len();
        self.d.store.write_samples(cleaned).await?;
        let job_id = self
            .d
            .store
            .write_import_job(json!({
                "jobType": format!("{provider}_history_import"),
                "status": "completed",
                "requestedFrom": from,
                "requestedTo": to,
                "importedRows": n,
                "sourceAccount": account,
                "meta": { "provider": provider, "mode": "manual" },
            }))
            .await?;
        Ok(json!({ "ok": true, "jobId": job_id, "importedRows": n }))
    }

    fn snapshot(&self) -> Value {
        self.import_cfg()
    }

    /// `resolveVrmSiteIdWithRetry({ref, token})`.
    async fn resolve_site(&self, reference: &Value, token: &str) -> R<String> {
        let mut last = ImportError::msg("");
        for attempt in 1..=VRM_BACKFILL_RETRY_ATTEMPTS {
            match (self.d.site)().resolve(reference, token).await {
                Ok(id) => return Ok(id),
                Err(e) => {
                    last = ImportError { message: e.message, code: Some(e.code), status: e.status };
                    if !last.transient() || attempt >= VRM_BACKFILL_RETRY_ATTEMPTS {
                        break;
                    }
                    (self.d.wait)(VRM_BACKFILL_RETRY_DELAY_MS * u64::from(attempt)).await;
                }
            }
        }
        Err(last)
    }

    /// `fetchVrmStats({siteId, token, type, start, end, interval})`.
    async fn fetch_vrm_stats(&self, site_id: &str, token: &str, ty: &str, start: &str, end: &str, interval: &str) -> R<Value> {
        let secs = |s: &str| (ms_of(s) / 1000.0).floor();
        let url = format!(
            "{VRM_API_BASE}/v2/installations/{}/stats?type={}&start={}&end={}&interval={}",
            uri_enc(site_id),
            form_enc(ty),
            dvhub_config::js::number_to_string(secs(start)),
            dvhub_config::js::number_to_string(secs(end)),
            form_enc(interval)
        );
        let network = |f: FetchFailure| {
            let reason = f.code.clone().unwrap_or_else(|| if f.timeout { "ETIMEDOUT".into() } else { f.message.clone() });
            ImportError { message: format!("VRM stats request failed for {ty}: {reason}"), code: Some("network".into()), status: 0 }
        };
        let headers = [("accept", "application/json".to_string()), ("x-authorization", format!("Token {token}"))];
        let res = self.d.fetch.get(&url, &headers, Some(VRM_STATS_TIMEOUT_MS), false).await.map_err(network)?;
        if !(200..300).contains(&res.status) {
            let hint = if res.status == 404 {
                format!(
                    " (VRM kennt die Site-ID {site_id} für dieses Token nicht — Site-ID bzw. Portal-ID unter Integrationen → VRM Cloud prüfen)"
                )
            } else {
                String::new()
            };
            return Err(ImportError {
                message: format!("VRM stats request failed for {ty}: HTTP {}{hint}", res.status),
                code: None,
                status: res.status,
            });
        }
        parse_json(&res.text)
    }

    /// `fetchVrmStatsWithRetry(...)`.
    async fn fetch_vrm_stats_retry(&self, site_id: &str, token: &str, ty: &str, start: &str, end: &str, interval: &str) -> R<Value> {
        let mut last = ImportError::msg("");
        for attempt in 1..=VRM_BACKFILL_RETRY_ATTEMPTS {
            match self.fetch_vrm_stats(site_id, token, ty, start, end, interval).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    last = e;
                    if !last.transient() || attempt >= VRM_BACKFILL_RETRY_ATTEMPTS {
                        break;
                    }
                    (self.d.wait)(VRM_BACKFILL_RETRY_DELAY_MS * u64::from(attempt)).await;
                }
            }
        }
        Err(last)
    }

    /// `fetchConfiguredVrmRows({start, end, interval, runConfig})`; `Err(Ok(v))` = Prüf-Antwort `{ok:false}`.
    async fn fetch_configured_vrm_rows(&self, start: &Value, end: &Value, interval: &Value, run_cfg: &Value) -> R<Result<Fetched, Value>> {
        if let Some(v) = self.validate(Some(start), Some(end), true) {
            return Ok(Err(v));
        }
        let (iv, s, e) = normalize_vrm_range(start, end, interval)?;
        let res = interval_seconds(iv);
        let range_end_ms = ms_of(&e);
        let reference = get(run_cfg, "vrmPortalId").cloned().unwrap_or(Value::Null);
        let token = dvhub_config::js::to_js_string(get(run_cfg, "vrmToken"));
        let site_id = self.resolve_site(&reference, &token).await?;
        let mut raw_rows = Vec::new();
        let mut buckets = vrm::SlotBuckets::default();
        for ty in VRM_HISTORY_TYPES {
            let payload = self.fetch_vrm_stats_retry(&site_id, &token, ty, &s, &e, iv).await?;
            if payload.is_null() {
                return Err(ImportError::msg("Cannot read properties of null (reading 'records')"));
            }
            let records = payload.get("records").filter(|r| truthy(Some(r))).cloned().unwrap_or_else(|| json!({}));
            raw_rows.extend(vrm::parse_vrm_series(ty, &records, res)?);
            if let Some(m) = records.as_object() {
                for (code, values) in dvhub_config::js::js_key_order(m) {
                    vrm::add_vrm_values(&mut buckets, ty, code, values, VRM_HISTORY_SLOT_SECONDS, res, Some(range_end_ms));
                }
            }
        }
        raw_rows.extend(buckets.finalize());
        let series: HashSet<String> = raw_rows.iter().map(|r| dvhub_config::js::to_js_string(r.get("seriesKey"))).collect();
        Ok(Ok(Fetched { interval: iv, requested_from: s, requested_to: e, series_count: series.len(), rows: raw_rows }))
    }

    /// `maybeBackfillPricesForRange({start, end})`.
    async fn maybe_backfill_prices(&self, start: &str, end: &str) -> Value {
        match self.backfill_missing_price_history(&self.auto_bzn(), &json!(start), &json!(end)).await {
            Ok(v) => v,
            Err(e) => json!({
                "ok": false,
                "requestedDays": 0,
                "matchedBuckets": 0,
                "importedRows": 0,
                "skippedBuckets": 0,
                "days": [],
                "error": e.message,
            }),
        }
    }

    /// `importFromConfiguredSource({start, end, interval})`.
    pub async fn import_from_configured_source(&self, start: &Value, end: &Value, interval: &Value) -> R<Value> {
        let run_cfg = self.snapshot();
        let f = match self.fetch_configured_vrm_rows(start, end, interval, &run_cfg).await? {
            Ok(f) => f,
            Err(v) => return Ok(v),
        };
        if f.rows.is_empty() {
            return Ok(json!({ "ok": false, "error": "no importable rows returned from VRM" }));
        }
        let n = f.rows.len();
        self.d.store.write_samples(f.rows).await?;
        let job_id = self
            .d
            .store
            .write_import_job(json!({
                "jobType": "vrm_history_import",
                "status": "completed",
                "requestedFrom": f.requested_from,
                "requestedTo": f.requested_to,
                "importedRows": n,
                "sourceAccount": get(&run_cfg, "vrmPortalId").cloned().unwrap_or(Value::Null),
                "meta": { "provider": "vrm", "interval": f.interval, "requestedInterval": interval, "types": VRM_HISTORY_TYPES },
            }))
            .await?;
        let price = self.maybe_backfill_prices(&f.requested_from, &f.requested_to).await;
        Ok(json!({
            "ok": true,
            "provider": "vrm",
            "jobId": job_id,
            "importedRows": n,
            "seriesCount": f.series_count,
            "priceBackfill": price,
        }))
    }

    /// `runVrmFullBackfill(...)`.
    fn run_full<'a>(&'a self, o: RunOpts, given_cfg: Option<Value>) -> BoxFuture<'a, R<Value>> {
        Box::pin(async move {
            if let Some(v) = self.validate(None, None, false) {
                return Ok(v);
            }
            let run_cfg = given_cfg.unwrap_or_else(|| self.snapshot());
            let mut cursor_end = start_of_utc_day(o.now.unwrap_or_else(|| self.now()))?;
            let (mut visited, mut imported_w, mut empty_w, mut trailing_empty, mut imported_rows) = (0u64, 0u64, 0u64, 0.0, 0usize);
            let mut requested_from = Value::Null;
            let requested_to = cursor_end.clone();
            let chunk = o.chunk_days.filter(|x| *x != 0.0 && !x.is_nan()).unwrap_or(VRM_BACKFILL_CHUNK_DAYS).max(1.0);
            let max_lb =
                Some(o.max_lookback_days).filter(|x| *x != 0.0 && !x.is_nan()).unwrap_or(VRM_FULL_BACKFILL_MAX_LOOKBACK_DAYS).max(1.0);
            let interval = o.interval;
            let oldest = shift_days(&requested_to, -max_lb)?;
            let mut found = false;
            while ms_of(&cursor_end) > ms_of(&oldest) {
                let w_end = cursor_end.clone();
                let mut w_start = shift_days(&w_end, -chunk)?;
                if ms_of(&w_start) < ms_of(&oldest) {
                    w_start = oldest.clone();
                }
                requested_from = json!(w_start);
                visited += 1;
                let f = match self.fetch_configured_vrm_rows(&json!(w_start), &json!(w_end), &json!(interval), &run_cfg).await? {
                    Ok(f) => f,
                    Err(v) => return Ok(v),
                };
                if f.rows.is_empty() {
                    empty_w += 1;
                    if found {
                        trailing_empty += 1.0;
                    }
                } else {
                    let n = f.rows.len();
                    self.d.store.write_samples(f.rows).await?;
                    imported_w += 1;
                    imported_rows += n;
                    found = true;
                    trailing_empty = 0.0;
                }
                cursor_end = w_start;
                if found && trailing_empty >= o.max_empty_windows {
                    break;
                }
                if ms_of(&cursor_end) <= ms_of(&oldest) {
                    break;
                }
                if found {
                    (self.d.wait)(o.delay_ms).await;
                }
            }
            if !found && imported_rows == 0 && o.allow_interval_fallback && interval == "15mins" {
                let o2 =
                    RunOpts { chunk_days: Some(chunk), max_lookback_days: max_lb, interval: "days", allow_interval_fallback: false, ..o };
                return self.run_full(o2, Some(run_cfg)).await;
            }
            let job_id = self
                .d
                .store
                .write_import_job(json!({
                    "jobType": "vrm_history_full_backfill",
                    "status": "completed",
                    "requestedFrom": requested_from,
                    "requestedTo": requested_to,
                    "importedRows": imported_rows,
                    "sourceAccount": get(&run_cfg, "vrmPortalId").cloned().unwrap_or(Value::Null),
                    "meta": {
                        "provider": "vrm",
                        "interval": interval,
                        "auto": o.auto,
                        "mode": "full",
                        "chunkDays": jn(chunk),
                        "maxLookbackDays": jn(max_lb),
                        "maxEmptyWindows": jn(o.max_empty_windows),
                        "windowsVisited": visited,
                        "importedWindows": imported_w,
                        "emptyWindows": empty_w,
                        "foundAnyData": found,
                    },
                }))
                .await?;
            let from_s = requested_from.as_str().map(str::to_owned);
            let price = match from_s {
                Some(f) => self.maybe_backfill_prices(&f, &requested_to).await,
                None => self.maybe_backfill_prices_null_start(&requested_to).await,
            };
            Ok(json!({
                "ok": true,
                "partial": false,
                "provider": "vrm",
                "auto": o.auto,
                "mode": "full",
                "jobId": job_id,
                "requestedFrom": requested_from,
                "requestedTo": requested_to,
                "windowsVisited": visited,
                "importedWindows": imported_w,
                "emptyWindows": empty_w,
                "importedRows": imported_rows,
                "priceBackfill": price,
            }))
        })
    }

    /// `maybeBackfillPricesForRange({start: null, end})` (kein Fenster besucht): Beginn aus den Grenzen der Ablage.
    async fn maybe_backfill_prices_null_start(&self, end: &str) -> Value {
        match self.backfill_missing_price_history(&self.auto_bzn(), &Value::Null, &json!(end)).await {
            Ok(v) => v,
            Err(e) => json!({
                "ok": false, "requestedDays": 0, "matchedBuckets": 0, "importedRows": 0, "skippedBuckets": 0, "days": [],
                "error": e.message,
            }),
        }
    }

    /// `runVrmGapBackfill(...)`.
    async fn run_gap(&self, o: &RunOpts) -> R<Value> {
        if let Some(v) = self.validate(None, None, false) {
            return Ok(v);
        }
        let run_cfg = self.snapshot();
        let lookback = o.lookback_days.unwrap_or(VRM_GAP_BACKFILL_LOOKBACK_DAYS);
        let chunk = o.chunk_days.unwrap_or(VRM_GAP_BACKFILL_CHUNK_DAYS);
        let (from, to, windows, gaps) = self.collect_gap_windows(o.now, lookback, chunk, &run_cfg).await?;
        if gaps.is_empty() {
            return Ok(json!({
                "ok": true, "partial": false, "provider": "vrm", "auto": o.auto, "mode": "gap", "jobId": null,
                "requestedFrom": from, "requestedTo": to, "windowsVisited": 0, "importedWindows": 0, "emptyWindows": 0,
                "importedRows": 0,
            }));
        }
        let (mut imported_w, mut imported_rows, mut empty_w) = (0u64, 0usize, 0u64);
        for (i, w) in gaps.iter().enumerate() {
            let f = match self.fetch_configured_vrm_rows(&json!(w.0), &json!(w.1), &json!(o.interval), &run_cfg).await? {
                Ok(f) => f,
                Err(v) => return Ok(v),
            };
            if f.rows.is_empty() {
                empty_w += 1;
            } else {
                let n = f.rows.len();
                self.d.store.write_samples(f.rows).await?;
                imported_w += 1;
                imported_rows += n;
            }
            if i + 1 < gaps.len() {
                (self.d.wait)(o.delay_ms).await;
            }
        }
        let status = if empty_w > 0 { "completed_with_gaps" } else { "completed" };
        let job_id = self
            .d
            .store
            .write_import_job(json!({
                "jobType": "vrm_history_gap_backfill",
                "status": status,
                "requestedFrom": from,
                "requestedTo": to,
                "importedRows": imported_rows,
                "sourceAccount": get(&run_cfg, "vrmPortalId").cloned().unwrap_or(Value::Null),
                "meta": {
                    "provider": "vrm",
                    "interval": o.interval,
                    "auto": o.auto,
                    "mode": "gap",
                    "chunkDays": jn(chunk),
                    "lookbackDays": jn(lookback),
                    "windowsVisited": gaps.len(),
                    "importedWindows": imported_w,
                    "emptyWindows": empty_w,
                    "coverageWindows": windows.len(),
                    "coveredWindows": windows.len() - gaps.len(),
                },
            }))
            .await?;
        let price = self.maybe_backfill_prices(&from, &to).await;
        Ok(json!({
            "ok": true,
            "partial": empty_w > 0,
            "provider": "vrm",
            "auto": o.auto,
            "mode": "gap",
            "jobId": job_id,
            "requestedFrom": from,
            "requestedTo": to,
            "windowsVisited": gaps.len(),
            "importedWindows": imported_w,
            "emptyWindows": empty_w,
            "importedRows": imported_rows,
            "priceBackfill": price,
        }))
    }

    /// `backfillHistoryFromConfiguredSource({mode, ...})`.
    pub async fn backfill_history_from_configured_source(&self, full: bool, o: RunOpts) -> R<Value> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Ok(json!({ "ok": false, "error": "vrm history backfill already running" }));
        }
        let _g = RunGuard(&self.running);
        if full { self.run_full(o, None).await } else { self.run_gap(&o).await }
    }

    /// `startAutomaticBackfill(options)` (beim Start des Laufzeit-Prozesses). Versuche: `gap_attempt`/`auto_attempt`.
    pub fn start_automatic_backfill(self: &Arc<Self>, o: RunOpts, gap_attempt: usize, auto_attempt: usize) -> BoxFuture<'static, Value> {
        let me = self.clone();
        Box::pin(async move {
            let s = me.get_status();
            let (enabled, ready) = (s["enabled"] == json!(true), s["ready"] == json!(true));
            if !enabled || !ready || me.is_running() {
                return json!({ "ok": false, "started": false, "busy": enabled && ready && me.is_running() });
            }
            let auto_now = match start_of_utc_day(o.now.unwrap_or_else(|| me.now())) {
                Ok(s) => ms_of(&s),
                Err(e) => return json!({ "ok": false, "started": false, "error": e.message }),
            };
            let lookback = o.lookback_days.unwrap_or(VRM_GAP_BACKFILL_LOOKBACK_DAYS);
            let chunk = o.chunk_days.unwrap_or(VRM_GAP_BACKFILL_CHUNK_DAYS);
            let snap = me.snapshot();
            let plan = me.collect_gap_windows(Some(auto_now), lookback, chunk, &snap).await;
            let gaps = match plan {
                Ok(p) => p.3,
                Err(e) => {
                    let retry_in = VRM_AUTO_BACKFILL_RETRY_DELAYS_MS.get(gap_attempt).copied();
                    (me.d.log)(
                        "history_auto_backfill_error",
                        json!({ "phase": "gap_search", "error": e.message, "attempt": gap_attempt + 1, "retryInMs": retry_in }),
                        Severity::Warn,
                    );
                    if let Some(ms) = retry_in {
                        me.schedule_retry(o.clone(), ms, gap_attempt + 1, auto_attempt, true);
                    }
                    return json!({ "ok": false, "started": false, "error": e.message });
                }
            };
            if gaps.is_empty() {
                return json!({ "ok": true, "started": false });
            }
            if me.running.swap(true, Ordering::SeqCst) {
                return json!({ "ok": false, "started": false, "busy": true });
            }
            let run = RunOpts { auto: true, now: Some(auto_now), ..o.clone() };
            let me2 = me.clone();
            let o2 = o.clone();
            tokio::spawn(async move {
                let r = {
                    let _g = RunGuard(&me2.running);
                    me2.run_gap(&run).await
                };
                if let Err(e) = r {
                    let retry_in = if e.transient() { VRM_AUTO_BACKFILL_RETRY_DELAYS_MS.get(auto_attempt).copied() } else { None };
                    (me2.d.log)(
                        "history_auto_backfill_error",
                        json!({ "error": e.message, "attempt": auto_attempt + 1, "retryInMs": retry_in }),
                        Severity::Warn,
                    );
                    if let Some(ms) = retry_in {
                        me2.schedule_retry(o2, ms, 0, auto_attempt + 1, false);
                    }
                }
            });
            json!({ "ok": true, "started": true })
        })
    }

    /// Wiederholung mit `scheduleImpl`; ist gerade ein Lauf aktiv (`busy`), erneut planen (`…_deferred`).
    fn schedule_retry(self: &Arc<Self>, o: RunOpts, ms: u64, gap_attempt: usize, auto_attempt: usize, gap_phase: bool) {
        let me = self.clone();
        let fut: BoxFuture<'static, ()> = Box::pin(async move {
            let r = me.start_automatic_backfill(o.clone(), gap_attempt, auto_attempt).await;
            if r.get("busy") == Some(&json!(true)) {
                let d = if gap_phase {
                    json!({ "phase": "gap_search", "attempt": gap_attempt + 1, "retryInMs": ms })
                } else {
                    json!({ "attempt": auto_attempt + 1, "retryInMs": ms })
                };
                (me.d.log)("history_auto_backfill_deferred", d, Severity::Info);
                me.schedule_retry(o, ms, gap_attempt, auto_attempt, gap_phase);
            }
        });
        (self.d.schedule)(ms, fut);
    }

    /// `fetchEnergyChartsRangeWithRetry(...)` (erst DVhub-Preis-API, wenn `epex.priceApiUrl` gesetzt).
    /// Preise außerhalb der Grenzen des Day-Ahead-Markts nie speichern (O3-6), sondern melden; der Zeitraum bleibt offen.
    fn drop_impossible_prices(&self, source: &str, rows: Vec<PriceRow>) -> Vec<PriceRow> {
        let (ok, bad): (Vec<PriceRow>, Vec<PriceRow>) = rows.into_iter().partition(|r| dvhub_core::ports::is_day_ahead_price(r.eur_mwh));
        if let Some(b) = bad.first() {
            let at = iso_f(b.ts).unwrap_or_default();
            let details = json!({ "source": source, "slots": bad.len(), "firstAt": at, "eurMwh": b.eur_mwh });
            (self.d.log)("price_backfill_impossible", details, Severity::Warn);
        }
        ok
    }

    async fn fetch_price_range(&self, bzn: &str, start_day: &str, end_excl: &str, api_base: Option<&str>) -> R<Vec<PriceRow>> {
        let headers = [("accept", "application/json".to_string())];
        if let Some(base) = api_base {
            let clean = base.strip_suffix('/').unwrap_or(base);
            let url = format!("{clean}/api/prices?start={start_day}&end={end_excl}&zone={}", uri_enc(bzn));
            if let Ok(r) = self.d.fetch.get(&url, &headers, None, true).await
                && (200..300).contains(&r.status)
                && let Ok(v) = parse_json(&r.text)
            {
                let rows = self.drop_impossible_prices("dvhub", parse_dvhub_api_price_rows(&v));
                if !rows.is_empty() {
                    return Ok(rows);
                }
            }
        }
        let url = format!("{ENERGY_CHARTS_PRICE_API_BASE}?bzn={}&start={}&end={}", form_enc(bzn), form_enc(start_day), form_enc(end_excl));
        let mut last = ImportError::msg("");
        for attempt in 1..=3u64 {
            let r = match self.d.fetch.get(&url, &headers, None, false).await {
                Ok(r) if (200..300).contains(&r.status) => parse_json(&r.text).map(|v| parse_energy_charts_price_rows(&v)),
                Ok(r) => Err(ImportError {
                    message: format!("Energy Charts price request failed for {}: HTTP {}", range_label(start_day, end_excl), r.status),
                    code: None,
                    status: r.status,
                }),
                Err(f) => Err(ImportError::msg(f.message)),
            };
            match r {
                Ok(rows) => return Ok(self.drop_impossible_prices("energy_charts", rows)),
                Err(e) => {
                    last = e;
                    if last.status != 429 || attempt >= 3 {
                        break;
                    }
                    (self.d.wait)(250 * attempt).await;
                }
            }
        }
        Err(last)
    }

    /// `backfillMissingPriceHistory({bzn, start, end})`.
    pub async fn backfill_missing_price_history(&self, bzn: &str, start: &Value, end: &Value) -> R<Value> {
        let bounds = self.d.store.telemetry_bounds().await?;
        let range_start = if truthy(Some(start)) {
            Some(to_iso(start)?)
        } else {
            bounds.get("earliest").filter(|v| truthy(Some(v))).map(|v| dvhub_config::js::to_js_string(Some(v)))
        };
        let range_end = if truthy(Some(end)) {
            Some(to_iso(end)?)
        } else {
            match bounds.get("latest").filter(|v| truthy(Some(v))) {
                Some(l) => Some(iso_f(date_ms(l).unwrap_or(f64::NAN) + PRICE_BUCKET_SECONDS * 1000.0)?),
                None => None,
            }
        };
        let empty = json!({ "ok": true, "requestedDays": 0, "matchedBuckets": 0, "importedRows": 0, "skippedBuckets": 0, "days": [] });
        let (Some(rs), Some(re)) = (range_start.filter(|s| !s.is_empty()), range_end) else { return Ok(empty) };
        let missing = self.d.store.list_missing_price_buckets(&rs, &re).await?;
        if missing.is_empty() {
            return Ok(empty);
        }
        let missing_set: HashSet<String> = missing.iter().filter_map(|ts| bucket_iso_ms(ms_of(ts), PRICE_BUCKET_SECONDS).ok()).collect();
        let days: Vec<String> =
            missing.iter().map(|ts| crate::jsv::local_date(ms_of(ts) as i64)).collect::<BTreeSet<_>>().into_iter().collect();
        let windows = price_backfill_day_windows(&days, PRICE_BACKFILL_FETCH_CHUNK_DAYS);
        let mut matched: Vec<(PriceRow, f64)> = Vec::new();
        let mut covered_missing: HashSet<String> = HashSet::new();
        let (mut open_days, mut errors) = (Vec::<String>::new(), Vec::<String>::new());
        let api = dvhub_config::js::to_js_string((self.d.epex_cfg)().get("priceApiUrl").filter(|v| truthy(Some(v))));
        let api = api.trim();
        let api = (!api.is_empty() && api != "undefined").then_some(api);
        for w in &windows {
            match self.fetch_price_range(bzn, &w.start_day, &w.end_day_exclusive, api).await {
                Ok(rows) => {
                    let spacing = price_row_spacing_seconds(&rows);
                    for (r, sp) in rows.iter().zip(spacing) {
                        let n = ((sp / PRICE_BUCKET_SECONDS).round() as usize).max(1);
                        let hits: Vec<String> = (0..n)
                            .filter_map(|q| bucket_iso_ms(r.ts + q as f64 * PRICE_BUCKET_SECONDS * 1000.0, PRICE_BUCKET_SECONDS).ok())
                            .filter(|ts| missing_set.contains(ts))
                            .collect();
                        if hits.is_empty() {
                            continue;
                        }
                        covered_missing.extend(hits);
                        matched.push((*r, sp));
                    }
                }
                Err(e) => {
                    open_days.extend(w.days.iter().cloned());
                    errors.push(e.message);
                }
            }
        }
        let history_rows = historical_price_samples(&matched);
        let n_rows = history_rows.len();
        if n_rows > 0 {
            self.d.store.write_samples(history_rows).await?;
        }
        let skipped = missing.len().saturating_sub(covered_missing.len());
        let partial = !open_days.is_empty() && n_rows > 0;
        let ok = open_days.is_empty() || partial;
        let status = if ok { if partial { "completed_with_gaps" } else { "completed" } } else { "failed" };
        let win_json: Vec<Value> =
            windows.iter().map(|w| json!({ "startDay": w.start_day, "endDayExclusive": w.end_day_exclusive, "days": w.days })).collect();
        let job_id = self
            .d
            .store
            .write_import_job(json!({
                "jobType": "price_backfill",
                "status": status,
                "requestedFrom": rs,
                "requestedTo": re,
                "importedRows": n_rows,
                "sourceAccount": bzn,
                "meta": {
                    "provider": "energy_charts",
                    "requestedDays": days,
                    "requestedWindows": win_json,
                    "matchedBuckets": covered_missing.len(),
                    "skippedBuckets": skipped,
                    "openDays": open_days,
                    "errors": errors,
                },
            }))
            .await?;
        Ok(json!({
            "ok": ok,
            "partial": partial,
            "jobId": job_id,
            "requestedDays": days.len(),
            "matchedBuckets": covered_missing.len(),
            "importedRows": n_rows,
            "skippedBuckets": skipped,
            "days": days,
            "openDays": open_days,
            "error": if errors.is_empty() { Value::Null } else { json!(errors.join("; ")) },
        }))
    }
}

/// Zeile aus `listImportJobRanges` in Node-Form.
pub fn import_job_range_row(m: &Map<String, Value>) -> Value {
    Value::Object(m.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenster_und_abstaende_wie_node() {
        let days: Vec<String> = ["2026-03-03", "2026-03-01", "2026-03-02", "2026-03-05"].iter().map(|s| s.to_string()).collect();
        let w = price_backfill_day_windows(&days, 2);
        assert_eq!(w.len(), 3);
        assert_eq!((w[0].start_day.as_str(), w[0].end_day_exclusive.as_str(), w[0].days.len()), ("2026-03-01", "2026-03-03", 2));
        assert_eq!((w[1].start_day.as_str(), w[1].days.clone()), ("2026-03-03", vec!["2026-03-03".to_string()]));
        assert_eq!(w[2].end_day_exclusive, "2026-03-06");
        let rows: Vec<PriceRow> =
            [0.0, 3_600_000.0, 7_200_000.0, 8_100_000.0].iter().map(|t| PriceRow { ts: *t, eur_mwh: 1.0, ct_kwh: 0.1 }).collect();
        assert_eq!(price_row_spacing_seconds(&rows), vec![3600.0, 3600.0, 900.0, 900.0]);
        assert_eq!(form_enc("DE-LU a/b"), "DE-LU+a%2Fb");
        assert_eq!(range_label("2026-03-01", "2026-03-02"), "2026-03-01");
        assert_eq!(range_label("2026-03-01", "2026-03-04"), "2026-03-01..2026-03-03");
    }

    #[test]
    fn bereich_wie_node() {
        let (iv, s, e) =
            normalize_vrm_range(&json!("2026-11-01T10:07:00Z"), &json!("2026-11-01T10:07:00Z"), &json!("x")).unwrap_or_default();
        assert_eq!((iv, s.as_str(), e.as_str()), ("15mins", "2026-11-01T10:00:00.000Z", "2026-11-01T10:15:00.000Z"));
        let m = merge_coverage(vec![
            ("2026-01-02T00:00:00.000Z".into(), "2026-01-03T00:00:00.000Z".into()),
            ("2026-01-01T00:00:00.000Z".into(), "2026-01-02T00:00:00.000Z".into()),
            ("2026-01-05T00:00:00.000Z".into(), "2026-01-04T00:00:00.000Z".into()),
        ]);
        assert_eq!(m, vec![("2026-01-01T00:00:00.000Z".to_string(), "2026-01-03T00:00:00.000Z".to_string())]);
    }
}
