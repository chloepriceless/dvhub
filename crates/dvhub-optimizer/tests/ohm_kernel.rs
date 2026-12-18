//! OHMRAKEL42-Kern im Prozess gegen eine Python-Aufnahme (Release 5ac39467, Fall `noev+reserve`, mit Reserve).
//! Aufnahme aus `~/Projects/eos-bench/ohmrakel42/rust-release/fixtures` (dump_fixtures.py), bitgleich verglichen.
#![allow(clippy::unwrap_used)]

use dvhub_optimizer::ohm_kernel::{KernelFailure, KernelRequest, read_request, solve};
use eos_ohmrakel::io::read_fixture;
use serde_json::{Value, json};

fn fixture() -> eos_ohmrakel::io::Fixture {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/ohm-kernel/noev+reserve.json");
    read_fixture(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn rechnet_bitgleich_zur_python_aufnahme() {
    let fx = fixture();
    assert!(!fx.runs.is_empty());
    for run in &fx.runs {
        for threads in [Some(1), None] {
            let req = KernelRequest {
                problem: fx.problem.clone(),
                objective_settings: fx.objective_settings.clone(),
                search_settings: fx.search_settings.clone(),
                search_space: fx.search_space.clone(),
                start: run.start.clone(),
                affected: run.affected.clone(),
                threads,
            };
            let found = solve(&req).unwrap();
            assert_eq!(found.plan, run.plan, "Lauf {}: Plan", run.name);
            assert_eq!(
                found.objective.total_eur.to_bits(),
                run.objective.total_eur.to_bits(),
                "Lauf {}: Zielwert {} ≠ {}",
                run.name,
                found.objective.total_eur,
                run.objective.total_eur
            );
            assert_eq!(found.objective, run.objective, "Lauf {}: Zielwert-Teile", run.name);
            assert_eq!(
                found.trace.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                run.trace.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
            );
            assert!(found.objective.reserve_penalty_eur.is_finite());
        }
    }
}

#[test]
fn waermegeraete_werden_gelesen_und_gerechnet() {
    // Aufnahme heat-std (Python OHMRAKEL fab6332f): die Anfrage der Brücke mit Wärmegerät rechnet im Kern und liefert
    // den Plan und den Zielwert von Python (Lösungsebene: tests/ohm_thermal_suche.rs).
    use flate2::read::GzDecoder;
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/ohm-planning/heat-std.json.gz");
    let mut text = Vec::new();
    std::io::Read::read_to_end(&mut GzDecoder::new(std::fs::File::open(path).unwrap()), &mut text).unwrap();
    let rec: Value = serde_json::from_slice(&text).unwrap();
    let task = &rec["task"];
    let request = json!({
        "schema": 1, "problem": task["problem"], "objective_settings": task["objective_settings"],
        "search_settings": task["search_settings"], "search_space": task["search_space"],
        "start": null, "affected": [], "threads": null
    });
    let req = read_request(&request).unwrap();
    assert_eq!(req.problem.thermal.len(), 1);
    let found = solve(&req).unwrap();
    let want = eos_ohmrakel::io::objective_breakdown(&rec["solution"]["cold"]["objective"], "objective").unwrap();
    // Außer auf aarch64 (Fixture-Herkunft; armv7, x86_64): gleiche Qualität statt bitgleich (Entscheidung Christin 09.12.),
    // höchstens 1e-6 €.
    if cfg!(not(target_arch = "aarch64")) {
        assert!((found.objective.total_eur - want.total_eur).abs() <= 1e-6, "{} ≠ {}", found.objective.total_eur, want.total_eur);
    } else {
        assert_eq!(found.objective.total_eur.to_bits(), want.total_eur.to_bits());
    }
    assert!(found.plan.thermal_heat_w.data.iter().any(|&h| h > 0.0), "die Wärmepumpe läuft");
}

#[test]
fn falsches_schema_ist_ein_fehler() {
    let r = read_request(&json!({"schema": 2}));
    assert!(matches!(r, Err(KernelFailure::Invalid(ref e)) if e.contains("Schema 2")), "{:?}", r.err());
    let r = read_request(&Value::Null);
    assert!(matches!(r, Err(KernelFailure::Invalid(_))));
}
