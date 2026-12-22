//! Mehrere E-Autos: Die Anfrage, die DVhub an OHMRAKEL stellt, trägt für beide Autos `max_electric_vehicles`, je Auto ein
//! Gerät mit eigenem Profil und je Slot `available` (vehicle_available) aus Abfahrt und Rückkehr (Wochenplan). Der echte Weg:
//! Config → Abgleich (`OhmConfigSync::run`, echte Bausteine von `dvhub_ev` hinter den Ports) → Aufgabe der Engine.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use dvhub_core::ports::{LicenseStatus, LicenseView, VehicleView};
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_optimizer::eos_config_sync::OhmConfigSync;
use dvhub_optimizer::ohm_engine::OhmEngine;
use serde_json::{Map, Value, json};

/// 2026-12-14 (Montag) 05:00 Berlin = 04:00Z.
const NOW_MS: i64 = 1_797_220_800_000;

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}

struct Lps;
impl VehicleView for Lps {
    fn evcc_loadpoints(&self) -> Option<Value> {
        Some(json!([
            {"id": 1, "connected": true, "vehicleSocPct": 40, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3},
            {"id": 2, "connected": true, "vehicleSocPct": 35, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3,
             "vehicleCapacityWh": 40000}
        ]))
    }
}

fn week(dep: &str, home: &str, min: u32) -> Value {
    Value::Array(
        (1..=5)
            .map(|d| json!({"day": d, "departure": dep, "minSocPct": min, "tripSocPct": 10, "homeFrom": home, "homeFromPrevDay": true}))
            .collect(),
    )
}

fn setup(cars: Value) -> (Ctx, Arc<OhmEngine>, OhmConfigSync) {
    let dir = std::env::temp_dir().join(format!("dvhub-autos-abwesend-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = json!({
        "timeZone": "Europe/Berlin", "manufacturer": "victron", "wallbox": {"type": "evcc"},
        "optimizer": {
            "enabled": true, "eosProxy": {"enabled": true}, "primarySource": "eos", "eosOptimizeEv": true,
            "batteryCapacityWh": 77000, "maxChargeW": 24000, "maxDischargeW": 24000, "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 5, "maxSocPct": 100, "eosOptimizationIntervalSec": 900, "inverterMaxPowerW": 27000,
            "tariff": {"feedInMode": "spot"}, "allowGridDischarge": true,
            "evSocSource": "evcc", "evEvccLoadpoint": 1, "evCapacityWh": 60000, "evMaxChargeW": 11000, "evMinSocPct": 70,
            "evDepartureEnabled": true, "evWeeklyDepartures": week("07:00", "17:30", 80),
            "evCars": cars,
        },
    });
    let mut ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    ctx.ports.vehicle_view.install(Arc::new(Lps));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"soc": 50}));
    let _ = dvhub_ev::services(&ctx);
    let engine = Arc::new(OhmEngine::new(NOW_MS));
    let sync = OhmConfigSync::new(ctx.clone(), engine.clone());
    (ctx, engine, sync)
}

fn feed(engine: &OhmEngine) {
    let mut rows: std::collections::BTreeMap<i64, Map<String, Value>> = Default::default();
    let origin = NOW_MS / 1000 - 6 * 3600;
    for i in 0..400i64 {
        let row = rows.entry((origin + i * 900) * 1000).or_default();
        row.insert("pvforecast_ac_power".into(), json!(0.0));
        row.insert("loadforecast_power_w".into(), json!(500.0));
        row.insert("elecprice_marketprice_wh".into(), json!(0.0003));
        row.insert("feed_in_tariff_wh".into(), json!(0.0001));
    }
    let data: Map<String, Value> = rows.into_iter().map(|(ms, row)| (dvhub_optimizer::jsdate::iso(ms), Value::Object(row))).collect();
    let r = engine.handle("PUT", "/v1/prediction/import/LoadImport?force_enable=true", Some(json!({"data": data})), NOW_MS);
    assert_eq!(r.status, 200, "Prognose-Import: {:?}", r.body);
}

/// Mitte des Slots liegt in [von, bis) → Auto weg.
fn expected(grid: &dvhub_optimizer::ohm_engine::resolve::TimeGrid, n: usize, dep_ms: f64, ret_ms: f64) -> Vec<bool> {
    (0..n)
        .map(|i| {
            let mid = (grid.slot_start_s(i as i64) as f64 + grid.interval as f64 / 2.0) * 1000.0;
            !(mid >= dep_ms && mid < ret_ms)
        })
        .collect()
}

#[test]
fn abfahrt_und_rueckkehr_kommen_als_abwesenheits_slots_an() {
    // Auto 1: Mo–Fr 07:00 weg, ab 17:30 zurück; Auto 2 (Ladepunkt 2): eigener Wochenplan 08:00 bis 15:00.
    let (_ctx, engine, sync) = setup(json!([{"loadpoint": 2, "evCapacityWh": 40000, "evMaxChargeW": 11000, "evMinSocPct": 60,
        "evDepartureEnabled": true, "evWeeklyDepartures": week("08:00", "15:00", 70)}]));
    let out = sync.run();
    assert_eq!(out["ok"], json!(true), "Abgleich: {out}");
    feed(&engine);
    let soc: Map<String, Value> = serde_json::from_value(json!({"battery1": 50, "ev11": 40, "ev22": 35})).unwrap();
    let task = engine.task(&soc, NOW_MS).unwrap_or_else(|e| panic!("Aufgabe: {e:?}"));
    assert_eq!(task.vehicle_ids, vec!["ev11", "ev22"], "beide Autos in der Anfrage");
    let cfg = engine.effective_config();
    assert_eq!(cfg["devices"]["max_electric_vehicles"], json!(2), "max_electric_vehicles = Zahl der Autos");
    let vehicles = task.kernel["problem"]["vehicles"].as_array().expect("Fahrzeuge im Kern").clone();
    assert_eq!(vehicles.len(), 2);
    let slots = |v: &Value| -> Vec<bool> {
        v["available"].as_array().unwrap_or_else(|| panic!("keine available-Liste: {v}")).iter().map(|b| b.as_bool().unwrap()).collect()
    };
    let n = task.grid.control;
    // Montag 2026-12-14: 07:00 Berlin = 06:00Z, 17:30 = 16:30Z; Auto 2: 08:00 = 07:00Z bis 15:00 = 14:00Z.
    let (a1, a2) = (slots(&vehicles[0]), slots(&vehicles[1]));
    assert_eq!(a1, expected(&task.grid, n, 1_797_228_000_000.0, 1_797_265_800_000.0), "Auto 1");
    assert_eq!(a2, expected(&task.grid, n, 1_797_231_600_000.0, 1_797_256_800_000.0), "Auto 2");
    assert!(a1.iter().any(|b| !b) && a1.iter().any(|b| *b), "Auto 1 ist teils weg, teils da");
    assert!(a2.iter().any(|b| !b), "Auto 2 hat Abwesenheits-Slots");
    assert_ne!(a1, a2, "die Autos haben verschiedene Zeiten");
}

#[test]
fn ein_auto_ohne_evcars_bekommt_keine_available_liste() {
    let (_ctx, engine, sync) = setup(json!([]));
    let out = sync.run();
    assert_eq!(out["ok"], json!(true), "Abgleich: {out}");
    feed(&engine);
    let soc: Map<String, Value> = serde_json::from_value(json!({"battery1": 50, "ev11": 40})).unwrap();
    let task = engine.task(&soc, NOW_MS).unwrap_or_else(|e| panic!("Aufgabe: {e:?}"));
    assert_eq!(task.vehicle_ids, vec!["ev11"]);
    assert!(task.kernel["problem"]["vehicles"][0].get("available").is_none_or(Value::is_null), "ein Auto rechnet wie bisher");
}
