//! Zeitraum der Verbrauchsprognose: für jede Einstellung dieselbe Stundenzahl wie vor der gemeinsamen Rechnung
//! (`dvhub_config::forecast_window`). Tabelle: `[optimizer, EOS-Stunden, Stunden der Verbrauchsprognose]`.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_forecast::load_forecast::load_forecast_hours;
use serde_json::{Value, json};

#[test]
fn verbrauchs_zeitraum_bleibt_je_einstellung_gleich() {
    let zeilen: Vec<Value> = serde_json::from_str(include_str!("../../dvhub-config/tests/daten/prognose_zeitraum.json")).unwrap();
    assert!(zeilen.len() > 400);
    for z in &zeilen {
        assert_eq!(load_forecast_hours(&json!({ "optimizer": z[0] })), z[2].as_f64().unwrap(), "{}", z[0]);
    }
    for cfg in [json!({}), json!({ "optimizer": null }), json!({ "optimizer": "x" }), json!({ "optimizer": [] }), Value::Null] {
        assert_eq!(load_forecast_hours(&cfg), 72.0, "{cfg}");
    }
}
