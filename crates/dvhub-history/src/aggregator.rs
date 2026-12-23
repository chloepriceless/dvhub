//! Diagramm-Karten der Historie – `services/history-viz/aggregator.js` @84694cce (`/api/history/viz/*`, 16 Karten).
//!
//! Aufbau wie Node: Prüfung (`validate`), Zwischenspeicher je `card:view:date` (5 min, laufender Zeitraum 45 s, 200
//! Einträge, FIFO), gemeinsamer Abruf der Energie-Viertelstunden (2 min, 3 Zeiträume), Stundenablage für Jahr/Alle
//! (`history_summary_cache`, Schlüssel `viz-hourly|v1|…` / `viz-soc-hourly|v1|…` – mit Node austauschbar), Zerlegung
//! der Energieflüsse. Die Karten selbst stehen in `aggregator/cards_*.rs`.
//!
//! Unterschiede zu Node (siehe `docs/abweichungen/P12.md`): jede Abfrage mit `statement_timeout` (Nr. 3); geteilte
//! Ladungen über `tokio::sync::OnceCell` statt geteilter Promises (gleiches Ergebnis, gleiche Lebensdauer).

mod cards_a;
mod cards_b;
pub(crate) mod cards_c;

use crate::api::ApiResponse;
use crate::energy_source_rule::{PRIMARY_FLOW_SERIES, slot_source_rank_sql};
use crate::jsv::{self, jn};
use crate::pg::{DbResult, Pool, Row};
use crate::raw_export::LiveTables;
use crate::store::{HistoryStore, timed_query};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
pub const CACHE_TTL_MS: i64 = 5 * 60 * 1000;
pub const CACHE_LIVE_TTL_MS: i64 = 45 * 1000;
pub const CACHE_CAP: usize = 200;
pub const VALID_VIEWS: [&str; 5] = ["day", "week", "month", "year", "all"];
const SHARED_SLOTS_TTL_MS: i64 = 120_000;
const SHARED_SLOTS_MAX: usize = 3;
pub const HOURLY_CACHE_VERSION: u32 = 1;
const HOURLY_LIVE_TTL_MS: i64 = 45_000;
const HOURLY_MEMO_MAX: usize = 14;
const HOURLY_RANGE_SHARE_MAX_CHUNKS: usize = 14;
const SOC_FP_MEMO_MS: i64 = 10 * 60_000;
pub const SECOND_BATTERY_SERIES: [&str; 4] =
    ["second_battery_charge_w", "second_battery_discharge_w", "battery_to_second_battery_w", "second_battery_to_battery_w"];
pub const FLOW_SERIES_KEYS: [&str; 10] = [
    "pv_total_w",
    "grid_import_w",
    "grid_export_w",
    "load_power_w",
    "battery_charge_w",
    "battery_discharge_w",
    "second_battery_charge_w",
    "second_battery_discharge_w",
    "battery_to_second_battery_w",
    "second_battery_to_battery_w",
];
const DOW_DE_SHORT: [&str; 7] = ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];
const MONTH_DE_SHORT: [&str; 12] = ["Jan", "Feb", "Mär", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez"];
/// Node `queryBucketedSeries` `BUCKET_INTERVAL_SECONDS`.
const BUCKET_INTERVAL_SECONDS: [(&str, i64); 6] =
    [("5 minutes", 300), ("10 minutes", 600), ("15 minutes", 900), ("30 minutes", 1800), ("1 hour", 3600), ("1 day", 86400)];
const TIERS_MISSING_RETRY_MS: i64 = 10 * 60_000;

// --- Zeit (Europe/Berlin wie `berlinParts`) ---------------------------------------------------------------------------

/// `berlinParts(ts)` → (Jahr, Monat 1..12, Tag, Stunde).
pub(crate) fn berlin_parts(ms: i64) -> (i64, u32, u32, u32) {
    let (y, m, d, h, _) = jsv::local_parts(ms);
    (y, m, d, h)
}

/// `berlinMidnightUtcMs(y, m1, d)` (Monat darf überlaufen).
pub(crate) fn berlin_midnight_utc_ms(y: i64, m1: i64, d: i64) -> i64 {
    let guess = jsv::date_utc_ms(y, m1, d);
    let off_h = i64::from(berlin_parts(guess).3);
    guess - off_h * HOUR_MS
}

/// `berlinDayLabelMs(ms)`.
pub(crate) fn berlin_day_label_ms(ms: i64) -> i64 {
    let (y, m, d, _) = berlin_parts(ms);
    jsv::date_utc_ms(y, i64::from(m), i64::from(d))
}

/// `berlinDayStartIso(value)`.
pub(crate) fn berlin_day_start_iso(iso: &str) -> String {
    let ms = jsv::parse_ms(iso).unwrap_or(0);
    let (y, m, d, _) = berlin_parts(ms);
    jsv::iso(berlin_midnight_utc_ms(y, i64::from(m), i64::from(d)))
}

/// UTC-Teile (Jahr, Monat 0..11, Tag, Wochentag 0=So, Stunde) wie `getUTC*`.
pub(crate) fn utc_parts(ms: i64) -> (i64, u32, u32, u32, u32) {
    let days = ms.div_euclid(DAY_MS);
    let (y, m, d) = dvhub_types::tz::civil_from_days(days);
    let dow = (days + 4).rem_euclid(7) as u32;
    let h = (ms.rem_euclid(DAY_MS) / HOUR_MS) as u32;
    (y, m - 1, d, dow, h)
}

/// `Math.round(n * 1000) / 1000`, nicht endlich → 0.
pub(crate) fn round3(n: f64) -> f64 {
    if !n.is_finite() {
        return 0.0;
    }
    math_round(n * 1000.0) / 1000.0
}

/// `round1` (Node 1679): `Math.round(n * 10) / 10`, nicht endlich → 0.
pub(crate) fn round1(n: f64) -> f64 {
    if !n.is_finite() {
        return 0.0;
    }
    math_round(n * 10.0) / 10.0
}

/// `isoWeek(date)` → (ISO-Jahr, Woche).
pub(crate) fn iso_week(ms: i64) -> (i64, i64) {
    let (y, m0, d, dow, _) = utc_parts(ms);
    let day_num = if dow == 0 { 7 } else { i64::from(dow) };
    let t = jsv::date_utc_ms(y, i64::from(m0) + 1, i64::from(d) + 4 - day_num);
    let year = utc_parts(t).0;
    let year_start = jsv::date_utc_ms(year, 1, 1);
    let week = (((t - year_start) as f64 / DAY_MS as f64 + 1.0) / 7.0).ceil() as i64;
    (year, week)
}

/// `resolveRange(view, anchorDate)` → (start, end) als ISO.
pub fn resolve_range(view: &str, anchor_date: &str) -> (String, String) {
    let (y, m, d) = jsv::parse_date_only(anchor_date).unwrap_or((1970, 1, 1));
    let anchor = jsv::date_utc_ms(y, i64::from(m), i64::from(d));
    let (s, e) = match view {
        "week" => (anchor - 6 * DAY_MS, anchor + DAY_MS),
        "month" => (jsv::date_utc_ms(y, i64::from(m), 1), jsv::date_utc_ms(y, i64::from(m) + 1, 1)),
        "year" => (jsv::date_utc_ms(y, 1, 1), jsv::date_utc_ms(y + 1, 1, 1)),
        "all" => (jsv::date_utc_ms(2015, 1, 1), jsv::date_utc_ms(y + 1, 1, 1)),
        _ => (anchor, anchor + DAY_MS),
    };
    (jsv::iso(s), jsv::iso(e))
}

/// `validate({view, date})`.
pub fn validate(view: Option<&str>, date: Option<&str>) -> Option<ApiResponse> {
    if !view.is_some_and(|v| VALID_VIEWS.contains(&v)) {
        return Some(ApiResponse::err(400, "invalid view"));
    }
    let ds = date.unwrap_or("");
    // `^\d{4}-\d{2}-\d{2}$`, dann echter Kalendertag (Round-Trip über Date.UTC).
    let Some((y, mo, d)) = jsv::parse_date_only(ds) else {
        return Some(ApiResponse::err(400, "invalid date"));
    };
    let ts = jsv::date_utc_ms(y, i64::from(mo), i64::from(d));
    let (by, bm, bd, _, _) = utc_parts(ts);
    if by != y || bm + 1 != mo || bd != d {
        return Some(ApiResponse::err(400, "invalid date"));
    }
    None
}

/// `bucketIntervalForView(view)`.
pub(crate) fn bucket_interval_for_view(view: &str) -> &'static str {
    match view {
        "day" => "15 minutes",
        "year" | "all" => "1 day",
        _ => "1 hour",
    }
}

fn bucket_seconds(interval: &str) -> Option<i64> {
    BUCKET_INTERVAL_SECONDS.iter().find(|(k, _)| *k == interval).map(|(_, s)| *s)
}

/// Eine Zeile wie `fetchBucketed`/`fetchBucketedEnergySlots` (`{key, ts, value, value_avg, resolution}`).
#[derive(Debug, Clone)]
pub struct BRow {
    pub key: String,
    pub ts: String,
    pub value: f64,
    pub value_avg: Option<f64>,
    pub resolution: f64,
}

impl BRow {
    pub(crate) fn ts_ms(&self) -> i64 {
        jsv::parse_ms(&self.ts).unwrap_or(0)
    }
    /// `(w * dt) / 3_600_000`, wenn `w`/`dt` endlich und `dt > 0`.
    pub(crate) fn kwh(&self) -> Option<f64> {
        let (w, dt) = (self.value, self.resolution);
        (w.is_finite() && dt.is_finite() && dt > 0.0).then(|| (w * dt) / 3_600_000.0)
    }
}

/// `bucketSeriesByHour(rows, key)` → `[{h, w}]` (UTC-Stunde, Mittel gerundet).
pub(crate) fn bucket_series_by_hour(rows: &[BRow], key: &str) -> Value {
    let mut sums = [0.0f64; 24];
    let mut counts = [0u32; 24];
    for r in rows.iter().filter(|r| r.key == key) {
        if !r.value.is_finite() {
            continue;
        }
        let h = utc_parts(r.ts_ms()).4 as usize;
        sums[h] += r.value;
        counts[h] += 1;
    }
    Value::Array(
        (0..24).map(|h| json!({ "h": h, "w": jn(if counts[h] > 0 { math_round(sums[h] / f64::from(counts[h])) } else { 0.0 }) })).collect(),
    )
}

/// `bucketSeriesKwh(rows, key, view, rangeStart)` → kWh je Zelle (gerundet auf 3 Stellen).
pub(crate) fn bucket_series_kwh(rows: &[BRow], key: &str, view: &str, range_start: &str) -> Vec<f64> {
    let start_ms = jsv::parse_ms(range_start).unwrap_or(0);
    let (sy, sm, ..) = utc_parts(start_ms);
    let n = match view {
        "day" => 24,
        "week" => 7,
        // Abweichung S13-Historie (auch in Node): so viele Felder wie der Kalendermonat Tage hat (statt fest 30).
        "month" => jsv::days_in_month(sy, sm + 1) as usize,
        "year" => 12,
        _ => 0,
    };
    let mut buckets = vec![0.0f64; n];
    for r in rows.iter().filter(|r| r.key == key) {
        let Some(kwh) = r.kwh() else { continue };
        let ts = r.ts_ms();
        let idx: i64 = match view {
            "day" => i64::from(utc_parts(ts).4),
            "week" => ((ts - start_ms) as f64 / DAY_MS as f64).floor().clamp(0.0, 6.0) as i64,
            "month" => ((ts - start_ms) as f64 / DAY_MS as f64).floor().clamp(0.0, (n as f64) - 1.0) as i64,
            "year" => {
                let (y, m, ..) = utc_parts(ts);
                ((y - sy) * 12 + (i64::from(m) - i64::from(sm))).clamp(0, 11)
            }
            _ => 0,
        };
        if idx < 0 || idx as usize >= buckets.len() {
            continue;
        }
        buckets[idx as usize] += kwh;
    }
    buckets.into_iter().map(round3).collect()
}

/// `bucketLabelsForView(view, rangeStart)`.
pub(crate) fn bucket_labels_for_view(view: &str, range_start: &str) -> Vec<String> {
    let start_ms = jsv::parse_ms(range_start).unwrap_or(0);
    match view {
        "day" => (0..24).map(|h| format!("{h:02}")).collect(),
        "week" => (0..7)
            .map(|i| {
                let dow = (utc_parts(start_ms + i * DAY_MS).3 + 6) % 7;
                DOW_DE_SHORT[dow as usize].to_string()
            })
            .collect(),
        "month" => (0..jsv::days_in_month(utc_parts(start_ms).0, utc_parts(start_ms).1 + 1) as i64)
            .map(|i| {
                let (_, m, d, _, _) = utc_parts(start_ms + i * DAY_MS);
                format!("{d:02}.{:02}.", m + 1)
            })
            .collect(),
        "year" => {
            let sm = utc_parts(start_ms).1 as usize;
            (0..12).map(|i| MONTH_DE_SHORT[(sm + i) % 12].to_string()).collect()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn nums(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| jn(*x)).collect())
}

// --- Energieflüsse ----------------------------------------------------------------------------------------------------

/// Ergebnis von `decomposeEnergyFlows` (kWh, ≥ 0).
#[derive(Debug, Clone, Copy, Default)]
pub struct Flows {
    pub pv_to_load: f64,
    pub pv_to_battery: f64,
    pub pv_to_export: f64,
    pub grid_to_battery: f64,
    pub battery_to_load: f64,
    pub battery_to_export: f64,
    pub grid_to_load: f64,
    pub pv_to_second_battery: f64,
    pub grid_to_second_battery: f64,
    pub second_battery_to_load: f64,
    pub second_battery_to_export: f64,
    pub battery_to_second_battery: f64,
    pub second_battery_to_battery: f64,
    pub total_pv: f64,
    pub total_load: f64,
}

#[derive(Default, Clone, Copy)]
struct FlowBucket {
    pv: f64,
    load: f64,
    grid_import: f64,
    grid_export: f64,
    battery_charge: f64,
    battery_discharge: f64,
    second_battery_charge: f64,
    second_battery_discharge: f64,
    transfer12: f64,
    transfer21: f64,
}

fn flow_field<'a>(b: &'a mut FlowBucket, key: &str) -> Option<&'a mut f64> {
    Some(match key {
        "pv_total_w" => &mut b.pv,
        "load_power_w" => &mut b.load,
        "grid_import_w" => &mut b.grid_import,
        "grid_export_w" => &mut b.grid_export,
        "battery_charge_w" => &mut b.battery_charge,
        "battery_discharge_w" => &mut b.battery_discharge,
        "second_battery_charge_w" => &mut b.second_battery_charge,
        "second_battery_discharge_w" => &mut b.second_battery_discharge,
        "battery_to_second_battery_w" => &mut b.transfer12,
        "second_battery_to_battery_w" => &mut b.transfer21,
        _ => return None,
    })
}

fn is_flow_key(key: &str) -> bool {
    FLOW_SERIES_KEYS.contains(&key)
}

/// `decomposeEnergyFlows(rows, gridChargeAllowed)`: je Bucket PV-Vorrang, Summe beider Akkus, Aufteilung nach Anteil.
pub fn decompose_energy_flows(rows: &[BRow], grid_charge_allowed: bool) -> Flows {
    let mut order: Vec<FlowBucket> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for r in rows {
        if !is_flow_key(&r.key) {
            continue;
        }
        let Some(kwh) = r.kwh() else { continue };
        let i = *index.entry(r.ts.as_str()).or_insert_with(|| {
            order.push(FlowBucket::default());
            order.len() - 1
        });
        if let Some(f) = flow_field(&mut order[i], &r.key) {
            *f += kwh;
        }
    }
    let clamp0 = |n: f64| if n > 0.0 { n } else { 0.0 };
    let main_share = |total: f64, mine: f64, all: f64| {
        if mine >= all {
            total
        } else if all > 0.0 {
            total * (mine / all)
        } else {
            0.0
        }
    };
    let mut f = Flows::default();
    for b in &order {
        let (pv, load) = (b.pv, b.load);
        let t12 = b.transfer12.min(b.battery_discharge).min(b.second_battery_charge);
        let t21 = b.transfer21.min(b.second_battery_discharge).min(b.battery_charge);
        let c1 = b.battery_charge - t21;
        let d1 = b.battery_discharge - t12;
        f.battery_to_second_battery += t12;
        f.second_battery_to_battery += t21;
        let battery_charge = c1 + (b.second_battery_charge - t12);
        let battery_discharge = d1 + (b.second_battery_discharge - t21);
        f.total_pv += pv;
        f.total_load += load;
        let pv_l = pv.min(load);
        let load_rem1 = load - pv_l;
        let pv_rem1 = pv - pv_l;
        let pv_b = pv_rem1.min(battery_charge);
        let pv_e = pv_rem1 - pv_b;
        let residual_charge = battery_charge - pv_b;
        let batt_l = battery_discharge.min(load_rem1);
        let load_rem2 = load_rem1 - batt_l;
        let batt_e = battery_discharge - batt_l;
        let grid_l = load_rem2;
        let pv_b1 = main_share(pv_b, c1, battery_charge);
        let residual1 = main_share(residual_charge, c1, battery_charge);
        let batt_l1 = main_share(batt_l, d1, battery_discharge);
        let batt_e1 = main_share(batt_e, d1, battery_discharge);
        f.pv_to_load += pv_l;
        f.pv_to_battery += pv_b1;
        f.pv_to_export += pv_e;
        if grid_charge_allowed {
            f.grid_to_battery += residual1;
        }
        f.battery_to_load += batt_l1;
        f.battery_to_export += batt_e1;
        f.grid_to_load += grid_l;
        f.pv_to_second_battery += pv_b - pv_b1;
        if grid_charge_allowed {
            f.grid_to_second_battery += residual_charge - residual1;
        }
        f.second_battery_to_load += batt_l - batt_l1;
        f.second_battery_to_export += batt_e - batt_e1;
    }
    Flows {
        pv_to_load: clamp0(f.pv_to_load),
        pv_to_battery: clamp0(f.pv_to_battery),
        pv_to_export: clamp0(f.pv_to_export),
        grid_to_battery: clamp0(f.grid_to_battery),
        battery_to_load: clamp0(f.battery_to_load),
        battery_to_export: clamp0(f.battery_to_export),
        grid_to_load: clamp0(f.grid_to_load),
        pv_to_second_battery: clamp0(f.pv_to_second_battery),
        grid_to_second_battery: clamp0(f.grid_to_second_battery),
        second_battery_to_load: clamp0(f.second_battery_to_load),
        second_battery_to_export: clamp0(f.second_battery_to_export),
        battery_to_second_battery: clamp0(f.battery_to_second_battery),
        second_battery_to_battery: clamp0(f.second_battery_to_battery),
        total_pv: clamp0(f.total_pv),
        total_load: clamp0(f.total_load),
    }
}

// --- Abhängigkeiten und Zustand ---------------------------------------------------------------------------------------

pub type CfgFn = Arc<dyn Fn() -> Value + Send + Sync>;
pub type NowFn = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type LogFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Node `ctx` des Aggregators: `getCfg`, `pushLog`, `db`, `telemetryStore`.
#[derive(Clone)]
pub struct VizDeps {
    /// `ctx.db`; `None` = Telemetrie aus (Node: Abfragen fallen weg, Karten leer, Wirkungsgrad 503).
    pub db: Option<Arc<dyn Pool>>,
    /// Derselbe Pool als Port (`ctx.db`) für die großen Abfragen: Zeilen typisiert lesen statt als JSON (Messlatte).
    pub raw: Option<dvhub_core::ports::Db>,
    /// `ctx.telemetryStore` (Prüfwerte, Ablage); `None` zusammen mit `db`.
    pub store: Option<Arc<dyn HistoryStore>>,
    pub cfg: CfgFn,
    pub now_ms: NowFn,
    pub log: LogFn,
}

/// Energie je Reihe: Zeitpunkte (ms) und kWh, in Lesereihenfolge.
#[derive(Debug, Default, Clone)]
pub struct Series {
    pub ts: Vec<i64>,
    pub kwh: Vec<f64>,
}
pub type BySeries = HashMap<String, Series>;
type Shared<T> = Arc<OnceCell<Result<Arc<T>, String>>>;
/// Stundensummen eines Abschnitts: Reihe → (Stunden-Index, kWh) – die Form der Ablage (`JSON.stringify(series)`).
pub type HourlyChunk = Vec<(String, Vec<i64>, Vec<f64>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HourlyKind {
    Energy,
    Soc,
}

impl HourlyKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Energy => "viz-hourly",
            Self::Soc => "viz-soc-hourly",
        }
    }
    fn skip_empty(self) -> bool {
        self == Self::Energy
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Chunk {
    pub start_ms: i64,
    pub end_ms: i64,
    pub full_month: bool,
}

/// `hourlyChunks(startIso, endIso)`: Berliner Monate.
pub(crate) fn hourly_chunks(start_iso: &str, end_iso: &str) -> Vec<Chunk> {
    let mut out = Vec::new();
    let end_ms = jsv::parse_ms(end_iso).unwrap_or(0);
    let mut cur = jsv::parse_ms(start_iso).unwrap_or(0);
    let (mut y, m, ..) = berlin_parts(cur);
    let mut m = i64::from(m);
    while cur < end_ms {
        let month_start = berlin_midnight_utc_ms(y, m, 1);
        let next = berlin_midnight_utc_ms(y, m + 1, 1);
        let chunk_end = next.min(end_ms);
        out.push(Chunk { start_ms: cur, end_ms: chunk_end, full_month: cur == month_start && chunk_end == next });
        cur = chunk_end;
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    out
}

#[derive(Default)]
struct Memos {
    /// `card:view:date` → (payload, expiresAt), Einfügereihenfolge = FIFO.
    /// Die Antwort als Text (einmal geschrieben); ein Treffer setzt nur `"cached":true`.
    cache: Vec<(String, Arc<String>, i64)>,
    shared_slots: Vec<(String, i64, Shared<BySeries>)>,
    hourly: Vec<(String, Option<String>, i64, Shared<HourlyChunk>)>,
    /// key → (at, Ladung, pending)
    hourly_range: Vec<(String, i64, Shared<BySeries>, bool)>,
    soc_fp: Vec<(String, i64, Vec<crate::store::SectionFp>)>,
    tiers_missing_until: i64,
}

/// Der Aggregator (`createHistoryVizAggregator(ctx)`).
pub struct VizAggregator {
    pub(crate) d: VizDeps,
    memos: Mutex<Memos>,
    live_tables: LiveTables,
}

pub(crate) type CardResult = ApiResponse;

impl VizAggregator {
    pub fn new(d: VizDeps) -> Arc<Self> {
        Arc::new(Self { d, memos: Mutex::new(Memos::default()), live_tables: LiveTables::default() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Memos> {
        self.memos.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> i64 {
        (self.d.now_ms)()
    }

    pub(crate) fn cfg(&self) -> Value {
        (self.d.cfg)()
    }

    // --- Zwischenspeicher der Karten ---

    /// `getCached(key)`.
    pub fn get_cached(&self, key: &str) -> Option<Arc<String>> {
        let now = self.now();
        let mut m = self.lock();
        let i = m.cache.iter().position(|(k, ..)| k == key)?;
        if m.cache[i].2 <= now {
            m.cache.remove(i);
            return None;
        }
        Some(m.cache[i].1.clone())
    }

    /// `isLivePeriodKey(key)`.
    fn is_live_period_key(&self, key: &str) -> bool {
        let parts: Vec<&str> = key.split(':').collect();
        if parts.len() < 2 {
            return false;
        }
        let (view, date) = (parts[parts.len() - 2], parts[parts.len() - 1]);
        if !VALID_VIEWS.contains(&view) || !jsv::is_date_only(date) {
            return false;
        }
        let (s, e) = resolve_range(view, date);
        let now = self.now();
        jsv::parse_ms(&s).is_some_and(|s| s <= now) && jsv::parse_ms(&e).is_some_and(|e| now < e)
    }

    /// `putCached(key, payload)`.
    pub fn put_cached(&self, key: &str, payload: Arc<String>) {
        let ttl = if self.is_live_period_key(key) { CACHE_LIVE_TTL_MS } else { CACHE_TTL_MS };
        let exp = self.now() + ttl;
        let mut m = self.lock();
        if m.cache.len() >= CACHE_CAP {
            m.cache.remove(0);
        }
        if let Some(e) = m.cache.iter_mut().find(|(k, ..)| k == key) {
            e.1 = payload;
            e.2 = exp;
        } else {
            m.cache.push((key.to_string(), payload, exp));
        }
    }

    /// `bustCache(prefix)`.
    pub fn bust_cache(&self, prefix: Option<&str>) {
        let mut m = self.lock();
        match prefix.filter(|p| !p.is_empty()) {
            None => m.cache.clear(),
            Some(p) => m.cache.retain(|(k, ..)| !k.starts_with(p)),
        }
    }

    /// Treffer: `{ ...hit, cached: true }`.
    ///
    /// Der gespeicherte Text beginnt immer mit `{"ok":true,"card":…,"view":…,"date":…,"generatedAt":…,"cached":false` –
    /// Karte, Ansicht und Datum sind geprüft, das erste `"cached":false` ist also das oberste Feld.
    pub(crate) fn hit(&self, key: &str) -> Option<CardResult> {
        let text = self.get_cached(key)?;
        Some(json_raw(200, text.replacen("\"cached\":false", "\"cached\":true", 1)))
    }

    /// Kopf jeder Antwort (`ok, card, view, date, generatedAt, cached`) + Felder.
    pub(crate) fn payload(&self, card: &str, view: &str, date: &str, fields: Vec<(&str, Value)>) -> Value {
        let mut o = Map::new();
        o.insert("ok".into(), Value::Bool(true));
        o.insert("card".into(), json!(card));
        o.insert("view".into(), json!(view));
        o.insert("date".into(), json!(date));
        o.insert("generatedAt".into(), json!(jsv::iso(self.now())));
        o.insert("cached".into(), Value::Bool(false));
        for (k, v) in fields {
            o.insert(k.to_string(), v);
        }
        Value::Object(o)
    }

    /// Speichern + 200.
    pub(crate) fn done(&self, key: &str, payload: Value) -> CardResult {
        self.done_text(key, dvhub_core::http::json_text(&payload))
    }

    /// Wie [`Self::done`] mit fertigem Text (große Karten schreiben ihre Listen selbst, siehe [`fast_js_number`]).
    pub(crate) fn done_text(&self, key: &str, text: String) -> CardResult {
        self.put_cached(key, Arc::new(text.clone()));
        json_raw(200, text)
    }

    /// `catch (e)`: Protokoll + 500 (nie gespeichert).
    pub(crate) fn fail(&self, event: &str, e: &str, view: &str, date: &str) -> CardResult {
        (self.d.log)(event, json!({ "error": e, "view": view, "date": date }));
        ApiResponse::err(500, e)
    }

    pub(crate) fn grid_charge_allowed(&self) -> bool {
        self.cfg().pointer("/optimizer/allowGridCharge") == Some(&Value::Bool(true))
    }

    /// Node `if (db && typeof db.query === 'function') rows = (await db.query(sql, params)).rows` – ohne DB leer.
    pub(crate) async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Vec<Row>> {
        if self.d.raw.is_some() {
            let rows = self.fast_rows(sql, params).await?;
            return crate::pg::rows_to_json(&rows);
        }
        match &self.d.db {
            Some(db) => timed_query(db.as_ref(), sql, params).await,
            None => Ok(Vec::new()),
        }
    }

    /// Wie [`Self::query`], aber die Zeilen bleiben `tokio_postgres::Row` (typisiert lesen, kein JSON je Zelle). Ohne
    /// Port-Zugang über `query` – dann muss der Aufrufer JSON lesen; darum hier nur mit `raw`.
    pub(crate) async fn fast_rows(&self, sql: &str, params: &[Value]) -> DbResult<Vec<tokio_postgres::Row>> {
        match &self.d.raw {
            Some(db) => crate::store::unnamed_rows(db, sql, params).await,
            None => Ok(Vec::new()),
        }
    }

    pub(crate) fn has_db(&self) -> bool {
        self.d.db.is_some()
    }

    // --- Abrufe ---

    /// `telemetryStore.queryBucketedSeries({seriesKeys, start, end, bucketInterval})`.
    pub(crate) async fn query_bucketed_series(&self, keys: &[&str], start: &str, end: &str, interval: &str) -> Result<Vec<BRow>, String> {
        let Some(db) = self.d.db.clone() else {
            return Err("Cannot read properties of null (reading 'queryBucketedSeries')".into());
        };
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let Some(secs) = bucket_seconds(interval) else {
            return Err(format!("queryBucketedSeries: unsupported bucketInterval '{interval}'"));
        };
        let _slot = db.heavy_slot().await;
        let n = keys.len();
        let placeholders = (1..=n).map(|i| format!("${i}")).collect::<Vec<_>>().join(", ");
        let bucket_expr = |col: &str| format!("date_bin('{interval}'::interval, {col}, TIMESTAMPTZ '2000-01-03 00:00:00+00')");
        let one_minute = secs < 900;
        let tier_table = if one_minute { "timeseries_samples_1m" } else { "timeseries_samples_15m" };
        let ready = self.live_tables.ready(db.as_ref()).await;
        let fine = crate::raw_export::fine_from_between("timeseries_samples", ready, Some(start), Some(end));
        let (a, b) = (n + 1, n + 2);
        let sql = |tier: bool| {
            let raw_cov = if tier {
                ",\n               SUM(GREATEST(weight_s, 1)) FILTER (WHERE value_num IS NOT NULL AND quality <> 'invalid') AS covered"
            } else {
                ""
            };
            let own = if tier {
                format!(
                    ",
      tier AS (
        SELECT series_key,
               {} AS bucket_ts,
               SUM(value_avg * covered_s) AS energy,
               SUM(value_sum) / NULLIF(SUM(n_num), 0) AS mean_value,
               MAX(unit) AS unit,
               SUM(covered_s) AS covered
        FROM {tier_table}
        WHERE series_key IN ({placeholders})
          AND bucket_ts >= ${a} AND bucket_ts < ${b}
          AND bucket_ts + interval '{} seconds' <= ${b}
        GROUP BY 1, 2
      ),
      own AS (
        SELECT COALESCE(raw.series_key, tier.series_key) AS series_key,
               COALESCE(raw.bucket_ts, tier.bucket_ts) AS bucket_ts,
               CASE WHEN tier.covered > COALESCE(raw.covered, 0) THEN tier.energy ELSE COALESCE(raw.energy, tier.energy) END AS energy,
               CASE WHEN tier.covered > COALESCE(raw.covered, 0) THEN tier.mean_value ELSE COALESCE(raw.mean_value, tier.mean_value) END AS mean_value,
               COALESCE(raw.unit, tier.unit) AS unit
        FROM raw FULL OUTER JOIN tier
          ON raw.series_key = tier.series_key AND raw.bucket_ts = tier.bucket_ts
      )",
                    bucket_expr("bucket_ts"),
                    if one_minute { 60 } else { 900 }
                )
            } else {
                ",
      own AS (SELECT series_key, bucket_ts, energy, mean_value, unit FROM raw)"
                    .to_string()
            };
            format!(
                "
      WITH raw AS (
        SELECT series_key,
               {bts} AS bucket_ts,
               SUM(value_num * COALESCE(weight_s, 0)) AS energy,
               SUM(sample_sum) / NULLIF(SUM(sample_n), 0) AS mean_value,
               MAX(unit) AS unit{raw_cov}
        FROM {fine}
        WHERE series_key IN ({placeholders})
          AND ts_utc >= ${a} AND ts_utc < ${b}
          AND COALESCE(resolution_seconds, 0) < 900
        GROUP BY series_key, bucket_ts
      ),
      roll AS (
        SELECT series_key,
               {bts} AS bucket_ts,
               SUM(value_num * COALESCE(resolution_seconds, 0)) AS energy,
               AVG(value_num) AS mean_value,
               MAX(unit) AS unit
        FROM timeseries_samples
        WHERE series_key IN ({placeholders})
          AND ts_utc >= ${a} AND ts_utc < ${b}
          AND COALESCE(resolution_seconds, 0) >= 900
        GROUP BY series_key, bucket_ts
      ){own}
      SELECT
        COALESCE(own.series_key, roll.series_key) AS series_key,
        COALESCE(own.bucket_ts, roll.bucket_ts) AS bucket_ts,
        EXTRACT(EPOCH FROM '{interval}'::interval)::bigint AS bucket_seconds,
        COALESCE(own.energy, roll.energy)
          / NULLIF(EXTRACT(EPOCH FROM '{interval}'::interval), 0) AS energy_power_w,
        COALESCE(own.mean_value, roll.mean_value) AS mean_value,
        COALESCE(own.unit, roll.unit) AS unit
      FROM own
      FULL OUTER JOIN roll
        ON own.series_key = roll.series_key AND own.bucket_ts = roll.bucket_ts
      ORDER BY bucket_ts ASC, series_key ASC
    ",
                bts = bucket_expr("ts_utc")
            )
        };
        let mut params: Vec<Value> = keys.iter().map(|k| json!(k)).collect();
        params.push(json!(iso_timestamp(start)));
        params.push(json!(iso_timestamp(end)));
        let with_tier = self.now() >= self.lock().tiers_missing_until;
        let rows = match self.query(&sql(with_tier), &params).await {
            Ok(r) => r,
            Err(e) if with_tier && e.code.as_deref() == Some("42P01") => {
                self.lock().tiers_missing_until = self.now() + TIERS_MISSING_RETRY_MS;
                self.query(&sql(false), &params).await.map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        Ok(rows
            .iter()
            .map(|row| BRow {
                key: dvhub_config::js::to_js_string(row.get("series_key")),
                ts: dvhub_config::js::to_js_string(row.get("bucket_ts")),
                value: nz(row.get("energy_power_w")),
                value_avg: Some(nz(row.get("mean_value"))),
                resolution: jsv::number(row.get("bucket_seconds")),
            })
            .collect())
    }

    /// `fetchBucketed({seriesKeys, start, end, view, meanSeries, intervalOverride})`.
    pub(crate) async fn fetch_bucketed(
        &self,
        keys: &[&str],
        start: &str,
        end: &str,
        view: &str,
        mean_series: &[&str],
        interval_override: Option<&str>,
    ) -> Result<Vec<BRow>, String> {
        let interval = interval_override.unwrap_or_else(|| bucket_interval_for_view(view));
        let mut rows = self.query_bucketed_series(keys, start, end, interval).await?;
        for r in rows.iter_mut().filter(|r| mean_series.contains(&r.key.as_str())) {
            if let Some(a) = r.value_avg {
                r.value = a;
            }
        }
        Ok(rows)
    }

    /// `loadSharedEnergySlots(start, end)`.
    async fn load_shared_energy_slots(self: &Arc<Self>, start: &str, end: &str) -> Result<Arc<BySeries>, String> {
        let key = format!("{}|{}", iso_timestamp(start), iso_timestamp(end));
        let now = self.now();
        let cell = {
            let mut m = self.lock();
            match m.shared_slots.iter().position(|(k, ..)| *k == key) {
                Some(i) if now - m.shared_slots[i].1 < SHARED_SLOTS_TTL_MS => m.shared_slots[i].2.clone(),
                found => {
                    if let Some(i) = found {
                        m.shared_slots.remove(i);
                    }
                    let cell: Shared<BySeries> = Arc::new(OnceCell::new());
                    m.shared_slots.push((key.clone(), now, cell.clone()));
                    while m.shared_slots.len() > SHARED_SLOTS_MAX {
                        m.shared_slots.remove(0);
                    }
                    cell
                }
            }
        };
        let (s, e) = (start.to_string(), end.to_string());
        let me = self.clone();
        let r = cell.get_or_init(|| async move { me.query_shared_slots(&s, &e).await.map(Arc::new) }).await.clone();
        if r.is_err() {
            let mut m = self.lock();
            m.shared_slots.retain(|(k, _, c)| !(k == &key && Arc::ptr_eq(c, &cell)));
        }
        r
    }

    async fn query_shared_slots(&self, start: &str, end: &str) -> Result<BySeries, String> {
        let sql = format!(
            "
        /* history-viz shared energy slots */
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num, source_kind
        FROM energy_slots_15m
        WHERE unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $1::timestamptz
          AND slot_start_utc <  $2::timestamptz
        ORDER BY slot_start_utc, series_key,
          {}
      ",
            slot_rank_sql()
        );
        let rows = self.fast_rows(&sql, &[json!(start), json!(end)]).await.map_err(|e| e.to_string())?;
        // Spalten: slot_start_utc (timestamptz), series_key (text), value_num (float8), source_kind (text).
        let cells: Vec<(i64, &str, f64, Option<&str>)> = rows
            .iter()
            .map(|r| {
                let t = r.try_get::<_, PgMs>(0).map_or(0, |m| m.0);
                let k = r.try_get::<_, Option<&str>>(1).ok().flatten().unwrap_or("");
                let v = r.try_get::<_, Option<f64>>(2).ok().flatten().filter(|v| !v.is_nan()).unwrap_or(0.0);
                (t, k, v, r.try_get::<_, Option<&str>>(3).ok().flatten())
            })
            .collect();
        let vrm_slots: std::collections::HashSet<i64> =
            cells.iter().filter(|c| c.3 == Some("vrm_import") && PRIMARY_FLOW_SERIES.contains(&c.1)).map(|c| c.0).collect();
        let mut by: BySeries = HashMap::new();
        for (t, k, v, _) in cells {
            if SECOND_BATTERY_SERIES.contains(&k) && vrm_slots.contains(&t) {
                continue;
            }
            let e = match by.get_mut(k) {
                Some(e) => e,
                None => by.entry(k.to_string()).or_default(),
            };
            e.ts.push(t);
            e.kwh.push(v);
        }
        Ok(by)
    }

    /// `queryHourlyChunk(startMs, endMs)`.
    async fn query_hourly_chunk(&self, start_ms: i64, end_ms: i64) -> Result<HourlyChunk, String> {
        let sql = format!(
            "
      /* history-viz hourly energy */
      WITH dedup AS (
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num, source_kind
        FROM energy_slots_15m
        WHERE unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $1::timestamptz
          AND slot_start_utc <  $2::timestamptz
        ORDER BY slot_start_utc, series_key,
          {}
      ),
      vrm_slots AS (
        SELECT DISTINCT slot_start_utc FROM dedup
        WHERE source_kind = 'vrm_import' AND series_key = ANY($4)
      )
      SELECT series_key AS key,
             (EXTRACT(EPOCH FROM date_trunc('hour', slot_start_utc AT TIME ZONE 'UTC')) * 1000)::bigint AS hour_ms,
             SUM(value_num) AS kwh
      FROM dedup d
      WHERE NOT (d.series_key = ANY($3)
        AND EXISTS (SELECT 1 FROM vrm_slots v WHERE v.slot_start_utc = d.slot_start_utc))
      GROUP BY 1, 2
      ORDER BY 2
    ",
            slot_rank_sql()
        );
        let params = [json!(jsv::iso(start_ms)), json!(jsv::iso(end_ms)), json!(SECOND_BATTERY_SERIES), json!(PRIMARY_FLOW_SERIES)];
        let rows = self.fast_rows(&sql, &params).await.map_err(|e| e.to_string())?;
        // Spalten: key (text), hour_ms (int8), kwh (float8).
        let mut out: HourlyChunk = Vec::new();
        let mut idx: HashMap<&str, usize> = HashMap::new();
        for r in &rows {
            let k = r.try_get::<_, Option<&str>>(0).ok().flatten().unwrap_or("null");
            let i = *idx.entry(k).or_insert_with(|| {
                out.push((k.to_string(), Vec::new(), Vec::new()));
                out.len() - 1
            });
            let hour = r.try_get::<_, Option<i64>>(1).ok().flatten().map_or(f64::NAN, |h| h as f64);
            out[i].1.push(math_round((hour - start_ms as f64) / HOUR_MS as f64) as i64);
            out[i].2.push(r.try_get::<_, Option<f64>>(2).ok().flatten().filter(|v| !v.is_nan()).unwrap_or(0.0));
        }
        Ok(out)
    }

    /// `querySocHourlyChunk(startMs, endMs)`.
    async fn query_soc_hourly_chunk(&self, start_ms: i64, end_ms: i64) -> Result<HourlyChunk, String> {
        let rows = self.query_bucketed_series(&["battery_soc_pct"], &jsv::iso(start_ms), &jsv::iso(end_ms), "1 hour").await?;
        let (mut idx, mut val) = (Vec::new(), Vec::new());
        for r in rows.iter().filter(|r| r.key == "battery_soc_pct") {
            let v = r.value_avg.unwrap_or(r.value);
            if !v.is_finite() {
                continue;
            }
            idx.push(math_round((r.ts_ms() - start_ms) as f64 / HOUR_MS as f64) as i64);
            val.push(v);
        }
        Ok(if idx.is_empty() { Vec::new() } else { vec![("battery_soc_pct".into(), idx, val)] })
    }

    /// `socSectionFingerprints({boundaries})` (10 min gemerkt, höchstens 8 Einträge).
    async fn soc_section_fingerprints(&self, boundaries: &[String]) -> Result<Vec<crate::store::SectionFp>, String> {
        let memo_key = boundaries.join(",");
        let now = self.now();
        if let Some((_, at, v)) = self.lock().soc_fp.iter().find(|(k, ..)| *k == memo_key)
            && now - at < SOC_FP_MEMO_MS
        {
            return Ok(v.clone());
        }
        let value = self.query_soc_section_fingerprints(boundaries).await?;
        let mut m = self.lock();
        if m.soc_fp.len() >= 8 {
            m.soc_fp.clear();
        }
        m.soc_fp.retain(|(k, ..)| *k != memo_key);
        m.soc_fp.push((memo_key, self.now(), value.clone()));
        Ok(value)
    }

    async fn query_soc_section_fingerprints(&self, boundaries: &[String]) -> Result<Vec<crate::store::SectionFp>, String> {
        let sections = boundaries.len() - 1;
        let (first, last) = (json!(boundaries[0]), json!(boundaries[sections]));
        let b = json!(boundaries);
        // Grenzen im SELECT: einmal umwandeln, nicht je Zeile (wie `query_fingerprints` in store.rs).
        let tier_sql = "
        SELECT width_bucket(bucket_ts, (SELECT $1::timestamptz[])) AS section, COUNT(*)::bigint AS n,
               SUM(n_num)::bigint AS samples, SUM(value_sum::numeric)::text AS total,
               SUM((value_sum * EXTRACT(EPOCH FROM bucket_ts))::numeric)::text AS weighted
        FROM timeseries_samples_15m
        WHERE series_key = 'battery_soc_pct' AND bucket_ts >= $2 AND bucket_ts < $3
        GROUP BY 1
      ";
        let roll_sql = "
        SELECT width_bucket(ts_utc, (SELECT $1::timestamptz[])) AS section, COUNT(*)::bigint AS n,
               SUM(value_num::numeric)::text AS total,
               SUM((value_num * EXTRACT(EPOCH FROM ts_utc))::numeric)::text AS weighted
        FROM timeseries_samples
        WHERE series_key = 'battery_soc_pct' AND scope = 'history' AND ts_utc >= $2 AND ts_utc < $3
          AND COALESCE(resolution_seconds, 0) >= 900
        GROUP BY 1
      ";
        let p = [b, first, last];
        let (tier, roll) = tokio::join!(self.query(tier_sql, &p), self.query(roll_sql, &p));
        let (tier, roll) = (tier.map_err(|e| e.to_string())?, roll.map_err(|e| e.to_string())?);
        let s = |v: Option<&Value>| dvhub_config::js::to_js_string(v);
        let mut parts: Vec<(String, String, f64)> = (0..sections).map(|_| ("0|0|0".into(), "0|0".into(), 0.0)).collect();
        for row in &tier {
            let i = jsv::number(row.get("section")) - 1.0;
            if !(i >= 0.0 && (i as usize) < sections) {
                continue;
            }
            let p = &mut parts[i as usize];
            p.0 = format!("{}|{}|{}|{}", s(row.get("n")), s(row.get("samples")), s(row.get("total")), s(row.get("weighted")));
            p.2 += jsv::number(row.get("n"));
        }
        for row in &roll {
            let i = jsv::number(row.get("section")) - 1.0;
            if !(i >= 0.0 && (i as usize) < sections) {
                continue;
            }
            let p = &mut parts[i as usize];
            p.1 = format!("{}|{}|{}", s(row.get("n")), s(row.get("total")), s(row.get("weighted")));
            p.2 += jsv::number(row.get("n"));
        }
        Ok(parts.into_iter().map(|(t, r, n)| crate::store::SectionFp { slot_rows: n, fp: format!("{t}|{r}") }).collect())
    }

    async fn kind_fingerprints(&self, kind: HourlyKind, boundaries: &[String]) -> Result<Vec<crate::store::SectionFp>, String> {
        match kind {
            HourlyKind::Energy => match &self.d.store {
                Some(s) => s.history_section_fingerprints(boundaries).await.map_err(|e| e.to_string()),
                None => Err("no telemetry store".into()),
            },
            HourlyKind::Soc => self.soc_section_fingerprints(boundaries).await,
        }
    }

    async fn kind_query(&self, kind: HourlyKind, a: i64, b: i64) -> Result<HourlyChunk, String> {
        match kind {
            HourlyKind::Energy => self.query_hourly_chunk(a, b).await,
            HourlyKind::Soc => self.query_soc_hourly_chunk(a, b).await,
        }
    }

    /// `loadHourlyChunk(chunk, fp, cacheEntries, kind)`.
    async fn load_hourly_chunk(
        self: &Arc<Self>,
        chunk: Chunk,
        fp: Option<String>,
        entries: Option<Arc<HashMap<String, crate::store::CacheEntry>>>,
        kind: HourlyKind,
    ) -> Result<Arc<HourlyChunk>, String> {
        let memo_key = format!("{}|{}|{}", kind.prefix(), chunk.start_ms, chunk.end_ms);
        let now = self.now();
        let cell = {
            let mut m = self.lock();
            let pos = m.hourly.iter().position(|(k, ..)| *k == memo_key);
            let fresh = pos.filter(|&i| {
                let (_, hfp, at, _) = &m.hourly[i];
                match &fp {
                    Some(f) => hfp.as_ref() == Some(f),
                    None => now - at < HOURLY_LIVE_TTL_MS,
                }
            });
            if let Some(i) = fresh {
                m.hourly[i].3.clone()
            } else {
                if let Some(i) = pos {
                    m.hourly.remove(i);
                }
                let cell: Shared<HourlyChunk> = Arc::new(OnceCell::new());
                m.hourly.push((memo_key.clone(), fp.clone(), now, cell.clone()));
                while m.hourly.len() > HOURLY_MEMO_MAX {
                    m.hourly.remove(0);
                }
                cell
            }
        };
        let cache_key = format!("{}|v{HOURLY_CACHE_VERSION}|{}", kind.prefix(), jsv::iso(chunk.start_ms));
        let me = self.clone();
        let r = cell
            .get_or_init(|| async move {
                if let (Some(f), Some(entries)) = (&fp, &entries)
                    && let Some(stored) = entries.get(&cache_key)
                    && stored.fingerprint == *f
                    && let Some(series) = decode_hourly(&stored.payload)
                {
                    return Ok(Arc::new(series));
                }
                let series = me.kind_query(kind, chunk.start_ms, chunk.end_ms).await?;
                if let Some(f) = &fp {
                    let bytes = encode_hourly(&series);
                    // Ablage ist nur eine Beschleunigung.
                    if let Some(store) = &me.d.store {
                        let _ = store.put_history_cache_entry(&cache_key, f, &bytes).await;
                    }
                }
                Ok(Arc::new(series))
            })
            .await
            .clone();
        if r.is_err() {
            self.lock().hourly.retain(|(k, _, _, c)| !(k == &memo_key && Arc::ptr_eq(c, &cell)));
        }
        r
    }

    /// `loadHourlyEnergy(startIso, endIso, kind)`.
    pub(crate) async fn load_hourly_energy(self: &Arc<Self>, start: &str, end: &str, kind: HourlyKind) -> Result<Arc<BySeries>, String> {
        let key = format!("{}|{start}|{end}", kind.prefix());
        let now = self.now();
        let long = hourly_chunks(start, end).len() > HOURLY_RANGE_SHARE_MAX_CHUNKS;
        let cell = {
            let mut m = self.lock();
            m.hourly_range.retain(|(_, at, _, pending)| *pending || now - at < HOURLY_LIVE_TTL_MS);
            if let Some((.., c, _)) = m.hourly_range.iter().find(|(k, ..)| *k == key) {
                c.clone()
            } else {
                let cell: Shared<BySeries> = Arc::new(OnceCell::new());
                m.hourly_range.push((key.clone(), now, cell.clone(), long));
                if !long {
                    // Laufende lange Ladungen zählen nicht und werden nie verdrängt.
                    while m.hourly_range.iter().filter(|e| !e.3).count() > 3 {
                        if let Some(i) = m.hourly_range.iter().position(|e| !e.3) {
                            m.hourly_range.remove(i);
                        }
                    }
                }
                cell
            }
        };
        let (s, e) = (start.to_string(), end.to_string());
        let me = self.clone();
        let r = cell.get_or_init(|| async move { me.assemble_hourly_energy(&s, &e, kind).await.map(Arc::new) }).await.clone();
        if long || r.is_err() {
            // Lange Zeiträume nur während des Ladens teilen; Fehler nie merken.
            self.lock().hourly_range.retain(|(k, _, c, _)| !(k == &key && Arc::ptr_eq(c, &cell)));
        }
        r
    }

    /// `assembleHourlyEnergy(startIso, endIso, kind)`.
    async fn assemble_hourly_energy(self: &Arc<Self>, start: &str, end: &str, kind: HourlyKind) -> Result<BySeries, String> {
        let (ny, nm, ..) = berlin_parts(self.now());
        let current_month_start = berlin_midnight_utc_ms(ny, i64::from(nm), 1);
        let next_month_start = berlin_midnight_utc_ms(ny, i64::from(nm) + 1, 1);
        let chunks: Vec<Chunk> = hourly_chunks(start, end).into_iter().filter(|c| c.start_ms < next_month_start).collect();
        let mut done = 0;
        while done < chunks.len() && chunks[done].full_month && chunks[done].end_ms <= current_month_start {
            done += 1;
        }
        let mut fps: Option<Vec<crate::store::SectionFp>> = None;
        let mut entries = None;
        if done > 0
            && let Some(store) = self.d.store.clone()
        {
            let mut boundaries: Vec<String> = chunks[..done].iter().map(|c| jsv::iso(c.start_ms)).collect();
            boundaries.push(jsv::iso(chunks[done - 1].end_ms));
            if let Ok(f) = self.kind_fingerprints(kind, &boundaries).await {
                match store.get_history_cache_entries(&format!("{}|v{HOURLY_CACHE_VERSION}|", kind.prefix())).await {
                    Ok(e) => {
                        fps = Some(f);
                        entries = Some(Arc::new(e));
                    }
                    Err(_) => fps = None,
                }
            }
        }
        // Monat für Monat nacheinander (Pool klein halten).
        let mut by: BySeries = HashMap::new();
        for (i, chunk) in chunks.iter().enumerate() {
            let fp_entry = fps.as_ref().filter(|_| i < done).and_then(|f| f.get(i));
            if fp_entry.is_some_and(|e| e.slot_rows == 0.0) && kind.skip_empty() {
                continue;
            }
            let fp = fp_entry.filter(|e| e.slot_rows > 0.0).map(|e| format!("v{HOURLY_CACHE_VERSION}|{}", e.fp));
            let series = self.load_hourly_chunk(*chunk, fp, entries.clone(), kind).await?;
            for (key, idx, kwh) in series.iter() {
                let e = by.entry(key.clone()).or_default();
                for (j, h) in idx.iter().enumerate() {
                    e.ts.push(chunk.start_ms + h * HOUR_MS);
                    e.kwh.push(kwh.get(j).copied().unwrap_or(f64::NAN));
                }
            }
        }
        Ok(by)
    }

    /// `fetchBucketedEnergySlots({seriesKeys, start, end, view, intervalOverride})`.
    pub(crate) async fn fetch_bucketed_energy_slots(
        self: &Arc<Self>,
        keys: &[&str],
        range_start: &str,
        range_end: &str,
        view: &str,
        interval_override: Option<&str>,
    ) -> Result<Vec<BRow>, String> {
        let bucket = interval_override.unwrap_or_else(|| bucket_interval_for_view(view));
        let bucket_secs = bucket_seconds(bucket).filter(|s| [900, 3600, 86400].contains(s)).unwrap_or(900);
        let berlin_days = bucket == "1 day";
        let long_view = view == "year" || view == "all";
        let berlin_window = berlin_days || long_view;
        let (start, end) = if berlin_window {
            (berlin_day_start_iso(range_start), berlin_day_start_iso(range_end))
        } else {
            (range_start.to_string(), range_end.to_string())
        };
        let secs = bucket_secs as f64;
        if self.has_db() && (!long_view || bucket_secs >= 3600) {
            let by = if long_view {
                self.load_hourly_energy(&start, &end, HourlyKind::Energy).await?
            } else {
                self.load_shared_energy_slots(&start, &end).await?
            };
            let bucket_ms = bucket_secs * 1000;
            let mut day_label_by_hour: HashMap<i64, i64> = HashMap::new();
            let mut sums: Vec<(&str, i64, f64)> = Vec::new();
            let mut at: HashMap<(i64, &str), usize> = HashMap::new();
            for key in keys {
                let Some(e) = by.get(*key) else { continue };
                for (i, ts) in e.ts.iter().enumerate() {
                    let t = if berlin_days {
                        let hour = ts.div_euclid(HOUR_MS);
                        *day_label_by_hour.entry(hour).or_insert_with(|| berlin_day_label_ms(*ts))
                    } else {
                        ts.div_euclid(bucket_ms) * bucket_ms
                    };
                    match at.get(&(t, *key)) {
                        Some(&j) => sums[j].2 += e.kwh[i],
                        None => {
                            at.insert((t, *key), sums.len());
                            sums.push((key, t, e.kwh[i]));
                        }
                    }
                }
            }
            sums.sort_by_key(|s| s.1);
            return Ok(sums
                .into_iter()
                .map(|(key, t, kwh)| BRow {
                    key: key.to_string(),
                    ts: jsv::iso(t),
                    value: (kwh * 3_600_000.0) / secs,
                    value_avg: None,
                    resolution: secs,
                })
                .collect());
        }
        let bucket_expr = if berlin_days {
            "(date_trunc('day', slot_start_utc AT TIME ZONE 'Europe/Berlin') AT TIME ZONE 'UTC')".to_string()
        } else {
            format!("time_bucket('{bucket}', slot_start_utc)")
        };
        let sql = format!(
            "
      WITH dedup AS (
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = ANY($1)
          AND unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $2::timestamptz
          AND slot_start_utc <  $3::timestamptz
        ORDER BY slot_start_utc, series_key,
          {}
      ),
      vrm_slots AS (
        SELECT DISTINCT slot_start_utc FROM dedup
        WHERE source_kind = 'vrm_import' AND series_key = ANY($5)
      )
      SELECT series_key AS key,
             {bucket_expr} AS bucket_ts,
             SUM(value_num) AS kwh
      FROM dedup d
      WHERE NOT (d.series_key = ANY($4)
        AND EXISTS (SELECT 1 FROM vrm_slots v WHERE v.slot_start_utc = d.slot_start_utc))
      GROUP BY series_key, bucket_ts
      ORDER BY bucket_ts
    ",
            slot_rank_sql()
        );
        let params = [json!(keys), json!(start), json!(end), json!(SECOND_BATTERY_SERIES), json!(PRIMARY_FLOW_SERIES)];
        let rows = self.query(&sql, &params).await.map_err(|e| e.to_string())?;
        Ok(rows
            .iter()
            .map(|r| BRow {
                key: dvhub_config::js::to_js_string(r.get("key")),
                ts: dvhub_config::js::to_js_string(r.get("bucket_ts")),
                value: (num_or0(r.get("kwh")) * 3_600_000.0) / secs,
                value_avg: None,
                resolution: secs,
            })
            .collect())
    }

    /// Eine Karte über ihren Pfadnamen (`sankey`, `day-profile`, …); `None` = unbekannt (404).
    ///
    /// Node bildet den Methodennamen `'get' + card.split('-').map(erster Buchstabe groß).join('')` – darum treffen auch
    /// `dayProfile` oder `Sankey`.
    pub async fn card(
        self: &Arc<Self>,
        card: &str,
        view: Option<&str>,
        date: Option<&str>,
        granularity: Option<&str>,
    ) -> Option<CardResult> {
        Some(match handler_name(card).as_str() {
            "getSankey" => self.get_sankey(view, date).await,
            "getDayProfile" => self.get_day_profile(view, date).await,
            "getStack" => self.get_stack(view, date).await,
            "getHeatmap" => self.get_heatmap(view, date, granularity).await,
            "getLedger" => self.get_ledger(view, date).await,
            "getAutarkyCalendar" => self.get_autarky_calendar(view, date).await,
            "getRing" => self.get_ring(view, date).await,
            "getDuration" => self.get_duration(view, date).await,
            "getPheat" => self.get_pheat(view, date).await,
            "getNegPrice" => self.get_neg_price(view, date).await,
            "getSpaghetti" => self.get_spaghetti(view, date).await,
            "getCycles" => self.get_cycles(view, date).await,
            "getTop10" => self.get_top10(view, date).await,
            "getCalYear" => self.get_cal_year(view, date).await,
            "getScatter" => self.get_scatter(view, date).await,
            "getInverterEfficiency" => self.get_inverter_efficiency(view, date).await,
            _ => return None,
        })
    }
}

/// Node `'get' + card.split('-').map(s => s.charAt(0).toUpperCase() + s.slice(1)).join('')`.
pub fn handler_name(card: &str) -> String {
    let mut out = String::from("get");
    for part in card.split('-') {
        let mut c = part.chars();
        if let Some(f) = c.next() {
            out.extend(f.to_uppercase());
            out.push_str(c.as_str());
        }
    }
    out
}

/// Gibt es zu `card` eine Karte (Node `typeof handler === 'function'`)?
pub fn is_known_card(card: &str) -> bool {
    KNOWN_HANDLERS.contains(&handler_name(card).as_str())
}

const KNOWN_HANDLERS: [&str; 16] = [
    "getSankey",
    "getDayProfile",
    "getStack",
    "getHeatmap",
    "getLedger",
    "getAutarkyCalendar",
    "getRing",
    "getDuration",
    "getPheat",
    "getNegPrice",
    "getSpaghetti",
    "getCycles",
    "getTop10",
    "getCalYear",
    "getScatter",
    "getInverterEfficiency",
];

/// `timestamptz` (binär: µs seit 2000-01-01) als UTC-Millisekunden wie `Date#getTime()`.
pub(crate) struct PgMs(pub i64);

impl<'a> tokio_postgres::types::FromSql<'a> for PgMs {
    fn from_sql(_ty: &tokio_postgres::types::Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let b: [u8; 8] = raw.try_into()?;
        Ok(Self(i64::from_be_bytes(b).div_euclid(1000) + 946_684_800_000))
    }
    fn accepts(ty: &tokio_postgres::types::Type) -> bool {
        *ty == tokio_postgres::types::Type::TIMESTAMPTZ
    }
}

/// JSON-Antwort als fertiger Text (wie `json(res, status, body)`: gleicher Inhaltstyp).
pub(crate) fn json_raw(status: u16, text: String) -> ApiResponse {
    ApiResponse { status, body: Value::Null, raw: Some((vec![("content-type".into(), "application/json; charset=utf-8".into())], text)) }
}

/// Zahl wie `JSON.stringify` (V8 `Number::toString`), schnell für die häufigen Fälle: ganze Zahlen bis 2^53 und Werte
/// in [1e-6, 1e21) mit höchstens 15 gültigen Stellen (dort ist die kürzeste eindeutige Ziffernfolge einzig, Rusts
/// Ausgabe also gleich V8); sonst `dvhub_core::http::js_number`.
pub(crate) fn fast_js_number(x: f64, out: &mut String) {
    use std::fmt::Write;
    if x.is_finite() && x == x.trunc() && x.abs() < 9_007_199_254_740_992.0 {
        let _ = write!(out, "{}", x as i64);
        return;
    }
    let a = x.abs();
    if x.is_finite() && (1e-6..1e21).contains(&a) {
        let start = out.len();
        let _ = write!(out, "{x}");
        let sig = out[start..].trim_start_matches(['-', '0', '.']).bytes().filter(u8::is_ascii_digit).count();
        if sig <= 15 {
            return;
        }
        out.truncate(start);
    }
    out.push_str(&dvhub_core::http::js_number(x));
}

/// `Number(x) || 0`.
pub(crate) use dvhub_config::js::to_number_or_zero as num_or0;

/// `x == null ? 0 : Number(x)`.
fn nz(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null) => 0.0,
        v => jsv::number(v),
    }
}

/// Node `isoTimestamp(v)` / `new Date(v).toISOString()` für ISO-Text.
fn iso_timestamp(s: &str) -> String {
    jsv::parse_ms(s).map_or_else(|| s.to_string(), jsv::iso)
}

fn slot_rank_sql() -> String {
    slot_source_rank_sql("source_kind", "meta_json")
}

/// `JSON.stringify(series)` gepackt (gzip) – dieselbe Form wie Node, damit die Ablage austauschbar bleibt.
pub(crate) fn encode_hourly(series: &HourlyChunk) -> Vec<u8> {
    use std::io::Write;
    let mut o = Map::new();
    for (k, idx, kwh) in series {
        o.insert(k.clone(), json!([idx, kwh.iter().map(|x| jn(*x)).collect::<Vec<_>>()]));
    }
    // Zahlen kürzest und eindeutig (serde_json/ryu): Node liest dieselben Doubles zurück. Nicht `json_text` – dessen
    // V8-genaue Zahlenschrift kostet je Zahl ~1 µs (Jahr ≈ 250 000 Zahlen), die Ablage braucht sie nicht.
    let text = serde_json::to_vec(&Value::Object(o)).unwrap_or_default();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = enc.write_all(&text);
    enc.finish().unwrap_or_default()
}

/// `JSON.parse(gunzipSync(payload))`; kaputt → `None` (neu rechnen).
pub(crate) fn decode_hourly(bytes: &[u8]) -> Option<HourlyChunk> {
    use std::io::Read;
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes).read_to_string(&mut text).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let mut out = Vec::new();
    for (k, pair) in v.as_object()? {
        let idx: Vec<i64> = pair.get(0)?.as_array()?.iter().map(|x| x.as_f64().map_or(0, |f| f as i64)).collect();
        let kwh: Vec<f64> = pair.get(1)?.as_array()?.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect();
        out.push((k.clone(), idx, kwh));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeitraeume_wie_node() {
        assert_eq!(resolve_range("week", "2026-11-18"), ("2026-11-12T00:00:00.000Z".into(), "2026-11-19T00:00:00.000Z".into()));
        assert_eq!(resolve_range("month", "2026-12-25").0, "2026-12-01T00:00:00.000Z");
        assert_eq!(resolve_range("month", "2026-12-25").1, "2027-01-01T00:00:00.000Z");
        assert_eq!(resolve_range("all", "2026-05-01"), ("2015-01-01T00:00:00.000Z".into(), "2027-01-01T00:00:00.000Z".into()));
        assert_eq!(berlin_day_start_iso("2026-10-25T00:00:00.000Z"), "2026-10-24T22:00:00.000Z");
        assert_eq!(berlin_day_start_iso("2026-01-01T00:00:00.000Z"), "2025-12-31T23:00:00.000Z");
        let c = hourly_chunks("2025-12-31T23:00:00.000Z", "2026-12-31T23:00:00.000Z");
        assert_eq!(c.len(), 12);
        assert!(c.iter().all(|c| c.full_month));
        assert_eq!(iso_week(jsv::date_utc_ms(2027, 1, 1)), (2026, 53));
        assert_eq!(iso_week(jsv::date_utc_ms(2026, 12, 8)), (2026, 50));
    }

    #[test]
    fn pruefung_wie_node() {
        assert!(validate(Some("day"), Some("2026-02-30")).is_some());
        assert!(validate(Some("hour"), Some("2026-02-03")).is_some());
        assert!(validate(Some("day"), None).is_some());
        assert!(validate(Some("day"), Some("2024-02-29")).is_none());
        assert_eq!(bucket_labels_for_view("week", "2026-11-12T00:00:00.000Z")[0], "Do");
        assert_eq!(bucket_labels_for_view("month", "2026-11-01T00:00:00.000Z").len(), 30);
        let jan = bucket_labels_for_view("month", "2026-01-01T00:00:00.000Z");
        assert_eq!((jan.len(), jan[30].as_str()), (31, "31.01."));
        assert_eq!(bucket_labels_for_view("month", "2026-02-01T00:00:00.000Z").len(), 28);
        // 31. Januar landet in einem eigenen Feld, nicht im Feld des 30.
        let row = |ts: &str, kw: f64| BRow { key: "k".into(), ts: ts.into(), value: kw * 1000.0, value_avg: None, resolution: 3600.0 };
        let rows = [row("2026-01-30T10:00:00.000Z", 1.0), row("2026-01-31T10:00:00.000Z", 2.0)];
        let v = bucket_series_kwh(&rows, "k", "month", "2026-01-01T00:00:00.000Z");
        assert_eq!((v.len(), v[29], v[30]), (31, 1.0, 2.0));
    }

    /// S13-Historie: Grenzen der Negativpreis-Karte = Berliner Mitternacht (Winter +1 h, Sommer +2 h).
    #[test]
    fn negativpreis_grenzen_sind_berliner_mitternacht() {
        let (s, e) = resolve_range("month", "2026-01-15");
        assert_eq!(
            (berlin_day_start_iso(&s).as_str(), berlin_day_start_iso(&e).as_str()),
            ("2025-12-31T23:00:00.000Z", "2026-01-31T23:00:00.000Z")
        );
        let (s, _) = resolve_range("month", "2026-07-15");
        assert_eq!(berlin_day_start_iso(&s), "2026-06-30T22:00:00.000Z");
    }

    #[test]
    fn zahlen_wie_json_stringify() {
        for x in [
            0.0,
            -0.0,
            1.0,
            -3.0,
            12.345,
            0.1 + 0.2,
            1e-7,
            1e21,
            123456.789,
            -0.001,
            5e-324,
            1.7976931348623157e308,
            9007199254740993.0,
            0.000001,
        ] {
            let mut s = String::new();
            fast_js_number(x, &mut s);
            assert_eq!(s, dvhub_core::http::js_number(x), "{x}");
        }
    }

    #[test]
    fn methodenname_wie_node() {
        assert_eq!(handler_name("day-profile"), "getDayProfile");
        assert_eq!(handler_name("dayProfile"), "getDayProfile");
        assert_eq!(handler_name("top10"), "getTop10");
        assert_eq!(handler_name(""), "get");
    }

    #[test]
    fn ablage_hin_und_zurueck() {
        let s: HourlyChunk = vec![("pv_total_w".into(), vec![0, 5], vec![0.25, 1.0])];
        assert_eq!(decode_hourly(&encode_hourly(&s)), Some(s));
        assert_eq!(decode_hourly(b"kaputt"), None);
    }
}
