//! MQTT-Befehle aus Home Assistant – `services/mqtt/command-subscriber.js` @84694cce.
//!
//! Abonniert `<prefix>/cmd/#` und leitet jeden Befehl an **dieselben** Wege wie die API: Sollwerte und Not-Halt an
//! `dvhub-kern` (`applyManualControlWrite`/`setEmergencyStop` → Tor, Not-Halt-Richtlinie dort), E-Auto-Einstellungen an `dvhub-ev`,
//! Wallbox-Modus/Stopp an `dvhub-devices`/`dvhub-ev`, Geräte an `dvhub-devices` – alles über [`crate::app_services::AppServices`]. Dieses Modul
//! schreibt selbst **nichts** auf eine Anlage. Aktiv nur mit eingeschalteter HA-Discovery und außerhalb des
//! Lese-Modus (`DVHUB_READ_ONLY=1`); retained Nachrichten werden nie ausgeführt.

use crate::app_services::AppServices;
use dvhub_config::js::{to_js_string, truthy};
use serde_json::{Value, json};

const NUMERIC_TARGETS: [(&str, &str); 4] = [
    ("grid_setpoint_w", "gridSetpointW"),
    ("charge_current_a", "chargeCurrentA"),
    ("min_soc_pct", "minSocPct"),
    ("max_discharge_w", "maxDischargeW"),
];
const EVCC_MODES: [&str; 4] = ["off", "pv", "minpv", "now"];

/// `MQTT_ACTOR`.
pub fn mqtt_actor() -> Value {
    json!({ "actor_ip": "mqtt", "actor_ua": "mqtt_command", "actor_session": null })
}

/// `parseBool(raw)`.
pub fn parse_bool(raw: &str) -> Option<bool> {
    match dvhub_config::js::trim(raw).to_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Some(true),
        "off" | "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

/// `parseNum(raw)`: Zahl oder `{"value": n}`.
pub fn parse_num(raw: &str) -> Option<f64> {
    let s = dvhub_config::js::trim(raw);
    if s.is_empty() {
        return None;
    }
    let n = dvhub_config::js::string_to_number(s);
    if n.is_finite() {
        return Some(n);
    }
    let v = dvhub_config::load::parse_json_text(s).ok()?;
    let x = dvhub_config::js::to_number(if v.is_object() { v.get("value") } else { None });
    x.is_finite().then_some(x)
}

/// `isReadOnlyMode()` (Node `read-only-guard.js`).
pub fn read_only_mode() -> bool {
    std::env::var("DVHUB_READ_ONLY").is_ok_and(|v| v == "1")
}

/// Befehl an den Regler (Not-Halt oder Sollwert)? `topic` = `<prefix>/cmd/<befehl>`.
pub fn is_control_command(topic: &str) -> bool {
    let cmd = topic.rsplit_once("/cmd/").map_or("", |(_, c)| c);
    cmd == "emergency_stop" || NUMERIC_TARGETS.iter().any(|(c, _)| *c == cmd)
}

/// Not-Halt drücken (`emergency_stop` mit gültigem „an“)? Er läuft beim Empfang, nie in der Befehlsreihe.
pub fn is_stop_command(topic: &str, payload: &[u8]) -> bool {
    topic.rsplit_once("/cmd/").is_some_and(|(_, c)| c == "emergency_stop") && parse_bool(&String::from_utf8_lossy(payload)) == Some(true)
}

/// `<prefix>/cmd/#`.
pub fn pattern(cfg: &Value) -> String {
    format!("{}/cmd/#", crate::mqtt_publisher::prefix(cfg))
}

/// Protokoll: `(event, details, actor | level)` wie Node `pushLog(ev, d, x)`.
pub type Log<'a> = &'a (dyn Fn(&str, Value, Value) + Send + Sync);

fn fail(e: impl Into<String>) -> Value {
    json!({ "ok": false, "error": e.into() })
}

fn ok_of(r: &Value) -> bool {
    r.get("ok") == Some(&Value::Bool(true))
}

/// `route(cmd, payload)`.
pub async fn route(cmd: &str, payload: &str, cfg: &Value, svc: &dyn AppServices, log: Log<'_>) -> Value {
    let actor = mqtt_actor();
    if cmd.starts_with("ev/") && !(cmd == "ev/stop" && parse_bool(payload) == Some(false)) && svc.pro_active() == Some(false) {
        return fail("pro_required");
    }
    if let Some((_, target)) = NUMERIC_TARGETS.iter().find(|(c, _)| *c == cmd) {
        let Some(v) = parse_num(payload) else { return fail("value_not_finite") };
        return svc.manual_control_write(target, v, &actor, "mqtt_command").await.unwrap_or_else(|| fail("control_unavailable"));
    }
    let need_bool = || parse_bool(payload).ok_or_else(|| fail("expected ON/OFF"));
    match cmd {
        "emergency_stop" => {
            let on = match need_bool() {
                Ok(b) => b,
                Err(e) => return e,
            };
            return svc.set_emergency_stop(on, &actor).await.unwrap_or_else(|| fail("control_unavailable"));
        }
        "ev/optimize" | "ev/only_when_plugged" => {
            let on = match need_bool() {
                Ok(b) => b,
                Err(e) => return e,
            };
            let key = if cmd == "ev/optimize" { "optimizeEv" } else { "onlyWhenPlugged" };
            return svc.ev_config_patch(json!({ key: on }), &actor).await.unwrap_or_else(|| fail("ev_config_unavailable"));
        }
        "ev/target_soc_pct" => {
            let Some(p) = parse_num(payload) else { return fail("value_not_finite") };
            let body = json!({ "departure": { "targetMode": "percent", "targetValue": dvhub_config::js::num(p) } });
            return svc.ev_config_patch(body, &actor).await.unwrap_or_else(|| fail("ev_config_unavailable"));
        }
        "ev/mode" => {
            let mode = dvhub_config::js::trim(payload).to_lowercase();
            if !EVCC_MODES.contains(&mode.as_str()) {
                return fail(format!("mode must be one of {}", EVCC_MODES.join("|")));
            }
            let n = |p: &[&str]| dvhub_config::js::to_number(p.iter().try_fold(cfg, |c, k| c.get(*k)));
            let lp = [n(&["optimizer", "evEvccLoadpoint"]), n(&["evcc", "dashboardLoadpoint"])]
                .into_iter()
                .find(|x| *x != 0.0 && !x.is_nan())
                .unwrap_or(1.0);
            let Some(r) = svc.wallbox_set_mode(&mode, dvhub_config::js::num(lp)).await else { return fail("wallbox not available") };
            if ok_of(&r) {
                log("mqtt_ev_mode", json!({ "loadpoint": dvhub_config::js::num(lp), "mode": mode }), actor.clone());
            }
            return if truthy(Some(&r)) { r } else { fail("mode set failed") };
        }
        "ev/stop" => {
            let on = match need_bool() {
                Ok(b) => b,
                Err(e) => return e,
            };
            if !svc.ev_bridge() {
                return fail("wallbox bridge not available");
            }
            let r = if on {
                svc.ev_set_stop().await
            } else if svc.ev_override().is_some_and(|o| o.get("kind") == Some(&json!("stop"))) {
                svc.ev_clear_override().await
            } else {
                json!({ "ok": true, "unchanged": true })
            };
            let err = r.get("error").filter(|e| truthy(Some(e))).cloned().unwrap_or(Value::Null);
            log("mqtt_ev_stop", json!({ "on": on, "ok": ok_of(&r) && !(on && !err.is_null()), "error": err }), actor.clone());
            return r;
        }
        _ => {}
    }
    if let Some(id) = cmd.strip_prefix("device/") {
        let on = parse_bool(payload);
        if id.is_empty() {
            return fail("device_id_required");
        }
        let Some(on) = on else { return fail("expected ON/OFF") };
        let Some(r) = svc.device_output(id, on).await else { return fail("device_service_unavailable") };
        if ok_of(&r) {
            log("mqtt_device_output", json!({ "id": id, "on": on }), actor);
        }
        return if truthy(Some(&r)) { r } else { fail("toggle_failed") };
    }
    fail("unknown_command")
}

/// `handleMessage(topic, payload, packet)`.
/// `read_only` = Node `isReadOnlyMode()` ([`read_only_mode`]).
pub async fn handle_message(topic: &str, payload: &[u8], retain: bool, read_only: bool, cfg: &Value, svc: &dyn AppServices, log: Log<'_>) {
    let marker = format!("{}/cmd/", crate::mqtt_publisher::prefix(cfg));
    let Some(cmd) = topic.strip_prefix(marker.as_str()) else { return };
    if cmd.is_empty() {
        return;
    }
    if retain {
        log("mqtt_command_ignored", json!({ "cmd": cmd, "reason": "retained_replay" }), json!("warn"));
        return;
    }
    let ha_on = cfg.get("mqtt").and_then(|m| m.get("haDiscovery")).and_then(|h| h.get("enabled")) == Some(&Value::Bool(true));
    let ro = read_only;
    if !ha_on || ro {
        log(
            "mqtt_command_ignored",
            json!({ "cmd": cmd, "reason": if ro { "read_only_mode" } else { "ha_discovery_disabled" } }),
            json!("warn"),
        );
        return;
    }
    let raw = String::from_utf8_lossy(payload).to_string();
    let r = route(cmd, &raw, cfg, svc, log).await;
    if !ok_of(&r) {
        let err = r.get("error").filter(|e| truthy(Some(e))).map_or_else(|| "unknown".to_string(), |e| to_js_string(Some(e)));
        let short: String = dvhub_config::js::utf16_prefix(&raw, 64);
        log("mqtt_command_rejected", json!({ "cmd": cmd, "payload": short, "error": err }), json!("warn"));
    }
}
