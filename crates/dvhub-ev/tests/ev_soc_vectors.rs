//! Abspieltest Node `ev-soc.js`, `ev-arrival.js#estimateArrivalSoc`, `ev-targets.js` (reine Teile) @84694cce gegen
//! `dvhub_ev`.

mod common;

use common::{VecSources, check, clock, finish, pure, result, undef};
use dvhub_ev::ev_arrival::{ArrivalInput, estimate_arrival_soc};
use dvhub_ev::ev_soc::{EvPlugTracker, MaxStopSoc, resolve_ev_plugged, resolve_ev_soc_pct_at, resolve_ev_soc_reading};
use dvhub_ev::ev_targets::{build_ev_value_inputs, configured_max_soc_pct, ev_max_stop_soc_pct};
use dvhub_vectors::{Ext, Outcome};
use serde_json::{Value, json};

const SOC: &str = "services.optimizer.ev-soc.jsonl";
const ARR: &str = "services.optimizer.ev-arrival.jsonl";
const TGT: &str = "services.optimizer.ev-targets.jsonl";

fn opt_val(v: &Value) -> Option<Value> {
    if undef(v) || v.is_null() { None } else { Some(v.clone()) }
}

#[test]
fn resolve_ev_soc_pct_vektoren() {
    let vs = pure(SOC, "resolveEvSocPct");
    let mut fails = Vec::new();
    for v in &vs {
        let now = clock(&v.ext).unwrap_or(0.0);
        let src = VecSources::new(&v.args[0], "0", &v.ext);
        let got = resolve_ev_soc_pct_at(&src, now).unwrap_or(Value::Null);
        check(v, &got, result(v), &mut fails);
    }
    finish("resolveEvSocPct", vs.len(), &fails);
}

#[test]
fn resolve_ev_soc_reading_vektoren() {
    let vs = pure(SOC, "resolveEvSocReading");
    let mut fails = Vec::new();
    for v in &vs {
        let now = v.args.get(1).and_then(dvhub_vectors::as_f64).or_else(|| clock(&v.ext)).unwrap_or(0.0);
        let src = VecSources::new(&v.args[0], "0", &v.ext);
        let got = resolve_ev_soc_reading(&src, now).unwrap_or(Value::Null);
        check(v, &got, result(v), &mut fails);
    }
    finish("resolveEvSocReading", vs.len(), &fails);
}

#[test]
fn resolve_ev_plugged_vektoren() {
    let vs = pure(SOC, "resolveEvPlugged");
    let mut fails = Vec::new();
    for v in &vs {
        let src = VecSources::new(&v.args[0], "0", &v.ext);
        let got = resolve_ev_plugged(&src).map_or(Value::Null, Value::Bool);
        check(v, &got, result(v), &mut fails);
    }
    finish("resolveEvPlugged", vs.len(), &fails);
}

#[test]
fn ev_plug_tracker_sitzungen() {
    let vs = pure(SOC, "createEvPlugTracker");
    let mut fails = Vec::new();
    for v in &vs {
        let ticks = v.args.first().and_then(|a| a.get("stableTicks")).and_then(dvhub_vectors::as_f64).unwrap_or(2.0) as u32;
        let mut t = EvPlugTracker::new(ticks);
        for e in v.events.as_deref().unwrap_or(&[]) {
            assert_eq!(e.method, "update");
            let arg = e.args.first().map_or(Value::Null, |a| if undef(a) { Value::Null } else { a.clone() });
            let got = t.update(arg).to_json();
            if let Outcome::Returns(want) = &e.outcome {
                check(v, &got, want, &mut fails);
            }
        }
    }
    finish("createEvPlugTracker", vs.len(), &fails);
}

#[test]
fn max_stop_soc_sitzungen() {
    let vs = pure(SOC, "createMaxStopSoc");
    let mut fails = Vec::new();
    for v in &vs {
        let mut m = MaxStopSoc::new();
        for e in v.events.as_deref().unwrap_or(&[]) {
            assert_eq!(e.method, "resolve");
            let now = e.args.get(1).and_then(dvhub_vectors::as_f64).or_else(|| clock(&e.ext)).unwrap_or(0.0);
            let src = VecSources::new(&e.args[0], &format!("@{}.0", e.i), &e.ext);
            let got = m.resolve(&src, now).unwrap_or(Value::Null);
            if let Outcome::Returns(want) = &e.outcome {
                check(v, &got, want, &mut fails);
            }
        }
    }
    finish("createMaxStopSoc", vs.len(), &fails);
}

#[test]
fn estimate_arrival_soc_vektoren() {
    let vs = pure(ARR, "estimateArrivalSoc");
    let mut fails = Vec::new();
    for v in &vs {
        let a = &v.args[0];
        let f = |k: &str| a.get(k).filter(|x| !undef(x));
        let input = ArrivalInput {
            plugged: f("plugged").cloned().unwrap_or(Value::Null),
            plugged_soc: f("pluggedSoc").and_then(opt_val),
            reading: f("reading").and_then(opt_val),
            trip_start_ms: f("tripStartMs").and_then(dvhub_vectors::as_f64),
            trip_pct: f("tripPct").cloned().unwrap_or(Value::Null),
            now_ms: f("nowMs").and_then(dvhub_vectors::as_f64).or_else(|| clock(&v.ext)).unwrap_or(0.0),
        };
        check(v, &estimate_arrival_soc(&input), result(v), &mut fails);
    }
    finish("estimateArrivalSoc", vs.len(), &fails);
}

#[test]
fn configured_max_soc_pct_vektoren() {
    let vs = pure(TGT, "configuredMaxSocPct");
    let mut fails = Vec::new();
    for v in &vs {
        let opt = v.args.first().filter(|a| !undef(a)).cloned().unwrap_or_else(|| json!({}));
        let got = configured_max_soc_pct(&opt).map_or(Value::Null, |x| json!(x));
        check(v, &got, result(v), &mut fails);
    }
    finish("configuredMaxSocPct", vs.len(), &fails);
}

#[test]
fn ev_max_stop_soc_pct_vektoren() {
    let vs = pure(TGT, "evMaxStopSocPct");
    let mut fails = Vec::new();
    for v in &vs {
        let opt = v.args.first().and_then(|s| s.get("optimizer")).cloned().unwrap_or(Value::Null);
        let got = ev_max_stop_soc_pct(&opt).map_or(Value::Null, |x| json!(x));
        check(v, &got, result(v), &mut fails);
    }
    finish("evMaxStopSocPct", vs.len(), &fails);
}

/// Die Rückrufe `importCtOf`/`feedInCtOf` liefern die aufgezeichneten Antworten je Preis-Slot. Die übrigen 28
/// Vektoren sind unrein (`ext-truncated`: nur 100 Rückrufe aufgezeichnet) und nicht abspielbar.
#[test]
fn build_ev_value_inputs_vektoren() {
    let vs = pure(TGT, "buildEvValueInputs");
    let mut fails = Vec::new();
    let mut n = 0;
    for v in &vs {
        let Outcome::Returns(want) = &v.outcome else { continue };
        let a = &v.args[0];
        let answer = |label: &str| {
            let calls: Vec<(Value, f64)> = v
                .ext
                .iter()
                .filter_map(|e| match e {
                    Ext::Callback { label: l, args, outcome: Outcome::Returns(r), .. } if l == label => {
                        Some((args.first().cloned().unwrap_or(Value::Null), dvhub_vectors::as_f64(r).unwrap_or(f64::NAN)))
                    }
                    _ => None,
                })
                .collect();
            move |s: &Value| calls.iter().find(|(x, _)| x == s).map_or(f64::NAN, |c| c.1)
        };
        let imp = answer("0.importCtOf");
        let fit = answer("0.feedInCtOf");
        // nur abspielbar, wenn jeder Slot-Aufruf aufgezeichnet ist (sonst „zu groß“ gekürzt)
        if v.ext.iter().any(|e| matches!(e, Ext::Callback { outcome: Outcome::Throws(_), .. })) {
            continue;
        }
        let now = a.get("nowMs").and_then(dvhub_vectors::as_f64).or_else(|| clock(&v.ext)).unwrap_or(0.0);
        let f = |k: &str| a.get(k).filter(|x| !undef(x)).cloned().unwrap_or(Value::Null);
        let got = build_ev_value_inputs(&f("priceSlots"), &imp, &fit, &f("pvSlots"), &f("loadSlots"), now);
        n += 1;
        check(v, &got, want, &mut fails);
    }
    finish("buildEvValueInputs", n, &fails);
}

/// Grenzen von `configuredMaxSocPct`, die kein Hook-Vektor trifft (Soll aus Node 84694cce per `node -e`, 08.12.).
#[test]
fn configured_max_soc_pct_grenzen() {
    let cases = [
        (json!(9.6), None),
        (json!(9.4), None),
        (json!(10), Some(10.0)),
        (json!("10"), Some(10.0)),
        (json!(100), Some(100.0)),
        (json!(100.4), None),
        (json!(""), None),
        (Value::Null, None),
        (json!("abc"), None),
        (json!(55.5), Some(56.0)),
    ];
    for (v, want) in cases {
        assert_eq!(configured_max_soc_pct(&json!({ "evMaxSocPct": v })), want, "{v}");
    }
    assert_eq!(configured_max_soc_pct(&json!({})), None);
}
