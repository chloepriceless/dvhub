//! pvnode (Node `services/forecast/pvnode-client.js`): Prognose und Vergangenheit je Site-ID (GET) oder inline mit
//! den PV-Strings aus DVhub (POST), Wiederholung wie `p-retry` (3×, 1/2/4 s), Ortszeiten der Antwort nach UTC,
//! Kontingent-Zähler.

use crate::effective_pv::{effective_pv_kwp, forecast_plants};
use crate::env::Env;
use crate::fetch::{Fetch, FetchError, Request};
use crate::fog_guard::{FogGuard, PvnodeHour};
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::pvnode_plans::resolve_pvnode_plan;
use crate::pvnode_quota::PvnodeQuota;
use crate::tz;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const PVNODE_BASE: &str = "https://api.pvnode.com/v2";
pub const SITE_NOT_FOUND_HINT: &str = "pvnode kennt die eingetragene Site-ID nicht (gelöscht, vertippt oder zu einem anderen Konto) — Einstellungen → Prognose → pvnode: Site-ID prüfen, in der pvnode-Web-App wiederherstellen oder leeren (dann rechnet pvnode mit den PV-Strings aus DVhub)";

fn has_explicit_zone(s: &str) -> bool {
    let b = s.as_bytes();
    if matches!(b.last(), Some(b'z' | b'Z')) {
        return true;
    }
    // [+-]\d\d:?\d\d$
    let n = b.len();
    let dig = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    (n >= 5 && matches!(b[n - 5], b'+' | b'-') && dig(n - 4) && dig(n - 3) && dig(n - 2) && dig(n - 1))
        || (n >= 6 && matches!(b[n - 6], b'+' | b'-') && dig(n - 5) && dig(n - 4) && b[n - 3] == b':' && dig(n - 2) && dig(n - 1))
}

/// `localWallClockToUtcIso(localTs, ianaTz)`: Ortszeit der Zone → UTC (Zone geraten, einmal nachgeprüft).
/// Unbekannte Zonen rechnen wie Berlin (Node: `Intl` kennt jede IANA-Zone – Abweichung, siehe A-P13).
pub fn local_wall_clock_to_utc_iso(local_ts: Option<&Value>, iana_tz: Option<&str>) -> Option<String> {
    let v = local_ts.filter(|v| !v.is_null())?;
    let s = js::to_js_string(Some(v));
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if has_explicit_zone(s) {
        return js::date_parse_tag_ueberlauf(s).map(js::iso);
    }
    let guess = js::date_parse_tag_ueberlauf(&format!("{s}Z"))?;
    let Some(zone) = iana_tz.filter(|z| !z.is_empty()) else { return Some(js::iso(guess)) };
    let off1 = tz::offset_ms(guess, zone);
    let mut utc = guess - off1;
    let off2 = tz::offset_ms(utc, zone);
    if off2 != off1 {
        utc = guess - off2;
    }
    Some(js::iso(utc))
}

fn plant_ok(p: &Value) -> bool {
    js::number(p.get("kwp")) > 0.0 && js::number(p.get("tiltDeg")).is_finite() && js::number(p.get("azimuthDeg")).is_finite()
}

/// `buildStrings(plants)` → `[{slope, orientation, power_kw}]`.
pub fn build_strings(plants: &Value) -> Vec<Value> {
    plants
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|p| plant_ok(p))
                .map(|p| {
                    json!({ "slope": js::jnum(js::number(p.get("tiltDeg"))), "orientation": js::jnum(js::number(p.get("azimuthDeg"))),
                            "power_kw": js::jnum(js::number(p.get("kwp"))) })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// pvnode stempelt eine Viertelstunde mit ihrem Ende (an gespeicherten Antworten gemessen; die Doku sagt nichts dazu).
const STAMP_TO_START_MS: i64 = 15 * 60 * 1000;

/// `extractValues(body)` → `[{ts_utc, power_w}]`, `ts_utc` = Beginn der Viertelstunde.
pub fn extract_values(body: &Value) -> Vec<Value> {
    let (arr, zone) = match body {
        Value::Array(a) => (Some(a), None),
        Value::Object(o) => {
            let zone = o.get("timezone").and_then(Value::as_str);
            let arr = ["values", "forecasts", "data", "forecast"].iter().find_map(|k| o.get(*k).and_then(Value::as_array));
            (arr, zone)
        }
        _ => (None, None),
    };
    let Some(arr) = arr else { return Vec::new() };
    let first = |e: &Value, keys: &[&str]| keys.iter().find_map(|k| e.get(*k).filter(|v| !v.is_null()).cloned());
    arr.iter()
        .filter(|e| e.is_object())
        .filter_map(|e| {
            let ts = first(e, &["timestamp", "time", "ts", "ts_utc", "datetime"])?;
            let pw = first(e, &["pv_power", "power_w", "power", "watts"])?;
            let power = js::number(Some(&pw));
            if !power.is_finite() {
                return None;
            }
            let end = local_wall_clock_to_utc_iso(Some(&ts), zone)?;
            let iso = js::iso(js::ts_of(Some(&json!(end)))? - STAMP_TO_START_MS);
            Some(json!({ "ts_utc": iso, "power_w": js::jnum(power) }))
        })
        .collect()
}

/// Stündliches Wetter aus der Antwort mit `include=weather` (nur 1.1). Code = häufigster der Viertelstunden, bei Gleichstand
/// der frühere; Temperatur, Wind und Feuchte gemittelt, Niederschlag summiert. Ohne Wetterfelder leer.
pub fn extract_weather(body: &Value) -> Vec<PvnodeHour> {
    let zone = body.get("timezone").and_then(Value::as_str);
    let Some(values) = body.get("values").and_then(Value::as_array) else { return Vec::new() };
    let mut by: std::collections::BTreeMap<i64, Vec<&Value>> = std::collections::BTreeMap::new();
    for v in values {
        let Some(t) = local_wall_clock_to_utc_iso(v.get("timestamp"), zone).and_then(|t| js::ts_of(Some(&json!(t)))) else { continue };
        by.entry(t.div_euclid(3_600_000) * 3_600_000).or_default().push(v);
    }
    by.into_iter()
        .filter_map(|(ts_ms, rows)| {
            let mut codes: Vec<(i64, usize)> = Vec::new();
            for c in rows.iter().filter_map(|r| r.get("weather_code")?.as_f64()).filter(|c| (0.0..=99.0).contains(c)) {
                match codes.iter_mut().find(|(k, _)| *k == c as i64) {
                    Some(e) => e.1 += 1,
                    None => codes.push((c as i64, 1)),
                }
            }
            let most = codes.iter().map(|c| c.1).max()?;
            let nums = |k: &str| rows.iter().filter_map(|r| r.get(k)?.as_f64()).collect::<Vec<f64>>();
            let round = |v: f64| (v * 10.0).round() / 10.0;
            let mean = |k: &str| Some(nums(k)).filter(|n| !n.is_empty()).map(|n| round(n.iter().sum::<f64>() / n.len() as f64));
            Some(PvnodeHour {
                ts_ms,
                weather_code: codes.iter().find(|c| c.1 == most).map(|c| c.0),
                temperature_c: mean("temp"),
                wind_speed_ms: mean("wind_speed"),
                humidity_pct: mean("relative_humidity"),
                precipitation_mm: Some(nums("precipitation_mm")).filter(|n| !n.is_empty()).map(|n| round(n.iter().sum())),
            })
        })
        .collect()
}

/// Lehnt pvnode die Anfrage selbst ab (4xx)? Schlüssel falsch (401), Anlage unbekannt (404) und Kontingent (429) haben nichts
/// mit dem Wetter zu tun; 403 kann „in diesem Tarif nicht enthalten“ heißen.
fn may_be_weather(message: &str) -> bool {
    message == "pvnode_auth_403" || (message.starts_with("pvnode_http_4") && message != "pvnode_http_404")
}

/// `clampForecastDays(v, fallback)` (1…7).
pub fn clamp_forecast_days(v: Option<&Value>, fallback: f64) -> f64 {
    match v {
        None | Some(Value::Null) => return fallback,
        Some(Value::String(s)) if s.is_empty() => return fallback,
        _ => {}
    }
    let n = js::number(v).floor();
    if !n.is_finite() {
        return fallback;
    }
    1f64.max(7f64.min(n))
}

/// `resolveLocation(cfg)` → `{lat, lon}` als Zahlen.
pub fn resolve_location(cfg: &Value) -> Option<Value> {
    let pick = |k: &str| {
        cfg.pointer(&format!("/forecast/location/{k}"))
            .filter(|v| !v.is_null())
            .or_else(|| cfg.pointer(&format!("/schedule/smallMarketAutomation/location/{k}")))
    };
    let (lat, lon) = (js::number(pick("latitude")), js::number(pick("longitude")));
    (lat.is_finite() && lon.is_finite()).then(|| json!({ "lat": js::jnum(lat), "lon": js::jnum(lon) }))
}

/// `resolvePlants(cfg)` → `[{kwp, tiltDeg, azimuthDeg}]`.
pub fn resolve_plants(cfg: &Value) -> Vec<Value> {
    let pv = cfg.pointer("/forecast/pv");
    let strings = pv.and_then(|p| p.get("strings")).and_then(Value::as_array);
    let use_strings = pv.and_then(|p| p.get("configLevel")) == Some(&json!("detailed")) && strings.is_some_and(|s| s.iter().any(plant_ok));
    let raw: Vec<Value> = if use_strings { strings.cloned().unwrap_or_default() } else { forecast_plants(cfg) };
    let mut plants: Vec<Value> = raw
        .iter()
        .filter(|p| plant_ok(p))
        .map(|p| {
            json!({ "kwp": js::jnum(js::number(p.get("kwp"))), "tiltDeg": js::jnum(js::number(p.get("tiltDeg"))),
                    "azimuthDeg": js::jnum(js::number(p.get("azimuthDeg"))) })
        })
        .collect();
    if plants.is_empty() && js::number(pv.and_then(|p| p.get("totalKwp"))) > 0.0 {
        let or = |k: &str, d: f64| pv.and_then(|p| p.get(k)).filter(|v| !v.is_null()).map_or(d, |v| js::number(Some(v)));
        plants.push(json!({ "kwp": js::jopt(effective_pv_kwp(cfg)), "tiltDeg": js::jnum(or("tiltDeg", 35.0)), "azimuthDeg": js::jnum(or("azimuthDeg", 180.0)) }));
    }
    plants
}

/// Fertige Anfrage (Node `buildRequest`).
#[derive(Debug, Clone, PartialEq)]
pub struct PvnodeRequest {
    pub url: String,
    pub method: &'static str,
    pub body: Option<String>,
    pub timeout_ms: u64,
}

fn build_request(
    kind: &str,
    site_id: Option<&str>,
    lat: &Value,
    lon: &Value,
    plants: &Value,
    query: &str,
    timeout_ms: u64,
) -> PvnodeRequest {
    let q = if query.is_empty() { String::new() } else { format!("?{query}") };
    match site_id.filter(|s| !s.is_empty()) {
        Some(s) => {
            PvnodeRequest { url: format!("{PVNODE_BASE}/{kind}/{}{q}", js::encode_uri_component(s)), method: "GET", body: None, timeout_ms }
        }
        None => PvnodeRequest {
            url: format!("{PVNODE_BASE}/{kind}/inline{q}"),
            method: "POST",
            body: Some(js::stringify(&json!({ "latitude": lat, "longitude": lon, "strings": build_strings(plants) }))),
            timeout_ms,
        },
    }
}

fn http_request(api_key: &str, r: &PvnodeRequest) -> Request {
    let mut req = match &r.body {
        Some(b) => Request::post(&r.url, b.clone(), r.timeout_ms),
        None => Request::get(&r.url, r.timeout_ms),
    };
    req.method = r.method.to_string();
    req.headers.clear();
    req = req.header("Authorization", format!("Bearer {api_key}")).header("Accept", "application/json");
    if r.body.is_some() {
        req = req.header("Content-Type", "application/json");
    }
    req.follow()
}

/// Fehler eines Abrufs: `abort` = `p-retry`-`AbortError` (kein neuer Versuch).
#[derive(Debug, Clone, PartialEq)]
pub struct PvnodeError {
    pub message: String,
    pub abort: bool,
}

/// `pvnodeFetch(apiKey, req)` mit `p-retry` (3 Wiederholungen, 1 s · 2ⁿ, höchstens 10 s). Laut p-retry 8 kommt bei
/// `AbortError` der innere Fehler zurück (Name „Error“) – `abort` merkt sich das nur für Tests.
pub async fn pvnode_fetch(fetch: &dyn Fetch, api_key: &str, r: &PvnodeRequest, base_delay_ms: u64) -> Result<Value, PvnodeError> {
    let mut attempt = 0u32;
    loop {
        let res = fetch.fetch(http_request(api_key, r)).await;
        let err = match res {
            Ok(res) => {
                let st = res.status;
                if st == 429 {
                    return Err(PvnodeError { message: "pvnode_rate_limited".into(), abort: true });
                }
                if st == 401 || st == 403 {
                    return Err(PvnodeError { message: format!("pvnode_auth_{st}"), abort: true });
                }
                if (400..500).contains(&st) && st != 408 {
                    return Err(PvnodeError { message: format!("pvnode_http_{st}"), abort: true });
                }
                if !res.ok() {
                    format!("pvnode_http_{st}")
                } else {
                    match js::json_parse(&res.text()) {
                        Ok(v) => return Ok(v),
                        Err(e) => e,
                    }
                }
            }
            Err(FetchError::Timeout) => "The operation was aborted due to timeout".to_string(),
            Err(FetchError::Network(_)) => "fetch failed".to_string(),
        };
        if attempt >= 3 {
            return Err(PvnodeError { message: err, abort: false });
        }
        let delay = (base_delay_ms * 2u64.pow(attempt)).min(base_delay_ms * 10);
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        attempt += 1;
    }
}

fn round1_sorted(rows: Vec<Value>) -> Vec<Value> {
    let mut pts: Vec<Value> = rows
        .into_iter()
        .map(|s| json!({ "ts_utc": s["ts_utc"], "power_w": js::jnum(dvhub_types::js::math_round(js::number(s.get("power_w")) * 10.0) / 10.0) }))
        .collect();
    pts.sort_by(|a, b| a["ts_utc"].as_str().unwrap_or("").cmp(b["ts_utc"].as_str().unwrap_or("")));
    pts
}

#[derive(Default)]
struct ClientState {
    last_fetch_at: i64,
    cached: Option<Vec<Value>>,
    reported_not_found: Option<String>,
    reported_error: Option<String>,
    /// Wofür `cached` gilt (Zugang, Standort-ID oder Standort mit Flächen).
    cache_key: Option<String>,
    /// Bis dahin ohne Wetter anfragen (pvnode hat die Anfrage mit Wetter abgelehnt).
    no_weather_until: i64,
}

pub struct PvnodeClient {
    env: Env,
    fetch: Arc<dyn Fetch>,
    store: Arc<ForecastStore>,
    quota: Option<Arc<PvnodeQuota>>,
    st: Mutex<ClientState>,
    /// Nimmt das Wetter der Antwort; nur dann wird es angefordert.
    weather: std::sync::OnceLock<Arc<FogGuard>>,
    /// Grundabstand der Wiederholungen (Node 1000 ms); Tests setzen 0.
    pub retry_base_ms: u64,
}

impl PvnodeClient {
    pub fn new(env: Env, fetch: Arc<dyn Fetch>, store: Arc<ForecastStore>, quota: Option<Arc<PvnodeQuota>>) -> Self {
        Self { env, fetch, store, quota, st: Mutex::new(ClientState::default()), weather: std::sync::OnceLock::new(), retry_base_ms: 1000 }
    }

    /// Wetter mit anfordern und dorthin geben (einmal beim Bau). Zählt bei pvnode nicht als weiterer Abruf.
    pub fn set_weather_sink(&self, f: Arc<FogGuard>) {
        let _ = self.weather.set(f);
    }

    /// Ein Prognoseabruf, wenn möglich mit Wetter. Lehnt pvnode das ab, sofort noch einmal ohne und das eine Woche lang merken
    /// (einen Tag, wenn es auch ohne Wetter nicht ging: dann lag es an etwas anderem).
    async fn fetch_with_weather(&self, key: &str, req: PvnodeRequest) -> Result<Value, PvnodeError> {
        const DAY_MS: i64 = 86_400_000;
        let now = self.env.now();
        let Some(sink) = self.weather.get().filter(|_| now >= self.st().no_weather_until) else {
            return pvnode_fetch(self.fetch.as_ref(), key, &req, self.retry_base_ms).await;
        };
        let with = PvnodeRequest { url: format!("{}&include=default&include=weather", req.url), ..req.clone() };
        match pvnode_fetch(self.fetch.as_ref(), key, &with, self.retry_base_ms).await {
            Ok(d) => {
                sink.note_pvnode(extract_weather(&d));
                Ok(d)
            }
            Err(e) if may_be_weather(&e.message) => {
                let r = pvnode_fetch(self.fetch.as_ref(), key, &req, self.retry_base_ms).await;
                self.st().no_weather_until = now + if r.is_ok() { 7 * DAY_MS } else { DAY_MS };
                if r.is_ok() {
                    self.env.log("pvnode_weather_unavailable", json!({ "error": e.message }));
                }
                r
            }
            Err(e) => Err(e),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, ClientState> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn last_fetch_at(&self) -> i64 {
        self.st().last_fetch_at
    }

    pub fn is_configured(&self) -> bool {
        js::truthy(self.env.cfg().pointer("/forecast/pvnode/apiKey"))
    }

    fn site_id(cfg: &Value) -> String {
        let v = cfg.pointer("/forecast/pvnode/siteId").filter(|v| !v.is_null());
        v.map_or_else(String::new, |v| js::to_js_string(Some(v))).trim().to_string()
    }

    async fn bump_quota(&self) -> Result<(), String> {
        match &self.quota {
            Some(q) => q.increment(1.0).await.map_err(|e| e.message),
            None => self.store.increment_pvnode_quota(1.0).await.map_err(|e| e.message),
        }
    }

    /// `fetchForecast()` → Punkte `{ts_utc, power_w}` oder der letzte Stand.
    pub async fn fetch_forecast(&self) -> Result<Option<Vec<Value>>, String> {
        let cfg = self.env.cfg();
        let plan = resolve_pvnode_plan(&cfg).plan;
        // (abweichend von Node): der Zwischenspeicher gehört zu Zugang, Standort-ID bzw. Standort mit
        // Flächen. Wechselt das, zählt der alte Abruf nicht mehr – sonst liefert die neue Anlage die Prognose der alten.
        {
            let key = format!(
                "{}|{}|{}|{}",
                js::to_js_string(cfg.pointer("/forecast/pvnode/apiKey")),
                Self::site_id(&cfg),
                resolve_location(&cfg).map_or_else(String::new, |l| l.to_string()),
                Value::Array(resolve_plants(&cfg))
            );
            let mut s = self.st();
            if s.cache_key.as_ref().is_some_and(|k| *k != key) {
                *s = ClientState::default();
            }
            s.cache_key = Some(key);
        }
        if ((self.env.now() - self.st().last_fetch_at) as f64) < plan.fetch_interval_ms {
            return Ok(self.st().cached.clone());
        }
        let Some(key) = cfg.pointer("/forecast/pvnode/apiKey").filter(|v| js::truthy(Some(v))) else {
            self.env.log("pvnode_skip", json!({ "reason": "missing_apikey" }));
            return Ok(None);
        };
        let key = js::to_js_string(Some(key));
        if self.quota.as_ref().is_some_and(|q| q.is_exhausted()) {
            self.env.log("pvnode_skipped_quota_exhausted", json!({}));
            return Ok(self.st().cached.clone());
        }
        let site = Self::site_id(&cfg);
        let days = plan.max_forecast_days.min(clamp_forecast_days(cfg.pointer("/forecast/pvnode/forecastDays"), 2.0));
        let query = js::form_urlencode(&[("forecast_days", &js::num_to_string(days))]);
        let req = if !site.is_empty() {
            build_request("forecast", Some(&site), &Value::Null, &Value::Null, &Value::Null, &query, 20_000)
        } else {
            let Some(loc) = resolve_location(&cfg) else {
                self.env.log("pvnode_skip", json!({ "reason": "missing_location" }));
                return Ok(None);
            };
            let plants = resolve_plants(&cfg);
            if plants.is_empty() {
                self.env.log("pvnode_skip", json!({ "reason": "no_plants_configured" }));
                return Ok(None);
            }
            build_request("forecast", None, &loc["lat"], &loc["lon"], &Value::Array(plants), &query, 20_000)
        };
        let mode = if site.is_empty() { "inline" } else { "site" };
        let data = match self.fetch_with_weather(&key, req).await {
            Ok(d) => match self.bump_quota().await {
                Ok(()) => {
                    self.env.log("pvnode_ok", json!({ "mode": mode }));
                    let mut s = self.st();
                    s.reported_not_found = None;
                    s.reported_error = None;
                    d
                }
                Err(e) => return self.on_error(&e, &site),
            },
            Err(e) => return self.on_error(&e.message, &site),
        };
        let points = round1_sorted(extract_values(&data));
        if !points.is_empty() {
            let rows: Vec<Value> = points
                .iter()
                .map(|s| json!({ "model": "pvnode", "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": 0.75 }))
                .collect();
            // Node: ohne await (läuft nebenher).
            let store = Arc::clone(&self.store);
            let env = self.env.clone();
            tokio::spawn(async move {
                if let Err(e) = store.insert_pv_forecast_batch(&rows).await {
                    env.log("pvnode_persist_error", json!({ "error": e.message }));
                }
            });
        }
        let now = self.env.now();
        let mut s = self.st();
        s.last_fetch_at = now;
        s.cached = Some(points.clone());
        Ok(Some(points))
    }

    fn on_error(&self, message: &str, site: &str) -> Result<Option<Vec<Value>>, String> {
        let mut s = self.st();
        if message == "pvnode_http_404" {
            let key = if site.is_empty() { "inline".to_string() } else { format!("site:{site}") };
            if s.reported_not_found.as_deref() != Some(&key) {
                s.reported_not_found = Some(key);
                let hint = if site.is_empty() {
                    "pvnode-Endpunkt /v2/forecast/inline nicht gefunden (API geändert?)"
                } else {
                    SITE_NOT_FOUND_HINT
                };
                drop(s);
                self.env.log_at(
                    "pvnode_site_not_found",
                    json!({ "mode": if site.is_empty() { "inline" } else { "site" }, "hint": hint }),
                    "warn",
                );
                return Ok(self.st().cached.clone());
            }
            return Ok(s.cached.clone());
        }
        if s.reported_error.as_deref() != Some(message) {
            s.reported_error = Some(message.to_string());
            drop(s);
            self.env.log("pvnode_error", json!({ "error": message }));
            // Node prüft `err.name === 'AbortError'`; p-retry 8 gibt aber den inneren Fehler (Name „Error“) zurück,
            // daher wird das Kontingent hier wie in Node nie gesperrt (A-P13, Node-Fehler übernommen).
            return Ok(self.st().cached.clone());
        }
        Ok(s.cached.clone())
    }

    /// `fetchHistory({startDate, endDate})` → (Slots, Aufrufe).
    pub async fn fetch_history(&self, start: &str, end: &str) -> Result<(Vec<Value>, Option<f64>), String> {
        let cfg = self.env.cfg();
        let key = cfg.pointer("/forecast/pvnode/apiKey").filter(|v| js::truthy(Some(v))).ok_or("pvnode_not_configured")?;
        let key = js::to_js_string(Some(key));
        let site = Self::site_id(&cfg);
        let query = js::form_urlencode(&[("start_date", start), ("end_date", end)]);
        let req = if !site.is_empty() {
            build_request("historical", Some(&site), &Value::Null, &Value::Null, &Value::Null, &query, 30_000)
        } else {
            let loc = resolve_location(&cfg).ok_or("pvnode_no_coords")?;
            let plants = resolve_plants(&cfg);
            if plants.is_empty() {
                return Err("pvnode_no_plants".into());
            }
            build_request("historical", None, &loc["lat"], &loc["lon"], &Value::Array(plants), &query, 30_000)
        };
        let data = pvnode_fetch(self.fetch.as_ref(), &key, &req, self.retry_base_ms).await.map_err(|e| e.message)?;
        self.bump_quota().await?;
        self.env.log(
            "pvnode_history_ok",
            json!({ "startDate": start, "endDate": end, "mode": if site.is_empty() { "inline" } else { "site" } }),
        );
        Ok((round1_sorted(extract_values(&data)), Some(1.0)))
    }
}

#[async_trait::async_trait]
impl crate::pvnode_backfill::HistoryClient for PvnodeClient {
    async fn fetch_history(&self, start: &str, end: &str) -> Result<(Vec<Value>, Option<f64>), String> {
        PvnodeClient::fetch_history(self, start, end).await
    }
}

/// `probePvnode({apiKey, siteId, lat, lon, slope, orientation, kwp})` (ein Versuch, kein Kontingent).
pub async fn probe_pvnode(fetch: &dyn Fetch, p: &Value) -> Value {
    let Some(key) = p.get("apiKey").filter(|v| js::truthy(Some(v))) else { return json!({ "ok": false, "error": "missing_apikey" }) };
    let sid = p.get("siteId").filter(|v| !v.is_null()).map_or_else(String::new, |v| js::to_js_string(Some(v))).trim().to_string();
    let query = js::form_urlencode(&[("forecast_days", "1")]);
    let d = |k: &str, x: f64| p.get(k).cloned().filter(|v| !v.is_null()).unwrap_or(js::jnum(x));
    let req = if !sid.is_empty() {
        build_request("forecast", Some(&sid), &Value::Null, &Value::Null, &Value::Null, &query, 20_000)
    } else {
        let plants = json!([{ "kwp": d("kwp", 1.0), "tiltDeg": d("slope", 30.0), "azimuthDeg": d("orientation", 180.0) }]);
        build_request("forecast", None, p.get("lat").unwrap_or(&Value::Null), p.get("lon").unwrap_or(&Value::Null), &plants, &query, 20_000)
    };
    let res = match fetch.fetch(http_request(&js::to_js_string(Some(key)), &req)).await {
        Ok(r) => r,
        Err(e) => return json!({ "ok": false, "error": crate::fetch::node_fetch_message(&e) }),
    };
    if !res.ok() {
        let why = if res.status == 404 && !sid.is_empty() {
            " — Site-ID bei pvnode nicht gefunden (gelöscht, vertippt oder anderes Konto?)"
        } else {
            ""
        };
        return json!({ "ok": false, "error": format!("pvnode HTTP {}{why}", res.status) });
    }
    let data = match js::json_parse(&res.text()) {
        Ok(d) => d,
        Err(e) => return json!({ "ok": false, "error": e }),
    };
    match extract_values(&data).first() {
        None => json!({ "ok": true, "sample": null }),
        Some(f) => {
            json!({ "ok": true, "sample": { "ts": f["ts_utc"], "watts": js::jnum(dvhub_types::js::math_round(js::number(f.get("power_w")))) } })
        }
    }
}
