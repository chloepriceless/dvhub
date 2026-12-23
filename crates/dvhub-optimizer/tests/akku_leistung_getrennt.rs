//! T16-1/T7-2 (Review 21.12.2026, A-P09-56): Lade- und Entladeleistung des Akkus gehen getrennt an den Rechenkern, und der Plan
//! hält beide ein. Anlage der Eigentümerin: 24 kW Laden, 27 kW Entladen, 28 kW Bezug.
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_config_sync::{SyncInput, build_genetic_sync_tasks, build_ohm_sync_tasks};
use dvhub_optimizer::eos_run::{EosRunState, ForecastInput, convert_eos_plan_to_slots, run_ohm};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use serde_json::{Value, json};
use std::sync::Arc;

const DAY0: i64 = 1_796_770_800_000; // 09.12.2026 00:00 Berlin
const HOUR: i64 = 3_600_000;

fn cfg(charge: Value, discharge: Value) -> Value {
    json!({
        "updateChannel": "dev",
        "timeZone": "Europe/Berlin",
        "manufacturer": "victron",
        "optimizer": {
            "eosProxy": {"enabled": true}, "primarySource": "eos",
            "batteryCapacityWh": 77000, "maxChargeW": charge, "maxDischargeW": discharge, "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 5, "maxSocPct": 100, "allowGridDischarge": true, "allowGridCharge": true, "gridChargeWithoutMispel": true,
            "eosOptimizationIntervalSec": 900, "inverterMaxPowerW": 30000, "ruleHorizonHours": 24,
            "tariff": {"feedInMode": "spot"},
        },
        "gridConnection": {"limitKw": 28},
        "peakShaving": {"enabled": true, "gridImportLimitW": 28000},
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 0}},
    })
}

fn tasks(cfg: &Value, genetic: bool) -> Vec<Value> {
    let state = json!({});
    let inp = SyncInput {
        cfg,
        plan_cfg: cfg,
        state: &state,
        now_ms: DAY0 as f64,
        peak_shaving_target_w: None,
        grid_share_locked: false,
        inverter_curve: None,
        charge_curve: None,
        vehicles: None,
        planning_min_soc: None,
        home_appliances: &[],
    };
    if genetic { build_genetic_sync_tasks(&inp, &mut None) } else { build_ohm_sync_tasks(&inp, &mut None) }
}

fn body(tasks: &[Value], section: &str) -> Value {
    tasks.iter().find(|t| t["section"] == section).unwrap()["body"].clone()
}

#[test]
fn laden_und_entladen_getrennt() {
    for (charge, discharge, want) in [
        (json!(24000), json!(27000), (24000, 27000)),
        (json!(5000), json!(10000), (5000, 10000)),
        (json!(10000), json!(5000), (10000, 5000)),
        // Nur eine der beiden Zahlen eingetragen: Sie gilt für beides. Keine: 5 kW wie bisher.
        (json!(0), json!(6000), (6000, 6000)),
        (json!(6000), json!(0), (6000, 6000)),
        (json!(0), Value::Null, (5000, 5000)),
        // Manche Hersteller speichern die Entladeleistung negativ.
        (json!(5000), json!(-9000), (5000, 9000)),
    ] {
        let t = tasks(&cfg(charge.clone(), discharge.clone()), false);
        let adj = body(&t, "devices/batteries")["battery1"]["profile_adjustment"].clone();
        let got = (adj["max_charge_power_w"].clone(), adj["max_discharge_power_w"].clone());
        assert_eq!(got, (json!(want.0), json!(want.1)), "Gerät bei {charge}/{discharge}");
        let p = body(&t, &format!("profile/battery/{}", dvhub_optimizer::eos_ohmrakel::OHM_BATTERY_PROFILE));
        assert_eq!(p["charge_limit_crate"]["values"], json!([[want.0, want.0], [want.0, want.0]]), "{charge}/{discharge}");
        assert_eq!(p["discharge_limit_crate"]["values"], json!([[want.1, want.1], [want.1, want.1]]), "{charge}/{discharge}");
        // E-8: Der Zeitplan rechnet die Faktoren mit denselben Leistungen in Watt um.
        let at = |h: i64, mode: &str| {
            json!({"type": "FRBCInstruction", "actuator_id": "battery1", "operation_mode_id": mode,
            "operation_mode_factor": 1.0, "execution_time": dvhub_optimizer::jsdate::iso(DAY0 + h * HOUR)})
        };
        let plan = [at(0, "GRID_SUPPORT_IMPORT"), at(1, "GRID_SUPPORT_EXPORT")];
        let slots = convert_eos_plan_to_slots(&plan, &cfg(charge.clone(), discharge.clone()), None, None);
        let watts = (slots[0]["powerW"].as_f64(), slots[4]["powerW"].as_f64());
        assert_eq!(watts, (Some(f64::from(want.0)), Some(-f64::from(want.1))), "Zeitplan bei {charge}/{discharge}");
    }
}

/// GENETIC kennt nur eine Akku-Leistung; dort bleibt es bei der Entladeleistung und den bisherigen Feldern.
#[test]
fn genetic_unveraendert() {
    let b = body(&tasks(&cfg(json!(24000), json!(27000)), true), "devices/batteries")["battery1"].clone();
    assert_eq!(b["max_charge_power_w"], json!(27000));
    assert!(b.get("max_discharge_power_w").is_none(), "{b}");
}

/// Eine sehr günstige Stunde, eine mit viel Sonne und eine sehr teure: Der Plan lädt und entlädt mit voller Leistung, aber nie darüber.
#[tokio::test]
async fn plan_haelt_lade_entlade_und_netzgrenze_ein() {
    for (charge, discharge) in [(24_000.0, 27_000.0), (10_000.0, 25_000.0), (25_000.0, 10_000.0)] {
        let dir = std::env::temp_dir().join(format!("dvhub-akku-{}-{charge}", std::process::id()));
        let mut c = dvhub_core::empty_config(dir.join("config.json"));
        c.effective_config = cfg(json!(charge), json!(discharge));
        let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(DAY0)), Paths::for_tests(dir));
        let svc = Arc::new(OptimizerService::new());
        Arc::new(OptimizerHandle(svc.clone())).start(ctx).await.unwrap();
        let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
        for quarter in 0..5 * 96 {
            let t = DAY0 + quarter * HOUR / 4;
            let h = (quarter as f64 / 4.0).rem_euclid(24.0);
            let ct = if (3.0..4.0).contains(&h) {
                1.0
            } else if (18.0..19.0).contains(&h) {
                60.0
            } else {
                25.0
            };
            // Mittags mehr Sonne, als der Akku aufnehmen darf, bei Einspeisung fast ohne Wert.
            let noon = (12.0..13.0).contains(&h);
            let ct = if noon { 2.0 } else { ct };
            f.pv_w.push((t, if noon { 40_000.0 } else { 0.0 }));
            f.load_w.push((t, 1000.0));
            f.price_eur_per_wh.push((t, ct / 100_000.0));
            f.feed_in_eur_per_wh.push((t, (ct - 0.5) / 100_000.0));
        }
        let sync = svc.config_sync.lock().unwrap().clone().unwrap();
        run_ohm(&sync, &f, 20.0, &mut EosRunState::default()).unwrap();
        assert_eq!(sync.verify(None), Vec::<Value>::new(), "Abgleich: gesendet und wirksam stimmen überein");
        let engine = svc.engine.lock().unwrap().clone().unwrap();
        let get = |p: &str| engine.handle("GET", p, None, DAY0).body.unwrap();
        let sol = get("/v1/energy-management/optimization/solution");
        let rows: Vec<&Value> = sol["solution"]["data"].as_object().unwrap().values().collect();
        let n = |r: &Value, k: &str| r[k].as_f64().unwrap();
        // Speicherhub je Slot als Leistung an den Zellen [W].
        let hub: Vec<f64> =
            rows.windows(2).map(|w| (n(w[1], "battery1_soc_factor") - n(w[0], "battery1_soc_factor")) * 77_000.0 * 4.0).collect();
        let import = rows.iter().map(|r| n(r, "grid_consumption_energy_wh") * 4.0).fold(0.0, f64::max);
        let (up, down) = (hub.iter().copied().fold(0.0, f64::max), -hub.iter().copied().fold(0.0, f64::min));
        println!("{charge}/{discharge}: Laden bis {up:.0} W, Entladen bis {down:.0} W, Bezug bis {import:.0} W");
        assert!(up <= charge + 1.0, "{charge}/{discharge}: lädt mit {up} W");
        assert!(down <= discharge / 0.9 + 1.0, "{charge}/{discharge}: entlädt mit {down} W");
        assert!(import <= 28_000.0 + 1.0, "{charge}/{discharge}: Bezug {import} W");
        // Und beide Richtungen werden ausgenutzt.
        assert!(up > charge * 0.8, "{charge}/{discharge}: lädt nur mit {up} W");
        assert!(down > discharge * 0.95, "{charge}/{discharge}: entlädt nur mit {down} W");
    }
}

/// Gegenprüfung P2-2: Ohne Erlaubnis „Akku ins Netz“ bleibt die PV-Vermarktung: Morgens bei hohem Preis geht die PV ins Netz statt in
/// den Akku, bei negativem Preis gar nicht. Nur der Akku verkauft nichts.
#[tokio::test]
async fn pv_vermarktung_ohne_akku_verkauf() {
    let mut results = Vec::new();
    for allow in [true, false] {
        let dir = std::env::temp_dir().join(format!("dvhub-pv-verkauf-{}-{allow}", std::process::id()));
        let mut c = dvhub_core::empty_config(dir.join("config.json"));
        c.effective_config = cfg(json!(24000), json!(27000));
        c.effective_config["optimizer"]["allowGridDischarge"] = json!(allow);
        let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(DAY0)), Paths::for_tests(dir));
        let svc = Arc::new(OptimizerService::new());
        Arc::new(OptimizerHandle(svc.clone())).start(ctx).await.unwrap();
        let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
        for quarter in 0..5 * 96 {
            let t = DAY0 + quarter * HOUR / 4;
            let h = (quarter as f64 / 4.0).rem_euclid(24.0);
            // Vormittag teuer, danach viel Sonne bei kleinem, dann negativem Preis, abends teuer.
            let ct = match h {
                h if (8.0..10.0).contains(&h) => 30.0,
                h if (10.0..13.0).contains(&h) => 2.0,
                h if (13.0..15.0).contains(&h) => -5.0,
                h if (18.0..20.0).contains(&h) => 45.0,
                _ => 12.0,
            };
            f.pv_w.push((t, if (8.0..15.0).contains(&h) { 20_000.0 } else { 0.0 }));
            f.load_w.push((t, 1000.0));
            f.price_eur_per_wh.push((t, (ct + 15.0) / 100_000.0));
            f.feed_in_eur_per_wh.push((t, ct / 100_000.0));
        }
        let sync = svc.config_sync.lock().unwrap().clone().unwrap();
        run_ohm(&sync, &f, 5.0, &mut EosRunState::default()).unwrap();
        assert_eq!(sync.verify(None), Vec::<Value>::new());
        let engine = svc.engine.lock().unwrap().clone().unwrap();
        let sol = engine.handle("GET", "/v1/energy-management/optimization/solution", None, DAY0).body.unwrap();
        let rows: Vec<Value> = sol["solution"]["data"].as_object().unwrap().values().cloned().collect();
        let feed = |from: usize, to: usize| -> f64 {
            rows[from * 4..to * 4].iter().map(|r| r["grid_feedin_energy_wh"].as_f64().unwrap()).sum::<f64>() / 1000.0
        };
        let got = (feed(8, 10), feed(13, 15), feed(18, 20));
        println!("Akku-Verkauf {allow}: Einspeisung 8–10 Uhr {:.1}, 13–15 Uhr {:.1}, 18–20 Uhr {:.1} kWh", got.0, got.1, got.2);
        assert!(got.0 > 37.0, "{allow}: PV geht bei 30 ct ins Netz: {got:?}");
        assert!(got.1 < 0.01, "{allow}: bei negativem Preis keine Einspeisung: {got:?}");
        results.push(got.2);
    }
    assert!(results[0] > 20.0, "mit Erlaubnis verkauft der Akku abends: {results:?}");
    assert!(results[1] < 0.01, "ohne Erlaubnis nicht: {results:?}");
}
