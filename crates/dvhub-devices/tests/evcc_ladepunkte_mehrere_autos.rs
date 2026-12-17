//! `derive_loadpoints`: Akkugröße und Planzeit nur, wenn evcc sie meldet (mehrere Autos, MEHRERE-AUTOS.md).
#![allow(clippy::unwrap_used)]
use dvhub_devices::evcc_integration::derive_loadpoints;
use serde_json::json;

#[test]
fn ohne_angaben_bleibt_die_ausgabe_wie_in_node() {
    let l = derive_loadpoints(&json!({"loadpoints": [{"connected": true, "vehicleSoc": 40}]}));
    assert!(l[0].get("vehicleCapacityWh").is_none());
    assert!(l[0].get("planTimeAt").is_none());
}

#[test]
fn akkugroesse_und_planzeit_aus_evcc() {
    let st = json!({
    "vehicles": {"golf": {"capacity": 58.5}},
    "loadpoints": [
        {"vehicleName": "golf", "connected": true, "effectivePlanTime": "2026-12-14T06:30:00Z"},
        {"vehicleCapacity": 77, "planTime": "0001-01-01T00:00:00Z"}
    ]});
    let l = derive_loadpoints(&st);
    assert_eq!(l[0]["vehicleCapacityWh"], json!(58500));
    assert_eq!(l[0]["planTimeAt"], json!("2026-12-14T06:30:00Z"));
    assert_eq!(l[1]["vehicleCapacityWh"], json!(77000));
    assert!(l[1].get("planTimeAt").is_none(), "evcc-Nullzeit ist keine Planzeit");
}

/// Ziel der evcc-Planung (dvhub#34): `effectivePlanSoc`, sonst `planSoc`; nur zusammen mit einer Planzeit.
#[test]
fn planziel_aus_evcc_nur_mit_planzeit() {
    let st = json!({"loadpoints": [
        {"effectivePlanTime": "2026-12-14T06:30:00Z", "effectivePlanSoc": 70, "planSoc": 50, "limitSoc": 90},
        {"planTime": "2026-12-14T06:30:00Z", "planSoc": 60},
        {"effectivePlanSoc": 70},
        {"effectivePlanTime": "2026-12-14T06:30:00Z", "effectivePlanSoc": 0}
    ]});
    let l = derive_loadpoints(&st);
    assert_eq!(l[0]["planSocPct"], json!(70));
    assert_eq!(l[0]["limitSocPct"], json!(90), "Ladegrenze bleibt eigenes Feld");
    assert_eq!(l[1]["planSocPct"], json!(60));
    assert!(l[2].get("planSocPct").is_none(), "ohne Planzeit kein Planziel");
    assert!(l[3].get("planSocPct").is_none(), "0 % ist kein Ziel");
}
