//! `services/energy-balance-battery.js` @ 84694cce (eine Anlage, kein Sungrow) gegen Rust.

use dvhub_read::energy_balance_battery::{energy_balance_battery, needs_planning_view};
use serde_json::{Value, json};

#[test]
fn kachel_akku_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/energy_balance_battery.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let cases = d["cases"].as_array().expect("c");
    assert!(cases.len() >= 400);
    for c in cases {
        let cfg = (!c["cfg"].is_null()).then_some(&c["cfg"]);
        let got = energy_balance_battery(cfg, &c["victron"], None).unwrap_or(Value::Null);
        let same = |a: &Value, b: &Value| {
            a.as_object().zip(b.as_object()).is_some_and(|(x, y)| {
                x.len() == y.len()
                    && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| v.as_f64() == w.as_f64() && v.is_null() == w.is_null()))
            })
        };
        assert!(got == c["out"] || same(&got, &c["out"]), "{} {}: node {} / rust {got}", c["cfg"], c["victron"], c["out"]);
    }
}

/// Zweite GX (`energyBalanceBattery` @84694cce): ohne Hauptkapazität nur die Hauptanlage; mit Kapazität die
/// Planungssicht (Port) – ohne Sicht `null`. Sungrow bleibt offen (Herkunftsfelder, O-P05-2).
#[test]
fn zweite_gx_ueber_planungssicht() {
    use dvhub_core::ports::PlanningBattery;
    let v = json!({ "soc": 61.5, "minSocPct": 12 });
    let ohne = json!({ "multiGx": { "enabled": true }, "optimizer": { "hardFloorSocPct": 15 } });
    let pb = PlanningBattery { capacity_wh: Some(30000.0), soc_pct: Some(55.0), min_soc_pct: Some(14.0), ..Default::default() };
    assert_eq!(energy_balance_battery(Some(&ohne), &v, Some(pb)), Some(json!({ "capacityWh": null, "socPct": 61.5, "minSocPct": 15.0 })));
    let mit = json!({ "multiGx": { "enabled": true }, "optimizer": { "batteryCapacityWh": 20000 } });
    assert_eq!(energy_balance_battery(Some(&mit), &v, Some(pb)), Some(json!({ "capacityWh": 30000.0, "socPct": 55.0, "minSocPct": 14.0 })));
    assert_eq!(energy_balance_battery(Some(&mit), &v, None), None);
    let null_cap = PlanningBattery { capacity_wh: Some(0.0), soc_pct: None, min_soc_pct: Some(f64::NAN), ..Default::default() };
    assert_eq!(
        energy_balance_battery(Some(&mit), &v, Some(null_cap)),
        Some(json!({ "capacityWh": null, "socPct": null, "minSocPct": null }))
    );
    // Ohne zweite GX bleibt die Planungssicht unbeachtet.
    let einzeln = json!({ "optimizer": { "batteryCapacityWh": 20000 } });
    assert_eq!(
        energy_balance_battery(Some(&einzeln), &v, Some(pb)),
        Some(json!({ "capacityWh": 20000.0, "socPct": 61.5, "minSocPct": 12.0 }))
    );
}

#[test]
fn sungrow_und_zweite_gx_offen() {
    assert!(needs_planning_view(&json!({ "manufacturer": "sungrow" }), &json!({})));
    assert!(needs_planning_view(&json!({ "identify": { "kind": "sungrow" } }), &json!({})));
    assert!(needs_planning_view(&json!({}), &json!({ "device": { "vendor": "sungrow" } })));
    assert!(needs_planning_view(&json!({ "multiGx": { "enabled": true } }), &json!({})));
    assert_eq!(energy_balance_battery(Some(&json!({ "manufacturer": "sungrow" })), &json!({}), None), None);
}

/// Sungrow (`planningSocFloorParts`): Herkunft immer dabei – ohne Hauptkapazität mit den Werten der Hauptanlage, mit
/// Kapazität mit der Planungssicht (`dvhub-sungrow`).
#[test]
fn sungrow_mit_herkunft() {
    use dvhub_core::ports::PlanningBattery;
    let v = json!({ "soc": 40, "minSocPct": 10, "device": { "vendor": "sungrow" } });
    let pb = PlanningBattery {
        capacity_wh: Some(25600.0),
        soc_pct: Some(42.0),
        min_soc_pct: Some(13.0),
        device_min_soc_pct: Some(11.0),
        floor_buffer_pct: Some(2.0),
    };
    let ohne = json!({ "optimizer": { "hardFloorSocPct": 8 } });
    assert_eq!(
        energy_balance_battery(Some(&ohne), &v, Some(pb)),
        Some(json!({ "capacityWh": null, "socPct": 40.0, "minSocPct": 10.0, "deviceMinSocPct": 11.0, "floorBufferPct": 2.0 }))
    );
    let mit = json!({ "manufacturer": "sungrow", "optimizer": { "batteryCapacityWh": 25600 } });
    let kein_geraet = PlanningBattery { device_min_soc_pct: None, ..pb };
    assert_eq!(
        energy_balance_battery(Some(&mit), &v, Some(kein_geraet)),
        Some(json!({ "capacityWh": 25600.0, "socPct": 42.0, "minSocPct": 13.0, "deviceMinSocPct": null, "floorBufferPct": 2.0 }))
    );
    assert_eq!(energy_balance_battery(Some(&ohne), &v, None), None, "ohne Planungssicht keine Herkunft");
    // Victron ohne zweite GX: keine Herkunftsfelder, auch wenn der Port welche hätte.
    let victron = json!({ "soc": 40, "minSocPct": 10 });
    assert_eq!(
        energy_balance_battery(Some(&ohne), &victron, Some(pb)),
        Some(json!({ "capacityWh": null, "socPct": 40.0, "minSocPct": 10.0 }))
    );
}
