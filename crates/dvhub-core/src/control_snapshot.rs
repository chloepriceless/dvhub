//! Spiegel der aktiven Steuerbefehle für Integrationen (MQTT `<prefix>/control/*`, Loxone `dvhub_control_*`).
//! Liegt liegt in `dvhub-core` (Kern und `dvhub-mobile` `pickup_mirror`); `dvhub_kern::control_snapshot` reicht weiter.
//!
//! Port von Node `services/control-snapshot.js` @84694cce, rein über dem Zustand in Node-Form (`state.schedule`,
//! `state.victron`, `state.ctrl`, `state.p14a`, `state.eebus`). Werte: zuerst der gewollte (`schedule.active`),
//! sonst die Rücklesung, sonst `null` – nie eine 0 erfinden.

use dvhub_config::js::{number_to_string, to_number, truthy};
use serde_json::{Map, Value, json};

/// Generische Steuerziele (herstellerneutral).
pub const CONTROL_KEYS: [&str; 4] = ["gridSetpointW", "chargeCurrentA", "minSocPct", "maxDischargeW"];

/// Topic-Suffix je Ziel unter `mqtt.topicPrefix`.
pub fn control_topic_suffix(key: &str) -> Option<&'static str> {
    Some(match key {
        "gridSetpointW" => "control/grid_setpoint_w",
        "chargeCurrentA" => "control/charge_current_a",
        "minSocPct" => "control/min_soc_pct",
        "maxDischargeW" => "control/max_discharge_w",
        _ => return None,
    })
}

/// Flacher Feldname je Ziel (Loxone).
pub fn control_flat_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "gridSetpointW" => "dvhub_control_grid_setpoint_w",
        "chargeCurrentA" => "dvhub_control_charge_current_a",
        "minSocPct" => "dvhub_control_min_soc_pct",
        "maxDischargeW" => "dvhub_control_max_discharge_w",
        _ => return None,
    })
}

/// Topic-Suffixe der Netzbetreiber-Grenzen.
pub const GRID_LIMIT_TOPIC: [(&str, &str); 6] = [
    ("active", "control/grid_limit/active"),
    ("source", "control/grid_limit/source"),
    ("consumptionW", "control/grid_limit/consumption_w"),
    ("productionW", "control/grid_limit/production_w"),
    ("productionBlocked", "control/grid_limit/production_blocked"),
    ("state", "control/grid_limit/state"),
];

/// `numOrNull(v)`: `null`/`undefined`/keine endliche Zahl → `None`.
fn num_or_null(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(x) => Some(to_number(Some(x))).filter(|n| n.is_finite()),
    }
}

fn n(x: f64) -> Value {
    dvhub_config::js::num(x)
}

/// Herkunft einer Rohquelle (`rule:<id>`, `default`, `runtime`, `manual_override*`, `none`). Node `resolveControlOrigin`.
pub fn resolve_control_origin(source: Option<&Value>, rules: Option<&Value>) -> Value {
    let s = match source {
        None | Some(Value::Null) => return json!("none"),
        Some(v) if !truthy(Some(v)) => return json!("none"),
        Some(v) => dvhub_config::js::to_js_string(Some(v)),
    };
    if s == "none" {
        return json!("none");
    }
    if s == "default" || s == "runtime" {
        return json!(s);
    }
    if s.starts_with("manual_override") {
        return json!("override");
    }
    if let Some(id) = s.strip_prefix("rule:") {
        let rule = rules
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|r| truthy(Some(r)) && r.get("id").is_some_and(|x| dvhub_config::js::to_js_string(Some(x)) == id)));
        if let Some(r) = rule {
            let opt = r.get("optimizer").and_then(Value::as_str);
            let src = r.get("source").and_then(Value::as_str);
            if opt == Some("eos") {
                return json!("eos");
            }
            if src == Some("forecast_optimizer") || opt == Some("internal") {
                return json!("optimizer");
            }
            if src == Some("small_market_automation") {
                return json!("market_automation");
            }
            return json!("rule");
        }
        if id.starts_with("opt-") {
            return json!("optimizer");
        }
        if id.starts_with("sma-") {
            return json!("market_automation");
        }
        return json!("rule");
    }
    json!(s)
}

/// Node `buildControlSnapshot(state, nowMs)`; `state` = Objekt mit `schedule`, `victron`, `ctrl`.
pub fn build_control_snapshot(state: &Value, now_ms: f64) -> Value {
    let active = state.get("schedule").and_then(|s| s.get("active")).filter(|v| truthy(Some(v)));
    let readback = state.get("victron").filter(|v| truthy(Some(v)));
    let mut values = Map::new();
    let mut updated = 0.0f64;
    for key in CONTROL_KEYS {
        let a = active.and_then(|a| a.get(key)).filter(|v| truthy(Some(v)));
        let av = a.and_then(|a| a.get("value"));
        if let (Some(a), Some(val)) = (a, num_or_null(av)) {
            let at = to_number(a.get("at"));
            let at_v = if at.is_finite() && at != 0.0 { n(at) } else { Value::Null };
            let src = a.get("source").filter(|s| truthy(Some(s))).cloned().unwrap_or(Value::Null);
            values.insert(key.into(), json!({"value": n(val), "source": src, "at": at_v, "origin": "active"}));
            if at > updated {
                updated = at;
            }
        } else if let Some(rb) = num_or_null(readback.and_then(|r| r.get(key))) {
            values.insert(key.into(), json!({"value": n(rb), "source": null, "at": null, "origin": "readback"}));
        } else {
            values.insert(key.into(), json!({"value": null, "source": null, "at": null, "origin": null}));
        }
    }
    let lead = values["gridSetpointW"]["source"].clone();
    let lead = if truthy(Some(&lead)) {
        lead
    } else {
        CONTROL_KEYS.iter().map(|k| values[*k]["source"].clone()).find(|s| truthy(Some(s))).unwrap_or(json!("none"))
    };
    let rule = lead.as_str().and_then(|s| s.strip_prefix("rule:")).map_or(Value::Null, |r| json!(r));
    let rules = state.get("schedule").and_then(|s| s.get("rules"));
    let ctrl = state.get("ctrl");
    let updated_v = if updated != 0.0 { n(updated) } else { Value::Null };
    let updated_iso = if updated != 0.0 { dvhub_types::tz::iso_string(updated).map_or(Value::Null, Value::String) } else { Value::Null };
    json!({
        "values": values,
        "source": resolve_control_origin(Some(&lead), rules),
        "sourceRaw": lead,
        "rule": rule,
        "updatedAtMs": updated_v,
        "updatedAt": updated_iso,
        "paused": truthy(ctrl.and_then(|c| c.get("discretionaryWritesPaused"))),
        "forcedOff": truthy(ctrl.and_then(|c| c.get("forcedOff"))),
        "generatedAt": n(now_ms),
    })
}

/// Flache Felder für Loxone. Node `controlSnapshotFlat`.
pub fn control_snapshot_flat(snap: &Value) -> Value {
    let mut flat = Map::new();
    for key in CONTROL_KEYS {
        let v = snap["values"].get(key).and_then(|x| x.get("value")).cloned().unwrap_or(Value::Null);
        flat.insert(control_flat_key(key).unwrap_or_default().into(), v);
    }
    flat.insert("dvhub_control_source".into(), snap["source"].clone());
    flat.insert("dvhub_control_rule".into(), snap["rule"].clone());
    flat.insert("dvhub_control_updated_at".into(), snap["updatedAt"].clone());
    flat.insert("dvhub_control_paused".into(), snap["paused"].clone());
    Value::Object(flat)
}

/// Netzbetreiber-Grenzen (§14a/EEBUS). Node `buildGridLimitSnapshot(state)`.
pub fn build_grid_limit_snapshot(state: &Value) -> Value {
    let p = state.get("p14a").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let applied = state.get("eebus").and_then(|e| e.get("applied")).filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let consumption_active = p.get("active") == Some(&Value::Bool(true)) && num_or_null(p.get("limitW")).is_some();
    let production_w = num_or_null(applied.get("productionLimitW"));
    let production_blocked = applied.get("productionBlock") == Some(&Value::Bool(true));
    let mut shares = Map::new();
    if let Some(Value::Object(m)) = p.get("shares") {
        for (id, w) in m {
            if num_or_null(Some(w)).is_some() {
                shares.insert(id.clone(), n(to_number(Some(w))));
            }
        }
    }
    let source = if consumption_active {
        p.get("source").filter(|s| truthy(Some(s))).cloned().unwrap_or(json!("unknown"))
    } else if production_w.is_some() || production_blocked {
        json!("eebus")
    } else {
        json!("none")
    };
    json!({
        "active": consumption_active || production_w.is_some() || production_blocked,
        "source": source,
        "consumptionW": if consumption_active { n(to_number(p.get("limitW"))) } else { Value::Null },
        "productionW": production_w.map_or(Value::Null, n),
        "productionBlocked": production_blocked,
        "belowMinimum": consumption_active && p.get("belowPmin") == Some(&Value::Bool(true)),
        "budgetW": if consumption_active { num_or_null(p.get("budgetW")).map_or(Value::Null, n) } else { Value::Null },
        "shares": if consumption_active { Value::Object(shares) } else { json!({}) },
    })
}

/// Flache Felder der Grenzen für Loxone. Node `gridLimitSnapshotFlat`.
pub fn grid_limit_snapshot_flat(s: &Value) -> Value {
    json!({
        "dvhub_control_grid_limit_active": s["active"],
        "dvhub_control_grid_limit_source": s["source"],
        "dvhub_control_grid_limit_consumption_w": s["consumptionW"],
        "dvhub_control_grid_limit_production_w": s["productionW"],
        "dvhub_control_grid_limit_production_blocked": s["productionBlocked"],
    })
}

/// Für Loxone-Textzeilen (`key=value`): Zahl im JS-Format.
pub fn flat_value_text(v: &Value) -> String {
    match v {
        Value::Number(x) => x.as_f64().map_or_else(|| x.to_string(), number_to_string),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
