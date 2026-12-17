//! Spiegel der Steuerbefehle für MQTT (`<prefix>/control/*`) samt Abholsenke – Node `services/control-snapshot.js`
//! und `services/gate/pickup.js` (`handOut`, `publishMirror`) @84694cce.
//!
//! Die Schnappschuss-Helfer liegen liegt in `dvhub_core::control_snapshot` (hier nur weitergereicht). Ohne Abholsenke-Port entscheidet [`suspension`] aus dem Tor-Zustand (Not-Halt/Lese-Modus/`writeSafety`), fail-closed.

pub use dvhub_core::control_snapshot::*;
use serde_json::{Value, json};

/// Grund „keine Vorgabe“ ohne Abholsenke: Not-Halt → `not_halt`, Lese-Modus → `read_only`, `writeSafety.ok === false`
/// → `config_unsafe`; sonst offen (`None`). Freigabe je Herstellerprofil kennt nur das Tor (`dvhub-gate`) – A-P17-19.
pub fn suspension(halted: bool, read_only: bool, cfg: &Value) -> Option<&'static str> {
    if halted {
        Some("not_halt")
    } else if read_only {
        Some("read_only")
    } else if cfg.get("writeSafety").and_then(|w| w.get("ok")) == Some(&Value::Bool(false)) {
        Some("config_unsafe")
    } else {
        None
    }
}

/// `handOut(nowMs)` aus Zustand + Grund: `{suspended, gridLimitSuspended, dvSignalSuspended, control, gridLimit}`.
pub fn hand_out(state: &Value, suspended: Option<&str>, grid_suspended: Option<&str>, now_ms: f64) -> Value {
    let control = match suspended {
        Some(s) => {
            let mut c = build_control_snapshot(&json!({ "ctrl": state.get("ctrl").cloned().unwrap_or(Value::Null) }), now_ms);
            if let Some(o) = c.as_object_mut() {
                o.insert("suspended".into(), json!(s));
            }
            c
        }
        None => build_control_snapshot(state, now_ms),
    };
    let grid = if grid_suspended.is_some() { build_grid_limit_snapshot(&json!({})) } else { build_grid_limit_snapshot(state) };
    json!({ "suspended": suspended, "gridLimitSuspended": grid_suspended, "dvSignalSuspended": grid_suspended, "control": control, "gridLimit": grid })
}

/// `publishMirror(hub, prefix, topics)`: die Spiegel-Nachrichten `(suffix, wert)` in Node-Reihenfolge.
pub fn mirror_messages(h: &Value) -> Vec<(String, Value)> {
    let c = &h["control"];
    let g = &h["gridLimit"];
    let mut out = Vec::new();
    for key in CONTROL_KEYS {
        out.push((control_topic_suffix(key).unwrap_or_default().to_string(), c["values"][key]["value"].clone()));
    }
    for (suffix, k) in [
        ("control/source", "source"),
        ("control/rule", "rule"),
        ("control/updated_at", "updatedAt"),
        ("control/paused", "paused"),
        ("control/state", "values"),
    ] {
        out.push((suffix.into(), c.get(k).cloned().unwrap_or(Value::Null)));
    }
    for (k, suffix) in GRID_LIMIT_TOPIC {
        let v = if k == "state" { g.clone() } else { g.get(k).cloned().unwrap_or(Value::Null) };
        out.push((suffix.into(), v));
    }
    out
}
