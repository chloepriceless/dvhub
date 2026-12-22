//! Ereignis `dvhub.write/2` aus dem Tor (P1-T5): Felder und Werte wie Node `emit()` (`services/gate/index.js`
//! @ 8c0f34ea) – `op_id` wie im Ergebnis, `action`, `step`, `lease`, `delivery`, `trust`; `detail`, `unit`,
//! `rule_id` fehlen, wenn leer; die Draht-Ebene trägt `wire`. Ungültige Operationen erzeugen wie in Node kein
//! Ereignis (das Schema kann eine leere Geräte-/Punktkennung oder einen nicht-endlichen Wert nicht darstellen).

mod common;

use common::*;
use dvhub_gate::{Action, Delivery, GateOp, SinkError};
use dvhub_record::write::{Kind, Layer, Outcome, Trust, WriteEvent};

fn semantisch(h: &Harness) -> Vec<WriteEvent> {
    h.events().into_iter().filter(|e| e.layer == Layer::Semantic).collect()
}

#[tokio::test]
async fn ereignis_traegt_opid_aktion_schritt_lease_zustellung_und_vertrauen() {
    let h = Harness::rig();
    let op = GateOp { rule_id: Some("r1".into()), requested: Some(num(175.0)), step: 2, ..h.op() };
    let r = h.gate.submit(op.clone()).await;
    assert_eq!(r.outcome, Outcome::Ok);
    let sem = semantisch(&h);
    assert_eq!(sem.len(), 1);
    let e = &sem[0];
    assert_eq!(e.op_id, r.op_id, "dieselbe Kennung im Ergebnis und im Ereignis");
    assert_eq!(e.op_id, "eval-7-sungrow-master-emsCmd-2");
    assert_eq!((e.action, e.step, &e.lease), (Action::Command, 2, &op.lease));
    assert_eq!((e.delivery, e.trust, e.error.as_deref(), e.detail.as_deref()), (Some(Delivery::Acked), Trust::Contract, None, None));
    let j = serde_json::to_value(e).expect("json");
    assert_eq!(j["schema"], "dvhub.write/2");
    assert_eq!(j["cause"], serde_json::json!({ "source": "rule:test", "gates": [], "rule_id": "r1" }));
    assert_eq!(j["value"], serde_json::json!({ "eng": 170, "requested": 175 }), "ohne Einheit kein unit-Schlüssel");
    assert_eq!(j["lease"], serde_json::json!({ "resource": "batteryControl", "epoch": 1 }));
    assert_eq!(j["target"], serde_json::json!({ "kind": "modbus", "device": "sungrow-master" }));
    assert!(j.get("detail").is_none() && j.get("wire").is_none());
    assert_eq!(j["tick"], serde_json::json!({ "loop": "eval", "seq": 7 }));
}

#[tokio::test]
async fn gesperrte_operation_ohne_zustellung_mit_grund() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    let n = h.events().len();
    let r = h.gate.submit(h.op()).await;
    let ev = h.events();
    assert_eq!(ev.len(), n + 1, "genau ein Ereignis je Operation");
    let e = &ev[n];
    assert_eq!(
        (e.outcome, e.delivery, e.detail.as_deref(), e.op_id.as_str()),
        (Outcome::BlockedNothalt, None, Some("not_halt"), r.op_id.as_str())
    );
    let j = serde_json::to_value(e).expect("json");
    assert_eq!((&j["delivery"], &j["error"]), (&serde_json::Value::Null, &serde_json::Value::Null), "Pflichtfelder als null");
    assert!(j["state_flags"]["not_halt"].as_bool().expect("bool"));
}

#[tokio::test]
async fn senkenfehler_mit_zustellung_und_meldung() {
    let h = Harness::rig();
    h.sink.fail_next(SinkError::ModbusException(4));
    let r = h.gate.submit(h.op()).await;
    let sem = semantisch(&h);
    assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(Delivery::Unknown)));
    assert_eq!(
        (sem[0].outcome, sem[0].delivery, sem[0].error.as_deref()),
        (Outcome::Error, Some(Delivery::Unknown), Some("modbus exception 4"))
    );
    let draht: Vec<_> = h.events().into_iter().filter(|e| e.layer == Layer::Wire).collect();
    assert_eq!(draht.len(), 1, "Ausnahme 4 ging auf den Draht");
    assert_eq!((draht[0].op_id.as_str(), draht[0].delivery), (r.op_id.as_str(), Some(Delivery::Unknown)));
    assert!(draht[0].wire.is_some(), "Draht-Ebene trägt wire (hier leer: Ziel ohne Kodierung)");
}

#[tokio::test]
async fn leere_einheit_fehlt_im_ereignis_wie_node() {
    // Node: `...(pol?.unit ? { unit: pol.unit } : {})` – eine leere Einheit erscheint nicht.
    let mut p = rig::rig_policies();
    let mut pol = p.get(rig::DEV, "emsCmd").cloned().expect("emsCmd");
    pol.unit = Some(String::new());
    p.insert(rig::DEV, "emsCmd", pol);
    let h = Harness::from_policies(|s| s.released = [dvhub_gate::TargetClass::BatteryGrid].into_iter().collect(), p);
    let op =
        GateOp { lease: Some(dvhub_gate::Lease { resource: rig::RES.into(), epoch: h.gate.lease_epoch(rig::DEV, rig::RES) }), ..rig_op() };
    assert_eq!(h.gate.submit(op).await.outcome, Outcome::Ok);
    let e = &semantisch(&h)[0];
    assert_eq!(e.value.unit, None);
    assert!(serde_json::to_value(e).expect("json")["value"].get("unit").is_none());
}

fn rig_op() -> GateOp {
    Harness::rig().op()
}

#[tokio::test]
async fn ungueltige_operation_ohne_ereignis_wie_node() {
    let h = Harness::rig();
    for bad in
        [GateOp { device: String::new(), ..h.op() }, GateOp { value: num(f64::NAN), ..h.op() }, GateOp { source: String::new(), ..h.op() }]
    {
        let r = h.gate.submit(bad).await;
        assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (Outcome::BlockedGate, Some("invalid_op"), Some("shape")));
    }
    assert!(h.events().is_empty(), "Node: kein Ereignis für eine ungültige Operation");
}

#[tokio::test]
async fn kind_und_aktion_in_node_schreibweise() {
    let h = Harness::rig();
    h.gate.submit(GateOp { kind: Kind::SequenceStep, ..h.op() }).await;
    let j = serde_json::to_value(&semantisch(&h)[0]).expect("json");
    assert_eq!((j["kind"].as_str(), j["action"].as_str(), j["delivery"].as_str()), (Some("sequenceStep"), Some("command"), Some("acked")));
}
