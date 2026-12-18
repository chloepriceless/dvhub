//! Einfaches PV-Modell aus Open-Meteo-Wetter (Node `services/forecast/open-meteo-solar.js`): GHI × Neigungsfaktor
//! × kWp × Temperatur- und Systemverluste, je String summiert; Ablage als Modell `open_meteo`.

use crate::effective_pv::effective_pv_kwp;
use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::js;
use serde_json::{Value, json};
use std::sync::Arc;

/// `openMeteoSolarKwp(cfg)` = wirksame PV-Größe.
pub fn open_meteo_solar_kwp(cfg: &Value) -> Option<f64> {
    effective_pv_kwp(cfg)
}

/// `estimatePower(ghi, dni, dhi, temperature, kwp, tiltDeg)` in W (gerundet, ≥ 0).
pub fn estimate_power(ghi: f64, temperature: f64, kwp: f64, tilt_deg: f64) -> f64 {
    let tilt_factor = 1.0 + 0.1 * (tilt_deg * std::f64::consts::PI / 180.0).sin();
    let poa = ghi * tilt_factor;
    let temp_derate = 1.0 + -0.004 * 0f64.max((temperature + 25.0) - 25.0);
    let eff = 0.96 * 0.98 * 0.97 * 0.98;
    let p = (poa / 1000.0) * kwp * 1000.0 * temp_derate * eff;
    // Math.max(0, NaN) = NaN
    let r = dvhub_types::js::math_round(p);
    if r.is_nan() { f64::NAN } else { 0f64.max(r) }
}

pub struct OpenMeteoSolar {
    env: Env,
    store: Arc<ForecastStore>,
}

fn nn<'a>(v: Option<&'a Value>, d: &'a Value) -> &'a Value {
    match v {
        Some(x) if !x.is_null() => x,
        _ => d,
    }
}

impl OpenMeteoSolar {
    pub fn new(env: Env, store: Arc<ForecastStore>) -> Self {
        Self { env, store }
    }

    /// `generateForecast()` → Slots `{ts_utc, power_w}` oder `None`.
    pub async fn generate_forecast(&self) -> Option<Vec<Value>> {
        let cfg = self.env.cfg();
        let empty = json!({});
        let pv = cfg.pointer("/forecast/pv").filter(|v| js::truthy(Some(v))).unwrap_or(&empty);
        let Some(kwp) = open_meteo_solar_kwp(&cfg).filter(|k| *k != 0.0 && !k.is_nan()) else {
            self.env.log("open_meteo_solar_skip", json!({ "reason": "no_kwp" }));
            return None;
        };
        let d35 = json!(35);
        let d180 = json!(180);
        let tilt = nn(pv.get("tiltDeg"), &d35).clone();
        let azimuth = nn(pv.get("azimuthDeg"), &d180).clone();
        let now = self.env.now();
        let end = now + 72 * 3_600_000;
        let r: Result<Option<Vec<Value>>, String> = async {
            let from = json!(js::iso(crate::pv_forecast::hour_start(now)));
            let weather = self.store.get_latest_weather(&from, &json!(js::iso(end)), None).await.map_err(|e| e.message)?;
            if weather.is_empty() {
                self.env.log("open_meteo_solar_skip", json!({ "reason": "no_weather_data" }));
                return Ok(None);
            }
            let strings: Vec<Value> = match pv.get("strings").and_then(Value::as_array) {
                Some(a) if pv.get("configLevel") == Some(&json!("detailed")) && !a.is_empty() => a.clone(),
                _ => vec![json!({ "kwp": js::jnum(kwp), "tiltDeg": tilt, "azimuthDeg": azimuth })],
            };
            let zero = json!(0);
            let fifteen = json!(15);
            let mut slots = Vec::with_capacity(weather.len());
            for w in &weather {
                let mut total = 0.0;
                for s in &strings {
                    total += estimate_power(
                        js::number(Some(nn(w.get("ghi_wm2"), &zero))),
                        js::number(Some(nn(w.get("temperature_c"), &fifteen))),
                        js::number(s.get("kwp")),
                        js::number(Some(nn(s.get("tiltDeg"), &tilt))),
                    );
                }
                let ts = js::ts_of(w.get("ts_utc")).map(js::iso).ok_or_else(|| "Invalid time value".to_string())?;
                slots.push(json!({ "ts_utc": ts, "power_w": js::jnum(total) }));
            }
            if !slots.is_empty() {
                let points: Vec<Value> = slots
                    .iter()
                    .map(|s| json!({ "model": "open_meteo", "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": 0.5 }))
                    .collect();
                if let Err(e) = self.store.insert_pv_forecast_batch(&points).await {
                    self.env.log("open_meteo_solar_store_error", json!({ "error": e.message }));
                }
            }
            let used: f64 = strings
                .iter()
                .map(|x| {
                    let k = js::number(x.get("kwp"));
                    if k.is_nan() { 0.0 } else { k }
                })
                .sum();
            self.env.log(
                "open_meteo_solar_ok",
                json!({ "slots": slots.len(), "kwp": js::jnum(dvhub_types::js::math_round(used * 100.0) / 100.0), "strings": strings.len() }),
            );
            Ok(Some(slots))
        }
        .await;
        r.unwrap_or_else(|e| {
            self.env.log("open_meteo_solar_error", json!({ "error": e }));
            None
        })
    }
}
