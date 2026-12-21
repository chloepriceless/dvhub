//! Wärmesimulation und Zielfunktion des Rust-Kerns gegen Python (OHMRAKEL fab6332f), ohne Suche:
//! je Aufnahme `testdata/ohm-planning/*.json.gz` mit Wärmegeräten die festen Pläne `idle`, `heat_full`, `heat_half`,
//! `heat_alternating` (`solution.fixed_plans`): Simulation (Last, Temperaturen, Strom, Laufanteil, Kelvinstunden)
//! und Zielfunktion müssen bitgleich sein. Druckt `OHM-WAERME-FIXED gleich=<n> abweichend=<m>`.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use eos_ohmrakel::io::parity::Compare;
use eos_ohmrakel::io::{objective_breakdown, objective_settings, planning_problem, read_plan, simulation_result};
use eos_ohmrakel::kernel::simulate::simulate;
use eos_ohmrakel::objective::Objective;
use flate2::read::GzDecoder;
use serde_json::Value;

fn fixture(path: &PathBuf) -> Value {
    let f = std::fs::File::open(path).unwrap();
    let mut v = Vec::new();
    std::io::Read::read_to_end(&mut GzDecoder::new(std::io::BufReader::new(f)), &mut v).unwrap();
    serde_json::from_slice(&v).unwrap()
}

#[test]
fn waerme_simulation_und_zielfunktion_gleich_python() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".json.gz")).collect();
    files.sort();
    let (mut gleich, mut abweichend, mut plans) = (0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for f in &files {
        let rec = fixture(f);
        let Some(task) = rec.get("task").filter(|t| t.is_object()) else { continue };
        if task["problem"]["thermal"].as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let problem = planning_problem(&task["problem"], "problem").unwrap_or_else(|e| panic!("{name}: {e}"));
        let settings = objective_settings(&task["objective_settings"], "objective_settings").unwrap_or_else(|e| panic!("{name}: {e}"));
        let objective = Objective::new(&problem, Some(settings)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let fixed = &rec["solution"]["fixed_plans"];
        let mut cmp = Compare::default();
        // `idle` hat nur die Simulation (kein Zielwert aufgenommen), die anderen beide.
        for (key, has_objective) in [("idle", false), ("heat_full", true), ("heat_half", true), ("heat_alternating", true)] {
            let (plan_json, sim_json) = if key == "idle" { (None, &fixed[key]) } else { (Some(&fixed[key]["plan"]), &fixed[key]["sim"]) };
            let plan = match plan_json {
                Some(p) => read_plan(p, "plan").unwrap(),
                None => eos_ohmrakel::kernel::problem::Plan::idle(&problem),
            };
            let want = simulation_result(sim_json, "sim").unwrap_or_else(|e| panic!("{name}/{key}: {e}"));
            let got = simulate(&problem, &plan, 0, None, None).unwrap_or_else(|e| panic!("{name}/{key}: {e}"));
            cmp.simulation(&format!("{key}.sim"), &want, &got);
            if has_objective {
                let want = objective_breakdown(&fixed[key]["objective"], "objective").unwrap();
                cmp.objective(&format!("{key}.objective"), &want, &objective.evaluate(&plan, &got, None));
            }
            plans += 1;
        }
        // Die Pläne der Suche (kalt, warm gestartet) bewerten Rust und Python gleich.
        for (key, sim_key) in [("cold", true), ("warm4", false)] {
            let case = &rec["solution"][key];
            let plan = read_plan(&case["plan"], "plan").unwrap();
            let got = simulate(&problem, &plan, 0, None, None).unwrap_or_else(|e| panic!("{name}/{key}: {e}"));
            if sim_key {
                let want = simulation_result(&case["sim"], "sim").unwrap_or_else(|e| panic!("{name}/{key}: {e}"));
                cmp.simulation(&format!("{key}.sim"), &want, &got);
            }
            let want = objective_breakdown(&case["objective"], "objective").unwrap();
            cmp.objective(&format!("{key}.objective"), &want, &objective.evaluate(&plan, &got, None));
            plans += 1;
        }
        if cmp.diffs.is_empty() {
            gleich += 1;
        } else {
            abweichend += 1;
            let d = &cmp.diffs[0];
            lines.push(format!("{name}: {} Felder, erstes {} [{}] python={} rust={}", cmp.diffs.len(), d.field, d.index, d.python, d.rust));
        }
    }
    for l in lines.iter().take(10) {
        println!("DIFF {l}");
    }
    println!("OHM-WAERME-FIXED gleich={gleich} abweichend={abweichend} plaene={plans}");
    assert!(abweichend == 0 && gleich >= 61, "OHM-WAERME-FIXED: gleich={gleich} abweichend={abweichend}");
}
