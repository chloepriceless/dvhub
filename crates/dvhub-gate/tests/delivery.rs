//! Zustellung (VCL v6 §0.2, B.5, H-6) und ihre Folge für den Besitz (A.3) – Ports aus
//! `test/gate-delivery.test.js` und `test/gate-opid.test.js@8c0f34ea`; Wertemengen gegen das Golden
//! `testdata/gate/constants.json`.

mod common;
use common::*;
use dvhub_gate::opid::OpIds;
use dvhub_gate::owner::{MAX_UNCERTAIN, Register};
use dvhub_gate::{Delivery, ReadBack, SinkError, modbus_exception_delivery};
use dvhub_io::modbus::ModbusError;
use dvhub_record::write::{Loop, Outcome, Tick};
use serde_json::Value;

fn constants() -> Value {
    serde_json::from_str(include_str!("../../../testdata/gate/constants.json")).expect("golden")
}

#[test]
fn h6_tabelle_modbus_ausnahme_code_zu_zustellung_wie_node() {
    // Node: „H-6 Tabelle: Modbus-Ausnahme-Code → Zustellung“ und „nicht gelistete Ausnahme-Codes sind unknown“.
    let g = constants();
    for key in ["modbusExceptionDelivery", "modbusExceptionUnlisted"] {
        for (code, want) in g[key].as_object().expect("tabelle") {
            let c = u8::from_str_radix(code.trim_start_matches("0x"), 16).expect("code");
            assert_eq!(modbus_exception_delivery(c).as_str(), want.as_str().expect("text"), "{key} {code}");
            // Die echte Senken-Einordnung (ModbusError aus dvhub-io) nimmt denselben Weg.
            let e = dvhub_gate::modbus_sink::classify(&ModbusError::Exception(c));
            assert_eq!((e.delivery().as_str(), e.exception_code()), (want.as_str().expect("text"), Some(c)), "{code}");
        }
    }
    let names: Vec<_> = [Delivery::Acked, Delivery::Rejected, Delivery::NotSent, Delivery::Unknown].iter().map(|d| d.as_str()).collect();
    assert_eq!(serde_json::to_value(names).expect("json"), g["deliveries"]);
    assert_eq!(g["maxUncertain"], MAX_UNCERTAIN);
}

#[test]
fn modbus_ohne_ausnahme_nur_nachweislich_nie_gesendet_ist_not_sent() {
    // Node: „Modbus ohne Ausnahme: nur nachweislich nie gesendet ist notSent, alles nach dem Senden unknown“.
    let c = dvhub_gate::modbus_sink::classify;
    for e in [
        ModbusError::QueueFull,
        ModbusError::Fenced,
        ModbusError::ConnectTimeout,
        ModbusError::ReadOnly(6),
        ModbusError::BadWrite("empty values"),
    ] {
        assert_eq!(c(&e).delivery(), Delivery::NotSent, "{e}");
    }
    for e in
        [ModbusError::Timeout, ModbusError::Closed, ModbusError::InvalidWriteAck, ModbusError::PoolCleanup, ModbusError::InvalidResponse]
    {
        assert_eq!(c(&e).delivery(), Delivery::Unknown, "{e}");
    }
}

#[tokio::test]
async fn submit_meldet_die_zustellung_je_senkenausgang() {
    // G7 (R-11): jeder Senkenausgang landet als `delivery` im Ergebnis; gesperrt = nicht versucht.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    let cases: [(Option<SinkError>, Outcome, Delivery, Option<u8>); 6] = [
        (None, Outcome::Ok, Delivery::Acked, None),
        (Some(SinkError::NotSent("queue full".into())), Outcome::Error, Delivery::NotSent, None),
        (Some(SinkError::Rejected("abgelehnt".into())), Outcome::Error, Delivery::Rejected, None),
        (Some(SinkError::Unknown("modbus timeout".into())), Outcome::Error, Delivery::Unknown, None),
        (Some(SinkError::ModbusException(2)), Outcome::Error, Delivery::Rejected, Some(2)),
        (Some(SinkError::ModbusException(4)), Outcome::Error, Delivery::Unknown, Some(4)),
    ];
    for (n, (fail, outcome, delivery, code)) in cases.into_iter().enumerate() {
        if let Some(e) = fail {
            h.sink.fail_next(e);
        }
        let r = send(&h.gate, intent("heater", "powerW", 1000.0 + n as f64, "pv_surplus")).await;
        assert_eq!((r.outcome, r.delivery, r.exception_code), (outcome, Some(delivery), code), "Fall {n}");
        assert_eq!(r.possibly_effective(), delivery.possibly_effective(), "Fall {n}");
        assert_eq!(r.delivered(), delivery == Delivery::Acked, "Fall {n}");
    }
    h.gate.enter_halt("api", tick(1)).await;
    let r = send(&h.gate, intent("heater", "powerW", 5.0, "pv_surplus")).await;
    assert_eq!((r.outcome, r.delivery, r.detail.as_deref()), (Outcome::BlockedNothalt, None, Some("not_halt")));
    assert!(!r.possibly_effective());
}

#[tokio::test]
async fn g6_ausnahme_4_haelt_den_besitz_unsicher_unveraendert_greift_nicht() {
    // G6: vorher wurde jede Ausnahme `Rejected` → der Versuch fiel aus dem Besitz. Ausnahme 4 ist aber
    // „Wirkung unbestimmt“: der Wert kann am Gerät stehen.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    assert_eq!(send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await.delivery, Some(Delivery::Acked));
    h.sink.fail_next(SinkError::ModbusException(4));
    assert_eq!(send(&h.gate, intent("heater", "powerW", 0.0, "pv_surplus")).await.delivery, Some(Delivery::Unknown));
    let o = h.gate.owned("heater", "powerW").await.expect("Besitz");
    assert_eq!((o.confirmed, o.uncertain), (Some(num(3000.0)), vec![num(0.0)]));
    // Mit unsicherem Kandidaten ist nichts „unverändert“ – auch nicht der bestätigte Wert.
    assert_eq!(send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await.outcome, Outcome::Ok);
    assert_eq!(send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await.outcome, Outcome::SkippedUnchanged);
    // Ausnahme 2 (rejected): nachgewiesene Nichtwirkung – der Besitz bleibt, wie er war.
    h.sink.fail_next(SinkError::ModbusException(2));
    send(&h.gate, intent("heater", "powerW", 500.0, "pv_surplus")).await;
    let o = h.gate.owned("heater", "powerW").await.expect("Besitz");
    assert_eq!((o.confirmed, o.uncertain), (Some(num(3000.0)), vec![]));
}

#[tokio::test]
async fn besitz_acked_bestaetigt_unknown_unsicher_rejected_not_sent_aendern_nichts() {
    // Node: „Besitz: acked bestätigt, unknown bleibt unsicher, rejected/notSent ändert nichts“.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    let own = || async { h.gate.owned("heater", "powerW").await.map(|o| (o.confirmed, o.uncertain)) };
    send(&h.gate, intent("heater", "powerW", 170.0, "t")).await;
    assert_eq!(own().await, Some((Some(num(170.0)), vec![])));
    h.sink.fail_next(SinkError::ModbusException(2));
    send(&h.gate, intent("heater", "powerW", 187.0, "t")).await;
    assert_eq!(own().await, Some((Some(num(170.0)), vec![])), "rejected");
    h.sink.fail_next(SinkError::NotSent("modbus queue full".into()));
    send(&h.gate, intent("heater", "powerW", 187.0, "t")).await;
    assert_eq!(own().await, Some((Some(num(170.0)), vec![])), "notSent");
    h.sink.fail_next(SinkError::ModbusException(4));
    send(&h.gate, intent("heater", "powerW", 204.0, "t")).await;
    assert_eq!(own().await, Some((Some(num(170.0)), vec![num(204.0)])), "unknown");
    assert_eq!(send(&h.gate, intent("heater", "powerW", 170.0, "t")).await.outcome, Outcome::Ok);
    assert_eq!(own().await, Some((Some(num(170.0)), vec![])));
    assert_eq!(send(&h.gate, intent("heater", "powerW", 170.0, "t")).await.outcome, Outcome::SkippedUnchanged);
}

#[test]
fn g12_writes_ohne_quittung_wachsen_nicht_ohne_ende() {
    // Node: „Besitzregister: Writes ohne Quittung (MQTT QoS 0) wachsen nicht ohne Ende (Codex 710d8f36 P2)“.
    let mut reg = Register::default();
    let unknown = |reg: &mut Register, v: f64| reg.note("d", "p", num(v), Delivery::Unknown, "s", 0, None);
    for _ in 0..10_000 {
        unknown(&mut reg, 1500.0);
    }
    let o = reg.get("d", "p").expect("besitz");
    assert_eq!((o.uncertain.clone(), o.truncated), (vec![num(1500.0)], false), "gleicher Wert einmal");
    for i in 0..1000 {
        unknown(&mut reg, f64::from(i));
    }
    let o = reg.get("d", "p").expect("besitz");
    assert_eq!(o.uncertain.len(), MAX_UNCERTAIN);
    assert!(o.truncated, "gekürzt ist ausdrücklich vermerkt");
    assert_eq!(o.uncertain[MAX_UNCERTAIN - 2..], [num(998.0), num(999.0)], "die jüngsten bleiben");
    assert_eq!(o.settled(), None, "gekürzt: nie „unverändert“");
    reg.note("d", "p", num(42.0), Delivery::Acked, "s", 0, None);
    let o = reg.get("d", "p").expect("besitz");
    assert_eq!((o.confirmed.clone(), o.uncertain.clone(), o.truncated), (Some(num(42.0)), vec![], false));
    // Ein abgelehnter Versuch mit einem Wert, der schon unsicher war, nimmt nur sich selbst heraus.
    let mut reg = Register::default();
    unknown(&mut reg, 204.0);
    reg.note("d", "p", num(204.0), Delivery::Rejected, "s", 0, None);
    assert_eq!(reg.get("d", "p").map(|o| o.uncertain.clone()), Some(vec![num(204.0)]), "der frühere unsichere 204 bleibt");
    reg.note("d", "p", num(1.0), Delivery::NotSent, "s", 0, None);
    assert_eq!(reg.get("d", "p").map(|o| o.uncertain.clone()), Some(vec![num(204.0)]));
    let mut reg = Register::default();
    reg.note("d", "p", num(1.0), Delivery::Rejected, "s", 0, None);
    assert!(reg.get("d", "p").is_none(), "nachweislich nicht angekommen und nichts bestätigt → kein Besitz");
}

#[tokio::test]
async fn op_id_grundform_und_wiederholung() {
    // Node: „opId: deterministische Grundform loop-seq-device-point-step“ und „Wiederholung derselben Operation
    // ist ein neuer Versuch mit neuer opId – auch gesperrte Versuche zählen“.
    let h = Harness::new();
    let mut i = intent("heater", "powerW", 1000.0, "t");
    i.tick = Tick { loop_: Loop::Eval, seq: 123 };
    i.step = 2;
    assert_eq!(send(&h.gate, i.clone()).await.op_id, "eval-123-heater-powerW-2");
    assert_eq!(send(&h.gate, i.clone()).await.op_id, "eval-123-heater-powerW-2~2", "unverändert, trotzdem eigener Versuch");
    h.gate.enter_halt("api", tick(1)).await;
    let r = send(&h.gate, i).await;
    assert_eq!((r.outcome, r.op_id.as_str()), (Outcome::BlockedNothalt, "eval-123-heater-powerW-2~3"));
}

#[test]
fn op_id_folge_und_fuehrungsgeraet_derselbe_punkt_zweimal_alle_verschieden() {
    // Node: „opId: derselbe Punkt zweimal im Takt (I.2 b), Folge- und Führungsgerät im selben Schritt (I.2 c)“.
    let mut ids = OpIds::default();
    let v = [
        ids.next("event", 9, "sungrow-master", "emsCmd", 0),
        ids.next("event", 9, "sungrow-master", "emsPower", 1),
        ids.next("event", 9, "sungrow-master", "emsCmd", 2),
        ids.next("event", 9, "sungrow-slave", "emsCmd", 0),
    ];
    let set: std::collections::BTreeSet<_> = v.iter().collect();
    assert_eq!(set.len(), v.len(), "{v:?}");
}

#[test]
fn op_id_auch_nach_dem_vergessen_alter_takte_nie_doppelt() {
    // Node: „opId: auch nach dem Vergessen alter Takte nie doppelt (Codex 7a183a18)“ – mit opIdTicks = 2.
    let mut ids = OpIds::new(2);
    let mut v: Vec<String> = [1, 2, 3, 4].iter().map(|s| ids.next("eval", *s, "d", "emsCmd", 0)).collect();
    v.push(ids.next("eval", 1, "d", "emsCmd", 0));
    v.push(ids.next("eval", 1, "d", "emsCmd", 0));
    v.push(ids.next("eval", 2, "d", "emsCmd", 0));
    let set: std::collections::BTreeSet<_> = v.iter().collect();
    assert_eq!(set.len(), v.len(), "{v:?}");
    assert_eq!(v[0], "eval-1-d-emsCmd-0");
    assert!(v[4].starts_with("eval-1-d-emsCmd-0~u"), "{}", v[4]);
    assert_eq!(ids.next("poll", 1, "d", "emsCmd", 0), "poll-1-d-emsCmd-0", "anderer Takt-Name, eigenes Gedächtnis");
    assert!(ids.invalid().starts_with("invalid-") && ids.invalid() == "invalid-2");
}

#[test]
fn op_id_2000_gemischte_versuche_keine_kollision() {
    let mut ids = OpIds::default();
    let points = ["emsCmd", "emsMode", "emsPower", "heartbeat"];
    let v: Vec<String> = (0..2000u64)
        .map(|i| ids.next(if i % 2 == 1 { "eval" } else { "poll" }, i % 37, "d", points[(i % 4) as usize], (i % 3) as u32))
        .collect();
    let set: std::collections::BTreeSet<_> = v.iter().collect();
    assert_eq!(set.len(), v.len());
}
