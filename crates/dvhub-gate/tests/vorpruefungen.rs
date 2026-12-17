//! Die acht Vorprüfungen in fester Reihenfolge (VCL v6 D.1) – Port von `test/gate-order.test.js@8c0f34ea`
//! samt Formprüfung, Wertemengen gegen `testdata/gate/constants.json` und Node-Form der Ergebnisse.
//!
//! Für JEDES Paar (i < j) wird eine Operation gebaut, die an Prüfung i UND an Prüfung j scheitert;
//! erwartet wird immer das Ergebnis von Prüfung i (28 Paare). Kein Fall erreicht die Senke.

mod common;
use common::rig::*;
use common::*;
use dvhub_gate::{Action, GateOp, PRE_CHECKS, ReleaseState, TargetClass};
use dvhub_record::write::{Kind, Outcome};
use serde_json::{Value, json};

fn constants() -> Value {
    serde_json::from_str(include_str!("../../../testdata/gate/constants.json")).expect("golden")
}

/// Was jede Prüfung (unabhängig von den anderen) zum Scheitern bringt und was sie dann meldet.
fn expect(name: &str) -> (Outcome, Option<&'static str>) {
    match name {
        "halt" => (Outcome::BlockedNothalt, Some("not_halt")),
        "deadline" => (Outcome::BlockedGate, Some("expired")),
        "readOnly" => (Outcome::BlockedReadonly, Some("read_only")),
        "release" => (Outcome::BlockedGate, Some("profile_invalid")),
        "target" => (Outcome::BlockedGate, Some("stage_not_released")),
        "lease" => (Outcome::BlockedGate, Some("lease_epoch_stale")),
        "constraint" => (Outcome::BlockedGate, Some("constraint")),
        "unchanged" => (Outcome::SkippedUnchanged, None),
        _ => unreachable!(),
    }
}

/// Fehlerbilder aufbauen, Operation einreichen; Ergebnis und ob die Senke für diese Operation gerufen wurde.
async fn run_with(names: &[&str]) -> (dvhub_gate::SubmitResult, usize) {
    let h = Harness::rig();
    if names.contains(&"unchanged") {
        // „unverändert“: derselbe Wert wurde vorher quittiert geschrieben.
        assert_eq!(h.gate.submit(h.op()).await.outcome, Outcome::Ok, "Vorbereitung");
    }
    if names.contains(&"release") {
        h.gate.set_release(DEV, ReleaseState::ProfileInvalid);
    }
    if names.contains(&"target") {
        h.gate.set_released([TargetClass::DvCurtail].into_iter().collect());
    }
    if names.contains(&"readOnly") {
        h.gate.force_read_only();
    }
    if names.contains(&"halt") {
        h.gate.enter_halt("api", tick(1)).await;
    }
    let mut op = h.op(); // nach den Fehlerbildern gebaut: Lease-Epoche aktuell
    if names.contains(&"deadline") {
        op.valid_until_ms = Some(h.clock.now_ms() - 1);
    }
    if names.contains(&"lease") {
        let l = op.lease.as_mut().expect("lease");
        l.epoch += 1;
    }
    if names.contains(&"constraint") {
        op.constraints.set.no_grid_charge = Some(true);
    }
    let before = h.sink.attempts();
    let r = h.gate.submit(op).await;
    (r, h.sink.attempts() - before)
}

use dvhub_types::Clock;

#[test]
fn reihenfolge_der_vorpruefungen_ist_die_aus_d1() {
    assert_eq!(PRE_CHECKS, ["halt", "deadline", "readOnly", "release", "target", "lease", "constraint", "unchanged"]);
    assert_eq!(serde_json::to_value(PRE_CHECKS).expect("json"), constants()["preChecks"], "wie Node constants.js");
}

#[tokio::test]
async fn ohne_befund_write_geht_an_die_senke_quittiert() {
    let h = Harness::rig();
    let r = h.gate.submit(h.op()).await;
    assert_eq!((r.outcome, r.delivery), (Outcome::Ok, Some(dvhub_gate::Delivery::Acked)));
    assert_eq!(h.sink.attempts(), 1);
    assert_eq!(h.sink.writes()[0].value, num(170.0));
    assert_eq!(h.sink.writes()[0].op_id, r.op_id, "die Senke bekommt dieselbe opId");
}

#[tokio::test]
async fn jede_vorpruefung_allein_sperrt_bzw_laesst_aus() {
    for name in PRE_CHECKS {
        let (r, calls) = run_with(&[name]).await;
        let (outcome, detail) = expect(name);
        assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (outcome, detail, Some(name)), "{name}");
        assert_eq!(r.delivery, None, "{name}: nicht versucht");
        assert!(!r.possibly_effective(), "{name}");
        assert_eq!(calls, 0, "{name}: die Senke wurde nicht gerufen");
    }
}

#[tokio::test]
async fn reihenfolge_jedes_paar_die_fruehere_schlaegt_die_spaetere() {
    let mut n = 0;
    for (i, a) in PRE_CHECKS.iter().enumerate() {
        for b in &PRE_CHECKS[i + 1..] {
            let (r, calls) = run_with(&[a, b]).await;
            let (outcome, detail) = expect(a);
            assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (outcome, detail, Some(*a)), "{a} vor {b}");
            assert_eq!((r.delivery, calls), (None, 0), "{a} vor {b}");
            n += 1;
        }
    }
    assert_eq!(n, 28);
}

#[tokio::test]
async fn vorpruefung_5_unbekanntes_ziel_auch_vor_lease_und_einschraenkung() {
    let h = Harness::rig();
    let mut op = GateOp { point: "unbekanntesZiel".into(), lease: Some(dvhub_gate::Lease { resource: "x".into(), epoch: 99 }), ..h.op() };
    op.constraints.set.no_grid_charge = Some(true);
    let r = h.gate.submit(op).await;
    assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (Outcome::BlockedGate, Some("unknown_target"), Some("target")));
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn vorpruefung_6_lease_fehlt_oder_gehoert_zu_einer_anderen_ressource() {
    let h = Harness::rig();
    let missing = h.gate.submit(GateOp { lease: None, ..h.op() }).await;
    assert_eq!(missing.detail.as_deref(), Some("lease_missing"));
    let other = h.gate.submit(GateOp { lease: h.lease(DEV, "pvExport"), ..h.op() }).await;
    assert_eq!(other.detail.as_deref(), Some("lease_resource_mismatch"));
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn vorpruefung_7_pruefer_der_in_panik_geraet_sperrt_grund_steht_im_ergebnis() {
    // Node: „Prüfer, der wirft oder ein Promise liefert, sperrt (fail-closed)“ – in Rust: Panik.
    let h = Harness::rig();
    h.gate
        .set_constraint_checker(std::sync::Arc::new(|_: &GateOp, _: &dvhub_gate::PointPolicy| -> Result<(), String> { panic!("kaputt") }));
    let r = h.gate.submit(h.op()).await;
    assert_eq!((r.outcome, r.detail.as_deref(), r.reason.as_deref()), (Outcome::BlockedGate, Some("constraint"), Some("checker_error")));
    let toy = Harness::rig();
    let mut op = toy.op();
    op.constraints.set.no_grid_charge = Some(true);
    op.constraints.caps.charge_w = Some(0.0);
    assert_eq!(toy.gate.submit(op).await.reason.as_deref(), Some("noGridCharge"));
    // Voreinstellung (wie Node allowAllConstraints): erlauben.
    let allow = Harness::new();
    let mut op = intent("heater", "powerW", 100.0, "t");
    op.constraints.set.no_grid_charge = Some(true);
    assert_eq!(send(&allow.gate, op).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.attempts() + toy.sink.attempts(), 0);
}

#[tokio::test]
async fn vorpruefung_8_gilt_nur_fuer_kind_write() {
    let h = Harness::rig();
    let hb = || GateOp { point: "heartbeat".into(), value: num(30.0), kind: Kind::Heartbeat, action: Action::Keepalive, ..h.op() };
    h.gate.submit(hb()).await;
    assert_eq!(h.gate.submit(hb()).await.outcome, Outcome::Ok, "Lebenszeichen schreibt trotz gleichem Wert");
    h.gate.submit(GateOp { kind: Kind::SequenceStep, ..h.op() }).await;
    assert_eq!(h.gate.submit(GateOp { kind: Kind::SequenceStep, step: 1, ..h.op() }).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.attempts(), 4);
}

#[tokio::test]
async fn ungueltige_operation_wird_vor_allen_vorpruefungen_gesperrt_auch_im_not_halt() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    for (bad, field) in [
        (GateOp { device: String::new(), ..h.op() }, "device"),
        (GateOp { value: num(f64::NAN), ..h.op() }, "value"),
        (GateOp { source: String::new(), ..h.op() }, "source"),
        (GateOp { confirmed_by: Some(String::new()), ..h.op() }, "confirmedBy"),
    ] {
        let r = h.gate.submit(bad).await;
        assert_eq!(
            (r.outcome, r.detail.as_deref(), r.blocked_by, r.reason.as_deref()),
            (Outcome::BlockedGate, Some("invalid_op"), Some("shape"), Some(field))
        );
        assert!(r.op_id.starts_with("invalid-"), "eigene Kennung: {}", r.op_id);
    }
}

#[tokio::test]
async fn unbekannter_freigabezustand_nie_gemeldetes_geraet_gilt_als_setup_incomplete() {
    let h = Harness::rig();
    assert_eq!(h.gate.release_state("nie-gemeldet"), ReleaseState::SetupIncomplete);
    let r = h.gate.submit(GateOp { device: "nie-gemeldet".into(), ..h.op() }).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("setup_incomplete")));
}

// --- Form der Node-Operation (Kreuztest T5) ------------------------------------------------------------

fn node_op() -> Value {
    json!({
        "device": "sungrow-master", "point": "emsCmd", "value": 170, "source": "rule:test", "kind": "write",
        "action": "command", "lease": { "resource": "batteryControl", "epoch": 3 },
        "constraints": { "set": {}, "caps": {}, "enforcedBy": [] }, "validUntilMs": null,
        "tick": { "loop": "eval", "seq": 7 }, "step": 0
    })
}

#[test]
fn node_form_lesen_geschlossene_schluesselmenge() {
    // Node: „ungültige Operation (Form) wird vor allen Vorprüfungen gesperrt“ – dieselben Fehlerbilder.
    let ok = GateOp::from_json(&node_op()).expect("gültig");
    assert_eq!((ok.action, ok.lease.as_ref().map(|l| l.epoch), ok.value.clone()), (Action::Command, Some(3), num(170.0)));
    let with = |k: &str, v: Value| {
        let mut o = node_op();
        o[k] = v;
        o
    };
    for (bad, field) in [
        (with("action", json!("gridSetpoint")), "action"),
        (with("extra", json!(1)), "unbekannter Schlüssel extra"),
        (with("tick", json!({ "loop": "irgendwas", "seq": 1 })), "tick"),
        (with("tick", json!({ "loop": "eval", "seq": 1, "startedMs": 5 })), "tick"),
        (with("constraints", json!({ "set": { "noGridCharge": "ja" }, "caps": {}, "enforcedBy": [] })), "constraints.set.noGridCharge"),
        (with("constraints", json!({ "set": { "irgendwas": 1 }, "caps": {}, "enforcedBy": [] })), "constraints.set.irgendwas"),
        (with("lease", json!({ "resource": "batteryControl", "epoch": 1, "x": 1 })), "lease"),
        (with("legacy", json!({ "sink": "inv", "fn": "mbWriteSingle", "args": [] })), "legacy"),
        (with("kind", json!("sequence_step")), "kind"),
        (with("step", json!(-1)), "step"),
        (json!(null), "op ist kein Objekt"),
    ] {
        assert_eq!(GateOp::from_json(&bad).err().as_deref(), Some(field), "{bad}");
    }
    // `x-`/`_`-Schlüssel werden ignoriert, nicht abgelehnt; `legacy: null` ist erlaubt.
    let mut o = node_op();
    o["x-trace"] = json!("abc");
    o["_debug"] = json!(true);
    o["legacy"] = Value::Null;
    o["kind"] = json!("sequenceStep");
    assert_eq!(GateOp::from_json(&o).map(|x| x.kind), Ok(Kind::SequenceStep));
}

#[test]
fn node_form_rundlauf() {
    let h_op = {
        let mut op = GateOp::from_json(&node_op()).expect("gültig");
        op.requested = Some(num(175.5));
        op.confirmed_by = Some("operator:t".into());
        op.rule_id = Some("r1".into());
        op.constraints.set.no_grid_charge = Some(true);
        op.constraints.set.max_charge_w = Some(3000.0);
        op.constraints.caps.charge_w = Some(1800.0);
        op.constraints.enforced_by = vec!["chargeAtMostPvSurplus".into()];
        op.valid_until_ms = Some(1_700_000_005_000);
        op
    };
    let j = h_op.to_json();
    assert_eq!(j["kind"], "write");
    assert_eq!(j["value"], json!(170), "ganze Zahl wie in JavaScript");
    assert_eq!(GateOp::from_json(&j), Ok(h_op));
}

#[test]
fn wertemengen_wie_node() {
    let g = constants();
    let actions: Vec<_> = Action::ALL.iter().map(|a| a.as_str()).collect();
    assert_eq!(json!(actions), g["actions"]);
    let states: Vec<_> = ReleaseState::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(json!(states), g["releaseStates"]);
    assert_eq!(json!(dvhub_gate::op::GATE_OP_KEYS), g["gateOpKeys"]);
    let mut lease: Vec<_> = Action::ALL.iter().filter(|a| a.requires_lease()).map(|a| a.as_str()).collect();
    lease.sort();
    assert_eq!(json!(lease), g["leaseRequired"]);
    let mut pi: Vec<_> = Action::ALL.iter().filter(|a| a.blocked_when_profile_invalid()).map(|a| a.as_str()).collect();
    pi.sort();
    assert_eq!(json!(pi), g["blockedWhenProfileInvalid"]);
    let kinds: Vec<_> = [Kind::Write, Kind::Keepalive, Kind::Restore, Kind::SequenceStep, Kind::Neutralize, Kind::Heartbeat]
        .map(dvhub_gate::op::kind_name)
        .to_vec();
    assert_eq!(json!(kinds), g["kinds"]);
    let outcomes = [
        Outcome::Ok,
        Outcome::Error,
        Outcome::SkippedUnchanged,
        Outcome::SkippedNotOwned,
        Outcome::BlockedReadonly,
        Outcome::BlockedNothalt,
        Outcome::BlockedGate,
        Outcome::ShadowSuppressed,
    ];
    assert_eq!(serde_json::to_value(outcomes).expect("json"), g["outcomes"]);
    for s in ReleaseState::ALL {
        assert_eq!(s.detail().map(Value::from).unwrap_or(Value::Null), g["releaseDetail"][s.as_str()], "{}", s.as_str());
    }
    // Jeder Zusatzgrund, den Rust mit Node teilt, heißt gleich (Rust-eigene stehen in ABWEICHUNGEN.md).
    let node: Vec<&str> = g["detail"].as_object().expect("detail").values().filter_map(Value::as_str).collect();
    for d in [
        "invalid_op",
        "not_halt",
        "fenced",
        "never_neutralized",
        "neutralize_not_neutral",
        "force_release_unconfirmed",
        "force_release_not_neutral",
        "neutralize_outside_halt",
        "expired",
        "read_only",
        "profile_invalid",
        "setup_incomplete",
        "not_identified",
        "identity_mismatch",
        "release_pass_done",
        "unknown_target",
        "stage_not_released",
        "lease_missing",
        "lease_resource_mismatch",
        "lease_epoch_stale",
        "epoch_stale",
        "not_controlled",
        "constraint",
    ] {
        assert!(node.contains(&d), "{d} fehlt in Node DETAIL");
    }
}

#[tokio::test]
async fn submit_result_in_node_form() {
    let h = Harness::rig();
    let r = h.gate.submit(h.op()).await;
    assert_eq!(
        r.node_json(),
        json!({ "opId": "eval-7-sungrow-master-emsCmd-0", "outcome": "ok", "delivery": "acked", "trust": "contract",
                "delivered": true, "pickup": false, "possiblyEffective": true })
    );
    let r = h.gate.submit(GateOp { lease: None, ..h.op() }).await;
    assert_eq!(
        r.node_json(),
        json!({ "opId": "eval-7-sungrow-master-emsCmd-0~2", "outcome": "blocked_gate", "delivery": null, "detail": "lease_missing",
                "blockedBy": "lease", "trust": "contract", "delivered": false, "pickup": false, "possiblyEffective": false })
    );
}
