//! `userEnergyPricing.dynamicComponents.energyMarkupPct` (0–100, fehlt = 0), auch je Preiszeitraum.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_config::sanitize::sanitize_raw_config;
use serde_json::{Value, json};

const PATH: &str = "userEnergyPricing.dynamicComponents.energyMarkupPct";

fn dc(pct: Option<Value>) -> Value {
    let mut c = json!({ "energyMarkupCtKwh": 1, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 2, "vatPct": 19 });
    if let Some(p) = pct {
        c["energyMarkupPct"] = p;
    }
    c
}

fn run(pct: Option<Value>) -> (Value, Vec<String>, Vec<String>) {
    let period =
        json!({ "id": "p", "startDate": "2027-01-01", "endDate": "2027-12-31", "mode": "dynamic", "dynamicComponents": dc(pct.clone()) });
    let r =
        sanitize_raw_config(&json!({ "userEnergyPricing": { "mode": "dynamic", "dynamicComponents": dc(pct), "periods": [period] } }), 0)
            .unwrap();
    let violations = r.violations.iter().map(|v| v.path.clone()).collect();
    (r.raw["userEnergyPricing"].clone(), r.warnings, violations)
}

#[test]
fn gueltige_werte_werden_angenommen() {
    for (given, stored) in [(json!(3), json!(3)), (json!("3.5"), json!(3.5)), (json!(0), json!(0)), (json!(100), json!(100))] {
        let (u, w, v) = run(Some(given.clone()));
        assert_eq!(u["dynamicComponents"]["energyMarkupPct"], stored, "{given}");
        assert_eq!(u["periods"][0]["dynamicComponents"]["energyMarkupPct"], stored, "{given}");
        assert!(!w.iter().any(|m| m.contains("energyMarkupPct")), "{w:?}");
        assert!(!v.iter().any(|p| p == PATH), "{v:?}");
    }
}

#[test]
fn ungueltige_werte_fallen_mit_warnung_weg() {
    for given in [json!(-1), json!(100.5), json!("drei")] {
        let (u, w, v) = run(Some(given.clone()));
        assert!(u["dynamicComponents"].get("energyMarkupPct").is_none(), "{given}");
        assert_eq!(u["periods"].as_array().unwrap().len(), 1, "Zeitraum bleibt: {given}");
        assert!(u["periods"][0]["dynamicComponents"].get("energyMarkupPct").is_none(), "{given}");
        assert!(w.iter().any(|m| m.starts_with(PATH)), "{given}: {w:?}");
        assert!(w.iter().any(|m| m.starts_with("userEnergyPricing.periods.p.dynamicComponents.energyMarkupPct")), "{given}: {w:?}");
        // Wie jedes Zahlenfeld mit Bereich: beim Speichern ein Befund (400, nichts gespeichert).
        assert!(v.iter().any(|p| p == PATH), "{given}: {v:?}");
    }
}

#[test]
fn ohne_das_feld_bleibt_der_tarif_vollstaendig_und_nichts_kommt_dazu() {
    let (u, w, _) = run(None);
    assert_eq!(u["periods"].as_array().unwrap().len(), 1);
    assert!(u["periods"][0]["dynamicComponents"].get("energyMarkupPct").is_none());
    assert!(u["dynamicComponents"].get("energyMarkupPct").is_none());
    assert!(!w.iter().any(|m| m.contains("all dynamic fields") || m.contains("energyMarkupPct")), "{w:?}");
}
