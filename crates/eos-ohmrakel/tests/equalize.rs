//! Gleichmäßiges Netzladen bei fast gleichen Preisen (Zusatz DVhub, nach der Suche).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use eos_ohmrakel::devices::inverter::InverterParams;
use eos_ohmrakel::devices::storage::StorageParams;
use eos_ohmrakel::kernel::problem::{GridConnection, Plan, PlanningProblem};
use eos_ohmrakel::kernel::simulate::{SimulationResult, simulate};
use eos_ohmrakel::objective::{Objective, ObjectiveBreakdown, ObjectiveSettings, ReserveTargets};
use eos_ohmrakel::search::checks::check_plan;
use eos_ohmrakel::search::discharge_allowed::reserve_discharge_allowed;
use eos_ohmrakel::search::equalize::{MAX_SIMULATIONS, equalize_counted, equalize_grid_charge, equalize_limited};
use eos_ohmrakel::search::settings::SearchSettings;
use eos_ohmrakel::softreserve::{SoftOccurrence, SoftReserve};
use serde_json::Value;

const RATED_W: f64 = 24_000.0;
const CAPACITY_WH: f64 = 77_000.0;

/// Christins Morgen (Lauf 18.12.2026 04:00): 77 kWh, 24 kW Netzladen in Stufen zu 2,4 kW, 28 kW Bezugsgrenze.
fn morning() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/testdata/netzladen-2026-12-18.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}
fn list(v: &Value, key: &str) -> Vec<f64> {
    v[key].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

fn site(prices_ct: &[f64], load_wh: &[f64], pv_wh: &[f64], soc_pct: f64, fraction: f64, import_limit_w: Option<f64>) -> PlanningProblem {
    let slots = prices_ct.len();
    PlanningProblem {
        slot_duration_h: 0.25,
        pv_wh: pv_wh.to_vec(),
        load_wh: load_wh.to_vec(),
        import_price_per_wh: prices_ct.iter().map(|ct| ct / 100_000.0).collect(),
        feed_in_tariff_per_wh: vec![0.07 / 1000.0; slots],
        batteries: vec![StorageParams {
            capacity_wh: CAPACITY_WH,
            initial_soc_pct: soc_pct,
            min_soc_pct: 5.0,
            charging_efficiency: 0.95,
            discharging_efficiency: 0.95,
            max_charge_power_w: RATED_W,
            max_discharge_power_w: RATED_W,
            charge_rates: (0..=10).map(|i| f64::from(i) / 10.0).collect(),
            ..StorageParams::default()
        }],
        inverters: vec![InverterParams { max_power_w: 30_000.0, max_ac_charge_power_w: Some(RATED_W), ..InverterParams::default() }],
        grid: GridConnection { import_limit_w, export_limit_w: None },
        first_slot_fraction: fraction,
        ..PlanningProblem::default()
    }
    .validated()
    .unwrap()
}

/// Plan aus Ladeleistung je Slot [W] und „gehalten“ (kein Entladen).
fn plan_of(p: &PlanningProblem, charge_w: &[f64], held: &[bool]) -> Plan {
    let mut plan = Plan::idle(p);
    for t in 0..p.slots() {
        plan.battery_grid_charge[(0, t)] = charge_w[t] / p.batteries[0].max_charge_power_w;
        plan.battery_discharge_limit[(0, t)] = if held[t] || charge_w[t] > 0.0 { 0.0 } else { 1.0 };
    }
    plan
}

/// Weiche Reserve 40 % von 06 bis 22 Uhr Ortszeit (Slot 8 bis 72 ab 04:00), 35 ct je fehlender kWh.
fn reserve_settings() -> ObjectiveSettings {
    ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 8, floor_pct: vec![40.0; 65] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    }
}

struct Run {
    sim: SimulationResult,
    value: ObjectiveBreakdown,
}
fn run(p: &PlanningProblem, objective: &Objective, plan: &Plan) -> Run {
    let sim = simulate(p, plan, 0, None, None).unwrap();
    let value = objective.evaluate(plan, &sim, None);
    Run { sim, value }
}
fn charge_kw(plan: &Plan, slots: std::ops::Range<usize>) -> Vec<f64> {
    slots.map(|t| (plan.battery_grid_charge[(0, t)] * RATED_W / 100.0).round() / 10.0).collect()
}
fn grid_charge_wh(r: &Run, slots: std::ops::Range<usize>) -> f64 {
    slots.map(|t| r.sim.battery_grid_charge_ac_wh[(0, t)]).sum()
}

fn christin() -> (PlanningProblem, Plan) {
    let m = morning();
    let p = site(
        &list(&m, "price_ct_kwh"),
        &list(&m, "load_wh"),
        &list(&m, "pv_wh"),
        m["initial_soc_pct"].as_f64().unwrap(),
        m["first_slot_fraction"].as_f64().unwrap(),
        Some(28_000.0),
    );
    let held: Vec<bool> = m["held"].as_array().unwrap().iter().map(|x| x.as_bool().unwrap()).collect();
    let plan = plan_of(&p, &list(&m, "grid_charge_w"), &held);
    (p, plan)
}

/// (1) Christins Morgen: 24 / 0 / 4,8 / 0 / 21,6 / 0 / 0 / 2,4 kW bei Preisen 33,11 … 33,64 ct. Danach gleichmäßig, derselbe
/// Ladestand um 06:00 (Beginn der Reserve), höchstens 0,5 ct je geladener kWh teurer.
#[test]
fn christins_morgen_wird_gleichmaessig() {
    let (p, plan) = christin();
    let objective = Objective::new(&p, Some(reserve_settings())).unwrap();
    let before = run(&p, &objective, &plan);
    assert_eq!(charge_kw(&plan, 0..8), vec![24.0, 0.0, 4.8, 0.0, 21.6, 0.0, 0.0, 2.4]);
    let (out, used) = equalize_counted(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap();
    eprintln!("Simulationen {used}");
    let out = out.expect("Der Plan wird geglättet");
    let after = run(&p, &objective, &out.plan);
    let kw = charge_kw(&out.plan, 0..16);
    eprintln!("vorher {:?}\nnachher {:?}", charge_kw(&plan, 0..16), kw);
    eprintln!("Kosten vorher {:.4} €, nachher {:.4} €", before.value.total_eur, after.value.total_eur);
    // 04:00 bis 05:30 (33,11 … 33,55 ct) bilden einen Block mit gleicher Leistung. 05:45 kostet 33,64 ct, 0,53 ct mehr als
    // 04:00: Es bleibt ein eigener Block und behält seine 2,4 kW.
    let block = &kw[..7];
    let (low, high) = block.iter().fold((f64::INFINITY, 0.0_f64), |(l, h), &w| (l.min(w), h.max(w)));
    assert!(low > 0.0 && high - low <= 2.4 + 1e-9, "eine Leistung im Block, höchstens eine Stufe Unterschied: {kw:?}");
    assert!(high <= 9.6, "keine Volllast mehr: {kw:?}");
    assert_eq!(kw[7], 2.4, "{kw:?}");
    assert!(kw[8..].iter().all(|&w| w == 0.0), "ab 06:00 kein Netzladen: {kw:?}");
    // Ladestand zu Beginn der Reserve (Slot 8 = 06:00) und am Ende des Laufs wie vorher.
    let soc = |r: &Run, t: usize| r.sim.soc_wh[(0, t)];
    assert!(soc(&after, 8) >= soc(&before, 8) - 1.0, "{} < {}", soc(&after, 8), soc(&before, 8));
    assert!((after.sim.final_soc_wh[0] - before.sim.final_soc_wh[0]).abs() < 0.01 * CAPACITY_WH);
    let energy_kwh = grid_charge_wh(&before, 0..16) / 1000.0;
    assert!(after.value.total_eur <= before.value.total_eur + 0.005 * energy_kwh + 1e-9);
    assert!((out.objective.total_eur - after.value.total_eur).abs() < 1e-9, "Zielwert passt zum Plan");
    assert!(after.value.reserve_penalty_eur <= before.value.reserve_penalty_eur + 1e-9, "Reserve nicht schlechter");
    assert!(check_plan(&p, &out.plan, None, None).unwrap().is_empty());
    // Nichts außer dem Netzladen: Entladen, PV-Laden und Pläne nach dem Fenster wie vorher.
    assert_eq!(out.plan.battery_pv_charge, plan.battery_pv_charge);
    assert_eq!(out.plan.battery_export, plan.battery_export);
    for t in 0..p.slots() {
        assert_eq!(out.plan.battery_discharge_limit[(0, t)] > 0.0, plan.battery_discharge_limit[(0, t)] > 0.0, "Entladen in Slot {t}");
    }
}

/// (2) Liegen die Preise weiter auseinander als die Schwelle, bleibt der Plan, wie er ist.
#[test]
fn preisunterschied_ueber_der_schwelle_bleibt() {
    let prices = [30.0, 31.0, 30.2, 31.2, 30.4, 40.0, 40.0, 40.0];
    let p = site(&prices, &[300.0; 8], &[0.0; 8], 20.0, 1.0, None);
    let plan = plan_of(&p, &[24_000.0, 0.0, 24_000.0, 0.0, 24_000.0, 0.0, 0.0, 0.0], &[true; 8]);
    let objective = Objective::new(&p, None).unwrap();
    assert!(equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().is_none());
    // Mit größerer Schwelle wird geglättet.
    let wide = equalize_grid_charge(&p, &objective, &plan, None, None, 1.5, 0.0).unwrap().expect("1,5 ct reicht");
    assert!(charge_kw(&wide.plan, 0..5).iter().all(|&w| w > 0.0 && w < 24.0), "{:?}", charge_kw(&wide.plan, 0..8));
}

/// (3) Netzgrenze und Reserve: Ein Slot mit hoher Last bekommt nur, was unter die Grenze passt; kein Slot überschreitet sie,
/// und die Reserve ab Slot 4 sieht denselben Ladestand.
#[test]
fn netzgrenze_und_reserve_bleiben() {
    let prices = [30.0, 30.1, 30.2, 30.1, 30.3, 30.2, 30.0, 38.0];
    let load = [400.0, 400.0, 2_000.0, 400.0, 400.0, 400.0, 400.0, 400.0];
    let limit = 12_000.0;
    let p = site(&prices, &load, &[0.0; 8], 20.0, 1.0, Some(limit));
    // 9,6 kW in Slot 0 und 1. In Slot 2 hat das Haus 8 kW: Unter 12 kW passen dort nur 2,4 kW Laden.
    let plan = plan_of(&p, &[9_600.0, 9_600.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], &[true; 8]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 4, floor_pct: vec![26.0; 5] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("verteilt auf Slot 0 bis 3");
    let after = run(&p, &objective, &out.plan);
    eprintln!("{:?}", charge_kw(&out.plan, 0..8));
    for t in 0..8 {
        assert!(after.sim.grid_import_wh[t] <= limit * 0.25 + 1e-6, "Slot {t}: {} Wh", after.sim.grid_import_wh[t]);
        assert!(after.sim.import_excess_wh[t] <= before.sim.import_excess_wh[t] + 1e-6);
    }
    assert!(after.sim.soc_wh[(0, 4)] >= before.sim.soc_wh[(0, 4)] - 1.0, "Reserve ab Slot 4");
    assert!(after.value.reserve_penalty_eur <= before.value.reserve_penalty_eur + 1e-9);
    assert!(charge_kw(&out.plan, 4..8).iter().all(|&w| w == 0.0), "nach dem Reservebeginn kein Laden: {:?}", charge_kw(&out.plan, 0..8));
    assert!(charge_kw(&out.plan, 2..3)[0] <= 2.4, "Slot 2 unter der Grenze: {:?}", charge_kw(&out.plan, 0..8));
    assert!(check_plan(&p, &out.plan, None, None).unwrap().is_empty());
    // Der Mindestladestand gilt auch: entladen wird nirgends mehr als vorher.
    for t in 0..8 {
        assert!(after.sim.battery_discharge_ac_wh[(0, t)] <= before.sim.battery_discharge_ac_wh[(0, t)] + 1e-6);
    }
}

/// (4) Schwelle 0 schaltet den Schritt ab; ebenso ein Plan ohne Netzladen oder Slots mit PV-Laden.
#[test]
fn schwelle_null_ist_aus() {
    let (p, plan) = christin();
    let objective = Objective::new(&p, Some(reserve_settings())).unwrap();
    assert!(equalize_grid_charge(&p, &objective, &plan, None, None, 0.0, 0.0).unwrap().is_none());
    assert!(equalize_grid_charge(&p, &objective, &plan, None, None, f64::NAN, 0.0).unwrap().is_none());
    assert!(equalize_grid_charge(&p, &objective, &Plan::idle(&p), None, None, 0.5, 0.0).unwrap().is_none());
}

/// Festpreis: gleiche Preise über die ganze gehaltene Nacht, das Laden verteilt sich auf alle gehaltenen Slots davor,
/// Entladen und PV-Laden am Tag bleiben.
#[test]
fn festpreis_verteilt_ueber_die_gehaltene_nacht() {
    let mut pv = [0.0; 12];
    pv[10] = 3_000.0;
    pv[11] = 3_000.0;
    let p = site(&[32.0; 12], &[300.0; 12], &pv, 20.0, 1.0, None);
    let held = [true, true, true, true, true, true, false, false, false, false, true, true];
    let plan = plan_of(&p, &[0.0, 0.0, 0.0, 24_000.0, 24_000.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], &held);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("gleich verteilt");
    let after = run(&p, &objective, &out.plan);
    let kw = charge_kw(&out.plan, 0..12);
    assert!(kw[..6].iter().all(|&w| (7.2..=9.6).contains(&w)), "{kw:?}");
    assert!(kw[6..].iter().all(|&w| w == 0.0), "{kw:?}");
    assert!(after.sim.soc_wh[(0, 6)] >= before.sim.soc_wh[(0, 6)] - 1.0);
    for t in 6..12 {
        assert!((after.sim.battery_pv_charge_wh[(0, t)] - before.sim.battery_pv_charge_wh[(0, t)]).abs() < 1.0, "PV-Laden {t}");
    }
    assert_eq!(out.plan.battery_discharge_limit, plan.battery_discharge_limit);
}

/// Akku mit eigener Leistung und Ladestufen in Zehnteln; Preise in ct, gehaltene Slots überall.
fn small(prices_ct: &[f64], load_wh: f64, rated_w: f64, capacity_wh: f64, soc_pct: f64, fraction: f64) -> PlanningProblem {
    let slots = prices_ct.len();
    PlanningProblem {
        slot_duration_h: 0.25,
        pv_wh: vec![0.0; slots],
        load_wh: vec![load_wh; slots],
        import_price_per_wh: prices_ct.iter().map(|ct| ct / 100_000.0).collect(),
        feed_in_tariff_per_wh: vec![0.07 / 1000.0; slots],
        batteries: vec![StorageParams {
            capacity_wh,
            initial_soc_pct: soc_pct,
            min_soc_pct: 5.0,
            charging_efficiency: 1.0,
            discharging_efficiency: 1.0,
            max_charge_power_w: rated_w,
            max_discharge_power_w: rated_w,
            charge_rates: (0..=10).map(|i| f64::from(i) / 10.0).collect(),
            ..StorageParams::default()
        }],
        inverters: vec![InverterParams { max_power_w: 30_000.0, max_ac_charge_power_w: Some(rated_w), ..InverterParams::default() }],
        first_slot_fraction: fraction,
        ..PlanningProblem::default()
    }
    .validated()
    .unwrap()
}
fn levels_of(plan: &Plan, n: usize) -> Vec<f64> {
    (0..n).map(|t| plan.battery_grid_charge[(0, t)]).collect()
}

/// Codex P1 (Runde 1): Unter 300 W Netzbezug setzt DVhub keine Laderegel; ein Plan, der das Laden darunter verteilt,
/// lüde in Wirklichkeit nichts.
#[test]
fn laden_bleibt_ueber_dem_totband() {
    let p = small(&[30.0; 10], 20.0, 2000.0, 10_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[2000.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], &[true; 10]);
    let objective = Objective::new(&p, None).unwrap();
    let got = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap();
    if let Some(out) = got {
        let r = run(&p, &objective, &out.plan);
        for t in (0..10).filter(|&t| out.plan.battery_grid_charge[(0, t)] > 0.0) {
            assert!(
                r.sim.grid_import_wh[t] / 0.25 > 300.0,
                "Slot {t}: {} W, {:?}",
                r.sim.grid_import_wh[t] / 0.25,
                levels_of(&out.plan, 10)
            );
        }
    }
}

/// Codex P2 (Runde 1): Mit kurzem erstem Slot darf die Verteilung nicht deutlich mehr laden als vorher.
#[test]
fn kurzer_erster_slot_laedt_nicht_mehr() {
    // Kostenloser Strom: Die Zielfunktion merkt die zusätzliche Energie nicht.
    let p = small(&[0.0; 4], 100.0, 24_000.0, 77_000.0, 20.0, 0.05);
    let plan = plan_of(&p, &[24_000.0, 0.0, 0.0, 0.0], &[true; 4]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    let got = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap();
    if let Some(out) = got {
        let after = run(&p, &objective, &out.plan);
        let step_wh = 0.1 * 24_000.0 * 0.25;
        assert!(
            grid_charge_wh(&after, 0..4) <= grid_charge_wh(&before, 0..4) + 0.5 * step_wh,
            "{} statt {} Wh: {:?}",
            grid_charge_wh(&after, 0..4),
            grid_charge_wh(&before, 0..4),
            levels_of(&out.plan, 4)
        );
    }
}

/// Codex P2 (Runde 1): Über der Preisgrenze der weichen Reserve kommt kein neues Netzladen dazu.
#[test]
fn preisgrenze_der_reserve_bleibt() {
    let p = small(&[31.4, 31.6, 31.4, 45.0], 300.0, 8000.0, 20_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[8000.0, 0.0, 8000.0, 0.0], &[true; 4]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 3, floor_pct: vec![40.0; 2] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: Some(0.315),
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        assert_eq!(out.plan.battery_grid_charge[(0, 1)], 0.0, "31,6 ct über der Grenze: {:?}", levels_of(&out.plan, 4));
    }
}

/// Codex P2 (Runde 1): Kurz vor voll kann eine höhere Stufe weniger laden (der Kern weicht auf kleinere aus). Eine
/// Verteilung, die passt, wird trotzdem gefunden.
#[test]
fn kurz_vor_voll_wird_trotzdem_verteilt() {
    // 1000 Wh frei, 4 kW, erster Slot ein Viertel lang: [0, 1] lädt 1000 Wh, [0,8; 0,8] auch.
    let p = small(&[30.0; 3], 0.0, 4000.0, 10_000.0, 90.0, 0.25);
    let plan = plan_of(&p, &[0.0, 4000.0, 0.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("[0,8; 0,8] passt");
    let after = run(&p, &objective, &out.plan);
    assert!(after.sim.soc_wh[(0, 2)] >= before.sim.soc_wh[(0, 2)] - 1.0, "{:?}", levels_of(&out.plan, 3));
    assert!(levels_of(&out.plan, 2).iter().all(|&l| l > 0.0 && l < 1.0), "{:?}", levels_of(&out.plan, 3));
}

/// Codex P2 (Runde 1): Auch mit langer Erweiterung wird der Kern allein noch versucht.
#[test]
fn kern_allein_nach_langer_erweiterung() {
    let p = small(&[30.0; 24], 100.0, 8000.0, 20_000.0, 20.0, 1.0);
    let mut charge = vec![0.0; 24];
    charge[0] = 8000.0;
    charge[2] = 8000.0;
    let plan = plan_of(&p, &charge, &[true; 24]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 3, floor_pct: vec![40.0; 22] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("Kern 0 bis 2");
    let got = levels_of(&out.plan, 24);
    assert!(got[..3].iter().all(|&l| l > 0.0 && l < 1.0), "{got:?}");
    assert!(got[3..].iter().all(|&l| l == 0.0), "{got:?}");
}

/// Codex P1 (Runde 2): Ein Slot, der vorher lud, wird nicht zum bloßen Halten. Ohne `eosGridHoldEnabled` setzt DVhub dort
/// keine Regel, und der Akku entlüde sich fürs Haus.
#[test]
fn ladeslot_bleibt_ladeslot() {
    let p = small(&[30.0; 3], 0.0, 4000.0, 20_000.0, 20.0, 1.0);
    let mut p = p;
    p.load_wh = vec![0.0, 0.0, 500.0];
    let p = p.validated().unwrap();
    let plan = plan_of(&p, &[0.0, 0.0, 800.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        assert!(out.plan.battery_grid_charge[(0, 2)] > 0.0, "{:?}", levels_of(&out.plan, 3));
    }
}

/// Codex P2 (Runde 2): Das Totband gilt für den gerundeten Netto-Bezug wie in der Ausführung.
#[test]
fn totband_mit_gerundetem_bezug() {
    let p = small(&[30.0; 10], 25.05, 2000.0, 10_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[2000.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], &[true; 10]);
    let objective = Objective::new(&p, None).unwrap();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap() {
        let r = run(&p, &objective, &out.plan);
        for t in (0..10).filter(|&t| out.plan.battery_grid_charge[(0, t)] > 0.0) {
            let net_w = ((r.sim.grid_import_wh[t] - r.sim.grid_export_wh[t]) / 0.25).round();
            assert!(net_w > 300.0, "Slot {t}: {net_w} W, {:?}", levels_of(&out.plan, 10));
        }
    }
}

/// Codex P2 (Runde 2): Über der Preisgrenze zählt die tatsächlich geladene Energie, nicht nur die Stufe.
#[test]
fn preisgrenze_nach_geladener_energie() {
    // 1100 Wh frei, 4 kW: [1,0; 0,8] lädt kurz vor voll nur 1000/100 Wh.
    let p = small(&[31.4, 31.6, 45.0], 0.0, 4000.0, 10_000.0, 89.0, 1.0);
    let plan = plan_of(&p, &[4000.0, 3200.0, 0.0], &[true; 3]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 2, floor_pct: vec![99.0; 2] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: Some(0.315),
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        let (old, new) = (before.sim.battery_grid_charge_ac_wh[(0, 1)], after.sim.battery_grid_charge_ac_wh[(0, 1)]);
        assert!(new <= old + 1.0, "31,6 ct: {new} statt {old} Wh, {:?}", levels_of(&out.plan, 3));
    }
}

/// Codex P2 (Runde 2): Auch wenn die höchste Verteilung reicht, kann eine kleinere kurz vor voll weniger laden; die
/// kleinste passende wird trotzdem gefunden.
#[test]
fn kurz_vor_voll_kleinste_passende() {
    let p = small(&[30.1, 30.0, 40.0], 0.0, 4000.0, 10_000.0, 93.0, 0.2);
    let plan = plan_of(&p, &[0.0, 2800.0, 0.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("[0,5; 0,6] passt");
    let got = levels_of(&out.plan, 3);
    assert!(got[0] > 0.0 && got[1] > 0.0 && got[1] < 0.7, "{got:?}");
}

/// Codex P2 (Runde 2): Genau 0,5 ct Unterschied liegt noch in der Schwelle von 0,5 ct.
#[test]
fn genau_auf_der_schwelle() {
    let p = small(&[30.0, 30.5, 40.0], 100.0, 8000.0, 20_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[8000.0, 0.0, 0.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("30,0 und 30,5 ct");
    assert!(levels_of(&out.plan, 2).iter().all(|&l| l > 0.0 && l < 1.0), "{:?}", levels_of(&out.plan, 3));
}

fn peak_w(r: &Run, p: &PlanningProblem, n: usize) -> f64 {
    (0..n).map(|t| r.sim.battery_grid_charge_ac_wh[(0, t)] / (0.25 * if t == 0 { p.first_slot_fraction } else { 1.0 })).fold(0.0, f64::max)
}

/// Codex P2 (Runde 3): Gezählt wird die tatsächliche Ladeleistung, nicht die Stufe (kurz vor voll weicht der Kern aus).
#[test]
fn spitze_nach_tatsaechlicher_leistung() {
    let p = small(&[30.0; 2], 0.0, 4000.0, 10_000.0, 98.0, 0.125);
    let plan = plan_of(&p, &[0.0, 4000.0], &[true; 2]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        assert!(peak_w(&after, &p, 2) < peak_w(&before, &p, 2), "{} W statt {} W", peak_w(&after, &p, 2), peak_w(&before, &p, 2));
    }
}

/// Codex P2 (Runde 3): Auch ein späterer Ladeslot außerhalb des Blocks fällt nicht unter das Totband.
#[test]
fn totband_auch_nach_dem_block() {
    let mut p = small(&[30.0, 30.0, 20.0], 0.0, 2000.0, 10_000.0, 98.5, 0.25);
    p.load_wh = vec![30.0, 30.0, 20.0];
    let p = p.validated().unwrap();
    let plan = plan_of(&p, &[800.0, 0.0, 400.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    let net = |r: &Run, t: usize| ((r.sim.grid_import_wh[t] - r.sim.grid_export_wh[t]) / 0.25).round();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        if net(&before, 2) > 300.0 {
            assert!(net(&after, 2) > 300.0, "Slot 2: {} W, {:?}", net(&after, 2), levels_of(&out.plan, 3));
        }
    }
}

/// Codex P2 (Runde 3): Auch nach dem Block lädt über der Preisgrenze nichts mehr als vorher.
#[test]
fn preisgrenze_auch_nach_dem_block() {
    let p = small(&[30.0, 30.0, 31.0], 0.0, 4000.0, 10_000.0, 90.005, 0.998);
    let plan = plan_of(&p, &[0.0, 3200.0, 800.0], &[true; 3]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 3, floor_pct: vec![100.0] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: Some(0.305),
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        let (old, new) = (before.sim.battery_grid_charge_ac_wh[(0, 2)], after.sim.battery_grid_charge_ac_wh[(0, 2)]);
        assert!(new <= old + FLOW_WH, "31 ct: {new} statt {old} Wh, {:?}", levels_of(&out.plan, 3));
    }
}
const FLOW_WH: f64 = 1.0;

/// Codex P1 (Runde 4): Zwischen zwei Ladeslots bleibt keiner auf 0. DVhub setzt dort ohne `eosGridHoldEnabled` keine Regel,
/// der Akku entlüde sich fürs Haus und verlöre die eben geladene Energie.
#[test]
fn keine_luecke_nach_dem_ersten_ladeslot() {
    let p = small(&[30.1, 30.2, 30.0], 100.0, 4000.0, 10_000.0, 5.0, 1.0);
    let plan = plan_of(&p, &[0.0, 0.0, 800.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let got = levels_of(&out.plan, 3);
        let first = got.iter().position(|&l| l > 0.0).unwrap();
        assert!(got[first..].iter().all(|&l| l > 0.0), "Lücke: {got:?}");
    }
}

/// Codex P2 (Runde 4): Auch ohne Preisgrenze lädt nach dem Block kein Slot mehr als vorher.
#[test]
fn nach_dem_block_laedt_nichts_mehr() {
    let p = small(&[30.0, 30.0, 31.0], 0.0, 4000.0, 10_000.0, 90.005, 0.998);
    let plan = plan_of(&p, &[0.0, 3200.0, 800.0], &[true; 3]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 3, floor_pct: vec![100.0] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        let (old, new) = (before.sim.battery_grid_charge_ac_wh[(0, 2)], after.sim.battery_grid_charge_ac_wh[(0, 2)]);
        assert!(new <= old + FLOW_WH, "Slot 2: {new} statt {old} Wh, {:?}", levels_of(&out.plan, 3));
    }
}

/// Codex P2 (Runde 4): Über 240 Verteilungen wird auch dann gesucht, wenn die höchste den Ladestand nicht erreicht.
#[test]
fn langes_fenster_kurz_vor_voll() {
    let p = small(&[30.0; 25], 0.0, 4000.0, 20_000.0, 51.5, 0.25);
    let mut wh = vec![0.0; 25];
    wh[0] = 0.4 * 4000.0;
    for w in wh.iter_mut().take(10).skip(1) {
        *w = 4000.0;
    }
    wh[24] = 0.6 * 4000.0;
    let plan = plan_of(&p, &wh, &[true; 25]);
    let objective = Objective::new(&p, None).unwrap();
    let out = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().expect("0,4 durchgehend passt");
    let got = levels_of(&out.plan, 25);
    assert!(got.iter().copied().fold(0.0, f64::max) < 1.0, "{got:?}");
}

/// Opus P3 (Runde 4): Auch die echten Bezugskosten steigen höchstens um Schwelle × Energie (nicht nur die Zielfunktion,
/// in der ein höherer End-Ladestand Mehrkosten ausgleicht).
#[test]
fn bezugskosten_hoechstens_schwelle_mal_energie() {
    // Kurzer erster Slot: [0,2; 0,2] lädt 340 statt 300 Wh, die Reserve am Ende rechnet die 40 Wh im Plan schön.
    let p = small(&[30.0, 30.0], 0.0, 4000.0, 10_000.0, 20.0, 0.7);
    let plan = plan_of(&p, &[0.0, 1200.0], &[true; 2]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 2, floor_pct: vec![100.0] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        let cost = |r: &Run| (0..2).map(|t| r.sim.grid_import_wh[t] * p.import_price_per_wh[t]).sum::<f64>();
        let energy: f64 = (0..2).map(|t| before.sim.battery_grid_charge_ac_wh[(0, t)]).sum();
        let allowed = 0.5 / 100_000.0 * energy;
        assert!(cost(&after) - cost(&before) <= allowed + 1e-9, "{} € mehr, erlaubt {allowed} €", cost(&after) - cost(&before));
    }
}

/// Opus P2 (Runde 4): Die Rechenzeit ist begrenzt: höchstens `MAX_SIMULATIONS` Simulationen je Lauf, darüber bleibt der Plan.
#[test]
fn rechenzeit_begrenzt() {
    let mut p = small(&[30.0; 96], 0.0, 4000.0, 200_000.0, 10.0, 1.0);
    p.batteries[0].charge_rates = (0..=100).map(|i| f64::from(i) / 100.0).collect();
    let p = p.validated().unwrap();
    let wh: Vec<f64> = (0..96).map(|t| if t % 2 == 0 { 4000.0 } else { 0.0 }).collect();
    let plan = plan_of(&p, &wh, &[true; 96]);
    let objective = Objective::new(&p, None).unwrap();
    let (_, used) = equalize_counted(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap();
    assert!(used <= MAX_SIMULATIONS, "{used} Simulationen");
}

/// Codex P1 (Runde 5): Ein Slot, der vorher aus dem Netz lud, fällt nie auf 0, auch nicht vorne im Block, wenn die
/// Bezugsgrenze dort keine Stufe mehr zulässt.
#[test]
fn bisheriger_ladeslot_bleibt_auch_vorne() {
    let mut p = small(&[30.0; 3], 0.0, 4000.0, 10_000.0, 20.0, 1.0);
    p.load_wh = vec![900.25, 0.0, 0.0];
    p.grid = GridConnection { import_limit_w: Some(4000.0), ..p.grid.clone() };
    let p = p.validated().unwrap();
    let plan = plan_of(&p, &[400.0, 4000.0, 0.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        assert!(out.plan.battery_grid_charge[(0, 0)] > 0.0, "{:?}", levels_of(&out.plan, 3));
    }
}

/// Codex P2 (Runde 5): Ein neuer Ladeslot lädt auch tatsächlich; sonst würde DVhub dort Netzladen erzwingen, wo der Plan
/// nur hält.
#[test]
fn neuer_ladeslot_laedt_tatsaechlich() {
    let p = small(&[30.0; 8], 100.0, 4000.0, 10_000.0, 98.0, 1.0);
    let mut wh = vec![0.0; 8];
    wh[0] = 1200.0;
    let plan = plan_of(&p, &wh, &[true; 8]);
    let objective = Objective::new(&p, None).unwrap();
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap() {
        let r = run(&p, &objective, &out.plan);
        for t in (0..8).filter(|&t| out.plan.battery_grid_charge[(0, t)] > 0.0) {
            assert!(r.sim.battery_grid_charge_ac_wh[(0, t)] > 1.0, "Slot {t} lädt nicht: {:?}", levels_of(&out.plan, 8));
        }
    }
}

/// Codex P2 (Runde 5): Ein Slot, der vorher tatsächlich lud, bleibt nach dem Glätten nicht ohne Ladung, auch nach dem
/// Block (dort hielte DVhub die Laderegel, der Akku läge am Ende 450 Wh niedriger).
#[test]
fn fruehere_ladung_bleibt_auch_nach_dem_block() {
    let p = small(&[30.0, 30.0, 31.0], 100.0, 24_000.0, 10_000.0, 86.5, 0.375);
    let plan = plan_of(&p, &[7200.0, 0.0, 2400.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        for t in (0..3).filter(|&t| before.sim.battery_grid_charge_ac_wh[(0, t)] > 1.0) {
            let got = after.sim.battery_grid_charge_ac_wh[(0, t)];
            assert!(got > 1.0, "Slot {t}: {got} Wh, {:?}", levels_of(&out.plan, 3));
        }
    }
}

/// Codex P1 (Runde 6): Wo der Plan genau auf der festen Reserve ankommt, bleibt er dort (DVhub setzt die Halteregel nur
/// innerhalb von 0,05 %-Punkten über der Reserve; ohne sie zöge der Haushalt den Akku darunter).
#[test]
fn feste_reserve_bleibt_erreicht() {
    let p = small(&[30.0, 30.0, 30.0, 40.0], 0.0, 8000.0, 10_000.0, 30.2, 0.99);
    let plan = plan_of(&p, &[8000.0, 0.0, 0.0, 0.0], &[true; 4]);
    let settings = ObjectiveSettings {
        reserve_targets: vec![Some(ReserveTargets {
            floor_percent: vec![0.0, 0.0, 0.0, 50.0],
            required_percent: vec![0.0, 0.0, 0.0, 50.0, 50.0],
            relaxed_slots: 0,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    assert!(before.sim.soc_pct[(0, 3)] <= 50.05, "vorher {}", before.sim.soc_pct[(0, 3)]);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        assert!(after.sim.soc_pct[(0, 3)] <= 50.05, "{} %, {:?}", after.sim.soc_pct[(0, 3)], levels_of(&out.plan, 4));
    }
}

/// Koordinator (Runde 7), Fall aus Codex Runde 6: Nach dem Block liegt der Ladestand nirgends tiefer als vorher (hier lädt
/// der letzte Slot wegen der Stufen nur noch 600 statt 1200 Wh, der Akku endet 450 Wh tiefer).
#[test]
fn ladestand_nach_dem_block_sinkt_nicht() {
    let p = small(&[30.0, 30.0, 31.0], 0.0, 24_000.0, 10_000.0, 80.0, 0.375);
    let plan = plan_of(&p, &[7200.0, 0.0, 4800.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        let (old, new) = (before.sim.final_soc_wh[0], after.sim.final_soc_wh[0]);
        assert!(new >= old - 1.0, "Ende {new} statt {old} Wh, {:?}", levels_of(&out.plan, 3));
    }
}

/// Koordinator (Runde 7): Die Haltemarken der weichen Reserve (Slots, die der Plan nur ihretwegen hält) bleiben dieselben;
/// DVhub setzt dort die Halteregel.
#[test]
fn haltemarken_der_weichen_reserve_bleiben() {
    let p = small(&[30.0, 30.0, 30.0, 40.0, 40.0], 100.0, 8000.0, 10_000.0, 30.2, 0.99);
    let plan = plan_of(&p, &[8000.0, 0.0, 0.0, 0.0, 0.0], &[true; 5]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 3, floor_pct: vec![50.0; 3] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let search = SearchSettings::default();
    let marks = |plan: &Plan| reserve_discharge_allowed(&p, &objective, plan, &search, 0).unwrap().unwrap().spares_soft_reserve;
    let before = marks(&plan);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, Some(&search), 0.5, 0.0).unwrap() {
        let after = marks(&out.plan);
        for t in 0..5 {
            assert!(
                before[t] == after[t] || out.plan.battery_grid_charge[(0, t)] > 0.0,
                "Slot {t}: {before:?} → {after:?}, {:?}",
                levels_of(&out.plan, 5)
            );
        }
    }
    eprintln!("Marken {before:?}");
}

/// Codex P2 (Runde 7): Ein späterer Slot, der aus dem Netz lud, behält Ladung, auch wenn PV den Ladestand gleich hält
/// (sonst setzte DVhub dort eine Laderegel ohne Ladung).
#[test]
fn fruehere_ladung_bleibt_mit_pv() {
    let mut p = small(&[0.0; 3], 0.0, 4000.0, 10_000.0, 90.2, 0.7);
    p.pv_wh = vec![0.0, 0.0, 700.0];
    p.load_wh = vec![0.0, 0.0, 100.0];
    let p = p.validated().unwrap();
    let plan = plan_of(&p, &[0.0, 1200.0, 400.0], &[true; 3]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    assert!(before.sim.battery_grid_charge_ac_wh[(0, 2)] > 1.0);
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        let got = after.sim.battery_grid_charge_ac_wh[(0, 2)];
        assert!(got > 1.0, "Slot 2: {got} Wh, {:?}", levels_of(&out.plan, 3));
    }
}

/// Koordinator (Runde 8): Wie `eos_adapter` beim Einspeisen eine Ladereserve für den Akku setzt (`chargeReserveW`, wenn
/// PV-Überschuss plus Netto-Bezug über dem Band liegt), bleibt außerhalb des Blocks gleich.
#[test]
fn pv_ladereserve_beim_einspeisen_bleibt() {
    let mut p = small(&[30.0, 30.0, 30.0, 40.0], 0.0, 4000.0, 10_000.0, 96.25, 0.99);
    p.pv_wh = vec![0.0, 0.0, 0.0, 400.0];
    let p = p.validated().unwrap();
    let plan = plan_of(&p, &[0.0, 1200.0, 0.0, 0.0], &[true; 4]);
    let objective = Objective::new(&p, None).unwrap();
    let before = run(&p, &objective, &plan);
    let reserve = |r: &Run| 1600.0 + ((r.sim.grid_import_wh[3] - r.sim.grid_export_wh[3]) / 0.25 + 0.5).floor() > 300.0;
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        assert_eq!(reserve(&after), reserve(&before), "{:?}", levels_of(&out.plan, 4));
    }
}

/// Codex P2 (Runde 7): Auch die Markenprüfung der weichen Reserve zählt ins Rechenbudget (je Prüfung eine Simulation des
/// Plans und eine je gehaltenem Slot).
#[test]
fn markenpruefung_zaehlt_ins_budget() {
    let p = small(&[30.0, 30.0, 30.0, 40.0, 40.0], 100.0, 8000.0, 10_000.0, 30.2, 0.99);
    let plan = plan_of(&p, &[8000.0, 0.0, 0.0, 0.0, 0.0], &[true; 5]);
    let settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 3, floor_pct: vec![50.0; 3] }],
            value_eur_per_kwh: 0.35,
            max_charge_price_eur_per_kwh: None,
        })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let search = SearchSettings::default();
    let (plain, without) = equalize_counted(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap();
    let (marked, with) = equalize_counted(&p, &objective, &plan, None, Some(&search), 0.5, 0.0).unwrap();
    eprintln!("ohne Marken {without}, mit {with}");
    if plain.is_some() && marked.is_some() {
        assert!(with >= without + 2, "Markenprüfung nicht gezählt: {with} gegen {without}");
    }
}

/// Koordinator (Runde 9): Mit mehr als einem Akku bleibt der Schritt aus (die Prüfungen sehen nur den geglätteten Akku;
/// das Glätten des einen kann verschieben, wie die Last auf die anderen fällt).
#[test]
fn mehrere_akkus_bleibt_aus() {
    let one = small(&[30.0, 30.1, 30.2, 40.0], 0.0, 8000.0, 20_000.0, 20.0, 1.0);
    let plan_one = plan_of(&one, &[8000.0, 0.0, 0.0, 0.0], &[true; 4]);
    let objective = Objective::new(&one, None).unwrap();
    assert!(equalize_grid_charge(&one, &objective, &plan_one, None, None, 0.5, 0.0).unwrap().is_some(), "ein Akku: geglättet");
    let mut two = one.clone();
    two.batteries.push(two.batteries[0].clone());
    two.inverters[0].battery_index = Some(0);
    two.inverters.push(InverterParams { battery_index: Some(1), ..two.inverters[0].clone() });
    let two = two.validated().unwrap();
    let mut plan = Plan::idle(&two);
    for t in 0..4 {
        plan.battery_grid_charge[(0, t)] = plan_one.battery_grid_charge[(0, t)];
        plan.battery_discharge_limit[(0, t)] = 0.0;
        plan.battery_discharge_limit[(1, t)] = 0.0;
    }
    let objective = Objective::new(&two, None).unwrap();
    assert!(equalize_grid_charge(&two, &objective, &plan, None, None, 0.5, 0.0).unwrap().is_none(), "zwei Akkus: aus");
}

/// Codex P2 (Runde 9): Die Unterschreitung der festen Reserve wächst an keiner Grenze, auch wenn die Summe gleich bleibt.
#[test]
fn reserve_unterschreitung_je_grenze() {
    let p = small(&[30.0; 4], 0.0, 4000.0, 10_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[0.0, 4000.0, 4000.0, 0.0], &[true; 4]);
    let required = vec![0.0, 25.0, 25.0, 40.0, 40.0];
    let settings = ObjectiveSettings {
        reserve_targets: vec![Some(ReserveTargets { floor_percent: vec![0.0; 4], required_percent: required.clone(), relaxed_slots: 0 })],
        ..ObjectiveSettings::default()
    };
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let before = run(&p, &objective, &plan);
    let pct = |r: &Run, k: usize| if k < 4 { r.sim.soc_pct[(0, k)] } else { r.sim.final_soc_wh[0] / 100.0 };
    if let Some(out) = equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap() {
        let after = run(&p, &objective, &out.plan);
        for k in 1..5 {
            let short = |r: &Run| (required[k] - pct(r, k)).max(0.0);
            assert!(
                short(&after) <= short(&before) + 1e-6,
                "Grenze {k}: {} statt {} %, {:?}",
                pct(&after, k),
                pct(&before, k),
                levels_of(&out.plan, 4)
            );
        }
    }
}

/// Codex P2 (Runde 9): Die Kostenprüfung zählt nur Ladung, die DVhub auch ausführt (über dem Totband).
#[test]
fn kosten_nur_mit_ausgefuehrter_ladung() {
    let p = small(&[30.0, 30.0], 0.0, 2000.0, 10_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[200.0, 1800.0], &[true; 2]);
    let objective = Objective::new(&p, None).unwrap();
    assert!(
        equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 300.0).unwrap().is_none(),
        "450 statt 500 Wh ausgeführt: +1,5 ct > 0,25 ct"
    );
}

/// Codex P2 (Runde 9): Ab `until` (geschätzte Preise, DVhub führt dort nichts aus) gehört kein Slot zu einem Block.
#[test]
fn geschaetzte_preise_bleiben_draussen() {
    let p = small(&[30.0; 2], 0.0, 4000.0, 10_000.0, 20.0, 1.0);
    let plan = plan_of(&p, &[4000.0, 0.0], &[true; 2]);
    let objective = Objective::new(&p, None).unwrap();
    assert!(equalize_grid_charge(&p, &objective, &plan, None, None, 0.5, 0.0).unwrap().is_some(), "ohne Grenze geglättet");
    let (out, _) = equalize_limited(&p, &objective, &plan, None, None, 0.5, 0.0, 1).unwrap();
    assert!(out.is_none(), "Slot 1 ist geschätzt");
}
