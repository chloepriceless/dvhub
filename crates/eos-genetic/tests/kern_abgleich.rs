//! Eingaben, die Python anders behandelt als der Port: hier klare Ablehnung statt eines anderen
//! Ergebnisses oder einer Endlosschleife (Abgleich mit der EOS-Kernkopie, Weg B e55c054). Dazu die
//! Eingangsprüfungen der Referenz P4 (rc3 + unsere), deren Erwartungen mit db8aa0a7 nachgerechnet sind.
#![allow(clippy::unwrap_used)]

use std::sync::mpsc;
use std::time::Duration;

use eos_genetic::genetic;
use eos_genetic::numpy::NumericProfile;
use eos_genetic::params::GeneticOptimizationParameters;
use eos_genetic::parity;
use serde_json::Value;

fn smoke() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("parity/fixtures/core/smoke")
}

/// `f` in einem eigenen Thread; Ergebnis oder `None`, wenn es nach `secs` noch läuft.
fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<std::thread::Result<T>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r);
    });
    rx.recv_timeout(Duration::from_secs(secs)).ok()
}

fn smoke_params_with(edit: impl FnOnce(&mut Value)) -> GeneticOptimizationParameters {
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(smoke().join("params.json")).unwrap()).unwrap();
    edit(&mut v);
    GeneticOptimizationParameters::from_json_value(v).unwrap()
}

#[test]
fn battery_without_inverter_is_rejected() {
    // Python lässt einen Akku ohne Wechselrichter aus der Simulation, baut aber seine Endwertkurve.
    let (_, cfg, run) = parity::load(&smoke());
    let params = smoke_params_with(|v| v["inverter"] = Value::Null);
    let err = genetic::optimize_ems(&params, &cfg, run["generations"].as_i64(), run["individuals"].as_i64(), NumericProfile::RELEASE)
        .expect_err("muss abgelehnt werden");
    assert!(err.contains("without an inverter"), "{err}");
}

#[test]
fn empty_ev_charge_rates_fail_instead_of_looping() {
    // Laderaten im Auftrag leer, Rückfall leer, E-Auto muss laden: Python scheitert in
    // `random.randint(0, -1)`; der Port lief bisher endlos in `randbelow(0)`.
    let (_, mut cfg, run) = parity::load(&smoke());
    cfg.fallback_ev_charge_rates = Some(Vec::new());
    let params = smoke_params_with(|v| {
        v["ev"]["charge_rates"] = Value::Null;
        v["eauto"]["charge_rates"] = Value::Null;
    });
    let (g, i) = (run["generations"].as_i64(), run["individuals"].as_i64());
    let r =
        within(60, move || genetic::optimize_ems(&params, &cfg, g, i, NumericProfile::RELEASE).err()).expect("Lauf hängt (Endlosschleife)");
    let err = r.expect("kein Absturz erwartet").expect("muss scheitern");
    assert!(err.contains("EV charge rates are empty"), "{err}");
}

#[test]
fn randbelow_zero_panics_instead_of_looping() {
    // Python: ValueError("empty range"); auch im Release-Bau kein Endlos-Warten.
    let r = within(10, || eos_genetic::pyrandom::PyRandom::seed(1).randbelow(0)).expect("randbelow(0) hängt");
    assert!(r.is_err(), "randbelow(0) muss abbrechen");
}

#[test]
fn empty_ev_charge_rates_are_fine_when_arrival_is_beyond_the_horizon() {
    // Ladebeginn nach dem Steuerhorizont: Python schaltet die E-Auto-Optimierung ab und zieht
    // keine Laderate – der Lauf rechnet den Haushalt (Codex 670437e).
    let (_, mut cfg, run) = parity::load(&smoke());
    cfg.fallback_ev_charge_rates = Some(Vec::new());
    let params = smoke_params_with(|v| {
        for k in ["ev", "eauto"] {
            v[k]["charge_rates"] = Value::Null;
            v[k]["charge_start_datetime"] = Value::from("2026-11-08T12:00:00Z");
            v[k]["min_soc_deadline_datetime"] = Value::from("2026-11-08T18:00:00Z");
        }
    });
    let (g, i) = (run["generations"].as_i64(), run["individuals"].as_i64());
    let r =
        within(60, move || genetic::optimize_ems(&params, &cfg, g, i, NumericProfile::RELEASE).map(|s| s.evaluations)).expect("Lauf hängt");
    let evals = r.expect("kein Absturz erwartet").expect("Lauf muss gelingen");
    assert!(evals > 0);
}

fn smoke_params_json() -> Value {
    serde_json::from_str(&std::fs::read_to_string(smoke().join("params.json")).unwrap()).unwrap()
}

/// rc3 kennt die periodische Vollladung (#1486, main) nicht: `full_charge_*` am Hausakku ist ein
/// unbekanntes Feld und wird wie von Pythons `extra="forbid"` abgelehnt.
#[test]
fn full_charge_fields_are_rejected_like_rc3() {
    for (key, value) in
        [("full_charge_soc_percentage", Value::from(100)), ("full_charge_deadline_datetime", Value::from("2026-11-06T07:00:00+01:00"))]
    {
        let mut v = smoke_params_json();
        v["pv_battery"][key] = value;
        v.as_object_mut().unwrap().remove("pv_akku");
        let p = GeneticOptimizationParameters::from_json_value(v).unwrap();
        let err = p.validate().expect_err("muss abgelehnt werden");
        assert!(err.contains(&format!("unsupported field '{key}'")), "{err}");
    }
    assert!(eos_genetic::settings::default_penalties().get("battery_full_charge_miss").is_none());
}

/// E (#1532) am E-Auto wie `ElectricVehicleParameters` (Erwartungen mit der Referenz db8aa0a7
/// nachgerechnet): `[]` wird `None`, gültige Stufen bleiben, ungültige und eine unendliche
/// Gutschrift (1e307 €/kWh × 60 kWh) werden abgelehnt.
#[test]
fn soc_value_steps_are_validated_like_python() {
    let with_steps = |steps: Value| {
        let mut v = smoke_params_json();
        v["ev"]["soc_value_steps"] = steps;
        v.as_object_mut().unwrap().remove("eauto");
        GeneticOptimizationParameters::from_json_value(v).unwrap()
    };
    assert_eq!(with_steps(serde_json::json!([])).ev.unwrap().soc_value_steps, None);
    let ok = with_steps(serde_json::json!([[80, 0.25]]));
    assert_eq!(ok.ev.as_ref().unwrap().soc_value_steps, Some(vec![(80.0, 0.25)]));
    ok.validate().unwrap();
    for bad in [
        serde_json::json!([[80, 0.25], [70, 0.1]]),
        serde_json::json!([[80, 0.1], [90, 0.2]]),
        serde_json::json!([[0, 0.1]]),
        serde_json::json!([[101, 0.1]]),
        serde_json::json!([[80, -0.1]]),
        serde_json::json!([[80, 1e307]]),
    ] {
        let p = with_steps(bad.clone());
        assert!(p.validate().is_err(), "{bad} muss abgelehnt werden");
    }
}

/// Netzbezugsgrenze wie `InverterParameters`: −0 wird +0, ein Wahrheitswert wird abgelehnt.
#[test]
fn grid_import_limit_negative_zero_and_bool_like_python() {
    let mut v = smoke_params_json();
    v["inverter"]["max_grid_import_power_w"] = Value::from(-0.0);
    let p = GeneticOptimizationParameters::from_json_value(v).unwrap();
    assert_eq!(p.inverter.unwrap().max_grid_import_power_w.map(f64::to_bits), Some(0.0f64.to_bits()));
    let mut v = smoke_params_json();
    v["inverter"]["max_grid_import_power_w"] = Value::Bool(true);
    assert!(GeneticOptimizationParameters::from_json_value(v).is_err());
}

/// `_grid_import_limit_penalty_euro_per_wh` (C): Rückfall auf den Standard 10 €/kWh bei einem
/// Wahrheitswert, negativ, NaN, ∞ oder nicht wandelbar (Erwartungen aus der Referenz db8aa0a7).
#[test]
fn grid_import_limit_penalty_falls_back_like_python() {
    let cases: [(Option<Value>, f64); 10] = [
        (Some(Value::Bool(true)), 0.01),
        (Some(Value::from(-1)), 0.01),
        (Some(Value::from("nan")), 0.01),
        (Some(Value::from("inf")), 0.01),
        (Some(Value::from("abc")), 0.01),
        (Some(Value::from(" 5 ")), 0.005),
        (Some(Value::from(3)), 0.003),
        (Some(Value::from(0)), 0.0),
        (Some(Value::from("1e3")), 1.0),
        (None, 0.01),
    ];
    for (raw, want) in cases {
        let mut penalties = serde_json::Map::new();
        if let Some(r) = raw.clone() {
            penalties.insert("grid_import_limit_excess".into(), r);
        }
        let g: eos_genetic::settings::GeneticSettings = serde_json::from_value(serde_json::json!({ "penalties": penalties })).unwrap();
        assert_eq!(g.grid_import_limit_penalty_euro_per_wh(), want, "{raw:?}");
    }
}
