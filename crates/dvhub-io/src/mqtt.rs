//! MQTT-Transport wie `transport-mqtt.js` @84694cce: Venus-Schema (`N/<portal>/…`, `R/…` nachfordern, Keepalive) und
//! DVhub-Schema (`<prefix>/input/…`, HTTP-Push in denselben Zwischenspeicher).
//!
//! * Zwischenspeicher ([`MqttCache`], rein, Uhren als Eingang): Frische T-0080 (monoton, A24), Summen der Phasen,
//!   Netz (`readGrid`), Netzspannung je Zähler-Instanz (`readGridVoltage`), Alarm-Pfade (`getAlarmValues`),
//!   retained Replays verworfen (T-MQTT-RETAIN).
//! * Verbindung ([`MqttTransport`], `rumqttc`): Abos beim Verbinden (auch nach jedem Neuverbinden – mqtt.js
//!   abonniert selbst neu), Keepalive `R/<portal>/keepalive`, Ereignisse `mqtt_connected`, `mqtt_connect_error`,
//!   `mqtt_error` (30 s entprellt), `mqtt_disconnected`, `mqtt_payload_unusable` (60 s je Topic), `mqtt_push_only`.
//! * Schreiben: nur über [`MqttWriter`] (für die Tor-Senke); im Lese-Modus vor dem Socket abgelehnt.
//!
//! TLS (`mqtts:`/`ssl:`/`tls:`) und WebSocket (`ws:`/`wss:`) über den lokalen Tunnel [`crate::mqtt_tunnel`]
//! (`rumqttc` ist ohne TLS/WebSocket gebaut); `rejectUnauthorized` wie Node nur bei `mqtts://` gesetzt, sonst
//! mqtt.js-Vorgabe (Prüfung an).

use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// --- JS-Hilfen --------------------------------------------------------------------------------------------------

fn js_ws(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// `String.prototype.trim`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_ws)
}

/// `Number(string)` (StringToNumber).
pub fn js_str_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let radix = |p: &str, r: u32| -> f64 {
        if p.is_empty() || !p.chars().all(|c| c.is_digit(r)) {
            return f64::NAN;
        }
        p.chars().fold(0.0, |acc, c| acc * f64::from(r) + f64::from(c.to_digit(r).unwrap_or(0)))
    };
    let lower = t.to_ascii_lowercase();
    if let Some(p) = lower.strip_prefix("0x") {
        return radix(p, 16);
    }
    if let Some(p) = lower.strip_prefix("0o") {
        return radix(p, 8);
    }
    if let Some(p) = lower.strip_prefix("0b") {
        return radix(p, 2);
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    // Dezimal-Literal: [+-]? (Ziffern [. Ziffern?] | . Ziffern) ([eE] [+-]? Ziffern)?
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i > int_start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let f = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        digits |= i > f;
    }
    if !digits {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let e = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == e {
            return f64::NAN;
        }
    }
    if i != b.len() {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `Number(v)` für JSON-Werte (`undefined` → NaN).
pub fn js_number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_str_to_number(s),
        Some(Value::Array(a)) => match a.as_slice() {
            [] => 0.0,
            [x] if !x.is_array() && !x.is_object() => js_number(Some(x)),
            _ => f64::NAN,
        },
        Some(Value::Object(_)) => f64::NAN,
    }
}

use dvhub_types::jsvalue::truthy;

/// `String(value)`: Zahlentext aus der gemeinsamen Quelle `dvhub_types::js::number_to_string`,
/// Felder wie `Array.prototype.join` (`null` → leer).
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => dvhub_types::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(a) => a.iter().map(|e| if e.is_null() { String::new() } else { js_string(e) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

// --- Zwischenspeicher-Eintrag -----------------------------------------------------------------------------------

/// Gecachter Wert: Wanduhr `ts` und monotone Empfangszeit `mono` (ms auf der Prozess-Monotonuhr, A24).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Entry {
    /// `None` = Lieferant meldet „unbekannt“ (`{"value": null}`).
    pub value: Option<f64>,
    pub ts: i64,
    pub mono: Option<f64>,
    /// Netzspannung: Größe ging von einer Zahl auf null (Venus meldet ungültig).
    pub invalidated: bool,
}

impl Entry {
    pub fn new(value: Option<f64>, ts: i64, mono: Option<f64>) -> Self {
        Self { value, ts, mono, invalidated: false }
    }
}

/// `mqttEntryAgeMs`: monoton, wenn der Eintrag eine Marke trägt und keine Wanduhr übergeben ist.
pub fn entry_age_ms(e: &Entry, now_ms: Option<i64>, mono_now: f64) -> f64 {
    if now_ms.is_none()
        && let Some(m) = e.mono
    {
        return mono_now - m;
    }
    now_ms.unwrap_or(0) as f64 - e.ts as f64
}

/// `mqttCacheEntryFresh`. `now_ms = None` = ohne übergebene Wanduhr (dann monoton, sonst `wall_now`).
pub fn entry_fresh(e: Option<&Entry>, max_age_ms: f64, now_ms: Option<i64>, wall_now: i64, mono_now: f64) -> bool {
    let Some(e) = e else { return false };
    if e.value.is_none() {
        return false;
    }
    if !max_age_ms.is_finite() || max_age_ms <= 0.0 {
        return true;
    }
    let age = if now_ms.is_none() && e.mono.is_some() {
        entry_age_ms(e, None, mono_now)
    } else {
        entry_age_ms(e, Some(now_ms.unwrap_or(wall_now)), mono_now)
    };
    age <= max_age_ms
}

/// `sumConsumptionEntries`: nie gesehene Phase zählt 0, gesehene aber alte macht die Summe ungültig; Empfangszeit =
/// die der ältesten Phase (monoton nur, wenn jede eine Marke hat).
pub fn sum_entries(entries: &[Option<&Entry>], max_age_ms: f64, now_ms: Option<i64>, wall_now: i64, mono_now: f64) -> Option<Entry> {
    let (mut sum, mut ts, mut mono, mut mono_all, mut any) = (0.0, 0i64, None::<f64>, true, false);
    for e in entries.iter().flatten() {
        if !entry_fresh(Some(e), max_age_ms, now_ms, wall_now, mono_now) {
            return None;
        }
        // `Number(entry.value) || 0`
        sum += e.value.filter(|x| !x.is_nan()).unwrap_or(0.0);
        ts = if ts == 0 { e.ts } else { ts.min(e.ts) };
        match e.mono {
            Some(m) => mono = Some(mono.map_or(m, |x: f64| x.min(m))),
            None => mono_all = false,
        }
        any = true;
    }
    any.then(|| Entry::new(Some(sum), ts, if mono_all { mono } else { None }))
}

/// Ergebnis von `parseMqttPayload`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Payload {
    /// `undefined`: nicht verwertbar (kein Wert erfinden).
    Unusable,
    /// `{"value": null}`: Lieferant meldet unbekannt.
    Null,
    Num(f64),
}

impl Payload {
    pub fn value(self) -> Option<Option<f64>> {
        match self {
            Payload::Unusable => None,
            Payload::Null => Some(None),
            Payload::Num(x) => Some(Some(x)),
        }
    }
}

/// `parseMqttPayload`: nackte Zahl, JSON-Zahl oder Venus `{"value": X}`.
pub fn parse_payload(payload: &[u8]) -> Payload {
    let text = String::from_utf8_lossy(payload);
    let text = js_trim(&text);
    if text.is_empty() {
        return Payload::Unusable;
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map_or(Payload::Unusable, Payload::Num),
        Ok(Value::Object(o)) => match o.get("value") {
            None => Payload::Unusable,
            Some(Value::Null) => Payload::Null,
            Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map_or(Payload::Unusable, Payload::Num),
            Some(Value::String(s)) if !js_trim(s).is_empty() => {
                let x = js_str_to_number(s);
                if x.is_finite() { Payload::Num(x) } else { Payload::Unusable }
            }
            Some(_) => Payload::Unusable,
        },
        Ok(_) => Payload::Unusable,
        Err(_) => {
            let x = js_str_to_number(text);
            if x.is_finite() { Payload::Num(x) } else { Payload::Unusable }
        }
    }
}

// --- Topic-Karten -----------------------------------------------------------------------------------------------

/// Schema der Lieferseite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schema {
    Venus,
    Dvhub,
}

/// Lese- und Schreib-Topics in Node-Reihenfolge (`Object.values` = Abo-Reihenfolge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicMaps {
    pub read: Vec<(&'static str, String)>,
    pub write: Vec<(&'static str, String)>,
}

impl TopicMaps {
    pub fn read_topic(&self, name: &str) -> Option<&str> {
        self.read.iter().find(|(k, _)| *k == name).map(|(_, t)| t.as_str())
    }
    pub fn write_topic(&self, name: &str) -> Option<&str> {
        self.write.iter().find(|(k, _)| *k == name).map(|(_, t)| t.as_str())
    }
}

/// `buildVenusTopicMaps(portalId)`.
pub fn venus_topic_maps(portal: &str) -> TopicMaps {
    let n = |p: &str| format!("N/{portal}/{p}");
    let w = |p: &str| format!("W/{portal}/{p}");
    TopicMaps {
        read: vec![
            ("meter_l1", n("system/0/Ac/Grid/L1/Power")),
            ("meter_l2", n("system/0/Ac/Grid/L2/Power")),
            ("meter_l3", n("system/0/Ac/Grid/L3/Power")),
            ("soc", n("system/0/Dc/Battery/Soc")),
            ("batteryPowerW", n("system/0/Dc/Battery/Power")),
            ("pvPowerW", n("system/0/Dc/Pv/Power")),
            ("acPvL1W", n("system/0/Ac/PvOnGrid/L1/Power")),
            ("acPvL2W", n("system/0/Ac/PvOnGrid/L2/Power")),
            ("acPvL3W", n("system/0/Ac/PvOnGrid/L3/Power")),
            ("selfConsumptionW_l1", n("system/0/Ac/Consumption/L1/Power")),
            ("selfConsumptionW_l2", n("system/0/Ac/Consumption/L2/Power")),
            ("selfConsumptionW_l3", n("system/0/Ac/Consumption/L3/Power")),
            ("gridSetpointW", n("settings/0/Settings/CGwacs/AcPowerSetPoint")),
            ("minSocPct", n("settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit")),
            ("activeSocLimitPct", n("settings/0/Settings/CGwacs/BatteryLife/SocLimit")),
            ("acInputLimitA", n("settings/0/Settings/CGwacs/AcInputLimit")),
            ("chargeCurrentA", n("settings/0/Settings/SystemSetup/MaxChargeCurrent")),
            ("maxDischargeW", n("settings/0/Settings/CGwacs/MaxDischargePower")),
            ("feedExcessDcPv", n("settings/0/Settings/CGwacs/OvervoltageFeedIn")),
            ("dontFeedExcessAcPv", n("settings/0/Settings/CGwacs/PreventFeedback")),
        ],
        write: vec![
            ("gridSetpointW", w("settings/0/Settings/CGwacs/AcPowerSetPoint")),
            ("chargeCurrentA", w("settings/0/Settings/SystemSetup/MaxChargeCurrent")),
            ("minSocPct", w("settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit")),
            ("maxDischargeW", w("settings/0/Settings/CGwacs/MaxDischargePower")),
            ("feedExcessDcPv", w("settings/0/Settings/CGwacs/OvervoltageFeedIn")),
            ("dontFeedExcessAcPv", w("settings/0/Settings/CGwacs/PreventFeedback")),
        ],
    }
}

/// Präfix des DVhub-Schemas: führende/folgende `/` weg, leer → `dvhub`.
pub fn dvhub_prefix(prefix: Option<&str>) -> String {
    let p = prefix.unwrap_or("").trim_start_matches('/').trim_end_matches('/');
    if p.is_empty() { "dvhub".into() } else { p.to_string() }
}

/// `buildDvhubTopicMaps(topicPrefix)`.
pub fn dvhub_topic_maps(prefix: Option<&str>) -> TopicMaps {
    let p = dvhub_prefix(prefix);
    let i = |x: &str| format!("{p}/input/{x}");
    let c = |x: &str| format!("{p}/control/{x}/set");
    TopicMaps {
        read: vec![
            ("meter_l1", i("grid/l1_w")),
            ("meter_l2", i("grid/l2_w")),
            ("meter_l3", i("grid/l3_w")),
            ("meter_total", i("grid/total_w")),
            ("soc", i("battery/soc_pct")),
            ("batteryPowerW", i("battery/power_w")),
            ("pvPowerW", i("pv/dc_w")),
            ("pvTotalInput", i("pv/total_w")),
            ("acPvL1W", i("pv/ac_l1_w")),
            ("acPvL2W", i("pv/ac_l2_w")),
            ("acPvL3W", i("pv/ac_l3_w")),
            ("selfConsumptionW_l1", i("consumption/l1_w")),
            ("selfConsumptionW_l2", i("consumption/l2_w")),
            ("selfConsumptionW_l3", i("consumption/l3_w")),
            ("selfConsumptionW_total", i("consumption/total_w")),
            ("gridSetpointW", i("control/grid_setpoint_w")),
            ("minSocPct", i("control/min_soc_pct")),
            ("chargeCurrentA", i("control/charge_current_a")),
            ("maxDischargeW", i("control/max_discharge_w")),
        ],
        write: vec![
            ("gridSetpointW", c("grid_setpoint_w")),
            ("chargeCurrentA", c("charge_current_a")),
            ("minSocPct", c("min_soc_pct")),
            ("maxDischargeW", c("max_discharge_w")),
        ],
    }
}

/// `DVHUB_INPUT_KEYS`: logischer Eingang (HTTP-Push) → Schlüssel der Lese-Topics.
pub const DVHUB_INPUT_KEYS: [(&str, &str); 11] = [
    ("grid_total", "meter_total"),
    ("grid_l1", "meter_l1"),
    ("grid_l2", "meter_l2"),
    ("grid_l3", "meter_l3"),
    ("pv_total", "pvTotalInput"),
    ("battery_power", "batteryPowerW"),
    ("battery_soc", "soc"),
    ("consumption_total", "selfConsumptionW_total"),
    ("consumption_l1", "selfConsumptionW_l1"),
    ("consumption_l2", "selfConsumptionW_l2"),
    ("consumption_l3", "selfConsumptionW_l3"),
];

/// Venus `{"value": X}`, DVhub-Schema nackte Zahl (`String(value)`).
pub fn encode_write(schema: Schema, value: &Value) -> String {
    match schema {
        Schema::Dvhub => js_string(value),
        Schema::Venus => json!({ "value": value }).to_string(),
    }
}

/// `sanitizeBrokerUrl`: nur Schema/Host/Port, nie Zugangsdaten.
pub fn sanitize_broker_url(raw: &str) -> String {
    match parse_broker_url(raw) {
        Some(u) => format!("{}//{}{}", u.protocol, u.hostname, u.port.map(|p| format!(":{p}")).unwrap_or_default()),
        None => {
            // `.replace(/\/\/[^/@]*@/, '//')`
            if let Some(i) = raw.find("//") {
                let rest = &raw[i + 2..];
                if let Some(at) = rest.find(['/', '@'])
                    && rest.as_bytes()[at] == b'@'
                {
                    return format!("{}//{}", &raw[..i], &rest[at + 1..]);
                }
            }
            raw.to_string()
        }
    }
}

/// Zerlegte Broker-Adresse (WHATWG-URL, vereinfacht).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerUrl {
    /// mit Doppelpunkt (`mqtt:`).
    pub protocol: String,
    pub hostname: String,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Pfad samt Abfrage ohne Fragment (`url.parse(...).path`; mqtt.js nutzt ihn nur für WebSocket), leer = keiner.
    pub path: String,
}

/// Broker-URL zerlegen; `None` = keine URL (Node `new URL` wirft).
pub fn parse_broker_url(raw: &str) -> Option<BrokerUrl> {
    let raw = js_trim(raw);
    let colon = raw.find(':')?;
    let scheme = &raw[..colon];
    let mut chars = scheme.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) || !chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let special = matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp");
    let rest = &raw[colon + 1..];
    let Some(auth) = rest.strip_prefix("//") else {
        return Some(BrokerUrl {
            protocol: format!("{scheme}:"),
            hostname: String::new(),
            port: None,
            username: None,
            password: None,
            path: String::new(),
        });
    };
    let end = auth.find(['/', '?', '#']).unwrap_or(auth.len());
    let authority = &auth[..end];
    let tail = &auth[end..];
    let tail = &tail[..tail.find('#').unwrap_or(tail.len())];
    let path = if tail.starts_with('?') { format!("/{tail}") } else { tail.to_string() };
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let close = h.find(']')?;
        let host = format!("[{}]", &h[..close]);
        let after = &h[close + 1..];
        (host, after.strip_prefix(':'))
    } else {
        match hostport.rfind(':') {
            Some(i) => (hostport[..i].to_string(), Some(&hostport[i + 1..])),
            None => (hostport.to_string(), None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(p) => Some(p.parse::<u16>().ok()?),
    };
    let default = match scheme.as_str() {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    };
    let port = port.filter(|p| Some(*p) != default);
    let hostname = if special { host.to_ascii_lowercase() } else { host };
    if special && hostname.is_empty() {
        return None;
    }
    let (username, password) = match userinfo {
        Some(u) => match u.split_once(':') {
            Some((a, b)) => (Some(a.to_string()), Some(b.to_string())),
            None => (Some(u.to_string()), None),
        },
        None => (None, None),
    };
    Some(BrokerUrl { protocol: format!("{scheme}:"), hostname, port, username, password, path })
}

// --- Konfiguration ----------------------------------------------------------------------------------------------

/// Wie der Transport an einen Broker kommt (`brokerMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerMode {
    Own,
    Hub,
    PushOnly,
}

impl BrokerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BrokerMode::Own => "own",
            BrokerMode::Hub => "hub",
            BrokerMode::PushOnly => "push-only",
        }
    }
}

/// Zugangsdaten des Integrations-Brokers (server.js `defaultBrokerAuth`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrokerAuth {
    pub username: Option<String>,
    pub password: Option<String>,
    pub reject_unauthorized: Option<bool>,
}

/// Wirksame Einstellungen von `createMqttTransport(victronConfig, options)`.
#[derive(Debug, Clone, PartialEq)]
pub struct TransportConfig {
    pub schema: Schema,
    pub portal_id: String,
    pub topic_prefix: Option<String>,
    pub broker: Option<String>,
    pub broker_mode: BrokerMode,
    pub broker_label: String,
    pub keepalive_ms: f64,
    pub qos: f64,
    pub stale_max_age_ms: f64,
    pub username: Option<String>,
    pub password: Option<String>,
    pub reject_unauthorized: Option<bool>,
}

impl TransportConfig {
    /// `victron` = Block `victron` der wirksamen Config; `default_broker` = Broker des Hubs (server.js).
    pub fn from_victron(victron: &Value, default_broker: Option<&str>, default_auth: Option<&BrokerAuth>) -> Self {
        let empty = Value::Object(Map::new());
        let m = victron.get("mqtt").filter(|v| truthy(Some(v))).unwrap_or(&empty);
        let schema = if m.get("schema").and_then(Value::as_str) == Some("dvhub") { Schema::Dvhub } else { Schema::Venus };
        let own = truthy(m.get("broker"));
        let default_broker = default_broker.filter(|b| !b.is_empty());
        let push_only = schema == Schema::Dvhub && !own && default_broker.is_none();
        let broker_mode = if own {
            BrokerMode::Own
        } else if push_only {
            BrokerMode::PushOnly
        } else if schema == Schema::Dvhub {
            BrokerMode::Hub
        } else {
            BrokerMode::Own
        };
        let broker = if push_only {
            None
        } else if own {
            m.get("broker").map(js_string)
        } else if schema == Schema::Dvhub {
            default_broker.map(str::to_string)
        } else {
            let host = victron.get("host").map_or_else(|| "undefined".to_string(), js_string);
            Some(format!("mqtt://{host}:1883"))
        };
        let broker_label = match &broker {
            None => "kein Broker (nur HTTP-Push)".to_string(),
            Some(b) => sanitize_broker_url(b),
        };
        let keepalive = js_number(m.get("keepaliveIntervalMs"));
        let keepalive_ms = if keepalive == 0.0 || keepalive.is_nan() { 30_000.0 } else { keepalive };
        let qos = js_number(m.get("qos"));
        let qos = if qos == 0.0 || qos.is_nan() { 0.0 } else { qos };
        let stale_max_age_ms = match m.get("staleMaxAgeMs") {
            None | Some(Value::Null) => (3.0 * keepalive_ms).max(90_000.0),
            v => js_number(v),
        };
        let auth = if broker_mode == BrokerMode::Hub { default_auth.cloned().unwrap_or_default() } else { BrokerAuth::default() };
        let pick =
            |k: &str, fallback: Option<String>| if truthy(m.get(k)) { m.get(k).map(js_string) } else { fallback.filter(|s| !s.is_empty()) };
        let username = pick("username", auth.username.clone());
        let password = pick("password", auth.password.clone());
        let reject_unauthorized = if broker.as_deref().is_some_and(|b| b.starts_with("mqtts://")) {
            Some(match m.get("rejectUnauthorized") {
                Some(Value::Bool(b)) => *b,
                _ => auth.reject_unauthorized == Some(true),
            })
        } else {
            None
        };
        Self {
            schema,
            portal_id: m.get("portalId").filter(|v| truthy(Some(v))).map(js_string).unwrap_or_default(),
            topic_prefix: m.get("topicPrefix").filter(|v| truthy(Some(v))).map(js_string),
            broker,
            broker_mode,
            broker_label,
            keepalive_ms,
            qos,
            stale_max_age_ms,
            username,
            password,
            reject_unauthorized,
        }
    }

    pub fn push_only(&self) -> bool {
        self.broker_mode == BrokerMode::PushOnly
    }

    pub fn topic_maps(&self) -> TopicMaps {
        match self.schema {
            Schema::Dvhub => dvhub_topic_maps(self.topic_prefix.as_deref()),
            Schema::Venus => venus_topic_maps(&self.portal_id),
        }
    }

    /// Abos beim Verbinden: Lese-Topics, im Venus-Schema mit Portal zusätzlich Alarme und Netzspannung (Wildcards).
    pub fn subscriptions(&self) -> Vec<String> {
        let mut t: Vec<String> = self.topic_maps().read.into_iter().map(|(_, t)| t).collect();
        if self.schema == Schema::Venus && !self.portal_id.is_empty() {
            let p = &self.portal_id;
            for s in [
                "vebus/+/Alarms/#",
                "vebus/+/VebusError",
                "battery/+/Alarms/#",
                "grid/+/Ac/L1/Voltage",
                "grid/+/Ac/L2/Voltage",
                "grid/+/Ac/L3/Voltage",
                "grid/+/Ac/Frequency",
            ] {
                t.push(format!("N/{p}/{s}"));
            }
        }
        t
    }
}

// --- Zwischenspeicher -------------------------------------------------------------------------------------------

/// Netzwerte für den Poller (Bezug positiv), `readGrid`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridReading {
    pub total: f64,
    pub l1: Option<f64>,
    pub l2: Option<f64>,
    pub l3: Option<f64>,
    pub ts: i64,
    pub mono_ts: Option<f64>,
}

/// Netzspannung eines Zählers (`readGridVoltage`).
#[derive(Debug, Clone, PartialEq)]
pub struct GridVoltageReading {
    pub l1: Option<f64>,
    pub l2: Option<f64>,
    pub l3: Option<f64>,
    pub frequency_hz: Option<f64>,
    pub ts: i64,
    pub phase_ts: [Option<i64>; 3],
    pub instance: Option<String>,
    pub invalidated: bool,
    pub mono_ts: Option<f64>,
}

/// Alarm-Rohwerte (`getAlarmValues`): Pfad → Wert (null = vom Gerät nicht unterstützt).
#[derive(Debug, Clone, PartialEq)]
pub struct AlarmValues {
    pub vebus: Map<String, Value>,
    pub battery: Map<String, Value>,
    pub ts: i64,
}

/// Ergebnis einer eingehenden Nachricht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageOutcome {
    Stored,
    /// Retained Replay – kein Frische-Beweis.
    Retained,
    /// Nicht verwertbare Nutzlast; `Some(sample)` = melden (60 s je Topic entprellt).
    Unusable(Option<String>),
}

#[derive(Debug, Clone, Default)]
struct GridAc {
    l1: Option<Entry>,
    l2: Option<Entry>,
    l3: Option<Entry>,
    frequency_hz: Option<Entry>,
}

impl GridAc {
    fn get(&self, k: usize) -> Option<&Entry> {
        [&self.l1, &self.l2, &self.l3, &self.frequency_hz][k].as_ref()
    }
    fn slot(&mut self, k: usize) -> &mut Option<Entry> {
        match k {
            0 => &mut self.l1,
            1 => &mut self.l2,
            2 => &mut self.l3,
            _ => &mut self.frequency_hz,
        }
    }
}

/// Zwischenspeicher des Transports. Uhren kommen als Eingang (`wall` ms, `mono` ms der Prozess-Monotonuhr).
#[derive(Debug, Clone)]
pub struct MqttCache {
    pub schema: Schema,
    pub maps: TopicMaps,
    pub stale_max_age_ms: f64,
    cache: HashMap<String, Entry>,
    alarm_vebus: Map<String, Value>,
    alarm_battery: Map<String, Value>,
    alarm_ts: i64,
    alarm_mono: Option<f64>,
    grid_ac: BTreeMap<String, GridAc>,
    bad_payload_at: HashMap<String, i64>,
    /// DVhub-Schema: letzter Eingang **per MQTT** (nicht HTTP-Push).
    pub last_mqtt_input_mono: Option<f64>,
}

/// Obergrenzen der dynamischen Caches (Befund P1 03-aktoren): Die Abos mit Wildcards (`vebus/+/Alarms/#`, …) nehmen jeden
/// Unterpfad an, den ein Teilnehmer des Brokers veröffentlicht. Echte Anlagen liegen weit darunter (einige Dutzend Topics,
/// wenige Alarmpfade je WR/Akku); neue Pfade über der Grenze werden verworfen, bekannte laufen weiter.
const MAX_TOPICS: usize = 4096;
const MAX_ALARM_PATHS: usize = 512;
const MAX_BAD_PAYLOAD_TOPICS: usize = 1024;
const MAX_GRID_AC: usize = 64;

const CONSUMPTION_KEYS: [&str; 3] = ["selfConsumptionW_l1", "selfConsumptionW_l2", "selfConsumptionW_l3"];
const GRID_KEYS: [&str; 3] = ["meter_l1", "meter_l2", "meter_l3"];

impl MqttCache {
    pub fn new(cfg: &TransportConfig) -> Self {
        Self {
            schema: cfg.schema,
            maps: cfg.topic_maps(),
            stale_max_age_ms: cfg.stale_max_age_ms,
            cache: HashMap::new(),
            alarm_vebus: Map::new(),
            alarm_battery: Map::new(),
            alarm_ts: 0,
            alarm_mono: None,
            grid_ac: BTreeMap::new(),
            bad_payload_at: HashMap::new(),
            last_mqtt_input_mono: None,
        }
    }

    pub fn raw(&self, topic: &str) -> Option<&Entry> {
        self.cache.get(topic)
    }

    /// `onMessage(topic, payload, packet)`.
    pub fn on_message(&mut self, topic: &str, payload: &[u8], retain: bool, wall: i64, mono: f64) -> MessageOutcome {
        if retain {
            return MessageOutcome::Retained;
        }
        let parsed = parse_payload(payload);
        let Some(v) = parsed.value() else {
            if self.schema == Schema::Dvhub {
                return MessageOutcome::Unusable(None);
            }
            // noteUnusablePayload: je Topic höchstens alle 60 s melden (Wanduhr wie Node).
            let last = self.bad_payload_at.get(topic).copied().unwrap_or(0);
            if wall - last < 60_000 {
                return MessageOutcome::Unusable(None);
            }
            if self.bad_payload_at.len() >= MAX_BAD_PAYLOAD_TOPICS && !self.bad_payload_at.contains_key(topic) {
                self.bad_payload_at.retain(|_, at| wall - *at < 60_000);
                if self.bad_payload_at.len() >= MAX_BAD_PAYLOAD_TOPICS {
                    return MessageOutcome::Unusable(None);
                }
            }
            self.bad_payload_at.insert(topic.to_string(), wall);
            let text = String::from_utf8_lossy(payload);
            let units: Vec<u16> = text.encode_utf16().take(60).collect();
            let sample = String::from_utf16_lossy(&units);
            return MessageOutcome::Unusable(Some(Value::String(sample).to_string()));
        };
        if self.cache.len() >= MAX_TOPICS && !self.cache.contains_key(topic) && !self.maps.read.iter().any(|(_, t)| t == topic) {
            return MessageOutcome::Unusable(None);
        }
        self.cache.insert(topic.to_string(), Entry::new(v, wall, Some(mono)));
        if self.schema == Schema::Dvhub {
            self.last_mqtt_input_mono = Some(mono);
            return MessageOutcome::Stored;
        }
        self.remember_alarm(topic, v, wall, mono);
        self.remember_grid_ac(topic, v, wall, mono);
        MessageOutcome::Stored
    }

    fn remember_alarm(&mut self, topic: &str, v: Option<f64>, wall: i64, mono: f64) {
        let parts: Vec<&str> = topic.split('/').collect();
        let service = parts.get(2).copied();
        if service != Some("vebus") && service != Some("battery") {
            return;
        }
        let path = parts.get(4..).map(|p| p.join("/")).unwrap_or_default();
        if path.is_empty() {
            return;
        }
        let value = v.map_or(Value::Null, |x| json!(x));
        let map = if service == Some("vebus") { &mut self.alarm_vebus } else { &mut self.alarm_battery };
        if map.len() >= MAX_ALARM_PATHS && !map.contains_key(&path) {
            return;
        }
        map.insert(path, value);
        self.alarm_ts = wall;
        self.alarm_mono = Some(mono);
    }

    fn remember_grid_ac(&mut self, topic: &str, v: Option<f64>, wall: i64, mono: f64) {
        let parts: Vec<&str> = topic.split('/').collect();
        let inst = parts.get(3).copied().unwrap_or("");
        if parts.first() != Some(&"N")
            || parts.get(2) != Some(&"grid")
            || inst.is_empty()
            || inst.len() > 6
            || !inst.bytes().all(|b| b.is_ascii_digit())
        {
            return;
        }
        let k = match parts.get(4..).map(|p| p.join("/")).as_deref() {
            Some("Ac/L1/Voltage") => 0,
            Some("Ac/L2/Voltage") => 1,
            Some("Ac/L3/Voltage") => 2,
            Some("Ac/Frequency") => 3,
            _ => return,
        };
        if self.grid_ac.len() >= MAX_GRID_AC && !self.grid_ac.contains_key(inst) {
            return;
        }
        let entry = self.grid_ac.entry(inst.to_string()).or_default();
        let prev = entry.get(k).copied();
        let invalidated = v.is_none() && prev.is_some_and(|p| p.invalidated || p.value.is_some_and(f64::is_finite));
        let mut e = Entry::new(v, wall, Some(mono));
        e.invalidated = v.is_none() && invalidated;
        *entry.slot(k) = Some(e);
    }

    fn fresh(&self, e: Option<&Entry>, wall: i64, mono: f64) -> bool {
        entry_fresh(e, self.stale_max_age_ms, None, wall, mono)
    }

    /// `freshEntry(key)`.
    pub fn fresh_entry(&self, key: &str, wall: i64, mono: f64) -> Option<Entry> {
        let topic = self.maps.read_topic(key)?;
        let e = self.cache.get(topic)?;
        self.fresh(Some(e), wall, mono).then_some(*e)
    }

    fn consumption_entry(&self, wall: i64, mono: f64) -> Option<Entry> {
        self.fresh_entry("selfConsumptionW_total", wall, mono).or_else(|| {
            let es: Vec<Option<&Entry>> =
                CONSUMPTION_KEYS.iter().map(|k| self.maps.read_topic(k).and_then(|t| self.cache.get(t))).collect();
            sum_entries(&es, self.stale_max_age_ms, None, wall, mono)
        })
    }

    fn pv_entry(&self, wall: i64, mono: f64) -> Option<Entry> {
        self.fresh_entry("pvPowerW", wall, mono).or_else(|| self.fresh_entry("pvTotalInput", wall, mono))
    }

    /// Frischer Eintrag eines logischen Punkts (Grundlage von `getCached`/`readPoint`); `Err` = kein Topic.
    #[allow(clippy::result_unit_err)] // Node: „Kein MQTT-Topic-Mapping“, der Text entsteht beim Aufrufer
    pub fn point_entry(&self, name: &str, wall: i64, mono: f64) -> Result<Option<Entry>, ()> {
        if name == "selfConsumptionW" {
            return Ok(self.consumption_entry(wall, mono));
        }
        if name == "pvPowerW" && self.schema == Schema::Dvhub {
            return Ok(self.pv_entry(wall, mono));
        }
        let Some(topic) = self.maps.read_topic(name) else { return Err(()) };
        let e = self.cache.get(topic);
        Ok(if self.fresh(e, wall, mono) { e.copied() } else { None })
    }

    /// `getCached(name)`.
    pub fn get_cached(&self, name: &str, wall: i64, mono: f64) -> Option<f64> {
        self.point_entry(name, wall, mono).ok().flatten().and_then(|e| e.value)
    }

    /// `readGrid()`.
    pub fn read_grid(&self, wall: i64, mono: f64) -> Option<GridReading> {
        if let Some(t) = self.fresh_entry("meter_total", wall, mono) {
            let ph: Vec<Option<f64>> = GRID_KEYS.iter().map(|k| self.fresh_entry(k, wall, mono).and_then(|e| e.value)).collect();
            return Some(GridReading { total: t.value.unwrap_or(0.0), l1: ph[0], l2: ph[1], l3: ph[2], ts: t.ts, mono_ts: t.mono });
        }
        let es: Vec<Option<&Entry>> = GRID_KEYS.iter().map(|k| self.maps.read_topic(k).and_then(|t| self.cache.get(t))).collect();
        let sum = sum_entries(&es, self.stale_max_age_ms, None, wall, mono)?;
        let v: Vec<f64> = es.iter().map(|e| e.and_then(|e| e.value).unwrap_or(0.0)).collect();
        Some(GridReading { total: sum.value.unwrap_or(0.0), l1: Some(v[0]), l2: Some(v[1]), l3: Some(v[2]), ts: sum.ts, mono_ts: sum.mono })
    }

    /// `getAlarmValues(maxAgeMs = staleMaxAgeMs)`.
    pub fn alarm_values(&self, max_age_ms: Option<f64>, wall: i64, mono: f64) -> Option<AlarmValues> {
        if self.alarm_ts == 0 {
            return None;
        }
        let max = max_age_ms.unwrap_or(self.stale_max_age_ms);
        let age = match self.alarm_mono {
            Some(m) => mono - m,
            None => (wall - self.alarm_ts) as f64,
        };
        if max > 0.0 && age > max {
            return None;
        }
        Some(AlarmValues { vebus: self.alarm_vebus.clone(), battery: self.alarm_battery.clone(), ts: self.alarm_ts })
    }

    /// `readGridVoltage()` (nur Venus).
    pub fn read_grid_voltage(&self, wall: i64, mono: f64) -> Option<GridVoltageReading> {
        if self.schema != Schema::Venus {
            return None;
        }
        let mut inst: Vec<&String> = self.grid_ac.keys().collect();
        inst.sort_by(|a, b| a.parse::<u64>().unwrap_or(0).cmp(&b.parse::<u64>().unwrap_or(0)).then_with(|| a.cmp(b)));
        let stale = self.stale_max_age_ms;
        let (mut inv_at, mut inv_mono) = (0i64, None::<f64>);
        for i in inst {
            let e = &self.grid_ac[i];
            let fresh = |k: usize| e.get(k).filter(|x| self.fresh(Some(x), wall, mono) && x.value.is_some_and(f64::is_finite)).copied();
            let phases = [fresh(0), fresh(1), fresh(2)];
            if phases.iter().all(Option::is_none) {
                let any_number = (0..3).any(|k| e.get(k).is_some_and(|x| x.value.is_some_and(f64::is_finite)));
                for k in 0..3 {
                    let Some(x) = e.get(k) else { continue };
                    if x.value.is_some() || (any_number && !x.invalidated) {
                        continue;
                    }
                    if stale.is_nan() || stale <= 0.0 || entry_age_ms(x, None, mono) <= stale {
                        if x.ts >= inv_at {
                            inv_mono = x.mono;
                        }
                        inv_at = inv_at.max(x.ts);
                    }
                }
                continue;
            }
            let f = fresh(3);
            let used: Vec<Entry> = phases.iter().chain(std::iter::once(&f)).flatten().copied().collect();
            let monos: Vec<Option<f64>> = used.iter().map(|u| u.mono).collect();
            let mono_ts = if monos.iter().all(Option::is_some) { monos.iter().flatten().copied().reduce(f64::min) } else { None };
            return Some(GridVoltageReading {
                l1: phases[0].and_then(|p| p.value),
                l2: phases[1].and_then(|p| p.value),
                l3: phases[2].and_then(|p| p.value),
                frequency_hz: f.and_then(|p| p.value),
                ts: used.iter().map(|u| u.ts).min().unwrap_or(0),
                phase_ts: [phases[0].map(|p| p.ts), phases[1].map(|p| p.ts), phases[2].map(|p| p.ts)],
                instance: Some(i.clone()),
                invalidated: false,
                mono_ts,
            });
        }
        (inv_at != 0).then_some(GridVoltageReading {
            l1: None,
            l2: None,
            l3: None,
            frequency_hz: None,
            ts: inv_at,
            phase_ts: [None; 3],
            instance: None,
            invalidated: true,
            mono_ts: inv_mono,
        })
    }

    /// `ingest(input, value, nowMs)` – HTTP-Push, nur DVhub-Schema. `now_ms` = übergebene Messzeit (Standard jetzt).
    pub fn ingest(&mut self, input: &str, value: &Value, now_ms: Option<i64>, wall: i64, mono: f64) -> bool {
        if self.schema != Schema::Dvhub {
            return false;
        }
        let Some((_, key)) = DVHUB_INPUT_KEYS.iter().find(|(i, _)| *i == input) else { return false };
        let Some(topic) = self.maps.read_topic(key).map(str::to_string) else { return false };
        let v = js_number(Some(value));
        if !v.is_finite() {
            return false;
        }
        let at = now_ms.unwrap_or(wall);
        let back = (wall - at).max(0) as f64;
        self.cache.insert(topic, Entry::new(Some(v), at, Some(mono - back)));
        true
    }

    /// `inputStatus(nowMs)`.
    pub fn input_status(&self, now_ms: Option<i64>, wall: i64, mono: f64) -> Option<Map<String, Value>> {
        if self.schema != Schema::Dvhub {
            return None;
        }
        let mut out = Map::new();
        for (input, key) in DVHUB_INPUT_KEYS {
            let topic = self.maps.read_topic(key).unwrap_or("");
            let e = self.cache.get(topic);
            let age = e.map(|e| {
                if now_ms.is_none() && e.mono.is_some() {
                    entry_age_ms(e, None, mono)
                } else {
                    entry_age_ms(e, Some(now_ms.unwrap_or(wall)), mono)
                }
            });
            out.insert(
                input.to_string(),
                json!({
                    "topic": topic,
                    "value": e.and_then(|e| e.value),
                    "ageMs": age,
                    "fresh": entry_fresh(e, self.stale_max_age_ms, now_ms, wall, mono),
                }),
            );
        }
        Some(out)
    }
}

// --- Verbindung -------------------------------------------------------------------------------------------------

/// Uhren des Transports: (Wanduhr ms, Monotonuhr). Intern zählt die Monotonuhr in ms ab dem Anlegen des Transports.
pub type TimeSource = Arc<dyn Fn() -> (i64, std::time::Instant) + Send + Sync>;
/// Ereignis-Rückruf (`onEvent(event, details, level)`).
pub type EventFn = Arc<dyn Fn(&str, Value, &str) + Send + Sync>;

/// Fehler des Transports.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MqttError {
    #[error("{0}")]
    Msg(String),
}

/// Standard-Uhren: Systemzeit und `Instant::now()`.
pub fn system_time_source() -> TimeSource {
    Arc::new(|| {
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        (wall, std::time::Instant::now())
    })
}

struct Inner {
    cfg: TransportConfig,
    cache: Mutex<MqttCache>,
    client: Mutex<Option<rumqttc::AsyncClient>>,
    task: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    connected: AtomicBool,
    session_active: AtomicBool,
    closing: AtomicBool,
    push_only_noted: AtomicBool,
    last_connect_error: Mutex<(String, i64)>,
    last_stale_reconnect_mono: Mutex<Option<f64>>,
    time: TimeSource,
    /// Nullpunkt der Monotonuhr (ms-Werte im Zwischenspeicher zählen ab hier).
    mono_base: std::time::Instant,
    on_event: Option<EventFn>,
    client_id: String,
    /// Wartezeit beim Nachfordern (Node 2000 ms; Tests kürzer).
    read_wait: Duration,
}

/// Der MQTT-Transport (`createMqttTransport`).
#[derive(Clone)]
pub struct MqttTransport {
    inner: Arc<Inner>,
}

const CONNECT_ERROR_DEDUP_MS: i64 = 30_000;

impl MqttTransport {
    pub fn new(cfg: TransportConfig, time: TimeSource, on_event: Option<EventFn>) -> Self {
        Self::with_read_wait(cfg, time, on_event, Duration::from_millis(2000))
    }

    /// Wie [`Self::new`], mit eigener Wartezeit beim Nachfordern (Tests).
    pub fn with_read_wait(cfg: TransportConfig, time: TimeSource, on_event: Option<EventFn>, read_wait: Duration) -> Self {
        let (wall0, mono0) = (time)();
        // Nullpunkt eine Stunde vor dem ersten Ablesen: ms-Werte bleiben positiv, auch für zurückdatierte HTTP-Pushes.
        let mono_base = mono0.checked_sub(Duration::from_secs(3600)).unwrap_or(mono0);
        let id = format!("dvhub_{:08x}", wall0 as u32 ^ std::process::id());
        Self {
            inner: Arc::new(Inner {
                cache: Mutex::new(MqttCache::new(&cfg)),
                cfg,
                client: Mutex::new(None),
                task: Mutex::new(vec![]),
                connected: AtomicBool::new(false),
                session_active: AtomicBool::new(false),
                closing: AtomicBool::new(false),
                push_only_noted: AtomicBool::new(false),
                last_connect_error: Mutex::new((String::new(), 0)),
                last_stale_reconnect_mono: Mutex::new(None),
                time,
                mono_base,
                on_event,
                client_id: id,
                read_wait,
            }),
        }
    }

    pub fn config(&self) -> &TransportConfig {
        &self.inner.cfg
    }
    pub fn connected(&self) -> bool {
        self.inner.connected.load(Ordering::SeqCst)
    }
    /// (Wanduhr ms, Monotonuhr ms ab Nullpunkt).
    pub fn now(&self) -> (i64, f64) {
        let (w, m) = (self.inner.time)();
        (w, self.mono_ms_of(m))
    }

    /// Instant → ms auf der Monotonuhr des Transports.
    pub fn mono_ms_of(&self, at: std::time::Instant) -> f64 {
        at.saturating_duration_since(self.inner.mono_base).as_secs_f64() * 1000.0
    }

    /// ms auf der Monotonuhr des Transports → Instant (Empfangsmarke für den Poller).
    pub fn instant_of(&self, ms: f64) -> std::time::Instant {
        self.inner.mono_base + Duration::from_secs_f64((ms.max(0.0)) / 1000.0)
    }

    /// Zugriff auf den Zwischenspeicher (Leser, Tests, HTTP-Push).
    pub fn with_cache<R>(&self, f: impl FnOnce(&mut MqttCache) -> R) -> Option<R> {
        self.inner.cache.lock().ok().map(|mut c| f(&mut c))
    }

    fn emit(&self, event: &str, details: Value, level: &str) {
        if let Some(f) = &self.inner.on_event {
            f(event, details, level);
        }
    }

    fn emit_connect_error(&self, message: &str, event: &str) {
        let (wall, _) = self.now();
        let key = format!("{event}|{message}");
        if let Ok(mut l) = self.inner.last_connect_error.lock() {
            if l.0 == key && wall - l.1 < CONNECT_ERROR_DEDUP_MS {
                return;
            }
            *l = (key, wall);
        }
        self.emit(event, json!({"broker": self.inner.cfg.broker_label, "error": message}), "error");
    }

    /// Nachricht vom Broker (auch für Tests ohne Netz).
    pub fn on_message(&self, topic: &str, payload: &[u8], retain: bool) -> MessageOutcome {
        let (wall, mono) = self.now();
        let out = self.with_cache(|c| c.on_message(topic, payload, retain, wall, mono)).unwrap_or(MessageOutcome::Retained);
        if let MessageOutcome::Unusable(Some(sample)) = &out {
            tracing::warn!(topic, sample = sample.as_str(), "MQTT-Nutzlast nicht verwertbar");
            self.emit("mqtt_payload_unusable", json!({"topic": topic, "sample": sample}), "warn");
        }
        out
    }

    /// Venus: `R/…` nachfordern (nur verbunden).
    fn request_read(&self, topic: &str) {
        if self.inner.cfg.schema != Schema::Venus {
            return;
        }
        let Some(rt) = topic.strip_prefix("N/").map(|r| format!("R/{r}")) else { return };
        self.publish_raw(rt, Vec::new());
    }

    fn publish_raw(&self, topic: String, payload: Vec<u8>) {
        if !self.connected() {
            return;
        }
        let Some(c) = self.inner.client.lock().ok().and_then(|g| g.clone()) else { return };
        // Nie in der Ereignisschleife warten: `try_publish` legt nur in den Sendekanal.
        let _ = c.try_publish(topic, rumqttc::QoS::AtMostOnce, false, payload);
    }

    /// `readPoint(name)` → (Wert, Wanduhr, Monotonuhr der Empfangszeit).
    pub async fn read_point(&self, name: &str) -> Result<(Option<f64>, i64, Option<f64>), MqttError> {
        let get = |s: &Self| {
            let (w, m) = s.now();
            s.with_cache(|c| c.point_entry(name, w, m)).unwrap_or(Ok(None))
        };
        let not_avail = || MqttError::Msg(format!("MQTT-Wert nicht verfügbar oder veraltet für: {name}"));
        let special = name == "selfConsumptionW" || (name == "pvPowerW" && self.inner.cfg.schema == Schema::Dvhub);
        let first = get(self).map_err(|_| MqttError::Msg(format!("Kein MQTT-Topic-Mapping für: {name}")))?;
        if let Some(e) = first {
            return Ok((e.value, e.ts, e.mono));
        }
        if special {
            if name == "selfConsumptionW" {
                let topics: Vec<String> = self
                    .with_cache(|c| CONSUMPTION_KEYS.iter().filter_map(|k| c.maps.read_topic(k).map(str::to_string)).collect())
                    .unwrap_or_default();
                for t in topics {
                    self.request_read(&t);
                }
            }
        } else if self.connected() {
            let (topic, was_stale, alive) = self
                .with_cache(|c| {
                    let (_, mono) = self.now();
                    let t = c.maps.read_topic(name).unwrap_or("").to_string();
                    let was = c.raw(&t).is_some();
                    let alive = c.schema == Schema::Dvhub && c.last_mqtt_input_mono.is_some_and(|m| mono - m <= c.stale_max_age_ms);
                    (t, was, alive)
                })
                .unwrap_or_default();
            self.request_read(&topic);
            if was_stale && !alive {
                let (_, m) = self.now();
                let due = self.inner.last_stale_reconnect_mono.lock().ok().is_some_and(|mut l| {
                    let due = l.is_none_or(|x| m - x > self.inner.cfg.stale_max_age_ms);
                    if due {
                        *l = Some(m);
                    }
                    due
                });
                if due {
                    self.reconnect();
                }
            }
        }
        tokio::time::sleep(self.inner.read_wait).await;
        match get(self) {
            Ok(Some(e)) => Ok((e.value, e.ts, e.mono)),
            _ => Err(not_avail()),
        }
    }

    /// `readPointSince(name, sinceTs, sinceMono)`: nur Werte nach dem Schreiben.
    pub async fn read_point_since(
        &self,
        name: &str,
        since_ts: i64,
        since_mono: Option<f64>,
    ) -> Result<(Option<f64>, i64, Option<f64>), MqttError> {
        let topic = self
            .with_cache(|c| c.maps.read_topic(name).map(str::to_string))
            .flatten()
            .ok_or_else(|| MqttError::Msg(format!("Kein MQTT-Topic-Mapping für: {name}")))?;
        let check = |s: &Self| {
            s.with_cache(|c| {
                let e = c.raw(&topic)?;
                e.value?;
                let ok = match (since_mono, e.mono) {
                    (Some(sm), Some(m)) if sm.is_finite() => m >= sm,
                    _ => e.ts >= since_ts,
                };
                ok.then_some((e.value, e.ts, e.mono))
            })
            .flatten()
        };
        if let Some(r) = check(self) {
            return Ok(r);
        }
        self.request_read(&topic);
        tokio::time::sleep(self.inner.read_wait).await;
        check(self).ok_or_else(|| MqttError::Msg(format!("Kein Nach-Write-Wert empfangen für: {name}")))
    }

    /// Schreibgriff für die Tor-Senke.
    pub fn writer(&self) -> MqttWriter {
        MqttWriter { t: self.clone() }
    }

    /// `init()`: verbinden, abonnieren, Keepalive starten. Ohne Broker (DVhub-Schema, nur HTTP-Push) sofort fertig.
    pub async fn init(&self) -> Result<(), MqttError> {
        let cfg = &self.inner.cfg;
        if cfg.push_only() {
            if !self.inner.push_only_noted.swap(true, Ordering::SeqCst) {
                self.emit("mqtt_push_only", json!({"broker": cfg.broker_label}), "info");
            }
            return Ok(());
        }
        self.destroy();
        self.inner.closing.store(false, Ordering::SeqCst);
        let broker = cfg.broker.clone().unwrap_or_default();
        let endpoint = match parse_broker_url(&broker) {
            Some(u) => crate::mqtt_tunnel::Endpoint::of(&u, cfg.reject_unauthorized),
            None => {
                let msg = format!("Ungültige Broker-Adresse: {}", cfg.broker_label);
                self.emit_connect_error(&msg, "mqtt_connect_error");
                return Err(MqttError::Msg(msg));
            }
        };
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        self.spawn_session(endpoint, Some(tx));
        let label = cfg.broker_label.clone();
        match tokio::time::timeout(Duration::from_millis(8000), rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => {
                self.destroy();
                Err(MqttError::Msg(e))
            }
            Ok(Err(_)) => Err(MqttError::Msg("MQTT-Sitzung beendet".into())),
            Err(_) => {
                self.emit_connect_error("timeout", "mqtt_connect_error");
                self.destroy();
                Err(MqttError::Msg(format!("MQTT connect timeout ({label})")))
            }
        }
    }

    fn spawn_session(&self, endpoint: crate::mqtt_tunnel::Endpoint, mut settle: Option<tokio::sync::oneshot::Sender<Result<(), String>>>) {
        let cfg = &self.inner.cfg;
        let (host, port) = (endpoint.host().to_string(), endpoint.port());
        // TLS/WebSocket: rumqttc spricht mit dem lokalen Tunnel, der den echten Weg öffnet.
        let tunnel = match &endpoint {
            crate::mqtt_tunnel::Endpoint::Tunnel(up) => match crate::mqtt_tunnel::Tunnel::start(up.clone()) {
                Ok(t) => Some(t),
                Err(e) => {
                    let msg = e.to_string();
                    self.emit_connect_error(&msg, "mqtt_connect_error");
                    if let Some(s) = settle.take() {
                        let _ = s.send(Err(msg));
                    }
                    return;
                }
            },
            crate::mqtt_tunnel::Endpoint::Tcp { .. } => None,
        };
        let (conn_host, conn_port) = tunnel.as_ref().map_or((host.clone(), port), |t| ("127.0.0.1".to_string(), t.port()));
        let mut opts = rumqttc::MqttOptions::new(self.inner.client_id.clone(), conn_host, conn_port);
        opts.set_max_packet_size(crate::mqtt_tunnel::MAX_PACKET, crate::mqtt_tunnel::MAX_PACKET);
        opts.set_clean_session(true);
        opts.set_keep_alive(Duration::from_secs(60));
        let broker = cfg.broker.as_deref().unwrap_or("");
        let (user, pass) = dvhub_types::mqtt_auth::credentials(broker, cfg.username.clone(), cfg.password.clone());
        if user.is_some() || pass.is_some() {
            opts.set_credentials(user.unwrap_or_default(), pass.unwrap_or_default());
        }
        let (client, mut ev) = rumqttc::AsyncClient::new(opts, 256);
        if let Ok(mut g) = self.inner.client.lock() {
            *g = Some(client.clone());
        }
        let qos = if self.inner.cfg.qos >= 1.0 { rumqttc::QoS::AtLeastOnce } else { rumqttc::QoS::AtMostOnce };
        let subs = cfg.subscriptions();
        let me = self.clone();
        let task = tokio::spawn(async move {
            let mut first_done = false;
            loop {
                match ev.poll().await {
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::ConnAck(ack))) => {
                        if ack.code != rumqttc::ConnectReturnCode::Success {
                            let msg = refused_text(ack.code);
                            me.emit_connect_error(&msg, "mqtt_connect_error");
                            if let Some(s) = settle.take() {
                                let _ = s.send(Err(msg));
                                return;
                            }
                            continue;
                        }
                        me.inner.connected.store(true, Ordering::SeqCst);
                        if first_done {
                            me.inner.session_active.store(true, Ordering::SeqCst);
                            if let Ok(mut l) = me.inner.last_connect_error.lock() {
                                *l = (String::new(), 0);
                            }
                            me.emit("mqtt_connected", json!({"broker": me.inner.cfg.broker_label}), "info");
                        }
                        // Abos (auch nach Neuverbinden – mqtt.js abonniert selbst neu); nie in der Schleife warten.
                        let filters: Vec<rumqttc::SubscribeFilter> =
                            subs.iter().map(|t| rumqttc::SubscribeFilter::new(t.clone(), qos)).collect();
                        let _ = client.try_subscribe_many(filters);
                    }
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::SubAck(ack))) => {
                        if first_done {
                            continue;
                        }
                        first_done = true;
                        if ack.return_codes.iter().any(|c| matches!(c, rumqttc::SubscribeReasonCode::Failure)) {
                            me.emit_connect_error("subscribe failed", "mqtt_connect_error");
                            if let Some(s) = settle.take() {
                                let _ = s.send(Err("subscribe failed".into()));
                            }
                            return;
                        }
                        me.inner.session_active.store(true, Ordering::SeqCst);
                        if let Ok(mut l) = me.inner.last_connect_error.lock() {
                            *l = (String::new(), 0);
                        }
                        me.emit("mqtt_connected", json!({"broker": me.inner.cfg.broker_label}), "info");
                        me.start_keepalive();
                        if let Some(s) = settle.take() {
                            let _ = s.send(Ok(()));
                        }
                    }
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::Publish(p))) => {
                        if let Some((topic, bytes)) = crate::mqtt_tunnel::oversize_report(&p.topic, &p.payload) {
                            tracing::warn!(topic, bytes, "MQTT-Nachricht zu groß, verworfen");
                            continue;
                        }
                        me.on_message(&p.topic, &p.payload, p.retain);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let was = me.inner.connected.swap(false, Ordering::SeqCst);
                        // Meldung des Tunnels (echter Weg) vor der eigenen; `plain` = mqtt.js meldet nur `close` (saubere
                        // Trennung, auch vor dem CONNACK).
                        let fail = tunnel.as_ref().and_then(crate::mqtt_tunnel::Tunnel::take_fail);
                        let (msg, plain) = match fail {
                            Some(f) => (f.text.clone().unwrap_or_default(), f.text.is_none()),
                            None => (node_like_error(&e, &host, port), is_plain_close(&e)),
                        };
                        let session = me.inner.session_active.load(Ordering::SeqCst);
                        if plain {
                            // Nur `close`: kein Fehlerereignis, Aufbau läuft weiter (init endet sonst nach 8 s).
                            if was && session && !me.inner.closing.load(Ordering::SeqCst) {
                                me.inner.session_active.store(false, Ordering::SeqCst);
                                me.emit("mqtt_disconnected", json!({"broker": me.inner.cfg.broker_label}), "warn");
                            }
                        } else if !first_done {
                            me.emit_connect_error(&msg, "mqtt_connect_error");
                            if let Some(s) = settle.take() {
                                let _ = s.send(Err(msg));
                                return;
                            }
                        } else if was && session && !me.inner.closing.load(Ordering::SeqCst) {
                            me.emit_connect_error(&msg, "mqtt_error");
                            me.inner.session_active.store(false, Ordering::SeqCst);
                            me.emit("mqtt_disconnected", json!({"broker": me.inner.cfg.broker_label}), "warn");
                        } else {
                            me.emit_connect_error(&msg, if session { "mqtt_error" } else { "mqtt_connect_error" });
                        }
                        // mqtt.js: reconnectPeriod 1000 ms.
                        tokio::time::sleep(Duration::from_millis(1000)).await;
                    }
                }
            }
        });
        if let Ok(mut t) = self.inner.task.lock() {
            t.push(task);
        }
    }

    fn start_keepalive(&self) {
        if self.inner.cfg.schema != Schema::Venus {
            return;
        }
        let me = self.clone();
        let topic = format!("R/{}/keepalive", self.inner.cfg.portal_id);
        let every = Duration::from_millis(self.inner.cfg.keepalive_ms.max(1.0) as u64);
        let task = tokio::spawn(async move {
            me.publish_raw(topic.clone(), Vec::new());
            let mut iv = tokio::time::interval(every);
            iv.tick().await;
            loop {
                iv.tick().await;
                me.publish_raw(topic.clone(), Vec::new());
            }
        });
        if let Ok(mut t) = self.inner.task.lock() {
            t.push(task);
        }
    }

    /// Neu verbinden (mqtt.js `client.reconnect()`): Sitzung neu aufbauen, Abos neu.
    pub fn reconnect(&self) {
        let broker = self.inner.cfg.broker.clone().unwrap_or_default();
        let Some(u) = parse_broker_url(&broker) else { return };
        self.stop_tasks();
        self.spawn_session(crate::mqtt_tunnel::Endpoint::of(&u, self.inner.cfg.reject_unauthorized), None);
    }

    fn stop_tasks(&self) {
        if let Ok(mut t) = self.inner.task.lock() {
            for h in t.drain(..) {
                h.abort();
            }
        }
        if let Some(c) = self.inner.client.lock().ok().and_then(|mut g| g.take()) {
            let _ = c.try_disconnect();
        }
        self.inner.connected.store(false, Ordering::SeqCst);
    }

    /// `destroy()`: ohne Trennungs-Ereignis schließen.
    pub fn destroy(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        self.inner.session_active.store(false, Ordering::SeqCst);
        self.stop_tasks();
    }
}

/// Fehlertext wie mqtt.js/libuv (`connect ECONNREFUSED h:p`, `Connection refused: Not authorized`).
pub fn node_like_error(e: &rumqttc::ConnectionError, host: &str, port: u16) -> String {
    match e {
        rumqttc::ConnectionError::Io(io) => crate::modbus::node_connect_error(io, host, port),
        rumqttc::ConnectionError::ConnectionRefused(code) => refused_text(*code),
        rumqttc::ConnectionError::MqttState(rumqttc::StateError::Io(io))
        | rumqttc::ConnectionError::MqttState(rumqttc::StateError::Deserialization(rumqttc::mqttbytes::Error::Io(io))) => stream_error(io),
        other => other.to_string(),
    }
}

/// Node-Text eines Socket-Fehlers nach dem Verbindungsaufbau (`read ECONNRESET`, `write EPIPE`).
fn stream_error(io: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match io.kind() {
        K::ConnectionReset => "read ECONNRESET".into(),
        K::BrokenPipe => "write EPIPE".into(),
        K::TimedOut => "read ETIMEDOUT".into(),
        _ => io.to_string(),
    }
}

/// mqtt.js-Text einer CONNACK-Ablehnung.
pub fn refused_text(code: rumqttc::ConnectReturnCode) -> String {
    use rumqttc::ConnectReturnCode as C;
    match code {
        C::RefusedProtocolVersion => "Connection refused: Unacceptable protocol version",
        C::BadClientId => "Connection refused: Identifier rejected",
        C::ServiceUnavailable => "Connection refused: Server unavailable",
        C::BadUserNamePassword => "Connection refused: Bad username or password",
        C::NotAuthorized => "Connection refused: Not authorized",
        C::Success => "Connection refused",
    }
    .into()
}

/// Saubere Trennung durch den Broker: mqtt.js meldet dafür nur `close`, kein `error`.
pub fn is_plain_close(e: &rumqttc::ConnectionError) -> bool {
    match e {
        rumqttc::ConnectionError::Io(io) => io.kind() == std::io::ErrorKind::UnexpectedEof,
        rumqttc::ConnectionError::MqttState(rumqttc::StateError::Io(io)) => io.kind() == std::io::ErrorKind::UnexpectedEof,
        _ => false,
    }
}

/// Schreibgriff (Tor-Senke): einzige MQTT-Schreibstelle zur Anlage; im Lese-Modus vor dem Socket abgelehnt.
#[derive(Clone)]
pub struct MqttWriter {
    t: MqttTransport,
}

impl MqttWriter {
    pub fn push_only(&self) -> bool {
        self.t.inner.cfg.push_only()
    }
    pub fn connected(&self) -> bool {
        self.t.connected()
    }
    pub fn schema(&self) -> Schema {
        self.t.inner.cfg.schema
    }
    pub fn qos(&self) -> u8 {
        if self.t.inner.cfg.qos >= 1.0 { 1 } else { 0 }
    }
    pub fn write_topic(&self, name: &str) -> Option<String> {
        self.t.inner.cfg.topic_maps().write_topic(name).map(str::to_string)
    }
    /// Zuletzt gelesener frischer Wert (Besitzprüfung der Senke).
    pub fn read_point(&self, name: &str) -> Option<f64> {
        let (w, m) = self.t.now();
        self.t.with_cache(|c| c.get_cached(name, w, m)).flatten()
    }
    /// Veröffentlichen. `Err(true, …)` = nachweislich nicht gesendet.
    pub fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8) -> Result<(), (bool, String)> {
        if crate::guard::is_read_only() {
            return Err((true, format!("Schreibzugriff im Lese-Modus abgelehnt (MQTT {topic})")));
        }
        if self.push_only() {
            return Ok(());
        }
        if !self.connected() {
            return Err((true, "MQTT nicht verbunden".into()));
        }
        let Some(c) = self.t.inner.client.lock().ok().and_then(|g| g.clone()) else { return Err((true, "MQTT nicht verbunden".into())) };
        if crate::mqtt_tunnel::publish_size(topic, payload.len(), qos) > crate::mqtt_tunnel::MAX_PACKET {
            return Err((true, format!("MQTT-Nachricht zu groß, nicht gesendet: {topic}")));
        }
        let q = if qos >= 1 { rumqttc::QoS::AtLeastOnce } else { rumqttc::QoS::AtMostOnce };
        c.try_publish(topic, q, false, payload).map_err(|e| (true, e.to_string()))
    }
}

#[cfg(test)]
mod grenzen_tests {
    use super::*;
    use serde_json::json;

    fn cache() -> MqttCache {
        let cfg = TransportConfig::from_victron(&json!({"host": "192.0.2.1", "mqtt": {"portalId": "abc"}}), None, None);
        MqttCache::new(&cfg)
    }

    /// Befund P1 03-aktoren: ein Teilnehmer, der laufend neue Unterpfade unter einem abonnierten Wildcard veröffentlicht,
    /// darf den Speicher nicht unbegrenzt wachsen lassen; bekannte Topics laufen weiter.
    #[test]
    fn wildcard_flut_waechst_nicht_unbegrenzt() {
        let mut c = cache();
        for i in 0..20_000 {
            c.on_message(&format!("N/abc/vebus/{i}/Alarms/x{i}"), b"{\"value\":1}", false, 1_000 + i64::from(i), 1.0);
            c.on_message(&format!("N/abc/battery/{i}/Alarms/y{i}"), b"{\"value\":1}", false, 1_000 + i64::from(i), 1.0);
            c.on_message(&format!("N/abc/grid/{i}/Ac/L1/Voltage"), b"{\"value\":230}", false, 1_000 + i64::from(i), 1.0);
            c.on_message(&format!("N/abc/other/{i}/x"), b"nope", false, 1_000_000 + i64::from(i), 1.0);
        }
        assert!(c.cache.len() <= MAX_TOPICS, "{}", c.cache.len());
        assert!(c.alarm_vebus.len() <= MAX_ALARM_PATHS && c.alarm_battery.len() <= MAX_ALARM_PATHS);
        assert!(c.grid_ac.len() <= MAX_GRID_AC, "{}", c.grid_ac.len());
        assert!(c.bad_payload_at.len() <= MAX_BAD_PAYLOAD_TOPICS, "{}", c.bad_payload_at.len());
        // Ein echtes, abonniertes Topic wird trotz voller Flut-Liste weiter angenommen.
        let (_, topic) = c.maps.read.first().cloned().expect("Lese-Topic");
        c.on_message(&topic, b"{\"value\":42}", false, 9_000_000, 2.0);
        assert!(c.raw(&topic).is_some());
    }
}
