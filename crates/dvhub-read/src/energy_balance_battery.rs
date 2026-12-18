//! Akku für die Leitstand-Kachel „Überschuss / Defizit“: `services/energy-balance-battery.js` @ 84694cce.
//!
//! Kapazität, Ladestand und Untergrenze wie für EOS (Untergrenze = höherer Wert aus Live-BMS und
//! `optimizer.hardFloorSocPct`, ohne beide 5 %). Mit zweiter GX und eingestellter Hauptkapazität nimmt Node die
//! Planungssicht (`services/multi-gx/planning.js`) – hier über den Port [`dvhub_core::ports::PlanningBatteryView`]
//! (`dvhub-grid`/`dvhub-sungrow`). Sungrow trägt zusätzlich die Herkunft des Bodens (`deviceMinSocPct`, `floorBufferPct`, Node
//! `planningSocFloorParts`) – unabhängig von der Kapazität; sie kommt aus demselben Port (`dvhub-sungrow`).

use dvhub_config::js::to_number;
use dvhub_core::ports::PlanningBattery;
use serde_json::{Value, json};

/// `finiteOrNull(v)`.
fn finite_or_null(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        other => Some(to_number(other)).filter(|x| x.is_finite()),
    }
}

/// `resolveEosMinSocPct(live, hardFloor)`: Höchster gültiger Wert, sonst 5.
pub fn resolve_eos_min_soc_pct(live: Option<&Value>, hard_floor: Option<&Value>) -> f64 {
    [live, hard_floor]
        .into_iter()
        .filter_map(|v| match v {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            other => Some(to_number(other)).filter(|x| x.is_finite()),
        })
        .reduce(f64::max)
        .unwrap_or(5.0)
}

/// Sungrow oder zweite GX aktiv (dann rechnet Node über die Planungssicht).
pub fn needs_planning_view(cfg: &Value, victron: &Value) -> bool {
    let sungrow = cfg.get("manufacturer").and_then(Value::as_str) == Some("sungrow")
        || cfg.get("identify").and_then(|i| i.get("kind")).and_then(Value::as_str) == Some("sungrow")
        || victron.get("device").and_then(|d| d.get("vendor")).and_then(Value::as_str) == Some("sungrow");
    let multi = cfg.get("multiGx").and_then(|m| m.get("enabled")) == Some(&Value::Bool(true));
    sungrow || multi
}

fn is_sungrow(cfg: &Value, victron: &Value) -> bool {
    cfg.get("manufacturer").and_then(Value::as_str) == Some("sungrow")
        || cfg.get("identify").and_then(|i| i.get("kind")).and_then(Value::as_str) == Some("sungrow")
        || victron.get("device").and_then(|d| d.get("vendor")).and_then(Value::as_str) == Some("sungrow")
}

/// `energyBalanceBattery(ctx)`. `planning`: Planungs-Akku aus dem Port (gefragt mit zweiter GX oder Sungrow). `None`
/// bei fehlendem Kontext (Node: `null`) und wenn eine nötige Planungssicht fehlt (Port ohne Umsetzung).
pub fn energy_balance_battery(cfg: Option<&Value>, victron: &Value, planning: Option<PlanningBattery>) -> Option<Value> {
    let cfg = cfg?;
    let f = |v: Option<f64>| v.filter(|x| x.is_finite());
    // Sungrow: Herkunft des Bodens immer dabei; ohne Planungssicht keine Herkunft → `None` statt halber Antwort.
    let provenance = if is_sungrow(cfg, victron) {
        let p = planning?;
        Some((f(p.device_min_soc_pct), f(p.floor_buffer_pct)))
    } else {
        None
    };
    let with = |mut v: Value| {
        if let (Some((d, b)), Some(o)) = (provenance, v.as_object_mut()) {
            o.insert("deviceMinSocPct".into(), json!(d));
            o.insert("floorBufferPct".into(), json!(b));
        }
        Some(v)
    };
    let opt = cfg.get("optimizer");
    let main = finite_or_null(opt.and_then(|o| o.get("batteryCapacityWh")));
    let primary_min = resolve_eos_min_soc_pct(victron.get("minSocPct"), opt.and_then(|o| o.get("hardFloorSocPct")));
    let soc = finite_or_null(victron.get("soc"));
    let cap = main.filter(|m| *m > 0.0);
    // Ohne Hauptkapazität: nur die Hauptanlage, ungewichtet (auch mit zweiter GX).
    if cap.is_none() || !needs_planning_view(cfg, victron) {
        return with(json!({ "capacityWh": cap, "socPct": soc, "minSocPct": primary_min }));
    }
    let p = planning?;
    with(json!({ "capacityWh": f(p.capacity_wh).filter(|c| *c > 0.0), "socPct": f(p.soc_pct), "minSocPct": f(p.min_soc_pct) }))
}
