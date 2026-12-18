//! Parität der Lösungs-Ausgabeschicht gegen das Python-Original.
//!
//! Fixtures: `parity/fixtures/solution/<szenario>/` aus `parity/solution/run_reference.sh`
//! (Referenz siehe `parity/fixtures/solution/REFERENCE.json`). Je Szenario wird `genetic_solution.json`
//! (`GeneticSolution.model_dump(mode="json")`) mit `serde_json::from_str` in die Rust-Struktur
//! gelesen, daraus `optimize_response`, `optimization_solution` und `energy_management_plan`
//! gebaut und mit den echten Server-Antworten verglichen:
//! * gleiche Schlüssel in gleicher Reihenfolge, gleiche Listenlängen,
//! * Zahlen bitgleich (`f64::to_bits`) **und** gleiche Art (Ganzzahl vs. Gleitkomma),
//! * Texte (Zeitstempel, IDs, Modi) identisch.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use eos_genetic::solution::{
    GeneticSolution, InstructionIds, SolutionContext, energy_management_plan, optimization_solution, optimize_response,
};
use serde_json::Value;

#[derive(Default)]
struct Stats {
    leaves: usize,
    numbers: usize,
    mismatches: Vec<String>,
}

fn kind(n: &serde_json::Number) -> &'static str {
    if n.is_f64() { "float" } else { "int" }
}

fn compare(path: &str, got: &Value, want: &Value, st: &mut Stats) {
    match (got, want) {
        (Value::Object(a), Value::Object(b)) => {
            let ka: Vec<&String> = a.keys().collect();
            let kb: Vec<&String> = b.keys().collect();
            if ka != kb {
                st.mismatches.push(format!("{path}: keys differ\n  rust:   {ka:?}\n  python: {kb:?}"));
            }
            for (k, v) in b {
                if let Some(g) = a.get(k) {
                    compare(&format!("{path}.{k}"), g, v, st);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                st.mismatches.push(format!("{path}: len {} vs {}", a.len(), b.len()));
            }
            for (i, (g, w)) in a.iter().zip(b).enumerate() {
                compare(&format!("{path}[{i}]"), g, w, st);
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            st.leaves += 1;
            st.numbers += 1;
            let (fa, fb) = (a.as_f64().unwrap_or(f64::NAN), b.as_f64().unwrap_or(f64::NAN));
            if fa.to_bits() != fb.to_bits() || kind(a) != kind(b) {
                st.mismatches.push(format!("{path}: rust {a} ({}) vs python {b} ({})", kind(a), kind(b)));
            }
        }
        _ => {
            st.leaves += 1;
            if got != want {
                st.mismatches.push(format!("{path}: rust {got} vs python {want}"));
            }
        }
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn parse(p: &Path) -> Value {
    serde_json::from_str(&read(p)).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn context(dir: &Path) -> SolutionContext {
    let c = parse(&dir.join("context.json"));
    let tz: Tz = c["timezone"].as_str().and_then(|s| s.parse().ok()).expect("timezone");
    let server_tz: Tz = c["server_timezone"].as_str().and_then(|s| s.parse().ok()).expect("server_timezone");
    let generated_at: DateTime<Utc> =
        DateTime::parse_from_rfc3339(c["generated_at"].as_str().expect("generated_at")).expect("generated_at rfc3339").with_timezone(&Utc);
    let mut ctx = SolutionContext::new(tz, server_tz, generated_at, c["instruction_id_seed"].as_u64().expect("seed"));
    ctx.ems_start_datetime = c["ems_start_datetime"].as_str().map(|s| DateTime::parse_from_rfc3339(s).expect("ems start"));
    assert!(matches!(ctx.instruction_ids, InstructionIds::Seeded(_)));
    ctx
}

fn scenarios() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("parity/fixtures/solution");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("genetic_solution.json").exists())
        .collect();
    dirs.sort();
    dirs
}

#[test]
fn solution_parity_against_python() {
    let dirs = scenarios();
    assert!(dirs.len() >= 7, "zu wenige Fixtures: {}", dirs.len());
    let mut total = Stats::default();
    for dir in &dirs {
        let name = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let sol: GeneticSolution =
            serde_json::from_str(&read(&dir.join("genetic_solution.json"))).unwrap_or_else(|e| panic!("{name}: {e}"));
        let ctx = context(dir);
        let mut st = Stats::default();

        compare("optimize", &optimize_response(&sol, &ctx), &parse(&dir.join("optimize_response.json")), &mut st);
        // Der Dump des Serverzustands ist (bis auf NaN → null) dieselbe Antwort.
        compare("dump", &optimize_response(&sol, &ctx), &parse(&dir.join("genetic_solution.json")), &mut st);
        let opt = optimization_solution(&sol, &ctx).unwrap_or_else(|e| panic!("{name}: {e}"));
        compare("solution", &opt, &parse(&dir.join("optimization_solution.json")), &mut st);
        let plan = energy_management_plan(&sol, &ctx).unwrap_or_else(|e| panic!("{name}: {e}"));
        compare("plan", &plan, &parse(&dir.join("plan.json")), &mut st);

        // Rundreise der Rust-Struktur selbst (ohne computed fields).
        let v1 = serde_json::to_value(&sol).expect("to_value");
        let sol2: GeneticSolution = serde_json::from_value(v1.clone()).expect("from_value");
        compare("roundtrip", &serde_json::to_value(&sol2).expect("to_value"), &v1, &mut st);

        println!("{name:>18}: {:>6} Werte verglichen ({:>6} Zahlen), {} Abweichungen", st.leaves, st.numbers, st.mismatches.len());
        for m in st.mismatches.iter().take(15) {
            println!("    {m}");
        }
        total.leaves += st.leaves;
        total.numbers += st.numbers;
        total.mismatches.extend(st.mismatches.into_iter().map(|m| format!("{name}: {m}")));
    }
    println!(
        "GESAMT: {} Szenarien, {} Werte ({} Zahlen), {} Abweichungen",
        dirs.len(),
        total.leaves,
        total.numbers,
        total.mismatches.len()
    );
    assert!(total.mismatches.is_empty(), "{} Abweichungen, erste: {}", total.mismatches.len(), total.mismatches[0]);
}
