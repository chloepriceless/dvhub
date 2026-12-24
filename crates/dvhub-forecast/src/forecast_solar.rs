//! Forecast.Solar (Node `services/forecast/forecast-solar.js`): kostenlose Schätzung. Der Zugang rechnet je Abruf eine
//! Fläche; verschieden ausgerichtete Dachflächen (abweichend von Node, das dann aussetzte) werden einzeln abgefragt und
//! addiert – alle oder keine. Kontingent: höchstens [`HOURLY_LIMIT`] Abrufe in 60 min, je Abruf eines Laufs
//! [`MIN_INTERVAL_MS`] Abstand, nach `429` eine Stunde Pause. Stand und Zählung liegen in der Ablage und überleben
//! einen Neustart.

use crate::effective_pv::effective_pv_kwp;
use crate::env::Env;
use crate::fetch::{Fetch, Request, node_fetch_message};
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::tz;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Mindestabstand je Abruf: Ein Lauf mit vier Flächen wartet 20 min.
pub const MIN_INTERVAL_MS: i64 = 5 * 60 * 1000;
/// Kostenloser Zugang: Abrufe je IP in 60 min.
pub const HOURLY_LIMIT: usize = 12;
/// Höchstens so viele Abrufe je Lauf.
pub const MAX_PLANES: usize = 4;
const HOUR_MS: i64 = 60 * 60 * 1000;
const QUARTER_MS: i64 = 15 * 60 * 1000;
/// Flächen bis zu dieser Abweichung gelten als gleich ausgerichtet.
const SAME_AZIMUTH_DEG: f64 = 10.0;
const SAME_TILT_DEG: f64 = 5.0;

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

/// Dachfläche einer Abfrage. `azimuth` wie in DVhub (180 = Süd).
#[derive(Debug, Clone, Copy)]
struct Plane {
    tilt: f64,
    azimuth: f64,
    kwp: f64,
}

impl Plane {
    fn azimuth_diff(&self, other: &Plane) -> f64 {
        let d = (self.azimuth - other.azimuth).abs() % 360.0;
        if d > 180.0 { 360.0 - d } else { d }
    }
    fn same_direction(&self, other: &Plane) -> bool {
        self.azimuth_diff(other) <= SAME_AZIMUTH_DEG && (self.tilt - other.tilt).abs() <= SAME_TILT_DEG
    }
    /// Winkel zwischen den Flächennormalen (bei flachen Dächern zählt die Richtung so kaum).
    fn angle_to(&self, other: &Plane) -> f64 {
        let (a, b) = (self.tilt.to_radians(), other.tilt.to_radians());
        (a.sin() * b.sin() * self.azimuth_diff(other).to_radians().cos() + a.cos() * b.cos()).clamp(-1.0, 1.0).acos()
    }
}

/// Fasst gleich ausgerichtete Flächen zusammen (die größte gibt die Ausrichtung vor) und schlägt über
/// [`MAX_PLANES`] hinaus die kleinste Gruppe der ähnlichsten zu. Die kWp-Summe bleibt. Größte zuerst.
fn group_planes(mut faces: Vec<Plane>) -> Vec<Plane> {
    faces.sort_by(|a, b| b.kwp.total_cmp(&a.kwp));
    let mut groups: Vec<Plane> = Vec::new();
    for f in faces {
        match groups.iter_mut().find(|g| g.same_direction(&f)) {
            Some(g) => g.kwp += f.kwp,
            None => groups.push(f),
        }
    }
    while groups.len() > MAX_PLANES {
        let smallest = (0..groups.len()).rev().min_by(|a, b| groups[*a].kwp.total_cmp(&groups[*b].kwp)).unwrap_or(0);
        let s = groups.remove(smallest);
        if let Some(g) = groups.iter_mut().min_by(|a, b| a.angle_to(&s).total_cmp(&b.angle_to(&s))) {
            g.kwp += s.kwp;
        }
    }
    groups.sort_by(|a, b| b.kwp.total_cmp(&a.kwp));
    groups
}

/// Neigung und Richtung nimmt die API nur als ganze Zahlen.
fn whole(x: f64) -> f64 {
    if x.is_finite() { dvhub_types::js::math_round(x) } else { x }
}

/// `resolveForecastSolarParams(cfg)` → `{lat, lon, dec, az, kwp}` (eine Abfrage), `{lat, lon, kwp, planes: [{dec, az,
/// kwp}]}` (mehrere) oder `None`.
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
    // Fehlt einer Fläche Neigung oder Richtung, gilt der Wert der Anlage.
    let or_plant = |v: Option<&Value>, plant: &Value| Some(js::number(v)).filter(|x| x.is_finite()).unwrap_or(js::number(Some(plant)));
    let groups = group_planes(
        strings
            .iter()
            .map(|s| Plane {
                tilt: or_plant(s.get("tiltDeg"), &dec),
                azimuth: or_plant(s.get("azimuthDeg"), &az_raw),
                kwp: js::number(s.get("kwp")),
            })
            .collect(),
    );
    if groups.len() > 1 {
        let planes: Vec<Value> = groups
            .iter()
            .map(|g| json!({ "dec": js::jnum(whole(g.tilt)), "az": js::jnum(whole(g.azimuth - 180.0)), "kwp": js::jnum(dvhub_config::pv_plants::clean_kwp(g.kwp)) }))
            .collect();
        return Some(json!({ "lat": loc["lat"], "lon": loc["lon"], "kwp": js::jnum(kwp), "planes": planes }));
    }
    if let Some(g) = groups.first() {
        if g.tilt.is_finite() {
            dec = js::jnum(g.tilt);
        }
        if g.azimuth.is_finite() {
            az_raw = js::jnum(g.azimuth);
        }
    }
    let az = whole(js::number(Some(&az_raw)) - 180.0);
    if js::number(Some(&dec)).is_finite() {
        dec = js::jnum(whole(js::number(Some(&dec))));
    }
    Some(json!({ "lat": loc["lat"], "lon": loc["lon"], "dec": dec, "az": js::jnum(az), "kwp": js::jnum(kwp) }))
}

/// Addiert die Reihen mehrerer Flächen auf einem gemeinsamen Viertelstundenraster. Die API liefert Leistungen zu
/// unregelmäßigen Zeitpunkten (linear dazwischen: so ergibt sich ihr `watt_hours_period`); je Viertelstunde zählt die
/// mittlere Leistung jeder Fläche, außerhalb ihrer Zeilen 0. So geht keine Energie verloren und keine kommt dazu.
fn sum_planes(planes: &[Vec<(i64, f64)>]) -> Vec<Value> {
    let first = planes.iter().filter_map(|p| p.first()).map(|p| p.0).min();
    let last = planes.iter().filter_map(|p| p.last()).map(|p| p.0).max();
    let (Some(first), Some(last)) = (first, last) else { return Vec::new() };
    let start = first.div_euclid(QUARTER_MS) * QUARTER_MS;
    // Heute und morgen; alles über eine Woche ist ein Datenfehler.
    if last - start > 7 * 24 * HOUR_MS {
        return Vec::new();
    }
    let count = ((last - start + QUARTER_MS - 1) / QUARTER_MS) as usize;
    // Wattmillisekunden je Viertelstunde.
    let mut energy = vec![0f64; count];
    for plane in planes {
        for seg in plane.windows(2) {
            let ((t0, p0), (t1, p1)) = (seg[0], seg[1]);
            let at = |t: i64| p0 + (p1 - p0) * (t - t0) as f64 / (t1 - t0) as f64;
            let mut a = t0;
            while a < t1 {
                let i = ((a - start) / QUARTER_MS) as usize;
                let b = t1.min(start + (i as i64 + 1) * QUARTER_MS);
                energy[i] += (at(a) + at(b)) / 2.0 * (b - a) as f64;
                a = b;
            }
        }
    }
    energy
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let w = dvhub_types::js::math_round(e / QUARTER_MS as f64 * 10.0) / 10.0;
            json!({ "ts_utc": js::iso(start + i as i64 * QUARTER_MS), "power_w": js::jnum(w) })
        })
        .collect()
}

/// Slots einer Fläche als Stützpunkte, zeitlich geordnet, je Zeitpunkt einer.
fn points_of(slots: &[Value]) -> Vec<(i64, f64)> {
    let mut p: Vec<(i64, f64)> = slots.iter().filter_map(|s| Some((js::ts_of(s.get("ts_utc"))?, js::number(s.get("power_w"))))).collect();
    p.sort_by_key(|x| x.0);
    p.dedup_by_key(|x| x.0);
    p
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

/// Was einen Neustart überleben muss.
#[derive(Debug, Default, Clone)]
struct State {
    /// Wofür `slots` gilt (Standort, Zeitzone, Flächen).
    key: String,
    slots: Vec<Value>,
    fetched_at: Option<i64>,
    /// Beginn des letzten Laufs mit Abrufen.
    last_run: Option<i64>,
    /// Zeitpunkte der Abrufe der letzten Stunde.
    calls: Vec<i64>,
    /// Pause nach `429`.
    blocked_until: i64,
}

impl State {
    fn from_json(v: &Value) -> Self {
        let int = |k: &str| v.get(k).and_then(Value::as_i64);
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        Self {
            key: v.get("key").and_then(Value::as_str).unwrap_or_default().to_string(),
            slots: list("slots"),
            fetched_at: int("fetchedAt"),
            last_run: int("lastRun"),
            calls: list("calls").iter().filter_map(Value::as_i64).collect(),
            blocked_until: int("blockedUntil").unwrap_or(0),
        }
    }
    fn to_json(&self) -> Value {
        json!({ "key": self.key, "slots": self.slots, "fetchedAt": self.fetched_at, "lastRun": self.last_run,
                "calls": self.calls, "blockedUntil": self.blocked_until })
    }
    /// Alte Abrufe vergessen; eine zurückgestellte Uhr sperrt höchstens eine Stunde.
    fn expire(&mut self, now: i64) {
        self.calls.iter_mut().for_each(|t| *t = (*t).min(now));
        self.calls.retain(|t| now - *t < HOUR_MS);
        self.last_run = self.last_run.map(|t| t.min(now));
        self.blocked_until = self.blocked_until.min(now + HOUR_MS);
    }
    fn may_fetch(&self, now: i64, requests: usize) -> bool {
        now >= self.blocked_until
            && self.last_run.is_none_or(|t| now - t >= requests as i64 * MIN_INTERVAL_MS)
            && self.calls.len() + requests <= HOURLY_LIMIT
    }
    /// Der letzte vollständige Stand, solange er zu dieser Anlage gehört und noch in die Zukunft reicht.
    fn current(&self, key: &str, now: i64) -> Option<Vec<Value>> {
        let ahead = self.slots.iter().any(|s| js::ts_of(s.get("ts_utc")).is_some_and(|t| t > now));
        (self.key == key && ahead).then(|| self.slots.clone())
    }
}

/// Warum ein Lauf keine vollständige Antwort bekam.
enum Failed {
    RateLimited,
    Other,
}

pub struct ForecastSolar {
    env: Env,
    fetch: Arc<dyn Fetch>,
    store: Arc<ForecastStore>,
    /// Nur ein Lauf zur Zeit (Zählung der Abrufe).
    running: tokio::sync::Mutex<()>,
    /// `None`, bis der Stand aus der Ablage gelesen ist.
    state: Mutex<Option<State>>,
}

impl ForecastSolar {
    pub fn new(env: Env, fetch: Arc<dyn Fetch>, store: Arc<ForecastStore>) -> Self {
        Self { env, fetch, store, running: tokio::sync::Mutex::new(()), state: Mutex::new(None) }
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, Option<State>> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn last_fetch_at(&self) -> Option<i64> {
        self.memory().as_ref().and_then(|s| s.fetched_at)
    }
    pub fn cached_slots(&self) -> usize {
        self.memory().as_ref().map_or(0, |s| s.slots.len())
    }

    async fn load(&self) -> State {
        if let Some(s) = self.memory().clone() {
            return s;
        }
        // Ein leerer Stand überschriebe Abrufzählung und Pause: einen Lesefehler (Datenbank beim Start ausgelastet) erst wiederholen.
        let mut retries = if self.store.is_ready() { 2 } else { 0 };
        loop {
            match self.store.forecast_solar_state().await {
                Ok(v) => return v.map(|v| State::from_json(&v)).unwrap_or_default(),
                Err(_) if retries > 0 => {
                    retries -= 1;
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Err(e) => {
                    self.env.log("forecast_solar_state_error", json!({ "error": e.message }));
                    return State::default();
                }
            }
        }
    }

    async fn save(&self, state: &State) {
        *self.memory() = Some(state.clone());
        if let Err(e) = self.store.set_forecast_solar_state(&state.to_json()).await {
            self.env.log("forecast_solar_state_error", json!({ "error": e.message }));
        }
    }

    /// Ein Abruf → Slots.
    async fn request(&self, url: String, zone: &str) -> Result<Vec<Value>, Failed> {
        let res = match self.fetch.fetch(Request::get(url, 15_000).header("Accept", "application/json").follow()).await {
            Ok(r) => r,
            Err(e) => {
                self.env.log("forecast_solar_error", json!({ "error": node_fetch_message(&e) }));
                return Err(Failed::Other);
            }
        };
        if !res.ok() {
            let body = String::from_utf16_lossy(&res.text().encode_utf16().take(200).collect::<Vec<u16>>());
            self.env.log("forecast_solar_error", json!({ "status": res.status, "body": body }));
            return Err(if res.status == 429 { Failed::RateLimited } else { Failed::Other });
        }
        match js::json_parse(&res.text()) {
            Ok(data) => Ok(parse_forecast_solar_in(&data, zone)),
            Err(e) => {
                self.env.log("forecast_solar_error", json!({ "error": e }));
                Err(Failed::Other)
            }
        }
    }

    /// Alle Flächen nacheinander; beim ersten Fehler ist Schluss. `sent` zählt die abgeschickten Abrufe.
    async fn request_all(&self, urls: Vec<String>, zone: &str, sent: &mut usize) -> Result<Vec<Value>, Failed> {
        let single = urls.len() == 1;
        let mut planes = Vec::new();
        for url in urls {
            *sent += 1;
            let slots = self.request(url, zone).await?;
            if slots.is_empty() {
                self.env.log("forecast_solar_error", json!({ "error": "empty_response" }));
                return Err(Failed::Other);
            }
            if single {
                return Ok(slots);
            }
            planes.push(slots);
        }
        // Reicht eine Antwort weniger weit (Tageswechsel zwischen den Abrufen), wäre die Summe dort eine Teilsumme.
        let days = |slots: &[Value]| {
            slots.iter().filter_map(|s| js::ts_of(s.get("ts_utc"))).map(|t| tz::local_date(t, zone)).collect::<BTreeSet<_>>()
        };
        if planes.windows(2).any(|w| days(&w[0]) != days(&w[1])) {
            self.env.log("forecast_solar_error", json!({ "error": "planes_cover_different_days" }));
            return Err(Failed::Other);
        }
        Ok(sum_planes(&planes.iter().map(|p| points_of(p)).collect::<Vec<_>>()))
    }

    /// `fetchForecast()` → Slots, im Fehlerfall und innerhalb des Kontingents der letzte gültige Stand. Den Gauge
    /// `forecastAgeSeconds` setzt Node nicht hier, sondern bei jedem Prognose-Antwortbau
    /// (`services/forecast/index.js:449-459`, siehe [`crate::forecast::ForecastRuntime::build_forecast_response`]).
    pub async fn fetch_forecast(&self) -> Option<Vec<Value>> {
        let _running = self.running.lock().await;
        let cfg = self.env.cfg();
        let Some(p) = resolve_forecast_solar_params(&cfg) else {
            self.env.log("forecast_solar_skip", json!({ "reason": "missing_params" }));
            return None;
        };
        let zone = dvhub_config::system_timezone::effective_time_zone(&cfg);
        let s = |v: &Value, k: &str| js::to_js_string(v.get(k));
        let planes = p.get("planes").and_then(Value::as_array).cloned().unwrap_or_else(|| vec![p.clone()]);
        let urls: Vec<String> = planes
            .iter()
            .map(|f| {
                format!(
                    "https://api.forecast.solar/estimate/{}/{}/{}/{}/{}",
                    s(&p, "lat"),
                    s(&p, "lon"),
                    s(f, "dec"),
                    s(f, "az"),
                    s(f, "kwp")
                )
            })
            .collect();
        let key = format!("{zone}|{}", urls.join("|"));
        let now = self.env.now();
        let mut state = self.load().await;
        state.expire(now);
        let current = state.current(&key, now);
        if !state.may_fetch(now, urls.len()) {
            *self.memory() = Some(state);
            return current;
        }
        // Vor dem ersten Abruf vormerken: Auch ein Absturz mittendrin zählt.
        let (requests, before) = (urls.len(), state.calls.len());
        state.last_run = Some(now);
        state.calls.extend(std::iter::repeat_n(now, requests));
        self.save(&state).await;
        let mut sent = 0;
        let result = self.request_all(urls, &zone, &mut sent).await;
        state.calls.truncate(before + sent);
        let slots = match result {
            Ok(slots) if !slots.is_empty() => slots,
            failed => {
                if matches!(failed, Err(Failed::RateLimited)) {
                    state.blocked_until = self.env.now() + HOUR_MS;
                    self.env.log("forecast_solar_rate_limited", json!({ "pauseMinutes": 60 }));
                }
                self.save(&state).await;
                return current;
            }
        };
        let points: Vec<Value> = slots
            .iter()
            .map(|s| json!({ "model": "forecast_solar", "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": 0.7 }))
            .collect();
        if let Err(e) = self.store.insert_pv_forecast_batch(&points).await {
            self.env.log("forecast_solar_store_error", json!({ "error": e.message }));
        }
        state.key = key;
        state.slots.clone_from(&slots);
        state.fetched_at = Some(self.env.now());
        self.save(&state).await;
        self.env.log("forecast_solar_ok", json!({ "slots": slots.len(), "kwp": p["kwp"], "planes": requests }));
        Some(slots)
    }
}
