//! Vergleich mit den Python-Aufnahmen für Akkudoktor-EOS d461b80d (dieselben Prüfungen wie `ohmrakel-bench check`).
//!
//! Die Aufnahmen liegen außerhalb der Crate (`OHMRAKEL_FIXTURES`, sonst `/fixtures`). Ohne sie ist nichts geprüft,
//! deshalb sind diese Tests ausgeschaltet und werden ausdrücklich gestartet:
//! `cargo test --release --test parity -- --include-ignored`. Fehlen die Aufnahmen dann, schlagen sie fehl.
#![allow(clippy::unwrap_used)]
use std::path::PathBuf;

use eos_ohmrakel::io::parity::{Check, Level, Report, Status, Verdict, check, solve};
use eos_ohmrakel::io::read_fixture;
use serde_json::Value;

const REFERENCE: &str = "Akkudoktor-EOS main d461b80d";

fn folder() -> PathBuf {
    PathBuf::from(std::env::var("OHMRAKEL_FIXTURES").unwrap_or_else(|_| "/fixtures".to_string()))
}

fn text(case: &str) -> String {
    let path = folder().join(format!("{case}.json"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("Aufnahme {} fehlt: {e}", path.display()))
}

/// Liest `noev`, ändert eine Stelle (JSON-Zeiger) und vergleicht.
fn changed(pointer: &str, last: Level, change: impl Fn(&mut Value)) -> Result<Report, String> {
    let mut value: Value = serde_json::from_str(&text("noev")).unwrap();
    assert_eq!(value["source"], REFERENCE, "veraltete OHMRAKEL_FIXTURES, siehe tools/ohm-orakel/nachzug-d461b80d");
    let place = value.pointer_mut(pointer).unwrap_or_else(|| panic!("{pointer} fehlt"));
    let before = place.clone();
    change(place);
    assert_ne!(&before, place, "die Änderung an {pointer} ändert nichts");
    Ok(check(&read_fixture(&value.to_string())?, last, Some(1)))
}

/// Der nächstgrößere darstellbare Wert.
fn one_ulp(value: &mut Value) {
    let x: f64 = value.as_str().unwrap().parse().unwrap();
    *value = Value::String(format!("{:?}", x.next_up()));
}

/// Die Namen aller Prüfungen mit einer Abweichung.
fn different(report: &Report) -> Vec<String> {
    let of = report.checks.iter().filter(|c| matches!(c.status, Status::Different));
    of.map(|c| format!("{}/{}", c.level, c.name)).collect()
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn every_recorded_case_is_bit_identical() {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "keine Aufnahmen in {}", folder().display());
    let mut bad = Vec::new();
    for path in files {
        let fixture = read_fixture(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(fixture.source, REFERENCE, "{}: unpassende Python-Referenz", path.display());
        assert_eq!(fixture.platform, "linux", "{}: keine Linux-Aufnahme", path.display());
        // Die Thread-Zahl darf nichts ändern.
        for threads in [Some(1), None] {
            let report = check(&fixture, Level::Search, threads);
            println!("{report}");
            if !report.all_same() {
                bad.push(format!("{} (Threads {threads:?}): {}", report.case, report.verdict));
            }
        }
    }
    assert!(bad.is_empty(), "nicht bitgleich: {bad:?}");
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn one_ulp_is_found_in_every_level() {
    for (pointer, level, check_name) in [
        ("/stages/0/sim/grid_import_wh/3", Level::Simulation, "Simulation/empty: ganzer Plan"),
        ("/stages/0/partial/1/sim/soc_wh/data/2", Level::Simulation, "Simulation/empty: ab Slot 22"),
        ("/stages/0/objective/total_eur", Level::Objective, "Zielfunktion/empty: ganzer Plan"),
        ("/objective_built/curve/value_eur/5", Level::Objective, "Zielfunktion/Aufbau (Spalten, Wertkurve)"),
        ("/stages/0/actions/0/table/values/data/40", Level::Actions, "Aktionslisten/empty: battery 0 (Stufen None)"),
        ("/secured_empty/battery_discharge_limit/data/7", Level::Starts, "Startpläne und Reparatur/secure_full_charge(empty_plan)"),
    ] {
        let report = changed(pointer, level, one_ulp).unwrap();
        assert!(different(&report).iter().any(|name| name == check_name), "{pointer}: {:?}", different(&report));
        assert!(!report.all_same());
        assert_eq!(report.verdict, Verdict::NotChecked, "ohne Suche gibt es kein Urteil");
    }
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn changed_search_results_change_the_verdict() {
    let plan = changed("/runs/0/plan/battery_discharge_limit/data/5", Level::Search, |v| {
        *v = Value::String(if v.as_str() == Some("0.0") { "1.0" } else { "0.0" }.to_string());
    });
    let plan = plan.unwrap();
    assert_eq!(plan.verdict, Verdict::OtherPlan);
    let diff = plan.largest().unwrap().1;
    assert_eq!((diff.field.as_str(), diff.index.as_str()), ("plan.battery_discharge_limit", "[0, 5]"));

    let total = changed("/runs/1/objective/total_eur", Level::Search, one_ulp).unwrap();
    assert!(matches!(total.verdict, Verdict::SamePlan(x) if x > 0.0), "{}", total.verdict);

    let passes = changed("/runs/0/passes", Level::Search, |v| *v = Value::from(v.as_u64().unwrap() + 1)).unwrap();
    assert_eq!(passes.verdict, Verdict::SamePlan(0.0));
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn a_changed_input_gives_another_result() {
    let report = changed("/problem/load_wh/10", Level::Search, |v| *v = Value::String("2500.0".to_string())).unwrap();
    assert!(!different(&report).is_empty());
    assert_ne!(report.verdict, Verdict::BitIdentical);
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn missing_unknown_and_unsupported_fields_are_errors() {
    let error = |pointer: &str, change: &dyn Fn(&mut Value)| changed(pointer, Level::Simulation, change).unwrap_err();
    let remove = |key: &'static str| move |v: &mut Value| drop(v.as_object_mut().unwrap().remove(key));
    assert!(error("/search_settings", &remove("time_budget_s")).contains("search_settings.time_budget_s: Feld fehlt"));
    assert!(error("/problem", &remove("thermal")).contains("problem.thermal: Feld fehlt"));
    let add = |v: &mut Value| drop(v.as_object_mut().unwrap().insert("neu".to_string(), Value::Null));
    assert!(error("/problem/batteries/0", &add).contains("unbekannte Felder [\"neu\"]"));
    assert!(error("", &add).contains("unbekannte Felder"));
    let heat = |v: &mut Value| *v = serde_json::json!([{}]);
    // Der Kern unterstützt Wärmegeräte. Ein leeres Gerät ist unvollständig.
    let thermal = error("/problem/thermal", &heat);
    assert!(thermal.contains("thermal[0].initial_temperature_c: Feld fehlt"), "{thermal}");
    let raw = |v: &mut Value| *v = serde_json::json!(0.25);
    assert!(error("/problem/slot_duration_h", &raw).contains("nicht als Text gespeichert"));
    let nan = |v: &mut Value| *v = Value::String("nan".to_string());
    assert!(error("/problem/pv_wh/0", &nan).contains("keine Zahl"));
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn only_the_wanted_levels_are_computed() {
    const LEVELS: [Level; 6] = [Level::Simulation, Level::Objective, Level::Actions, Level::Moves, Level::Starts, Level::Search];
    let fixture = read_fixture(&text("heuteevdm24+gf")).unwrap();
    let names = |report: &Report, last: Level| -> Vec<String> {
        let of = report.checks.iter().filter(|c| c.level <= last);
        of.map(|c| format!("{}/{}", c.level, c.name)).collect()
    };
    let all = check(&fixture, Level::Search, Some(1));
    for last in LEVELS {
        assert!(all.checks.iter().any(|c| c.level == last), "{last} fehlt im ganzen Vergleich");
        let mut part = names(&check(&fixture, last, Some(1)), Level::Search);
        let mut want = names(&all, last);
        part.sort();
        want.sort();
        assert_eq!(part, want, "bis {last}");
    }

    // Ein Zug mit einem Speicher, den es nicht gibt, bricht ab, sobald die Stufe gerechnet wird.
    let mut broken = fixture.clone();
    for stage in &mut broken.stages {
        if let Some(moves) = &mut stage.moves {
            moves.single[0].storage = 99;
        }
    }
    let run = |last: Level| std::panic::catch_unwind(|| check(&broken, last, Some(1)));
    assert!(run(Level::Actions).is_ok(), "die Züge wurden trotz --bis aktionen gerechnet");
    assert!(run(Level::Moves).is_err(), "die Gegenprobe trifft die Züge nicht");
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn the_simulation_does_not_need_the_objective() {
    let mut fixture = read_fixture(&text("noev")).unwrap();
    fixture.objective_settings.vehicle_targets = vec![None; 5]; // passt nicht zur Zahl der E-Autos
    let wanted = 1 + fixture.stages.iter().map(|s| 1 + s.partial.len()).sum::<usize>();
    for last in [Level::Simulation, Level::Objective] {
        let report = check(&fixture, last, Some(1));
        let same = |c: &&Check| c.level == Level::Simulation && matches!(c.status, Status::Same);
        assert_eq!(report.checks.iter().filter(same).count(), wanted, "{report}");
        let failed = report.checks.iter().filter(|c| matches!(c.status, Status::Failed(_))).count();
        assert_eq!(failed, usize::from(last == Level::Objective), "{report}");
    }
}

#[test]
#[ignore = "braucht die Python-Aufnahmen (OHMRAKEL_FIXTURES)"]
fn unsupported_values_fail_before_anything_is_computed() {
    let zero = |v: &mut Value| *v = Value::String("0.0".to_string());
    let pointer = "/problem/batteries/0/discharging_efficiency";
    let report = changed(pointer, Level::Search, zero).unwrap();
    assert_eq!(report.verdict, Verdict::NotChecked);
    let [only] = report.checks.as_slice() else { panic!("es wurde weitergerechnet: {report}") };
    assert!(matches!(&only.status, Status::Failed(e) if e.contains("discharging_efficiency")), "{report}");

    let mut value: Value = serde_json::from_str(&text("noev")).unwrap();
    zero(value.pointer_mut(pointer).unwrap());
    let fixture = read_fixture(&value.to_string()).unwrap();
    assert!(solve(&fixture, &fixture.runs[0], Some(1)).unwrap_err().contains("discharging_efficiency"));
}
