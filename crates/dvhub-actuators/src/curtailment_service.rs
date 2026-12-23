//! `services/curtailment/index.js` @84694cce, Datenbank-Teil: `createCurtailmentService` (Kalibrieren über ein Fenster
//! mit Einzelsperre und höchstens einem vorgemerkten Lauf, `computeForRange` mit Monatsablage, Neu-Kalibrieren nach
//! einer Größenänderung) und `createRecalibrationRequester` (gemeinsamer Betrieb: nach 9 s „läuft“).
//!
//! Rust läuft in einem Prozess: nur der Weg `inProcess` (Node `viaRuntime`/`commandHandler` entfallen, A-P06-12).
//! Die Routen `/api/curtailment/{preview,recalibrate}` sprechen den Dienst über den Bus (Ziel [`BUS_TARGET`]); `dvhub-history`
//! (Historie) und `dvhub-forecast` (Tageslauf nach dem GHI-Abruf) nutzen dieselben Befehle.
//!
//! Datenzugriff über [`CurtailmentStore`]: [`PgStore`] (SQL wie Node, über `ctx.db`) und [`MemStore`] (Tests).

use crate::curtailment::{
    ARRAY_ID, BinRow, Curtailment, GhiRow, build_actual_by_ts, build_dirty_days, build_ghi_index, build_samples, calibration_inputs_hash,
    calibration_kwp_tag, calibration_matches_kwp, compute_curtailment_raw, latest_generation_bins, round2, stored_inputs_hash,
};
use crate::curtailment_calibration::{Bin, CalOpts, OrdMap, bin_key, calibrate};
use crate::js::{get, js_num, js_truthy, num, path};
use async_trait::async_trait;
use dvhub_core::bus::{Command, CommandError, CommandReply, Envelope};
use dvhub_core::events::Severity;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;

pub const READ_CHUNK_DAYS: f64 = 14.0;
pub const RECALIBRATE_AFTER_SIZE_CHANGE_MS: u64 = 60_000;
pub const RECALIBRATE_SIZE_MIN_GAP_MS: u64 = 10 * 60_000;
/// `createRecalibrationRequester({ waitMs = 9_000 })`.
pub const RECALIBRATE_WAIT_MS: u64 = 9_000;
pub const CURTAIL_CACHE_VERSION: u32 = 1;
pub const CURTAIL_CACHE_PREFIX: &str = "curtail|v1|";
pub const CURTAIL_SUM_KEYS: [&str; 6] = ["curtailedKwh", "expectedKwh", "negSlots", "computedSlots", "fallbackSlots", "skippedSlots"];
/// Bus-Ziel des Dienstes.
pub const BUS_TARGET: &str = "curtailment";
const DAY_MS: f64 = 86_400_000.0;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ------------------------------------------------------------------------------------------------ Datenzugriff --

/// Zeilen eines Fensters (`readWindow`): PV-Viertelstunden (ts, kWh – `null` zählt 0 wie `Number(null)`), Preise
/// (ts, ct/kWh), GHI-Zeilen (gemessen/Archiv, bei `include_forecast` dahinter die Prognose als `forecast:<provider>`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WindowRows {
    pub pv: Vec<(f64, f64)>,
    pub price: Vec<(f64, f64)>,
    pub ghi: Vec<GhiRow>,
}

/// Eine Zeile `pv_calibration`.
#[derive(Debug, Clone, PartialEq)]
pub struct CalRow {
    pub array_id: String,
    pub month: i64,
    pub elev_band: i64,
    pub slope: Option<f64>,
    pub sample_count: i64,
    pub trusted: bool,
    pub p_ac_rated: Option<f64>,
    pub inputs_hash: Option<String>,
    pub computed_from: Option<String>,
    pub computed_to: Option<String>,
    pub updated_at_ms: Option<f64>,
}

#[async_trait]
pub trait CurtailmentStore: Send + Sync {
    /// `readWindow(fromIso, toIso, { includeForecast })`, halboffen `[from, to)`.
    async fn read_window(&self, from_iso: &str, to_iso: &str, include_forecast: bool) -> anyhow::Result<WindowRows>;
    /// `upsertCalibrationBins(rows)` (ersetzt je (Feld, Monat, Band), `updated_at = NOW()`).
    async fn upsert_calibration_bins(&self, rows: &[CalRow]) -> anyhow::Result<()>;
    /// `getCalibrationBins(arrayId)`, sortiert nach Monat, Band.
    async fn calibration_bins(&self, array_id: &str) -> anyhow::Result<Vec<CalRow>>;
    /// `weatherFingerprints(secs)`: je Abschnitt zwischen `bounds[i]` und `bounds[i+1]` der Prüfwert
    /// `"<gemessen>#<Prognose>"` (`"<n>|<md5>"` bzw. `"0"` ohne Zeilen).
    async fn weather_fingerprints(&self, bounds: &[String]) -> anyhow::Result<Vec<String>>;
}

/// Monatsablage der Historie (`cache.get(prefix)` / `cache.put(key, fingerprint, payload)`), von `dvhub-history` geliefert.
#[async_trait]
pub trait SectionCache: Send + Sync {
    async fn get(&self, prefix: &str) -> anyhow::Result<HashMap<String, (String, Vec<u8>)>>;
    async fn put(&self, key: &str, fingerprint: &str, payload: Vec<u8>) -> anyhow::Result<()>;
}

/// Abgeschlossener Monat am Anfang des Fensters (`{ startUtc, endUtc, dataFp }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub start_utc: String,
    pub end_utc: String,
    pub data_fp: String,
}

// ------------------------------------------------------------------------------------------------ Datum/Eingaben --

/// `Date.parse` für die ISO-Formen, die Routen und Dienste übergeben: `YYYY`, `YYYY-MM`, `YYYY-MM-DD` (UTC) und
/// `YYYY-MM-DDTHH:MM[:SS[.sss]]` mit `Z`/`±HH:MM` (ohne Zone: Ortszeit Europe/Berlin wie Node auf der Box). Andere
/// Schreibweisen, die V8 zusätzlich versteht, sind hier ungültig (A-P06-13).
pub fn js_date_parse(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let digits = |a: usize, e: usize| -> Option<i64> {
        if e > b.len() || !b[a..e].iter().all(u8::is_ascii_digit) {
            return None;
        }
        s[a..e].parse().ok()
    };
    let y = digits(0, 4)?;
    let (mut mo, mut d) = (1, 1);
    let mut i = 4;
    if b.get(i) == Some(&b'-') {
        mo = digits(5, 7)?;
        i = 7;
        if b.get(i) == Some(&b'-') {
            d = digits(8, 10)?;
            i = 10;
        }
    }
    if !(1..=12).contains(&mo) || d < 1 || d > i64::from(dvhub_types::tz::days_in_month(y, mo as u32)) {
        return None;
    }
    let day_ms = dvhub_types::tz::days_from_civil(y, mo as u32, d as u32) as f64 * DAY_MS;
    if i == b.len() {
        return Some(day_ms);
    }
    if i != 10 || b[i] != b'T' {
        return None;
    }
    let h = digits(11, 13)?;
    if b.get(13) != Some(&b':') {
        return None;
    }
    let mi = digits(14, 16)?;
    let mut j = 16;
    let (mut sec, mut ms) = (0, 0.0);
    if b.get(j) == Some(&b':') {
        sec = digits(17, 19)?;
        j = 19;
        if b.get(j) == Some(&b'.') {
            let start = j + 1;
            let mut e = start;
            while e < b.len() && b[e].is_ascii_digit() {
                e += 1;
            }
            if e == start {
                return None;
            }
            ms = format!("0.{}", &s[start..e]).parse::<f64>().ok()? * 1000.0;
            ms = ms.trunc();
            j = e;
        }
    }
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi > 0 || sec > 0 || ms > 0.0)) {
        return None;
    }
    let wall = day_ms + (h * 3_600_000 + mi * 60_000 + sec * 1000) as f64 + ms;
    let rest = &s[j..];
    let offset_ms = match rest {
        "" => {
            // Ortszeit: Versatz an der Wanduhr-Stelle (zweimal angenähert, genügt für die Sommerzeit-Ränder).
            let o1 = dvhub_types::tz::berlin_offset_ms(wall as i64);
            let o2 = dvhub_types::tz::berlin_offset_ms(wall as i64 - o1);
            // Doppelte Ortszeit (Winterzeitumstellung): Node nimmt die frühere Instanz. Beide Versätze rund um die Stelle
            // prüfen und den früheren gültigen Zeitpunkt wählen; Lücke (Sommerzeit) bleibt bei der Näherung (eine Stunde weiter).
            let w = wall as i64;
            let mut best: Option<i64> = None;
            for o in [dvhub_types::tz::berlin_offset_ms(w - 86_400_000), dvhub_types::tz::berlin_offset_ms(w + 86_400_000)] {
                let t = w - o;
                if dvhub_types::tz::berlin_offset_ms(t) == o {
                    best = Some(best.map_or(t, |b| b.min(t)));
                }
            }
            best.map_or(o2 as f64, |t| (w - t) as f64)
        }
        "Z" => 0.0,
        _ => {
            let rb = rest.as_bytes();
            if rb.len() != 6 || !(rb[0] == b'+' || rb[0] == b'-') || rb[3] != b':' {
                return None;
            }
            // JS-Datum: Stunden 00–23, Minuten 00–59, nur ASCII-Ziffern (kein `+`, kein Leerzeichen).
            if ![1usize, 2, 4, 5].iter().all(|i| rb[*i].is_ascii_digit()) {
                return None;
            }
            let oh: i64 = rest[1..3].parse().ok()?;
            let om: i64 = rest[4..6].parse().ok()?;
            if oh > 23 || om > 59 {
                return None;
            }
            let v = (oh * 3_600_000 + om * 60_000) as f64;
            if rb[0] == b'-' { -v } else { v }
        }
    };
    Some(wall - offset_ms)
}

pub use dvhub_types::jsdate::iso_f64 as iso;

/// `resolveInputs()`: Anlagengröße (`userEnergyPricing.totalKwp` oder Summe der sichtbaren Anlagen), Ort.
#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    /// `0`/`NaN` = keine Größe.
    pub kwp: f64,
    /// Rohwerte aus der Konfig (gehen so in die Antwort).
    pub lat: Value,
    pub lon: Value,
}

impl Inputs {
    pub fn usable(&self) -> Option<(f64, f64, f64)> {
        let ok_kwp = self.kwp.is_finite() && self.kwp != 0.0;
        if !ok_kwp || self.lat.is_null() || self.lon.is_null() {
            return None;
        }
        Some((self.kwp, js_num(Some(&self.lat)), js_num(Some(&self.lon))))
    }
}

/// `controlPlantsKwp(forecastPlants(cfg))` (`services/forecast/effective-pv.js`): Summe der `kwp` > 0 aller Anlagen ohne
/// `sizeMissing === true`.
pub fn forecast_plants_kwp(cfg: &Value) -> f64 {
    let Some(arr) = path(cfg, "userEnergyPricing.pvPlants").and_then(Value::as_array) else { return 0.0 };
    arr.iter()
        .filter(|p| get(p, "sizeMissing") != Some(&Value::Bool(true)))
        .map(|p| js_num(Some(get(p, "kwp").unwrap_or(&Value::Null))))
        .filter(|k| k.is_finite() && *k > 0.0)
        .sum()
}

pub fn resolve_inputs(cfg: &Value) -> Inputs {
    let total = path(cfg, "userEnergyPricing.totalKwp").map_or(f64::NAN, |v| js_num(Some(v)));
    let kwp = if total.is_finite() && total != 0.0 { total } else { forecast_plants_kwp(cfg) };
    let pick = |a: &str, b: &str| path(cfg, a).filter(|v| !v.is_null()).or_else(|| path(cfg, b)).cloned().unwrap_or(Value::Null);
    Inputs {
        kwp,
        lat: pick("forecast.location.latitude", "schedule.smallMarketAutomation.location.latitude"),
        lon: pick("forecast.location.longitude", "schedule.smallMarketAutomation.location.longitude"),
    }
}

fn primary_source(cfg: &Value) -> String {
    match path(cfg, "forecast.ghiPrimarySource") {
        Some(v) if js_truthy(Some(v)) => crate::js::to_js_string(Some(v)),
        _ => "measured".into(),
    }
}

fn lookback_days(cfg: &Value) -> f64 {
    let d = path(cfg, "forecast.ghiCalibrationLookbackDays").map_or(f64::NAN, |v| js_num(Some(v)));
    if d.is_finite() && d != 0.0 { d } else { 270.0 }
}

/// Kalibrier-Fenster (`{ calFrom, calTo }` als Datum oder ISO-Zeit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub cal_from: String,
    pub cal_to: String,
}

fn curtailment_json(c: &Curtailment) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("curtailedKwh".into(), num(c.curtailed_kwh));
    m.insert("expectedKwh".into(), num(c.expected_kwh));
    m.insert("negSlots".into(), num(f64::from(c.neg_slots)));
    m.insert("computedSlots".into(), num(f64::from(c.computed_slots)));
    m.insert("fallbackSlots".into(), num(f64::from(c.fallback_slots)));
    m.insert("skippedSlots".into(), num(f64::from(c.skipped_slots)));
    m
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

// ------------------------------------------------------------------------------------------------------- Dienst --

type RunResult = Result<Value, String>;

#[derive(Default)]
struct Runs {
    running: bool,
    queued: Option<(Window, Vec<oneshot::Sender<RunResult>>)>,
}

#[derive(Default)]
struct SizeState {
    /// `None` = noch nicht gemerkt (`undefined`).
    last_tag: Option<Option<String>>,
    last_run_at: Option<tokio::time::Instant>,
    timer: Option<tokio::task::JoinHandle<()>>,
}

type CfgFn = Arc<dyn Fn() -> Value + Send + Sync>;
type NowFn = Arc<dyn Fn() -> f64 + Send + Sync>;
type LogFn = Arc<dyn Fn(&str, Value, Severity) + Send + Sync>;

/// `createCurtailmentService(ctx, { store })`.
pub struct CurtailmentService {
    store: Arc<dyn CurtailmentStore>,
    cfg: CfgFn,
    now_ms: NowFn,
    log: LogFn,
    runs: Mutex<Runs>,
    size: Mutex<SizeState>,
    /// Wartezeit des Anforderers (Node `waitMs`).
    pub wait_ms: u64,
}

impl CurtailmentService {
    pub fn new(store: Arc<dyn CurtailmentStore>, cfg: CfgFn, now_ms: NowFn, log: LogFn) -> Arc<Self> {
        Arc::new(Self { store, cfg, now_ms, log, runs: Mutex::default(), size: Mutex::default(), wait_ms: RECALIBRATE_WAIT_MS })
    }

    pub fn resolve_inputs(&self) -> Inputs {
        resolve_inputs(&(self.cfg)())
    }

    pub fn is_running(&self) -> bool {
        lock(&self.runs).running
    }

    /// `readWindowChunked`: in 14-Tage-Stücken nacheinander lesen.
    async fn read_window_chunked(&self, from_iso: &str, to_iso: &str) -> anyhow::Result<WindowRows> {
        let mut out = WindowRows::default();
        let end = js_date_parse(to_iso).unwrap_or(f64::NAN);
        let mut t = js_date_parse(from_iso).unwrap_or(f64::NAN);
        while t < end {
            let part = self.store.read_window(&iso(t), &iso(end.min(t + READ_CHUNK_DAYS * DAY_MS)), false).await?;
            out.pv.extend(part.pv);
            out.price.extend(part.price);
            out.ghi.extend(part.ghi);
            t += READ_CHUNK_DAYS * DAY_MS;
        }
        Ok(out)
    }

    /// `recalibrateNow({ calFrom, calTo })` – nur über [`Self::run_recalibration`] aufrufen (Einzelsperre).
    pub async fn recalibrate_now(&self, win: &Window) -> anyhow::Result<Value> {
        let cfg = (self.cfg)();
        let inputs = resolve_inputs(&cfg);
        let Some((kwp, lat, lon)) = inputs.usable() else {
            return Ok(json!({"ok": false, "error": "missing_kwp_or_location"}));
        };
        let (Some(from_ms), Some(to_ms)) = (js_date_parse(&win.cal_from), js_date_parse(&win.cal_to)) else {
            return Ok(json!({"ok": false, "error": "invalid_window"}));
        };
        let (from_iso, to_iso) = (iso(from_ms), iso(to_ms));
        let rows = self.read_window_chunked(&from_iso, &to_iso).await?;
        let primary = primary_source(&cfg);
        let (dirty_n, samples, fit) = tokio::task::spawn_blocking(move || {
            let g = build_ghi_index(&rows.ghi, &primary);
            let dirty = build_dirty_days(&rows.price);
            let actual = build_actual_by_ts(&rows.pv);
            let samples = build_samples(&actual, &g, &dirty, kwp, lat, lon);
            let fit = calibrate(&samples, CalOpts::default());
            (dirty.len(), samples, fit)
        })
        .await?;
        let inputs_hash = calibration_inputs_hash(&num(kwp), &samples);
        let stored = stored_inputs_hash(&inputs_hash, kwp);
        let rows: Vec<CalRow> = fit
            .bins
            .values()
            .map(|b| CalRow {
                array_id: b.array_id.clone(),
                month: i64::from(b.month),
                elev_band: i64::from(b.elev_band),
                slope: b.slope,
                sample_count: b.n as i64,
                trusted: b.trusted,
                p_ac_rated: b.p_ac_rated,
                inputs_hash: Some(stored.clone()),
                computed_from: Some(from_iso[..10].to_string()),
                computed_to: Some(to_iso[..10].to_string()),
                updated_at_ms: None,
            })
            .collect();
        if !rows.is_empty() {
            self.store.upsert_calibration_bins(&rows).await?;
        }
        let trusted = rows.iter().filter(|r| r.trusted).count();
        (self.log)(
            "curtail_recalibrate",
            json!({"bins": rows.len(), "trusted": trusted, "samples": samples.len(), "dirtyDays": dirty_n, "kWp": num(kwp)}),
            Severity::Info,
        );
        Ok(json!({
            "ok": true, "kWp": num(kwp), "lat": inputs.lat, "lon": inputs.lon, "inputsHash": inputs_hash,
            "sampleCount": samples.len(), "dirtyDayCount": dirty_n,
            "binCount": rows.len(), "trustedBins": trusted,
            "pAcRated": opt_num(fit.p_ac_rated_by_array.get(ARRAY_ID).copied()),
        }))
    }

    /// `runRecalibration(win, { strict })`: ein Lauf zur Zeit, höchstens einer vorgemerkt; `strict` mit anderem
    /// vorgemerkten Fenster → `recalibration_busy`. Ein Fehler gibt die Sperre frei (`Err` = Node-Ablehnung).
    pub async fn run_recalibration(self: &Arc<Self>, win: Window, strict: bool) -> RunResult {
        let rx = {
            let mut r = lock(&self.runs);
            let (tx, rx) = oneshot::channel();
            if !r.running {
                r.running = true;
                Arc::clone(self).spawn_run(win, vec![tx]);
            } else if let Some((qw, waiters)) = r.queued.as_mut() {
                if strict && *qw != win {
                    return Ok(json!({"ok": false, "error": "recalibration_busy"}));
                }
                waiters.push(tx);
            } else {
                r.queued = Some((win, vec![tx]));
            }
            rx
        };
        rx.await.unwrap_or_else(|_| Err("recalibration_aborted".into()))
    }

    fn spawn_run(self: Arc<Self>, win: Window, waiters: Vec<oneshot::Sender<RunResult>>) {
        tokio::spawn(async move {
            let (mut win, mut waiters) = (win, waiters);
            loop {
                let res = self.recalibrate_now(&win).await.map_err(|e| e.to_string());
                for w in waiters.drain(..) {
                    let _ = w.send(res.clone());
                }
                let mut r = lock(&self.runs);
                match r.queued.take() {
                    Some((w, ws)) => {
                        win = w;
                        waiters = ws;
                    }
                    None => {
                        r.running = false;
                        break;
                    }
                }
            }
        });
    }

    /// `requester.inProcess(win, opts)`: bis `wait_ms` auf das Ergebnis warten, danach `{ok:true, running:true}`. Ein
    /// Fehler (auch nach der Bestätigung) landet im Protokoll.
    pub async fn request(self: &Arc<Self>, win: Window, strict: bool) -> RunResult {
        let (tx, rx) = oneshot::channel();
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let r = me.run_recalibration(win, strict).await;
            if let Err(e) = &r {
                (me.log)("curtail_recalibrate_error", json!({"error": e}), Severity::Error);
            }
            let _ = tx.send(r);
        });
        tokio::select! {
            r = rx => r.unwrap_or_else(|_| Err("recalibration_aborted".into())),
            () = tokio::time::sleep(Duration::from_millis(self.wait_ms)) => Ok(json!({"ok": true, "running": true})),
        }
    }

    /// `defaultWindow()`: die letzten `ghiCalibrationLookbackDays` (270) Tage bis heute.
    pub fn default_window(&self) -> Window {
        let days = lookback_days(&(self.cfg)());
        let t = (self.now_ms)();
        Window { cal_from: iso(t - days * DAY_MS)[..10].to_string(), cal_to: iso(t)[..10].to_string() }
    }

    /// `noteConfigChanged()`: Größe gemerkt → bei Änderung 60 s nach der letzten Änderung neu kalibrieren, höchstens
    /// alle 10 min. Erster Aufruf merkt nur.
    pub fn note_config_changed(self: &Arc<Self>) -> bool {
        let tag = calibration_kwp_tag(self.resolve_inputs().kwp);
        let mut s = lock(&self.size);
        match &s.last_tag {
            None => {
                s.last_tag = Some(tag);
                return false;
            }
            Some(t) if *t == tag => return false,
            Some(_) => {}
        }
        s.last_tag = Some(tag.clone());
        if tag.is_none() {
            return false;
        }
        drop(s);
        self.schedule_size_run(RECALIBRATE_AFTER_SIZE_CHANGE_MS);
        true
    }

    fn schedule_size_run(self: &Arc<Self>, delay_ms: u64) {
        let me = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut delay = delay_ms;
            loop {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let now = tokio::time::Instant::now();
                let mut s = lock(&me.size);
                let wait = s.last_run_at.map_or(0, |at| {
                    let next = at + Duration::from_millis(RECALIBRATE_SIZE_MIN_GAP_MS);
                    next.saturating_duration_since(now).as_millis() as u64
                });
                if wait > 0 {
                    delay = wait;
                    continue;
                }
                s.last_run_at = Some(now);
                s.timer = None;
                break;
            }
            // Der Lauf selbst hängt nicht mehr am Zeitgeber (eine neue Änderung bricht ihn nicht ab).
            let me2 = Arc::clone(&me);
            tokio::spawn(async move {
                let win = me2.default_window();
                match me2.run_recalibration(win, false).await {
                    Ok(r) => (me2.log)(
                        "curtail_recalibrate_size_change",
                        json!({"ok": get(&r, "ok") == Some(&Value::Bool(true)), "kWp": get(&r, "kWp").cloned().unwrap_or(Value::Null),
                               "error": get(&r, "error").cloned().unwrap_or(Value::Null)}),
                        Severity::Info,
                    ),
                    Err(e) => (me2.log)("curtail_recalibrate_error", json!({"error": e}), Severity::Error),
                }
            });
        });
        let mut s = lock(&self.size);
        if let Some(old) = s.timer.replace(task) {
            old.abort();
        }
    }

    /// `stop()`: Zeitgeber der Größenänderung beenden.
    pub fn stop(&self) {
        if let Some(t) = lock(&self.size).timer.take() {
            t.abort();
        }
    }

    /// `computeForRange({ from, to, sections, cache })`.
    pub async fn compute_for_range(
        &self,
        from: &str,
        to: &str,
        sections: Option<&[Section]>,
        cache: Option<&dyn SectionCache>,
    ) -> anyhow::Result<Value> {
        let cfg = (self.cfg)();
        let inputs = resolve_inputs(&cfg);
        let Some((kwp, lat, lon)) = inputs.usable() else {
            return Ok(json!({"ok": false, "error": "missing_kwp_or_location"}));
        };
        let primary = primary_source(&cfg);
        let all = self.store.calibration_bins(ARRAY_ID).await?;
        let gen_rows: Vec<BinRow> =
            all.iter().map(|r| BinRow { inputs_hash: r.inputs_hash.clone(), updated_at_ms: r.updated_at_ms }).collect();
        let bin_rows: Vec<&CalRow> = latest_generation_bins(&gen_rows).into_iter().map(|i| &all[i]).collect();
        let (ok, calibrated) = calibration_matches_kwp(bin_rows.iter().map(|r| r.inputs_hash.as_deref()), kwp);
        if !ok {
            return Ok(json!({"ok": false, "error": "calibration_kwp_mismatch", "kWp": num(kwp), "calibratedKwp": opt_num(calibrated)}));
        }
        let mut bins: OrdMap<Bin> = OrdMap::default();
        let mut p_ac_rated = None;
        for r in &bin_rows {
            let (month, band) = (r.month as u32, r.elev_band as i32);
            bins.insert(
                &bin_key(ARRAY_ID, month, band),
                Bin {
                    array_id: ARRAY_ID.into(),
                    month,
                    elev_band: band,
                    slope: r.slope,
                    n: r.sample_count.max(0) as usize,
                    trusted: r.trusted,
                    p_ac_rated: None,
                },
            );
            if r.p_ac_rated.is_some() {
                p_ac_rated = r.p_ac_rated;
            }
        }
        let bins = Arc::new(bins);
        let compute_window = |f: String, t: String| {
            let bins = Arc::clone(&bins);
            let primary = primary.clone();
            async move {
                let rows = self.store.read_window(&f, &t, true).await?;
                let c = tokio::task::spawn_blocking(move || {
                    let g = build_ghi_index(&rows.ghi, &primary);
                    compute_curtailment_raw(&rows.price, &build_actual_by_ts(&rows.pv), &g, &bins, p_ac_rated, kwp, lat, lon)
                })
                .await?;
                anyhow::Ok(c)
            }
        };
        let from_ms = js_date_parse(from).ok_or_else(|| anyhow::anyhow!("Invalid time value"))?;
        let to_ms = js_date_parse(to).ok_or_else(|| anyhow::anyhow!("Invalid time value"))?;
        let (from_iso, to_iso) = (iso(from_ms), iso(to_ms));
        let mut parts: Vec<Curtailment> = Vec::new();
        let mut live_from = from_iso.clone();
        let cached = match (sections, cache) {
            (Some(s), Some(_)) => usable_sections(s, &from_iso, &to_iso),
            _ => Vec::new(),
        };
        if let (false, Some(cache)) = (cached.is_empty(), cache) {
            let attempt: anyhow::Result<(Vec<Curtailment>, String)> = async {
                let bounds: Vec<String> =
                    std::iter::once(cached[0].start_utc.clone()).chain(cached.iter().map(|s| s.end_utc.clone())).collect();
                let weather = self.store.weather_fingerprints(&bounds).await?;
                let mut rows: Vec<Value> = bin_rows
                    .iter()
                    .map(|r| json!([r.month, r.elev_band, opt_num(r.slope), r.sample_count, r.trusted, opt_num(r.p_ac_rated)]))
                    .collect();
                rows.sort_by_key(|x| (x[0].as_i64().unwrap_or(0), x[1].as_i64().unwrap_or(0)));
                let mut base = Map::new();
                base.insert("v".into(), CURTAIL_CACHE_VERSION.into());
                base.insert("kWp".into(), num(kwp));
                base.insert("lat".into(), inputs.lat.clone());
                base.insert("lon".into(), inputs.lon.clone());
                base.insert("primary".into(), primary.clone().into());
                base.insert("pAcRated".into(), opt_num(p_ac_rated));
                base.insert("bins".into(), Value::Array(rows));
                let base = sha256_hex(&Value::Object(base).to_string());
                let entries = cache.get(CURTAIL_CACHE_PREFIX).await?;
                let mut out = Vec::new();
                let mut live = from_iso.clone();
                for (i, sec) in cached.iter().enumerate() {
                    let key = format!("{CURTAIL_CACHE_PREFIX}{}|{}", sec.start_utc, sec.end_utc);
                    let fp = sha256_hex(&format!("{base}|{}|{}", sec.data_fp, weather.get(i).map_or("", String::as_str)));
                    let part = entries.get(&key).filter(|(efp, _)| *efp == fp).and_then(|(_, payload)| part_from_payload(payload));
                    let part = match part {
                        Some(p) => p,
                        None => {
                            let p = compute_window(sec.start_utc.clone(), sec.end_utc.clone()).await?;
                            let payload = Value::Object(curtailment_json(&p)).to_string().into_bytes();
                            let _ = cache.put(&key, &fp, payload).await;
                            p
                        }
                    };
                    out.push(part);
                    live = sec.end_utc.clone();
                }
                Ok((out, live))
            }
            .await;
            if let Ok((p, live)) = attempt {
                parts = p;
                live_from = live;
            }
        }
        if js_date_parse(&live_from).unwrap_or(f64::NAN) < to_ms {
            parts.push(compute_window(live_from, to_iso.clone()).await?);
        }
        let mut sum = Curtailment::default();
        for p in &parts {
            sum.curtailed_kwh += p.curtailed_kwh;
            sum.expected_kwh += p.expected_kwh;
            sum.neg_slots += p.neg_slots;
            sum.computed_slots += p.computed_slots;
            sum.fallback_slots += p.fallback_slots;
            sum.skipped_slots += p.skipped_slots;
        }
        sum.curtailed_kwh = round2(sum.curtailed_kwh);
        sum.expected_kwh = round2(sum.expected_kwh);
        let mut m = Map::new();
        m.insert("ok".into(), true.into());
        m.insert("from".into(), from_iso.into());
        m.insert("to".into(), to_iso.into());
        m.insert("kWp".into(), num(kwp));
        m.extend(curtailment_json(&sum));
        Ok(Value::Object(m))
    }
}

/// Abgelegter Monat: alle sechs Summen müssen endliche Zahlen sein, sonst neu rechnen.
fn part_from_payload(payload: &[u8]) -> Option<Curtailment> {
    let v: Value = serde_json::from_slice(payload).ok()?;
    let f = |k: &str| get(&v, k).and_then(Value::as_f64).filter(|x| x.is_finite());
    let vals: Vec<f64> = CURTAIL_SUM_KEYS.iter().map(|k| f(k)).collect::<Option<_>>()?;
    Some(Curtailment {
        curtailed_kwh: vals[0],
        expected_kwh: vals[1],
        neg_slots: vals[2] as u32,
        computed_slots: vals[3] as u32,
        fallback_slots: vals[4] as u32,
        skipped_slots: vals[5] as u32,
    })
}

/// `usableSections`: abgeschlossene Monate am Anfang des Fensters, lückenlos.
pub fn usable_sections(sections: &[Section], from_iso: &str, to_iso: &str) -> Vec<Section> {
    let mut out = Vec::new();
    let Some(mut cursor) = js_date_parse(from_iso) else { return out };
    let to = js_date_parse(to_iso).unwrap_or(f64::NAN);
    for sec in sections {
        let (Some(s0), Some(s1)) = (js_date_parse(&sec.start_utc), js_date_parse(&sec.end_utc)) else { break };
        if s0 != cursor || s1 <= s0 || s1 > to || sec.data_fp.is_empty() {
            break;
        }
        out.push(Section { start_utc: iso(s0), end_utc: iso(s1), data_fp: sec.data_fp.clone() });
        cursor = s1;
    }
    out
}

// ------------------------------------------------------------------------------------------- Bus und Dienst --

/// Befehle am Bus-Ziel [`BUS_TARGET`]:
/// * `curtailment_request` `{calFrom, calTo, strict}` – Route: wie `inProcess` (9 s, dann `running`).
/// * `curtailment_recalibrate` `{calFrom?, calTo?}` – Tageslauf (`dvhub-forecast`): wartet auf das Ergebnis, ohne Fenster das
///   Vorgabe-Fenster (`ctx.curtailmentService.recalibrate`).
/// * `curtailment_compute` `{from, to}` – Vorschau/Historie (`dvhub-history`) ohne Monatsablage.
pub async fn handle_command(svc: &Arc<CurtailmentService>, cmd: &Command) -> CommandReply {
    handle_command_with(svc, cmd, None).await
}

/// Monatsablage des Ports `history_cache` (`dvhub-history`) als [`SectionCache`] des Dienstes.
struct PortCache(Arc<dyn dvhub_core::ports::HistoryCache>);

#[async_trait]
impl SectionCache for PortCache {
    async fn get(&self, prefix: &str) -> anyhow::Result<HashMap<String, (String, Vec<u8>)>> {
        self.0.get(prefix).await.map_err(|e| anyhow::anyhow!(e))
    }
    async fn put(&self, key: &str, fingerprint: &str, payload: Vec<u8>) -> anyhow::Result<()> {
        self.0.put(key, fingerprint, payload).await.map_err(|e| anyhow::anyhow!(e))
    }
}

/// `{startUtc, endUtc, dataFp}`-Liste des Befehls (Node `sections`); `None` ohne Liste.
fn sections_of(p: &Value) -> Option<Vec<Section>> {
    let list = get(p, "sections")?.as_array()?;
    let text = |v: &Value, k: &str| get(v, k).map(|x| crate::js::to_js_string(Some(x))).unwrap_or_default();
    Some(list.iter().map(|v| Section { start_utc: text(v, "startUtc"), end_utc: text(v, "endUtc"), data_fp: text(v, "dataFp") }).collect())
}

/// Wie [`handle_command`], mit der Monatsablage der Historie für `curtailment_compute` (`cache` = Port, wenn da).
pub async fn handle_command_with(
    svc: &Arc<CurtailmentService>,
    cmd: &Command,
    cache: Option<Arc<dyn dvhub_core::ports::HistoryCache>>,
) -> CommandReply {
    let p = &cmd.payload;
    let s = |k: &str| get(p, k).map(|v| crate::js::to_js_string(Some(v))).unwrap_or_default();
    let fail = |e: String| CommandError::Rejected { status: 500, error: e, detail: None };
    match cmd.name.as_str() {
        "curtailment_request" => {
            let win = Window { cal_from: s("calFrom"), cal_to: s("calTo") };
            svc.request(win, get(p, "strict") == Some(&Value::Bool(true))).await.map_err(fail)
        }
        "curtailment_recalibrate" => {
            let win =
                if get(p, "calFrom").is_some() { Window { cal_from: s("calFrom"), cal_to: s("calTo") } } else { svc.default_window() };
            svc.run_recalibration(win, false).await.map_err(fail)
        }
        "curtailment_compute" => {
            // Node `computeForRange({ from, to, sections, cache })`: Abschnitte nur zusammen mit der Ablage.
            let cache = cache.filter(|c| c.available()).map(PortCache);
            let sections = sections_of(p);
            let (secs, cache) = match (sections.as_deref(), cache.as_ref()) {
                (Some(secs), Some(c)) => (Some(secs), Some(c as &dyn SectionCache)),
                _ => (None, None),
            };
            svc.compute_for_range(&s("from"), &s("to"), secs, cache).await.map_err(|e| fail(e.to_string()))
        }
        other => Err(CommandError::UnknownCommand(other.into())),
    }
}

/// Dienst `curtailment`: Speicher aus `ctx.db` (sonst [`NoStore`]), Bus-Ziel, Größenänderung über die Konfig.
#[derive(Default)]
pub struct CurtailmentServiceRunner {
    store: Mutex<Option<Arc<dyn CurtailmentStore>>>,
    svc: Mutex<Option<Arc<CurtailmentService>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl CurtailmentServiceRunner {
    /// Mit fest vorgegebenem Speicher (Tests, Prüfstand).
    pub fn with_store(store: Arc<dyn CurtailmentStore>) -> Self {
        Self { store: Mutex::new(Some(store)), ..Self::default() }
    }
    pub fn service(&self) -> Option<Arc<CurtailmentService>> {
        lock(&self.svc).clone()
    }
}

#[async_trait]
impl dvhub_core::Service for CurtailmentServiceRunner {
    fn name(&self) -> &'static str {
        "curtailment"
    }
    async fn start(self: Arc<Self>, ctx: dvhub_core::Ctx) -> anyhow::Result<()> {
        let store: Arc<dyn CurtailmentStore> = match (lock(&self.store).clone(), ctx.db.clone()) {
            (Some(s), _) => s,
            (None, Some(db)) => Arc::new(PgStore { db }),
            (None, None) => Arc::new(NoStore),
        };
        let (c1, c2, c3) = (ctx.clone(), ctx.clone(), ctx.clone());
        let svc = CurtailmentService::new(
            store,
            Arc::new(move || c1.config.effective().to_value()),
            Arc::new(move || c2.clock.now_ms() as f64),
            Arc::new(move |e: &str, d: Value, sev: Severity| c3.events.push(e, d, sev)),
        );
        svc.note_config_changed(); // Ausgangsgröße merken
        let mut inbox = ctx.bus.register(BUS_TARGET, 16)?;
        let s1 = Arc::clone(&svc);
        let bus_task = tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                let s = Arc::clone(&s1);
                let cache = ctx.ports.history_cache.get();
                tokio::spawn(async move {
                    let Envelope { cmd, .. } = &env;
                    let r = handle_command_with(&s, cmd, Some(cache)).await;
                    env.respond(r);
                });
            }
        });
        let mut rx = ctx.config.subscribe();
        let s2 = Arc::clone(&svc);
        let cfg_task = tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                s2.note_config_changed();
            }
        });
        lock(&self.tasks).extend([bus_task, cfg_task]);
        *lock(&self.svc) = Some(svc);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(s) = lock(&self.svc).take() {
            s.stop();
        }
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
    }
}

// --------------------------------------------------------------------------------------------------- Speicher --

/// Ohne Datenbank: jeder Zugriff scheitert (Node: Pool nicht bereit → 500 der Route).
pub struct NoStore;

#[async_trait]
impl CurtailmentStore for NoStore {
    async fn read_window(&self, _f: &str, _t: &str, _fc: bool) -> anyhow::Result<WindowRows> {
        anyhow::bail!("db_unavailable")
    }
    async fn upsert_calibration_bins(&self, _rows: &[CalRow]) -> anyhow::Result<()> {
        anyhow::bail!("db_unavailable")
    }
    async fn calibration_bins(&self, _a: &str) -> anyhow::Result<Vec<CalRow>> {
        anyhow::bail!("db_unavailable")
    }
    async fn weather_fingerprints(&self, _b: &[String]) -> anyhow::Result<Vec<String>> {
        anyhow::bail!("db_unavailable")
    }
}

/// PostgreSQL über `ctx.db`. SQL wie Node (`readWindow`, `weatherFingerprints`, `forecast-store.js`); Zeiten
/// gehen als Text hinein (`::text::timestamptz`) und kommen als Epoch-ms heraus (kein chrono nötig).
pub struct PgStore {
    pub db: dvhub_core::Db,
}

const SQL_PV: &str = "SELECT (EXTRACT(EPOCH FROM slot_start_utc) * 1000)::float8 AS ts, value_num::float8 AS v FROM energy_slots_15m
   WHERE series_key='pv_total_w' AND source_kind IN ('local_live','vrm_import')
     AND slot_start_utc >= $1::text::timestamptz AND slot_start_utc < $2::text::timestamptz
   ORDER BY slot_start_utc ASC, source_kind ASC";
const SQL_PRICE: &str = "SELECT (EXTRACT(EPOCH FROM ts_utc) * 1000)::float8 AS ts, value_num::float8 AS v FROM timeseries_samples
   WHERE series_key='price_ct_kwh' AND value_num IS NOT NULL
     AND ts_utc >= $1::text::timestamptz AND ts_utc < $2::text::timestamptz ORDER BY ts_utc ASC";
const SQL_GHI: &str = "SELECT (EXTRACT(EPOCH FROM ts_utc) * 1000)::float8 AS ts, ghi_wm2::float8 AS ghi, temperature_c::float8 AS temp,
          source, resolution_seconds::float8 AS res FROM weather_observed
   WHERE ts_utc >= $1::text::timestamptz AND ts_utc < $2::text::timestamptz ORDER BY ts_utc ASC";
const SQL_FORECAST: &str =
    "SELECT (EXTRACT(EPOCH FROM ts_utc) * 1000)::float8 AS ts, ghi_wm2::float8 AS ghi, temperature_c::float8 AS temp,
          provider FROM weather_forecasts
   WHERE ghi_wm2 IS NOT NULL AND ts_utc >= $1::text::timestamptz AND ts_utc < $2::text::timestamptz ORDER BY ts_utc ASC";
const SQL_BINS: &str = "SELECT array_id, month::int4 AS month, elev_band::int4 AS elev_band, slope::float8 AS slope,
          sample_count::int8 AS sample_count, trusted, p_ac_rated::float8 AS p_ac_rated, inputs_hash, computed_from, computed_to,
          (EXTRACT(EPOCH FROM updated_at) * 1000)::float8 AS updated_ms
   FROM pv_calibration WHERE array_id = $1 ORDER BY month, elev_band";
const SQL_FP_OBS: &str = "SELECT width_bucket(ts_utc, $1::text[]::timestamptz[]) AS section, COUNT(*)::bigint AS n,
          md5(string_agg(concat_ws(':', (EXTRACT(EPOCH FROM ts_utc) * 1000)::bigint, COALESCE(ghi_wm2::text, '~'), COALESCE(temperature_c::text, '~'), COALESCE(source, '~'), COALESCE(resolution_seconds::text, '~')),
                         ',' ORDER BY ts_utc, source)) AS h
     FROM weather_observed WHERE ts_utc >= $2::text::timestamptz AND ts_utc < $3::text::timestamptz GROUP BY 1";
const SQL_FP_FC: &str = "SELECT width_bucket(ts_utc, $1::text[]::timestamptz[]) AS section, COUNT(*)::bigint AS n,
          md5(string_agg(concat_ws(':', (EXTRACT(EPOCH FROM ts_utc) * 1000)::bigint, COALESCE(ghi_wm2::text, '~'), COALESCE(temperature_c::text, '~'), COALESCE(provider, '~')),
                         ',' ORDER BY ts_utc, provider)) AS h
     FROM weather_forecasts WHERE ghi_wm2 IS NOT NULL AND ts_utc >= $2::text::timestamptz AND ts_utc < $3::text::timestamptz GROUP BY 1";

impl PgStore {
    async fn conn(&self) -> anyhow::Result<deadpool_postgres::Object> {
        self.db.conn().await.map_err(|e| anyhow::anyhow!("{e}"))
    }
}

#[async_trait]
impl CurtailmentStore for PgStore {
    async fn read_window(&self, from_iso: &str, to_iso: &str, include_forecast: bool) -> anyhow::Result<WindowRows> {
        let c = self.conn().await?;
        let (f, t) = (from_iso.to_string(), to_iso.to_string());
        let pv = c.query(SQL_PV, &[&f, &t]).await?;
        let price = c.query(SQL_PRICE, &[&f, &t]).await?;
        let ghi = c.query(SQL_GHI, &[&f, &t]).await?;
        let mut out = WindowRows {
            pv: pv.iter().map(|r| (r.get::<_, f64>("ts"), r.get::<_, Option<f64>>("v").unwrap_or(0.0))).collect(),
            price: price.iter().map(|r| (r.get::<_, f64>("ts"), r.get::<_, f64>("v"))).collect(),
            ghi: ghi
                .iter()
                .map(|r| GhiRow {
                    ts: r.get("ts"),
                    ghi: r.get("ghi"),
                    temp: r.get("temp"),
                    source: r.get("source"),
                    resolution_seconds: r.get("res"),
                })
                .collect(),
        };
        if include_forecast {
            for r in c.query(SQL_FORECAST, &[&f, &t]).await? {
                let provider: Option<String> = r.get("provider");
                out.ghi.push(GhiRow {
                    ts: r.get("ts"),
                    ghi: r.get("ghi"),
                    temp: r.get("temp"),
                    source: format!("forecast:{}", provider.filter(|p| !p.is_empty()).unwrap_or_else(|| "open_meteo".into())),
                    resolution_seconds: None,
                });
            }
        }
        Ok(out)
    }

    async fn upsert_calibration_bins(&self, rows: &[CalRow]) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        type P = Box<dyn tokio_postgres::types::ToSql + Sync + Send>;
        let mut groups = Vec::new();
        let mut params: Vec<P> = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let o = i * 10;
            groups.push(format!(
                "(${}, ${}, ${}, ${}, ${}, ${}, ${}, ${}, ${}, ${})",
                o + 1,
                o + 2,
                o + 3,
                o + 4,
                o + 5,
                o + 6,
                o + 7,
                o + 8,
                o + 9,
                o + 10
            ));
            params.push(Box::new(r.array_id.clone()));
            params.push(Box::new(r.month as i16));
            params.push(Box::new(r.elev_band as i16));
            params.push(Box::new(r.slope));
            params.push(Box::new(r.sample_count as i32));
            params.push(Box::new(r.trusted));
            params.push(Box::new(r.p_ac_rated));
            params.push(Box::new(r.inputs_hash.clone()));
            params.push(Box::new(r.computed_from.clone()));
            params.push(Box::new(r.computed_to.clone()));
        }
        let sql = format!(
            "INSERT INTO pv_calibration (array_id, month, elev_band, slope, sample_count, trusted, p_ac_rated, inputs_hash, computed_from, computed_to)
      VALUES {}
      ON CONFLICT (array_id, month, elev_band) DO UPDATE SET
        slope = EXCLUDED.slope, sample_count = EXCLUDED.sample_count, trusted = EXCLUDED.trusted,
        p_ac_rated = EXCLUDED.p_ac_rated, inputs_hash = EXCLUDED.inputs_hash,
        computed_from = EXCLUDED.computed_from, computed_to = EXCLUDED.computed_to, updated_at = NOW()",
            groups.join(", ")
        );
        let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            params.iter().map(|p| p.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync)).collect();
        self.conn().await?.execute(sql.as_str(), &refs).await?;
        Ok(())
    }

    async fn calibration_bins(&self, array_id: &str) -> anyhow::Result<Vec<CalRow>> {
        let a = array_id.to_string();
        let rows = self.conn().await?.query(SQL_BINS, &[&a]).await?;
        Ok(rows
            .iter()
            .map(|r| CalRow {
                array_id: r.get("array_id"),
                month: i64::from(r.get::<_, i32>("month")),
                elev_band: i64::from(r.get::<_, i32>("elev_band")),
                slope: r.get("slope"),
                sample_count: r.get("sample_count"),
                trusted: r.get("trusted"),
                p_ac_rated: r.get("p_ac_rated"),
                inputs_hash: r.get("inputs_hash"),
                computed_from: r.get("computed_from"),
                computed_to: r.get("computed_to"),
                updated_at_ms: r.get("updated_ms"),
            })
            .collect())
    }

    async fn weather_fingerprints(&self, bounds: &[String]) -> anyhow::Result<Vec<String>> {
        let c = self.conn().await?;
        let b: Vec<String> = bounds.to_vec();
        let (first, last) = (bounds.first().cloned().unwrap_or_default(), bounds.last().cloned().unwrap_or_default());
        let by_section = |rows: Vec<tokio_postgres::Row>| -> HashMap<i64, String> {
            rows.iter()
                .map(|r| {
                    let h: Option<String> = r.get("h");
                    (i64::from(r.get::<_, i32>("section")), format!("{}|{}", r.get::<_, i64>("n"), h.unwrap_or_else(|| "null".into())))
                })
                .collect()
        };
        let o = by_section(c.query(SQL_FP_OBS, &[&b, &first, &last]).await?);
        let f = by_section(c.query(SQL_FP_FC, &[&b, &first, &last]).await?);
        Ok((1..bounds.len() as i64)
            .map(|i| format!("{}#{}", o.get(&i).map_or("0", String::as_str), f.get(&i).map_or("0", String::as_str)))
            .collect())
    }
}

/// Speicher im Arbeitsspeicher mit derselben Ordnung wie die SQL-Abfragen (Tests, Prüfstand).
#[derive(Default)]
pub struct MemStore {
    /// (ts, source_kind, Wert) aus `energy_slots_15m` (`pv_total_w`).
    pub pv: Mutex<Vec<(f64, String, Option<f64>)>>,
    pub price: Mutex<Vec<(f64, Option<f64>)>>,
    pub observed: Mutex<Vec<GhiRow>>,
    /// (ts, GHI, Temperatur, Anbieter) aus `weather_forecasts`.
    pub forecasts: Mutex<Vec<(f64, Option<f64>, Option<f64>, String)>>,
    pub bins: Mutex<Vec<CalRow>>,
    /// Anzahl `read_window`-Aufrufe.
    pub reads: Mutex<usize>,
    /// Nächste `n` Lesezugriffe scheitern.
    pub fail_reads: Mutex<usize>,
    /// Wenn gesetzt: jeder Lesezugriff wartet auf ein Signal (Einzelsperre prüfen).
    pub gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// Uhr für `updated_at`.
    pub clock_ms: Mutex<f64>,
}

#[async_trait]
impl CurtailmentStore for MemStore {
    async fn read_window(&self, from_iso: &str, to_iso: &str, include_forecast: bool) -> anyhow::Result<WindowRows> {
        let gate = lock(&self.gate).clone();
        if let Some(g) = gate {
            g.acquire().await?.forget();
        }
        *lock(&self.reads) += 1;
        {
            let mut f = lock(&self.fail_reads);
            if *f > 0 {
                *f -= 1;
                anyhow::bail!("lesefehler (test)");
            }
        }
        let (a, b) = (js_date_parse(from_iso).unwrap_or(f64::NAN), js_date_parse(to_iso).unwrap_or(f64::NAN));
        let inr = |t: f64| t >= a && t < b;
        let mut pv: Vec<_> = lock(&self.pv).iter().filter(|r| inr(r.0)).cloned().collect();
        pv.sort_by(|x, y| x.0.total_cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
        let mut price: Vec<(f64, f64)> = lock(&self.price).iter().filter(|r| inr(r.0)).filter_map(|r| r.1.map(|v| (r.0, v))).collect();
        price.sort_by(|x, y| x.0.total_cmp(&y.0));
        let mut ghi: Vec<GhiRow> = lock(&self.observed).iter().filter(|r| inr(r.ts)).cloned().collect();
        ghi.sort_by(|x, y| x.ts.total_cmp(&y.ts));
        if include_forecast {
            let mut fc: Vec<_> = lock(&self.forecasts).iter().filter(|r| inr(r.0) && r.1.is_some()).cloned().collect();
            fc.sort_by(|x, y| x.0.total_cmp(&y.0));
            ghi.extend(fc.into_iter().map(|(ts, g, t, p)| GhiRow {
                ts,
                ghi: g,
                temp: t,
                source: format!("forecast:{p}"),
                resolution_seconds: None,
            }));
        }
        Ok(WindowRows { pv: pv.into_iter().map(|(t, _, v)| (t, v.unwrap_or(0.0))).collect(), price, ghi })
    }

    async fn upsert_calibration_bins(&self, rows: &[CalRow]) -> anyhow::Result<()> {
        let now = {
            let mut c = lock(&self.clock_ms);
            *c += 1.0;
            *c
        };
        let mut bins = lock(&self.bins);
        for r in rows {
            let mut r = r.clone();
            r.updated_at_ms = Some(now);
            match bins.iter_mut().find(|b| b.array_id == r.array_id && b.month == r.month && b.elev_band == r.elev_band) {
                Some(b) => *b = r,
                None => bins.push(r),
            }
        }
        Ok(())
    }

    async fn calibration_bins(&self, array_id: &str) -> anyhow::Result<Vec<CalRow>> {
        let mut v: Vec<CalRow> = lock(&self.bins).iter().filter(|b| b.array_id == array_id).cloned().collect();
        v.sort_by_key(|b| (b.month, b.elev_band));
        Ok(v)
    }

    async fn weather_fingerprints(&self, bounds: &[String]) -> anyhow::Result<Vec<String>> {
        let ms: Vec<f64> = bounds.iter().map(|b| js_date_parse(b).unwrap_or(f64::NAN)).collect();
        let obs = lock(&self.observed).clone();
        let fc = lock(&self.forecasts).clone();
        Ok(ms
            .windows(2)
            .map(|w| {
                let o: Vec<String> = obs
                    .iter()
                    .filter(|r| r.ts >= w[0] && r.ts < w[1])
                    .map(|r| format!("{}:{:?}:{:?}:{}:{:?}", r.ts, r.ghi, r.temp, r.source, r.resolution_seconds))
                    .collect();
                let f: Vec<String> = fc.iter().filter(|r| r.0 >= w[0] && r.0 < w[1] && r.1.is_some()).map(|r| format!("{r:?}")).collect();
                let part = |v: &[String]| if v.is_empty() { "0".to_string() } else { format!("{}|{}", v.len(), sha256_hex(&v.join(","))) };
                format!("{}#{}", part(&o), part(&f))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datum_wie_date_parse() {
        assert_eq!(js_date_parse("2026-01-01"), Some(1_767_225_600_000.0));
        assert_eq!(js_date_parse("2026-01-01T00:00:00.000Z"), Some(1_767_225_600_000.0));
        assert_eq!(js_date_parse("2026-01-01T01:00:00+01:00"), Some(1_767_225_600_000.0));
        // Ohne Zone: Ortszeit (Winter +1 h, Sommer +2 h).
        assert_eq!(js_date_parse("2026-01-01T01:00"), Some(1_767_225_600_000.0));
        assert_eq!(js_date_parse("2026-07-01T02:00:00"), js_date_parse("2026-07-01T00:00:00Z"));
        assert_eq!(js_date_parse("2026-02-30"), None);
        assert_eq!(js_date_parse("gestern"), None);
        assert_eq!(js_date_parse("2026-01-01T00:00:00.5Z"), Some(1_767_225_600_500.0));
    }

    /// Befund P2 03-aktoren (Node 22, TZ=Europe/Berlin): bei der doppelten Stunde der Winterzeitumstellung gilt die frühere
    /// Instanz; ein Versatz außerhalb 00–23 h / 00–59 min oder mit Nicht-Ziffern ist ungültig.
    #[test]
    fn mehrdeutige_ortszeit_und_ungueltige_versaetze_wie_node() {
        assert_eq!(js_date_parse("2026-10-25T02:30"), Some(1_792_888_200_000.0)); // 00:30Z
        assert_eq!(js_date_parse("2026-10-25T02:30:00"), js_date_parse("2026-10-25T00:30:00Z"));
        assert_eq!(js_date_parse("2026-10-25T03:00:00"), js_date_parse("2026-10-25T02:00:00Z"));
        assert_eq!(js_date_parse("2026-03-29T02:30"), js_date_parse("2026-03-29T01:30:00Z"), "Lücke: eine Stunde weiter");
        for bad in ["+25:99", "+24:00", "+23:60", "+1 :00", "+0a:00", "++1:00"] {
            assert_eq!(js_date_parse(&format!("2026-10-25T12:00:00{bad}")), None, "{bad}");
        }
        assert_eq!(js_date_parse("2026-10-25T12:00:00+23:59"), js_date_parse("2026-10-24T12:01:00Z"));
    }

    #[test]
    fn eingaben_wie_resolve_inputs() {
        let cfg = json!({"userEnergyPricing": {"pvPlants": [{"kwp": 18}, {"kwp": "9"}, {"kwp": 5, "sizeMissing": true}]},
                          "schedule": {"smallMarketAutomation": {"location": {"latitude": 52.5, "longitude": 13.4}}}});
        let i = resolve_inputs(&cfg);
        assert_eq!(i.usable(), Some((27.0, 52.5, 13.4)));
        let cfg = json!({"userEnergyPricing": {"totalKwp": 24.2}, "forecast": {"location": {"latitude": 50, "longitude": null}}});
        assert_eq!(resolve_inputs(&cfg).usable(), None, "Länge fehlt");
        assert_eq!(resolve_inputs(&json!({})).usable(), None);
    }
}
