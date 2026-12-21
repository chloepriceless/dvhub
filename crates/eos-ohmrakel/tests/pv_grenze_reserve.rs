//! Verzahnung von PV-Ladegrenze (EOS v0.4.2, #1692) und weicher Reserve (#1689, A-P09-46) (Codex 0.4.2 gesamt, P2 A).
//! Python hat die Reserve in v0.4.2 nicht; die Regeln hier sind unsere: Reserve-Code ändert an einer Akku-Aktion nur die
//! Entladeentscheidung (`open_discharge`). PV-Geber mit PV-Ladegrenze (mehrere Akkus) gibt es nicht: DVhub schickt EOS genau einen Akku
//! (`adapter_supports_pv_charge_limit` nur dann, docs/abweichungen/P09.md).
#![allow(clippy::unwrap_used)]

use eos_ohmrakel::devices::inverter::InverterParams;
use eos_ohmrakel::devices::storage::StorageParams;
use eos_ohmrakel::kernel::problem::{GridConnection, Plan, PlanningProblem};
use eos_ohmrakel::objective::{Objective, ObjectiveSettings};
use eos_ohmrakel::search::actions::{open_discharge, release_reserve};
use eos_ohmrakel::search::discharge_allowed::reserve_discharge_allowed;
use eos_ohmrakel::search::settings::SearchSettings;
use eos_ohmrakel::softreserve::{SoftOccurrence, SoftReserve};

fn unit(capacity_wh: f64, start_pct: f64, rate_w: f64) -> StorageParams {
    StorageParams {
        capacity_wh,
        initial_soc_pct: start_pct,
        min_soc_pct: 0.0,
        max_charge_power_w: rate_w,
        max_discharge_power_w: rate_w,
        charge_rates: vec![0.0, 0.25, 0.5, 0.75, 1.0],
        ..StorageParams::default()
    }
}

fn soft(reserves: Vec<Option<SoftReserve>>) -> ObjectiveSettings {
    ObjectiveSettings { soft_reserves: reserves, ..ObjectiveSettings::default() }
}

fn reserve(value: f64, first: usize, floor: Vec<f64>) -> Option<SoftReserve> {
    Some(SoftReserve {
        occurrences: vec![SoftOccurrence { first, floor_pct: floor }],
        value_eur_per_kwh: value,
        max_charge_price_eur_per_kwh: None,
    })
}

/// Codex P2 (Reserve-Nachspiel): 5 kWh Überschuss in einer Stunde, Lader 4 kW, Einspeisegrenze 3 kW. Der Plan lädt mit Obergrenze
/// 0,5 (2 kWh) und hält sonst. Entladen allein ändert nichts; die Prüfung darf die Obergrenze nicht auf 1 (4 kWh) setzen und damit
/// 2 kWh Einspeisung verlieren.
fn surplus_problem() -> PlanningProblem {
    PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: vec![5000.0, 0.0],
        load_wh: vec![0.0, 0.0],
        import_price_per_wh: vec![0.3e-3; 2],
        feed_in_tariff_per_wh: vec![0.08e-3; 2],
        batteries: vec![unit(10_000.0, 0.0, 4000.0)],
        inverters: vec![InverterParams { max_power_w: 10_000.0, ..InverterParams::default() }],
        grid: GridConnection { import_limit_w: None, export_limit_w: Some(3000.0) },
        ..PlanningProblem::default()
    }
    .validated()
    .unwrap()
}

fn limitable() -> SearchSettings {
    SearchSettings { battery_pv_limitable: vec![true], ..SearchSettings::default() }
}

#[test]
fn entladetest_behaelt_die_pv_obergrenze() {
    let p = surplus_problem();
    let objective = Objective::new(&p, Some(soft(vec![reserve(0.2, 0, vec![0.0; 3])]))).unwrap();
    let mut plan = Plan::idle(&p);
    plan.battery_discharge_limit.data.fill(0.0);
    plan.battery_pv_charge[(0, 0)] = 0.5;
    let slots = reserve_discharge_allowed(&p, &objective, &plan, &limitable(), 0).unwrap().unwrap();
    // Ohne PV-Grenze im Entladetest ändert Entladen im Sonnenslot nichts: Es gibt nichts zu entladen.
    assert!(slots.discharge_allowed[0], "{slots:?}");
}

/// Fallklasse: Das Reserve-Nachspiel (`release_reserve`) ändert nie die PV-Obergrenze eines begrenzbaren Akkus, und `open_discharge`
/// ändert nur die Entladegrenze des einen Slots (bei begrenzbarem Akku auch PV nicht, sonst PV auf 1 wie in Python).
#[test]
fn nachspiel_aendert_nie_die_pv_obergrenze() {
    let p = surplus_problem();
    let mut seed = 12345_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as f64 / (1_u64 << 31) as f64
    };
    for case in 0..200 {
        let mut plan = Plan::idle(&p);
        for slot in 0..2 {
            plan.battery_pv_charge[(0, slot)] = [0.0, 0.25, 0.5, 1.0][(next() * 4.0) as usize % 4];
            plan.battery_discharge_limit[(0, slot)] = if next() < 0.5 { 0.0 } else { 1.0 };
        }
        for settings in [limitable(), SearchSettings::default()] {
            let mut changed = plan.clone();
            open_discharge(&p, &settings, &mut changed, 0, 0, 1.0);
            assert_eq!(changed.battery_discharge_limit[(0, 0)], 1.0);
            assert_eq!(changed.battery_discharge_limit[(0, 1)], plan.battery_discharge_limit[(0, 1)]);
            assert_eq!(changed.battery_pv_charge[(0, 1)], plan.battery_pv_charge[(0, 1)]);
            assert_eq!(changed.battery_grid_charge, plan.battery_grid_charge);
            assert_eq!(changed.battery_export, plan.battery_export);
            if settings.pv_limitable_of(0) {
                assert_eq!(changed.battery_pv_charge[(0, 0)], plan.battery_pv_charge[(0, 0)], "Fall {case}");
            } else {
                assert_eq!(changed.battery_pv_charge[(0, 0)], 1.0);
            }
        }
        // Mit festem Reserveboden: freigegebene Slots behalten ihre PV-Obergrenze.
        let mut floored = p.clone();
        floored.batteries[0].discharge_floor_pct = Some(vec![20.0; 2]);
        floored.batteries[0].initial_soc_pct = 50.0;
        let floored = floored.validated().unwrap();
        let released = release_reserve(&floored, &plan, &limitable(), None).unwrap();
        assert_eq!(released.battery_pv_charge, plan.battery_pv_charge, "Fall {case}");
    }
}
