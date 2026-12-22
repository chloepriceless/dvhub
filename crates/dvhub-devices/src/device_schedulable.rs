//! Planbare Verbraucher: Datenmodell, Prüfung, Normalisierung (Node `services/devices/schedulable.js` @84694cce).
//!
//! Rein (keine I/O). Zwei Geräteklassen: `deferrable` (An/Aus, feste Energie + Laufzeit, fertig bis) und `modulating`
//! (Heizstab, 0..maxPowerW). Endpunkte: `mqtt_expose`, `shelly`, `mqtt_publish`, `mypv`. Ein- und Ausgaben in
//! Node-Form (`serde_json::Value`), Schlüsselreihenfolge und Fehlertexte wörtlich wie Node.

use dvhub_config::js::{nullish, num, to_js_string, to_number, trim, utf16_prefix};
use serde_json::{Map, Value, json};

pub const DEVICE_KINDS: [&str; 2] = ["deferrable", "modulating"];
pub const ENDPOINT_TYPES: [&str; 4] = ["mqtt_expose", "shelly", "mqtt_publish", "mypv"];

const MAX_POWER_W: f64 = 30_000.0;
const MAX_ENERGY_WH: f64 = 100_000.0;
const MAX_DURATION_H: f64 = 24.0;
const MAX_CAPACITY_WH: f64 = 200_000.0;

fn is_obj(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_)))
}

/// Node `numOrNull`: `Number(v)` endlich → Zahl, sonst `None` (`null` → 0, `undefined` → `None`).
pub(crate) fn num_or_null(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v);
    n.is_finite().then_some(n)
}

/// Node `String(v || '')`.
fn str_or_empty(v: Option<&Value>) -> String {
    if dvhub_config::js::truthy(v) { to_js_string(v) } else { String::new() }
}

/// `^([01]?\d|2[0-3]):[0-5]\d$`
fn is_hhmm(s: &str) -> bool {
    let Some((h, m)) = s.split_once(':') else { return false };
    let hb = h.as_bytes();
    let hour_ok = match hb.len() {
        1 => hb[0].is_ascii_digit(),
        2 => (matches!(hb[0], b'0' | b'1') && hb[1].is_ascii_digit()) || (hb[0] == b'2' && (b'0'..=b'3').contains(&hb[1])),
        _ => false,
    };
    let mb = m.as_bytes();
    hour_ok && mb.len() == 2 && (b'0'..=b'5').contains(&mb[0]) && mb[1].is_ascii_digit()
}

/// `^[A-Za-z0-9_-]{1,64}$`
pub(crate) fn is_device_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn pad5(s: &str) -> String {
    format!("{s:0>5}")
}

/// Node `isSchedulableDevice(d)`: Objekt mit `schedulable === true`.
pub fn is_schedulable_device(d: &Value) -> bool {
    d.as_object().is_some_and(|m| m.get("schedulable") == Some(&Value::Bool(true)))
}

/// Node `allowedEndpointsForKind(kind)`.
pub fn allowed_endpoints_for_kind(kind: &str) -> &'static [&'static str] {
    if kind == "modulating" { &["mqtt_expose", "mqtt_publish", "mypv"] } else { &["mqtt_expose", "shelly", "mqtt_publish"] }
}

fn opt_num(n: Option<f64>) -> Value {
    n.map_or(Value::Null, num)
}

fn validate_endpoint(ep: Option<&Value>, kind: &str, errs: &mut Vec<String>) -> Option<Value> {
    let Some(Value::Object(ep)) = ep else {
        errs.push("endpoint fehlt".into());
        return None;
    };
    let typ = str_or_empty(ep.get("type"));
    if !ENDPOINT_TYPES.contains(&typ.as_str()) {
        errs.push("endpoint.type ungültig".into());
        return None;
    }
    if !allowed_endpoints_for_kind(kind).contains(&typ.as_str()) {
        errs.push(format!("endpoint.type {typ} für kind {kind} nicht erlaubt"));
        return None;
    }
    let mut out = Map::new();
    out.insert("type".into(), json!(typ));
    match typ.as_str() {
        "mypv" => {
            let raw = str_or_empty(ep.get("host"));
            let mut host = trim(&raw).to_string();
            let lower = host.to_ascii_lowercase();
            for p in ["tcp://", "http://", "https://"] {
                if lower.starts_with(p) {
                    host = host[p.len()..].to_string();
                    break;
                }
            }
            if let Some(i) = host.find('/') {
                host.truncate(i);
            }
            if host.is_empty() {
                errs.push("endpoint.host erforderlich (my-PV)".into());
                return None;
            }
            if host.len() > 128 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
                errs.push("endpoint.host ungültig".into());
                return None;
            }
            out.insert("host".into(), json!(host));
            let port = num_or_null(ep.get("port"));
            let port = port.filter(|p| p.fract() == 0.0 && *p > 0.0 && *p < 65536.0).unwrap_or(502.0);
            out.insert("port".into(), num(port));
            let unit = num_or_null(ep.get("unit"));
            let unit = unit.filter(|u| u.fract() == 0.0 && *u >= 0.0 && *u <= 247.0).unwrap_or(1.0);
            out.insert("unit".into(), num(unit));
            return Some(Value::Object(out));
        }
        "shelly" => {
            let raw = str_or_empty(ep.get("shellyDeviceId"));
            let r = trim(&raw);
            if r.is_empty() {
                errs.push("endpoint.shellyDeviceId erforderlich".into());
                return None;
            }
            if !is_device_id(r) {
                errs.push("endpoint.shellyDeviceId ungültig".into());
                return None;
            }
            out.insert("shellyDeviceId".into(), json!(r));
        }
        "mqtt_publish" => {
            let cmd_raw = str_or_empty(ep.get("commandTopic"));
            let pow_raw = str_or_empty(ep.get("powerTopic"));
            let (cmd, power_topic) = (trim(&cmd_raw), trim(&pow_raw));
            if kind == "modulating" {
                if power_topic.is_empty() {
                    errs.push("endpoint.powerTopic erforderlich (modulierend)".into());
                    return None;
                }
                out.insert("powerTopic".into(), json!(power_topic));
                let tpl = match ep.get("powerTemplate") {
                    Some(Value::String(s)) if !s.is_empty() => s.clone(),
                    _ => "{value}".into(),
                };
                out.insert("powerTemplate".into(), json!(tpl));
            } else {
                if cmd.is_empty() {
                    errs.push("endpoint.commandTopic erforderlich (An/Aus)".into());
                    return None;
                }
                out.insert("commandTopic".into(), json!(cmd));
                let pl = |k: &str, d: &str| if nullish(ep.get(k)) { d.to_string() } else { to_js_string(ep.get(k)) };
                out.insert("onPayload".into(), json!(pl("onPayload", "ON")));
                out.insert("offPayload".into(), json!(pl("offPayload", "OFF")));
            }
            for k in ["commandTopic", "powerTopic"] {
                if let Some(Value::String(t)) = out.get(k)
                    && (t.contains('+') || t.contains('#'))
                {
                    errs.push("endpoint-Topic darf keine MQTT-Wildcards (+/#) enthalten".into());
                    return None;
                }
            }
        }
        _ => {}
    }
    Some(Value::Object(out))
}

fn hhmm_field(p: &Map<String, Value>, key: &str, out: &mut Map<String, Value>, errs: &mut Vec<String>) {
    let v = p.get(key);
    if nullish(v) {
        return;
    }
    let s = to_js_string(v);
    if s.is_empty() {
        return;
    }
    if is_hhmm(&s) {
        out.insert(key.into(), json!(pad5(&s)));
    } else {
        errs.push(format!("plan.{key} muss HH:MM sein"));
    }
}

fn validate_deferrable_plan(p: &Map<String, Value>, errs: &mut Vec<String>) -> Value {
    let energy = num_or_null(p.get("energyWh"));
    let duration = num_or_null(p.get("durationH"));
    if energy.is_none_or(|e| e <= 0.0 || e > MAX_ENERGY_WH) {
        errs.push(format!("plan.energyWh muss 1..{MAX_ENERGY_WH} sein"));
    }
    if duration.is_none_or(|d| d <= 0.0 || d > MAX_DURATION_H) {
        errs.push(format!("plan.durationH muss >0..{MAX_DURATION_H} sein"));
    }
    let mut out = Map::new();
    out.insert("energyWh".into(), opt_num(energy));
    out.insert("durationH".into(), opt_num(duration));
    hhmm_field(p, "deadline", &mut out, errs);
    hhmm_field(p, "earliestStart", &mut out, errs);
    Value::Object(out)
}

/// Reglerfelder des my-PV-Endpunkts mit Bereich (Node `ranges`, Reihenfolge wie dort).
pub const REGULATOR_RANGES: [(&str, f64, f64); 7] = [
    ("exportReserveW", 0.0, 20_000.0),
    ("startThresholdW", 0.0, 5_000.0),
    ("rampUpWps", 10.0, 5_000.0),
    ("minSocPct", 0.0, 100.0),
    ("carSettleS", 0.0, 1_800.0),
    ("carWaitTimeoutMin", 0.0, 1_440.0),
    ("intervalS", 2.0, 60.0),
];

fn validate_modulating_plan(p: &Map<String, Value>, errs: &mut Vec<String>) -> Value {
    let max = num_or_null(p.get("maxPowerW"));
    if max.is_none_or(|m| m <= 0.0 || m > MAX_POWER_W) {
        errs.push(format!("plan.maxPowerW muss 1..{MAX_POWER_W} sein"));
    }
    let mut out = Map::new();
    out.insert("maxPowerW".into(), opt_num(max));
    let upper = max.filter(|m| *m != 0.0).unwrap_or(f64::INFINITY);
    let min = num_or_null(p.get("minPowerW")).filter(|m| *m >= 0.0 && *m < upper).unwrap_or(0.0);
    out.insert("minPowerW".into(), num(min));
    if let Some(c) = num_or_null(p.get("capacityWh")) {
        if c <= 0.0 || c > MAX_CAPACITY_WH {
            errs.push(format!("plan.capacityWh muss 1..{MAX_CAPACITY_WH} sein"));
        } else {
            out.insert("capacityWh".into(), num(c));
        }
    }
    if let Some(t) = num_or_null(p.get("targetPct")) {
        if !(0.0..=100.0).contains(&t) {
            errs.push("plan.targetPct muss 0..100 sein".into());
        } else {
            out.insert("targetPct".into(), num(t));
        }
    }
    hhmm_field(p, "deadline", &mut out, errs);
    if p.get("pauseWhileEvCharging") == Some(&Value::Bool(true)) {
        out.insert("pauseWhileEvCharging".into(), Value::Bool(true));
    }
    if p.get("reserveInForecast") == Some(&Value::Bool(false)) {
        out.insert("reserveInForecast".into(), Value::Bool(false));
    }
    for (key, lo, hi) in REGULATOR_RANGES {
        let Some(v) = num_or_null(p.get(key)) else { continue };
        if v < lo || v > hi {
            errs.push(format!(
                "plan.{key} muss {}..{} sein",
                dvhub_config::js::number_to_string(lo),
                dvhub_config::js::number_to_string(hi)
            ));
        } else {
            out.insert(key.into(), num(v));
        }
    }
    Value::Object(out)
}

/// Node `validateSchedulableDevice(raw)` → `Ok(device)` oder `Err(errors)`.
pub fn validate_schedulable_device(raw: &Value) -> Result<Value, Vec<String>> {
    let Value::Object(r) = raw else { return Err(vec!["device muss ein Objekt sein".into()]) };
    let mut errs = Vec::new();
    let id_raw = str_or_empty(r.get("id"));
    let id = trim(&id_raw).to_string();
    if id.is_empty() {
        errs.push("id erforderlich".into());
    } else if !is_device_id(&id) {
        errs.push("id ungültig (nur A-Z a-z 0-9 _ - , max 64)".into());
    }
    let name_raw = str_or_empty(r.get("name"));
    let name = utf16_prefix(trim(&name_raw), 80);
    if name.is_empty() {
        errs.push("name erforderlich".into());
    }
    let kind = str_or_empty(r.get("kind"));
    if !DEVICE_KINDS.contains(&kind.as_str()) {
        errs.push("kind muss deferrable|modulating sein".into());
    }
    let plan = match r.get("plan") {
        Some(Value::Object(p)) => Some(p),
        _ => None,
    };
    let mut norm_plan = Value::Null;
    match plan {
        None => errs.push("plan erforderlich".into()),
        Some(p) if kind == "deferrable" => norm_plan = validate_deferrable_plan(p, &mut errs),
        Some(p) if kind == "modulating" => norm_plan = validate_modulating_plan(p, &mut errs),
        Some(_) => {}
    }
    let endpoint = validate_endpoint(r.get("endpoint"), &kind, &mut errs);
    if !errs.is_empty() {
        return Err(errs);
    }
    let mut d = Map::new();
    d.insert("id".into(), json!(id));
    d.insert("name".into(), json!(name));
    d.insert("schedulable".into(), Value::Bool(true));
    d.insert("kind".into(), json!(kind));
    d.insert("enabled".into(), Value::Bool(r.get("enabled") != Some(&Value::Bool(false))));
    d.insert("managed".into(), Value::Bool(r.get("managed") == Some(&Value::Bool(true))));
    d.insert("plan".into(), norm_plan);
    d.insert("endpoint".into(), endpoint.unwrap_or(Value::Null));
    let adapter = r.get("adapter").and_then(Value::as_str);
    if adapter == Some("shelly-http") && is_obj(r.get("shelly")) {
        d.insert("adapter".into(), json!("shelly-http"));
        d.insert("shelly".into(), r["shelly"].clone());
    } else if adapter == Some("mqtt-generic") && is_obj(r.get("mqtt")) {
        d.insert("adapter".into(), json!("mqtt-generic"));
        d.insert("mqtt".into(), r["mqtt"].clone());
    }
    Ok(Value::Object(d))
}

/// Node-Form des Ergebnisses: `{ok:true, device}` bzw. `{ok:false, errors}`.
pub fn validate_json(raw: &Value) -> Value {
    match validate_schedulable_device(raw) {
        Ok(d) => json!({"ok": true, "device": d}),
        Err(e) => json!({"ok": false, "errors": e}),
    }
}

/// Node `loadSchedulableDevices(cfg)` → `(devices, errors[{id, errors}])`.
pub fn load_schedulable_devices(cfg: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut devices = Vec::new();
    let mut errors = Vec::new();
    let Some(list) = cfg.get("devices").and_then(Value::as_array) else { return (devices, errors) };
    for raw in list {
        if !is_schedulable_device(raw) {
            continue;
        }
        match validate_schedulable_device(raw) {
            Ok(d) => devices.push(d),
            Err(e) => {
                let id = raw.get("id");
                let id = if dvhub_config::js::truthy(id) { to_js_string(id) } else { "?".into() };
                errors.push(json!({"id": id, "errors": e}));
            }
        }
    }
    (devices, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uhrzeit_muster() {
        for ok in ["0:00", "7:30", "07:30", "19:59", "23:59", "2:05"] {
            assert!(is_hhmm(ok), "{ok}");
        }
        for bad in ["24:00", "9:5", "730", "12:60", "123:00", "", ":00", "2a:00"] {
            assert!(!is_hhmm(bad), "{bad}");
        }
    }
}
