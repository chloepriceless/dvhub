//! Lösungsebene für ALLE Planungsaufnahmen `testdata/ohm-planning/*.json.gz` (Python Akkudoktor-EOS main 0974b4cc): kalte Suche
//! (`solution.cold`) und Suche ab dem um 4 Slots verschobenen Plan (`solution.warm4`) – Plan, Zielwert, Startwert, Verlauf und
//! Zähler müssen gleich sein. Gegenstück zu `ohm_thermal_suche.rs` (das nur Wärmefälle prüft) für den OHMRAKEL-Nachzug
//! (Vollladung halten, Reserve, #1631). Fälle ohne `task` (Python-Fehler) und ohne `solution` werden übersprungen.
//! Druckt `OHM-NACHZUG-LOESUNG gleich=<n> abweichend=<m> plaene=<k>`.
//! Umgebung: `OHM_FAELLE=a,b` beschränkt auf Fälle (Teilstring des Dateinamens); `OHM_FAELLE=@alt` nur die 160 alten, `@neu` nur die 29 neuen.
#![allow(clippy::unwrap_used)]
// Auf Nicht-aarch64-Zielen entfällt der bitgleiche Test; seine Hilfen bleiben für Auswertungen stehen.
#![cfg_attr(not(target_arch = "aarch64"), allow(dead_code, unused_imports))]

use std::collections::BTreeMap;
use std::path::PathBuf;

use eos_ohmrakel::io::parity::Compare;
use eos_ohmrakel::io::{floats, objective_breakdown, objective_settings, planning_problem, read_plan, search_settings, search_space};
use eos_ohmrakel::objective::Objective;
use eos_ohmrakel::search::search::{DeviceSearch, SearchResult};
use eos_ohmrakel::search::warmstart::shift_plan;
use flate2::read::GzDecoder;
use serde_json::Value;

fn fixture(path: &PathBuf) -> Value {
    let f = std::fs::File::open(path).unwrap();
    let mut v = Vec::new();
    std::io::Read::read_to_end(&mut GzDecoder::new(std::io::BufReader::new(f)), &mut v).unwrap();
    serde_json::from_slice(&v).unwrap()
}

fn counts(v: &Value) -> BTreeMap<String, usize> {
    v.as_object().map(|o| o.iter().map(|(k, n)| (k.clone(), n.as_u64().unwrap() as usize)).collect()).unwrap_or_default()
}

/// Vergleicht ein Suchergebnis mit der Aufnahme `case` (`cold` oder `warm4`); Abweichungen als Zeilen.
fn compare(case: &Value, found: &SearchResult, label: &str, lines: &mut Vec<String>) {
    let mut cmp = Compare::default();
    cmp.plan("plan", &read_plan(&case["plan"], "plan").unwrap(), &found.plan);
    cmp.objective("objective", &objective_breakdown(&case["objective"], "objective").unwrap(), &found.objective);
    cmp.objective("start_objective", &objective_breakdown(&case["start_objective"], "start_objective").unwrap(), &found.start_objective);
    cmp.row("trace", &floats(&case["trace"], "trace").unwrap(), &found.trace);
    for d in cmp.diffs.iter().take(3) {
        lines.push(format!("{label}: {} [{}] python={} rust={} ({} Werte)", d.field, d.index, d.python, d.rust, d.count));
    }
    let s = &found.stats;
    let mut check = |name: &str, python: String, rust: String| {
        if python != rust {
            lines.push(format!("{label}: {name} python={python} rust={rust}"));
        }
    };
    check("winner", case["winner"].as_str().unwrap().to_string(), s.winner.clone());
    check("stop", case["stop"].as_str().unwrap().to_string(), s.stop.clone());
    check("passes", case["passes"].to_string(), s.passes.to_string());
    if case.get("starts").is_some() {
        check("starts", case["starts"].to_string(), s.starts.to_string());
    }
    if case.get("full_simulations").is_some() {
        check("full_simulations", case["full_simulations"].to_string(), s.full_simulations.to_string());
        check("partial_simulations", case["partial_simulations"].to_string(), s.partial_simulations.to_string());
        for (name, rust) in [("accepted", &s.accepted), ("rejected", &s.rejected), ("unchanged", &s.unchanged), ("pruned", &s.pruned)] {
            check(name, format!("{:?}", counts(&case[name])), format!("{rust:?}"));
        }
    }
    check("violations", case["violations"].as_array().map_or(0, Vec::len).to_string(), found.violations.len().to_string());
}

/// Bitgleich gegen Python gilt nur auf aarch64 (Plattform der Aufnahmen).
#[test]
#[cfg(target_arch = "aarch64")]
fn nachzug_loesung_gleich_python() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let only: Vec<String> = std::env::var("OHM_FAELLE").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let neu: Vec<String> =
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-nachzug/neue-faelle.txt"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".json.gz")).collect();
    files.sort();
    let (mut gleich, mut abweichend, mut plaene) = (0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let stem = name.trim_end_matches(".json.gz");
        let selected = match only.first().map(String::as_str) {
            None => true,
            Some("@alt") => !neu.iter().any(|n| n == stem), // die 160 Fälle von fab6332f
            Some("@neu") => neu.iter().any(|n| n == stem),  // die 29 neuen Fälle (testdata/ohm-nachzug/neue-faelle.txt)
            Some(_) => only.iter().any(|o| name.contains(o.as_str())),
        };
        if !selected {
            continue;
        }
        let rec = fixture(f);
        let Some(task) = rec.get("task").filter(|t| t.is_object()) else { continue };
        if rec.get("solution").is_none_or(|s| !s.is_object()) {
            continue; // Python-Planung endete mit Fehler (error.stage = planning)
        }
        let problem = planning_problem(&task["problem"], "problem").unwrap_or_else(|e| panic!("{name}: {e}"));
        let settings = objective_settings(&task["objective_settings"], "objective_settings").unwrap();
        let objective = Objective::new(&problem, Some(settings)).unwrap();
        let space = search_space(&task["search_space"], "search_space").unwrap();
        let search = search_settings(&task["search_settings"], "search_settings").unwrap();
        let before = lines.len();
        // kalt
        let mut run = DeviceSearch::new(&problem, &objective, Some(space.clone()), Some(search.clone())).unwrap();
        match run.solve(None, &[]) {
            Ok(found) => {
                let heat: f64 = found.plan.thermal_heat_w.data.iter().sum();
                println!(
                    "FALL {name} kalt: Wärme {heat:.0} W-Slots, Thermal angenommen {:?} abgelehnt {:?}",
                    found.stats.accepted.get("thermal"),
                    found.stats.rejected.get("thermal")
                );
                compare(&rec["solution"]["cold"], &found, &format!("{name} cold"), &mut lines)
            }
            Err(e) => lines.push(format!("{name} cold: Fehler {e}")),
        }
        plaene += 1;
        // warm: Python-Plan der kalten Suche, um 4 Slots verschoben
        let python_plan = read_plan(&rec["solution"]["cold"]["plan"], "plan").unwrap();
        let start = shift_plan(&problem, &python_plan, 4, Some(&space), Some(&search)).unwrap();
        let mut warm_cmp = Compare::default();
        warm_cmp.plan("start", &read_plan(&rec["solution"]["warm4"]["start"], "start").unwrap(), &start);
        for d in warm_cmp.diffs.iter().take(3) {
            lines.push(format!("{name} warm4: Startplan {} [{}] python={} rust={}", d.field, d.index, d.python, d.rust));
        }
        let mut run = DeviceSearch::new(&problem, &objective, Some(space.clone()), Some(search.clone())).unwrap();
        match run.solve(Some(&start), &[]) {
            Ok(found) => compare(&rec["solution"]["warm4"], &found, &format!("{name} warm4"), &mut lines),
            Err(e) => lines.push(format!("{name} warm4: Fehler {e}")),
        }
        plaene += 1;
        if lines.len() == before {
            gleich += 1;
        } else {
            abweichend += 1;
        }
    }
    for l in lines.iter().take(40) {
        println!("DIFF {l}");
    }
    println!("OHM-NACHZUG-LOESUNG gleich={gleich} abweichend={abweichend} plaene={plaene}");
    assert!(abweichend == 0 && (gleich >= 180 || !only.is_empty()), "OHM-NACHZUG-LOESUNG: gleich={gleich} abweichend={abweichend}");
}
