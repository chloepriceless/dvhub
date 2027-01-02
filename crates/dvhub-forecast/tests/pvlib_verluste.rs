//! Verluste der örtlichen PV-Rechnung: Einfallswinkel, Systemverlust und Wechselstrom-Grenze. Erfundener Ort.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_forecast::pvlib::{compute, iam_physical};
use serde_json::{Value, json};

fn watts(extra: Value) -> Vec<f64> {
    let row = |ts: &str| json!({ "timestamp": ts, "ghi": 700, "dni": 700, "dhi": 100, "temperature": 20, "wind_speed": 2 });
    let mut input = json!({ "lat": 52.52, "lon": 13.405, "weather": [row("2027-06-20T11:00:00Z"), row("2027-06-20T05:00:00Z")],
        "strings": [{ "kwp": 6, "tiltDeg": 35, "azimuthDeg": 180 }, { "kwp": 4, "tiltDeg": 35, "azimuthDeg": 90 }] });
    for (k, v) in extra.as_object().unwrap() {
        input[k] = v.clone();
    }
    compute(&input).unwrap().unwrap().iter().map(|r| r["power_w"].as_f64().unwrap()).collect()
}

/// Werte getrennt nach Fresnel gerechnet (n = 1,526, K = 4 /m, L = 2 mm).
#[test]
fn einfallswinkel_nach_fresnel() {
    for (aoi, want) in [(0.0, 1.0), (40.0, 0.993_007), (60.0, 0.946_003), (75.0, 0.774_061), (85.0, 0.400_879), (90.0, 0.0), (120.0, 0.0)] {
        assert!((iam_physical(aoi) - want).abs() < 2e-6, "{aoi}: {}", iam_physical(aoi));
    }
}

#[test]
fn systemverlust_und_grenze_wirken_auf_die_summe() {
    let plain = watts(json!({}));
    for (a, b) in plain.iter().zip(watts(json!({ "lossPct": 14 }))) {
        assert!((b - a * 0.86).abs() < 0.11, "{b} statt {}", a * 0.86);
    }
    // Zeilen in zeitlicher Folge: früh (klein), mittags (über der Grenze).
    let capped = watts(json!({ "acLimitKw": 5 }));
    assert!(plain[1] > 5000.0 && plain[0] < 5000.0, "{plain:?}");
    assert_eq!(capped, vec![plain[0], 5000.0]);
    let glass = watts(json!({ "aoi": "physical" }));
    assert!(glass[0] < plain[0] && glass[1] <= plain[1] && glass[1] > plain[1] * 0.98, "{glass:?} {plain:?}");
}
