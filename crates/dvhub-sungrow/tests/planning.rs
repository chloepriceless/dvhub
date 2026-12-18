//! Sungrow-Planungssicht gegen Node @84694cce (`services/multi-gx/planning.js`, `services/energy-balance-battery.js`):
//! 13 Fälle, erzeugt mit `fixtures/sungrow-planning-gold.mjs` (Node 22). Geprüft über die Ports, wie der Kern sie
//! aufruft (`SocHooks`, `PlanningBatteryView`), dazu Boden-Teile und Min-SoC.

use dvhub_core::ports::{PlanningBatteryView, SocHooks};
use dvhub_sungrow::planning::{Now, SungrowPlanning, planning_min_soc_pct, planning_soc_floor_parts};
use serde_json::{Value, json};
use std::sync::Arc;

const NOW: i64 = 1_794_996_000_000;

fn gold() -> Vec<Value> {
    let v: Value = serde_json::from_str(include_str!("fixtures/sungrow-planning-84694cce.json")).expect("Gold");
    v["faelle"].as_array().expect("Fälle").clone()
}

fn fall(f: &Value) -> (Value, Value, SungrowPlanning) {
    let mut state = f["state"].clone();
    if let Some(age) = f["ageMs"].as_i64() {
        state["sungrowSecond"]["updatedAt"] = json!(NOW - age);
    }
    let cfg = f["cfg"].clone();
    let (s, c) = (state.clone(), cfg.clone());
    let p = SungrowPlanning {
        state: Arc::new(move || s.clone()),
        cfg: Arc::new(move || c.clone()),
        now: Arc::new(|| Now { wall_ms: NOW, mono_ms: 0.0 }),
        fallback: None,
    };
    (state, cfg, p)
}

fn n(v: Option<f64>) -> Value {
    v.map_or(Value::Null, |x| json!(x))
}

/// Zahlen wie JSON-Zahlen vergleichen (55 == 55.0).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w)),
        _ => a == b,
    }
}

#[test]
fn planung_wie_node() {
    let faelle = gold();
    assert_eq!(faelle.len(), 13);
    let mut fehler = Vec::new();
    for f in &faelle {
        let name = f["name"].as_str().unwrap_or("?");
        let (state, cfg, p) = fall(f);
        let now = Now { wall_ms: NOW, mono_ms: 0.0 };
        let victron = state["victron"].clone();
        let mut chk = |was: &str, rust: Value, node: &Value| {
            if !same(&rust, node) {
                fehler.push(format!("{name} {was}: Rust {rust} / Node {node}"));
            }
        };
        chk("planningCfg", p.planning_cfg(&cfg).unwrap_or(Value::Null), &f["planningCfg"]);
        chk("planningSocPct", p.planning_soc_pct(&victron).unwrap_or(Value::Null), &f["planningSocPct"]);
        chk("floorSocPct", p.floor_soc_pct(&victron).unwrap_or(Value::Null), &f["floorSocPct"]);
        let parts = planning_soc_floor_parts(&state, &cfg, now).map(|(d, b)| json!({ "deviceMinSocPct": n(d), "bufferPct": b }));
        chk("floorParts", parts.unwrap_or(Value::Null), &f["floorParts"]);
        chk("minSocPct7", json!(planning_min_soc_pct(&state, &cfg, now, 7.0).unwrap_or(7.0)), &f["minSocPct7"]);
        let node_eb = &f["energyBalanceBattery"];
        match p.planning_battery() {
            Some(b) => {
                let rust = json!({
                    "capacityWh": n(b.capacity_wh), "socPct": n(b.soc_pct), "minSocPct": n(b.min_soc_pct),
                    "deviceMinSocPct": n(b.device_min_soc_pct), "floorBufferPct": n(b.floor_buffer_pct),
                });
                chk("energyBalanceBattery", rust, node_eb);
            }
            // Ohne Sungrow keine eigene Sicht (den Victron-Fall rechnet ein anderer Anbieter, Mehr-GX liefert `dvhub-grid`).
            None => assert!(node_eb.get("deviceMinSocPct").is_none(), "{name}: Sungrow-Sicht fehlt"),
        }
    }
    assert!(fehler.is_empty(), "{} Abweichungen:\n{}", fehler.len(), fehler.join("\n"));
}

#[test]
fn ohne_sungrow_rueckfall_auf_mehr_gx_sicht() {
    struct Mg;
    impl PlanningBatteryView for Mg {
        fn planning_battery(&self) -> Option<dvhub_core::ports::PlanningBattery> {
            Some(dvhub_core::ports::PlanningBattery { capacity_wh: Some(1.0), ..Default::default() })
        }
    }
    let f = gold().into_iter().find(|f| f["name"] == "victron").expect("Fall");
    let (_, _, mut p) = fall(&f);
    p.fallback = Some(Arc::new(Mg));
    assert_eq!(p.planning_battery().and_then(|b| b.capacity_wh), Some(1.0));
    // Mit Sungrow gilt die Sungrow-Sicht, nicht der Rückfall.
    let f = gold().into_iter().find(|f| f["name"] == "master_allein").expect("Fall");
    let (_, _, mut p) = fall(&f);
    p.fallback = Some(Arc::new(Mg));
    assert_eq!(p.planning_battery().and_then(|b| b.capacity_wh), Some(25_600.0));
}
