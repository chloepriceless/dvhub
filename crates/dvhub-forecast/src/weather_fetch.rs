//! Wetter von Open-Meteo (Node `services/forecast/weather-fetch.js`): stündliche Einstrahlung, Temperatur, Wind,
//! Bewölkung, Sicht, Feuchte für 4 Tage; Ablage in `weather_forecasts`, Zustand `state.forecast.weather`.

use crate::env::{Bump, Env, SharedState, Tasks, lock, node_delay_ms, spawn_every};
use crate::fetch::{Fetch, Request, node_fetch_message};
use crate::forecast_store::ForecastStore;
use crate::js;
use serde_json::{Value, json};
use std::sync::Arc;

pub const OPEN_METEO_BASE: &str = "https://api.open-meteo.com/v1/forecast";
pub const HOURLY_VARS: &str = "shortwave_radiation,direct_normal_irradiance,diffuse_radiation,temperature_2m,windspeed_10m,cloudcover,visibility,relative_humidity_2m,precipitation_probability,weather_code";

/// `buildOpenMeteoUrl(lat, lon)`.
pub fn build_open_meteo_url(lat: Option<&Value>, lon: Option<&Value>) -> String {
    format!(
        "{OPEN_METEO_BASE}?latitude={}&longitude={}&hourly={HOURLY_VARS}&forecast_days=4&timeformat=unixtime",
        js::to_js_string(lat),
        js::to_js_string(lon)
    )
}

fn at(hourly: &Value, key: &str, i: usize) -> Value {
    hourly.get(key).and_then(|a| a.get(i)).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null)
}

/// `parseOpenMeteoResponse(data)` → Wetterzeilen.
pub fn parse_open_meteo_response(data: &Value) -> Result<Vec<Value>, String> {
    let Some(hourly) = data.get("hourly").filter(|h| js::truthy(Some(h))) else { return Ok(Vec::new()) };
    let Some(times) = hourly.get("time").and_then(Value::as_array) else { return Ok(Vec::new()) };
    let mut rows = Vec::with_capacity(times.len());
    for (i, t) in times.iter().enumerate() {
        let ms = js::number(Some(t)) * 1000.0;
        let ts = dvhub_types::tz::iso_string(ms).ok_or_else(|| "Invalid time value".to_string())?;
        rows.push(json!({
            "provider": "open_meteo",
            "ts_utc": ts,
            "ghi_wm2": at(hourly, "shortwave_radiation", i),
            "dni_wm2": at(hourly, "direct_normal_irradiance", i),
            "dhi_wm2": at(hourly, "diffuse_radiation", i),
            "temperature_c": at(hourly, "temperature_2m", i),
            "wind_speed_ms": at(hourly, "windspeed_10m", i),
            "cloud_cover_pct": at(hourly, "cloudcover", i),
            "visibility_m": at(hourly, "visibility", i),
            "humidity_pct": at(hourly, "relative_humidity_2m", i),
            "precip_prob_pct": at(hourly, "precipitation_probability", i),
            "weather_code": at(hourly, "weather_code", i),
        }));
    }
    Ok(rows)
}

/// Abruf-Adresse: wie Node, dazu Wind in m/s (ohne Angabe liefert Open-Meteo km/h).
pub fn request_url(lat: Option<&Value>, lon: Option<&Value>) -> String {
    // Schnee nur für die PV-Tageskorrektur, er kommt nicht in die Datenbank.
    let url = build_open_meteo_url(lat, lon).replacen(HOURLY_VARS, &format!("{HOURLY_VARS},snowfall,snow_depth"), 1);
    format!("{url}&wind_speed_unit=ms")
}

/// Schneefall (cm in der Stunde) und Schneehöhe (Open-Meteo: m) an die gelesenen Zeilen hängen.
pub fn add_snow(rows: &mut [Value], data: &Value) {
    let at = |k: &str, i: usize| data.get("hourly").and_then(|h| h.get(k)).and_then(|a| a.get(i)).and_then(Value::as_f64);
    for (i, row) in rows.iter_mut().enumerate() {
        row["snowfall_cm"] = js::jopt(at("snowfall", i));
        row["snow_depth_cm"] = js::jopt(at("snow_depth", i).map(|m| m * 100.0));
    }
}

const RADIATION: [&str; 3] = ["ghi_wm2", "dni_wm2", "dhi_wm2"];

/// Open-Meteo stempelt die Einstrahlung mit dem Ende der Stunde, deren Mittel sie ist. In der Ablage trägt eine Zeile das
/// Mittel ab ihrem Zeitpunkt; Temperatur, Wind und Wettercode gelten weiter für den Zeitpunkt selbst. Die letzte Stunde
/// der Antwort hat keine Einstrahlung mehr und entfällt.
pub fn to_slot_start(rows: &[Value]) -> Vec<Value> {
    rows.windows(2)
        .map(|w| {
            let mut row = w[0].clone();
            let next = js::ts_of(w[0].get("ts_utc")).zip(js::ts_of(w[1].get("ts_utc"))).is_some_and(|(a, b)| b - a == 3_600_000);
            // Der Schneefall ist wie die Einstrahlung ein Wert der vergangenen Stunde.
            for k in RADIATION.iter().chain(w[0].get("snowfall_cm").map(|_| &"snowfall_cm")) {
                row[*k] = if next { w[1][*k].clone() } else { Value::Null };
            }
            row
        })
        .collect()
}

/// Beginn der Stunde (UTC-ms) → Wettercode; Stunden ohne Code fehlen.
fn weather_codes(rows: &[Value]) -> std::collections::BTreeMap<i64, i64> {
    rows.iter().filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, r.get("weather_code")?.as_f64()? as i64))).collect()
}

/// `resolveWeatherLocation(cfg)` → `{lat, lon}` (Prognose-Ort, sonst Ort der Marktautomatik).
pub fn resolve_weather_location(cfg: &Value) -> Option<Value> {
    let pick = |base: &str| {
        let lat = cfg.pointer(&format!("{base}/latitude")).filter(|v| !v.is_null());
        let lon = cfg.pointer(&format!("{base}/longitude")).filter(|v| !v.is_null());
        lat.zip(lon)
    };
    let (lat, lon) = pick("/forecast/location").or_else(|| pick("/schedule/smallMarketAutomation/location"))?;
    Some(json!({ "lat": lat, "lon": lon }))
}

pub struct WeatherFetch {
    env: Env,
    fetch: Arc<dyn Fetch>,
    store: Arc<ForecastStore>,
    state: SharedState,
    bump: Bump,
    /// Läuft nach jedem gelungenen Abruf (die Zeilen sind dann gespeichert).
    fetched: std::sync::Mutex<Option<Bump>>,
    /// Bekommt die Wettercodes für den Nebelmodus.
    fog: std::sync::OnceLock<Arc<crate::fog_guard::FogGuard>>,
    tasks: Tasks,
}

impl WeatherFetch {
    pub fn new(env: Env, fetch: Arc<dyn Fetch>, store: Arc<ForecastStore>, state: SharedState, bump: Bump) -> Arc<Self> {
        Arc::new(Self {
            env,
            fetch,
            store,
            state,
            bump,
            fetched: std::sync::Mutex::new(None),
            fog: std::sync::OnceLock::new(),
            tasks: Tasks::default(),
        })
    }

    /// Nebelmodus anschließen (einmal beim Bau).
    pub fn set_fog(&self, f: Arc<crate::fog_guard::FogGuard>) {
        let _ = self.fog.set(f);
    }

    /// Hängt einen Rückruf ein, der nach jedem gelungenen Abruf läuft.
    pub fn on_fetched(&self, f: Bump) {
        *self.fetched.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f);
    }

    fn set_weather(&self, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        if let Some(w) = lock(&self.state).pointer_mut("/weather").and_then(Value::as_object_mut) {
            f(w);
        }
    }

    /// `fetchWeather()`.
    pub async fn fetch_weather(&self) {
        let Some(loc) = resolve_weather_location(&self.env.cfg()) else {
            self.env.log("weather_fetch_skip", json!({ "reason": "no_location_configured" }));
            return;
        };
        let url = request_url(loc.get("lat"), loc.get("lon"));
        let r: Result<Vec<Value>, String> = async {
            // Node global `fetch` folgt Umleitungen.
            let res = self.fetch.fetch(Request::get(url, 15_000).follow()).await.map_err(|e| node_fetch_message(&e))?;
            if !res.ok() {
                return Err(format!("Open-Meteo HTTP {}", res.status));
            }
            let data = js::json_parse(&res.text())?;
            let mut parsed = parse_open_meteo_response(&data)?;
            add_snow(&mut parsed, &data);
            let rows = to_slot_start(&parsed);
            for row in &rows {
                self.store.insert_weather(row).await.map_err(|e| e.message)?;
            }
            Ok(rows)
        }
        .await;
        match r {
            Ok(rows) => {
                let n = rows.len();
                if let Some(f) = self.fog.get() {
                    f.note_open_meteo(weather_codes(&rows));
                }
                let now = self.env.now();
                self.set_weather(|w| {
                    w.insert("lastFetchAt".into(), json!(now));
                    w.insert("data".into(), Value::Array(rows));
                    w.insert("error".into(), Value::Null);
                });
                (self.bump)();
                self.env.log("weather_fetch_ok", json!({ "count": n }));
                let fetched = self.fetched.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                if let Some(f) = fetched.filter(|_| n > 0) {
                    f();
                }
            }
            Err(e) => {
                let changed = lock(&self.state).pointer("/weather/error") != Some(&json!(e.clone()));
                self.set_weather(|w| {
                    w.insert("error".into(), json!(e.clone()));
                });
                // Die Status-API liest die veröffentlichte Kopie, also auch einen neuen Fehler veröffentlichen.
                if changed {
                    (self.bump)();
                }
                self.env.log("weather_fetch_error", json!({ "error": e }));
            }
        }
    }

    /// `start()`: sofort einmal, dann alle `forecast.weather.fetchIntervalMs` (1 h).
    pub fn start(self: &Arc<Self>) {
        let cfg = self.env.cfg();
        let iv = cfg.pointer("/forecast/weather/fetchIntervalMs").filter(|v| !v.is_null()).cloned().unwrap_or(json!(3_600_000));
        let me = Arc::clone(self);
        self.tasks.push(tokio::spawn(async move { me.fetch_weather().await }));
        let me = Arc::clone(self);
        self.tasks.push(spawn_every(node_delay_ms(Some(&iv)), move || {
            let me = Arc::clone(&me);
            async move { me.fetch_weather().await }
        }));
    }

    pub fn close(&self) {
        self.tasks.close();
    }
}
