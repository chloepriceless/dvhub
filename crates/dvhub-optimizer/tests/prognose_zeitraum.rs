//! Zeitraum der EOS-Vorhersage: beide Zugänge des Optimierers liefern für jede Einstellung dieselbe Stundenzahl wie vor der
//! gemeinsamen Rechnung (`dvhub_config::forecast_window`). Tabelle: `[optimizer, EOS-Stunden, Stunden der Verbrauchsprognose]`.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_optimizer::{eos_forecast_bridge, eos_horizon_hint};
use serde_json::{Value, json};

#[test]
fn eos_zeitraum_bleibt_je_einstellung_gleich() {
    let zeilen: Vec<Value> = serde_json::from_str(include_str!("../../dvhub-config/tests/daten/prognose_zeitraum.json")).unwrap();
    assert!(zeilen.len() > 400);
    for z in &zeilen {
        let (cfg, soll) = (json!({ "optimizer": z[0] }), z[1].as_f64().unwrap());
        assert_eq!(eos_horizon_hint::resolve_eos_prediction_hours(Some(&cfg)), soll, "Hinweis: {}", z[0]);
        assert_eq!(eos_forecast_bridge::resolve_eos_prediction_hours(&cfg), soll, "Brücke: {}", z[0]);
    }
    for cfg in [json!({}), json!({ "optimizer": null }), json!({ "optimizer": "x" }), json!({ "optimizer": [] }), Value::Null] {
        assert_eq!(eos_horizon_hint::resolve_eos_prediction_hours(Some(&cfg)), 72.0, "{cfg}");
        assert_eq!(eos_forecast_bridge::resolve_eos_prediction_hours(&cfg), 72.0, "{cfg}");
    }
    assert_eq!(eos_horizon_hint::resolve_eos_prediction_hours(None), 72.0);
}
