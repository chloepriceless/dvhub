//! Einfaches PV-Modell aus Open-Meteo-Wetter (Node `services/forecast/open-meteo-solar.js`): Einstrahlung auf der
//! Modulfläche (Neigung und Richtung je String) × kWp × Temperatur- und Systemverluste; Ablage als Modell `open_meteo`.
//! Ohne Ort gilt Nodes Neigungsfaktor ohne Richtung.

use crate::effective_pv::effective_pv_kwp;
use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::pvlib::solar_position;
use crate::radiation::{GapNotice, quarter_rows};
use crate::weather_fetch::resolve_weather_location;
use serde_json::{Value, json};
use std::sync::Arc;

/// `openMeteoSolarKwp(cfg)` = wirksame PV-Größe.
pub fn open_meteo_solar_kwp(cfg: &Value) -> Option<f64> {
    effective_pv_kwp(cfg)
}

/// `estimatePower(ghi, dni, dhi, temperature, kwp, tiltDeg)` in W (gerundet, ≥ 0).
pub fn estimate_power(ghi: f64, temperature: f64, kwp: f64, tilt_deg: f64) -> f64 {
    let tilt_factor = 1.0 + 0.1 * (tilt_deg * std::f64::consts::PI / 180.0).sin();
    power_from_plane(ghi * tilt_factor, temperature, kwp)
}

/// Einstrahlung auf der geneigten Fläche (W/m²): direkt nach Einfallswinkel, Himmel gleichmäßig, Boden mit 25 % Rückstrahlung.
/// Winkel in Grad, Richtung 180 = Süd.
pub fn plane_irradiance(ghi: f64, dni: f64, dhi: f64, zenith: f64, sun_azimuth: f64, tilt: f64, azimuth: f64) -> f64 {
    let (z, t, a) = (zenith.to_radians(), tilt.to_radians(), (sun_azimuth - azimuth).to_radians());
    let incidence = t.cos() * z.cos() + t.sin() * z.sin() * a.cos();
    dni * incidence.max(0.0) + dhi * (1.0 + t.cos()) * 0.5 + ghi * 0.25 * (1.0 - t.cos()) * 0.5
}

/// Leistung in W aus der Einstrahlung auf der Modulfläche (gerundet, ≥ 0).
fn power_from_plane(poa: f64, temperature: f64, kwp: f64) -> f64 {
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
    radiation_gap: GapNotice,
}

fn nn<'a>(v: Option<&'a Value>, d: &'a Value) -> &'a Value {
    match v {
        Some(x) if !x.is_null() => x,
        _ => d,
    }
}

impl OpenMeteoSolar {
    pub fn new(env: Env, store: Arc<ForecastStore>) -> Self {
        Self { env, store, radiation_gap: Default::default() }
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
            let fifteen = json!(15);
            let location = resolve_weather_location(&cfg)
                .map(|l| (js::number(l.get("lat")), js::number(l.get("lon"))))
                .filter(|(a, b)| a.is_finite() && b.is_finite());
            let quarters = quarter_rows(&weather, location, location.is_some());
            self.radiation_gap.note(&self.env, "open_meteo", quarters.gap);
            let mut slots = Vec::with_capacity(quarters.rows.len());
            for w in &quarters.rows {
                let ghi = js::number(w.get("ghi_wm2"));
                let temp = js::number(Some(nn(w.get("temperature_c"), &fifteen)));
                let sun = location.zip(js::ts_of(w.get("sun_ts"))).map(|((lat, lon), ms)| {
                    solar_position(ms as f64 / 1000.0, lat, lon, 1013.25, 12.0)
                });
                let mut total = 0.0;
                for s in &strings {
                    let kwp = js::number(s.get("kwp"));
                    let string_tilt = js::number(Some(nn(s.get("tiltDeg"), &tilt)));
                    total += match sun {
                        Some((zenith, sun_azimuth)) => {
                            let (dni, dhi) = (js::number(w.get("dni_wm2")), js::number(w.get("dhi_wm2")));
                            let az = js::number(Some(nn(s.get("azimuthDeg"), &azimuth)));
                            power_from_plane(plane_irradiance(ghi, dni, dhi, zenith, sun_azimuth, string_tilt, az), temp, kwp)
                        }
                        None => estimate_power(ghi, temp, kwp, string_tilt),
                    };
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
