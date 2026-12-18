//! Börsenplanung mit ungünstigen, aber gültigen Einstellungen: Der Löser hat ein festes Zustandsbudget, und eine Stufe
//! wird nie über jeden Planungshorizont hinaus ausgerollt (Rechnung läuft unter der Kern-Sperre).

use dvhub_iface::milp::pick_milp_plan;
use dvhub_iface::small_market_automation::{SLOT_DURATION_HOURS, expand_chain_slots, pick_multi_block_plan};
use serde_json::{Value, json};

const SLOT_DURATION_MS: f64 = 900_000.0;
use std::time::{Duration, Instant};

fn slots(n: usize) -> Value {
    Value::Array((0..n).map(|i| json!({"ts": i as f64 * SLOT_DURATION_MS, "ct_kwh": 10 + (i * 7) % 13})).collect())
}

fn stufen(n: usize) -> Value {
    Value::Array((0..n).map(|_| json!({"dischargeW": -1000, "dischargeSlots": 1, "cooldownSlots": 0})).collect())
}

fn milp(stages: &Value, n: usize, kwh: f64) -> dvhub_iface::small_market_automation::Plan {
    pick_milp_plan(Some(&slots(n)), Some(stages), Some(&json!(-1000)), Some(kwh), None, SLOT_DURATION_MS, SLOT_DURATION_HOURS)
}

/// Zehn gleiche Stufen, 40 Viertelstunden: über 8 Milliarden Zustände. Statt Speicher und Kern zu blockieren, gibt der
/// Löser auf; der Aufrufer nimmt dann die Greedy-Planung (wie ohne Löser in Node).
#[test]
fn zehn_stufen_geben_rechtzeitig_auf() {
    let t = Instant::now();
    let p = milp(&stufen(10), 40, 10.0);
    assert!(p.selected.is_empty());
    // Unter Emulation (scripts/ci.sh, armv7 unter qemu-user: DVHUB_TEST_EMULATOR) sind Zeiten nicht repräsentativ;
    // dort zählt nur die Funktion (GitHub arm64-Läufer: 21,5 s).
    if std::env::var_os("DVHUB_TEST_EMULATOR").is_none() {
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    }
}

/// Vier Stufen über einen Tag mit 40 kWh (314 928 Zustände) bleiben exakt gelöst.
#[test]
fn uebliche_stufen_bleiben_im_budget() {
    let drei = json!([
        {"dischargeW": -10000, "dischargeSlots": 2, "cooldownSlots": 1, "cooldownW": -2000},
        {"dischargeW": -7000, "dischargeSlots": 3, "cooldownSlots": 0},
        {"dischargeW": -4000, "dischargeSlots": 4, "cooldownSlots": 0},
        {"dischargeW": -2000, "dischargeSlots": 2, "cooldownSlots": 0}
    ]);
    let p = pick_milp_plan(Some(&slots(96)), Some(&drei), Some(&json!(-10000)), Some(40.0), None, SLOT_DURATION_MS, SLOT_DURATION_HOURS);
    assert!(p.total_revenue_ct > 0.0);
}

#[test]
fn riesige_slotzahl_wird_nicht_ausgerollt() {
    for k in ["dischargeSlots", "cooldownSlots"] {
        let mut st = json!([{"dischargeW": -1000, "dischargeSlots": 1, "cooldownW": -500, "cooldownSlots": 0}]);
        st[0][k] = json!(1_000_000_000_u64);
        assert!(milp(&st, 96, 10.0).selected.is_empty());
        let p = pick_multi_block_plan(Some(&slots(96)), Some(&st), Some(&json!(-1000)), None, SLOT_DURATION_MS, SLOT_DURATION_HOURS);
        assert!(p.selected.is_empty(), "passt in keinen Horizont, wie in Node");
    }
    let kette = json!([{"powerW": -1, "slots": 1e9}, {"powerW": -2, "slots": 5}]);
    assert!(expand_chain_slots(Some(&kette)).len() <= 10_000);
}
