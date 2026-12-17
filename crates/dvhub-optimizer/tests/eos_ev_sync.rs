//! E-Auto im OHM-Abgleich (A-P09-15) gegen Node 84694cce.
//!
//! 1. Golden `testdata/gen-ev-devices.mjs`: `buildEosElectricVehicles` (Fähigkeiten von OHMRAKEL42) und
//!    `ohmVehicleBody` – die E-Auto-Bausteine laufen echt über den Port von `dvhub-ev` (`dvhub_ev::services`).

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_optimizer::eos_config_sync::build_eos_electric_vehicles;
use dvhub_optimizer::eos_ohmrakel::ohm_vehicle_body;
use serde_json::Value;

fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.as_f64() != y.as_f64() {
                out.push(format!("{path}: rust {x} node {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push(format!("{path}/{k}: rust {p:?} node {q:?}")),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}/{i}"), p, q, out);
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: rust {a} node {b}"));
            }
        }
    }
}

pub fn p10_ctx(tag: &str) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-p09ev-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let c = dvhub_core::empty_config(dir.join("config.json"));
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(0)), Paths::for_tests(dir));
    let _ = dvhub_ev::services(&ctx);
    ctx
}

#[test]
fn fahrzeug_wie_node() {
    let ctx = p10_ctx("golden");
    let ev = ctx.ports.ev_plan.get();
    let text = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/vectors/eos-ev-devices.jsonl")).unwrap();
    let (mut n, mut bad) = (0, Vec::new());
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let c: Value = serde_json::from_str(line).unwrap();
        let got = build_eos_electric_vehicles(
            &c["cfg"],
            ev.as_ref(),
            Some(&c["chargeStartAt"]),
            Some(&c["targets"]),
            c["onePhaseCharging"].as_bool().unwrap(),
            c["now"].as_f64().unwrap(),
        );
        let mut out = Vec::new();
        diff("ev", &Value::Array(got.clone()), &c["ev"], &mut out);
        // Abweichung (06-ohm-dienst P2-9): OHM kennt nur ganze Prozent; Kommazahlen gehen nach innen gerundet hinein.
        let mut want = c["body"].clone();
        for b in want.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
            if let Some(x) = b["min_soc_percentage"].as_f64().filter(|x| x.fract() != 0.0) {
                b["min_soc_percentage"] = serde_json::json!(x.ceil());
            }
            if let Some(x) = b["max_soc_percentage"].as_f64().filter(|x| x.fract() != 0.0) {
                b["max_soc_percentage"] = serde_json::json!(x.floor());
            }
        }
        diff("body", &ohm_vehicle_body(&got[0]), &want, &mut out);
        if !out.is_empty() {
            bad.push(format!("Fall {n}: {}", out.join("; ")));
        }
        n += 1;
    }
    assert!(n >= 300, "{n} Fälle");
    assert!(bad.is_empty(), "{} von {n} weichen ab:\n{}", bad.len(), bad.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
}
