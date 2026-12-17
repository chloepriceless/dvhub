//! Forecast.Solar (Node `services/forecast/forecast-solar.js`): kostenlose Schätzung für eine Ebene; bei mehreren
//! deutlich verschiedenen Ebenen (Azimut > 45°, Neigung > 15° auseinander) wird ausgesetzt. Höchstens alle 5 min.

use crate::effective_pv::effective_pv_kwp;
use crate::env::Env;
use crate::fetch::{Fetch, Request, node_fetch_message};
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::tz;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const MIN_INTERVAL_MS: i64 = 5 * 60 * 1000;

/// `forecastSolarLocation(cfg)` → `{lat, lon}` (Werte unverändert) oder `None`.
pub fn forecast_solar_location(cfg: &Value) -> Option<Value> {
    let fc = cfg.get("forecast").filter(|v| js::truthy(Some(v)));
    let sma = cfg.pointer("/schedule/smallMarketAutomation/location");
    let pick = |k: &str| {
        let a = fc.and_then(|f| f.get("location")).and_then(|l| l.get(k));
        if js::truthy(a) { a.cloned() } else { sma.and_then(|l| l.get(k)).cloned() }
    };
    let (lat, lon) = (pick("latitude"), pick("longitude"));
    if !js::truthy(lat.as_ref()) || !js::truthy(lon.as_ref()) {
        return None;
    }
    Some(json!({ "lat": lat, "lon": lon }))
}

/// `forecastSolarKwp(cfg)`.
pub fn forecast_solar_kwp(cfg: &Value) -> Option<f64> {
    effective_pv_kwp(cfg)
}

/// `resolveForecastSolarParams(cfg)` → `{lat, lon, dec, az, kwp}`, `{skip, azSpread, tiltSpread}` oder `None`.
pub fn resolve_forecast_solar_params(cfg: &Value) -> Option<Value> {
    let empty = json!({});
    let fc = cfg.get("forecast").filter(|v| js::truthy(Some(v))).unwrap_or(&empty);
    let pv = fc.get("pv").filter(|v| js::truthy(Some(v))).unwrap_or(&empty);
    let loc = forecast_solar_location(cfg)?;
    let kwp = forecast_solar_kwp(cfg).filter(|k| *k != 0.0 && !k.is_nan())?;
    let mut dec = pv.get("tiltDeg").filter(|v| !v.is_null()).cloned().unwrap_or(json!(35));
    let mut az_raw = pv.get("azimuthDeg").filter(|v| !v.is_null()).cloned().unwrap_or(json!(180));
    let strings: Vec<&Value> = match pv.get("strings").and_then(Value::as_array) {
        Some(a) if pv.get("configLevel") == Some(&json!("detailed")) => a.iter().filter(|s| js::number(s.get("kwp")) > 0.0).collect(),
        _ => Vec::new(),
    };
    if strings.len() >= 2 {
        let azs: Vec<f64> = strings.iter().map(|s| js::number(s.get("azimuthDeg"))).filter(|x| x.is_finite()).collect();
        let tilts: Vec<f64> = strings.iter().map(|s| js::number(s.get("tiltDeg"))).filter(|x| x.is_finite()).collect();
        let mut spread = 0f64;
        for i in 0..azs.len() {
            for j in i + 1..azs.len() {
                let d = (azs[i] - azs[j]).abs() % 360.0;
                spread = spread.max(if d > 180.0 { 360.0 - d } else { d });
            }
        }
        let tilt_spread = if tilts.len() >= 2 {
            tilts.iter().copied().fold(f64::NEG_INFINITY, f64::max) - tilts.iter().copied().fold(f64::INFINITY, f64::min)
        } else {
            0.0
        };
        if spread > 45.0 || tilt_spread > 15.0 {
            return Some(
                json!({ "skip": "multi_plane_detailed", "azSpread": js::jnum(dvhub_types::js::math_round(spread)), "tiltSpread": js::jnum(tilt_spread) }),
            );
        }
    }
    if !strings.is_empty() {
        let mut largest = strings[0];
        for b in &strings[1..] {
            if js::number(b.get("kwp")) > js::number(largest.get("kwp")) {
                largest = b;
            }
        }
        let t = js::number(largest.get("tiltDeg"));
        if t.is_finite() {
            dec = js::jnum(t);
        }
        let a = js::number(largest.get("azimuthDeg"));
        if a.is_finite() {
            az_raw = js::jnum(a);
        }
    }
    let az = js::number(Some(&az_raw)) - 180.0;
    Some(json!({ "lat": loc["lat"], "lon": loc["lon"], "dec": dec, "az": js::jnum(az), "kwp": js::jnum(kwp) }))
}

/// Antwort von Forecast.Solar in Slots `{ts_utc, power_w}` (W, auf 0,1 gerundet).
pub fn parse_forecast_solar(data: &Value) -> Vec<Value> {
    parse_forecast_solar_in(data, tz::BERLIN)
}

/// Zeitstempel von Forecast.Solar sind Ortszeit der Anlage ohne Versatz. Node liest sie mit `new Date(...)` in der
/// Prozesszeit, die der Server auf `schedule.timezone` stellt; Rust setzt keine Prozesszeit (A11) und rechnet
/// ausdrücklich in dieser Zone. Mit Versatz oder `Z` im Text gilt dieser.
fn parse_ts_in(t: &str, zone: &str) -> Option<i64> {
    let s = t.trim();
    let time_part = s.split_once(['T', 't', ' ']).map_or("", |(_, r)| r);
    if time_part.is_empty() || time_part.contains(['Z', 'z', '+', '-']) {
        return js::date_parse_tag_ueberlauf(s);
    }
    let wall = js::date_parse_tag_ueberlauf(&format!("{s}Z"))?;
    Some(tz::local_wall_to_utc(wall, zone))
}

/// [`parse_forecast_solar`] mit der Zeitzone der Anlage.
pub fn parse_forecast_solar_in(data: &Value, zone: &str) -> Vec<Value> {
    let empty = json!({});
    let result = data.get("result").filter(|v| js::truthy(Some(v))).unwrap_or(&empty);
    let entries: Vec<(String, f64)> = match result.get("watts").and_then(Value::as_object).filter(|m| !m.is_empty()) {
        Some(w) => w.iter().map(|(k, v)| (k.clone(), js::number(Some(v)))).collect(),
        None => {
            let whp = result.get("watt_hours_period").and_then(Value::as_object);
            let mut keys: Vec<&String> = whp.map(|m| m.keys().collect()).unwrap_or_default();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            keys.iter()
                .enumerate()
                .map(|(i, k)| {
                    let wh = js::number(whp.and_then(|m| m.get(*k)));
                    let mut dt_h = 1.0;
                    if i > 0 {
                        let a = parse_ts_in(k, zone).map(|x| x as f64).unwrap_or(f64::NAN);
                        let b = parse_ts_in(keys[i - 1], zone).map(|x| x as f64).unwrap_or(f64::NAN);
                        let dt = (a - b) / 3_600_000.0;
                        if dt.is_finite() && dt > 0.0 {
                            dt_h = dt;
                        }
                    }
                    ((*k).clone(), wh / dt_h)
                })
                .collect()
        }
    };
    entries
        .into_iter()
        .filter_map(|(t, p)| {
            let ms = parse_ts_in(&t, zone)?;
            p.is_finite().then(|| json!({ "ts_utc": js::iso(ms), "power_w": js::jnum(dvhub_types::js::math_round(p * 10.0) / 10.0) }))
        })
        .collect()
}

pub struct ForecastSolar {
    env: Env,
    fetch: Arc<dyn Fetch>,
    store: Arc<ForecastStore>,
    last_fetch_at: Mutex<Option<i64>>,
    cached: Mutex<Option<Vec<Value>>>,
}

impl ForecastSolar {
    pub fn new(env: Env, fetch: Arc<dyn Fetch>, store: Arc<ForecastStore>) -> Self {
        Self { env, fetch, store, last_fetch_at: Mutex::new(None), cached: Mutex::new(None) }
    }

    pub fn last_fetch_at(&self) -> Option<i64> {
        *self.last_fetch_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn cached_slots(&self) -> usize {
        self.cached().map_or(0, |c| c.len())
    }
    fn cached(&self) -> Option<Vec<Value>> {
        self.cached.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// `fetchForecast()` → Slots, im Fehlerfall der letzte Stand. Den Gauge `forecastAgeSeconds` setzt Node nicht
    /// hier, sondern bei jedem Prognose-Antwortbau (`services/forecast/index.js:449-459`, siehe
    /// [`crate::forecast::ForecastRuntime::build_forecast_response`]).
    pub async fn fetch_forecast(&self) -> Option<Vec<Value>> {
        let Some(p) = resolve_forecast_solar_params(&self.env.cfg()) else {
            self.env.log("forecast_solar_skip", json!({ "reason": "missing_params" }));
            return None;
        };
        if let Some(skip) = p.get("skip") {
            self.env.log("forecast_solar_skip", json!({ "reason": skip, "azSpread": p["azSpread"], "tiltSpread": p["tiltSpread"] }));
            return None;
        }
        if let Some(last) = self.last_fetch_at()
            && self.env.now() - last < MIN_INTERVAL_MS
        {
            return self.cached();
        }
        let s = |k: &str| js::to_js_string(p.get(k));
        let url = format!("https://api.forecast.solar/estimate/{}/{}/{}/{}/{}", s("lat"), s("lon"), s("dec"), s("az"), s("kwp"));
        let res = match self.fetch.fetch(Request::get(url, 15_000).header("Accept", "application/json").follow()).await {
            Ok(r) => r,
            Err(e) => {
                self.env.log("forecast_solar_error", json!({ "error": node_fetch_message(&e) }));
                return self.cached();
            }
        };
        if !res.ok() {
            let body = String::from_utf16_lossy(&res.text().encode_utf16().take(200).collect::<Vec<u16>>());
            self.env.log("forecast_solar_error", json!({ "status": res.status, "body": body }));
            return self.cached();
        }
        let data = match js::json_parse(&res.text()) {
            Ok(d) => d,
            Err(e) => {
                self.env.log("forecast_solar_error", json!({ "error": e }));
                return self.cached();
            }
        };
        *self.last_fetch_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(self.env.now());
        let slots = parse_forecast_solar_in(&data, &dvhub_config::system_timezone::effective_time_zone(&self.env.cfg()));
        if !slots.is_empty() {
            let points: Vec<Value> = slots
                .iter()
                .map(|s| json!({ "model": "forecast_solar", "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": 0.7 }))
                .collect();
            if let Err(e) = self.store.insert_pv_forecast_batch(&points).await {
                self.env.log("forecast_solar_store_error", json!({ "error": e.message }));
            }
        }
        *self.cached.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(slots.clone());
        self.env.log("forecast_solar_ok", json!({ "slots": slots.len(), "kwp": p["kwp"] }));
        Some(slots)
    }
}
