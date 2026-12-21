//! Codex-Review zu 5a01c0b (T3) als Tests – gegen 5a01c0b/d865663 rot.

mod common;
use common::*;
use dvhub_gate::{Action, Delivery, GateOp, ReadBack, ReleaseState, TargetClass};
use dvhub_record::write::{Kind, Mode, Outcome};
use dvhub_types::Clock;

#[tokio::test]
async fn p1_freigabewechsel_verwirft_auch_writes_in_der_transport_warteschlange() {
    let h = Harness::new();
    h.sink.queue_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("heater", "powerW", 2000.0, "pv")).await });
    h.sink.wait_queued(1).await; // hat das Tor passiert, wartet im Transport
    h.gate.set_release("heater", ReleaseState::IdentityMismatch);
    h.sink.queue_writes(false);
    let r = w.await.expect("join");
    assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(Delivery::NotSent)), "{r:?}");
    assert!(h.sink.writes().is_empty(), "nichts auf dem Draht");
    // Ebenso eine neu vergebene Lease-Epoche.
    let h = Harness::new();
    h.sink.queue_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("heater", "powerW", 2000.0, "pv")).await });
    h.sink.wait_queued(1).await;
    h.gate.advance_lease_epoch("heater", "heaterPower");
    h.sink.queue_writes(false);
    assert_eq!(w.await.expect("join").delivery, Some(Delivery::NotSent));
}

#[tokio::test]
async fn p1_neue_richtlinie_und_besitzabgabe_sind_fuer_den_durchgang_eins() {
    // Ein Write läuft; ein Not-Halt wartet auf die Sperre; dann kommt eine neue Config mit anderem Host für den
    // Heizstab. Der Durchgang darf den Besitz am alten Gerät nicht mit dem neuen Ziel verbinden.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    assert_eq!(send(&h.gate, intent("heater", "powerW", 3000.0, "pv")).await.outcome, Outcome::Ok);
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("inverter", "dvFeedInLimitW", 3000.0, "dv")).await });
    h.sink.wait_pending(1).await;
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(1)).await });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let mut next = victron_policies();
    let mut p = next.get("heater", "powerW").cloned().expect("pol");
    p.target_kind = dvhub_record::write::TargetKind::Http; // anderes Gerät
    next.insert("heater", "powerW", p);
    let g = h.gate.clone();
    let set = tokio::spawn(async move { g.set_policies(next).await });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.sink.hold_writes(false);
    w.await.expect("join");
    let rep = halt.await.expect("join");
    set.await.expect("join");
    let x = rep.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("not_controlled")), "{x:?}");
    assert!(h.sink.writes().iter().all(|w| !(w.point == "powerW" && w.value == num(0.0))), "kein Write ans neue Ziel");
}

#[tokio::test]
async fn p1_durchgang_prueft_die_freigabe_nach_der_ruecklesung_erneut() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(3000.0)));
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv")).await;
    h.sink.hold_readbacks(true);
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(1)).await });
    h.sink.wait_readback().await; // Eigentumsbeleg wird gelesen
    h.gate.set_release("heater", ReleaseState::IdentityMismatch);
    let n = h.sink.attempts();
    h.sink.hold_readbacks(false);
    let rep = halt.await.expect("join");
    let x = rep.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::BlockedGate, Some("identity_mismatch")));
    assert_eq!(h.sink.attempts(), n, "kein Write an ein nicht mehr erkanntes Gerät");
}

#[tokio::test]
async fn p1_nur_lesen_und_freigabestufe_nach_der_ersten_ruecklesung_erneut_pruefen() {
    for revoke in ["read_only", "stage"] {
        let h = Harness::new();
        h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
        h.sink.hold_readbacks(true);
        let g = h.gate.clone();
        let w = tokio::spawn(async move { send(&g, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await });
        h.sink.wait_readback().await; // Wert davor wird gelesen
        if revoke == "read_only" {
            h.gate.force_read_only();
        } else {
            h.gate.set_released([TargetClass::Heater].into_iter().collect());
        }
        h.sink.hold_readbacks(false);
        let r = w.await.expect("join");
        let want =
            if revoke == "read_only" { (Outcome::BlockedReadonly, "read_only") } else { (Outcome::BlockedGate, "stage_not_released") };
        assert_eq!((r.outcome, r.detail.as_deref().unwrap_or_default()), want, "{revoke}");
        assert_eq!(h.sink.attempts(), 0, "{revoke}");
    }
}

#[tokio::test]
async fn p2_vom_tor_spaet_gesperrte_ruecknahme_verbraucht_den_einen_durchgang_nicht() {
    let h = Harness::new();
    h.gate.set_release("inverter", ReleaseState::ProfileInvalid);
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    h.sink.hold_readbacks(true);
    let mut op = intent("inverter", "maxDischargeW", 0.0, "peak_shaving_restore");
    op.action = Action::SafetyRelease;
    op.kind = Kind::Restore;
    op.valid_until_ms = Some(h.clock.now_ms() + 50);
    let g = h.gate.clone();
    let first = tokio::spawn({
        let op = op.clone();
        async move { send(&g, op).await }
    });
    h.sink.wait_readback().await;
    h.clock.advance(100); // Frist läuft während der Rücklesung ab
    h.sink.hold_readbacks(false);
    assert_eq!(first.await.expect("join").detail.as_deref(), Some("expired"));
    op.valid_until_ms = None;
    let again = send(&h.gate, op).await;
    assert_eq!(again.outcome, Outcome::Ok, "nicht gesendet = Durchgang nicht verbraucht: {again:?}");
}

#[tokio::test]
async fn p2_schatten_prueft_die_epoche_nach_der_ruecklesung_wie_live() {
    let h = Harness::build(|s| s.mode = Mode::Shadow, |_| {});
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    h.sink.hold_readbacks(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await });
    h.sink.wait_readback().await;
    h.gate.set_release("inverter", ReleaseState::NotIdentified);
    h.sink.hold_readbacks(false);
    let r = w.await.expect("join");
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("epoch_stale")));
    assert!(h.gate.owned("inverter", "maxDischargeW").await.is_none(), "kein virtueller Besitz für eine verfallene Operation");
}

#[tokio::test]
async fn p2_durchgang_von_aussen_vor_dem_eintritt_zaehlt_als_der_eine_versuch() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv")).await;
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("wallbox", "currentA", 16.0, "eos")).await });
    h.sink.wait_pending(1).await;
    // Not-Halt-Eintritt beginnt (Marke gesetzt) und wird abgebrochen, bevor er die Sperre bekommt.
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(1)).await });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    halt.abort();
    let _ = halt.await;
    assert!(h.gate.is_halted());
    // Ein `haltNeutralize` von außen wartet auf die Sperre; danach bleibt der Besitz (nicht bestätigt).
    let g = h.gate.clone();
    let ext = tokio::spawn(async move {
        let op = GateOp { action: Action::HaltNeutralize, kind: Kind::Neutralize, ..intent("heater", "powerW", 0.0, "emergency_stop") };
        g.submit(op).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.sink.hold_writes(false);
    w.await.expect("join");
    let r = ext.await.expect("join");
    let heater_attempts = || h.sink.writes().iter().filter(|w| w.point == "powerW").count();
    assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::Ok, Some("release_unconfirmed")), "{r:?}");
    assert!(h.gate.owned("heater", "powerW").await.is_some(), "Besitz bleibt");
    let before = heater_attempts();
    let rep = h.gate.enter_halt("api", tick(2)).await;
    assert!(rep.results.iter().all(|x| x.point != "powerW"), "kein zweiter Versuch am Heizstab: {:?}", rep.results);
    assert_eq!(heater_attempts(), before);
}

#[tokio::test]
async fn p2_6d21b42_schatten_verbraucht_den_einen_safety_release_wie_live() {
    let h = Harness::build(|s| s.mode = Mode::Shadow, |_| {});
    h.gate.set_release("heater", ReleaseState::ProfileInvalid);
    let op = || {
        let mut o = intent("heater", "powerW", 0.0, "safety");
        o.action = Action::SafetyRelease;
        o.kind = Kind::Restore;
        o
    };
    assert_eq!(send(&h.gate, op()).await.outcome, Outcome::ShadowSuppressed);
    let again = send(&h.gate, op()).await;
    assert_eq!((again.outcome, again.detail.as_deref()), (Outcome::BlockedGate, Some("release_pass_done")));
}
