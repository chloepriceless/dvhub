//! A23 b (Christin 23.11.2026, Node c018a489 `test/monotone-uhr-gate.test.js` @84694cce): Das Tor misst die Frist
//! einer Operation (`validUntilMs`) monoton. `validUntilMs` bleibt laut Vertrag ein Wanduhr-Zeitpunkt; das Tor rechnet
//! ihn beim Einreichen einmal in eine Restzeit um und misst diese mit der monotonen Uhr – auch während die Operation
//! wartet. `opId`, Ereignisse (`ts_ms` = Wanduhr) und Prüfreihenfolge bleiben unverändert.

mod common;
use common::*;
use dvhub_record::write::Outcome;
use dvhub_types::Clock;

/// Wie `clockedRig`: der erste Write hängt, der zweite wartet hinter ihm (Node: Warteschlange des Geräts; Rust: die
/// Sperre des Tors).
async fn zwei_ops(
    h: &Harness,
    frist_ms: i64,
) -> (tokio::task::JoinHandle<dvhub_gate::SubmitResult>, tokio::task::JoinHandle<dvhub_gate::SubmitResult>) {
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let a = tokio::spawn(async move { send(&g, intent("inverter", "maxDischargeW", 1700.0, "test")).await });
    h.sink.wait_pending(1).await;
    let g = h.gate.clone();
    let mut op = intent("inverter", "maxDischargeW", 1870.0, "test");
    op.valid_until_ms = Some(h.clock.now_ms() + frist_ms);
    let b = tokio::spawn(async move { send(&g, op).await });
    // b ist eingereicht (Zulassung = Frist umgerechnet) und wartet auf die Sperre.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    (a, b)
}

#[tokio::test]
async fn ruecksprung_der_wanduhr_waehrend_des_wartens_abgelaufene_frist_sperrt_trotzdem() {
    let h = Harness::new();
    let (a, b) = zwei_ops(&h, 5000).await;
    // 10 s Laufzeit vergehen, die Wanduhr springt 1 h zurück.
    h.clock.advance_mono(10_000);
    h.clock.set(h.clock.now_ms() - 3_600_000);
    h.sink.hold_writes(false);
    assert_eq!(a.await.expect("join").outcome, Outcome::Ok);
    let rb = b.await.expect("join");
    assert_eq!((rb.outcome, rb.detail.as_deref(), rb.blocked_by), (Outcome::BlockedGate, Some("expired"), Some("deadline")), "{rb:?}");
}

#[tokio::test]
async fn sprung_vorwaerts_waehrend_des_wartens_frist_laeuft_nicht_vorzeitig_ab_restzeit_monoton() {
    let h = Harness::new();
    let (a, b) = zwei_ops(&h, 5000).await;
    h.clock.set(h.clock.now_ms() + 3_600_000);
    h.clock.advance_mono(1000);
    h.sink.hold_writes(false);
    assert_eq!(a.await.expect("join").outcome, Outcome::Ok);
    let rb = b.await.expect("join");
    assert_eq!(rb.outcome, Outcome::Ok, "{rb:?}");
    let w = h.sink.writes().into_iter().find(|w| w.op_id == rb.op_id).expect("Write von b");
    assert_eq!(w.remaining_ms, Some(4000), "Restzeit monoton gemessen");
    // Ereignis-Zeit bleibt Wanduhr.
    let ev = h.events().into_iter().find(|e| e.op_id == rb.op_id).expect("Ereignis");
    assert_eq!(ev.ts_ms, h.clock.now_ms());
}

#[tokio::test]
async fn frist_schon_beim_einreichen_abgelaufen_sperrt_wie_bisher() {
    let h = Harness::new();
    let mut op = intent("inverter", "maxDischargeW", 1700.0, "test");
    op.valid_until_ms = Some(h.clock.now_ms() - 1);
    let r = send(&h.gate, op).await;
    assert_eq!(r.detail.as_deref(), Some("expired"));
    let ok = send(&h.gate, intent("inverter", "maxDischargeW", 1870.0, "test")).await;
    assert_eq!(ok.outcome, Outcome::Ok);
}

#[tokio::test]
async fn abholurteil_ohne_geraetenamen_wird_abgelehnt() {
    // Node `pickupVerdict('')` wirft `TypeError('device')` (Kreuztest gate-pickup @84694cce).
    let h = Harness::new();
    assert!(h.gate.pickup_verdict("").is_err());
    assert!(h.gate.pickup_verdict("inverter").is_ok_and(|v| v.is_open()));
}
