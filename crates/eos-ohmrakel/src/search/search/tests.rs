//! Vergleich mit den echten Python-Funktionen (OHM d3745ea0). Sollwerte: `testdata/suche.json`, erzeugt
//! unter Linux/aarch64 von `rust/raw/suche/linux.sh` (`gen.py`). Pläne, Zähler und Sieger exakt, Zielwerte und Verläufe bitgleich.
use std::collections::BTreeMap;

use serde_json::Value;

use super::{DeviceRef, DeviceSearch, check_finite, devices_of, first_changed_slot, run_planning, search_workers};
use crate::io;
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::objective::Objective;
use crate::search::settings::{SearchSettings, SearchSpace};
use crate::search::warmstart::{Signature, WarmStart, empty_plan, secure_full_charge, shift_plan, shifted_start, vehicle_rule_plan};

struct Case {
    name: String,
    problem: PlanningProblem,
    objective: Objective,
    settings: SearchSettings,
    space: SearchSpace,
    raw: Value,
}

/// Fälle der alten Referenz (Python 5ac39467), deren Sollwert seit EOS 0974b4cc überholt ist: Spitzenkappung
/// kappt nur noch bis zur Entladeuntergrenze inkl. Reserve (objective/kernel `shave_peak`, OHM-Nachzug 02).
/// Das neue Verhalten prüft das Orakel `tools/ohm-orakel/nachzug-0974b4cc` (Reserve-/Spitzenfälle grün).
pub(crate) const UEBERHOLT_0974B4CC: [&str; 2] = ["reserve_zwei_unter_start", "reserve_spitze"];

fn cases() -> Vec<Case> {
    let doc: Value = serde_json::from_str(include_str!("../testdata/suche.json")).unwrap();
    doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| !UEBERHOLT_0974B4CC.contains(&c["name"].as_str().unwrap_or_default()))
        .map(|c| {
            let problem = io::planning_problem(&c["problem"], "problem").unwrap();
            let wanted = io::objective_settings(&c["objective_settings"], "objective").unwrap();
            Case {
                name: c["name"].as_str().unwrap().to_string(),
                objective: Objective::new(&problem, Some(wanted)).unwrap(),
                problem,
                settings: io::search_settings(&c["search_settings"], "search").unwrap(),
                space: io::search_space(&c["search_space"], "space").unwrap(),
                raw: c.clone(),
            }
        })
        .collect()
}

fn read_plan(value: &Value) -> Option<Plan> {
    if value.is_null() { None } else { Some(io::read_plan(value, "plan").unwrap()) }
}

/// Vergleicht alles, was die Suche verändert; `thermal_heat_w` hat in Python die Form `(0, n)`.
fn assert_plan(got: &Plan, want: &Plan, what: &str) {
    assert_eq!(first_changed_slot(got, want), None, "{what}: erster abweichender Slot");
    assert_eq!(got.appliance_starts, want.appliance_starts, "{what}: Gerätestarts");
    assert_eq!(got.battery_grid_charge, want.battery_grid_charge, "{what}");
    assert_eq!(got.battery_discharge_limit, want.battery_discharge_limit, "{what}");
    assert_eq!(got.battery_pv_charge, want.battery_pv_charge, "{what}");
    assert_eq!(got.battery_export, want.battery_export, "{what}");
    assert_eq!(got.vehicle_charge, want.vehicle_charge, "{what}");
}

#[test]
fn start_plans_match_python() {
    for c in cases() {
        let (space, set) = (Some(&c.space), Some(&c.settings));
        let empty = empty_plan(&c.problem, space, set).unwrap();
        assert_plan(&empty, &read_plan(&c.raw["empty"]).unwrap(), &format!("{} empty", c.name));
        for rule in c.raw["rules"].as_array().unwrap() {
            let noise = io::float(&rule["noise"], "noise").unwrap();
            let seed = rule["seed"].as_u64().unwrap();
            let got = vehicle_rule_plan(&c.problem, &c.objective, space, set, noise, seed).unwrap();
            let what = format!("{} rule {noise} {seed}", c.name);
            match (got, read_plan(&rule["plan"])) {
                (Some(got), Some(want)) => assert_plan(&got, &want, &what),
                (got, want) => assert_eq!(got.is_some(), want.is_some(), "{what}"),
            }
        }
        let got = secure_full_charge(&c.problem, &c.objective, &empty, space, set).unwrap();
        let want = read_plan(&c.raw["secured"]).unwrap();
        assert_plan(&got, &want, &format!("{} secured", c.name));
        // Ohne Netzladung wäre dieser Test wirkungslos.
        let needed = ["voll_nacht", "voll_ende"].contains(&c.name.as_str());
        assert!(!needed || first_changed_slot(&empty, &got).is_some(), "{}", c.name);
        let busy = read_plan(&c.raw["busy"]).unwrap();
        let got = secure_full_charge(&c.problem, &c.objective, &busy, space, set).unwrap();
        let want = read_plan(&c.raw["busy_secured"]).unwrap();
        assert_plan(&got, &want, &format!("{} busy_secured", c.name));
    }
}

#[test]
fn shifted_plans_match_python() {
    for c in cases() {
        let (space, set) = (Some(&c.space), Some(&c.settings));
        let plan = read_plan(&c.raw["runs"][0]["plan"]).unwrap();
        let empty = read_plan(&c.raw["empty"]).unwrap();
        let first = c.raw["first_changed"].as_u64().map(|s| s as usize);
        assert_eq!(first_changed_slot(&empty, &plan), first, "{}", c.name);
        for entry in c.raw["shifts"].as_array().unwrap() {
            let shift = entry["shift"].as_i64().unwrap();
            let got = shift_plan(&c.problem, &plan, shift, space, set).unwrap();
            let want = read_plan(&entry["plan"]).unwrap();
            assert_plan(&got, &want, &format!("{} shift {shift}", c.name));
        }
        assert!(shift_plan(&c.problem, &plan, -1, space, set).is_err());
    }
}

/// Merkt sich die größte Abweichung und liefert, ob sie genau 0 ist.
fn same(got: f64, want: &Value, worst: &mut f64) -> bool {
    let want = io::float(want, "value").unwrap();
    if got.to_bits() != want.to_bits() {
        *worst = worst.max((got - want).abs());
    }
    got == want
}

/// Mehr Such-Threads als Kerne bringen nichts und halten auf einem Gerät mit einem Kern alles andere auf. Mit Zeitbudget
/// bestimmt die Zahl, welche Startpläne vor der Frist an die Reihe kommen: dort bleibt es bei einem je Startplan.
#[test]
fn such_threads_hoechstens_so_viele_wie_kerne() {
    assert_eq!(search_workers(None, 9, false, 1), 1);
    assert_eq!(search_workers(None, 9, false, 4), 4);
    assert_eq!(search_workers(None, 3, false, 8), 3);
    assert_eq!(search_workers(None, 9, true, 1), 9, "mit Zeitbudget unverändert");
    assert_eq!(search_workers(Some(3), 9, false, 1), 3, "ausdrücklich gesetzt gilt");
    assert_eq!(search_workers(None, 0, false, 4), 1);
}

#[test]
fn searches_match_python() {
    for threads in [Some(1), Some(3), None] {
        compare_searches(threads);
    }
}

fn compare_searches(threads: Option<usize>) {
    let mut worst = 0.0f64;
    let mut problems: Vec<String> = Vec::new();
    let mut runs = 0;
    for c in cases() {
        for (number, run) in c.raw["runs"].as_array().unwrap().iter().enumerate() {
            runs += 1;
            let what = format!("{} Lauf {number}", c.name);
            let start = read_plan(&run["start"]);
            let affected: Vec<DeviceRef> = run["affected"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| DeviceRef::new(r[0].as_str().unwrap(), r[1].as_u64().unwrap() as usize))
                .collect();
            let mut settings = c.settings.clone();
            settings.warm_start_compare = run["compare"].as_bool().unwrap();
            let (space, set) = (Some(c.space.clone()), Some(settings));
            let mut search = DeviceSearch::new(&c.problem, &c.objective, space, set).unwrap();
            search.threads = threads;
            let found = search.solve(start.as_ref(), &affected).unwrap();
            assert!(found.violations.is_empty(), "{what}: {:?}", found.violations);
            let mut check = |ok: bool, text: String| {
                if !ok {
                    problems.push(format!("{what}: {text}"));
                }
            };
            let want = read_plan(&run["plan"]).unwrap();
            let slot = first_changed_slot(&found.plan, &want);
            check(slot.is_none(), format!("Plan weicht ab Slot {slot:?} ab"));
            let total = found.objective.total_eur;
            check(same(total, &run["total_eur"], &mut worst), format!("Zielwert {total:?} statt {}", run["total_eur"]));
            let first = found.start_objective.total_eur;
            check(same(first, &run["start_total_eur"], &mut worst), format!("Startwert {first:?}"));
            let trace = run["trace"].as_array().unwrap();
            let equal =
                trace.len() == found.trace.len() && trace.iter().zip(&found.trace).fold(true, |ok, (w, &g)| same(g, w, &mut worst) && ok);
            check(equal, format!("Verlauf {:?} statt {trace:?}", found.trace));
            let s = &found.stats;
            check(s.winner == run["winner"], format!("Sieger {}", s.winner));
            check(s.stop == run["stop"], format!("Abbruchgrund {}", s.stop));
            for (name, got) in [
                ("passes", s.passes),
                ("starts", s.starts),
                ("full_simulations", s.full_simulations),
                ("partial_simulations", s.partial_simulations),
            ] {
                check(run[name] == got, format!("{name}: {got} statt {}", run[name]));
            }
            for (name, got) in [("accepted", &s.accepted), ("rejected", &s.rejected), ("unchanged", &s.unchanged), ("pruned", &s.pruned)] {
                let wanted: BTreeMap<String, usize> = serde_json::from_value(run[name].clone()).unwrap();
                check(*got == wanted, format!("{name}: {got:?} statt {wanted:?}"));
            }
            for (name, got) in [("excess_eur", &s.excess_eur), ("excess_max_eur", &s.excess_max_eur)] {
                let wanted = run[name].as_object().unwrap();
                let equal = wanted.len() == got.len()
                    && got.iter().fold(true, |ok, (k, &v)| wanted.get(k).is_some_and(|w| same(v, w, &mut worst)) && ok);
                check(equal, format!("{name}: {got:?} statt {wanted:?}"));
            }
        }
    }
    println!("Threads {threads:?}: {runs} Suchläufe, größte Abweichung {worst:e}");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn thermal_devices_are_an_error() {
    let c = cases().remove(0);
    let mut problem = c.problem.clone();
    problem.thermal = vec![crate::devices::thermal::ThermalParams::sample(problem.slots())];
    assert!(DeviceSearch::new(&problem, &c.objective, None, None).is_err());
    let mut search = DeviceSearch::new(&c.problem, &c.objective, None, None).unwrap();
    assert!(search.solve(None, &[DeviceRef::new("thermal", 0)]).is_err());
    assert!(search.solve(None, &[DeviceRef::new("vehicle", 9)]).is_err());
}

#[test]
fn no_time_left_keeps_the_start_plan() {
    let c = cases().remove(0);
    let mut settings = c.settings.clone();
    settings.time_budget_s = Some(0.0);
    let space = Some(c.space.clone());
    let mut search = DeviceSearch::new(&c.problem, &c.objective, space, Some(settings)).unwrap();
    let found = search.solve(None, &[]).unwrap();
    assert_eq!(found.stats.stop, super::STOP_TIME);
    assert_eq!(found.stats.passes, 0);
    assert_eq!(found.trace.len(), 1);
}

fn ids(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn planner_start_matches_python() {
    let mut used = 0;
    for c in cases() {
        let raw = &c.raw["planner"];
        let signature = Signature {
            battery_ids: ids(&raw["battery_ids"]),
            vehicle_ids: ids(&raw["vehicle_ids"]),
            appliance_ids: ids(&raw["appliance_ids"]),
            slots: c.problem.slots(),
            interval_seconds: raw["interval_seconds"].as_i64().unwrap(),
        };
        let plan = read_plan(&c.raw["runs"][0]["plan"]).unwrap();
        let mut previous = WarmStart { plan, start_epoch_s: 1.0e9, signature: signature.clone() };
        let (space, set) = (Some(&c.space), Some(&c.settings));
        for entry in raw["starts"].as_array().unwrap() {
            let elapsed = io::float(&entry["elapsed"], "elapsed").unwrap();
            let now = 1.0e9 + elapsed;
            let got = shifted_start(&c.problem, &signature, now, Some(&previous), space, set);
            let what = format!("{} nach {elapsed} s", c.name);
            match (got.unwrap(), read_plan(&entry["plan"])) {
                (Some(got), Some(want)) => {
                    used += 1;
                    assert_plan(&got, &want, &what);
                }
                (got, want) => assert_eq!(got.is_some(), want.is_some(), "{what}"),
            }
        }
        // Wie Python bei geänderten Geräten: kein Warmstart.
        previous.signature.battery_ids.push("neu".to_string());
        let got = shifted_start(&c.problem, &signature, 1.0e9, Some(&previous), space, set);
        assert_eq!(got.unwrap().is_some(), !raw["changed_signature"].is_null(), "{}", c.name);
        // Der ganze Einstieg liefert denselben kalten Plan wie die Suche.
        let wanted = io::objective_settings(&c.raw["objective_settings"], "objective").unwrap();
        let (p, sp, st) = (&c.problem, &c.space, &c.settings);
        let found = run_planning(p, &wanted, sp, st, &signature, 1.0e9, None, &[]).unwrap();
        assert_plan(&found.plan, &previous.plan, &format!("{} run_planning", c.name));
        let devices = devices_of(&signature, &ids(&raw["changed"])).unwrap();
        let devices: Vec<(String, usize)> = devices.into_iter().map(|d| (d.kind, d.index)).collect();
        let want: Vec<(String, usize)> = serde_json::from_value(raw["devices"].clone()).unwrap();
        assert_eq!(devices, want, "{}", c.name);
        assert!(devices_of(&signature, &["fremd".to_string()]).is_err());
    }
    assert!(used > 0);
}

#[test]
fn objective_of_a_problem_that_differs_in_any_field_is_an_error() {
    type Change = fn(&mut PlanningProblem);
    let changes: [(&str, Change); 21] = [
        ("slot_duration_h", |p| p.slot_duration_h *= 2.0),
        ("pv_wh", |p| p.pv_wh[0] += 1.0),
        ("load_wh", |p| p.load_wh[0] += 1.0),
        ("import_price_per_wh", |p| p.import_price_per_wh[0] += 1.0),
        ("feed_in_tariff_per_wh", |p| p.feed_in_tariff_per_wh[0] += 1.0),
        ("batteries", |p| p.batteries[0].lcos_per_kwh += 1.0),
        ("vehicles", |p| p.vehicles[0].capacity_wh += 1.0),
        ("vehicles.available", |p| p.vehicles[0].available = Some(vec![false])),
        ("inverters", |p| p.inverters[0].max_power_w += 1.0),
        ("inverters (Kurve)", |p| p.inverters[0].ac_to_dc_efficiency_curve = Some(vec![(0.5, 0.5)])),
        ("appliances", |p| p.appliances.push(Default::default())),
        ("appliance_cycles", |p| p.appliance_cycles.push(3)),
        ("thermal", |p| p.thermal.push(crate::devices::thermal::ThermalParams::sample(p.slots()))),
        ("grid.import_limit_w", |p| p.grid.import_limit_w = Some(1234.5)),
        ("grid.export_limit_w", |p| p.grid.export_limit_w = Some(1234.5)),
        ("first_slot_fraction", |p| p.first_slot_fraction *= 0.5),
        ("direct_marketing", |p| p.direct_marketing = !p.direct_marketing),
        ("tail_pv_wh", |p| p.tail_pv_wh.push(1.0)),
        ("tail_load_wh", |p| p.tail_load_wh.push(1.0)),
        ("tail_import_price_per_wh", |p| p.tail_import_price_per_wh.push(1.0)),
        ("tail_feed_in_tariff_per_wh", |p| p.tail_feed_in_tariff_per_wh.push(1.0)),
    ];
    let c = cases().remove(0);
    let mut accepted = Vec::new();
    for (name, change) in changes {
        let mut problem = c.problem.clone();
        change(&mut problem);
        // `prepare` ohne die Prüfung davor; nur die Meldung zur Zugehörigkeit zählt.
        let error = DeviceSearch::prepare(&problem, &c.objective, Some(c.space.clone()), None).err();
        if error.as_deref() != Some("The objective belongs to another problem.") {
            accepted.push(name);
        }
    }
    assert!(accepted.is_empty(), "nicht erkannt: {accepted:?}");
}

#[test]
fn objective_of_an_unchanged_copy_is_accepted() {
    for c in cases() {
        c.problem.kernel_arrays(); // der Zwischenspeicher zählt nicht mit
        let copy = c.problem.clone();
        assert!(DeviceSearch::new(&copy, &c.objective, Some(c.space.clone()), None).is_ok(), "{}", c.name);
    }
    // NaN an Stellen, die `check_supported` zulässt, macht eine Kopie nicht zu einer anderen Aufgabe.
    let c = cases().remove(0);
    let mut problem = c.problem.clone();
    problem.grid.export_limit_w = Some(f64::NAN);
    problem.vehicles[0].discharging_efficiency = f64::NAN;
    let objective = Objective::new(&problem, Some(c.objective.settings.clone())).unwrap();
    let copy = problem.clone();
    assert!(DeviceSearch::new(&copy, &objective, Some(c.space.clone()), None).is_ok());
}

#[test]
fn values_that_are_not_finite_are_an_error() {
    let c = cases().remove(0);
    let plan = read_plan(&c.raw["empty"]).unwrap();
    assert!(check_finite(&plan, 1.0).is_ok());
    assert!(check_finite(&plan, f64::NAN).is_err());
    assert!(check_finite(&plan, f64::INFINITY).is_err());
    let mut broken = plan.clone();
    broken.vehicle_charge[(0, 3)] = f64::NAN;
    assert!(check_finite(&broken, 1.0).is_err());
    let mut broken = plan;
    broken.battery_export[(0, 0)] = f64::NEG_INFINITY;
    assert!(check_finite(&broken, 1.0).is_err());
    // Auch durch den Einstieg: ein Fehler, kein Absturz und kein Plan.
    let mut problem = c.problem.clone();
    problem.import_price_per_wh[5] = f64::INFINITY;
    let objective = Objective::new(&problem, Some(c.objective.settings.clone())).unwrap();
    let found = DeviceSearch::new(&problem, &objective, None, Some(c.settings.clone())).and_then(|mut search| search.solve(None, &[]));
    assert!(found.is_err());
}

#[test]
fn unsupported_problems_are_rejected_at_both_entries() {
    let c = cases().remove(0);
    // Python teilt hier durch null, sobald der Wert gebraucht wird.
    let mut problem = c.problem.clone();
    problem.vehicles[0].charging_efficiency = 0.0;
    let wanted = problem.check_supported().unwrap_err();
    let objective = Objective::new(&problem, Some(c.objective.settings.clone())).unwrap();
    let error = DeviceSearch::new(&problem, &objective, None, None).err();
    assert_eq!(error, Some(wanted.clone()));
    let signature = Signature { slots: problem.slots(), interval_seconds: 3600, ..Default::default() };
    let (set, space, st) = (&c.objective.settings, &c.space, &c.settings);
    let found = run_planning(&problem, set, space, st, &signature, 0.0, None, &[]);
    assert_eq!(found.err(), Some(wanted));
}

/// Sollverhalten aus `rust/raw/suche/nullkapazitaet.py` (Linux): Python bricht bei Kapazität 0 nur ab,
/// wenn die Frist am oder nach dem Ende des Horizonts liegt (`ZeroDivisionError`).
#[test]
fn full_charge_without_capacity_matches_python() {
    use crate::devices::inverter::InverterParams;
    use crate::devices::storage::StorageParams;
    use crate::objective::{FullChargeTarget, ObjectiveSettings};
    let inverter = InverterParams { max_power_w: 5000.0, ..Default::default() };
    for (capacity_wh, deadline_slot, want) in [
        (0.0, 4, Some(1001.2)),
        (0.0, 8, None),
        (0.0, 11, None),
        (5000.0, 4, Some(10.079285123966914)),
        (5000.0, 8, Some(11.279285123966913)),
        (5000.0, 11, Some(11.279285123966913)),
    ] {
        let what = format!("Kapazität {capacity_wh}, Frist {deadline_slot}");
        let battery = StorageParams { capacity_wh, initial_soc_pct: 40.0, ..Default::default() };
        let problem = PlanningProblem {
            slot_duration_h: 1.0,
            pv_wh: vec![0.0; 8],
            load_wh: vec![500.0; 8],
            import_price_per_wh: vec![0.0003; 8],
            feed_in_tariff_per_wh: vec![0.00007; 8],
            batteries: vec![battery],
            inverters: vec![inverter.clone()],
            ..Default::default()
        }
        .validated()
        .unwrap();
        let target = FullChargeTarget { target_soc_pct: 100.0, deadline_slot, hold_slots: 0 };
        let wanted = ObjectiveSettings { full_charge_targets: vec![Some(target)], ..Default::default() };
        let objective = Objective::new(&problem, Some(wanted)).unwrap();
        let empty = empty_plan(&problem, None, None).unwrap();
        let secured = secure_full_charge(&problem, &objective, &empty, None, None);
        let found = DeviceSearch::new(&problem, &objective, None, None).unwrap().solve(None, &[]);
        assert_eq!(secured.is_ok(), want.is_some(), "{what}");
        match want {
            Some(total) => assert_eq!(found.unwrap().objective.total_eur, total, "{what}"),
            None => {
                let error = found.unwrap_err();
                assert!(error.contains("batteries[0].capacity_wh"), "{what}: {error}");
            }
        }
    }
}

/// Befund 07 (14.12.): unvollständige Zeitfenster und Startpläne sind ein Fehler, kein Index-Panic.
#[test]
fn incomplete_appliance_windows_and_start_plans_are_errors() {
    let c = cases().into_iter().find(|c| !c.problem.appliances.is_empty()).expect("Fall mit Gerät");
    let mut space = c.space.clone();
    space.appliances[0].allowed_starts.clear();
    assert!(DeviceSearch::new(&c.problem, &c.objective, Some(space.clone()), Some(c.settings.clone())).is_err());
    assert!(crate::search::checks::repair_plan(&c.problem, &Plan::idle(&c.problem), Some(&space), Some(&c.settings)).is_err());
    let mut plan = Plan::idle(&c.problem);
    plan.appliance_starts = crate::arr::Arr2::filled(plan.appliance_starts.rows, 0, -1);
    assert!(crate::search::checks::repair_plan(&c.problem, &plan, Some(&c.space), Some(&c.settings)).is_err());
}

/// Befund 07 (14.12.): ein Ladestandsgitter mit Obergrenze 0 ist ein Fehler, keine Panic.
#[test]
fn soc_grid_limit_below_the_node_count_is_an_error() {
    let mut settings = SearchSettings::default();
    assert!(settings.validate().is_ok());
    settings.soc_nodes_max = 0;
    assert!(settings.validate().is_err());
}
