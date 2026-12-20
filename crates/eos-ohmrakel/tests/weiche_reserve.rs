//! Weiche Reserve im Kern (A-P09-46): Zielfunktion, exakte Einzelplanung, „darf entladen“.
#![allow(clippy::unwrap_used)]

use eos_ohmrakel::devices::inverter::InverterParams;
use eos_ohmrakel::devices::storage::StorageParams;
use eos_ohmrakel::kernel::problem::{Plan, PlanningProblem};
use eos_ohmrakel::kernel::simulate::simulate;
use eos_ohmrakel::objective::{Objective, ObjectiveBreakdown, ObjectiveSettings, ReserveTargets};
use eos_ohmrakel::search::checks::check_plan;
use eos_ohmrakel::search::discharge_allowed::{fixed_reserve_holds, reserve_discharge_allowed};
use eos_ohmrakel::search::search::DeviceSearch;
use eos_ohmrakel::search::settings::SearchSettings;
use eos_ohmrakel::search::soft_dp::drop_losing_charge;
use eos_ohmrakel::softreserve::{SoftOccurrence, SoftReserve};

/// 29,4 kWh, 6 kW, 1 kW Last, Stundenraster, Preise in ct.
fn problem(prices: &[f64], start_pct: f64) -> PlanningProblem {
    let slots = prices.len();
    PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: vec![0.0; slots],
        load_wh: vec![1000.0; slots],
        import_price_per_wh: prices.iter().map(|ct| ct / 100_000.0).collect(),
        feed_in_tariff_per_wh: vec![0.07 / 1000.0; slots],
        batteries: vec![StorageParams {
            capacity_wh: 29_400.0,
            initial_soc_pct: start_pct,
            min_soc_pct: 10.0,
            max_charge_power_w: 6000.0,
            max_discharge_power_w: 6000.0,
            charge_rates: vec![0.0, 0.25, 0.5, 0.75, 1.0],
            ..StorageParams::default()
        }],
        inverters: vec![InverterParams { max_power_w: 10_000.0, ..InverterParams::default() }],
        ..PlanningProblem::default()
    }
    .validated()
    .unwrap()
}

fn soft(value: f64, occurrences: &[(usize, Vec<f64>)]) -> ObjectiveSettings {
    let occurrences = occurrences.iter().map(|(first, floor)| SoftOccurrence { first: *first, floor_pct: floor.clone() }).collect();
    ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve { occurrences, value_eur_per_kwh: value, max_charge_price_eur_per_kwh: None })],
        ..ObjectiveSettings::default()
    }
}

fn solve(problem: &PlanningProblem, objective: &Objective) -> (Plan, ObjectiveBreakdown) {
    let found = DeviceSearch::new(problem, objective, None, None).unwrap().solve(None, &[]).unwrap();
    assert!(found.violations.is_empty());
    (found.plan, found.objective)
}

fn rate(problem: &PlanningProblem, objective: &Objective, plan: &Plan) -> f64 {
    objective.evaluate(plan, &simulate(problem, plan, 0, None, None).unwrap(), None).total_eur
}

/// Ladestand an allen Grenzen [%].
fn levels(problem: &PlanningProblem, plan: &Plan) -> Vec<f64> {
    let r = simulate(problem, plan, 0, None, None).unwrap();
    let mut out = r.soc_pct.row(0).to_vec();
    out.push(r.final_soc_wh[0] / problem.batteries[0].capacity_wh * 100.0);
    out
}

/// Je Vorkommen zählt nur die größte Unterschreitung, und eine gemeinsame Grenze zählt für beide.
#[test]
fn preis_je_vorkommen_einmal() {
    let p = problem(&[30.0; 6], 50.0);
    let mut plan = Plan::idle(&p);
    plan.battery_discharge_limit.data.fill(0.0);
    let penalty = |settings: ObjectiveSettings| {
        let objective = Objective::new(&p, Some(settings)).unwrap();
        objective.evaluate(&plan, &simulate(&p, &plan, 0, None, None).unwrap(), None).reserve_penalty_eur
    };
    // Der Akku ruht auf 50 %; 10 % von 29,4 kWh fehlen.
    let one = 2.94 * 0.2;
    assert!((penalty(soft(0.2, &[(0, vec![60.0; 7])])) - one).abs() < 1e-9, "ein Vorkommen über alle Slots");
    assert!((penalty(soft(0.2, &[(0, vec![60.0; 4]), (3, vec![60.0; 4])])) - 2.0 * one).abs() < 1e-9, "zwei angrenzende");
    assert!((penalty(soft(0.2, &[(0, vec![40.0, 40.0, 40.0, 60.0]), (3, vec![60.0, 40.0])])) - 2.0 * one).abs() < 1e-9, "nur die Grenze");
    assert!(penalty(soft(0.2, &[(0, vec![45.0; 7])])).abs() < 1e-12);
}

/// Punkt 6: Ein Wert, mit dem sich nicht rechnen lässt, ist ein Fehler mit Grund.
#[test]
fn wert_muss_endlich_und_nicht_negativ_sein() {
    let p = problem(&[30.0; 4], 50.0);
    for bad in [f64::NAN, f64::INFINITY, -0.01] {
        let e = Objective::new(&p, Some(soft(bad, &[(0, vec![50.0; 5])]))).unwrap_err();
        assert!(e.contains("must be finite and not negative"), "{bad}: {e}");
    }
    assert!(Objective::new(&p, Some(soft(0.0, &[(0, vec![50.0; 5])]))).is_ok());
    assert!(Objective::new(&p, Some(soft(0.2, &[(0, vec![50.0; 6])]))).is_err(), "reicht über den Lauf hinaus");
    assert!(Objective::new(&p, Some(soft(0.2, &[(2, vec![50.0; 2]), (1, vec![50.0; 2])]))).is_err(), "Reihenfolge");
}

/// Punkt 2: Nachts ist es günstig, und die Reserve fehlt danach an vielen Grenzen gleich. Laden lohnt und muss gefunden
/// werden, egal wo der Akku beginnt.
#[test]
fn nachladen_in_der_guenstigen_zeit_wird_gefunden() {
    for start in [10.0, 30.0, 45.0] {
        let prices: Vec<f64> = (0..24).map(|h| if h < 6 { 10.0 } else { 14.0 }).collect();
        let p = problem(&prices, start);
        // Fenster 06–24 Uhr.
        let objective = Objective::new(&p, Some(soft(0.2, &[(6, vec![50.0; 19])]))).unwrap();
        let (plan, found) = solve(&p, &objective);
        // Von Hand: nachts auf 50 % laden, sonst nichts.
        let mut hand = Plan::idle(&p);
        hand.battery_discharge_limit.data.fill(0.0);
        for (slot, level) in [(0, 1.0), (1, if start < 30.0 { 1.0 } else { 0.25 }), (2, if start < 30.0 { 0.25 } else { 0.0 })] {
            hand.battery_grid_charge[(0, slot)] = level;
        }
        let hand_total = rate(&p, &objective, &hand);
        let soc = levels(&p, &plan);
        assert!(found.total_eur <= hand_total + 0.005, "Start {start}: Suche {} €, von Hand {hand_total} €", found.total_eur);
        assert!(soc[6..].iter().all(|s| *s >= 49.0), "Start {start}: {soc:?}");
    }
}

/// Die Einzelplanung findet auf kleinen Aufgaben den besten Plan (alle Pläne durchgerechnet), auch mit zwei Vorkommen.
#[test]
fn kleine_aufgaben_wie_durchprobiert() {
    let cases: [(&[f64], f64, f64, &[(usize, Vec<f64>)]); 6] = [
        (&[10.0, 30.0, 12.0, 30.0, 11.0, 35.0], 30.0, 0.2, &[(0, vec![50.0; 3]), (2, vec![40.0; 5])]),
        (&[30.0, 10.0, 30.0, 30.0, 12.0, 40.0], 45.0, 0.25, &[(1, vec![50.0; 5])]),
        (&[10.0; 6], 30.0, 0.2, &[(2, vec![50.0; 5])]),
        (&[25.0, 20.0, 35.0, 35.0, 20.0, 30.0], 50.0, 0.3, &[(0, vec![38.0, 38.0, 50.0, 50.0]), (3, vec![50.0; 4])]),
        (&[40.0, 40.0, 10.0, 40.0, 40.0, 10.0], 20.0, 0.3, &[(0, vec![30.0; 3]), (4, vec![30.0; 3])]),
        (&[12.0, 14.0, 16.0, 18.0, 20.0, 22.0], 15.0, 0.22, &[(0, vec![20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0])]),
    ];
    for (number, (prices, start, value, occurrences)) in cases.iter().enumerate() {
        let p = problem(prices, *start);
        let objective = Objective::new(&p, Some(soft(*value, occurrences))).unwrap();
        // Je Slot: halten, entladen, laden mit vier Stufen.
        let options = [(0.0, 0.0), (0.0, 1.0), (0.25, 0.0), (0.5, 0.0), (0.75, 0.0), (1.0, 0.0)];
        let mut best = f64::INFINITY;
        for code in 0..options.len().pow(6) {
            let mut plan = Plan::idle(&p);
            let mut rest = code;
            for slot in 0..6 {
                let (charge, discharge) = options[rest % options.len()];
                rest /= options.len();
                plan.battery_grid_charge[(0, slot)] = charge;
                plan.battery_discharge_limit[(0, slot)] = discharge;
            }
            best = best.min(rate(&p, &objective, &plan));
        }
        let (_, found) = solve(&p, &objective);
        assert!(found.total_eur <= best + 0.001, "Fall {number}: Suche {} €, bester Plan {best} €", found.total_eur);
    }
}

/// Mit Wert, aber ohne Vorkommen plant die Suche wie ganz ohne weiche Reserve.
#[test]
fn ohne_vorkommen_kein_unterschied() {
    let p = problem(&[10.0, 30.0, 12.0, 30.0, 11.0, 35.0], 40.0);
    let without = Objective::new(&p, None).unwrap();
    let empty = Objective::new(&p, Some(soft(0.3, &[]))).unwrap();
    assert!((solve(&p, &without).1.total_eur - solve(&p, &empty).1.total_eur).abs() < 1e-6);
}

fn held_plan(p: &PlanningProblem) -> Plan {
    let mut plan = Plan::idle(p);
    plan.battery_discharge_limit.data.fill(0.0);
    plan
}

/// Punkt 3: Auch im festen Modus rechnet der Versuch ohne Entladeboden, sonst hieße knapp unter und knapp über der
/// Reserve „gesperrt“.
#[test]
fn fester_modus_erlaubt_an_der_reserve() {
    for start in [49.95, 50.0, 50.2] {
        let mut p = problem(&[30.0; 6], start);
        p.batteries[0].discharge_floor_pct = Some(vec![50.0; 6]);
        let p = p.validated().unwrap();
        let target = ReserveTargets { floor_percent: vec![50.0; 6], required_percent: vec![50.0; 7], relaxed_slots: 0 };
        let settings = ObjectiveSettings { reserve_targets: vec![Some(target)], ..ObjectiveSettings::default() };
        let objective = Objective::new(&p, Some(settings)).unwrap();
        let allowed =
            reserve_discharge_allowed(&p, &objective, &held_plan(&p), &SearchSettings::default(), 0).unwrap().unwrap().discharge_allowed;
        assert!(allowed.iter().all(|a| *a), "{start} %: {allowed:?}");
    }
}

/// Halten nur wegen der Reserve ist „erlaubt“; Halten für einen teureren Slot nicht.
#[test]
fn halten_fuer_spaeter_bleibt_gesperrt() {
    let p = problem(&[10.0, 10.0, 40.0, 40.0], 10.0 + 2.0 * 1000.0 / 0.88 / 294.0);
    let objective = Objective::new(&p, Some(soft(0.2, &[(0, vec![50.0; 5])]))).unwrap();
    let mut plan = held_plan(&p);
    plan.battery_discharge_limit[(0, 2)] = 1.0;
    plan.battery_discharge_limit[(0, 3)] = 1.0;
    let allowed = reserve_discharge_allowed(&p, &objective, &plan, &SearchSettings::default(), 0).unwrap().unwrap().discharge_allowed;
    assert_eq!(allowed, [false, false, true, true]);
    let without = Objective::new(&p, None).unwrap();
    assert!(reserve_discharge_allowed(&p, &without, &plan, &SearchSettings::default(), 0).unwrap().is_none());
}

/// Fester Preis: Entladen jetzt oder später ist gleich teuer, also hält nur die Reserve. Über ihr hält nichts.
#[test]
fn fester_preis_schont_nur_die_reserve() {
    for (start, spared) in [(50.0, true), (80.0, false)] {
        let p = problem(&[33.0; 6], start);
        let mut settings = soft(0.4, &[(0, vec![50.0; 7])]);
        // Restwert genau wie der Preis am Hausanschluss.
        settings.terminal_value.fixed_price_per_wh = 0.33 / 1000.0;
        let objective = Objective::new(&p, Some(settings)).unwrap();
        let slots = reserve_discharge_allowed(&p, &objective, &held_plan(&p), &SearchSettings::default(), 0).unwrap().unwrap();
        assert!(slots.discharge_allowed.iter().all(|a| *a), "{start} %: {slots:?}");
        assert!(slots.spares_soft_reserve.iter().all(|s| *s == spared), "{start} %: {slots:?}");
    }
}

/// Reicht der Akku nur für die teure Zeit, hält der Plan ihretwegen, auch wenn Entladen die Reserve angriffe.
#[test]
fn halten_fuer_die_teure_zeit_schont_nicht_die_reserve() {
    let p = problem(&[12.0, 12.0, 40.0], 13.0);
    let objective = Objective::new(&p, Some(soft(0.2, &[(0, vec![13.0; 3])]))).unwrap();
    let mut plan = held_plan(&p);
    plan.battery_discharge_limit[(0, 2)] = 1.0;
    let slots = reserve_discharge_allowed(&p, &objective, &plan, &SearchSettings::default(), 0).unwrap().unwrap();
    assert_eq!(slots.discharge_allowed, [false, false, true]);
    assert_eq!(slots.spares_soft_reserve, [false; 3]);
}

/// Eine gehaltene Vollladung behält ihr Netzladen, auch wo es nichts mehr bringt oder zu teuer ist; sonst ist der Plan
/// ungültig.
#[test]
fn gehaltene_vollladung_wird_nicht_gestrichen() {
    let mut p = problem(&[60.0, 60.0, 60.0, 10.0], 90.0);
    p.batteries[0].full_charge_hold_slots = 2;
    let p = p.validated().unwrap();
    let mut settings = soft(0.5, &[(0, vec![50.0; 5])]);
    settings.soft_reserves[0].as_mut().unwrap().max_charge_price_eur_per_kwh = Some(0.28);
    let objective = Objective::new(&p, Some(settings)).unwrap();
    let mut plan = held_plan(&p);
    (0..2).for_each(|slot| plan.battery_grid_charge[(0, slot)] = 1.0);
    assert!(check_plan(&p, &plan, None, None).unwrap().is_empty());
    let last = drop_losing_charge(&p, &objective, plan).unwrap();
    assert_eq!(check_plan(&p, &last, None, None).unwrap(), []);
    assert_eq!(last.battery_grid_charge.row(0), [1.0, 1.0, 0.0, 0.0]);
    solve(&p, &objective);
}

/// Für die Reserve wird nur bis zum höchsten Ladepreis geladen, auch bei hohem Wert je kWh, und ohne sie gar nicht.
#[test]
fn laden_mit_verlust_wird_gestrichen() {
    // Preise, Reserve, und ob die Ladung im ersten Slot bleibt.
    for (first, floor, kept) in [(30.0, 60.0, false), (20.0, 60.0, true), (20.0, 0.0, false)] {
        let p = problem(&[first, 31.5, 31.5, 31.5], 30.0);
        let mut settings = soft(0.5, &[(1, vec![floor; 4])]);
        settings.soft_reserves[0].as_mut().unwrap().max_charge_price_eur_per_kwh = Some(0.28);
        let objective = Objective::new(&p, Some(settings)).unwrap();
        let mut plan = held_plan(&p);
        plan.battery_grid_charge[(0, 0)] = 0.5;
        let last = drop_losing_charge(&p, &objective, plan).unwrap();
        assert_eq!(last.battery_grid_charge[(0, 0)] > 0.0, kept, "{first} ct, Reserve {floor} %");
    }
}

/// Punkt 4: Die Haltezeit einer Vollladung bleibt gesperrt.
#[test]
fn haltezeit_der_vollladung_nie_erlaubt() {
    let mut p = problem(&[30.0; 6], 100.0);
    p.batteries[0].full_charge_hold_slots = 2;
    let p = p.validated().unwrap();
    let objective = Objective::new(&p, Some(soft(0.2, &[(0, vec![100.0; 7])]))).unwrap();
    let allowed =
        reserve_discharge_allowed(&p, &objective, &held_plan(&p), &SearchSettings::default(), 0).unwrap().unwrap().discharge_allowed;
    assert_eq!(allowed, [false, false, true, true, true, true]);
}

/// PR #1689, Stand bbbb9df7. Zwei Fenster schützen dieselbe Energie bis zur nächsten Ladechance.
#[test]
fn zwei_fenster_ohne_nachladen_zaehlen_einmal() {
    for (zwischenpreis, pv_w, anzahl) in [(26.5, 0.0, 1), (26.5, 1005.0, 1), (26.5, 2000.0, 2), (10.0, 0.0, 2)] {
        let mut p = problem(&[10.0, 26.5, 26.5, zwischenpreis, 26.5, 26.5, 26.5], 50.0);
        p.pv_wh[3] = pv_w;
        let mut settings = soft(0.25, &[(1, vec![50.0; 2]), (5, vec![50.0; 2])]);
        eos_ohmrakel::softreserve::prepare_reserves(&p, &SearchSettings::default(), &mut settings.soft_reserves).unwrap();
        let r = settings.soft_reserves[0].as_ref().unwrap();
        assert_eq!(r.occurrences.len(), anzahl);
        let short = |b| Some(if b >= 5 { 30.0 } else { 40.0 });
        let total = r.shortfalls_pct(short).iter().sum::<f64>();
        assert_eq!(total, if anzahl == 1 { 20.0 } else { 30.0 });
        if anzahl == 1 {
            assert_eq!(r.occurrences[0].floor(3), Some(0.0));
            assert_eq!(r.shortfalls_pct(|b| Some(if b == 3 { 10.0 } else { 50.0 })), vec![0.0]);
        }
    }
}

#[test]
fn nur_erreichbare_reserve_ohne_teures_vorladen() {
    let p = problem(&[26.5, 26.5, 26.5, 26.5, 26.5, 10.0, 10.0, 10.0, 26.5], 20.0);
    let mut settings = soft(0.24, &[(1, vec![50.0; 2]), (3, vec![50.0; 2]), (8, vec![50.0; 2])]);
    eos_ohmrakel::softreserve::prepare_reserves(&p, &SearchSettings::default(), &mut settings.soft_reserves).unwrap();
    let r = settings.soft_reserves[0].as_ref().unwrap();
    assert_eq!(r.occurrences.len(), 2);
    assert_eq!(r.occurrences[0].floor_pct, vec![20.0, 20.0, 20.0, 20.0]);
    assert_eq!(r.occurrences[1].floor_pct, vec![50.0, 50.0]);
    let (plan, _) = solve(&p, &Objective::new(&p, Some(settings)).unwrap());
    assert!(plan.battery_grid_charge.row(0)[..5].iter().all(|v| *v == 0.0));
    assert!(levels(&p, &plan)[8] >= 49.0);
}

#[test]
fn zweiter_akku_kann_freigegebenen_pv_ueberschuss_nutzen() {
    // Die Reserve ist mit 30 ct mehr wert als der vermiedene Bezug von 26,5 ct,
    // aber das Nachladen über das Netz wäre mit 26,5 / 0,88² ct noch teurer.
    let mut p = problem(&[26.5; 16], 10.0);
    p.batteries.push(p.batteries[0].clone());
    p.inverters.push(InverterParams { battery_index: Some(1), ..p.inverters[0].clone() });
    p.pv_wh[3..9].fill(4000.0);
    let p = p.validated().unwrap();
    for switchable in [false, true] {
        let search = SearchSettings { battery_pv_switchable: vec![switchable, false], ..SearchSettings::default() };
        let mut settings = soft(0.30, &[(10, vec![50.0; 7])]);
        settings.soft_reserves.insert(0, None);
        eos_ohmrakel::softreserve::prepare_reserves(&p, &search, &mut settings.soft_reserves).unwrap();
        let floor = &settings.soft_reserves[1].as_ref().unwrap().occurrences[0].floor_pct;
        let target = if switchable { 50.0 } else { 10.0 };
        assert!(floor.iter().all(|soc| (soc - target).abs() < 0.5), "{floor:?}");
        let obj = Objective::new(&p, Some(settings)).unwrap();
        let found = DeviceSearch::new(&p, &obj, None, Some(search)).unwrap().solve(None, &[]).unwrap();
        assert!(found.violations.is_empty());
        let result = simulate(&p, &found.plan, 0, None, None).unwrap();
        assert!(result.soc_pct.row(1)[10..].iter().all(|soc| *soc >= target - 2.5), "{:?}", result.soc_pct.row(1));
    }
}

/// Codex Sammel 20.12., P3: Bei einer Simulation ab Slot 4 steht ihr erster Slot an Grenze 5 des Ziels, nicht an Grenze 1.
#[test]
fn feste_reserve_haelt_auch_in_der_teilsimulation_ab_start_slot() {
    let p = problem(&[30.0; 6], 50.0);
    let mut required = vec![0.0; 7];
    required[5] = 50.0; // nur das Ende von Slot 4 verlangt 50 %
    let target = ReserveTargets { floor_percent: vec![0.0; 6], required_percent: required, relaxed_slots: 0 };
    let objective =
        Objective::new(&p, Some(ObjectiveSettings { reserve_targets: vec![Some(target)], ..ObjectiveSettings::default() })).unwrap();
    let plan = held_plan(&p);
    let capacity = p.batteries[0].capacity_wh;
    let suffix = simulate(&p, &plan, 4, Some(&[capacity * 0.5]), None).unwrap();
    assert_eq!(suffix.start_slot, 4);
    assert_eq!(fixed_reserve_holds(capacity, &objective, &suffix, 0), [true, false], "Slot 4 endet an der verlangten Grenze 5");
    // Ab Slot 0 unverändert: Slot 4 erreicht die Reserve, die Slots davor ruhen schon auf demselben Stand.
    let full = simulate(&p, &plan, 0, None, None).unwrap();
    assert_eq!(fixed_reserve_holds(capacity, &objective, &full, 0), [true, true, true, true, true, false]);
}
