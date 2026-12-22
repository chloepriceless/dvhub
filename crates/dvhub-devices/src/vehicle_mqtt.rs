//! Fahrzeugdaten über frei wählbare MQTT-Topics (Node `services/mqtt/vehicle-mqtt.js` @84694cce). Nur lesend.
//!
//! Einstellungen `optimizer.evMqttSocTopic`, `evMqttSocField`, `evMqttPluggedTopic`, `evMqttPluggedField`,
//! `evMqttMaxAgeH` (Standard 24 h). Abonniert wird über den gemeinsamen MQTT-Hub (`ctx.ports.mqtt_hub`, `dvhub-read`).

use dvhub_config::js::{to_js_string, to_number, trim};
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub const VEHICLE_MQTT_DEFAULT_MAX_AGE_H: f64 = 24.0;

const PLUGGED_TRUE: [&str; 10] = ["true", "on", "1", "yes", "connected", "plugged", "plugged_in", "charging", "angesteckt", "verbunden"];
const PLUGGED_FALSE: [&str; 9] = ["false", "off", "0", "no", "disconnected", "unplugged", "not_connected", "abgezogen", "getrennt"];

/// JSON-Zahlen wie `JSON.parse` (Doubles).
fn parse_js_json(s: &str) -> Option<Value> {
    let mut v: Value = serde_json::from_str(s).ok()?;
    dvhub_config::js::normalize_numbers(&mut v);
    Some(v)
}

/// Node `extractMqttValue(raw, field)`; `None` = `null`.
pub fn extract_mqtt_value(raw: Option<&str>, field: &str) -> Value {
    let Some(raw) = raw else { return Value::Null };
    let s = trim(raw);
    if s.is_empty() {
        return Value::Null;
    }
    match parse_js_json(s) {
        Some(Value::Object(m)) => {
            if field.is_empty() {
                return Value::Null;
            }
            m.get(field).cloned().unwrap_or(Value::Null)
        }
        Some(Value::Array(a)) => {
            if field.is_empty() {
                return Value::Null;
            }
            dvhub_config::js::array_index(field).and_then(|i| a.get(i as usize).cloned()).unwrap_or(Value::Null)
        }
        Some(v) => v,
        None => Value::String(s.to_string()),
    }
}

/// Node `parseSocPct(value)`: 0…100, „73 %“ und „73,5“ zählen auch.
pub fn parse_soc_pct(value: &Value) -> Option<f64> {
    let n = match value {
        Value::Null | Value::Bool(_) => return None,
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        v => {
            let s = to_js_string(Some(v)).replacen('%', "", 1).replacen(',', ".", 1);
            dvhub_config::js::string_to_number(trim(&s))
        }
    };
    (n.is_finite() && (0.0..=100.0).contains(&n)).then_some(n)
}

/// Node `parsePlugged(value)`.
pub fn parse_plugged(value: &Value) -> Option<bool> {
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(*b),
        Value::Number(n) => Some(n.as_f64().unwrap_or(f64::NAN) != 0.0),
        v => {
            let t = trim(&to_js_string(Some(v))).to_lowercase();
            if PLUGGED_TRUE.contains(&t.as_str()) {
                Some(true)
            } else if PLUGGED_FALSE.contains(&t.as_str()) {
                Some(false)
            } else {
                None
            }
        }
    }
}

struct Settings {
    soc_topic: Option<String>,
    soc_field: String,
    plugged_topic: Option<String>,
    plugged_field: String,
    max_age_ms: f64,
}

fn settings(cfg: &Value) -> Settings {
    let opt = cfg.get("optimizer");
    let s = |k: &str| match opt.and_then(|o| o.get(k)) {
        Some(Value::String(v)) if !trim(v).is_empty() => Some(trim(v).to_string()),
        _ => None,
    };
    let max_h = to_number(opt.and_then(|o| o.get("evMqttMaxAgeH")));
    Settings {
        soc_topic: s("evMqttSocTopic"),
        soc_field: s("evMqttSocField").unwrap_or_default(),
        plugged_topic: s("evMqttPluggedTopic"),
        plugged_field: s("evMqttPluggedField").unwrap_or_default(),
        max_age_ms: if max_h > 0.0 { max_h } else { VEHICLE_MQTT_DEFAULT_MAX_AGE_H } * 3_600_000.0,
    }
}

type Last = Arc<Mutex<BTreeMap<String, (String, f64)>>>;

/// Node `createVehicleMqtt(hub, ctx)`.
pub struct VehicleMqtt {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    hub: Arc<dyn Fn() -> Arc<dyn MqttHubPort> + Send + Sync>,
    now: Arc<dyn Fn() -> f64 + Send + Sync>,
    last: Last,
    subscribed: Mutex<BTreeSet<String>>,
}

impl VehicleMqtt {
    pub fn new(
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        hub: Arc<dyn Fn() -> Arc<dyn MqttHubPort> + Send + Sync>,
        now: Arc<dyn Fn() -> f64 + Send + Sync>,
    ) -> Self {
        Self { cfg, hub, now, last: Arc::default(), subscribed: Mutex::default() }
    }

    fn ensure_subscribed(&self, topic: Option<&str>) {
        let Some(topic) = topic else { return };
        let mut subs = self.subscribed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if subs.contains(topic) {
            return;
        }
        let (last, now, t) = (Arc::clone(&self.last), Arc::clone(&self.now), topic.to_string());
        let h: MqttHandler = Arc::new(move |_wire: &str, payload: &[u8], _retain: bool| {
            let raw = String::from_utf8_lossy(payload).into_owned();
            last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(t.clone(), (raw, now()));
        });
        (self.hub)().subscribe(topic, h);
        subs.insert(topic.to_string());
    }

    /// Node `getState()`: `{configured, socPct, socAt, socStale, plugged, pluggedAt}`.
    pub fn state(&self) -> Value {
        let s = settings(&(self.cfg)());
        self.ensure_subscribed(s.soc_topic.as_deref());
        self.ensure_subscribed(s.plugged_topic.as_deref());
        let t = (self.now)();
        let last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let soc = s.soc_topic.as_ref().and_then(|k| last.get(k));
        let plug = s.plugged_topic.as_ref().and_then(|k| last.get(k));
        let soc_value = soc.and_then(|(raw, _)| parse_soc_pct(&extract_mqtt_value(Some(raw), &s.soc_field)));
        let soc_stale = soc.is_some_and(|(_, at)| t - at > s.max_age_ms);
        let plug_value = plug
            .filter(|(_, at)| t - at <= s.max_age_ms)
            .and_then(|(raw, _)| parse_plugged(&extract_mqtt_value(Some(raw), &s.plugged_field)));
        json!({
            "configured": s.soc_topic.is_some(),
            "socPct": if soc_stale { None } else { soc_value },
            "socAt": soc.map(|(_, at)| dvhub_config::js::num(*at)),
            "socStale": soc_stale,
            "plugged": plug_value,
            "pluggedAt": plug.map(|(_, at)| dvhub_config::js::num(*at)),
        })
    }

    /// Node `start()`: Topics schon beim Start abonnieren.
    pub fn start(&self) {
        let _ = self.state();
    }

    /// Node `close()`.
    pub fn close(&self) {
        self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
}
