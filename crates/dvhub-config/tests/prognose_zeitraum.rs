//! Ein Zeitraum für alle Prognosen. Tabelle: `[optimizer, EOS-Stunden, Stunden der Verbrauchsprognose]`, festgehalten vor
//! der gemeinsamen Rechnung.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_config::forecast_window::{eos_prediction_hours, forecast_window_hours};
use serde_json::{Value, json};

#[test]
fn zeitraum_folgt_eos_zwischen_72_und_168_stunden() {
    let zeilen: Vec<Value> = serde_json::from_str(include_str!("daten/prognose_zeitraum.json")).unwrap();
    for z in &zeilen {
        let (cfg, eos) = (json!({ "optimizer": z[0] }), z[1].as_f64().unwrap());
        assert_eq!(eos_prediction_hours(Some(&cfg)), eos, "{}", z[0]);
        assert_eq!(forecast_window_hours(Some(&cfg)), eos.clamp(72.0, 168.0), "{}", z[0]);
    }
    assert_eq!(forecast_window_hours(None), 72.0);
}
