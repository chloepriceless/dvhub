//! Gestrecktes Laden unter einer Einspeisegrenze: Physik des Überlauf-Ladens und die Regel dazu.
#![allow(clippy::unwrap_used)]
use eos_ohmrakel::devices::inverter::InverterParams;
use eos_ohmrakel::devices::storage::StorageParams;
use eos_ohmrakel::kernel::core::PV_CHARGE_OVERFLOW;
use eos_ohmrakel::kernel::problem::{GridConnection, Plan, PlanningProblem};
use eos_ohmrakel::kernel::simulate::{SimulationResult, simulate};
use eos_ohmrakel::objective::Objective;
use eos_ohmrakel::search::stretch::{CAUTIOUS_FACTOR, Room, Stretched, stretch_pv_charge};

const SLOTS: usize = 192;

/// Klarer Junitag, 10 kWp ≙ 8,4 kW Spitze, 15-min-Slots ab Mitternacht.
fn summer(hour: f64) -> f64 {
    let (rise, set) = (5.25, 21.6);
    if hour <= rise || hour >= set { 0.0 } else { 8400.0 * (std::f64::consts::PI * (hour - rise) / (set - rise)).sin().powf(1.6) }
}
fn house(hour: f64) -> f64 {
    let on = |a: f64, b: f64, w: f64| if hour >= a && hour < b { w } else { 0.0 };
    250.0 + on(6.5, 8.5, 350.0) + on(11.75, 13.0, 500.0) + on(17.5, 22.0, 700.0) + on(8.0, 23.0, 150.0)
}

fn site(kwp: f64, kwh: f64, soc: f64, limit: Option<f64>, pv: &dyn Fn(usize, f64) -> f64) -> PlanningProblem {
    let hours: Vec<(usize, f64)> = (0..SLOTS).map(|t| (t / 96, (t % 96) as f64 / 4.0)).collect();
    PlanningProblem {
        slot_duration_h: 0.25,
        pv_wh: hours.iter().map(|(d, h)| pv(*d, h + 0.125) * kwp / 10.0 / 4.0).collect(),
        load_wh: hours.iter().map(|(_, h)| house(*h) * (kwp / 10.0).sqrt() / 4.0).collect(),
        import_price_per_wh: vec![0.32e-3; SLOTS],
        feed_in_tariff_per_wh: vec![0.0778e-3; SLOTS],
        batteries: vec![StorageParams {
            capacity_wh: kwh * 1000.0,
            initial_soc_pct: soc,
            min_soc_pct: 10.0,
            charging_efficiency: 0.95,
            discharging_efficiency: 0.95,
            max_charge_power_w: kwh * 500.0,
            max_discharge_power_w: kwh * 500.0,
            ..Default::default()
        }],
        inverters: vec![InverterParams { max_power_w: kwp * 1000.0, ..Default::default() }],
        grid: GridConnection { import_limit_w: None, export_limit_w: limit },
        ..Default::default()
    }
    .validated()
    .unwrap()
}
fn scaled(p: &PlanningProblem, factor: f64) -> PlanningProblem {
    let mut q = p.clone();
    q.pv_wh.iter_mut().for_each(|x| *x *= factor);
    q.validated().unwrap()
}
fn peak_soc(r: &SimulationResult, day: usize) -> f64 {
    (day * 96..(day + 1) * 96).map(|t| r.soc_pct[(0, t)]).fold(0.0, f64::max)
}

fn run(p: &PlanningProblem, plan: &Plan) -> SimulationResult {
    simulate(p, plan, 0, None, None).unwrap()
}
fn stretch(p: &PlanningProblem) -> Option<Stretched> {
    let objective = Objective::new(p, None).unwrap();
    stretch_pv_charge(p, &objective, &Plan::idle(p), CAUTIOUS_FACTOR, None).unwrap()
}
/// Abregelung, die am Tag kein Plan vermeiden kann: Überlauf ohne das, was Ladeleistung und freier Platz aufnehmen.
fn unavoidable_wh(p: &PlanningProblem, r: &SimulationResult, day: usize) -> f64 {
    let b = &p.batteries[0];
    let limit = p.grid.export_limit_w.unwrap() / 4.0;
    let over: Vec<f64> = (day * 96..(day + 1) * 96).map(|t| (p.pv_wh[t] - p.load_wh[t] - limit).max(0.0)).collect();
    let low = (day * 96..(day + 1) * 96).map(|t| r.soc_wh[(0, t)]).fold(f64::INFINITY, f64::min);
    let room = (b.capacity_wh - low) / b.charging_efficiency;
    let takes: f64 = over.iter().map(|o| o.min(b.max_charge_power_w / 4.0)).sum();
    over.iter().sum::<f64>() - takes.min(room)
}
fn curtailed(r: &SimulationResult, day: usize) -> f64 {
    r.export_curtailed_wh[day * 96..(day + 1) * 96].iter().sum()
}

const SIZES: [(f64, f64); 7] = [(10., 5.), (10., 10.), (10., 20.), (20., 20.), (20., 40.), (30., 60.), (30., 100.)];

/// Drei Slots ohne Last: unter der Grenze, darüber, weit darüber.
fn three_slots(limit: Option<f64>) -> PlanningProblem {
    PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: vec![5000.0, 7000.0, 12_000.0],
        load_wh: vec![0.0; 3],
        import_price_per_wh: vec![0.32e-3; 3],
        feed_in_tariff_per_wh: vec![0.0778e-3; 3],
        batteries: vec![StorageParams {
            capacity_wh: 20_000.0,
            initial_soc_pct: 10.0,
            charging_efficiency: 1.0,
            discharging_efficiency: 1.0,
            max_charge_power_w: 4000.0,
            max_discharge_power_w: 4000.0,
            ..Default::default()
        }],
        inverters: vec![InverterParams { max_power_w: 20_000.0, ..Default::default() }],
        grid: GridConnection { import_limit_w: None, export_limit_w: limit },
        ..Default::default()
    }
    .validated()
    .unwrap()
}

#[test]
fn ueberlauf_laedt_nur_ueber_der_grenze() {
    let p = three_slots(Some(6000.0));
    let mut plan = Plan::idle(&p);
    let soc = |r: &SimulationResult| [r.soc_wh[(0, 1)], r.soc_wh[(0, 2)], r.final_soc_wh[0]];
    // Sofortiges Laden: überall die volle Ladeleistung.
    let r = run(&p, &plan);
    assert_eq!((soc(&r), &r.grid_export_wh[..]), ([6000.0, 10_000.0, 14_000.0], &[1000.0, 3000.0, 6000.0][..]));
    // Nur Überlauf: 0, 1000, dann die Ladeleistung; die Grenze hält genau, der Rest ist abgeregelt.
    plan.battery_pv_charge.data.fill(PV_CHARGE_OVERFLOW);
    let r = run(&p, &plan);
    assert_eq!((soc(&r), &r.grid_export_wh[..]), ([2000.0, 3000.0, 7000.0], &[5000.0, 6000.0, 6000.0][..]));
    assert_eq!(r.export_curtailed_wh, vec![0.0, 0.0, 2000.0]);
    // Überlauf mit Mindestleistung 2 kW: je Slot das Größere.
    plan.battery_pv_charge.data.fill(PV_CHARGE_OVERFLOW + 0.5);
    let r = run(&p, &plan);
    assert_eq!((soc(&r), &r.grid_export_wh[..]), ([4000.0, 6000.0, 10_000.0], &[3000.0, 5000.0, 6000.0][..]));
    // Ohne Grenze läuft nichts über.
    let free = three_slots(None);
    plan.battery_pv_charge.data.fill(PV_CHARGE_OVERFLOW);
    assert_eq!(soc(&run(&free, &plan)), [2000.0; 3]);
}

#[test]
fn klarer_tag_fast_ohne_vermeidbare_abregelung_und_abends_voll() {
    for (kwp, kwh) in SIZES {
        let p = site(kwp, kwh, 35.0, Some(kwp * 600.0), &|_, h| summer(h));
        let (before, s) = (run(&p, &Plan::idle(&p)), stretch(&p).unwrap());
        let after = run(&p, &s.plan);
        for day in 0..2 {
            let (old, new, least) = (curtailed(&before, day), curtailed(&after, day), unavoidable_wh(&p, &after, day));
            println!("{kwp}/{kwh} Tag {day}: abgeregelt {old:.0} -> {new:.0} Wh, unvermeidbar {least:.0}");
            assert!(new < old, "{kwp}/{kwh} Tag {day}");
            // Höchstens ein Zehntel des Gewinns, den ein allwissender Plan mit demselben freien Platz hätte, bleibt liegen.
            assert!(new - least <= 0.1 * (old - least).max(0.0) + 1.0, "{kwp}/{kwh} Tag {day}: {new} statt {least}");
            assert!(peak_soc(&after, day) > 99.5, "{kwp}/{kwh} Tag {day}");
        }
        let cap = p.grid.export_limit_w.unwrap() / 4.0;
        assert!(after.grid_export_wh.iter().all(|w| *w <= cap + 1e-9));
        assert!(after.total_balance_eur < before.total_balance_eur, "{kwp}/{kwh}: teurer");
    }
}

#[test]
fn weniger_pv_als_prognostiziert_und_trotzdem_so_voll_wie_bisher() {
    for (kwp, kwh) in SIZES {
        let p = site(kwp, kwh, 35.0, Some(kwp * 600.0), &|_, h| summer(h));
        let s = stretch(&p).unwrap();
        for real in [0.7, 0.5] {
            let q = scaled(&p, real);
            let (old, new) = (run(&q, &Plan::idle(&q)), run(&q, &s.plan));
            for day in 0..2 {
                let (a, b) = (peak_soc(&old, day), peak_soc(&new, day));
                assert!(b >= a - 0.5, "{kwp}/{kwh} PV {real} Tag {day}: {b} statt {a}");
            }
        }
    }
}

#[test]
fn wolkiger_morgen_klarer_mittag() {
    let p = site(10.0, 10.0, 35.0, Some(6000.0), &|_, h| if h < 11.0 { 0.2 * summer(h) } else { summer(h) });
    let (before, after) = (run(&p, &Plan::idle(&p)), run(&p, &stretch(&p).unwrap().plan));
    for day in 0..2 {
        let (old, new, least) = (curtailed(&before, day), curtailed(&after, day), unavoidable_wh(&p, &after, day));
        println!("Tag {day}: abgeregelt {old:.0} -> {new:.0} Wh, unvermeidbar {least:.0}");
        assert!(new - least <= 0.1 * (old - least).max(0.0) + 1.0, "Tag {day}: {new} statt {least}");
        assert!(peak_soc(&after, day) > 99.5);
    }
}

#[test]
fn ohne_ueberschreitung_bleibt_der_plan_unveraendert() {
    // Wintertag, keine Grenze, Direktvermarktung.
    assert!(stretch(&site(10.0, 10.0, 35.0, Some(6000.0), &|_, h| 0.25 * summer(h))).is_none());
    assert!(stretch(&site(10.0, 10.0, 35.0, None, &|_, h| summer(h))).is_none());
    let mut p = site(10.0, 10.0, 35.0, Some(6000.0), &|_, h| summer(h));
    p.direct_marketing = true;
    assert!(stretch(&p.validated().unwrap()).is_none());
    // Trüber erster, klarer zweiter Tag: nur der zweite ändert sich.
    let p = site(10.0, 10.0, 35.0, Some(6000.0), &|d, h| if d == 0 { 0.25 * summer(h) } else { summer(h) });
    let s = stretch(&p).unwrap();
    let changed: Vec<usize> = (0..SLOTS).filter(|&t| s.plan.battery_pv_charge[(0, t)] != 1.0).collect();
    assert!(!changed.is_empty() && changed.iter().all(|t| *t >= 96));
}

#[test]
fn vorgaben_des_plans_bleiben() {
    let mut p = site(10.0, 10.0, 35.0, Some(6000.0), &|_, h| summer(h));
    p.batteries[0].max_soc_pct = 80.0;
    p.batteries[0].full_charge_hold_slots = 30;
    (40..44).for_each(|t| p.feed_in_tariff_per_wh[t] = 0.0);
    let p = p.validated().unwrap();
    let mut plan = Plan::idle(&p);
    plan.battery_pv_charge[(0, 36)] = 0.0;
    plan.battery_grid_charge[(0, 37)] = 0.5;
    let s = stretch_pv_charge(&p, &Objective::new(&p, None).unwrap(), &plan, CAUTIOUS_FACTOR, None).unwrap().unwrap();
    let pv = |t: usize| s.plan.battery_pv_charge[(0, t)];
    assert!((0..30).chain(40..44).chain([37]).all(|t| pv(t) == 1.0));
    assert_eq!(pv(36), 0.0);
    assert!((38..40).all(|t| pv(t) >= PV_CHARGE_OVERFLOW), "{:?}", (30..60).map(pv).collect::<Vec<_>>());
    let mut other = s.plan.clone();
    other.battery_pv_charge = plan.battery_pv_charge.clone();
    assert!(other == plan, "nur das PV-Laden darf sich ändern");
    assert!(peak_soc(&run(&p, &s.plan), 0) <= 80.0 + 1e-9);
}

fn with_room(p: &PlanningProblem) -> Option<Stretched> {
    let objective = Objective::new(p, None).unwrap();
    let room = Room { export_levels: vec![vec![0.25, 0.5, 0.75, 1.0]] };
    stretch_pv_charge(p, &objective, &Plan::idle(p), CAUTIOUS_FACTOR, Some(&room)).unwrap()
}
fn exports(s: &Stretched) -> Vec<usize> {
    (0..SLOTS).filter(|&t| s.plan.battery_export[(0, t)] > 0.0).collect()
}

#[test]
fn platz_schaffen_am_zweiten_tag() {
    for (kwp, kwh) in SIZES {
        let p = site(kwp, kwh, 35.0, Some(kwp * 600.0), &|_, h| summer(h));
        let (a, b) = (stretch(&p).unwrap(), with_room(&p).unwrap());
        let (ra, rb) = (run(&p, &a.plan), run(&p, &b.plan));
        let cap = p.grid.export_limit_w.unwrap() / 4.0;
        println!(
            "{kwp}/{kwh}: abgeregelt Tag 1 {:.1} -> {:.1} kWh, eingespeist {:.1} kWh, €: {:.2} -> {:.2}",
            curtailed(&ra, 1) / 1e3,
            curtailed(&rb, 1) / 1e3,
            (rb.grid_export_wh.iter().sum::<f64>() - ra.grid_export_wh.iter().sum::<f64>()) / 1e3,
            a.objective.total_eur,
            b.objective.total_eur
        );
        assert!(curtailed(&rb, 1) < curtailed(&ra, 1) && b.objective.total_eur < a.objective.total_eur);
        assert!(rb.grid_export_wh.iter().all(|w| *w <= cap + 1e-9), "{kwp}/{kwh}: über der Grenze");
        assert!(exports(&b).iter().all(|t| p.pv_wh[*t] - p.load_wh[*t] < cap), "{kwp}/{kwh}: in der Mittagsspitze");
        // Auch mit 70 % und 50 % der PV wieder so voll wie beim sofortigen Laden, ohne mehr Netzbezug.
        for real in [0.7, 0.5] {
            let q = scaled(&p, real);
            let (old, new) = (run(&q, &Plan::idle(&q)), run(&q, &b.plan));
            for day in 0..2 {
                assert!(peak_soc(&new, day) >= peak_soc(&old, day) - 0.5, "{kwp}/{kwh} PV {real} Tag {day}");
            }
        }
    }
}

#[test]
fn trueber_folgetag_und_teurer_akku_entladen_nicht() {
    let p = site(10.0, 10.0, 35.0, Some(6000.0), &|d, h| if d == 1 { 0.25 * summer(h) } else { summer(h) });
    assert!(exports(&with_room(&p).unwrap()).iter().all(|t| *t < 48));
    // Akkukosten über der Vergütung: nur strecken.
    let mut p = site(10.0, 10.0, 35.0, Some(6000.0), &|_, h| summer(h));
    p.batteries[0].lcos_per_kwh = 0.09;
    assert!(exports(&with_room(&p.validated().unwrap()).unwrap()).is_empty());
}

#[test]
fn reserve_ueber_nacht_haelt() {
    for reserve in [30.0, 50.0] {
        let mut p = site(10.0, 10.0, 35.0, Some(6000.0), &|_, h| summer(h));
        p.batteries[0].discharge_floor_pct = Some(vec![reserve; SLOTS]);
        let p = p.validated().unwrap();
        let s = with_room(&p).unwrap();
        let r = run(&p, &s.plan);
        assert!(exports(&s).iter().all(|t| *t + 1 >= SLOTS || r.soc_pct[(0, t + 1)] >= reserve - 1e-6), "{reserve}");
    }
}

#[test]
fn ohne_direktvermarktung_speist_nur_die_eigene_freigabe() {
    let p = three_slots(Some(6000.0));
    let mut plan = Plan::idle(&p);
    plan.battery_pv_charge.data.fill(0.0);
    plan.battery_export.data.fill(1.0);
    let held = run(&p, &plan);
    assert_eq!(held.grid_export_wh, vec![5000.0, 6000.0, 6000.0]);
    plan.battery_export.data.fill(3.0);
    // 2000 Wh im Akku, Lücke im ersten Slot 1000 Wh, danach keine.
    let r = run(&p, &plan);
    assert_eq!((&r.grid_export_wh[..], r.final_soc_wh[0]), (&[6000.0, 6000.0, 6000.0][..], 1000.0));
}

/// Kleine Anlage in Stunden-Slots (Befunde 07 Codex 14.12.): 4 kWh, 25 % Start und Minimum, 4 kW, verlustfrei.
fn small(pv_kwh: &[f64], load_kwh: &[f64], import_ct: f64, tariff_ct: &[f64], inverter_w: f64) -> PlanningProblem {
    let n = pv_kwh.len();
    PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: pv_kwh.iter().map(|k| k * 1000.0).collect(),
        load_wh: load_kwh.iter().map(|k| k * 1000.0).collect(),
        import_price_per_wh: vec![import_ct / 100_000.0; n],
        feed_in_tariff_per_wh: tariff_ct.iter().map(|c| c / 100_000.0).collect(),
        batteries: vec![StorageParams {
            capacity_wh: 4000.0,
            initial_soc_pct: 25.0,
            min_soc_pct: 25.0,
            charging_efficiency: 1.0,
            discharging_efficiency: 1.0,
            max_charge_power_w: 4000.0,
            max_discharge_power_w: 4000.0,
            ..Default::default()
        }],
        inverters: vec![InverterParams { max_power_w: inverter_w, ..Default::default() }],
        grid: GridConnection { import_limit_w: None, export_limit_w: Some(3000.0) },
        ..Default::default()
    }
    .validated()
    .unwrap()
}
fn room_of(p: &PlanningProblem) -> Option<Stretched> {
    let objective = Objective::new(p, None).unwrap();
    let room = Room { export_levels: vec![vec![0.25, 0.5, 0.75, 1.0]] };
    stretch_pv_charge(p, &objective, &Plan::idle(p), CAUTIOUS_FACTOR, Some(&room)).unwrap()
}

#[test]
fn platz_schaffen_fuer_morgen_laesst_den_vortag_voll() {
    let tariff = [8.0, 8.0, 8.0, 0.0, 0.0, 0.0, 0.0, 8.0];
    let p = small(&[2.0, 5.0, 2.0, 0.0, 0.0, 0.0, 0.0, 9.0], &[0.0; 8], 32.0, &tariff, 20_000.0);
    let before = run(&p, &Plan::idle(&p));
    let plan = room_of(&p).map_or_else(|| Plan::idle(&p), |s| s.plan);
    for real in [1.0, 0.5] {
        let q = scaled(&p, real);
        let (old, new) = (run(&q, &Plan::idle(&q)), run(&q, &plan));
        // Am Abend des ersten Tages (Slot 3) so voll wie beim sofortigen Laden.
        assert!(new.soc_wh[(0, 3)] >= old.soc_wh[(0, 3)] - 4.0, "PV {real}: {} statt {}", new.soc_wh[(0, 3)], old.soc_wh[(0, 3)]);
    }
    assert!(before.soc_wh[(0, 3)] > 3999.0);
}

#[test]
fn platz_schaffen_erhoeht_den_netzbezug_nicht_ueber_das_gestreckte_laden() {
    let tariff = [8.0, 8.0, 0.0, 8.0, 8.0];
    let p = small(&[2.0, 0.0, 2.0, 0.0, 9.0], &[0.0, 0.3, 0.0, 0.0, 0.0], 20.0, &tariff, 20_000.0);
    let q = scaled(&p, 0.5);
    let imported = |plan: &Plan| run(&q, plan).grid_import_wh.iter().sum::<f64>();
    let plain = stretch(&p).map_or_else(|| Plan::idle(&p), |s| s.plan);
    let plan = room_of(&p).map_or_else(|| Plan::idle(&p), |s| s.plan);
    assert!(imported(&plan) <= imported(&plain) + 10.0, "{} statt {}", imported(&plan), imported(&plain));
}

#[test]
fn abregelung_am_wechselrichter_wird_gestreckt() {
    let p = small(&[3.0, 6.0], &[0.0; 2], 32.0, &[8.0, 8.0], 3000.0);
    let before = run(&p, &Plan::idle(&p));
    assert_eq!(before.export_curtailed_wh, vec![0.0, 0.0]);
    assert!(before.inverter_curtailed_wh[1] > 2999.0);
    let s = stretch(&p).expect("gestreckt");
    let after = run(&p, &s.plan);
    assert!(after.grid_export_wh.iter().sum::<f64>() > before.grid_export_wh.iter().sum::<f64>() + 2999.0);
}
