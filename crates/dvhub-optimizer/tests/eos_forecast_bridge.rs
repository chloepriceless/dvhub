//! Reine Bausteine der Prognose-Brücke gegen Golden-Fälle aus Node 84694cce (`testdata/gen-bridge.mjs`):
//! Auffüllen, lückenlose Preise, Einspeise-Basis, Raster-Filter, Prognose-/Steuerzeitraum, Fristen, Preisschwanz.

#![allow(clippy::unwrap_used)]

use dvhub_optimizer::eos_forecast_bridge as b;
use serde_json::{Value, json};

/// `{"$num": "-Infinity"}` → f64; Zahl → f64; null → NaN.
fn num(v: &Value) -> f64 {
    match v {
        Value::Object(m) if m.contains_key("$num") => match m["$num"].as_str().unwrap() {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            _ => f64::NAN,
        },
        Value::Number(n) => n.as_f64().unwrap(),
        _ => f64::NAN,
    }
}

fn opt_num(v: &Value) -> Option<f64> {
    let x = num(v);
    (!x.is_nan()).then_some(x)
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn deadlines(v: &Value) -> Vec<b::Deadline> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|d| b::Deadline {
            kind: d["kind"].as_str().unwrap().into(),
            id: d.get("id").and_then(Value::as_str).map(String::from),
            at_ms: d["atMs"].as_f64().unwrap(),
        })
        .collect()
}

fn run(fn_name: &str, a: &[Value]) -> Value {
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    match fn_name {
        "contiguousPriceEndMs" => {
            let x = b::contiguous_price_end_ms(&arr(&a[0]), num(&a[1]));
            if x.is_finite() { json!(x) } else { json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }}) }
        }
        "padSeriesBackToNow" => json!(b::pad_series_back_to_now(&arr(&a[0]), num(&a[1]))),
        "padSlotsBackToNow" => json!(b::pad_slots_back_to_now(&arr(&a[0]), num(&a[1]), num(&a[2]))),
        "fixedFeedInSlots" => json!(b::fixed_feed_in_slots(&arr(&a[0]), Some(&a[1]).filter(|t| !t.is_null()))),
        "eosFeedInBasis" => json!(b::eos_feed_in_basis(&a[0])),
        "eosPlanFeedInBasis" => b::eos_plan_feed_in_basis(Some(&a[0]), &a[1], num(&a[2]), num(&a[3])),
        "keepOnGridSlots" => json!(b::keep_on_grid_slots(&arr(&a[0]), 15 * 60_000)),
        "controlHorizonMode" => json!(b::control_horizon_mode(&a[0])),
        "resolveEosPredictionHours" => json!(b::resolve_eos_prediction_hours(&a[0])),
        "resolveControlHorizonMaxHours" => json!(b::resolve_control_horizon_max_hours(&a[0])),
        "computeControlHorizonHours" => {
            let lists: Vec<Vec<Value>> = a[0].as_array().unwrap().iter().map(arr).collect();
            let refs: Vec<&[Value]> = lists.iter().map(Vec::as_slice).collect();
            json!(b::compute_control_horizon_hours(&refs, num(&a[1]), 15.0 * 60_000.0, num(&a[2])))
        }
        "decideControlHorizon" => b::decide_control_horizon(opt_num(&a[0]), a[1].as_str().unwrap(), &deadlines(&a[2]), num(&a[3])),
        "extendIntoForecast" => b::extend_into_forecast(&a[0], opt_num(&a[1]), Some(&a[2]).filter(|e| !e.is_null())),
        "extendForEvDeadline" => b::extend_for_ev_deadline(
            &a[0],
            &b::EvDeadlineInput {
                ev_at_ms: opt_num(&a[1]),
                full_hours: opt_num(&a[2]),
                window_start_ms: num(&a[3]),
                real_covered_end_ms: opt_num(&a[4]),
                estimated_from: Some(&a[5]).filter(|e| !e.is_null()),
            },
        ),
        "resolveEosTailHours" => json!(b::resolve_eos_tail_hours(&a[0])),
        "priceFillUntilMs" => {
            let max = opt_num(&a[3]).unwrap_or(b::PRICE_FILL_MAX_MS);
            json!(b::price_fill_until_ms(&arr(&a[0]), &arr(&a[1]), num(&a[2]), max))
        }
        other => panic!("unbekannt {other}"),
    }
}

#[test]
fn bausteine_wie_node() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/vectors/eos-forecast-bridge.jsonl")).unwrap();
    let mut bad = Vec::new();
    let mut n = 0;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let v: Value = serde_json::from_str(line).unwrap();
        let f = v["fn"].as_str().unwrap();
        let got = run(f, v["args"].as_array().unwrap());
        n += 1;
        if !same(&got, &v["result"]) {
            bad.push(format!("{f} {}\n  rust {}\n  node {}", n, got, v["result"]).chars().take(900).collect::<String>());
        }
    }
    assert!(bad.is_empty(), "{} von {n} weichen ab:\n{}", bad.len(), bad.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    assert!(n >= 1300, "{n}");
}
