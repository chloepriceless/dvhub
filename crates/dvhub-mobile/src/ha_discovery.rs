//! Home-Assistant-Discovery – `services/mqtt/ha-discovery.js` @84694cce.
//!
//! Veröffentlicht je Entität `<haPrefix>/<component>/dvhub_<id>/config` (retained) mit dem Konfig-JSON wie Node
//! (Schlüsselreihenfolge von `buildPayload`). Die Tabellen `ENTITIES`/`CONTROL_ENTITIES`/`DEVICE_BLOCK`/
//! `ORIGIN_BLOCK` stehen wortgleich aus Node in `data/ha-entities.json` (erzeugt von `tools/p17/vektoren-familie-mqtt.mjs`,
//! Grenzwerte `MAX_*` aus `server-utils.js` schon eingesetzt). Steuer-Entitäten zeigen auf `<prefix>/cmd/…`; was dort
//! ankommt, prüft [`crate::command_subscriber`].

use dvhub_config::js::{to_js_string, truthy};
use dvhub_core::ports::MqttHubPort;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

const TABLES_JSON: &str = include_str!("../data/ha-entities.json");

struct Tables {
    entities: Vec<Value>,
    control: Vec<Value>,
    device: Value,
    origin: Value,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let v: Value = serde_json::from_str(TABLES_JSON).unwrap_or(Value::Null);
        let arr = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        Tables { entities: arr("entities"), control: arr("controlEntities"), device: v["device"].clone(), origin: v["origin"].clone() }
    })
}

/// `safe` aus der Kennung: klein, Nicht-`[a-z0-9_]` → `_`, Ränder ohne `_`.
fn safe_id(id: &Value, fallback: &str) -> String {
    let s = to_js_string(Some(id)).to_lowercase();
    let mut out = String::new();
    let mut in_bad = false;
    for c in s.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
            in_bad = false;
        } else if !in_bad {
            out.push('_');
            in_bad = true;
        }
    }
    let t = out.trim_matches('_');
    if t.is_empty() { fallback.into() } else { t.into() }
}

fn name_or_id(d: &Value) -> String {
    to_js_string(if truthy(d.get("name")) { d.get("name") } else { d.get("id") })
}

/// `buildDeviceEntities(devices)`: schaltbare Geräte (`output` bool) als Schalter.
pub fn device_entities(devices: &[Value]) -> Vec<Value> {
    devices
        .iter()
        .filter(|d| d.get("output").is_some_and(Value::is_boolean))
        .map(|d| {
            let id = to_js_string(d.get("id"));
            json!({ "component": "switch", "id": format!("device_{}", safe_id(&d["id"], "unknown")), "name": format!("DVhub {}", name_or_id(d)),
                "suffix": format!("device/{id}/state"), "command_suffix": format!("cmd/device/{id}"),
                "payload_on": "ON", "payload_off": "OFF", "state_on": "ON", "state_off": "OFF", "icon": "mdi:toggle-switch-variant" })
        })
        .collect()
}

/// `buildScheduledDeviceEntities(scheduled)`: planbare `mqtt_expose`-Geräte, nur lesend.
pub fn scheduled_entities(scheduled: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for d in scheduled {
        if d.get("endpoint").and_then(|e| e.get("type")) != Some(&json!("mqtt_expose")) {
            continue;
        }
        let safe = safe_id(d.get("id").unwrap_or(&Value::Null), "x");
        let id = to_js_string(d.get("id"));
        let modulating = d.get("kind") == Some(&json!("modulating"));
        out.push(
            json!({ "component": "binary_sensor", "id": format!("sched_{safe}_desired"), "name": format!("DVhub {} (Plan)", name_or_id(d)),
            "suffix": format!("device/{id}/desired"), "payload_on": "ON", "payload_off": "OFF",
            "icon": if modulating { "mdi:radiator" } else { "mdi:calendar-clock" } }),
        );
        if modulating {
            out.push(json!({ "component": "sensor", "id": format!("sched_{safe}_desired_power"), "name": format!("DVhub {} Soll-Leistung", name_or_id(d)),
                "suffix": format!("device/{id}/desired_power_w"), "unit": "W", "device_class": "power", "state_class": "measurement", "icon": "mdi:flash" }));
        }
    }
    out
}

fn component(e: &Value) -> String {
    if truthy(e.get("component")) { to_js_string(e.get("component")) } else { "sensor".into() }
}

/// `buildPayload(entity, topicPrefix, swVersion)`.
pub fn build_payload(e: &Value, topic_prefix: &str, sw: Option<&str>) -> Value {
    let t = tables();
    let comp = component(e);
    let s = |k: &str| to_js_string(e.get(k));
    let mut p = Map::new();
    p.insert("name".into(), e.get("name").cloned().unwrap_or(Value::Null));
    p.insert("state_topic".into(), json!(format!("{topic_prefix}/{}", s("suffix"))));
    p.insert("unique_id".into(), json!(format!("dvhub_{}", s("id"))));
    p.insert("object_id".into(), json!(format!("dvhub_{}", s("id"))));
    p.insert("device".into(), t.device.clone());
    let mut origin = t.origin.clone();
    if let (Some(v), Some(o)) = (sw.filter(|v| !v.is_empty()), origin.as_object_mut()) {
        o.insert("sw_version".into(), json!(v));
    }
    p.insert("origin".into(), origin);
    let mut copy = |from: &str, to: &str| {
        if let Some(v) = e.get(from).filter(|v| truthy(Some(v))) {
            p.insert(to.into(), v.clone());
        }
    };
    copy("unit", "unit_of_measurement");
    copy("device_class", "device_class");
    copy("state_class", "state_class");
    copy("icon", "icon");
    copy("value_template", "value_template");
    copy("entity_category", "entity_category");
    if truthy(e.get("json_attributes_suffix")) {
        p.insert("json_attributes_topic".into(), json!(format!("{topic_prefix}/{}", s("json_attributes_suffix"))));
    }
    if comp == "binary_sensor" {
        for k in ["payload_on", "payload_off"] {
            if let Some(v) = e.get(k).filter(|v| truthy(Some(v))) {
                p.insert(k.into(), v.clone());
            }
        }
    }
    if truthy(e.get("command_suffix")) {
        p.insert("command_topic".into(), json!(format!("{topic_prefix}/{}", s("command_suffix"))));
    }
    if comp == "number" {
        for k in ["min", "max", "step"] {
            if let Some(v) = e.get(k).filter(|v| !v.is_null()) {
                p.insert(k.into(), v.clone());
            }
        }
        if let Some(v) = e.get("mode").filter(|v| truthy(Some(v))) {
            p.insert("mode".into(), v.clone());
        }
    }
    if comp == "switch" {
        p.insert("payload_on".into(), if truthy(e.get("payload_on")) { e["payload_on"].clone() } else { json!("ON") });
        p.insert("payload_off".into(), if truthy(e.get("payload_off")) { e["payload_off"].clone() } else { json!("OFF") });
        for k in ["state_on", "state_off"] {
            if let Some(v) = e.get(k).filter(|v| truthy(Some(v))) {
                p.insert(k.into(), v.clone());
            }
        }
    }
    if comp == "select"
        && let Some(o) = e.get("options").filter(|o| o.is_array())
    {
        p.insert("options".into(), o.clone());
    }
    Value::Object(p)
}

fn all(devices: &[Value], scheduled: &[Value]) -> Vec<Value> {
    let t = tables();
    let mut v = t.entities.clone();
    v.extend(t.control.iter().cloned());
    v.extend(device_entities(devices));
    v.extend(scheduled_entities(scheduled));
    v
}

/// `haDiscoveryEntityCount(devices, scheduled)`.
pub fn entity_count(devices: &[Value], scheduled: &[Value]) -> usize {
    all(devices, scheduled).len()
}

fn str_or(v: Option<&Value>, d: &str) -> String {
    if truthy(v) { to_js_string(v) } else { d.into() }
}

/// Die Nachrichten von `publishHaDiscoveryTopics` (leer, wenn aus): `(topic, payload)`, retained.
pub fn discovery_messages(cfg: &Value, sw: Option<&str>, devices: &[Value], scheduled: &[Value]) -> Vec<(String, String)> {
    let mqtt = cfg.get("mqtt").cloned().unwrap_or(Value::Null);
    let ha = mqtt.get("haDiscovery").cloned().unwrap_or(Value::Null);
    if !truthy(ha.get("enabled")) {
        return Vec::new();
    }
    let prefix = str_or(ha.get("prefix"), "homeassistant");
    let tp = str_or(mqtt.get("topicPrefix"), "dvhub");
    all(devices, scheduled)
        .iter()
        .map(|e| {
            let topic = format!("{prefix}/{}/dvhub_{}/config", component(e), to_js_string(e.get("id")));
            (topic, dvhub_config::js::stringify(Some(&build_payload(e, &tp, sw))))
        })
        .collect()
}

/// Die Topics von `clearHaDiscoveryTopics` (leere Nachricht, retained).
pub fn clear_topics(cfg: &Value, prefix_override: Option<&str>, devices: &[Value], scheduled: &[Value]) -> Vec<String> {
    let prefix = match prefix_override.filter(|p| !p.is_empty()) {
        Some(p) => p.to_string(),
        None => str_or(cfg.get("mqtt").and_then(|m| m.get("haDiscovery")).and_then(|h| h.get("prefix")), "homeassistant"),
    };
    all(devices, scheduled).iter().map(|e| format!("{prefix}/{}/dvhub_{}/config", component(e), to_js_string(e.get("id")))).collect()
}

/// `publishHaDiscoveryTopics(hub, getCfg, swVersion, devices, scheduled)` → Anzahl.
pub fn publish(hub: &dyn MqttHubPort, cfg: &Value, sw: Option<&str>, devices: &[Value], scheduled: &[Value]) -> usize {
    let msgs = discovery_messages(cfg, sw, devices, scheduled);
    for (t, p) in &msgs {
        hub.publish(t, p.clone().into_bytes(), 0, true);
    }
    msgs.len()
}

/// `clearHaDiscoveryTopics(hub, getCfg, prefixOverride, devices, scheduled)` → Anzahl.
pub fn clear(hub: &dyn MqttHubPort, cfg: &Value, prefix_override: Option<&str>, devices: &[Value], scheduled: &[Value]) -> usize {
    let topics = clear_topics(cfg, prefix_override, devices, scheduled);
    for t in &topics {
        hub.publish(t, Vec::new(), 0, true);
    }
    topics.len()
}
