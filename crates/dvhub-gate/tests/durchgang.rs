//! Not-Halt-Durchgang je Ressource in `order`, Rücklesung NACH dem Write, Besitzabgabe erst nach
//! Bestätigung (VCL v6 A.6, H-2, A.8 I-Release; G10). Sungrow-Ablauf aus Anhang I.2 (c) als Fixture
//! `testdata/gate/sungrow-halt-pass.json`.

mod common;
use common::*;
use dvhub_gate::{Action, Delivery, GateOp, ReadBack, SinkError, sungrow_policies};
use dvhub_record::write::{Kind, Outcome};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../testdata/gate/sungrow-halt-pass.json")).expect("fixture")
}

fn sungrow() -> Harness {
    Harness::from_policies(|_| {}, sungrow_policies())
}

async fn own_all(h: &Harness, f: &Value) {
    for b in f["besitz"].as_array().expect("besitz") {
        let (d, p) = (b["device"].as_str().expect("d"), b["point"].as_str().expect("p"));
        let v = b["value"].as_f64().expect("v");
        h.sink.set_readback(d, p, ReadBack::Value(num(v)));
        let mut op = intent(d, p, v, "eos");
        if p == "heartbeat" {
            op.kind = Kind::Heartbeat;
            op.action = Action::Keepalive;
        }
        assert_eq!(send(&h.gate, op).await.outcome, Outcome::Ok, "{d}/{p}");
    }
}

#[tokio::test]
async fn sungrow_zwei_wechselrichter_anhang_i2c() {
    let f = fixture();
    let h = sungrow();
    own_all(&h, &f).await;
    let n = h.sink.writes().len();
    let rep = h.gate.enter_halt("api", tick(42)).await;
    let w: Vec<Value> = h.sink.writes()[n..]
        .iter()
        .map(|w| {
            assert_eq!(w.action, Action::HaltNeutralize, "{w:?}");
            serde_json::json!({ "device": w.device, "point": w.point, "value": dvhub_gate::policy::js_value(&w.value) })
        })
        .collect();
    assert_eq!(Value::Array(w), f["erwartet"]["writes"], "Reihenfolge Folgegerät vor Führungsgerät, Befehl vor Modus");
    for e in f["erwartet"]["ergebnisse"].as_array().expect("ergebnisse") {
        let (d, p) = (e["device"].as_str().expect("d"), e["point"].as_str().expect("p"));
        let x = rep.results.iter().find(|x| x.device == d && x.point == p).unwrap_or_else(|| panic!("{d}/{p} fehlt"));
        assert_eq!(serde_json::to_value(x.outcome).expect("json"), e["outcome"], "{d}/{p}");
        assert_eq!(x.detail.as_deref(), e["detail"].as_str(), "{d}/{p}");
        assert_eq!(h.gate.owned(d, p).await.is_some(), e["besitzDanach"].as_bool().expect("b"), "{d}/{p} Besitz danach");
    }
    // Jede Operation trägt kind neutralize und eine eigene opId; genau ein Versuch je Operation.
    let ids: std::collections::BTreeSet<_> = rep.results.iter().map(|x| x.op_id.clone()).collect();
    assert_eq!(ids.len(), rep.results.len());
    assert!(rep.results.iter().any(|x| x.op_id == "event-42-sungrow-slave-emsCmd-0"), "{:?}", rep.results);
    let again = h.gate.enter_halt("api", tick(43)).await;
    assert!(again.already_halted && again.results.is_empty());
}

#[tokio::test]
async fn sungrow_fuehrungsgeraet_uebernimmt_modus_0_nicht_besitz_bleibt() {
    let f = fixture();
    let a = &f["abweichung"];
    let h = sungrow();
    own_all(&h, &f).await;
    let (d, p) = (a["device"].as_str().expect("d"), a["point"].as_str().expect("p"));
    h.sink.set_readback_after_write(d, p, ReadBack::Value(num(a["ruecklesungDanach"].as_f64().expect("v"))));
    let n = h.sink.attempts();
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let x = rep.results.iter().find(|x| x.device == d && x.point == p).expect("ergebnis");
    assert_eq!(serde_json::to_value(x.outcome).expect("json"), a["outcome"]);
    assert_eq!(x.detail.as_deref(), a["detail"].as_str());
    assert_eq!(h.gate.owned(d, p).await.is_some(), a["besitzDanach"].as_bool().expect("b"));
    assert_eq!(h.sink.attempts(), n + 3, "kein zweiter Versuch");
}

#[tokio::test]
async fn i_release_besitz_nur_nach_bestaetigtem_grundzustand() {
    // G10: vorher gab der Durchgang den Besitz bei Ok(()) sofort ab; jetzt erst nach der Rücklesung danach.
    for (after, detail, owned) in [
        (None, None, false),
        (Some(ReadBack::Value(num(1500.0))), Some("release_mismatch"), true),
        (Some(ReadBack::Failed("timeout".into())), Some("release_unobserved"), true),
        (Some(ReadBack::Unsupported), Some("release_unconfirmed"), true),
    ] {
        let h = Harness::new();
        h.sink.set_readback("heater", "powerW", ReadBack::Value(num(1500.0)));
        assert_eq!(send(&h.gate, intent("heater", "powerW", 1500.0, "pv")).await.outcome, Outcome::Ok);
        if let Some(r) = after.clone() {
            h.sink.set_readback_after_write("heater", "powerW", r);
        }
        let rep = h.gate.enter_halt("api", tick(1)).await;
        let x = rep.results.iter().find(|x| x.point == "powerW").expect("heater");
        assert_eq!((x.outcome, x.delivery, x.detail.as_deref()), (Outcome::Ok, Some(Delivery::Acked), detail), "{after:?}");
        let o = h.gate.owned("heater", "powerW").await;
        assert_eq!(o.is_some(), owned, "{after:?}");
        if let Some(o) = o {
            // Nicht bestätigt: der Rücknahme-Wert ist unsicherer Kandidat, nichts gilt als „unverändert“.
            assert!(o.candidates().any(|c| *c == num(0.0)) && o.settled().is_none(), "{o:?}");
        }
    }
}

#[tokio::test]
async fn ausnahme_4_beim_ruecknahme_write_rueckgelesen_neutral_gilt_als_erledigt() {
    // B.5 / Node-DV-Rücknahme: Ausnahme 4 heißt „Wirkung unbestimmt“; steht der Grundzustand laut Rücklesung
    // schon am Gerät, wird der Besitz abgegeben – ohne Nachsenden.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(1500.0)));
    send(&h.gate, intent("heater", "powerW", 1500.0, "pv")).await;
    h.sink.fail_next(SinkError::ModbusException(4));
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let x = rep.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!((x.outcome, x.delivery, x.exception_code, x.detail.as_deref()), (Outcome::Error, Some(Delivery::Unknown), Some(4), None));
    assert!(h.gate.owned("heater", "powerW").await.is_none(), "per Rücklesung bestätigt");
    // Ausnahme 2 (abgelehnt): nichts kam an – Besitz bleibt wie vorher, keine Rücklesung als Bestätigung.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(1500.0)));
    send(&h.gate, intent("heater", "powerW", 1500.0, "pv")).await;
    h.sink.fail_next(SinkError::ModbusException(2));
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let x = rep.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!((x.outcome, x.delivery), (Outcome::Error, Some(Delivery::Rejected)));
    let o = h.gate.owned("heater", "powerW").await.expect("Besitz bleibt");
    assert_eq!((o.confirmed, o.uncertain), (Some(num(1500.0)), vec![]));
}

#[tokio::test]
async fn durchgang_von_aussen_nimmt_denselben_weg_mit_ruecklesung_danach() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(1500.0)));
    send(&h.gate, intent("heater", "powerW", 1500.0, "pv")).await;
    // Der Durchgang des Tors lässt den Heizstab im Zweifel aus (Rücklesung gescheitert) …
    h.sink.set_readback("heater", "powerW", ReadBack::Failed("x".into()));
    h.gate.enter_halt("api", tick(1)).await;
    // … ein `haltNeutralize` von außen ist danach kein zweiter Versuch.
    let op = GateOp {
        action: Action::HaltNeutralize,
        kind: Kind::Neutralize,
        value: num(0.0),
        ..intent("heater", "powerW", 0.0, "emergency_stop")
    };
    let r = h.gate.submit(op).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("neutralize_done")));
    // Ein Punkt, den ein abgebrochener Durchgang noch nicht erreicht hat, geht von außen über denselben Weg:
    // Eigentumsbeleg, Write, Rücklesung danach (hier: Gerät übernimmt nicht → Besitz bleibt).
    let h = Harness::new();
    for (d, p, v) in [("heater", "powerW", 1500.0), ("wallbox", "currentA", 16.0)] {
        h.sink.set_readback(d, p, ReadBack::Value(num(v)));
        assert_eq!(send(&h.gate, intent(d, p, v, "eos")).await.outcome, Outcome::Ok);
    }
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(2)).await });
    h.sink.wait_pending(1).await; // Heizstab (vor `wallbox` in der Reihenfolge) ist unterwegs
    halt.abort();
    let _ = halt.await;
    h.sink.hold_writes(false);
    h.sink.set_readback_after_write("wallbox", "currentA", ReadBack::Value(num(16.0)));
    let op = GateOp { action: Action::HaltNeutralize, kind: Kind::Neutralize, ..intent("wallbox", "currentA", 0.0, "emergency_stop") };
    let r = h.gate.submit(op.clone()).await;
    assert_eq!((r.outcome, r.delivery, r.detail.as_deref()), (Outcome::Ok, Some(Delivery::Acked), Some("release_mismatch")));
    assert!(h.gate.owned("wallbox", "currentA").await.is_some(), "nicht bestätigt: Besitz bleibt");
    let again = h.gate.submit(op).await;
    assert_eq!(again.detail.as_deref(), Some("neutralize_done"), "genau ein Versuch");
}

#[tokio::test]
async fn h9_uebernahme_eines_fremden_modus_2_per_bekanntem_write_ist_besitz() {
    // Christin 20.11.2026 (H-9 wörtlich): ein angetroffener Modus 2 wird übernommen und als eigener
    // weitergefahren – Eigentum per bekanntem Write. Das Tor kennt dafür keine Sperre „fremd“: der Write
    // ist ein gewöhnlicher Befehl, danach gehört der Punkt DVhub, und der Not-Halt nimmt ihn zurück.
    let h = sungrow();
    h.sink.set_readback("sungrow-master", "emsMode", ReadBack::Value(num(2.0))); // fremd angetroffen
    assert!(h.gate.owned("sungrow-master", "emsMode").await.is_none());
    let r = send(&h.gate, intent("sungrow-master", "emsMode", 2.0, "sungrow_takeover")).await;
    assert_eq!((r.outcome, r.delivery), (Outcome::Ok, Some(Delivery::Acked)), "bekannter Write");
    assert_eq!(h.gate.owned("sungrow-master", "emsMode").await.and_then(|o| o.confirmed), Some(num(2.0)));
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let x = rep.results.iter().find(|x| x.device == "sungrow-master" && x.point == "emsMode").expect("mode");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::Ok, None), "Not-Halt nimmt den übernommenen Modus zurück");
    assert_eq!(h.sink.writes().last().map(|w| (w.point.clone(), w.value.clone())), Some(("emsMode".to_string(), num(0.0))));
}
