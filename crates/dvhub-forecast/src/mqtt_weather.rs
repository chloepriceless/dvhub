//! MQTT-Wetter (Node `services/forecast/mqtt-weather.js` @84694cce): weather4lox (Loxone-Stundenprognose
//! `hfcN_*`, aktuelle Einstrahlung `cur_sr`) oder eigene Topics (GHI/Temperatur/Wolken) → `weather_forecasts`
//! (Anbieter `mqtt`) und gemessene Einstrahlung → `weather_observed` (`loxone_measured`).
//! TLS/WebSocket wie Node (mqtt.js macht das selbst): `mqtts:`/`ssl:`/`tls:`/`ws:`/`wss:` laufen über den
//! MQTT-Tunnel-Port [`dvhub_core::ports::MqttTunnelPort`] (`ctx.ports.mqtt_tunnel`; `dvhub-iface` setzt die Umsetzung auf
//! `dvhub-io`-Basis ein), `rumqttc` spricht 127.0.0.1 (A-P13-12). Der Dienst selbst hängt nur noch am Port.
//! Q3-Anmerkung: die Lockfile-Kanten dieses Dienstes (Dev-`dvhub-iface`/`dvhub-read`/`rustls`/`tokio-rustls`)
//! ergänzt cargo automatisch und ausschließlich im Paket-Eintrag `dvhub-forecast` (ableitend aus `Cargo.toml`);
//! `Cargo.lock` bleibt deshalb im von cargo generierten, konsistenten Stand.

use crate::env::{Bump, Env, SharedState, Tasks, lock, spawn_every};
use crate::js;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const LOXONE_EPOCH_OFFSET_S: f64 = 1_230_768_000.0;
pub const WEATHER4LOX_DEFAULT_PREFIX: &str = "weather4lox";
const NO_VALUE_SENTINEL: f64 = -9999.0;
pub const MAX_FORECAST_SLOTS: u32 = 48;
pub const DEFAULT_FLUSH_INTERVAL_MS: f64 = 60_000.0;
/// Ältere Messwerte (`cur_sr`, `cur_temp`, eigene Topics) gelten nicht mehr als aktuell (abweichend von Node; 2 h, weil Wetterdienste oft nur alle 30–60 min senden): ein ausgefallener Sensor oder Broker darf keine neuen „Messungen“ erzeugen.
pub const LIVE_MAX_AGE_MS: i64 = 2 * 3_600_000;

/// Schlüssel, die der Dienst überhaupt braucht: `cur_sr`, `cur_temp` und je Stunde
/// `hfcN_{date,sr,tt,ws,sky,hu}` mit N = 1…48. Alles andere unter dem Präfix wird nicht gespeichert.
fn weather4lox_key_used(key: &str) -> bool {
    if key == "cur_sr" || key == "cur_temp" {
        return true;
    }
    let Some(rest) = key.strip_prefix("hfc") else { return false };
    let Some((n, field)) = rest.split_once('_') else { return false };
    let ok_n = n.parse::<u32>().is_ok_and(|n| (1..=MAX_FORECAST_SLOTS).contains(&n)) && n.bytes().all(|b| b.is_ascii_digit());
    ok_n && matches!(field, "date" | "sr" | "tt" | "ws" | "sky" | "hu")
}

/// `loxoneEpochToUnixMs(x)`: Sekunden ab 2009-01-01 → ms seit 1970 (NaN bei Unzahl).
pub fn loxone_epoch_to_unix_ms(v: Option<&Value>) -> f64 {
    let n = js::number(v);
    if n.is_finite() { (n + LOXONE_EPOCH_OFFSET_S) * 1000.0 } else { f64::NAN }
}

/// `parseNumeric(payload)` für einen Text (MQTT-Nutzlast als UTF-8, wie `Buffer.toString()`).
pub fn parse_numeric_str(s: &str) -> Option<f64> {
    let mut raw = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}').to_string();
    if raw.is_empty() {
        return None;
    }
    if (raw.starts_with('{') || raw.starts_with('['))
        && let Ok(Value::Object(o)) = js::json_parse(&raw)
        && let Some(v) = o.get("value")
    {
        raw = js::to_js_string(Some(v));
    }
    let v = js::string_to_number(&raw);
    (v.is_finite() && v > NO_VALUE_SENTINEL).then_some(v)
}

/// `parseNumeric(payload)` für einen JSON-Wert (`null`/`undefined` → `None`, sonst `String(x)`).
pub fn parse_numeric(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(x) => parse_numeric_str(&js::to_js_string(Some(x))),
    }
}

/// `topicSuffix(topic, prefix)`: Rest hinter `prefix/` (Schrägstriche am Ende des Präfixes zählen nicht).
pub fn topic_suffix(topic: Option<&str>, prefix: &str) -> Option<String> {
    let topic = topic?;
    let base = prefix.trim_end_matches('/');
    let p = if base.is_empty() { String::new() } else { format!("{base}/") };
    if !p.is_empty() && !topic.starts_with(&p) {
        return None;
    }
    Some(topic[p.len()..].to_string())
}

fn or_null(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// `buildWeather4loxRows(raw)`: je Stunde `hfcN_date` + `hfcN_sr` eine Zeile.
pub fn build_weather4lox_rows(raw: Option<&Value>, provider: &str, max_slots: u32) -> Vec<Value> {
    let mut rows = Vec::new();
    let Some(raw) = raw.filter(|r| r.is_object()) else { return rows };
    // `sr` ist das Mittel der Stunde bis `date` (Visual Crossing, der einzige Dienst des Plugins mit Strahlung in der
    // Stundenprognose). Die Zeile ab `ts` bekommt deshalb den Wert der folgenden Stunde. Definition:
    // https://www.visualcrossing.com/resources/documentation/weather-data/weather-data-documentation/
    let means: std::collections::BTreeMap<i64, f64> = (1..=max_slots)
        .filter_map(|n| {
            let ts = loxone_epoch_to_unix_ms(raw.get(format!("hfc{n}_date")));
            let sr = js::number(raw.get(format!("hfc{n}_sr")).filter(|v| !v.is_null()));
            (ts.is_finite() && sr >= 0.0).then_some((ts as i64, sr))
        })
        .collect();
    for n in 1..=max_slots {
        let f = |k: &str| raw.get(format!("hfc{n}_{k}")).filter(|v| !v.is_null());
        let (Some(date), Some(_)) = (f("date"), f("sr")) else { continue };
        // Weather4Lox: `-9999` heißt „kein Wert“, der Wind kommt in km/h.
        let wind = f("ws").map(|v| js::number(Some(v))).filter(|w| *w >= 0.0).map_or(Value::Null, |w| js::jnum(w / 3.6));
        let ts = loxone_epoch_to_unix_ms(Some(date));
        if !ts.is_finite() {
            continue;
        }
        let sr = means.get(&(ts as i64 + 3_600_000)).map_or(Value::Null, |v| js::jnum(*v));
        rows.push(json!({
            "provider": provider,
            "ts_utc": js::iso(ts as i64),
            "ghi_wm2": sr,
            "dni_wm2": null,
            "dhi_wm2": null,
            "temperature_c": or_null(f("tt")),
            "wind_speed_ms": wind,
            "cloud_cover_pct": or_null(f("sky")),
            "visibility_m": null,
            "humidity_pct": or_null(f("hu")),
        }));
    }
    rows
}

/// `buildCustomNowcastRow({ghi, temperature, cloud}, nowMs)`: eine Zeile zur vollen Stunde.
pub fn build_custom_nowcast_row(values: Option<&Value>, now_ms: f64, provider: &str) -> Option<Value> {
    let values = values?;
    let ghi = values.get("ghi").filter(|v| !v.is_null())?;
    let g = js::number(Some(ghi));
    if !g.is_finite() {
        return None;
    }
    let hour = (now_ms / 3_600_000.0).floor() * 3_600_000.0;
    let nn = |k: &str| or_null(values.get(k).filter(|v| !v.is_null()));
    Some(json!({
        "provider": provider,
        "ts_utc": js::iso(hour as i64),
        "ghi_wm2": js::jnum(g),
        "dni_wm2": null,
        "dhi_wm2": null,
        "temperature_c": nn("temperature"),
        "wind_speed_ms": null,
        "cloud_cover_pct": nn("cloud"),
        "visibility_m": null,
        "humidity_pct": null,
    }))
}

/// `buildRealizedObservedRow(preset, raw, nowMs)`: gemessene Einstrahlung im laufenden 15-min-Slot.
pub fn build_realized_observed_row(preset: &str, raw: Option<&Value>, now_ms: f64) -> Option<Value> {
    let custom = preset == "custom";
    let ghi = raw.and_then(|r| r.get(if custom { "ghi" } else { "cur_sr" }));
    let temp = raw.and_then(|r| r.get(if custom { "temperature" } else { "cur_temp" }));
    let g = js::number(ghi);
    if ghi.is_none_or(Value::is_null) || !g.is_finite() || g < 0.0 {
        return None;
    }
    let slot = (now_ms / 900_000.0).floor() * 900_000.0;
    let t = js::number(temp);
    Some(json!({
        "source": "loxone_measured",
        "ts_utc": js::iso(slot as i64),
        "ghi_wm2": js::jnum(g),
        "temperature_c": if t.is_finite() { js::jnum(t) } else { Value::Null },
        "resolution_seconds": 900,
    }))
}

/// Ergebnis von `resolveMqttWeatherConfig(cfg)`.
#[derive(Debug, Clone, PartialEq)]
pub struct MqttWeatherConfig {
    pub enabled: bool,
    pub broker_url: Value,
    pub username: Option<Value>,
    pub password: Option<Value>,
    pub preset: Value,
    pub prefix: Value,
    pub ghi_topic: Value,
    pub temp_topic: Value,
    pub cloud_topic: Value,
    pub flush_interval_ms: f64,
}

impl MqttWeatherConfig {
    pub fn is_custom(&self) -> bool {
        self.preset.as_str() == Some("custom")
    }
    pub fn preset_str(&self) -> String {
        js::to_js_string(Some(&self.preset))
    }
    /// Node-Form (fehlende Felder als `undefined` weggelassen).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("enabled".into(), json!(self.enabled));
        m.insert("brokerUrl".into(), self.broker_url.clone());
        if let Some(u) = &self.username {
            m.insert("username".into(), u.clone());
        }
        if let Some(p) = &self.password {
            m.insert("password".into(), p.clone());
        }
        m.insert("preset".into(), self.preset.clone());
        m.insert("prefix".into(), self.prefix.clone());
        m.insert("custom".into(), json!({ "ghiTopic": self.ghi_topic, "tempTopic": self.temp_topic, "cloudTopic": self.cloud_topic }));
        m.insert("flushIntervalMs".into(), js::jnum(self.flush_interval_ms));
        Value::Object(m)
    }
}

/// `resolveMqttWeatherConfig(cfg)`.
pub fn resolve_mqtt_weather_config(cfg: &Value) -> MqttWeatherConfig {
    let w = cfg.pointer("/forecast/weather").filter(|v| js::truthy(Some(v)));
    let m = w.and_then(|w| w.get("mqtt")).filter(|v| js::truthy(Some(v)));
    let top = cfg.get("mqtt").filter(|v| js::truthy(Some(v)));
    let t = |o: Option<&Value>, k: &str| o.and_then(|o| o.get(k)).filter(|v| js::truthy(Some(v))).cloned();
    let fi = js::number(m.and_then(|m| m.get("flushIntervalMs")));
    MqttWeatherConfig {
        enabled: w.and_then(|w| w.get("provider")).and_then(Value::as_str) == Some("mqtt"),
        broker_url: t(m, "brokerUrl").or_else(|| t(top, "brokerUrl")).unwrap_or(Value::Null),
        username: t(m, "username").or_else(|| t(top, "username")),
        password: t(m, "password").or_else(|| t(top, "password")),
        preset: t(m, "preset").unwrap_or_else(|| json!("weather4lox")),
        prefix: t(m, "prefix").unwrap_or_else(|| json!(WEATHER4LOX_DEFAULT_PREFIX)),
        ghi_topic: t(m, "ghiTopic").unwrap_or_else(|| json!("")),
        temp_topic: t(m, "tempTopic").unwrap_or_else(|| json!("")),
        cloud_topic: t(m, "cloudTopic").unwrap_or_else(|| json!("")),
        flush_interval_ms: if fi > 0.0 { fi } else { DEFAULT_FLUSH_INTERVAL_MS },
    }
}

/// Abonnierte Topics (`subscriptionTopics`).
pub fn subscription_topics(c: &MqttWeatherConfig) -> Vec<String> {
    if c.is_custom() {
        return [&c.ghi_topic, &c.temp_topic, &c.cloud_topic]
            .into_iter()
            .filter(|v| js::truthy(Some(v)))
            .map(|v| js::to_js_string(Some(v)))
            .collect();
    }
    let prefix = if js::truthy(Some(&c.prefix)) { js::to_js_string(Some(&c.prefix)) } else { WEATHER4LOX_DEFAULT_PREFIX.into() };
    vec![format!("{}/#", prefix.trim_end_matches('/'))]
}

/// Ablage für MQTT-Wetter (Node `store.insertWeather`, `store.insertObservedWeatherBatch`).
#[async_trait]
pub trait WeatherSink: Send + Sync {
    async fn insert_weather(&self, row: &Value) -> Result<(), String>;
    /// `None`: die Ablage kann es nicht (Node: Methode fehlt).
    async fn insert_observed_weather_batch(&self, rows: &[Value]) -> Option<Result<(), String>>;
}

#[async_trait]
impl WeatherSink for crate::forecast_store::ForecastStore {
    async fn insert_weather(&self, row: &Value) -> Result<(), String> {
        crate::forecast_store::ForecastStore::insert_weather(self, row).await.map(|_| ()).map_err(|e| e.message)
    }
    async fn insert_observed_weather_batch(&self, rows: &[Value]) -> Option<Result<(), String>> {
        Some(crate::forecast_store::ForecastStore::insert_observed_weather_batch(self, rows).await.map(|_| ()).map_err(|e| e.message))
    }
}

pub struct MqttWeather {
    env: Env,
    store: Arc<dyn WeatherSink>,
    state: SharedState,
    bump: Bump,
    raw: Mutex<Map<String, Value>>,
    /// Empfangszeitpunkt je Schlüssel in `raw`.
    seen_at: Mutex<std::collections::HashMap<String, i64>>,
    /// Eigene Uhr für das Alter der Messwerte (monoton): die Uhr der Anlage wird hier nicht zusätzlich gelesen.
    age_base: std::time::Instant,
    age_shift_ms: std::sync::atomic::AtomicI64,
    /// Zuletzt erfolgreich abgelegte Prognosezeilen (unveränderte werden nicht erneut geschrieben).
    last_rows: Mutex<Option<String>>,
    snapshot: Mutex<Option<MqttWeatherConfig>>,
    writing: AtomicBool,
    tasks: Tasks,
}

impl MqttWeather {
    pub fn new(env: Env, store: Arc<dyn WeatherSink>, state: SharedState, bump: Bump) -> Arc<Self> {
        Arc::new(Self {
            env,
            store,
            state,
            bump,
            raw: Mutex::new(Map::new()),
            seen_at: Mutex::new(std::collections::HashMap::new()),
            last_rows: Mutex::new(None),
            age_base: std::time::Instant::now(),
            age_shift_ms: std::sync::atomic::AtomicI64::new(0),
            snapshot: Mutex::new(None),
            writing: AtomicBool::new(false),
            tasks: Tasks::default(),
        })
    }

    fn age_now(&self) -> i64 {
        self.age_base.elapsed().as_millis() as i64 + self.age_shift_ms.load(Ordering::SeqCst)
    }

    /// Nur für Tests: lässt die Messwerte „altern“, ohne zu warten.
    #[doc(hidden)]
    pub fn advance_age_clock(&self, ms: i64) {
        self.age_shift_ms.fetch_add(ms, Ordering::SeqCst);
    }

    fn cfg(&self) -> MqttWeatherConfig {
        let snap = self.snapshot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        snap.unwrap_or_else(|| resolve_mqtt_weather_config(&self.env.cfg()))
    }

    fn raw(&self) -> std::sync::MutexGuard<'_, Map<String, Value>> {
        self.raw.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `_raw()`: Kopie der gesammelten Werte.
    pub fn raw_snapshot(&self) -> Value {
        Value::Object(self.raw().clone())
    }

    /// `ingest(topic, payload)` → belegtes Feld (oder `None`; leerer/ungültiger Wert löscht das Feld).
    pub fn ingest(&self, topic: Option<&str>, payload: Option<&Value>) -> Option<String> {
        let c = self.cfg();
        let value = parse_numeric(payload);
        let key = if c.is_custom() {
            let is = |t: &Value| topic.is_some() && t.as_str() == topic;
            if is(&c.ghi_topic) {
                "ghi".to_string()
            } else if is(&c.temp_topic) {
                "temperature".to_string()
            } else if is(&c.cloud_topic) {
                "cloud".to_string()
            } else {
                return None;
            }
        } else {
            let k = topic_suffix(topic, &js::to_js_string(Some(&c.prefix)))?;
            if !weather4lox_key_used(&k) {
                return None;
            }
            k
        };
        match value {
            None => {
                self.raw().remove(&key);
                self.seen_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key);
                None
            }
            Some(v) => {
                self.raw().insert(key.clone(), js::jnum(v));
                self.seen_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key.clone(), self.age_now());
                Some(key)
            }
        }
    }

    /// `_flush()`: gesammelte Werte ablegen.
    pub async fn flush(&self) {
        if self.writing.load(Ordering::SeqCst) {
            return;
        }
        let c = self.cfg();
        if !c.enabled {
            return;
        }
        // Nur frisch empfangene Messwerte; Stundenprognosen `hfcN_*` tragen ihr Datum selbst.
        let raw = {
            let now = self.age_now();
            let seen = self.seen_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut m = self.raw().clone();
            m.retain(|k, _| k.starts_with("hfc") || seen.get(k).is_some_and(|t| now - t <= LIVE_MAX_AGE_MS));
            Value::Object(m)
        };
        let now_rows = self.env.now() as f64;
        let rows: Vec<Value> = if c.is_custom() {
            let vals = json!({ "ghi": or_null(raw.get("ghi")), "temperature": or_null(raw.get("temperature")), "cloud": or_null(raw.get("cloud")) });
            build_custom_nowcast_row(Some(&vals), now_rows, "mqtt").into_iter().collect()
        } else {
            build_weather4lox_rows(Some(&raw), "mqtt", MAX_FORECAST_SLOTS)
        };
        let observed = build_realized_observed_row(&c.preset_str(), Some(&raw), self.env.now() as f64);
        if rows.is_empty() && observed.is_none() {
            self.env.log("mqtt_weather_flush_skip", json!({ "reason": "no_complete_slots", "preset": c.preset }));
            return;
        }
        // Unveränderte Prognosezeilen nicht jede Minute neu schreiben (schont die SD-Karte).
        let rows_sig = Value::Array(rows.clone()).to_string();
        let unchanged = self.last_rows.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_deref() == Some(rows_sig.as_str());
        let rows: Vec<Value> = if unchanged { Vec::new() } else { rows };
        if rows.is_empty() && observed.is_none() {
            return;
        }
        if self.writing.swap(true, Ordering::SeqCst) {
            return;
        }
        let r: Result<(), String> = async {
            for row in &rows {
                self.store.insert_weather(row).await?;
            }
            if let Some(o) = &observed
                && let Some(Err(e)) = self.store.insert_observed_weather_batch(std::slice::from_ref(o)).await
            {
                self.env.log("mqtt_weather_observed_error", json!({ "error": e }));
            }
            Ok(())
        }
        .await;
        match r {
            Ok(()) => {
                if !rows.is_empty() {
                    *self.last_rows.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rows_sig);
                }
                let now = self.env.now();
                if let Some(w) = lock(&self.state).get_mut("weather").filter(|w| w.is_object()) {
                    w["lastFetchAt"] = json!(now);
                    w["error"] = Value::Null;
                }
                (self.bump)();
                self.env.log(
                    "mqtt_weather_flush_ok",
                    json!({ "rows": rows.len(), "observed": usize::from(observed.is_some()), "preset": c.preset }),
                );
            }
            Err(e) => {
                let changed = lock(&self.state).pointer("/weather/error") != Some(&json!(e));
                if let Some(w) = lock(&self.state).get_mut("weather").filter(|w| w.is_object()) {
                    w["error"] = json!(e);
                }
                // Den Fehler auch an die Status-API veröffentlichen.
                if changed {
                    (self.bump)();
                }
                self.env.log("mqtt_weather_flush_error", json!({ "error": e }));
            }
        }
        self.writing.store(false, Ordering::SeqCst);
    }

    /// `start()`: Broker verbinden (Wiederverbinden alle 5 s), Topics abonnieren, Takt fürs Ablegen.
    /// Der lokale Endpunkt kommt über [`dvhub_core::ports::MqttTunnelPort`] (`ctx.ports.mqtt_tunnel`):
    /// `mqtt://`/`tcp://` verbinden direkt, `mqtts:`/`ssl:`/`tls:`/`ws:`/`wss:` laufen über den dortigen
    /// Tunnel auf 127.0.0.1 (TLS/WebSocket macht der Anbieter via mqtt.js, A-P13-12); die Leer-Umsetzung meldet
    /// „kein MQTT-Tunnel“ als `mqtt_weather_start_error`. Die lokale [`parse_broker_url`] ist nur der TCP-Teil
    /// für den Vektoren-Abgleich (`broker_adresse`) und bewusst nicht Teil des Verbindungswegs.
    pub fn start(self: &Arc<Self>) {
        let c = resolve_mqtt_weather_config(&self.env.cfg());
        *self.snapshot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(c.clone());
        if !c.enabled {
            return;
        }
        if !js::truthy(Some(&c.broker_url)) {
            self.env.log("mqtt_weather_skip", json!({ "reason": "no_broker_url" }));
            return;
        }
        let topics = subscription_topics(&c);
        if topics.is_empty() {
            self.env.log("mqtt_weather_skip", json!({ "reason": "no_topics", "preset": c.preset }));
            return;
        }
        let url = js::to_js_string(Some(&c.broker_url));
        // `rejectUnauthorized`: Node leitet die Option nie an `mqtt.connect` weiter (`mqtt-weather.js:342-346`,
        // nur `reconnectPeriod`/`connectTimeout`/Zugangsdaten) → mqtt.js-Vorgabe `true`: das Zertifikat wird immer
        // geprüft, keine Konfiguration schaltet das ab.
        let reject = None;
        // URL-Zugangsdaten gehen vor (Node/mqtt.js); die des Hauptbrokers dürfen nie an einen anderen Broker gehen.
        let (username, password) = match url_credentials(&url) {
            Some((u, Some(p))) => (Some(json!(u)), Some(json!(p))),
            Some((u, None)) => (Some(json!(u)), c.password.clone()),
            None => (c.username.clone(), c.password.clone()),
        };
        let flush_interval_ms = c.flush_interval_ms as u64;
        let preset = c.preset.clone();
        let tunnel_port = (self.env.mqtt_tunnel)();
        let me = Arc::clone(self);
        // Der Port ist async: Endpunkt holen, Verbindung und Ablege-Takt laufen im eigenen Task; ein Fehler des
        // Ports (z. B. Leer-Umsetzung „kein MQTT-Tunnel“) wird als `mqtt_weather_start_error` gemeldet – ohne
        // Verbindung, ohne Panik.
        self.tasks.push(tokio::spawn(async move {
            let endpoint = match tunnel_port.open(&url, reject).await {
                Ok(ep) => ep,
                Err(e) => {
                    me.env.log("mqtt_weather_start_error", json!({ "error": redact_url_credentials(&e.to_string()) }));
                    return;
                }
            };
            // mqtt.js macht TLS/WebSocket selbst; `rumqttc` (ohne TLS-Feature) spricht dafür den vom Port
            // gelieferten Endpunkt (im Tunnel-Fall 127.0.0.1). Das Handle hält den Tunnel bis zum Schleifenende
            // lebendig (Drop beendet Lauscher und Verbindungen).
            let host = endpoint.host;
            let port = endpoint.port;
            let tunnel = endpoint.tunnel;
            let mut opts = rumqttc::MqttOptions::new(format!("dvhub-weather-{:08x}", rand_id()), host, port);
            // Vorgabe von rumqttc: 10 240 Byte; eine größere Nachricht trennt sonst die Verbindung (T3-1).
            opts.set_max_packet_size(1 << 20, 1 << 20);
            opts.set_keep_alive(std::time::Duration::from_secs(60));
            if let Some(u) = &username {
                let p = password.as_ref().map(|p| js::to_js_string(Some(p))).unwrap_or_default();
                opts.set_credentials(js::to_js_string(Some(u)), p);
            }
            let (client, mut ev) = rumqttc::AsyncClient::new(opts, 64);
            let n_topics = topics.len();
            let _keep = (client.clone(), tunnel);
            let me2 = Arc::clone(&me);
            me.tasks.push(spawn_every(flush_interval_ms, move || {
                let me = Arc::clone(&me2);
                async move { me.flush().await }
            }));
            loop {
                match ev.poll().await {
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::ConnAck(_))) => {
                        for t in &topics {
                            let _ = client.subscribe(t, rumqttc::QoS::AtMostOnce).await;
                        }
                        me.env.log("mqtt_weather_connected", json!({ "preset": preset, "topics": n_topics }));
                    }
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::Publish(p))) => {
                        let payload = Value::String(String::from_utf8_lossy(&p.payload).into_owned());
                        me.ingest(Some(&p.topic), Some(&payload));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        // Meldung des Tunnels (echter Weg) vor der eigenen (siehe `client_error_events`).
                        let fail = _keep.1.as_ref().and_then(|h| h.take_fail());
                        for details in client_error_events(fail, &e.to_string()) {
                            me.env.log("mqtt_weather_client_error", details);
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5000)).await;
                    }
                }
            }
        }));
    }

    /// `close()`: Takt und Verbindung beenden, gesammelte Werte vergessen.
    pub fn close(&self) {
        self.tasks.close();
        self.raw().clear();
        self.seen_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        *self.last_rows.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self.snapshot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Fehlermeldungen für ein gescheitertes `ev.poll()`: der einmalige [`dvhub_core::ports::MqttTunnelFail`] des
/// Tunnels (via [`dvhub_core::ports::MqttTunnelHandle::take_fail`]) geht der eigenen Text des Clients vor —
/// `twice` = mqtt.js `handleTLSerrors` meldet TLS-Fehler bei `rejectUnauthorized` zweimal vor `secureConnect`
/// (TCP-Fehler wie `connect ECONNREFUSED h:p` zählen mit); `text: None` = mqtt.js meldet nur `close`, dann gibt
/// es keine Fehlermeldung.
fn client_error_events(fail: Option<dvhub_core::ports::MqttTunnelFail>, own: &str) -> Vec<Value> {
    let Some(f) = fail else {
        return vec![json!({ "error": own })];
    };
    match f.text {
        None => Vec::new(),
        Some(text) => (0..usize::from(f.twice) + 1).map(|_| json!({ "error": text })).collect(),
    }
}

fn rand_id() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos())
}

/// Zugangsdaten aus der URL wie mqtt.js (`url.parse(...).auth` → `parseAuthOptions`): `user:pass` am letzten
/// Doppelpunkt geteilt (beide nicht leer), sonst der ganze Text als Benutzer. URL-Zugangsdaten gehen den Angaben aus
/// der Konfiguration vor (`opts = { ...parsedOptions, ...opts }` setzt `auth`, `parseAuthOptions` überschreibt dann
/// `username`/`password`). Prozent-Kodierung wird aufgelöst.
pub fn url_credentials(url: &str) -> Option<(String, Option<String>)> {
    let rest = url.split_once("://")?.1;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let at = authority.rfind('@')?;
    let auth = percent_decode(&authority[..at]);
    if auth.is_empty() {
        return None;
    }
    match auth.rfind(':') {
        Some(i) if i > 0 && i + 1 < auth.len() => Some((auth[..i].to_string(), Some(auth[i + 1..].to_string()))),
        _ => Some((auth, None)),
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Entfernt Zugangsdaten aus allen `scheme://USER:PASS@host`-Stellen eines Textes.
pub fn redact_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace()).unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***@");
                rest = &tail[at + 1..];
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// `mqtt://host[:port]` / `tcp://…` (Standard 1883) – nur der TCP-Weg. `mqtts:`/`ssl:`/`tls:`/`ws:`/`wss:` laufen
/// über [`dvhub_core::ports::MqttTunnelPort`], nicht über diese Hilfe.
pub fn parse_broker_url(url: &str) -> Option<(String, u16)> {
    let rest = url.strip_prefix("mqtt://").or_else(|| url.strip_prefix("tcp://"))?;
    let hostport = rest.split(['/', '?']).next()?;
    let hostport = hostport.rsplit('@').next()?;
    if hostport.is_empty() {
        return None;
    }
    if let Some(h) = hostport.strip_prefix('[') {
        let (h, r) = h.split_once(']')?;
        let port = r.strip_prefix(':').map_or(Some(1883), |p| p.parse().ok())?;
        return Some((h.to_string(), port));
    }
    match hostport.rsplit_once(':') {
        Some((h, p)) => Some((h.to_string(), p.parse().ok()?)),
        None => Some((hostport.to_string(), 1883)),
    }
}

#[cfg(test)]
mod tests {
    //! Unit-Abdeckung der reinen Helfer des Dienstes (`resolve_mqtt_weather_config`, `subscription_topics`,
    //! lokale `parse_broker_url`, `client_error_events`) – ohne Broker, ohne Laufzeit, alles synchrone Logik.
    //! Die End-to-End-Fälle (`mqtts://` gegen lokalen TLS-Broker) stehen in `tests/mqtt_wetter_tls.rs`.
    use super::*;

    #[test]
    fn resolve_defaults_wie_node() {
        let c = resolve_mqtt_weather_config(&json!({}));
        assert!(!c.enabled);
        assert_eq!(c.broker_url, Value::Null);
        assert_eq!(c.username, None);
        assert_eq!(c.password, None);
        assert!(!c.is_custom());
        assert_eq!(c.preset_str(), "weather4lox");
        assert_eq!(c.prefix, json!(WEATHER4LOX_DEFAULT_PREFIX));
        assert_eq!(c.flush_interval_ms, DEFAULT_FLUSH_INTERVAL_MS);
        assert_eq!(subscription_topics(&c), vec!["weather4lox/#".to_string()]);
    }

    #[test]
    fn resolve_nimmt_top_mqtt_zugangsdaten() {
        let c = resolve_mqtt_weather_config(&json!({
            "mqtt": { "brokerUrl": "mqtt://h", "username": "u", "password": "p" },
            "forecast": { "weather": { "provider": "mqtt" } }
        }));
        assert!(c.enabled);
        assert_eq!(c.broker_url, json!("mqtt://h"));
        assert_eq!(c.username, Some(json!("u")));
        assert_eq!(c.password, Some(json!("p")));
        // Ohne `provider: "mqtt"` bleibt der Dienst aus, auch wenn die `mqtt`-Konfig da ist.
        let aus = resolve_mqtt_weather_config(&json!({ "mqtt": { "brokerUrl": "mqtt://h" } }));
        assert!(!aus.enabled);
    }

    #[test]
    fn resolve_custom_preset_und_flush_takt() {
        let c = resolve_mqtt_weather_config(&json!({ "forecast": { "weather": { "provider": "mqtt", "mqtt": {
            "preset": "custom", "flushIntervalMs": 1500,
            "ghiTopic": "wx/ghi", "tempTopic": "", "cloudTopic": "wx/cloud"
        } } } }));
        assert!(c.is_custom());
        assert_eq!(c.flush_interval_ms, 1500.0);
        // 0 (und Negatives) zählt nicht wie gesetzt: Node-Vorgabe.
        let n = resolve_mqtt_weather_config(&json!({ "forecast": { "weather": { "provider": "mqtt", "mqtt": {
            "flushIntervalMs": 0
        } } } }));
        assert_eq!(n.flush_interval_ms, DEFAULT_FLUSH_INTERVAL_MS);
        // Custom abonniert nur die truthy Topics (`tempTopic` "" entfällt).
        assert_eq!(subscription_topics(&c), vec!["wx/ghi".to_string(), "wx/cloud".to_string()]);
    }

    #[test]
    fn subscription_topics_schneidet_schragstriche_ab() {
        let c = resolve_mqtt_weather_config(&json!({ "forecast": { "weather": { "provider": "mqtt", "mqtt": {
            "prefix": "a/b/"
        } } } }));
        assert_eq!(subscription_topics(&c), vec!["a/b/#".to_string()]);
        // Leerer Präfix ist untruthy → Auflösung setzt den Vorgabe-Präfix ein.
        let e = resolve_mqtt_weather_config(&json!({ "forecast": { "weather": { "provider": "mqtt", "mqtt": {
            "prefix": ""
        } } } }));
        assert_eq!(e.prefix, json!(WEATHER4LOX_DEFAULT_PREFIX));
        assert_eq!(subscription_topics(&e), vec!["weather4lox/#".to_string()]);
    }

    #[test]
    fn parse_broker_url_nur_der_tcp_weg() {
        assert_eq!(parse_broker_url("mqtt://192.168.0.5:1883"), Some(("192.168.0.5".into(), 1883)));
        assert_eq!(parse_broker_url("tcp://lox"), Some(("lox".into(), 1883)));
        assert_eq!(parse_broker_url("mqtt://user:pw@lox"), Some(("lox".into(), 1883)));
        assert_eq!(parse_broker_url("tcp://[::1]:1884/x"), Some(("::1".into(), 1884)));
        assert_eq!(parse_broker_url("mqtt://[::1]"), Some(("::1".into(), 1883)));
        // TLS/WebSocket laufen über den `dvhub-io`-Tunnel, nicht über diese Hilfe.
        assert_eq!(parse_broker_url("mqtts://lox:8883"), None);
        assert_eq!(parse_broker_url("wss://lox/mqtt"), None);
        assert_eq!(parse_broker_url("lox:1883"), None);
    }

    #[test]
    fn client_error_events_wie_node_handle_tls_errors() {
        let refused = dvhub_core::ports::MqttTunnelFail { text: Some("connect ECONNREFUSED 127.0.0.1:9".into()), twice: true };
        assert_eq!(client_error_events(Some(refused), "eigener text"), vec![json!({ "error": "connect ECONNREFUSED 127.0.0.1:9" }); 2]);
        let reset = dvhub_core::ports::MqttTunnelFail { text: Some("read ECONNRESET".into()), twice: false };
        assert_eq!(client_error_events(Some(reset), "eigener text"), vec![json!({ "error": "read ECONNRESET" })]);
        // `text: None`: mqtt.js meldet nur `close` → keine Fehlermeldung.
        let close = dvhub_core::ports::MqttTunnelFail { text: None, twice: false };
        assert!(client_error_events(Some(close), "eigener text").is_empty());
        // Ohne Tunnel (direktes `mqtt://`) zählt der Text des Clients.
        assert_eq!(client_error_events(None, "eigener text"), vec![json!({ "error": "eigener text" })]);
    }
}
