//! Native pvlib-Teilmenge gegen das ECHTE `pv_forecast.py` (pvlib 0.16.1): Referenzwerte in
//! `tests/daten/pvlib_referenz.json`, erzeugt mit `tests/daten/pvlib_referenz_erzeugen.py`.
//!
//! Toleranz (begründet, am Messwert geprüft, siehe `docs/abweichungen/P13.md` A-P13-1):
//! * Rundung der Ausgabe auf 0,1 W (Python `round(x, 1)`) und 1-ulp-Unterschiede der Winkelfunktionen
//!   (numpy-SIMD gegen libm) lassen höchstens ±0,1 W je Fläche Abstand;
//! * Höhe über Meer: pvlib schlägt sie nach, wir rechnen mit 0 m (Brechungsdruck). Der Fall `hoehe_alpen_2000m`
//!   (echte Höhe aus der pvlib-Karte) schöpft das aus.
//!
//! Grenze: je Zeile höchstens `0,15 W + r · P` Abweichung, `r` = 0,05 % für alle Fälle auf Meereshöhe bis 560 m,
//! 0,4 % für den Fall auf 2770 m (gemessen 0,15 %, sonst nur Sonnenhöhe < 10° betroffen).
#![allow(clippy::unwrap_used)]

use dvhub_forecast::pvlib::compute;
use serde_json::Value;

#[test]
fn pvlib_wie_python() {
    let ref_json: Value = serde_json::from_str(include_str!("daten/pvlib_referenz.json")).unwrap();
    let mut worst: f64 = 0.0;
    let mut rel_worst: f64 = 0.0;
    for case in ref_json["faelle"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let want = case["output"].as_array().unwrap();
        let got = compute(&case["input"]).unwrap().unwrap();
        assert_eq!(got.len(), want.len(), "{name}: Zeilenzahl");
        let mut peak = 0.0f64;
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g["ts"], w["ts"], "{name}: Zeitstempel");
            let (gp, wp) = (g["power_w"].as_f64().unwrap(), w["power_w"].as_f64().unwrap());
            let rel = if name == "hoehe_alpen_2000m" { 0.004 } else { 0.0005 };
            let tol = 0.15 + rel * wp;
            assert!((gp - wp).abs() <= tol, "{name} {}: rust {gp} python {wp}", w["ts"]);
            worst = worst.max((gp - wp).abs());
            rel_worst = rel_worst.max((gp - wp).abs() / wp.max(1.0));
            peak = peak.max(wp);
        }
        eprintln!("{name}: {} Zeilen, Spitze {peak} W", want.len());
    }
    eprintln!("größte Abweichung: {worst} W, relativ (Leistung >= 1 W) {rel_worst}");
}

#[test]
fn ohne_wetter_keine_klarhimmel_rechnung() {
    let input = serde_json::json!({"lat": 48.0, "lon": 9.0, "start": "2026-06-01", "periods": 288, "kwp": 10.0,
        "tilt": 35, "azimuth": 180, "strings": [], "weather": []});
    assert_eq!(compute(&input).unwrap(), None);
}

#[test]
fn fehlende_groesse_ist_ein_fehler_wie_das_skript() {
    let w = serde_json::json!([{"timestamp": "2026-06-21T10:00:00.000Z", "ghi": 500, "dni": 400, "dhi": 100, "temperature": 15, "wind_speed": 3}]);
    let input = serde_json::json!({"lat": 48.0, "lon": 9.0, "weather": w, "tilt": 35, "azimuth": 180, "strings": []});
    assert!(compute(&input).is_err()); // KeyError 'kwp'
}

/// Ganzer Prognoselauf (`forecast.pv.model = 'pvlib'`) mit der nativen Rechnung statt Python-Brücke.
mod lauf {
    use super::*;
    use dvhub_forecast::env::Env;
    use dvhub_forecast::pv_forecast::{PvForecast, PvProviders, PvStore};
    use dvhub_forecast::pvlib::NativePvlib;
    use std::sync::{Arc, Mutex};

    struct Wetter(Vec<Value>);
    #[async_trait::async_trait]
    impl PvStore for Wetter {
        async fn get_forecast_accuracy_row(&self, _: &str) -> Option<Result<Option<Value>, String>> {
            None
        }
        async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
            None
        }
        async fn insert_pv_forecast_batch(&self, _: &[Value]) -> Result<(), String> {
            Ok(())
        }
        async fn get_latest_weather(&self, _: &str, _: &str) -> Result<Vec<Value>, String> {
            Ok(self.0.clone())
        }
    }

    #[tokio::test]
    async fn run_forecast_mit_nativem_pvlib() {
        let ref_json: Value = serde_json::from_str(include_str!("daten/pvlib_referenz.json")).unwrap();
        let case = &ref_json["faelle"].as_array().unwrap()[0]; // sommer_56_15min, 10 kWp, 35 Grad, Süd
        let rows: Vec<Value> = case["input"]["weather"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                serde_json::json!({ "ts_utc": w["timestamp"], "ghi_wm2": w["ghi"], "dni_wm2": w["dni"], "dhi_wm2": w["dhi"],
                "temperature_c": w["temperature"], "wind_speed_ms": w["wind_speed"] })
            })
            .collect();
        let cfg = serde_json::json!({ "forecast": { "location": { "latitude": 48.15, "longitude": 9.48 },
            "pv": { "model": "pvlib", "totalKwp": 10.0, "configLevel": "standard", "tiltDeg": 35, "azimuthDeg": 180, "systemLossPct": 0 } } });
        // 21.06.2026 05:00 UTC: heute (Berlin) = 21.06.
        let env = Env::fixed(cfg, 1_782_018_000_000);
        let state = Arc::new(Mutex::new(dvhub_forecast::env::initial_forecast_state(1024)));
        let providers = PvProviders { pvlib: Some(Arc::new(NativePvlib::new(env.clone()))), ..Default::default() };
        let pv = PvForecast::new(env, Arc::clone(&state), None, Arc::new(Wetter(rows)), providers);
        pv.run_forecast().await.unwrap();
        let st = state.lock().unwrap();
        assert_eq!(st["pv"]["model"], "pvlib");
        let data = st["pv"]["data"].as_array().unwrap();
        assert_eq!(data.len(), 96);
        let peak = data.iter().map(|r| r["power_w"].as_f64().or_else(|| r["powerW"].as_f64()).unwrap()).fold(0.0, f64::max);
        assert!((8000.0..8400.0).contains(&peak), "Spitze {peak}");
    }
}
