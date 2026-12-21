//! Abspieltest: Node `services/optimizer/eos-evcc-bridge.js` @84694cce (reine Exporte) gegen
//! `dvhub_ev::eos_evcc_bridge`. Vektoren aus dem Hook (`testdata/p10/vectors/…`, gezogen von `dvhub-ev` mit `--nur` auf die
//! E-Auto-/Wallbox-Tests). Die Brücken-Sitzungen (`createEosEvccBridge`) prüft `evcc_bridge_h.rs` (H-Aufnahmen).

use dvhub_ev::eos_evcc_bridge::{
    BridgeConfig, apply_grid_cap, build_ev_plan, effective_ev_max_charge_w, ev_charge_rates, min_charge_w, normalize_override,
    one_phase_charging_available, override_limits, power_to_current_a, resolve_evcc_bridge_config, slot_at, snap_to_whole_amps,
};
use dvhub_vectors::{Outcome, Vector, diff, same};
use serde_json::{Value, json};

const DATEI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/p10/vectors/services.optimizer.eos-evcc-bridge.jsonl");

fn vectors() -> Vec<Vector> {
    std::fs::read_to_string(DATEI)
        .expect("Vektordatei")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Vector::parse(l).expect("Vektor"))
        .collect()
}

fn arg(v: &Vector, i: usize) -> Value {
    v.args.get(i).cloned().filter(|x| !dvhub_vectors::is_undefined(x)).unwrap_or(Value::Null)
}
fn n(v: &Value) -> f64 {
    dvhub_vectors::as_f64(v).unwrap_or(f64::NAN)
}
fn fnum(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }})
    } else {
        dvhub_config::js::num(x)
    }
}

/// Ein Vektor → Rust-Ergebnis; `None` = Funktion ohne Gegenstück hier.
fn run(v: &Vector) -> Option<Value> {
    let a0 = arg(v, 0);
    Some(match v.function.as_str() {
        "snapToWholeAmps" => fnum(snap_to_whole_amps(n(&a0))),
        "resolveEvccBridgeConfig" => resolve_evcc_bridge_config(&a0).to_value(),
        "effectiveEvMaxChargeW" => fnum(effective_ev_max_charge_w(&a0)),
        "evChargeRates" => Value::Array(ev_charge_rates(&a0).into_iter().map(fnum).collect()),
        "onePhaseChargingAvailable" => {
            let lps = arg(v, 1).as_array().cloned().unwrap_or_default();
            json!(one_phase_charging_available(&a0, &lps))
        }
        "powerToCurrentA" => fnum(power_to_current_a(n(&a0), &BridgeConfig::from_value(&arg(v, 1)))),
        "buildEvPlan" => Value::Array(build_ev_plan(&a0, &BridgeConfig::from_value(&arg(v, 1)))),
        "applyGridCap" => {
            let cap = v.args.get(2).filter(|x| !dvhub_vectors::is_undefined(x)).cloned();
            apply_grid_cap(&a0, &BridgeConfig::from_value(&arg(v, 1)), cap.as_ref())
        }
        "minChargeW" => fnum(min_charge_w(&BridgeConfig::from_value(&a0))),
        "overrideLimits" => override_limits(&BridgeConfig::from_value(&a0)),
        "normalizeOverride" => normalize_override(&a0, &BridgeConfig::from_value(&arg(v, 1)), n(&arg(v, 2))),
        "slotAt" => {
            let plan = a0.as_array().cloned().unwrap_or_default();
            slot_at(&plan, n(&arg(v, 1))).cloned().unwrap_or(Value::Null)
        }
        _ => return None,
    })
}

#[test]
fn reine_exporte_wie_node() {
    let vs = vectors();
    let mut checked = 0;
    let mut fails = Vec::new();
    for v in vs.iter().filter(|v| v.pure_function()) {
        let Some(got) = run(v) else { continue };
        let Outcome::Returns(want) = &v.outcome else { continue };
        checked += 1;
        if !same(&got, want) {
            fails.push(format!("{}({}): {:?}\n  soll {want}\n  ist  {got}", v.function, v.src, diff(&got, want)));
        }
    }
    assert!(
        fails.is_empty(),
        "{} von {checked} abweichend:\n{}",
        fails.len(),
        fails.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
    );
    assert!(checked >= 650, "nur {checked} Vektoren geprüft");
}
