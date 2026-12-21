//! Integrationen für die Handy-App – `services/mobile-link/integrations-view.js` @84694cce.
//!
//! `/api/integrations/status` zeigt der Weboberfläche auch Adressen im Heimnetz, Benutzernamen und Kennungen. Diese
//! Sicht baut die Antwort per Positivliste NEU auf: nur benannte Felder, nur als Wahrheitswert, Zahl oder kurzer Text
//! ohne Adresse.

use serde_json::{Map, Value, json};
use std::sync::OnceLock;

fn address_like(s: &str) -> bool {
    static RE: OnceLock<regex_lite::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex_lite::Regex::new(
            r"(?i)://|@|\b\d{1,3}(\.\d{1,3}){3}\b|\[[0-9a-f:]+\]|\b[0-9a-f]{1,4}(:[0-9a-f]{0,4}){3,}\b|\.(local|lan|home|fritz\.box|internal)\b",
        )
        .expect("regex")
    })
    .is_match(s)
}

/// `safeText(v, max)`.
pub fn safe_text(v: Option<&Value>, max: usize) -> Value {
    match v {
        Some(Value::Number(n)) => {
            n.as_f64().filter(|x| x.is_finite()).map_or(Value::Null, |x| json!(dvhub_config::js::number_to_string(x)))
        }
        Some(Value::String(s)) => {
            let t = dvhub_config::js::trim(s);
            if t.is_empty() || dvhub_config::js::utf16_len(t) > max || address_like(t) { Value::Null } else { json!(t) }
        }
        _ => Value::Null,
    }
}

fn b(v: Option<&Value>) -> Value {
    Value::Bool(v == Some(&Value::Bool(true)))
}

fn num(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => Value::Number(n.clone()),
        _ => Value::Null,
    }
}

fn num0(v: Option<&Value>) -> Value {
    match num(v) {
        Value::Null => json!(0),
        x => x,
    }
}

fn when(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => Value::Number(n.clone()),
        Some(Value::String(s)) if dvhub_config::js::utf16_len(s) <= 40 && crate::jsdate::parse(s).is_some() => json!(s),
        _ => Value::Null,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    dvhub_config::js::truthy(v)
}

fn obj(v: Option<&Value>) -> &Map<String, Value> {
    static EMPTY: OnceLock<Map<String, Value>> = OnceLock::new();
    v.and_then(Value::as_object).unwrap_or_else(|| EMPTY.get_or_init(Map::new))
}

fn opt_bool(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Bool(x)) => json!(x),
        _ => Value::Null,
    }
}

/// `mobileIntegrationsView(status)`.
pub fn mobile_integrations_view(status: &Value) -> Value {
    let s = obj(Some(status));
    let g = |k: &str| obj(s.get(k));
    let (mqtt, tesla, evcc, p14a, eebus, fp, pv) =
        (g("mqtt"), g("tesla"), g("evcc"), g("p14a"), g("eebus"), g("forecast-providers"), g("pvstrings"));
    let charger = evcc.get("charger").filter(|c| !c.is_null() && (c.is_object() || c.is_array()));
    let (victron, mid, dveos, luox, devices, notif, vrm, sched) =
        (g("victron"), g("mid"), g("dveos"), g("luox"), g("devices"), g("notifications"), g("vrm"), g("schedulable"));
    let providers: Vec<Value> = notif
        .get("providers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|p| json!({ "name": safe_text(p.get("name"), 30), "enabled": b(p.get("enabled")) }))
                .filter(|p| truthy(p.get("name")))
                .take(12)
                .collect()
        })
        .unwrap_or_default();
    let solcast = obj(fp.get("solcast"));
    let pvnode = obj(fp.get("pvnode"));
    json!({
        "ok": true,
        "timestamp": num(s.get("timestamp")),
        "mqtt": {
            "enabled": b(mqtt.get("enabled")), "connected": b(mqtt.get("connected")), "embedded": b(mqtt.get("embedded")),
            "topicCount": num0(mqtt.get("topicCount")), "passwordSet": b(obj(mqtt.get("config")).get("passwordSet")),
            "haDiscovery": b(g("homeAssistant").get("haDiscovery")),
        },
        "tesla": {
            "enabled": b(tesla.get("enabled")), "name": safe_text(obj(tesla.get("config")).get("name"), 40),
            "hasState": truthy(tesla.get("state")), "lastUpdate": when(tesla.get("lastUpdate")),
        },
        "victron": { "configured": truthy(victron.get("host")), "modelId": safe_text(victron.get("modelId"), 60), "firmware": safe_text(victron.get("firmware"), 60) },
        "mid": { "configured": b(mid.get("configured")), "firmware": safe_text(mid.get("firmware"), 60) },
        "dveos": { "enabled": b(dveos.get("enabled")), "active": b(dveos.get("active")), "primarySource": safe_text(dveos.get("primarySource"), 20) },
        "luox": { "configured": truthy(luox.get("identifier")), "firmware": safe_text(luox.get("firmware"), 60) },
        "loxone": { "configured": b(g("loxone").get("configured")) },
        "devices": { "total": num0(devices.get("total")), "online": num0(devices.get("online")) },
        "notifications": { "enabled": b(notif.get("enabled")), "providers": providers },
        "vrm": { "enabled": b(vrm.get("enabled")), "portalIdSet": truthy(vrm.get("vrmPortalId")), "tokenSet": b(vrm.get("vrmTokenSet")) },
        "forecastProviders": {
            "solcast": { "enabled": b(solcast.get("enabled")), "apiKeySet": b(solcast.get("apiKeySet")), "siteIdSet": b(solcast.get("siteIdSet")) },
            "pvnode": { "enabled": b(pvnode.get("enabled")), "apiKeySet": b(pvnode.get("apiKeySet")), "siteIdSet": b(pvnode.get("siteIdSet")), "nowcastEnabled": b(pvnode.get("nowcastEnabled")) },
        },
        "evcc": {
            "configured": truthy(evcc.get("url")), "reachable": b(evcc.get("reachable")), "loadpointCount": num0(evcc.get("loadpointCount")),
            "wallboxType": safe_text(evcc.get("wallboxType"), 20), "hasError": truthy(evcc.get("lastError")),
            "charger": charger.map_or(Value::Null, |c| json!({
                "reachable": b(c.get("reachable")), "connected": opt_bool(c.get("connected")), "charging": opt_bool(c.get("charging")),
                "powerW": num(c.get("powerW")), "mode": safe_text(c.get("mode"), 20), "hasError": truthy(c.get("lastError")),
            })),
        },
        "p14a": {
            "available": b(p14a.get("available")), "active": b(p14a.get("active")), "source": safe_text(p14a.get("source"), 20),
            "limitW": num(p14a.get("limitW")), "pminW": num(p14a.get("pminW")), "devices": num0(p14a.get("devices")), "relayEnabled": b(p14a.get("relayEnabled")),
        },
        "eebus": {
            "enabled": b(eebus.get("enabled")), "status": safe_text(eebus.get("status"), 20), "statusLabel": safe_text(eebus.get("statusLabel"), 30),
            "gridPeer": b(eebus.get("gridPeer")), "gridConnected": b(eebus.get("gridConnected")), "gridStateLabel": safe_text(eebus.get("gridStateLabel"), 30),
            "devices": num0(eebus.get("devices")),
        },
        "schedulable": { "total": num0(sched.get("total")), "deferrable": num0(sched.get("deferrable")), "modulating": num0(sched.get("modulating")), "eosActive": b(sched.get("eosActive")) },
        "pvStrings": {
            "enabled": b(pv.get("enabled")), "sourceCount": num0(pv.get("sourceCount")), "groupCount": num0(pv.get("groupCount")),
            "lastSyncAt": when(pv.get("lastSyncAt")), "hasError": truthy(pv.get("lastError")), "backfillRunning": b(pv.get("backfillRunning")),
        },
    })
}
