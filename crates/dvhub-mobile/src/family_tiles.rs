//! MQTT-Kacheln der Familienansicht – `services/mqtt/family-tiles.js` @84694cce.
//!
//! Abonniert je eingeschalteter Kachel (`family.mqttTiles[]`) ihr Topic über den gemeinsamen Hub (`dvhub-read`,
//! `MqttHubPort`), merkt die letzte Nachricht und liefert `{id,label,topic,unit,value,lastSeen,online[,icon,color]}`.
//! Zahlenwerte gehen als Reihe `mqtt_tile_<id>` in die Telemetrie (Node `writeSamples`, hier `TelemetrySink`).
//! Liest nur – nichts wird geschrieben außer der eigenen Messreihe.

use dvhub_config::js::{to_js_string, truthy};
use dvhub_core::ports::{MqttHandler, MqttHubPort, TelemetrySink};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// `OFFLINE_THRESHOLD_MS`.
pub const OFFLINE_THRESHOLD_MS: i64 = 5 * 60 * 1000;

/// `getTileConfigs()`.
pub fn tile_configs(cfg: &Value) -> Vec<Value> {
    let Some(a) = cfg.get("family").and_then(|f| f.get("mqttTiles")).and_then(Value::as_array) else { return Vec::new() };
    a.iter()
        .filter(|t| {
            truthy(Some(t))
                && t.get("topic").and_then(Value::as_str).is_some_and(|s| !dvhub_config::js::trim(s).is_empty())
                && t.get("enabled") != Some(&Value::Bool(false))
        })
        .cloned()
        .collect()
}

/// `extractValue(raw, field)`: JSON-Objekt → Feld, JSON-Grundwert → Wert, sonst Zahl oder Text.
pub fn extract_value(raw: &str, field: Option<&Value>) -> Value {
    let s = dvhub_config::js::trim(raw);
    if s.is_empty() {
        return Value::Null;
    }
    match dvhub_config::load::parse_json_text(s) {
        Ok(Value::Object(m)) => match field.filter(|f| truthy(Some(f))) {
            Some(f) => m.get(&to_js_string(Some(f))).cloned().unwrap_or(Value::Null),
            None => Value::Null,
        },
        Ok(a @ Value::Array(_)) => match field.filter(|f| truthy(Some(f))) {
            Some(f) => dvhub_config::js::prop(Some(&a), &to_js_string(Some(f))).cloned().unwrap_or(Value::Null),
            None => Value::Null,
        },
        Ok(v) => v,
        Err(_) => {
            let n = dvhub_config::js::string_to_number(s);
            if n.is_finite() { dvhub_config::js::num(n) } else { json!(s) }
        }
    }
}

struct Last {
    raw: String,
    last_seen: i64,
}

/// Liefert bei jeder Nachricht den JETZT eingesetzten Telemetrie-Port (Node liest `ctx.telemetryStore` je Nachricht; ein
/// beim Abonnieren kopierter Port bliebe sonst der leere aus der Startphase, V-DB P2).
pub type SinkGetter = Arc<dyn Fn() -> Arc<dyn TelemetrySink> + Send + Sync>;

/// Der Kachel-Dienst.
pub struct FamilyTiles {
    last: Mutex<HashMap<String, Last>>,
    subscribed: Mutex<HashSet<String>>,
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl FamilyTiles {
    pub fn new(cfg: Arc<dyn Fn() -> Value + Send + Sync>, now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Arc<Self> {
        Arc::new(Self { last: Mutex::default(), subscribed: Mutex::default(), cfg, now })
    }

    /// `subscribeAll()`: jedes neue Topic einmal abonnieren (der Hub liefert `0`, wenn er fehlt → später erneut).
    pub fn subscribe_all(self: &Arc<Self>, hub: &Arc<dyn MqttHubPort>, sink: Option<SinkGetter>) {
        for tile in tile_configs(&(self.cfg)()) {
            let pattern = tile["topic"].as_str().unwrap_or_default().to_string();
            if self.subscribed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&pattern) {
                continue;
            }
            let me = Arc::downgrade(self);
            let pat = pattern.clone();
            let sink = sink.clone();
            let h: MqttHandler = Arc::new(move |_topic: &str, payload: &[u8], _retain: bool| {
                if let Some(me) = me.upgrade() {
                    let s = sink.as_ref().map(|g| g());
                    me.on_message(&pat, payload, s.as_deref());
                }
            });
            if hub.subscribe(&pattern, h) != 0 {
                self.subscribed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(pattern);
            }
        }
    }

    /// Eine Nachricht auf dem Topic `pattern` (Node: Rückruf in `subscribeAll`).
    pub fn on_message(&self, pattern: &str, payload: &[u8], sink: Option<&dyn TelemetrySink>) {
        let raw = String::from_utf8_lossy(payload).to_string();
        let now = (self.now)();
        self.last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(pattern.into(), Last { raw: raw.clone(), last_seen: now });
        let Some(tile) = tile_configs(&(self.cfg)()).into_iter().find(|t| t.get("topic").and_then(Value::as_str) == Some(pattern)) else {
            return;
        };
        let v = extract_value(&raw, tile.get("field"));
        let Some(x) = v.as_f64().filter(|x| x.is_finite()) else { return };
        let Some(sink) = sink else { return };
        let unit = tile.get("unit").filter(|u| truthy(Some(u))).map(|u| to_js_string(Some(u)));
        // Mit in das nächste Paket der Live-Werte (Node `ctx.enqueueTelemetry`), nicht als eigener Schnappschuss: ein
        // Schnappschuss ersetzt den wartenden Poller-Schnappschuss und ließe dessen Werte aus der Energierechnung fallen.
        sink.enqueue_rows(vec![json!({
            "seriesKey": format!("mqtt_tile_{}", to_js_string(tile.get("id"))),
            "scope": "live",
            "source": "mqtt",
            "quality": "raw",
            "ts": dvhub_types::jsdate::iso(now),
            "resolutionSeconds": 1,
            "value": dvhub_config::js::num(x),
            "valueText": Value::Null,
            "unit": unit,
            "meta": {"topic": tile.get("topic").cloned().unwrap_or(Value::Null)},
        })]);
    }

    /// `getTiles()` (abonniert vorher Neues, wenn ein Hub da ist).
    pub fn tiles(&self) -> Vec<Value> {
        let now = (self.now)();
        let last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        tile_configs(&(self.cfg)())
            .into_iter()
            .map(|t| {
                let topic = t["topic"].clone();
                let l = topic.as_str().and_then(|s| last.get(s));
                let or_topic = |k: &str| if truthy(t.get(k)) { t[k].clone() } else { topic.clone() };
                let mut o = serde_json::Map::new();
                o.insert("id".into(), or_topic("id"));
                o.insert("label".into(), or_topic("label"));
                o.insert("topic".into(), topic.clone());
                o.insert("unit".into(), t.get("unit").filter(|u| u.is_string()).cloned().unwrap_or(json!("")));
                o.insert("value".into(), l.map_or(Value::Null, |l| extract_value(&l.raw, t.get("field"))));
                o.insert("lastSeen".into(), l.map_or(Value::Null, |l| json!(l.last_seen)));
                o.insert("online".into(), json!(l.is_some_and(|l| now - l.last_seen < OFFLINE_THRESHOLD_MS)));
                for k in ["icon", "color"] {
                    if let Some(s) = t.get(k).and_then(Value::as_str).filter(|s| !dvhub_config::js::trim(s).is_empty()) {
                        o.insert(k.into(), json!(s));
                    }
                }
                Value::Object(o)
            })
            .collect()
    }

    /// `close()`.
    pub fn close(&self) {
        self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
}

/// Getter für den jeweils aktuellen Telemetrie-Port eines [`dvhub_core::Ctx`].
pub fn sink_getter(ctx: &dvhub_core::Ctx) -> SinkGetter {
    let c = ctx.clone();
    Arc::new(move || c.ports.telemetry_sink.get())
}
