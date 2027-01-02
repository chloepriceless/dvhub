//! Solcast (Node `services/forecast/solcast-client.js`): Rooftop-Site-Prognose, höchstens 10 Abrufe je UTC-Tag,
//! Periodenbeginn auf die Viertelstunde, Konfidenz aus dem P10/P90-Band.

use crate::env::{Bump, Env, SharedState, lock};
use crate::fetch::{Fetch, Request, node_fetch_message};
use crate::forecast_store::ForecastStore;
use crate::js;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const SOLCAST_BASE: &str = "https://api.solcast.com.au/rooftop_sites";
pub const MAX_CALLS_PER_DAY: i64 = 10;
pub const DEFAULT_PERIOD_MS: i64 = 30 * 60_000;

fn fin(f: &Value, k: &str) -> Option<f64> {
    f.get(k).and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// `computeSolcastConfidence(f)`.
pub fn compute_solcast_confidence(f: &Value) -> f64 {
    let (lo, hi) = (fin(f, "pv_estimate10"), fin(f, "pv_estimate90"));
    let mid = fin(f, "pv_estimate").or_else(|| fin(f, "pv_estimate_period"));
    let (Some(lo), Some(hi), Some(mid)) = (lo, hi, mid) else { return 0.5 };
    let range = (hi - lo) / mid.max(0.01);
    0.3f64.max(1.0f64.min(1.0 - range))
}

/// `parseIsoDurationMs(period)`: `PT30M`, `PT1H`, `PT1H30M`; sonst 30 min.
pub fn parse_iso_duration_ms(period: Option<&Value>) -> i64 {
    let Some(Value::String(p)) = period else { return DEFAULT_PERIOD_MS };
    let Some(rest) = p.trim().strip_prefix("PT") else { return DEFAULT_PERIOD_MS };
    let (mut h, mut m): (Option<&str>, Option<&str>) = (None, None);
    let mut r = rest;
    if let Some(i) = r.find('H')
        && i > 0
        && r[..i].bytes().all(|b| b.is_ascii_digit())
    {
        h = Some(&r[..i]);
        r = &r[i + 1..];
    }
    if let Some(i) = r.find('M')
        && i > 0
        && r[..i].bytes().all(|b| b.is_ascii_digit())
    {
        m = Some(&r[..i]);
        r = &r[i + 1..];
    }
    if !r.is_empty() || (h.is_none() && m.is_none()) {
        return DEFAULT_PERIOD_MS;
    }
    let n = |x: Option<&str>| x.map_or(0.0, js::string_to_number);
    let ms = (n(h) * 60.0 + n(m)) * 60_000.0;
    if ms > 0.0 { ms as i64 } else { DEFAULT_PERIOD_MS }
}

/// `floorToQuarterIso(ts)` (ungültig → `RangeError`).
pub fn floor_to_quarter_iso(ts: Option<&Value>) -> Result<String, String> {
    let ms = js::ts_of(ts).ok_or_else(|| "Invalid time value".to_string())?;
    Ok(js::iso(ms.div_euclid(900_000) * 900_000))
}

/// `solcastPeriodStartIso(f)`: Periodenende − Periodenlänge, auf die Viertelstunde abgerundet.
pub fn solcast_period_start_iso(f: &Value) -> Option<String> {
    let end = js::ts_of(f.get("period_end"))?;
    floor_to_quarter_iso(Some(&json!(js::iso(end - parse_iso_duration_ms(f.get("period")))))).ok()
}

/// Ergebnis von `parseSolcastResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub rows: Vec<Value>,
    pub dropped: usize,
    pub first_raw_keys: Vec<String>,
}

impl Parsed {
    pub fn to_json(&self) -> Value {
        json!({ "rows": self.rows, "dropped": self.dropped, "firstRawKeys": self.first_raw_keys })
    }
}

fn prop_err(v: &Value, k: &str) -> String {
    format!("Cannot read properties of {} (reading '{k}')", if v.is_null() { "null" } else { "undefined" })
}

/// `parseSolcastResponse(forecasts)` → `{rows: [{ts, powerW, confidence}], dropped, firstRawKeys}`.
pub fn parse_solcast_response(forecasts: &Value) -> Result<Parsed, String> {
    let Some(list) = forecasts.as_array() else { return Ok(Parsed { rows: vec![], dropped: 0, first_raw_keys: vec![] }) };
    let first_raw_keys = list.first().map(js_keys).unwrap_or_default();
    let (mut rows, mut dropped) = (Vec::new(), 0);
    for f in list {
        if f.is_null() {
            return Err(prop_err(f, "pv_estimate"));
        }
        let Some(est) = fin(f, "pv_estimate").or_else(|| fin(f, "pv_estimate_period")) else {
            dropped += 1;
            continue;
        };
        let Some(ts) = solcast_period_start_iso(f) else {
            dropped += 1;
            continue;
        };
        rows.push(json!({ "ts": ts, "powerW": js::jnum(dvhub_types::js::math_round(est * 1000.0)), "confidence": js::jnum(compute_solcast_confidence(f)) }));
    }
    Ok(Parsed { rows, dropped, first_raw_keys })
}

/// `Object.keys(x)` (Objekte: Schlüssel; Text: Indizes; Liste: Indizes; sonst leer).
fn js_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Object(m) => m.keys().cloned().collect(),
        Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
        Value::String(s) => (0..s.encode_utf16().count()).map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

pub struct SolcastClient {
    env: Env,
    fetch: Arc<dyn Fetch>,
    store: Arc<ForecastStore>,
    state: SharedState,
    bump: Bump,
    /// (Abrufe heute, UTC-Tag)
    calls: Mutex<(i64, String)>,
}

impl SolcastClient {
    pub fn new(env: Env, fetch: Arc<dyn Fetch>, store: Arc<ForecastStore>, state: SharedState, bump: Bump) -> Self {
        let today = js::iso(env.now())[..10].to_string();
        Self { env, fetch, store, state, bump, calls: Mutex::new((0, today)) }
    }

    fn calls_lock(&self) -> std::sync::MutexGuard<'_, (i64, String)> {
        let mut c = self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = js::iso(self.env.now())[..10].to_string();
        if c.1 != today {
            *c = (0, today);
        }
        c
    }

    /// `getRemainingCalls()`.
    pub fn get_remaining_calls(&self) -> i64 {
        MAX_CALLS_PER_DAY - self.calls_lock().0
    }

    /// `fetchPvForecast()` → Zeilen oder `None`.
    pub async fn fetch_pv_forecast(&self) -> Option<Vec<Value>> {
        let cfg = self.env.cfg();
        let key = cfg.pointer("/forecast/solcast/apiKey").filter(|v| js::truthy(Some(v)))?.clone();
        let site = cfg.pointer("/forecast/solcast/siteId").filter(|v| js::truthy(Some(v)))?.clone();
        {
            let c = self.calls_lock();
            if c.0 >= MAX_CALLS_PER_DAY {
                let n = c.0;
                drop(c);
                self.env.log("solcast_rate_limit", json!({ "callsToday": n }));
                return None;
            }
        }
        let url = format!("{SOLCAST_BASE}/{}/forecasts?format=json&hours=72", js::to_js_string(Some(&site)));
        let r: Result<Vec<Value>, String> = async {
            let req = Request::get(url, 15_000).header("Authorization", format!("Bearer {}", js::to_js_string(Some(&key)))).follow();
            let res = self.fetch.fetch(req).await.map_err(|e| node_fetch_message(&e))?;
            if !res.ok() {
                return Err(format!("Solcast HTTP {}", res.status));
            }
            self.calls_lock().0 += 1;
            let data = js::json_parse(&res.text())?;
            if data.is_null() {
                return Err(prop_err(&data, "forecasts"));
            }
            let fc = data.get("forecasts").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!([]));
            let p = parse_solcast_response(&fc)?;
            let all_zero = !p.rows.is_empty() && p.rows.iter().all(|r| r["powerW"].as_f64() == Some(0.0));
            if p.dropped > 0 || all_zero {
                let sample = data.get("forecasts").and_then(|f| f.get(0)).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
                self.env.log(
                    "solcast_persist_diag",
                    json!({ "parsed": p.rows.len(), "dropped": p.dropped, "allZero": all_zero, "firstRawKeys": p.first_raw_keys, "rawSample": sample }),
                );
            }
            for r in &p.rows {
                self.store
                    .insert_pv_forecast(&json!({ "model": "solcast", "ts_utc": r["ts"], "power_w": r["powerW"], "confidence": r["confidence"] }))
                    .await
                    .map_err(|e| e.message)?;
            }
            let series: Vec<Value> = p.rows.iter().map(|r| json!({ "model": "solcast", "ts_utc": r["ts"] })).collect();
            self.store.drop_finer_rows(&series).await.map_err(|e| e.message)?;
            Ok(p.rows)
        }
        .await;
        match r {
            Ok(rows) => {
                let now = self.env.now();
                if let Some(pv) = lock(&self.state).pointer_mut("/pv").and_then(Value::as_object_mut) {
                    pv.insert("lastFetchAt".into(), json!(now));
                    pv.insert("data".into(), Value::Array(rows.clone()));
                    pv.insert("model".into(), json!("solcast"));
                }
                (self.bump)();
                let n = self.calls_lock().0;
                self.env.log("solcast_fetch_ok", json!({ "count": rows.len(), "callsToday": n }));
                Some(rows)
            }
            Err(e) => {
                self.env.log("solcast_fetch_error", json!({ "error": e }));
                None
            }
        }
    }
}

/// `probeSolcast({apiKey, siteId})`.
pub async fn probe_solcast(fetch: &dyn Fetch, api_key: Option<&Value>, site_id: Option<&Value>) -> Value {
    if !js::truthy(api_key) || !js::truthy(site_id) {
        return json!({ "ok": false, "error": "missing_credentials" });
    }
    let url = format!("{SOLCAST_BASE}/{}/forecasts?format=json&hours=1", js::to_js_string(site_id));
    let req = Request::get(url, 15_000).header("Authorization", format!("Bearer {}", js::to_js_string(api_key))).follow();
    let res = match fetch.fetch(req).await {
        Ok(r) => r,
        Err(e) => return json!({ "ok": false, "error": node_fetch_message(&e) }),
    };
    if !res.ok() {
        return json!({ "ok": false, "error": format!("Solcast HTTP {}", res.status) });
    }
    let data = match js::json_parse(&res.text()) {
        Ok(d) => d,
        Err(e) => return json!({ "ok": false, "error": e }),
    };
    let first = data.get("forecasts").and_then(Value::as_array).and_then(|a| a.first()).filter(|v| js::truthy(Some(v)));
    let Some(first) = first else { return json!({ "ok": true, "sample": null }) };
    let est = first.get("pv_estimate").filter(|v| js::truthy(Some(v))).map_or(0.0, |v| js::number(Some(v)));
    let ts = solcast_period_start_iso(first).map(Value::String).unwrap_or_else(|| first.get("period_end").cloned().unwrap_or(Value::Null));
    json!({ "ok": true, "sample": { "ts": ts, "watts": js::jnum(dvhub_types::js::math_round(est * 1000.0)) } })
}
