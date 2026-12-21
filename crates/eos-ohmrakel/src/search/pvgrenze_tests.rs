//! Vergleich mit EOS v0.4.2 (Bild eos-main:3f332dda), PV-Ladegrenze (#1692). Sollwerte: `testdata/pvgrenze.json`, erzeugt von
//! `tools/ohm-orakel/nachzug-3f332dda/pvgrenze_gen.py` unter Linux/aarch64. Pläne, Tabellen und Zähler exakt, Zielwerte bitgleich.
use serde_json::Value;

use crate::io;
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::objective::Objective;
use crate::search::checks::{Violation, check_plan, repair_plan};
use crate::search::settings::{SearchSettings, SearchSpace};

pub(crate) struct Case {
    pub name: String,
    pub problem: PlanningProblem,
    pub objective: Objective,
    pub settings: SearchSettings,
    pub space: SearchSpace,
    pub raw: Value,
}

/// Der Leser für Suchparameter lehnt `battery_pv_limitable` ab, solange er nicht freigegeben ist; hier setzt der Test es selbst.
pub(crate) fn search_settings_of(raw: &Value) -> SearchSettings {
    let mut value = raw.clone();
    let limitable = value.as_object_mut().unwrap().remove("battery_pv_limitable").unwrap();
    let mut settings = io::search_settings(&value, "search").unwrap();
    settings.battery_pv_limitable = limitable.as_array().unwrap().iter().map(|b| b.as_bool().unwrap()).collect();
    settings
}

pub(crate) fn cases() -> Vec<Case> {
    let doc: Value = serde_json::from_str(include_str!("testdata/pvgrenze.json")).unwrap();
    doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let problem = io::planning_problem(&c["problem"], "problem").unwrap();
            let wanted = io::objective_settings(&c["objective_settings"], "objective").unwrap();
            Case {
                name: c["name"].as_str().unwrap().to_string(),
                objective: Objective::new(&problem, Some(wanted)).unwrap(),
                problem,
                settings: search_settings_of(&c["search_settings"]),
                space: io::search_space(&c["search_space"], "space").unwrap(),
                raw: c.clone(),
            }
        })
        .collect()
}

pub(crate) fn plan_of(value: &Value) -> Plan {
    io::read_plan(value, "plan").unwrap()
}

fn violations(v: &Value) -> Vec<Violation> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| Violation {
            device: x[0].as_str().unwrap().to_string(),
            index: x[1].as_u64().unwrap() as usize,
            slot: x[2].as_u64().unwrap() as usize,
            reason: x[3].as_str().unwrap().to_string(),
        })
        .collect()
}

#[test]
fn pv_limit_possible_like_python() {
    for c in cases() {
        let want: Vec<bool> = c.raw["possible"].as_array().unwrap().iter().map(|b| b.as_bool().unwrap()).collect();
        let got: Vec<bool> =
            (0..c.problem.batteries.len()).map(|b| crate::search::actions::pv_limit_possible(&c.problem, &c.settings, b)).collect();
        assert_eq!(got, want, "{}", c.name);
    }
}

#[test]
fn checks_and_repairs_like_python() {
    let mut fractional = 0;
    for c in cases() {
        for (number, check) in c.raw["checks"].as_array().unwrap().iter().enumerate() {
            let what = format!("{} Plan {number}", c.name);
            let rough = plan_of(&check["rough"]);
            let got = check_plan(&c.problem, &rough, Some(&c.space), Some(&c.settings)).unwrap();
            assert_eq!(got, violations(&check["violations"]), "{what}: check_plan");
            let fixed = repair_plan(&c.problem, &rough, Some(&c.space), Some(&c.settings)).unwrap();
            let want = plan_of(&check["repaired"]);
            assert_eq!(fixed, want, "{what}: repair_plan");
            let again = check_plan(&c.problem, &fixed, Some(&c.space), Some(&c.settings)).unwrap();
            assert_eq!(again, violations(&check["repaired_violations"]), "{what}: check_plan der Reparatur");
            fractional += fixed.battery_pv_charge.data.iter().filter(|&&x| x > 0.0 && x < 1.0).count();
        }
    }
    assert!(fractional > 100, "die Fälle müssen Obergrenzen zwischen 0 und 1 enthalten ({fractional})");
}

#[test]
fn usable_actions_like_python() {
    let doc: Value = serde_json::from_str(include_str!("testdata/pvgrenze.json")).unwrap();
    let list = doc["usable"].as_array().unwrap();
    assert!(list.len() > 100);
    for c in list {
        let action: Vec<f64> = c[0].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        let (state, low, high) = (c[1].as_f64().unwrap(), c[2].as_f64().unwrap(), c[3].as_f64().unwrap());
        let vehicle = c[4].as_bool().unwrap();
        let got = crate::search::dpkernel::usable(&action, state, low, high, vehicle);
        assert_eq!(got, c[5].as_bool().unwrap(), "Aktion {action:?} Stand {state} Fahrzeug {vehicle}");
    }
}

fn float(v: &Value) -> f64 {
    io::float(v, "value").unwrap()
}

fn table_of(v: &Value) -> crate::search::actions::ActionTable {
    use crate::arr::{Arr2, Arr3};
    let shape = |x: &Value| -> Vec<usize> { x["shape"].as_array().unwrap().iter().map(|n| n.as_u64().unwrap() as usize).collect() };
    let (sv, sd, se) = (shape(&v["values"]), shape(&v["valid"]), shape(&v["extra"]));
    assert_eq!(sv, [sd[0], sd[1], 4]);
    assert_eq!(sd, se);
    let flat = |x: &Value| -> Vec<f64> { x["data"].as_array().unwrap().iter().map(float).collect() };
    crate::search::actions::ActionTable {
        values: Arr3 { dims: [sv[0], sv[1], sv[2]], data: flat(&v["values"]) },
        valid: Arr2 { rows: sd[0], cols: sd[1], data: flat(&v["valid"]).iter().map(|&x| x as u8).collect() },
        extra: Arr2 { rows: se[0], cols: se[1], data: flat(&v["extra"]) },
    }
}

fn assert_same_table(got: &crate::search::actions::ActionTable, want: &crate::search::actions::ActionTable, what: &str) {
    assert_eq!(got.valid, want.valid, "{what}: valid");
    assert_eq!(got.values.data.len(), want.values.data.len(), "{what}: Form");
    for (i, (g, w)) in got.values.data.iter().zip(&want.values.data).enumerate() {
        assert!(g.to_bits() == w.to_bits(), "{what}: values[{i}] Rust {g:e}, Python {w:e}");
    }
    for (i, (g, w)) in got.extra.data.iter().zip(&want.extra.data).enumerate() {
        assert!(g.to_bits() == w.to_bits(), "{what}: extra[{i}] Rust {g:e}, Python {w:e}");
    }
}

#[test]
fn action_tables_like_python() {
    use crate::search::actions::battery_actions;
    let mut with_ceilings = 0;
    for c in cases() {
        for (name, base) in [("actions", &c.raw["base"]), ("actions_empty", &c.raw["empty"])] {
            let plan = plan_of(base);
            for (battery, pair) in c.raw[name].as_array().unwrap().iter().enumerate() {
                for (entry, levels) in [None, Some(2)].into_iter().enumerate() {
                    let got = battery_actions(&c.problem, &c.objective, &c.settings, &plan, battery, levels).unwrap();
                    let want = table_of(&pair[entry]);
                    assert_same_table(&got, &want, &format!("{} {name} Akku {battery} Stufen {levels:?}", c.name));
                    with_ceilings += usize::from(got.values.data.chunks(4).any(|row| row[2] > 0.0 && row[2] < 1.0));
                }
            }
        }
    }
    assert!(with_ceilings > 5);
}

#[test]
fn export_limit_ceiling_like_python() {
    use crate::search::actions::{export_limit_ceiling, pv_limit_possible};
    let mut positive = 0;
    for c in cases() {
        let plan = plan_of(&c.raw["empty"]);
        let slots = c.problem.slots();
        for (battery, row) in c.raw["ceiling"].as_array().unwrap().iter().enumerate() {
            if !pv_limit_possible(&c.problem, &c.settings, battery) {
                assert!(row.as_object().unwrap().is_empty(), "{}", c.name);
                continue;
            }
            let wants = |key: &str| -> Vec<f64> { row[key].as_array().unwrap().iter().map(float).collect() };
            for (key, limit) in [("0.0", 0.0), ("1.0", 1.0)] {
                let got = export_limit_ceiling(&c.problem, &plan, battery, &vec![limit; slots], None).unwrap();
                let want = wants(key);
                assert!(
                    got.iter().zip(&want).all(|(g, w)| g.to_bits() == w.to_bits()),
                    "{} Akku {battery} Grenze {key}: {got:?} statt {want:?}",
                    c.name
                );
                positive += got.iter().filter(|&&x| x > 0.0).count();
            }
            let soc = crate::kernel::simulate::simulate(&c.problem, &plan, 0, None, None).unwrap().soc_wh;
            let got = export_limit_ceiling(&c.problem, &plan, battery, &vec![1.0; slots], Some(&soc)).unwrap();
            let want = wants("soc");
            assert!(got.iter().zip(&want).all(|(g, w)| g.to_bits() == w.to_bits()), "{} Akku {battery} mit Ladestand", c.name);
        }
    }
    assert!(positive > 10, "die Fälle müssen Abregelung enthalten ({positive})");
}

#[test]
fn waiting_and_release_like_python() {
    use crate::search::actions::{end_waiting, feed_in_first, release_pv_limit};
    let (mut starts, mut released) = (0, 0);
    for c in cases() {
        let (problem, set) = (&c.problem, &c.settings);
        for (number, entry) in c.raw["waiting"].as_array().unwrap().iter().enumerate() {
            let input = plan_of(&entry["in"]);
            let what = format!("{} Warteplan {number}", c.name);
            assert_eq!(end_waiting(problem, &input, set).unwrap(), plan_of(&entry["end_waiting"]), "{what}: end_waiting");
            let got = feed_in_first(problem, &input, set).unwrap();
            let want = if entry["feed_in_first"].is_null() { None } else { Some(plan_of(&entry["feed_in_first"])) };
            starts += usize::from(want.is_some());
            assert_eq!(got, want, "{what}: feed_in_first");
        }
        for (number, entry) in c.raw["release"].as_array().unwrap().iter().enumerate() {
            let input = plan_of(&entry["in"]);
            let got = release_pv_limit(problem, &c.objective, &input, set, None).unwrap();
            let want = plan_of(&entry["out"]);
            released += usize::from(got != input);
            assert_eq!(got, want, "{} release_pv_limit {number}", c.name);
        }
    }
    assert!(starts > 0 && released > 0, "Starts {starts}, Freigaben {released}");
}

#[test]
fn searches_like_python() {
    use crate::search::search::{DeviceRef, DeviceSearch};
    let mut ceilings = 0;
    for c in cases() {
        for (number, run) in c.raw["runs"].as_array().unwrap().iter().enumerate() {
            let what = format!("{} Lauf {number}", c.name);
            let start = if run["start"].is_null() { None } else { Some(plan_of(&run["start"])) };
            let affected: Vec<DeviceRef> = run["affected"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| DeviceRef::new(r[0].as_str().unwrap(), r[1].as_u64().unwrap() as usize))
                .collect();
            let mut settings = c.settings.clone();
            settings.warm_start_compare = run["compare"].as_bool().unwrap();
            let mut search = DeviceSearch::new(&c.problem, &c.objective, Some(c.space.clone()), Some(settings)).unwrap();
            let found = search.solve(start.as_ref(), &affected).unwrap();
            assert_eq!(found.violations, violations(&run["violations"]), "{what}");
            let want = plan_of(&run["plan"]);
            assert_eq!(found.plan, want, "{what}: Plan");
            ceilings += found.plan.battery_pv_charge.data.iter().filter(|&&x| x > 0.0 && x < 1.0).count();
            let bits =
                |got: f64, want: &Value, name: &str| assert!(got.to_bits() == float(want).to_bits(), "{what}: {name} {got:e} statt {want}");
            bits(found.objective.total_eur, &run["total_eur"], "Zielwert");
            bits(found.start_objective.total_eur, &run["start_total_eur"], "Startwert");
            let trace = run["trace"].as_array().unwrap();
            assert_eq!(trace.len(), found.trace.len(), "{what}: Verlauf {:?}", found.trace);
            for (g, w) in found.trace.iter().zip(trace) {
                bits(*g, w, "Verlauf");
            }
            let s = &found.stats;
            assert_eq!(s.winner, run["winner"].as_str().unwrap(), "{what}: Sieger");
            assert_eq!(s.stop, run["stop"].as_str().unwrap(), "{what}: Abbruch");
            for (name, got) in [
                ("passes", s.passes),
                ("starts", s.starts),
                ("full_simulations", s.full_simulations),
                ("partial_simulations", s.partial_simulations),
            ] {
                assert_eq!(run[name], got, "{what}: {name}");
            }
            for (name, got) in [("accepted", &s.accepted), ("rejected", &s.rejected), ("unchanged", &s.unchanged), ("pruned", &s.pruned)] {
                let wanted: std::collections::BTreeMap<String, usize> = serde_json::from_value(run[name].clone()).unwrap();
                assert_eq!(*got, wanted, "{what}: {name}");
            }
        }
    }
    assert!(ceilings > 5, "die Pläne müssen Obergrenzen zwischen 0 und 1 enthalten ({ceilings})");
}
