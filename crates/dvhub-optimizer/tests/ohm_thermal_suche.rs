//! Die Suche über Wärmegeräte (Heizplan mit HiGHS, Wärmezüge, Warmstart) gegen Python (OHMRAKEL fab6332f) auf
//! Lösungsebene: je Aufnahme `testdata/ohm-planning/*.json.gz` mit Wärmegeräten die kalte Suche (`solution.cold`) und
//! die Suche ab dem um 4 Slots verschobenen Plan (`solution.warm4`): Plan, Zielwert, Startwert, Verlauf und Zähler
//! müssen gleich sein. Druckt `OHM-WAERME-SUCHE gleich=<n> abweichend=<m>`.
//! Umgebung: `OHM_WAERME_FAELLE=a,b` beschränkt auf Fälle (Teilstring des Dateinamens).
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

/// Bitgleich gegen Python gilt nur auf aarch64, der Plattform, auf der die Aufnahmen entstanden sind (Python rechnet je CPU
/// anders: FMA-Verträge, libm). Auf armv7 und x86_64 gilt `waerme_suche_gleichwertig` („gleiche Qualität“, Entscheidung
/// Christin/Koordinator 09.12.).
#[test]
#[cfg(target_arch = "aarch64")]
fn waerme_suche_gleich_python() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let only: Vec<String> = std::env::var("OHM_WAERME_FAELLE").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".json.gz")).collect();
    files.sort();
    let (mut gleich, mut abweichend, mut plaene) = (0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        if !only.is_empty() && !only.iter().any(|o| name.contains(o.as_str())) {
            continue;
        }
        let rec = fixture(f);
        let Some(task) = rec.get("task").filter(|t| t.is_object()) else { continue };
        if task["problem"]["thermal"].as_array().is_none_or(Vec::is_empty) {
            continue;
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
    println!("OHM-WAERME-SUCHE gleich={gleich} abweichend={abweichend} plaene={plaene}");
    assert!(abweichend == 0 && (gleich >= 61 || !only.is_empty()), "OHM-WAERME-SUCHE: gleich={gleich} abweichend={abweichend}");
}

const GLEICHWERTIG_EUR: f64 = 1e-6;

/// Prüfmodus für armv7 (Christin 09.12.: „gleiche Qualität reicht“; 64 Bit bleibt bitgleich Pflicht). Je Lauf (kalt, warm4):
/// Rust-Plan zulässig (checks.rs, gleiche Zahl Verstöße wie Python), Zielwert höchstens 1e-6 EUR neben der Aufnahme, und der
/// Python-Plan mit dem Rust-Bewerter bewertet höchstens 1e-6 EUR neben dem Rust-Plan (belegt „gleich teuer“ auch dann, wenn
/// eine Entscheidung gekippt ist). Läuft zur Kontrolle auch auf 64 Bit (dort alles 0), ersetzt aber `waerme_suche_gleich_python` nicht.
#[test]
fn waerme_suche_gleichwertig() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let only: Vec<String> = std::env::var("OHM_WAERME_FAELLE").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".json.gz")).collect();
    files.sort();
    let (mut faelle, mut laeufe, mut gekippt, mut bitgleich) = (0usize, 0usize, 0usize, 0usize);
    let (mut max_dz, mut max_dpy, mut max_heat) = (0f64, 0f64, 0f64);
    let mut fehler: Vec<String> = Vec::new();
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        if !only.is_empty() && !only.iter().any(|o| name.contains(o.as_str())) {
            continue;
        }
        let rec = fixture(f);
        let Some(task) = rec.get("task").filter(|t| t.is_object()) else { continue };
        if task["problem"]["thermal"].as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        faelle += 1;
        let problem = planning_problem(&task["problem"], "problem").unwrap_or_else(|e| panic!("{name}: {e}"));
        let settings = objective_settings(&task["objective_settings"], "objective_settings").unwrap();
        let objective = Objective::new(&problem, Some(settings)).unwrap();
        let space = search_space(&task["search_space"], "search_space").unwrap();
        let search = search_settings(&task["search_settings"], "search_settings").unwrap();
        let python_cold = read_plan(&rec["solution"]["cold"]["plan"], "plan").unwrap();
        let start = shift_plan(&problem, &python_cold, 4, Some(&space), Some(&search)).unwrap();
        for (label, start_plan) in [("cold", None), ("warm4", Some(&start))] {
            laeufe += 1;
            let case = &rec["solution"][label];
            let mut run = DeviceSearch::new(&problem, &objective, Some(space.clone()), Some(search.clone())).unwrap();
            let found = match run.solve(start_plan, &[]) {
                Ok(found) => found,
                Err(e) => {
                    fehler.push(format!("{name} {label}: Fehler {e}"));
                    continue;
                }
            };
            let python_plan = read_plan(&case["plan"], "plan").unwrap();
            let python_total = objective_breakdown(&case["objective"], "objective").unwrap().total_eur;
            // 1. zulässig (alle Grenzen eingehalten), gleiche Zahl Verstöße wie Python
            let python_violations = case["violations"].as_array().map_or(0, Vec::len);
            if found.violations.len() != python_violations {
                fehler.push(format!("{name} {label}: Verstöße rust={} python={python_violations}", found.violations.len()));
            }
            // 2. Zielwert gegen die Aufnahme
            let dz = (found.objective.total_eur - python_total).abs();
            max_dz = max_dz.max(dz);
            if dz.is_nan() || dz > GLEICHWERTIG_EUR {
                fehler.push(format!("{name} {label}: Zielwert rust={} python={python_total} (Abstand {dz:e})", found.objective.total_eur));
            }
            // 3. Python-Plan mit dem Rust-Bewerter: gleich teuer wie der Rust-Plan
            let batch = objective.evaluate_batch(std::slice::from_ref(&python_plan)).unwrap();
            let dpy = (batch.total_eur[0] - found.objective.total_eur).abs();
            max_dpy = max_dpy.max(dpy);
            if dpy.is_nan() || dpy > GLEICHWERTIG_EUR {
                fehler.push(format!(
                    "{name} {label}: Python-Plan im Rust-Bewerter {} gegen Rust-Plan {} (Abstand {dpy:e})",
                    batch.total_eur[0], found.objective.total_eur
                ));
            }
            // Einordnung: welche Felder weichen ab, wie stark
            let mut cmp = Compare::default();
            cmp.plan("plan", &python_plan, &found.plan);
            if cmp.diffs.is_empty() {
                bitgleich += 1;
            }
            for d in &cmp.diffs {
                if d.field == "plan.thermal_heat_w" && d.size.is_finite() {
                    max_heat = max_heat.max(d.size);
                    if d.size > 1.0 {
                        println!(
                            "WAERME-ABWEICHUNG {name} {label}: [{}] python={} rust={} ({} Werte, größte {:e} W) Zielwert-Abstand {dz:e}",
                            d.index, d.python, d.rust, d.count, d.size
                        );
                    }
                } else {
                    gekippt += 1;
                    println!(
                        "GEKIPPT {name} {label}: {} [{}] python={} rust={} Zielwert-Abstand {dz:e}, Python-Plan im Rust-Bewerter {dpy:e}",
                        d.field, d.index, d.python, d.rust
                    );
                }
            }
        }
    }
    println!(
        "OHM-WAERME-GLEICHWERTIG faelle={faelle} laeufe={laeufe} plan_bitgleich={bitgleich} gekippte_felder={gekippt} max_abstand_zielwert={max_dz:e} max_abstand_python_plan={max_dpy:e} max_abweichung_waerme_w={max_heat:e} fehler={}",
        fehler.len()
    );
    for l in fehler.iter().take(40) {
        println!("FEHLER {l}");
    }
    assert!(
        fehler.is_empty() && (faelle >= 61 || !only.is_empty()),
        "OHM-WAERME-GLEICHWERTIG: {} Fehler bei {faelle} Fällen",
        fehler.len()
    );
}
