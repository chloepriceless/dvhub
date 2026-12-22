//! Codex-Review zu d865663 (T4) als Tests – gegen 6d21b42 rot.

mod common;
use common::*;
use dvhub_gate::{Action, GateOp, ReadBack, ReleaseState};
use dvhub_record::write::{Kind, Layer, Outcome};
use dvhub_types::Clock;

/// Heizstab und Wallbox im Besitz; ein Durchgang wird abgebrochen, während der Heizstab-Write unterwegs ist –
/// die Wallbox hat danach noch keinen Versuch gehabt.
async fn halbfertiger_durchgang() -> Harness {
    let h = Harness::new();
    for (d, p, v) in [("heater", "powerW", 1500.0), ("wallbox", "currentA", 16.0)] {
        h.sink.set_readback(d, p, ReadBack::Value(num(v)));
        assert_eq!(send(&h.gate, intent(d, p, v, "eos")).await.outcome, Outcome::Ok);
    }
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(2)).await });
    h.sink.wait_pending(1).await;
    halt.abort();
    let _ = halt.await;
    h.sink.hold_writes(false);
    h
}

fn neutralize(v: f64) -> GateOp {
    GateOp { action: Action::HaltNeutralize, kind: Kind::Neutralize, ..intent("wallbox", "currentA", v, "emergency_stop") }
}

#[tokio::test]
async fn p1_freigabe_hin_und_zurueck_waehrend_der_ruecklesung_verfaellt() {
    let h = halbfertiger_durchgang().await;
    h.sink.hold_readbacks(true);
    let g = h.gate.clone();
    let ext = tokio::spawn(async move { g.submit(neutralize(0.0)).await });
    h.sink.wait_readback().await;
    h.gate.set_release("wallbox", ReleaseState::NotIdentified);
    h.gate.set_release("wallbox", ReleaseState::Open); // gleicher Zustand, aber neue Epoche
    let n = h.sink.attempts();
    h.sink.hold_readbacks(false);
    let r = ext.await.expect("join");
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("epoch_stale")), "{r:?}");
    assert_eq!(h.sink.attempts(), n);
}

#[tokio::test]
async fn p2_frist_eines_durchgangs_von_aussen_gilt_bis_zum_draht() {
    let h = halbfertiger_durchgang().await;
    h.sink.hold_readbacks(true);
    let mut op = neutralize(0.0);
    op.valid_until_ms = Some(h.clock.now_ms() + 50);
    let g = h.gate.clone();
    let ext = tokio::spawn(async move { g.submit(op).await });
    h.sink.wait_readback().await;
    h.clock.advance(100);
    h.sink.hold_readbacks(false);
    let r = ext.await.expect("join");
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("expired")), "{r:?}");
    // Mit Restfrist: sie reist zur Senke.
    let h = halbfertiger_durchgang().await;
    let mut op = neutralize(0.0);
    op.valid_until_ms = Some(h.clock.now_ms() + 4000);
    assert_eq!(h.gate.submit(op).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.writes().last().and_then(|w| w.remaining_ms), Some(4000));
}

#[tokio::test]
async fn p2_semantisches_ereignis_ueberlebt_einen_abbruch_waehrend_der_bestaetigung() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(1500.0)));
    send(&h.gate, intent("heater", "powerW", 1500.0, "pv")).await;
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(1)).await });
    h.sink.wait_pending(1).await; // Rücknahme-Write unterwegs
    h.sink.hold_readbacks(true);
    h.sink.hold_writes(false);
    h.sink.wait_readback().await; // Bestätigungs-Rücklesung läuft
    halt.abort();
    let _ = halt.await;
    h.sink.hold_readbacks(false);
    let ev: Vec<_> = h.events().into_iter().filter(|e| e.point == "powerW" && e.kind == Kind::Neutralize).collect();
    let sem = ev.iter().find(|e| e.layer == Layer::Semantic).expect("semantisches Ereignis des Rücknahme-Writes");
    assert_eq!((sem.outcome, sem.detail.as_deref()), (Outcome::Ok, Some("release_unobserved")));
    assert!(ev.iter().any(|e| e.layer == Layer::Wire));
}
