//! Roh-Register-Weg (P03-Nachzug, Node `services/gate/legacy.js` + `admitLegacyRun` @84694cce). Das Verhalten gegen
//! Node belegt der Kreuztest (`dvhub-vectors/tests/gate_kreuztest.rs`, 106 Sitzungen mit Legacy-Pfaden); hier das, was
//! die Node-Vektoren nicht zeigen: Rust-eigene Abweichungen (P03-12 kein Besitz, P03-13 vergessene Zulassung),
//! Verbindung aus der Richtlinie, Form, Verteiler.

mod common;
use common::*;
use dvhub_gate::sinks::SinkRouter;
use dvhub_gate::{
    Action, Gate, LEGACY_RUNS_KEPT, LegacyCall, LegacyFn, LegacyRun, Policies, PolicyError, SUNGROW_MASTER, SUNGROW_SLAVE, Sink,
    legacy_read_only_message, sungrow_policies,
};
use dvhub_record::write::{Kind, Layer, Outcome, Trust};
use std::sync::Arc;

fn rig() -> Harness {
    Harness::from_policies(|_| {}, sungrow_policies())
}

fn call(address: u16, value: u16) -> LegacyCall {
    LegacyCall {
        sink: SUNGROW_MASTER.into(),
        func: LegacyFn::WriteSingle,
        host: Some("192.0.2.50".into()),
        port: Some(502),
        unit_id: Some(1),
        address: address.into(),
        words: vec![value],
        timeout_ms: Some(1000),
    }
}

fn op(point: &str, v: f64, action: Action) -> dvhub_gate::GateOp {
    let mut o = intent(SUNGROW_MASTER, point, v, "sungrow-ems");
    o.action = action;
    o.kind = match action {
        Action::HaltNeutralize | Action::ManualForceRelease => Kind::Neutralize,
        Action::Keepalive => Kind::Keepalive,
        _ => Kind::Write,
    };
    o
}

#[tokio::test]
async fn aufruf_geht_unveraendert_an_die_senke_mit_vertrauensklasse_legacy() {
    let h = rig();
    let r = h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), call(13050, 170), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    assert_eq!(r.node_json_trust(true)["trust"], "legacy");
    let w = h.sink.writes();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].device, SUNGROW_MASTER, "Verteiler-Schlüssel = genannte Senke");
    let wire = &w[0].wire;
    assert_eq!(
        (wire.host.as_deref(), wire.port, wire.unit_id, wire.fc, wire.address, wire.values.clone()),
        (Some("192.0.2.50"), Some(502), Some(1), Some(6), Some(13050), Some(vec![170]))
    );
    assert_eq!(w[0].timeout_ms, Some(1000));
    let ev = h.events();
    assert!(ev.iter().all(|e| e.trust == Trust::Legacy), "{ev:?}");
    assert_eq!(ev.iter().filter(|e| e.layer == Layer::Wire).count(), 1, "Draht-Ebene wie bei Vertragsoperationen");
}

#[tokio::test]
async fn p03_12_kein_besitz_und_kein_durchgang_des_tors() {
    // Node trägt Legacy-Writes ins Besitz-Register ein, hat aber keinen eigenen Not-Halt-Durchgang. Das Rust-Tor hat
    // einen – träte es Legacy-Writes ein, schriebe es im Not-Halt zusätzlich 0xCC/0, obwohl der Pfad selbst zurücknimmt.
    let h = rig();
    for (p, a, v) in [("emsPower", 13051u16, 3000.0), ("emsCmd", 13050, 187.0), ("emsMode", 13049, 2.0)] {
        let r = h.gate.submit_legacy(op(p, v, Action::Command), call(a, v as u16), None).await;
        assert_eq!(r.outcome, Outcome::Ok);
        assert!(h.gate.owned(SUNGROW_MASTER, p).await.is_none(), "{p}: kein Besitz");
    }
    let n = h.sink.writes().len();
    let rep = h.gate.enter_halt("test", tick(9)).await;
    assert_eq!(h.sink.writes().len(), n, "Durchgang schreibt nichts: {rep:?}");
    assert!(rep.results.iter().all(|r| r.outcome == Outcome::SkippedNotOwned), "{rep:?}");
}

#[tokio::test]
async fn im_not_halt_nur_mit_zulassung_und_regel_und_nie_ein_befehl() {
    let h = rig();
    h.gate.enter_halt("test", tick(1)).await;
    // Ohne Zulassung: gesperrt.
    let r = h.gate.submit_legacy(op("emsPower", 0.0, Action::ProtectiveLimit), call(13051, 0), None).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("not_halt")));
    // Zulassung im Not-Halt mit Regel: Schutz-Begrenzung durch, Befehl und Lebenszeichen nicht.
    let run = h.gate.admit_legacy_run(SUNGROW_MASTER, Some("battery_actuator_release")).expect("run");
    assert!(run.halted && run.serial > 0);
    let r = h.gate.submit_legacy(op("emsPower", 0.0, Action::ProtectiveLimit), call(13051, 0), Some(&run)).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    for a in [Action::Command, Action::Keepalive] {
        let r = h.gate.submit_legacy(op("emsPower", 0.0, a), call(13051, 0), Some(&run)).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("not_halt")), "{a:?}");
    }
    // H-8: der Herzschlag (`never`) wird auch im zugelassenen Lauf nie als Rücknahme geschrieben.
    let r = h.gate.submit_legacy(op("heartbeat", 30.0, Action::HaltNeutralize), call(13079, 30), Some(&run)).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::SkippedNotOwned, Some("never_neutralized")));
    // WUNSCH-P02-3 L4/L5: Rücknahme im zugelassenen Lauf auf einen vom Pfad gehaltenen Wert (kein Literal) geht durch,
    // auch wenn das Tor beim Eintritt schon zurückgenommen hat – Node lässt den Pfad entscheiden.
    for v in [3000.0, 0.0] {
        let r = h.gate.submit_legacy(op("emsPower", v, Action::HaltNeutralize), call(13051, v as u16), Some(&run)).await;
        assert_eq!(r.outcome, Outcome::Ok, "{v}: {r:?}");
    }
    // Zulassung im Not-Halt ohne Regel: wie ohne Zulassung.
    let ohne = h.gate.admit_legacy_run(SUNGROW_MASTER, Some("")).expect("run");
    assert_eq!(ohne.in_halt, None);
    let r = h.gate.submit_legacy(op("emsPower", 0.0, Action::ProtectiveLimit), call(13051, 0), Some(&ohne)).await;
    assert_eq!(r.outcome, Outcome::BlockedNothalt);
    // Rücknahme als Literal (0xCC) geht ohne Zulassung (Not-Halt-Durchgang des Pfads), ein Sollwert nicht.
    let r = h.gate.submit_legacy(op("emsCmd", 204.0, Action::HaltNeutralize), call(13050, 204), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let r = h.gate.submit_legacy(op("emsCmd", 170.0, Action::HaltNeutralize), call(13050, 170), None).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("neutralize_not_neutral")));
}

#[tokio::test]
async fn ruecknahme_auch_ausserhalb_des_not_halts() {
    // Node: `if (!halted && !op.legacy) → neutralize_outside_halt` – der Legacy-Pfad entscheidet selbst.
    let h = rig();
    let r = h.gate.submit_legacy(op("emsMode", 0.0, Action::HaltNeutralize), call(13049, 0), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let r = h.gate.submit(op("emsMode", 0.0, Action::HaltNeutralize)).await;
    assert_eq!(r.detail.as_deref(), Some("neutralize_outside_halt"), "Vertrag bleibt gesperrt");
}

#[tokio::test]
async fn lauf_ausserhalb_des_not_halts_schreibt_zu_ende() {
    let h = rig();
    let run = h.gate.admit_legacy_run(SUNGROW_MASTER, None).expect("run");
    h.gate.enter_halt("test", tick(1)).await;
    let r = h.gate.submit_legacy(op("emsPower", 500.0, Action::Command), call(13051, 500), Some(&run)).await;
    assert_eq!(r.outcome, Outcome::Ok, "vor dem Not-Halt begonnen: {r:?}");
    let r = h.gate.submit_legacy(op("emsPower", 500.0, Action::Command), call(13051, 500), None).await;
    assert_eq!(r.outcome, Outcome::BlockedNothalt);
}

#[tokio::test]
async fn zulassung_gilt_nur_vom_tor_und_fuer_ihr_geraet() {
    let h = rig();
    let echt = h.gate.admit_legacy_run(SUNGROW_MASTER, None).expect("run");
    let fremd = h.gate.admit_legacy_run(SUNGROW_SLAVE, None).expect("run");
    h.gate.enter_halt("test", tick(1)).await;
    let nachgebaut = LegacyRun { serial: echt.serial + 1000, ..echt.clone() };
    let verfaelscht = LegacyRun { halted: true, in_halt: Some("x".into()), ..echt.clone() };
    for (name, r) in [("nachgebaut", nachgebaut), ("anderes Gerät", fremd), ("verfälscht", verfaelscht)] {
        let o = h.gate.submit_legacy(op("emsPower", 500.0, Action::Command), call(13051, 500), Some(&r)).await;
        assert_eq!(o.outcome, Outcome::BlockedNothalt, "{name}");
    }
    let o = h.gate.submit_legacy(op("emsPower", 500.0, Action::Command), call(13051, 500), Some(&echt)).await;
    assert_eq!(o.outcome, Outcome::Ok);
    assert_eq!(h.gate.admit_legacy_run("", None), Err(PolicyError::EmptyDevice));
}

#[tokio::test]
async fn p03_13_vergessene_zulassung_wird_strenger() {
    let h = rig();
    let erste = h.gate.admit_legacy_run(SUNGROW_MASTER, None).expect("run");
    for _ in 0..LEGACY_RUNS_KEPT {
        h.gate.admit_legacy_run(SUNGROW_MASTER, None).expect("run");
    }
    h.gate.enter_halt("test", tick(1)).await;
    let o = h.gate.submit_legacy(op("emsPower", 500.0, Action::Command), call(13051, 500), Some(&erste)).await;
    assert_eq!(o.outcome, Outcome::BlockedNothalt, "vergessen → Regel ohne Zulassung");
}

#[tokio::test]
async fn verbindung_aus_der_richtlinie_wenn_der_aufruf_keine_nennt() {
    let mut p: Policies = sungrow_policies();
    let mut pol = p.get(SUNGROW_MASTER, "emsCmd").cloned().expect("pol");
    let conf: dvhub_config::profile::WriteConf =
        serde_json::from_value(serde_json::json!({ "host": "192.0.2.77", "port": 1502, "unitId": 3, "timeoutMs": 800, "address": 13050 }))
            .expect("conf");
    pol.write = Some(conf);
    p.insert(SUNGROW_MASTER, "emsCmd", pol);
    let h = Harness::from_policies(|_| {}, p);
    let c = LegacyCall { host: None, port: None, unit_id: None, timeout_ms: None, ..call(13050, 170) };
    assert_eq!(h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), c, None).await.outcome, Outcome::Ok);
    let w = h.sink.writes().pop().expect("write");
    assert_eq!((w.wire.host.as_deref(), w.wire.port, w.wire.unit_id, w.timeout_ms), (Some("192.0.2.77"), Some(1502), Some(3), Some(800)));
    // Der Aufruf gewinnt.
    assert_eq!(h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), call(13050, 170), None).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.writes().pop().expect("write").wire.host.as_deref(), Some("192.0.2.50"));
}

#[tokio::test]
async fn form_senke_unveraendert_lese_modus() {
    let h = rig();
    // Leere Senke: ungültige Form `legacy` (Node `validateOp`), kein Ereignis, nichts gesendet.
    let r = h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), LegacyCall { sink: String::new(), ..call(13050, 170) }, None).await;
    assert_eq!(
        (r.outcome, r.detail.as_deref(), r.reason.as_deref(), r.blocked_by),
        (Outcome::BlockedGate, Some("invalid_op"), Some("legacy"), Some("shape"))
    );
    assert!(h.events().is_empty() && h.sink.writes().is_empty());
    // Senke bietet die Funktion nicht an: no_sink (dispatch).
    h.sink.legacy_off(true);
    let r = h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), call(13050, 170), None).await;
    assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (Outcome::BlockedGate, Some("no_sink"), Some("dispatch")));
    h.sink.legacy_off(false);
    // Unverändert (Vorprüfung 8) gilt nicht: zweimal derselbe Wert geht zweimal raus.
    for _ in 0..2 {
        assert_eq!(h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), call(13050, 170), None).await.outcome, Outcome::Ok);
    }
    assert_eq!(h.sink.writes().len(), 2);
    // Lese-Modus: wie der Transport.
    h.gate.force_read_only();
    let r = h.gate.submit_legacy(op("emsCmd", 170.0, Action::Command), call(13050, 170), None).await;
    assert_eq!(r.outcome, Outcome::BlockedReadonly);
    assert_eq!(legacy_read_only_message(LegacyFn::WriteRegisters), "Schreibzugriff im Lese-Modus abgelehnt (Modbus fc=16)");
    assert_eq!(call(13050, 1).read_only_what(), "Modbus fc=6 an 192.0.2.50:502");
}

#[tokio::test]
async fn verteiler_bietet_legacy_nur_mit_route() {
    let router = SinkRouter::new();
    let fake = FakeSink::default();
    router.attach(SUNGROW_MASTER, Arc::new(fake.clone())).expect("attach");
    assert!(router.legacy_offered(SUNGROW_MASTER, LegacyFn::WriteSingle));
    assert!(!router.legacy_offered(SUNGROW_SLAVE, LegacyFn::WriteSingle), "keine Route");
    fake.legacy_off(true);
    assert!(!router.legacy_offered(SUNGROW_MASTER, LegacyFn::WriteRegisters), "Route ohne Legacy");
    // Am Tor: Route fehlt → no_sink.
    let out = Arc::new(Collect::default());
    let g = Gate::new(
        SinkRouter::new(),
        dvhub_types::FakeClock::new(1),
        out,
        dvhub_gate::Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: all_classes(),
            state_path: None,
            config_rev: None,
            license_pro: true,
        },
        sungrow_policies(),
    );
    g.set_release(SUNGROW_MASTER, dvhub_gate::ReleaseState::Open);
    let r = g.submit_legacy(op("emsCmd", 170.0, Action::Command), call(13050, 170), None).await;
    assert_eq!(r.detail.as_deref(), Some("no_sink"));
}

/// WUNSCH-P02-4 Nr. 1: Node lässt jede ganze Adresse durch (`assertWireAddress`); über 16 Bit scheitert erst der
/// Transport (`Buffer.writeUInt16BE` → RangeError), nach dem Tor, mit Ereignis am Tor (`unknown`, Replay
/// `ct/p1_victron_modbus_errors`). Auf den Draht geht nichts.
#[tokio::test]
async fn adresse_ausserhalb_16_bit_scheitert_wie_node_im_transport() {
    let h = rig();
    for (addr, text) in [
        (70_000i64, "Received 70000"),
        (-1, "Received -1"),
        (65_536, "Received 65536"),
        (5_000_000_000, "Received 5_000_000_000"),
        (-4_294_967_297, "Received -4_294_967_297"),
    ] {
        let mut c = call(0, 250);
        c.address = addr;
        let r = h.gate.submit_legacy(op("emsPower", 250.0, Action::Command), c, None).await;
        assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(dvhub_gate::Delivery::Unknown)), "{addr}: {r:?}");
        let want = format!("The value of \"value\" is out of range. It must be >= 0 and <= 65535. {text}");
        assert_eq!(r.error.as_deref(), Some(want.as_str()), "{addr}");
    }
    assert!(h.sink.writes().is_empty(), "nichts auf dem Draht");
    let ev = h.events();
    assert_eq!(ev.iter().filter(|e| e.layer == Layer::Semantic && e.outcome == Outcome::Error).count(), 5, "{ev:?}");
    assert_eq!(ev.iter().filter(|e| e.layer == Layer::Wire).count(), 0, "kein Draht-Ereignis");
    // Grenzwert 65535 geht durch.
    let mut c = call(0, 1);
    c.address = 65_535;
    let r = h.gate.submit_legacy(op("emsPower", 1.0, Action::Command), c, None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    assert_eq!(h.sink.writes()[0].wire.address, Some(65_535));
}

#[test]
fn mqtt_funktion_heisst_wie_node() {
    assert_eq!(LegacyFn::from_node_name("mqttWrite"), Some(LegacyFn::MqttWrite));
    assert_eq!(LegacyFn::MqttWrite.node_name(), "mqttWrite");
    assert_eq!(LegacyFn::MqttWrite.fc(), None);
    assert_eq!(LegacyFn::WriteSingle.fc(), Some(6));
    assert_eq!(
        dvhub_gate::legacy_read_only_message_for(LegacyFn::MqttWrite, "gridSetpointW"),
        "Schreibzugriff im Lese-Modus abgelehnt (MQTT gridSetpointW)"
    );
    assert_eq!(dvhub_gate::legacy_read_only_message_for(LegacyFn::WriteRegisters, "x"), legacy_read_only_message(LegacyFn::WriteRegisters));
}
