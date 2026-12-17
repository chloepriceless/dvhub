//! Freier Schreibweg (WUNSCH-P08-1): Wallbox-Writes über HTTP, Spule (FC5), WebSocket, OCPP, EEBUS, die der Treiber
//! selbst kodiert und sendet. Node prüft dort nur Lese-Modus (`isReadOnlyMode`) und Not-Halt (`notHaltActive`) im
//! Adapter; Rust schickt sie durchs Tor (A12): dieselben Vorprüfungen wie der Roh-Register-Weg, das Tor ruft den
//! Sendeaufruf des Treibers erst danach und ordnet den Ausgang ein, mit Ereignis.

mod common;
use common::*;
use dvhub_gate::sinks::BoxFut;
use dvhub_gate::{Action, Delivery, NeutralPolicy, PointPolicy, Policies, RawCall, SinkAck, SinkError, TargetClass};
use dvhub_record::write::{Kind, Layer, Outcome, TargetKind, Trust, Wire};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn pol(neutral: NeutralPolicy) -> PointPolicy {
    PointPolicy {
        class: TargetClass::Wallbox,
        resource: "wallboxCurrent".into(),
        order: dvhub_gate::DEFAULT_ORDER,
        neutral,
        tolerance: 0.5,
        unit: Some("A".into()),
        target_kind: TargetKind::Http,
        write: None,
        floor: false,
    }
}

fn rig() -> Harness {
    let mut p = Policies::default();
    p.insert("wallbox", "currentA", pol(NeutralPolicy::Never));
    p.insert("wallbox", "heartbeat", pol(NeutralPolicy::Never));
    Harness::from_policies(|_| {}, p)
}

fn op(point: &str, v: f64, action: Action) -> dvhub_gate::GateOp {
    let mut o = intent("wallbox", point, v, "wallbox:goe");
    o.action = action;
    o.kind = if action == Action::Keepalive { Kind::Keepalive } else { Kind::Write };
    o.lease = None;
    o
}

/// Sendeaufruf, der mitzählt und `aus` liefert.
fn raw(n: &Arc<AtomicUsize>, aus: Result<SinkAck, SinkError>) -> RawCall {
    let n = n.clone();
    RawCall {
        kind: TargetKind::Http,
        wire: Wire { method: Some("GET".into()), url: Some("http://192.0.2.30/api/set?amp=16".into()), ..Wire::default() },
        send: Box::new(move || -> BoxFut<'static, Result<SinkAck, SinkError>> {
            Box::pin(async move {
                n.fetch_add(1, Ordering::SeqCst);
                aus
            })
        }),
    }
}

#[tokio::test]
async fn sendet_nach_den_vorpruefungen_mit_ereignis_und_zustellung() {
    let h = rig();
    let n = Arc::new(AtomicUsize::new(0));
    let r = h.gate.submit_raw(op("currentA", 16.0, Action::Command), raw(&n, Ok(SinkAck::acked())), None).await;
    assert_eq!((r.outcome, r.delivery), (Outcome::Ok, Some(Delivery::Acked)), "{r:?}");
    assert_eq!(n.load(Ordering::SeqCst), 1);
    assert!(h.sink.writes().is_empty(), "nicht über die Senke");
    let ev = h.events();
    let sem = ev.iter().find(|e| e.layer == Layer::Semantic).expect("Ereignis");
    assert_eq!((sem.trust, sem.target.kind), (Trust::Legacy, Some(TargetKind::Http)));
    let w = ev.iter().find(|e| e.layer == Layer::Wire).expect("Draht-Ereignis");
    assert_eq!(w.wire.as_ref().and_then(|w| w.url.as_deref()), Some("http://192.0.2.30/api/set?amp=16"));
    // Fehler des Treibers: Ausgang wie Senkenfehler.
    let r = h.gate.submit_raw(op("currentA", 10.0, Action::Command), raw(&n, Err(SinkError::Unknown("timeout".into()))), None).await;
    assert_eq!((r.outcome, r.delivery, r.error.as_deref()), (Outcome::Error, Some(Delivery::Unknown), Some("timeout")));
    let r = h.gate.submit_raw(op("currentA", 10.0, Action::Command), raw(&n, Err(SinkError::NotSent("ECONNREFUSED".into()))), None).await;
    assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(Delivery::NotSent)));
}

#[tokio::test]
async fn not_halt_lese_modus_und_unbekanntes_ziel_senden_nichts() {
    let n = Arc::new(AtomicUsize::new(0));
    // Not-Halt: Befehl und Lebenszeichen gesperrt (auch mit Zulassung samt Regel).
    let h = rig();
    h.gate.enter_halt("test", tick(1)).await;
    let r = h.gate.submit_raw(op("currentA", 16.0, Action::Command), raw(&n, Ok(SinkAck::acked())), None).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("not_halt")));
    let run = h.gate.admit_legacy_run("wallbox", Some("wallbox_release")).expect("run");
    let r = h.gate.submit_raw(op("heartbeat", 1.0, Action::Keepalive), raw(&n, Ok(SinkAck::acked())), Some(&run)).await;
    assert_eq!(r.outcome, Outcome::BlockedNothalt);
    // Lese-Modus.
    let h2 = rig();
    h2.gate.force_read_only();
    let r = h2.gate.submit_raw(op("currentA", 16.0, Action::Command), raw(&n, Ok(SinkAck::acked())), None).await;
    assert_eq!(r.outcome, Outcome::BlockedReadonly);
    // Punkt ohne Richtlinie.
    let r = h.gate.submit_raw(op("unbekannt", 1.0, Action::Command), raw(&n, Ok(SinkAck::acked())), None).await;
    assert_eq!(r.outcome, Outcome::BlockedNothalt, "Not-Halt vor Ziel");
    let h3 = rig();
    let r = h3.gate.submit_raw(op("unbekannt", 1.0, Action::Command), raw(&n, Ok(SinkAck::acked())), None).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("unknown_target")));
    assert_eq!(n.load(Ordering::SeqCst), 0, "kein Sendeaufruf");
}

#[tokio::test]
async fn lebenszeichen_ausserhalb_des_not_halts_geht_durch() {
    // openWB „Nur Ladepunkt“: ohne Lebenszeichen stoppt die Box nach 80 s selbst.
    let h = rig();
    let n = Arc::new(AtomicUsize::new(0));
    let mut c = raw(&n, Ok(SinkAck::no_ack()));
    c.kind = TargetKind::Mqtt;
    c.wire = Wire { topic: Some("openWB/set/isss/heartbeat".into()), ..Wire::default() };
    let r = h.gate.submit_raw(op("heartbeat", 1.0, Action::Keepalive), c, None).await;
    assert_eq!((r.outcome, r.delivery, r.detail.as_deref()), (Outcome::Ok, Some(Delivery::Unknown), Some("no_ack")), "{r:?}");
    assert_eq!(n.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn schatten_ruft_den_treiber_nicht() {
    let mut p = Policies::default();
    p.insert("wallbox", "currentA", pol(NeutralPolicy::Never));
    let h = Harness::from_policies(|s| s.mode = dvhub_record::write::Mode::Shadow, p);
    let n = Arc::new(AtomicUsize::new(0));
    let r = h.gate.submit_raw(op("currentA", 16.0, Action::Command), raw(&n, Ok(SinkAck::acked())), None).await;
    assert_eq!(r.outcome, Outcome::ShadowSuppressed);
    assert_eq!(n.load(Ordering::SeqCst), 0);
}
