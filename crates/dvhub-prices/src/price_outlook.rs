//! Preisprognose aus der Residuallast von dvhub.online (Node `services/optimizer/price-outlook.js` @84694cce).
//!
//! `GET /v1/residual-load/outlook` (öffentlich): Börsenpreis DE-LU je Stunde, P10/P50/P90 in €/MWh. Echte
//! Day-Ahead-Preise haben immer Vorrang; der Schwanz beginnt am Ende der lückenlosen echten Preise und nimmt P50.
//! Rückfall auf die letzte gültige Prognose (Platte, höchstens 48 h alt). Nur Preiszone DE-LU.

use crate::fetch::{Fetch, Request};
use crate::js::{self, jnum, jopt, round_eps};
use crate::price_store::ProviderStore;
use crate::user_energy_pricing::CompiledPricing;
use dvhub_core::{EventLog, Severity};
use dvhub_types::Clock;
use dvhub_types::tz::iso_string;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

pub const SLOT_MS: i64 = 15 * 60 * 1000;
const HOUR_MS: i64 = 3_600_000;
const HOUR_F: f64 = 3_600_000.0;
pub const MIN_REAL_AHEAD_MS: i64 = 75 * 60 * 1000;
pub const OUTLOOK_PATH: &str = "/v1/residual-load/outlook";
pub const OUTLOOK_ZONE: &str = "DE-LU";
pub const OUTLOOK_SCHEMA_VERSION: f64 = 1.0;
pub const OUTLOOK_MAX_AGE_MS: i64 = 48 * HOUR_MS;
pub const OUTLOOK_FETCH_TIMEOUT_MS: u64 = 15_000;
pub const OUTLOOK_RETRY_MS: i64 = 10 * 60_000;
pub const OUTLOOK_REFRESH_MAX_MS: i64 = 3 * HOUR_MS;
pub const OUTLOOK_UPDATE_TIMES_UTC: [(i64, i64); 4] = [(8, 15), (12, 30), (15, 0), (20, 15)];
const UPDATE_MARGIN_MS: i64 = 10 * 60_000;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const PRICE_MIN_EUR_MWH: f64 = -1000.0;
const PRICE_MAX_EUR_MWH: f64 = 10_000.0;
const MAX_HOURS: usize = 8 * 24;
const IMPORT_MEMO_TTL_MS: i64 = 60_000;

fn finite_or_null(v: Option<&Value>) -> Option<f64> {
    if js::nullish_or_empty(v) {
        return None;
    }
    let n = js::number(v);
    n.is_finite().then_some(n)
}

fn round2(v: f64) -> f64 {
    round_eps(v, 2)
}

fn iso_f(ms: f64) -> Value {
    iso_string(ms).map_or(Value::Null, Value::from)
}

/// `Date.parse(x)` für JSON-Werte (nur Zeichenketten sind ISO-Zeiten; sonst NaN).
fn date_parse_value(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_str).and_then(js::date_parse)
}

/// Eine Prognose-Stunde (€/MWh).
#[derive(Debug, Clone, PartialEq)]
pub struct Hour {
    pub ms: f64,
    pub p10: Option<f64>,
    pub p50: Option<f64>,
    pub p90: Option<f64>,
    pub lead_days: Option<f64>,
}

/// Geprüfte Prognose (`parseOutlook(...).outlook`).
#[derive(Debug, Clone, PartialEq)]
pub struct Outlook {
    /// `None` = Feld fehlt (nur bei Prognosen aus Tests/Vektoren; `parseOutlook` setzt alle).
    pub issued_at: Option<Value>,
    pub issued_ms: f64,
    pub last_known_day: Option<Value>,
    pub bidding_zone: Option<Value>,
    pub model_version: Option<Value>,
    pub schema_version: Option<Value>,
    pub stale: bool,
    pub hours: Vec<Hour>,
}

impl Outlook {
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        put(&mut m, "issuedAt", self.issued_at.as_ref());
        m.insert("issuedMs".into(), jnum(self.issued_ms));
        put(&mut m, "lastKnownDay", self.last_known_day.as_ref());
        put(&mut m, "biddingZone", self.bidding_zone.as_ref());
        put(&mut m, "modelVersion", self.model_version.as_ref());
        put(&mut m, "schemaVersion", self.schema_version.as_ref());
        m.insert("stale".into(), Value::Bool(self.stale));
        let hours = self
            .hours
            .iter()
            .map(|h| json!({ "ms": jnum(h.ms), "p10": jopt(h.p10), "p50": jopt(h.p50), "p90": jopt(h.p90), "leadDays": jopt(h.lead_days) }))
            .collect();
        m.insert("hours".into(), Value::Array(hours));
        Value::Object(m)
    }

    /// Aus der JSON-Form (wie `to_json`, z. B. aus Vektoren) lesen; `None`, wenn `hours` keine Liste ist.
    pub fn from_json(v: &Value) -> Option<Self> {
        let hours = v.get("hours")?.as_array()?;
        let f = |x: Option<&Value>| x.and_then(Value::as_f64);
        Some(Self {
            issued_at: v.get("issuedAt").cloned(),
            issued_ms: f(v.get("issuedMs")).unwrap_or(f64::NAN),
            last_known_day: v.get("lastKnownDay").cloned(),
            bidding_zone: v.get("biddingZone").cloned(),
            model_version: v.get("modelVersion").cloned(),
            schema_version: v.get("schemaVersion").cloned(),
            stale: js::is_true(v.get("stale")),
            hours: hours
                .iter()
                .map(|h| Hour {
                    ms: f(h.get("ms")).unwrap_or(f64::NAN),
                    p10: f(h.get("p10")),
                    p50: f(h.get("p50")),
                    p90: f(h.get("p90")),
                    lead_days: f(h.get("leadDays")),
                })
                .collect(),
        })
    }

    fn zone_is_de_lu(&self) -> bool {
        self.bidding_zone.as_ref().and_then(Value::as_str) == Some(OUTLOOK_ZONE)
    }
}

/// `parseOutlook(body)` → `Ok(outlook)` oder `Err(reason)` (`invalid`, `schema`, `empty`).
pub fn parse_outlook(body: &Value) -> Result<Outlook, &'static str> {
    let Value::Object(b) = body else { return Err("invalid") };
    let schema = match b.get("schema_version") {
        None => OUTLOOK_SCHEMA_VERSION,
        v => js::number(v),
    };
    if schema != OUTLOOK_SCHEMA_VERSION {
        return Err("schema");
    }
    let issued = b.get("issued_at").filter(|v| js::truthy(Some(v)));
    let issued_ms = match issued {
        Some(Value::String(s)) => js::date_parse(s),
        Some(other) => js::date_parse(&js::to_js_string(Some(other))),
        None => None,
    }
    .ok_or("invalid")?;
    let zone =
        b.get("bidding_zone").and_then(Value::as_str).map(|s| s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')).unwrap_or("");
    if zone.is_empty() {
        return Err("invalid");
    }
    let list = b.get("hours").and_then(Value::as_array).ok_or("invalid")?;
    let mut by_ms: Vec<Hour> = Vec::new();
    let mut index: HashMap<i64, usize> = HashMap::new();
    for h in list.iter().take(MAX_HOURS * 2) {
        let ts = h.get("ts").filter(|v| js::truthy(Some(v)));
        let Some(ms) = ts.and_then(|t| match t {
            Value::String(s) => js::date_parse(s),
            other => js::date_parse(&js::to_js_string(Some(other))),
        }) else {
            continue;
        };
        if ms % HOUR_MS != 0 {
            continue;
        }
        let p = h.get("price_eur_mwh");
        let Some(p50) = finite_or_null(p.and_then(|p| p.get("p50"))) else { continue };
        if !(PRICE_MIN_EUR_MWH..=PRICE_MAX_EUR_MWH).contains(&p50) {
            continue;
        }
        let mut p10 = finite_or_null(p.and_then(|p| p.get("p10")));
        let mut p90 = finite_or_null(p.and_then(|p| p.get("p90")));
        match (p10, p90) {
            (Some(a), Some(b)) if a <= p50 && p50 <= b => {}
            _ => {
                p10 = None;
                p90 = None;
            }
        }
        let hour = Hour { ms: ms as f64, p10, p50: Some(p50), p90, lead_days: finite_or_null(h.get("lead_days")) };
        // Map.set: gleicher Schlüssel überschreibt den Wert, behält aber die erste Stelle
        match index.get(&ms) {
            Some(&i) => by_ms[i] = hour,
            None => {
                index.insert(ms, by_ms.len());
                by_ms.push(hour);
            }
        }
    }
    by_ms.sort_by(|a, b| a.ms.total_cmp(&b.ms));
    by_ms.truncate(MAX_HOURS);
    if by_ms.is_empty() {
        return Err("empty");
    }
    let s = |k: &str| b.get(k).filter(|v| v.is_string()).cloned().unwrap_or(Value::Null);
    Ok(Outlook {
        issued_at: Some(Value::from(js::iso(issued_ms))),
        issued_ms: issued_ms as f64,
        last_known_day: Some(s("last_known_day")),
        bidding_zone: Some(Value::from(zone.to_string())),
        model_version: Some(s("model_version")),
        schema_version: Some(jnum(schema)),
        stale: js::is_true(b.get("stale")),
        hours: by_ms,
    })
}

/// `parseOutlook(body)` in Node-Form (`{ok, outlook}` bzw. `{ok:false, reason}`).
pub fn parse_outlook_json(body: &Value) -> Value {
    match parse_outlook(body) {
        Ok(o) => json!({ "ok": true, "outlook": o.to_json() }),
        Err(r) => json!({ "ok": false, "reason": r }),
    }
}

/// `outlookUsable(outlook, {nowMs, maxAgeMs})` → `Ok(())` oder Grund.
pub fn outlook_usable(outlook: Option<&Outlook>, now_ms: f64, max_age_ms: f64) -> Result<(), &'static str> {
    let Some(o) = outlook else { return Err("none") };
    if !o.zone_is_de_lu() {
        return Err("zone");
    }
    if o.issued_ms > now_ms + HOUR_F {
        return Err("future");
    }
    if now_ms - o.issued_ms > max_age_ms {
        return Err("too_old");
    }
    match o.hours.last() {
        Some(last) if last.ms + HOUR_F > now_ms => Ok(()),
        _ => Err("expired"),
    }
}

/// Obergrenze der erzeugten Verlängerungs-Slots (14 Tage in Viertelstunden).
const MAX_ADDED_SLOTS: usize = 14 * 96;

/// Echte Preise: Ende (exklusiv) und Slot-Länge (`realPriceCoverage`). Ohne gültige Slots: `end = -∞`.
pub fn real_price_coverage(slots: &[Value]) -> (f64, f64) {
    let starts: BTreeSet<i64> = slots
        .iter()
        .filter(|s| js::truthy(Some(s)) && js::number(s.get("ctKwh")).is_finite())
        .filter_map(|s| date_parse_value(s.get("start")))
        .collect();
    let starts: Vec<i64> = starts.into_iter().collect();
    let Some(last) = starts.last() else { return (f64::NEG_INFINITY, SLOT_MS as f64) };
    let mut step = i64::MAX;
    for w in starts.windows(2) {
        // Befund V-PREIS2: Abstände unter einer Viertelstunde (kaputte Zeitstempel, z. B. 1 ms) sind keine Preisauflösung; sie
        // würden die Verlängerung auf Millionen Einträge aufblähen. Node hat denselben Fehler (`price-outlook.js:167–176`).
        if w[1] - w[0] >= SLOT_MS {
            step = step.min(w[1] - w[0]);
        }
    }
    let step = if step == i64::MAX || step <= 0 { SLOT_MS } else { step };
    ((last + step) as f64, step as f64)
}

/// `realPriceCoverage` in Node-Form `{end, stepMs}`.
pub fn real_price_coverage_json(slots: &Value) -> Value {
    let list = slots.as_array().map_or(&[][..], Vec::as_slice);
    let (end, step) = real_price_coverage(list);
    json!({ "end": if end.is_finite() { jnum(end) } else { json!({"$num": "-Infinity"}) }, "stepMs": jnum(step) })
}

/// Ergebnis von [`fill_price_slots_from_outlook`].
#[derive(Debug, Clone, PartialEq)]
pub struct FillResult {
    pub slots: Vec<Value>,
    pub estimate: Value,
    pub reason: Option<&'static str>,
}

impl FillResult {
    pub fn to_json(&self) -> Value {
        json!({ "slots": self.slots, "estimate": self.estimate, "reason": self.reason })
    }
}

/// `fillPriceSlotsFromOutlook(priceSlots, {outlook, untilMs, nowMs})`.
pub fn fill_price_slots_from_outlook(list: &[Value], outlook: Option<&Outlook>, until_ms: f64, now_ms: f64) -> FillResult {
    let unchanged = |reason| FillResult { slots: list.to_vec(), estimate: Value::Null, reason: Some(reason) };
    let real: Vec<Value> = list
        .iter()
        .filter(|s| {
            js::truthy(Some(s))
                && js::truthy(s.get("start"))
                && js::number(s.get("ctKwh")).is_finite()
                && date_parse_value(s.get("start")).is_some()
        })
        .cloned()
        .collect();
    if real.is_empty() {
        return unchanged("no_real_prices");
    }
    let (from_ms, step_ms) = real_price_coverage(&real);
    if from_ms < now_ms + MIN_REAL_AHEAD_MS as f64 {
        return unchanged("real_prices_short");
    }
    if !until_ms.is_finite() || from_ms >= until_ms {
        return unchanged("covered");
    }
    let Some(o) = outlook.filter(|o| !o.hours.is_empty()) else { return unchanged("no_outlook") };
    // new Map(hours.map(h => [h.ms, h])): letzter gewinnt
    let mut by_hour: HashMap<i64, &Hour> = HashMap::new();
    for h in &o.hours {
        if h.ms.is_finite() {
            by_hour.insert(h.ms as i64, h);
        }
    }
    let per_slot = (dvhub_types::js::math_round(step_ms / SLOT_MS as f64) as i64).max(1);
    let mut added: Vec<Value> = Vec::new();
    let mut start = from_ms;
    while start < until_ms && added.len() < MAX_ADDED_SLOTS {
        let mut quarters: Vec<&Hour> = Vec::new();
        for k in 0..per_slot {
            let q = start as i64 + k * SLOT_MS;
            match by_hour.get(&(q - q.rem_euclid(HOUR_MS))) {
                Some(h) => quarters.push(h),
                None => break,
            }
        }
        if (quarters.len() as i64) < per_slot {
            break;
        }
        let mean = |f: fn(&Hour) -> Option<f64>| -> Option<f64> {
            let vals: Vec<Option<f64>> = quarters.iter().map(|h| f(h)).collect();
            if vals.iter().all(|v| v.is_some_and(f64::is_finite)) {
                Some(vals.iter().fold(0.0, |a, v| a + v.unwrap_or(0.0)) / vals.len() as f64)
            } else {
                None
            }
        };
        let p50 = mean(|h| h.p50);
        let p10 = mean(|h| h.p10);
        let p90 = mean(|h| h.p90);
        added.push(json!({
            "start": iso_f(start),
            "end": iso_f(start + step_ms),
            "ctKwh": jnum(round2(p50.unwrap_or(0.0) / 10.0)),
            "confidence": 0.5,
            "estimated": true,
            "priceSource": "residual_load",
            "p10CtKwh": jopt(p10.map(|v| round2(v / 10.0))),
            "p90CtKwh": jopt(p90.map(|v| round2(v / 10.0))),
        }));
        start += step_ms;
    }
    if added.is_empty() {
        return unchanged("gap");
    }
    let n = added.len() as f64;
    let leads: Vec<f64> = o
        .hours
        .iter()
        .filter(|h| h.ms >= from_ms - HOUR_F && h.ms < from_ms + n * step_ms)
        .filter_map(|h| h.lead_days)
        .filter(|v| v.is_finite())
        .collect();
    let lead_max = leads.iter().copied().reduce(f64::max);
    let mut estimate = serde_json::Map::new();
    estimate.insert("estimatedSlots".into(), json!(added.len()));
    estimate.insert("from".into(), added[0].get("start").cloned().unwrap_or(Value::Null));
    estimate.insert("until".into(), iso_f(from_ms + n * step_ms));
    estimate.insert("method".into(), json!("residual_load_p50"));
    estimate.insert("source".into(), json!("dvhub.online"));
    put(&mut estimate, "issuedAt", o.issued_at.as_ref());
    put(&mut estimate, "lastKnownDay", o.last_known_day.as_ref());
    put(&mut estimate, "modelVersion", o.model_version.as_ref());
    estimate.insert("leadDaysMax".into(), jopt(lead_max));
    let estimate = Value::Object(estimate);
    let mut slots = list.to_vec();
    slots.extend(added);
    FillResult { slots, estimate, reason: None }
}

/// `outlookContiguousEndMs(outlook, fromMs)`.
pub fn outlook_contiguous_end_ms(outlook: Option<&Outlook>, from_ms: f64) -> Option<f64> {
    let o = outlook?;
    if !from_ms.is_finite() {
        return None;
    }
    let have: HashSet<i64> = o.hours.iter().filter(|h| h.ms.is_finite()).map(|h| h.ms as i64).collect();
    let mut h = from_ms - from_ms.rem_euclid(HOUR_F);
    if h.fract() != 0.0 || !have.contains(&(h as i64)) {
        return None;
    }
    while have.contains(&(h as i64)) {
        h += HOUR_F;
    }
    Some(h)
}

/// `nextScheduledFetchMs(ms)`: nächster Termin (UTC + 10 min) nach `ms`.
pub fn next_scheduled_fetch_ms(ms: i64) -> i64 {
    let day = ms.div_euclid(86_400_000) * 86_400_000;
    for k in 0..2 {
        for (h, m) in OUTLOOK_UPDATE_TIMES_UTC {
            let t = day + k * 86_400_000 + (h * 60 + m) * 60_000 + UPDATE_MARGIN_MS;
            if t > ms {
                return t;
            }
        }
    }
    ms + OUTLOOK_REFRESH_MAX_MS
}

/// `outlookFetchDue({cache, lastAttemptAt, lastAttemptOk}, nowMs)`; `fetched_at` = `Number(cache?.fetchedAt)`.
pub fn outlook_fetch_due(
    has_cache: bool,
    fetched_at: f64,
    last_attempt_at: Option<f64>,
    last_attempt_ok: Option<bool>,
    now_ms: f64,
) -> bool {
    if let Some(at) = last_attempt_at
        && at.is_finite()
        && last_attempt_ok == Some(false)
        && now_ms - at < OUTLOOK_RETRY_MS as f64
    {
        return false;
    }
    if !has_cache || !fetched_at.is_finite() {
        return true;
    }
    if now_ms - fetched_at >= OUTLOOK_REFRESH_MAX_MS as f64 {
        return true;
    }
    now_ms >= next_scheduled_fetch_ms(fetched_at as i64) as f64
}

/// `priceOutlookSetting(cfg)`: `on`, `off` oder `auto`.
pub fn price_outlook_setting(cfg: &Value) -> &'static str {
    match cfg.get("epex").and_then(|e| e.get("priceOutlook")) {
        Some(Value::Bool(true)) => "on",
        Some(Value::Bool(false)) => "off",
        v => {
            let t = match v {
                None | Some(Value::Null) => String::new(),
                other => js::to_js_string(other),
            };
            match t.trim().to_lowercase().as_str() {
                "on" => "on",
                "off" => "off",
                _ => "auto",
            }
        }
    }
}

/// `outlookDisabledReason(cfg)`: `prices_off`, `switched_off`, `source_public`, `zone` oder `None` (= ruft ab).
pub fn outlook_disabled_reason(cfg: &Value) -> Option<&'static str> {
    let epex = cfg.get("epex").filter(|e| js::truthy(Some(e)));
    let at = |k: &str| epex.and_then(|e| e.get(k));
    if matches!(at("enabled"), Some(Value::Bool(false))) {
        return Some("prices_off");
    }
    let setting = price_outlook_setting(cfg);
    if setting == "off" {
        return Some("switched_off");
    }
    let or = |k: &str, d: &str| if js::truthy(at(k)) { js::to_js_string(at(k)) } else { d.to_string() };
    if setting == "auto" && or("priceSource", "dvhub") == "public" {
        return Some("source_public");
    }
    if or("bzn", OUTLOOK_ZONE) != OUTLOOK_ZONE {
        return Some("zone");
    }
    None
}

/// Börsen-Stunde für die Anzeige (ct/kWh).
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayHour {
    pub ts: f64,
    pub p50: f64,
    pub p10: Option<f64>,
    pub p90: Option<f64>,
    pub lead_days: Option<f64>,
}

/// `importPriceOutlookSlots(hours, {pricing, timeZone, nowMs})`: Bezugspreis-Prognose je Viertelstunde.
pub fn import_price_outlook_slots(
    store: &ProviderStore,
    hours: &[DisplayHour],
    pricing: &CompiledPricing,
    time_zone: &str,
    now_ms: f64,
) -> Vec<Value> {
    let import_of = |ts: f64, market: Option<f64>| -> Option<f64> {
        let m = market.filter(|m| m.is_finite())?;
        let row = json!({ "ts": jnum(ts), "ct_kwh": jnum(m) });
        pricing.import_price(store, Some(&row), time_zone).filter(|c| c.is_finite()).map(round2)
    };
    let mut out = Vec::new();
    for h in hours {
        let mut ts = h.ts;
        while ts < h.ts + HOUR_F {
            if ts + (SLOT_MS as f64) <= now_ms {
                ts += SLOT_MS as f64;
                continue;
            }
            let p50 = import_of(ts, Some(h.p50));
            let (mut p10, mut p90) = (None, None);
            if p50.is_some()
                && h.p10.is_some()
                && h.p90.is_some()
                && let (Some(lo), Some(hi)) = (import_of(ts, h.p10), import_of(ts, h.p90))
            {
                p10 = Some(lo.min(hi));
                p90 = Some(lo.max(hi));
            }
            let mut slot = json!({ "ts": jnum(ts), "p50": jopt(p50), "p10": jopt(p10), "p90": jopt(p90) });
            // Zeitvariable Bänder (A-P14-22): Zone je Slot, nur wenn welche eingetragen sind (sonst wie Node).
            if pricing.has_time_bands()
                && let Value::Object(m) = &mut slot
            {
                let band = pricing.band_at(ts as i64, time_zone);
                m.insert("bandId".into(), band.map_or(Value::Null, |b| Value::from(b.id.clone())));
                m.insert("bandLabel".into(), band.map_or(Value::Null, |b| Value::from(b.label.clone())));
            }
            out.push(slot);
            ts += SLOT_MS as f64;
        }
    }
    out
}

/// Was gerade gilt (`priceOutlook.current()`).
#[derive(Debug, Clone, PartialEq)]
pub struct Current {
    pub status: &'static str,
    pub reason: Option<String>,
    pub outlook: Option<Arc<Outlook>>,
    pub issued_at: Value,
    pub fetched_at: Value,
    pub unavailable_since: Value,
    pub last_error: Option<String>,
    pub server_stale: bool,
}

impl Current {
    pub fn to_json(&self) -> Value {
        json!({
            "issuedAt": self.issued_at,
            "fetchedAt": self.fetched_at,
            "lastError": self.last_error,
            "serverStale": self.server_stale,
            "status": self.status,
            "reason": self.reason,
            "outlook": self.outlook.as_ref().map_or(Value::Null, |o| o.to_json()),
            "unavailableSince": self.unavailable_since,
        })
    }

    /// Aus der JSON-Form (Vektoren).
    pub fn from_json(v: &Value) -> Option<Self> {
        if !js::truthy(Some(v)) {
            return None;
        }
        let s = |k: &str| v.get(k).cloned().unwrap_or(Value::Null);
        let status = match v.get("status").and_then(Value::as_str) {
            Some("live") => "live",
            Some("cached") => "cached",
            Some("off") => "off",
            Some("unavailable") => "unavailable",
            _ => "",
        };
        Some(Self {
            status,
            reason: v.get("reason").and_then(Value::as_str).map(str::to_string),
            outlook: v.get("outlook").filter(|o| js::truthy(Some(o))).and_then(Outlook::from_json).map(Arc::new),
            issued_at: s("issuedAt"),
            fetched_at: s("fetchedAt"),
            unavailable_since: s("unavailableSince"),
            last_error: v.get("lastError").and_then(Value::as_str).map(str::to_string),
            server_stale: js::is_true(v.get("serverStale")),
        })
    }
}

/// Zwischenspeicher der Bezugspreis-Prognose (Node `importMemo`, 60 s).
#[derive(Default)]
pub struct ImportMemo {
    inner: Mutex<Option<MemoEntry>>,
}

struct MemoEntry {
    outlook: Arc<Outlook>,
    key: String,
    estimate: Option<(f64, f64)>,
    at: f64,
    slots: Vec<Value>,
}

impl ImportMemo {
    fn get_or_compute(
        &self,
        store: &ProviderStore,
        hours: &[DisplayHour],
        outlook: Option<&Arc<Outlook>>,
        real_end: f64,
        pricing: &Value,
        time_zone: &str,
        now_ms: f64,
    ) -> Vec<Value> {
        let key = format!("{}|{time_zone}|{}|{}", js::num_to_string(real_end), (now_ms / SLOT_MS as f64).floor(), js::stringify(pricing));
        let estimate = store.estimate().map(|e| (e.slope, e.intercept));
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(m), Some(o)) = (g.as_ref(), outlook)
            && Arc::ptr_eq(&m.outlook, o)
            && m.key == key
            && m.estimate == estimate
            && now_ms >= m.at
            && now_ms - m.at < IMPORT_MEMO_TTL_MS as f64
        {
            return m.slots.clone();
        }
        *g = None;
        let slots = import_price_outlook_slots(store, hours, &CompiledPricing::new(pricing), time_zone, now_ms);
        if let Some(o) = outlook {
            *g = Some(MemoEntry { outlook: Arc::clone(o), key, estimate, at: now_ms, slots: slots.clone() });
        }
        slots
    }
}

/// `buildPriceOutlookPayload({state, cfg, priceOutlook, nowMs})` – Antwort für `GET /api/price/outlook`.
/// `epex_data` = `state.epex.data`, `eos_price_tail` = `state.optimizer.eosPriceTail`, `cur` = `priceOutlook.current()`
/// (`None` ohne Dienst).
pub fn build_price_outlook_payload(
    store: &ProviderStore,
    memo: &ImportMemo,
    epex_data: Option<&Value>,
    eos_price_tail: Option<&Value>,
    cfg: &Value,
    cur: Option<&Current>,
    now_ms: f64,
) -> Value {
    let rows = epex_data.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let real: Vec<Value> = rows
        .iter()
        .filter(|r| js::number(r.get("ts")).is_finite() && js::number(r.get("ct_kwh")).is_finite())
        .map(|r| json!({ "start": iso_f(js::number(r.get("ts"))), "ctKwh": jnum(js::number(r.get("ct_kwh"))) }))
        .collect();
    let (real_end, _) = real_price_coverage(&real);
    let epex = cfg.get("epex");
    let zone = epex
        .and_then(|e| e.get("bzn"))
        .filter(|v| js::truthy(Some(v)))
        .map_or_else(|| OUTLOOK_ZONE.to_string(), |v| js::to_js_string(Some(v)));
    let mut hours: Vec<DisplayHour> = Vec::new();
    if let Some(o) = cur.and_then(|c| c.outlook.as_ref()) {
        for h in &o.hours {
            if h.ms + HOUR_F <= now_ms {
                continue;
            }
            if real_end.is_finite() && h.ms < real_end {
                continue;
            }
            hours.push(DisplayHour {
                ts: h.ms,
                p50: round2(h.p50.unwrap_or(0.0) / 10.0),
                p10: h.p10.map(|v| round2(v / 10.0)),
                p90: h.p90.map(|v| round2(v / 10.0)),
                lead_days: h.lead_days,
            });
        }
    }
    let pricing = cfg.get("userEnergyPricing").filter(|p| js::truthy(Some(p))).cloned().unwrap_or_else(js::empty_obj);
    let tz_name = cfg
        .get("optimizer")
        .and_then(|o| o.get("timezone"))
        .filter(|v| js::truthy(Some(v)))
        .map_or_else(|| crate::tz::BERLIN.to_string(), |v| js::to_js_string(Some(v)));
    let import_slots = memo.get_or_compute(store, &hours, cur.and_then(|c| c.outlook.as_ref()), real_end, &pricing, &tz_name, now_ms);
    let tail = eos_price_tail.filter(|t| js::truthy(Some(t)));
    let o = cur.and_then(|c| c.outlook.as_ref());
    json!({
        "ok": true,
        "status": cur.map(|c| c.status).filter(|s| !s.is_empty()).unwrap_or("unavailable"),
        "reason": match cur { Some(c) => c.reason.clone().map_or(Value::Null, Value::from), None => Value::from("no_service") },
        "zone": zone,
        "source": "dvhub.online",
        "unit": "ct/kWh",
        "issuedAt": cur.map_or(Value::Null, |c| c.issued_at.clone()),
        "fetchedAt": cur.map_or(Value::Null, |c| c.fetched_at.clone()),
        "unavailableSince": cur.map_or(Value::Null, |c| c.unavailable_since.clone()),
        "lastKnownDay": o.and_then(|o| o.last_known_day.clone()).unwrap_or(Value::Null),
        "modelVersion": o.and_then(|o| o.model_version.clone()).unwrap_or(Value::Null),
        "realUntil": if real_end.is_finite() { iso_f(real_end) } else { Value::Null },
        "hours": hours.iter().map(|h| json!({
            "ts": jnum(h.ts), "p50": jnum(h.p50), "p10": jopt(h.p10), "p90": jopt(h.p90), "leadDays": jopt(h.lead_days)
        })).collect::<Vec<_>>(),
        "importSlots": import_slots,
        "eosTail": match tail {
            Some(t) => json!({
                "used": js::is_true(t.get("used")),
                "why": nn(t.get("why")),
                "from": nn(t.get("from")),
                "until": nn(t.get("until")),
                "slots": t.get("slots").filter(|v| !v.is_null()).cloned().unwrap_or(json!(0)),
                "at": t.get("at").and_then(Value::as_f64).map_or(Value::Null, iso_f),
            }),
            None => Value::Null,
        },
    })
}

/// Feld nur setzen, wenn vorhanden (JS: `undefined` fällt beim Serialisieren weg).
fn put(m: &mut serde_json::Map<String, Value>, k: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(k.into(), v.clone());
    }
}

/// `x ?? null`.
fn nn(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// `publicPriceTail(tail)` für `/api/eos/plan`.
pub fn public_price_tail(tail: Option<&Value>) -> Value {
    let Some(t) = tail.filter(|t| t.is_object()) else { return Value::Null };
    let look = t.get("lookahead").filter(|l| l.is_object());
    let used = js::is_true(t.get("used"));
    json!({
        "used": used,
        "status": nn(t.get("status")),
        "reason": nn(t.get("reason")),
        "why": nn(t.get("why")),
        "from": nn(t.get("from")),
        "until": nn(t.get("until")),
        "realUntil": nn(t.get("realUntil")),
        "issuedAt": nn(t.get("issuedAt")),
        "unavailableSince": nn(t.get("unavailableSince")),
        "source": if used { Value::from("dvhub.online") } else { Value::Null },
        "lookahead": match look {
            Some(l) => json!({
                "until": nn(l.get("until")),
                "limitedBy": nn(l.get("limitedBy")),
                "pvUntil": nn(l.get("pvUntil")),
                "loadUntil": nn(l.get("loadUntil")),
                "pricesUntil": nn(l.get("pricesUntil")),
                "predictionUntil": nn(l.get("predictionUntil")),
                "tailUntil": nn(l.get("tailUntil")),
            }),
            None => Value::Null,
        },
        "at": t.get("at").and_then(Value::as_f64).map_or(Value::Null, iso_f),
    })
}

// --- Dienst -----------------------------------------------------------------------------------------------------------

/// `getCfg()`.
pub type GetCfg = Arc<dyn Fn() -> Value + Send + Sync>;

struct CacheEntry {
    outlook: Arc<Outlook>,
    body: Value,
    fetched_at: f64,
}

#[derive(Default)]
struct SvcState {
    cache: Option<CacheEntry>,
    unavailable_since: Option<f64>,
    last_attempt_at: Option<f64>,
    last_attempt_ok: Option<bool>,
    last_error: Option<String>,
    last_server_stale: bool,
}

/// `createPriceOutlookService`: holt die Prognose, prüft sie, hält die letzte gültige auf der Platte.
pub struct PriceOutlookService {
    get_cfg: GetCfg,
    fetch: Arc<dyn Fetch>,
    cache_file: Option<PathBuf>,
    clock: Arc<dyn Clock>,
    events: Option<EventLog>,
    user_agent: String,
    state: Mutex<SvcState>,
    inflight: tokio::sync::Mutex<()>,
}

fn read_cache_file(file: Option<&PathBuf>) -> (Option<CacheEntry>, Option<f64>) {
    let Some(file) = file else { return (None, None) };
    let Ok(text) = dvhub_core::durable::read(file).map(|t| String::from_utf8_lossy(&t).into_owned()) else { return (None, None) };
    let Ok(raw) = serde_json::from_str::<Value>(&text) else { return (None, None) };
    let body = raw.get("body").filter(|b| js::truthy(Some(b)));
    let parsed = body.map(parse_outlook);
    let fetched_at = finite_or_null(raw.get("fetchedAt"));
    let unavailable = finite_or_null(raw.get("unavailableSince"));
    let cache = match (parsed, fetched_at, body) {
        (Some(Ok(o)), Some(f), Some(b)) => Some(CacheEntry { outlook: Arc::new(o), body: b.clone(), fetched_at: f }),
        _ => None,
    };
    (cache, unavailable)
}

fn write_cache_file(file: Option<&PathBuf>, data: &Value) {
    let Some(file) = file else { return };
    // Unter der Sperre des Dienstes, nur vormerken; ein Zwischenspeicher, darum ohne fsync.
    let text = format!("{}\n", js::stringify(data));
    dvhub_core::durable::later(file, Some(text.into_bytes()), false, dvhub_core::durable::Flush::Skip, |_| ());
}

impl PriceOutlookService {
    pub fn new(
        get_cfg: GetCfg,
        fetch: Arc<dyn Fetch>,
        cache_file: Option<PathBuf>,
        clock: Arc<dyn Clock>,
        events: Option<EventLog>,
        user_agent: impl Into<String>,
    ) -> Self {
        let (cache, unavailable_since) = read_cache_file(cache_file.as_ref());
        Self {
            get_cfg,
            fetch,
            cache_file,
            clock,
            events,
            user_agent: user_agent.into(),
            state: Mutex::new(SvcState { cache, unavailable_since, ..SvcState::default() }),
            inflight: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SvcState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn persist(&self, s: &SvcState) {
        let data = json!({
            "fetchedAt": s.cache.as_ref().map_or(Value::Null, |c| jnum(c.fetched_at)),
            "body": s.cache.as_ref().map_or(Value::Null, |c| c.body.clone()),
            "unavailableSince": jopt(s.unavailable_since),
        });
        write_cache_file(self.cache_file.as_ref(), &data);
    }

    fn base_url(cfg: &Value) -> String {
        let u = cfg.get("epex").and_then(|e| e.get("priceApiUrl")).filter(|v| js::truthy(Some(v)));
        let s = u.map_or_else(|| "https://dvhub.online".to_string(), |v| js::to_js_string(Some(v)));
        s.trim_end_matches('/').to_string()
    }

    async fn try_fetch(&self, t: f64) -> Result<(Outlook, Value), String> {
        let cfg = (self.get_cfg)();
        let req = Request::get(format!("{}{OUTLOOK_PATH}", Self::base_url(&cfg)), OUTLOOK_FETCH_TIMEOUT_MS)
            .header("accept", "application/json")
            .header("user-agent", self.user_agent.clone());
        let res = self.fetch.fetch(req).await.map_err(|e| match e {
            crate::fetch::FetchError::Timeout => "The operation was aborted due to timeout".to_string(),
            crate::fetch::FetchError::Network(_) => "fetch failed".to_string(),
        })?;
        if !res.ok() {
            return Err(format!("HTTP {}", res.status));
        }
        let text = res.text();
        // text.length zählt UTF-16-Einheiten; für die Größengrenze genügt die Zeichenzahl
        if text.chars().count() > MAX_BODY_BYTES {
            return Err("response_too_large".into());
        }
        let body: Value = serde_json::from_str(&text).map_err(|_| "invalid_json".to_string())?;
        let parsed = parse_outlook(&body).map_err(|r| format!("invalid_outlook:{r}"))?;
        if !parsed.zone_is_de_lu() {
            return Err(format!("zone:{}", js::to_js_string(parsed.bidding_zone.as_ref())));
        }
        outlook_usable(Some(&parsed), t, OUTLOOK_MAX_AGE_MS as f64).map_err(|r| format!("unusable_outlook:{r}"))?;
        Ok((parsed, body))
    }

    /// `fetchOnce()`.
    pub async fn fetch_once(&self) -> bool {
        let t = self.clock.now_ms() as f64;
        self.lock().last_attempt_at = Some(t);
        let r = self.try_fetch(t).await;
        let mut s = self.lock();
        match r {
            Ok((parsed, body)) => {
                s.last_server_stale = parsed.stale;
                let newer = s.cache.as_ref().is_none_or(|c| parsed.issued_ms >= c.outlook.issued_ms);
                if newer {
                    s.cache = Some(CacheEntry { outlook: Arc::new(parsed), body, fetched_at: t });
                } else if let Some(c) = s.cache.as_mut() {
                    c.fetched_at = t;
                }
                s.last_attempt_ok = Some(true);
                s.last_error = None;
                self.persist(&s);
                true
            }
            Err(msg) => {
                s.last_attempt_ok = Some(false);
                if s.last_error.as_deref() != Some(msg.as_str())
                    && let Some(ev) = &self.events
                {
                    ev.push_at(self.clock.now_ms(), "price_outlook_fetch_error", json!({ "error": msg }), Severity::Info);
                }
                s.last_error = Some(msg);
                false
            }
        }
    }

    /// `ensureFresh({force})`: Abruf, wenn fällig; gleichzeitige Aufrufe teilen ihn.
    pub async fn ensure_fresh(&self, force: bool) -> bool {
        if outlook_disabled_reason(&(self.get_cfg)()).is_some() {
            return false;
        }
        let Ok(_guard) = self.inflight.try_lock() else {
            // Ein Abruf läuft: auf ihn warten (Node gibt dasselbe Promise zurück).
            let _wait = self.inflight.lock().await;
            return self.lock().last_attempt_ok == Some(true);
        };
        if !force {
            let s = self.lock();
            let due = outlook_fetch_due(
                s.cache.is_some(),
                s.cache.as_ref().map_or(f64::NAN, |c| c.fetched_at),
                s.last_attempt_at,
                s.last_attempt_ok,
                self.clock.now_ms() as f64,
            );
            if !due {
                return false;
            }
        }
        self.fetch_once().await
    }

    /// `current(nowMs)`: was jetzt gilt.
    pub fn current(&self, now_ms: f64) -> Current {
        let cfg = (self.get_cfg)();
        let off = outlook_disabled_reason(&cfg);
        let mut s = self.lock();
        let issued_at = s.cache.as_ref().and_then(|c| c.outlook.issued_at.clone()).unwrap_or(Value::Null);
        let fetched_at = s.cache.as_ref().map_or(Value::Null, |c| iso_f(c.fetched_at));
        let base = |status, reason: Option<String>, outlook, unavailable_since| Current {
            status,
            reason,
            outlook,
            issued_at: issued_at.clone(),
            fetched_at: fetched_at.clone(),
            unavailable_since,
            last_error: s.last_error.clone(),
            server_stale: s.last_server_stale,
        };
        if let Some(off) = off {
            return base("off", Some(off.to_string()), None, Value::Null);
        }
        let use_r = outlook_usable(s.cache.as_ref().map(|c| c.outlook.as_ref()), now_ms, OUTLOOK_MAX_AGE_MS as f64);
        match use_r {
            Ok(()) => {
                let live = s.last_attempt_ok != Some(false) && !s.last_server_stale && !s.cache.as_ref().is_some_and(|c| c.outlook.stale);
                let reason = if live {
                    None
                } else if s.last_attempt_ok == Some(false) {
                    Some("fetch_failed".into())
                } else {
                    Some("server_stale".into())
                };
                let out = base(if live { "live" } else { "cached" }, reason, s.cache.as_ref().map(|c| Arc::clone(&c.outlook)), Value::Null);
                if s.unavailable_since.is_some() {
                    s.unavailable_since = None;
                    self.persist(&s);
                }
                out
            }
            Err(r) => {
                if s.unavailable_since.is_none() {
                    let expired_at = s.cache.as_ref().map_or(now_ms, |c| now_ms.min(c.outlook.issued_ms + OUTLOOK_MAX_AGE_MS as f64));
                    s.unavailable_since = Some(if r == "too_old" { expired_at } else { now_ms });
                    self.persist(&s);
                }
                let reason = if s.last_attempt_ok == Some(false) && r == "none" { "fetch_failed" } else { r };
                let since = s.unavailable_since.map_or(Value::Null, iso_f);
                Current {
                    status: "unavailable",
                    reason: Some(reason.into()),
                    outlook: None,
                    issued_at,
                    fetched_at,
                    unavailable_since: since,
                    last_error: s.last_error.clone(),
                    server_stale: s.last_server_stale,
                }
            }
        }
    }
}

#[cfg(test)]
mod v_preis2_tests {
    use super::*;

    /// Befund V-PREIS2: ein Abstand von 1 ms zwischen zwei Zeitstempeln darf die Slot-Länge nicht bestimmen.
    #[test]
    fn kaputte_zeitstempel_bestimmen_nicht_die_slotlaenge() {
        let slots = vec![
            json!({"start": "2026-11-11T10:00:00.000Z", "ctKwh": 10.0}),
            json!({"start": "2026-11-11T10:00:00.001Z", "ctKwh": 10.0}),
            json!({"start": "2026-11-11T10:15:00.000Z", "ctKwh": 10.0}),
        ];
        let (_, step) = real_price_coverage(&slots);
        assert_eq!(step, SLOT_MS as f64);
    }
}
