//! NumPy-Nachbildungen gegen Referenzwerte aus NumPy 2.4.6 (linux/arm64 und macOS identisch):
//! `np.argsort` (quicksort, nicht stabil – Reihenfolge gleicher Werte), `np.quantile`, `np.median`.
//! Dazu die Endwertkurve der Python-Referenz (`terminalvalue.build_terminal_value_curve`), die seit
//! #1518 stabil sortiert (`np.argsort(-prices, kind="stable")`). Fixtures: `parity/numpy/run_reference.sh`.
#![allow(clippy::unwrap_used)]

use eos_genetic::{curves, numpy};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("parity/fixtures/numpy").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json")
}

fn f64s(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

fn bits(v: &Value) -> Vec<u64> {
    v.as_array().unwrap().iter().map(|x| u64::from_str_radix(x.as_str().unwrap(), 16).unwrap()).collect()
}

#[test]
fn argsort_quantile_median_like_numpy() {
    let v = fixture("argsort_quantile.json");
    let mut n = 0;
    for c in v["cases"].as_array().expect("cases") {
        let vals = f64s(&c["v"]);
        let want: Vec<usize> = c["order"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap() as usize).collect();
        assert_eq!(numpy::argsort_quicksort(&vals), want, "argsort n={}", vals.len());
        for (q, w) in [0.05, 0.25, 0.5, 0.7, 0.9, 0.95].iter().zip(c["q"].as_array().unwrap()) {
            assert_eq!(numpy::quantile(&vals, *q).to_bits(), w.as_f64().unwrap().to_bits(), "quantile {q}");
        }
        assert_eq!(numpy::median(&vals).to_bits(), c["median"].as_f64().unwrap().to_bits());
        n += 1;
    }
    assert_eq!(n, 300);
}

/// `np.argsort(v, kind="stable")` (#1518): gleiche Werte behalten ihre Reihenfolge, NaN ans Ende.
#[test]
fn argsort_stable_like_numpy() {
    let v = fixture("argsort_quantile.json");
    let mut n = 0;
    for c in v["cases"].as_array().expect("cases") {
        let vals = f64s(&c["v"]);
        let want: Vec<usize> = c["order_stable"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap() as usize).collect();
        assert_eq!(numpy::argsort_stable(&vals), want, "argsort stable n={}", vals.len());
        n += 1;
    }
    assert_eq!(n, 300);
    // NaN und ±0 (nicht in der Fixture): NaN zuletzt in Eingabereihenfolge, −0 == +0 stabil.
    let vals = [f64::NAN, 1.0, -0.0, 0.0, f64::NAN, -1.0, 0.0];
    assert_eq!(numpy::argsort_stable(&vals), vec![5, 2, 3, 6, 1, 0, 4]);
}

/// Endwertkurve bitgleich zur Referenz, auch wenn die Akkugrenze mitten in gleich teure Slots
/// schneidet (`ties_matter`: dort unterscheiden sich quicksort- und stabile Reihenfolge).
#[test]
fn terminal_value_curve_like_python_stable_sort() {
    let v = fixture("terminal_value_curve.json");
    let mut bad = Vec::new();
    let cases = v["cases"].as_array().expect("cases");
    for (k, c) in cases.iter().enumerate() {
        let curve = curves::build_terminal_value_curve(
            &f64s(&c["prices"]),
            &f64s(&c["load"]),
            &f64s(&c["pv"]),
            &f64s(&c["feed_in"]),
            c["max_energy_wh"].as_f64().unwrap(),
            c["lcos"].as_f64().unwrap(),
            c["dc_to_ac_efficiency"].as_f64().unwrap(),
            c["grid_export_allowed"].as_bool().unwrap(),
        );
        let got = |xs: &[f64]| xs.iter().map(|x| x.to_bits()).collect::<Vec<u64>>();
        let same = got(&curve.energy_wh) == bits(&c["energy_wh"])
            && got(&curve.value_euro) == bits(&c["value_euro"])
            && got(&curve.marginal_euro_per_kwh) == bits(&c["marginal_euro_per_kwh"])
            && curve.residual_energy_wh.to_bits() == u64::from_str_radix(c["residual_energy_wh"].as_str().unwrap(), 16).unwrap()
            && curve.window_slots as u64 == c["window_slots"].as_u64().unwrap();
        if !same {
            bad.push((k, c["ties_matter"].as_bool().unwrap()));
        }
    }
    assert!(bad.is_empty(), "{} von {} Kurven weichen ab (Fall, quicksort≠stabil): {:?}", bad.len(), cases.len(), bad);
}
