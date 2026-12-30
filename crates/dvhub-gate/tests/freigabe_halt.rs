//! Not-Halt (Vorprüfung 1, H-7, H-8), Schreibfreigabe je Gerät (R-T2) und Epoche (R-T5) – Ports aus
//! `test/gate-halt.test.js`, `test/gate-epoch.test.js` und den Tor-Fällen von
//! `test/c2-nothalt-release.test.js@8c0f34ea`.
//!
//! Rust-Unterschiede (bewusst, `docs/ABWEICHUNGEN.md`): den Not-Halt-Durchgang erzeugt das Tor selbst
//! (`enter_halt`), je Punkt höchstens ein Versuch – ein `haltNeutralize` von außen nach dem Durchgang ist
//! `neutralize_done`. Rust serialisiert alle Geräte unter einer Sperre (Node: Warteschlange je Gerät).

mod common;
use common::rig::*;
use common::*;
use dvhub_gate::{Action, Delivery, GateOp, ReadBack, ReleaseState, Settings};
use dvhub_record::write::{Kind, Outcome};
use serde_json::json;

fn golden() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../testdata/gate/legacy-policies.json")).expect("golden")
}

// --- Vorprüfung 1: Not-Halt, H-7, H-8 ---------------------------------------------------------------------

#[tokio::test]
async fn not_halt_jede_aktionsklasse_ausser_durchgang_und_zwangsfreigabe_gesperrt() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    for action in [Action::Command, Action::Keepalive, Action::ProtectiveLimit, Action::AutoRestore, Action::SafetyRelease] {
        let r = h.gate.submit(GateOp { action, value: num(204.0), ..h.op() }).await;
        assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (Outcome::BlockedNothalt, Some("not_halt"), Some("halt")), "{action:?}");
    }
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn h7_bestaetigte_zwangsfreigabe_richtung_grundzustand_geht_im_not_halt_durch_ohne_lease() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    let cmd = h.gate.submit(h.force()).await;
    let mode = h.gate.submit(GateOp { point: "emsMode".into(), value: num(0.0), step: 1, ..h.force() }).await;
    assert_eq!((cmd.outcome, cmd.delivery), (Outcome::Ok, Some(Delivery::Acked)));
    assert_eq!((mode.outcome, mode.delivery), (Outcome::Ok, Some(Delivery::Acked)));
    let w: Vec<_> = h.sink.writes().iter().map(|w| (w.point.clone(), w.value.clone(), w.action)).collect();
    assert_eq!(
        w,
        vec![("emsCmd".to_string(), num(204.0), Action::ManualForceRelease), ("emsMode".to_string(), num(0.0), Action::ManualForceRelease)]
    );
    assert!(h.events().last().is_some_and(|e| e.state_flags.not_halt));
}

#[tokio::test]
async fn h7_zwangsfreigabe_mit_einem_sollwert_ist_im_not_halt_gesperrt() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    for (point, value) in [("emsCmd", 170.0), ("emsCmd", 187.0), ("emsMode", 2.0), ("emsPower", 0.0), ("emsPower", 1500.0)] {
        let r = h.gate.submit(GateOp { point: point.into(), value: num(value), ..h.force() }).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("force_release_not_neutral")), "{point}={value}");
    }
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn h7_unbestaetigte_zwangsfreigabe_ist_gesperrt_im_not_halt_und_ausserhalb() {
    let h = Harness::rig();
    let outside = h.gate.submit(GateOp { confirmed_by: None, ..h.force() }).await;
    assert_eq!((outside.outcome, outside.detail.as_deref()), (Outcome::BlockedGate, Some("force_release_unconfirmed")));
    let setpoint = h.gate.submit(GateOp { value: num(170.0), ..h.force() }).await;
    assert_eq!((setpoint.outcome, setpoint.detail.as_deref()), (Outcome::BlockedGate, Some("force_release_not_neutral")));
    h.gate.enter_halt("api", tick(1)).await;
    let in_halt = h.gate.submit(GateOp { confirmed_by: None, ..h.force() }).await;
    assert_eq!((in_halt.outcome, in_halt.detail.as_deref()), (Outcome::BlockedNothalt, Some("force_release_unconfirmed")));
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn h7_fester_neutralwert_ist_ein_erlaubtes_literal_jeder_andere_wert_nicht() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    let ok = h.gate.submit(GateOp { point: "feedLimitPct".into(), value: num(100.0), ..h.force() }).await;
    assert_eq!(ok.outcome, Outcome::Ok);
    let no = h.gate.submit(GateOp { point: "feedLimitPct".into(), value: num(50.0), ..h.force() }).await;
    assert_eq!(no.detail.as_deref(), Some("force_release_not_neutral"));
}

#[tokio::test]
async fn h7_zwangsfreigabe_an_ein_nicht_sicher_erkanntes_geraet_geht_auch_im_not_halt_nicht_raus() {
    let h = Harness::rig();
    h.gate.enter_halt("api", tick(1)).await;
    h.gate.set_release(DEV, ReleaseState::IdentityMismatch);
    let r = h.gate.submit(h.force()).await;
    assert_eq!((r.outcome, r.detail.as_deref(), r.blocked_by), (Outcome::BlockedGate, Some("identity_mismatch"), Some("release")));
    h.gate.set_release(DEV, ReleaseState::Open);
    h.gate.force_read_only();
    let ro = h.gate.submit(h.force()).await;
    assert_eq!((ro.outcome, ro.blocked_by), (Outcome::BlockedReadonly, Some("readOnly")), "Lese-Modus gewinnt auch gegen H-7");
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn h8_min_soc_ladestrom_netz_sollwert_im_not_halt_nie_weder_durchgang_noch_zwangsfreigabe() {
    let h = Harness::rig();
    for (point, value, res) in [("minSocPct", 20.0, RES), ("chargeCurrentA", 50.0, RES), ("gridSetpointW", -300.0, "gridSetpoint")] {
        let w = h.gate.submit(GateOp { point: point.into(), value: num(value), lease: h.lease(DEV, res), ..h.op() }).await;
        assert_eq!(w.outcome, Outcome::Ok, "{point}");
    }
    let before = h.sink.attempts();
    let rep = h.gate.enter_halt("api", tick(1)).await;
    for point in ["minSocPct", "chargeCurrentA", "gridSetpointW"] {
        let x = rep.results.iter().find(|x| x.device == DEV && x.point == point).expect("Ergebnis");
        assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("never_neutralized")), "Durchgang {point}");
        let pass = h.gate.submit(GateOp { point: point.into(), value: num(0.0), ..h.pass() }).await;
        assert_eq!((pass.outcome, pass.detail.as_deref()), (Outcome::SkippedNotOwned, Some("never_neutralized")), "von außen {point}");
        let manual = h.gate.submit(GateOp { point: point.into(), value: num(0.0), ..h.force() }).await;
        assert_eq!((manual.outcome, manual.detail.as_deref()), (Outcome::BlockedNothalt, Some("force_release_not_neutral")), "H-7 {point}");
    }
    assert_eq!(h.sink.attempts(), before, "kein Write an Min-SoC/Ladestrom/Netz-Sollwert im Not-Halt");
}

#[tokio::test]
async fn durchgang_braucht_einen_eigentumsbeleg_gilt_nur_im_not_halt_genau_ein_versuch() {
    let h = Harness::rig();
    let outside = h.gate.submit(h.pass()).await;
    assert_eq!((outside.outcome, outside.detail.as_deref()), (Outcome::BlockedGate, Some("neutralize_outside_halt")));
    // Nicht besessen: der Durchgang meldet not_controlled und schreibt nichts.
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let x = rep.results.iter().find(|x| x.device == DEV && x.point == "emsCmd").expect("emsCmd");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("not_controlled")));
    assert_eq!(h.sink.attempts(), 0);
    assert!(h.gate.resume("api").await);
    // Besessen: der Durchgang schreibt das Literal 204.
    assert_eq!(h.gate.submit(h.op()).await.outcome, Outcome::Ok);
    let rep = h.gate.enter_halt("api", tick(2)).await;
    let x = rep.results.iter().find(|x| x.device == DEV && x.point == "emsCmd").expect("emsCmd");
    assert_eq!((x.outcome, x.delivery), (Outcome::Ok, Some(Delivery::Acked)));
    assert_eq!(h.sink.writes().iter().map(|w| w.value.clone()).collect::<Vec<_>>(), vec![num(170.0), num(204.0)]);
    // Ein zweiter Versuch von außen ist kein zweiter Durchgang (A.6: genau ein Versuch je Punkt).
    let again = h.gate.submit(h.pass()).await;
    assert_eq!((again.outcome, again.detail.as_deref()), (Outcome::BlockedNothalt, Some("neutralize_done")));
    assert_eq!(h.sink.attempts(), 2);
}

#[tokio::test]
async fn durchgang_von_aussen_schreibt_nur_ein_grundzustands_literal() {
    let h = Harness::rig();
    let pv = h.lease(DEV, "pvExport");
    assert_eq!(h.gate.submit(GateOp { point: "feedLimitPct".into(), value: num(50.0), lease: pv, ..h.op() }).await.outcome, Outcome::Ok);
    // Not-Halt mit Besitz, aber das Gerät meldet „nicht lesbar“: der Durchgang lässt den Punkt im Zweifel aus.
    h.sink.set_readback(DEV, "feedLimitPct", ReadBack::Failed("x".into()));
    h.gate.enter_halt("api", tick(1)).await;
    let before = h.sink.attempts();
    for (point, value) in [("feedLimitPct", 999.0), ("feedLimitPct", 0.0), ("emsCmd", 170.0), ("emsCmd", 187.0)] {
        let r = h.gate.submit(GateOp { point: point.into(), value: num(value), ..h.pass() }).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedNothalt, Some("neutralize_not_neutral")), "{point}={value}");
    }
    assert_eq!(h.sink.attempts(), before, "kein Sollwert im Not-Halt");
    let fixed = h.gate.submit(GateOp { point: "feedLimitPct".into(), value: num(100.0), ..h.pass() }).await;
    assert_eq!(fixed.detail.as_deref(), Some("neutralize_done"), "der Durchgang hatte seinen einen Versuch");
}

#[tokio::test]
async fn not_halt_zustand_unlesbar_wie_not_halt_h7_bleibt_moeglich() {
    let dir = tempdir();
    let path = dir.join("control_state.json");
    std::fs::write(&path, "{kaputt").expect("write");
    let p = path.clone();
    let h = Harness::from_policies(
        move |s: &mut Settings| {
            s.state_path = Some(p);
            s.released = [dvhub_gate::TargetClass::BatteryGrid].into_iter().collect();
        },
        rig_policies(),
    );
    let cmd = h.gate.submit(h.op()).await;
    assert_eq!((cmd.outcome, cmd.detail.as_deref()), (Outcome::BlockedNothalt, Some("not_halt")));
    assert_eq!(h.gate.submit(h.force()).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.attempts(), 1);
}

#[tokio::test]
async fn sperrmarke_was_vor_dem_not_halt_eingereiht_war_geht_nicht_raus_zwangsfreigabe_schon() {
    // Node „Sperrmarke: was vor dem Not-Halt eingereiht war, geht auch nach dem Aufheben nie raus“: in Rust
    // laufen Eintritt und Aufheben unter derselben Sperre wie die Writes – die eingereihte Operation sieht den
    // Not-Halt (not_halt) oder, nach dem Aufheben, die Sperrmarke (fenced); raus geht sie nie.
    let h = Harness::rig();
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let first = tokio::spawn({
        let op = h.op();
        async move { g.submit(op).await }
    });
    h.sink.wait_pending(1).await;
    let g = h.gate.clone();
    let queued = tokio::spawn({
        let op = GateOp { point: "emsPower".into(), value: num(1500.0), step: 1, ..h.op() };
        async move { g.submit(op).await }
    });
    let g = h.gate.clone();
    let release = tokio::spawn({
        let op = GateOp { step: 2, ..h.force() };
        async move { g.submit(op).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(9)).await });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    h.sink.hold_writes(false);
    let a = first.await.expect("join");
    let b = queued.await.expect("join");
    let c = release.await.expect("join");
    halt.await.expect("join");
    assert_eq!(a.outcome, Outcome::Ok);
    assert_eq!(b.outcome, Outcome::BlockedNothalt, "{b:?}");
    assert_eq!(c.outcome, Outcome::Ok, "Zwangsfreigabe Richtung Grundzustand ist nie veraltet");
    assert!(h.sink.writes().iter().all(|w| w.point != "emsPower"));
    assert!(h.gate.resume("api").await);
    let fresh = h.gate.submit(GateOp { point: "emsPower".into(), value: num(1500.0), step: 4, ..h.op() }).await;
    assert_eq!(fresh.outcome, Outcome::Ok, "neu nach dem Aufheben: geht");
}

// --- Schreibfreigabe je Gerät und Epoche (R-T2, R-T5) ------------------------------------------------------

#[tokio::test]
async fn epoche_steigt_nur_bei_einem_wechsel_des_freigabezustands() {
    let h = Harness::rig();
    let gen0 = h.gate.release_generation(DEV);
    let ep = h.gate.lease_epoch(DEV, RES);
    let pv = h.gate.lease_epoch(DEV, "pvExport");
    let slave = h.gate.lease_epoch(SLAVE, RES);
    let same = h.gate.set_release(DEV, ReleaseState::Open);
    assert_eq!((same.changed, same.generation), (false, gen0), "gleicher Zustand: keine neue Epoche");
    assert_eq!(h.gate.lease_epoch(DEV, RES), ep);
    let ch = h.gate.set_release(DEV, ReleaseState::NotIdentified);
    assert_eq!((ch.changed, ch.generation), (true, gen0 + 1));
    assert_eq!(h.gate.lease_epoch(DEV, RES), ep + 1);
    assert_eq!(h.gate.lease_epoch(DEV, "pvExport"), pv + 1);
    assert_eq!(h.gate.lease_epoch(DEV, "gridSetpoint"), h.gate.lease_epoch(DEV, "gridSetpoint"));
    assert_eq!(h.gate.lease_epoch(SLAVE, RES), slave, "anderes Gerät unberührt");
}

#[tokio::test]
async fn r_t5_eingereihte_operation_mit_alter_epoche_verfaellt_die_senke_sieht_sie_nie() {
    let h = Harness::rig();
    h.sink.hold_writes(true);
    let spawn = |op: GateOp| {
        let g = h.gate.clone();
        tokio::spawn(async move { g.submit(op).await })
    };
    let first = spawn(h.op());
    h.sink.wait_pending(1).await;
    let queued = spawn(GateOp { point: "emsPower".into(), value: num(1500.0), step: 1, ..h.op() });
    let forced = spawn(GateOp { step: 2, ..h.force() });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert_eq!(h.sink.attempts(), 1, "nur die erste ist an der Senke");
    h.gate.set_release(DEV, ReleaseState::SetupIncomplete);
    h.gate.set_release(DEV, ReleaseState::Open); // wieder offen – aber zwei Wechsel später
    h.sink.hold_writes(false);
    let a = first.await.expect("join");
    let b = queued.await.expect("join");
    let c = forced.await.expect("join");
    assert_eq!(a.outcome, Outcome::Ok);
    assert_eq!(
        (b.outcome, b.detail.as_deref(), b.blocked_by, b.delivery),
        (Outcome::BlockedGate, Some("lease_epoch_stale"), Some("lease"), None)
    );
    assert_eq!(
        (c.outcome, c.detail.as_deref(), c.blocked_by),
        (Outcome::BlockedGate, Some("epoch_stale"), Some("lease")),
        "auch ohne Lease"
    );
    assert_eq!(h.sink.attempts(), 1);
    let fresh = h.gate.submit(GateOp { point: "emsPower".into(), value: num(1500.0), step: 1, ..h.op() }).await;
    assert_eq!(fresh.outcome, Outcome::Ok, "nach dem Wechsel gebaut: geht durch");
}

#[tokio::test]
async fn vorpruefungen_laufen_zur_zustellzeit_nicht_zur_einreichzeit() {
    let h = Harness::rig();
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let first = tokio::spawn({
        let op = h.op();
        async move { g.submit(op).await }
    });
    h.sink.wait_pending(1).await;
    let g = h.gate.clone();
    let second = tokio::spawn({
        let op = GateOp { point: "emsPower".into(), value: num(1500.0), step: 1, ..h.op() };
        async move { g.submit(op).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(3)).await });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.sink.hold_writes(false);
    assert_eq!(first.await.expect("join").outcome, Outcome::Ok);
    let b = second.await.expect("join");
    assert_eq!((b.outcome, b.detail.as_deref()), (Outcome::BlockedNothalt, Some("not_halt")));
    halt.await.expect("join");
}

#[tokio::test]
async fn lease_epoche_neu_vergeben_alte_lease_veraltet_neue_gilt() {
    let h = Harness::rig();
    let old = h.op();
    let next = h.gate.advance_lease_epoch(DEV, RES);
    assert_eq!(h.gate.submit(old).await.detail.as_deref(), Some("lease_epoch_stale"));
    let r = h.gate.submit(GateOp { lease: Some(dvhub_gate::Lease { resource: RES.into(), epoch: next }), ..h.op() }).await;
    assert_eq!(r.outcome, Outcome::Ok);
}

#[tokio::test]
async fn r_t2_profile_invalid_sperrt_vier_klassen_genau_ein_safety_release_je_punkt() {
    let h = Harness::rig();
    h.gate.set_release(DEV, ReleaseState::ProfileInvalid);
    for action in [Action::Command, Action::Keepalive, Action::ProtectiveLimit, Action::AutoRestore] {
        let r = h.gate.submit(GateOp { action, value: num(204.0), ..h.op() }).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("profile_invalid")), "{action:?}");
    }
    let rel = |point: &str, value: f64, step: u32| GateOp {
        action: Action::SafetyRelease,
        kind: Kind::Restore,
        point: point.into(),
        value: num(value),
        step,
        ..h.op()
    };
    assert_eq!(h.gate.submit(rel("emsCmd", 204.0, 0)).await.outcome, Outcome::Ok);
    assert_eq!(h.gate.submit(rel("emsMode", 0.0, 1)).await.outcome, Outcome::Ok, "anderer Punkt derselben Ressource");
    let again = h.gate.submit(rel("emsCmd", 204.0, 2)).await;
    assert_eq!((again.outcome, again.detail.as_deref()), (Outcome::BlockedGate, Some("release_pass_done")));
    // Neuer Abschnitt (gültig → wieder ungültig): wieder genau ein Durchgang.
    h.gate.set_release(DEV, ReleaseState::Open);
    h.gate.set_release(DEV, ReleaseState::ProfileInvalid);
    assert_eq!(h.gate.submit(rel("emsCmd", 204.0, 3)).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.attempts(), 3);
}

#[tokio::test]
async fn r_t2_ein_vom_tor_gesperrter_ruecknahme_versuch_verbraucht_den_durchgang_nicht() {
    let h = Harness::rig();
    h.gate.set_release(DEV, ReleaseState::ProfileInvalid);
    let stale = GateOp {
        action: Action::SafetyRelease,
        kind: Kind::Restore,
        value: num(204.0),
        lease: Some(dvhub_gate::Lease { resource: RES.into(), epoch: 0 }),
        ..h.op()
    };
    assert_eq!(h.gate.submit(stale).await.detail.as_deref(), Some("lease_epoch_stale"));
    let ok = GateOp { action: Action::SafetyRelease, kind: Kind::Restore, value: num(204.0), ..h.op() };
    assert_eq!(h.gate.submit(ok).await.outcome, Outcome::Ok);
}

#[tokio::test]
async fn setup_incomplete_not_identified_identity_mismatch_kein_write_auch_keine_ruecknahme() {
    let h = Harness::rig();
    for (state, detail) in [
        (ReleaseState::SetupIncomplete, "setup_incomplete"),
        (ReleaseState::NotIdentified, "not_identified"),
        (ReleaseState::IdentityMismatch, "identity_mismatch"),
    ] {
        h.gate.set_release(DEV, state);
        for op in [h.op(), GateOp { action: Action::SafetyRelease, kind: Kind::Restore, value: num(204.0), ..h.op() }, h.force()] {
            let a = op.action;
            let r = h.gate.submit(op).await;
            assert_eq!(
                (r.outcome, r.detail.as_deref(), r.blocked_by),
                (Outcome::BlockedGate, Some(detail), Some("release")),
                "{state:?} {a:?}"
            );
        }
    }
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn set_policies_geaenderte_richtlinie_laesst_eingereihte_operationen_verfallen() {
    let h = Harness::rig();
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let first = tokio::spawn({
        let op = h.op();
        async move { g.submit(op).await }
    });
    h.sink.wait_pending(1).await;
    let g = h.gate.clone();
    let queued = tokio::spawn({
        let op = GateOp { point: "emsPower".into(), value: num(1500.0), step: 1, ..h.op() };
        async move { g.submit(op).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let slave_epoch = h.gate.lease_epoch(SLAVE, RES);
    // Gleiche Ressource und Klasse, aber anderes Ziel für emsPower.
    let mut next = rig_policies();
    let mut p = next.get(DEV, "emsPower").cloned().expect("pol");
    p.target_kind = dvhub_record::write::TargetKind::Mqtt;
    next.insert(DEV, "emsPower", p);
    let g = h.gate.clone();
    let set = tokio::spawn(async move { g.set_policies(next).await });
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.sink.hold_writes(false);
    assert_eq!(first.await.expect("join").outcome, Outcome::Ok);
    let b = queued.await.expect("join");
    assert_eq!((b.outcome, b.blocked_by), (Outcome::BlockedGate, Some("lease")), "eingereihte Operation verfällt: {b:?}");
    set.await.expect("join");
    assert_eq!(h.gate.lease_epoch(SLAVE, RES), slave_epoch, "unverändertes Gerät behält seine Epoche");
}

#[tokio::test]
async fn set_policies_inhaltsgleiche_richtlinien_erhoehen_keine_epoche() {
    let h = Harness::rig();
    let gen0 = h.gate.release_generation(DEV);
    let ep = h.gate.lease_epoch(DEV, RES);
    h.gate.set_policies(rig_policies()).await;
    assert_eq!((h.gate.release_generation(DEV), h.gate.lease_epoch(DEV, RES)), (gen0, ep));
}

// --- C2: Schreibfreigabe aus der Config, Rücknahme bei ungültigem Profil ----------------------------------

#[test]
fn freigabe_aus_der_config_wie_node_inverter_release_state() {
    // Node: „Profilfehler → profileInvalid; kaputte config.json und unbekannter Grund → setupIncomplete“.
    for c in golden()["releaseState"].as_array().expect("fälle") {
        let ws = &c["cfg"]["writeSafety"];
        let got = ReleaseState::from_write_safety(ws["ok"].as_bool(), ws["reason"].as_str());
        assert_eq!(got.as_str(), c["state"].as_str().expect("state"), "{}", c["name"]);
    }
}

#[test]
fn freigabe_aus_geladener_config_golden_ueber_write_safety() {
    // Andockstelle P1×P3: derselbe Golden-Satz aus Node, aber über die typisierte Config-Sicht
    // (EffectiveConfig::write_safety → ReleaseState::from_config).
    for c in golden()["releaseState"].as_array().expect("fälle") {
        let ws = dvhub_config::EffectiveConfig::new(c["cfg"].clone()).write_safety();
        assert_eq!(ReleaseState::from_config(&ws).as_str(), c["state"].as_str().expect("state"), "{}", c["name"]);
    }
    // Rust-eigen (ABWEICHUNGEN A19): unlesbares writeSafety sperrt; Node hielte es für offen (`ok !== false`).
    for ws in [json!({"ok": "nein"}), json!({}), json!(5), json!({"ok": null, "reason": "config_broken"})] {
        let got = ReleaseState::from_config(&dvhub_config::EffectiveConfig::new(json!({ "writeSafety": ws })).write_safety());
        assert_eq!(got, ReleaseState::SetupIncomplete, "{ws}");
    }
}

#[tokio::test]
async fn freigabe_aus_geladener_config_sperrt_das_geraet() {
    // Ganzer Weg: config.json laden → writeSafety → Freigabezustand → Tor.
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("freigabe-aus-config");
    let profiles = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller");
    let cases = [
        ("victron-gueltig", r#"{"victron":{"host":"192.0.2.10"}}"#, ReleaseState::Open),
        ("e3dc-ohne-profil", r#"{"manufacturer":"e3dc","victron":{"host":"192.0.2.10"}}"#, ReleaseState::ProfileInvalid),
        ("config-kaputt", "{ kaputt", ReleaseState::SetupIncomplete),
    ];
    for (name, text, want) in cases {
        let dir = base.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("hersteller")).expect("mkdir");
        std::fs::copy(profiles.join("victron.json"), dir.join("hersteller/victron.json")).expect("profil");
        std::fs::write(dir.join("config.json"), text).expect("config");
        let loaded = dvhub_config::load_config_file_at(dir.join("config.json"), 0).expect("laden");
        let state = ReleaseState::from(&loaded.effective().write_safety());
        assert_eq!(state, want, "{name}");

        let h = Harness::rig();
        h.gate.set_release(DEV, state);
        let r = h.gate.submit(h.op()).await;
        assert_eq!(r.detail.as_deref(), state.detail(), "{name}: Vorprüfung 4 folgt dem Zustand aus der Config");
        assert_eq!(h.sink.attempts(), usize::from(state == ReleaseState::Open), "{name}");
    }
}

#[tokio::test]
async fn setup_incomplete_sperrt_auch_durchgang_und_zwangsfreigabe_profile_invalid_nur_literal() {
    let h = Harness::rig();
    assert_eq!(h.gate.submit(h.op()).await.outcome, Outcome::Ok); // emsCmd = 170 im Besitz
    h.gate.set_release(DEV, ReleaseState::from_write_safety(Some(false), Some("config_broken")));
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let x = rep.results.iter().find(|x| x.device == DEV && x.point == "emsCmd").expect("emsCmd");
    assert_eq!(
        (x.outcome, x.detail.as_deref()),
        (Outcome::BlockedGate, Some("setup_incomplete")),
        "kein Durchgang an ein nicht freigegebenes Gerät"
    );
    let f = h.gate.submit(h.force()).await;
    assert_eq!((f.outcome, f.detail.as_deref()), (Outcome::BlockedGate, Some("setup_incomplete")));
    h.gate.set_release(DEV, ReleaseState::from_write_safety(Some(false), Some("manufacturer_profile_error")));
    assert_eq!(h.gate.submit(h.force()).await.outcome, Outcome::Ok, "profileInvalid: Zwangsfreigabe als Literal");
    assert!(h.gate.resume("api").await);
    for action in [Action::Command, Action::Keepalive, Action::ProtectiveLimit, Action::AutoRestore] {
        let r = h.gate.submit(GateOp { action, ..h.op() }).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("profile_invalid")), "{action:?}");
    }
    assert_eq!(h.sink.attempts(), 2);
}

#[tokio::test]
async fn profile_invalid_durchgang_nur_als_literal_gesicherter_wert_bleibt_gesperrt() {
    // Node: „haltNeutralize/manualForceRelease mit Literal → durch; mit gesichertem Wert (restoreBefore) →
    // gesperrt“ (Codex a5803519 P1, R-T2.3) – an den Victron-Punkten des Geräts `inverter`.
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(5000.0)));
    h.sink.set_readback("inverter", "dvFeedInLimitW", ReadBack::Value(num(-1.0)));
    for (p, v) in [("feedExcessDcPv", 0.0), ("dontFeedExcessAcPv", 1.0), ("maxDischargeW", 0.0), ("dvFeedInLimitW", 3000.0)] {
        assert_eq!(send(&h.gate, intent("inverter", p, v, "dv")).await.outcome, Outcome::Ok, "{p}");
    }
    for p in ["feedExcessDcPv", "dontFeedExcessAcPv", "maxDischargeW", "dvFeedInLimitW"] {
        h.sink.set_readback("inverter", p, ReadBack::Unsupported);
    }
    h.gate.set_release("inverter", ReleaseState::ProfileInvalid);
    let n = h.sink.writes().len();
    let rep = h.gate.enter_halt("api", tick(1)).await;
    let addrs: Vec<_> = h.sink.writes()[n..].iter().filter_map(|w| w.wire.address).collect();
    assert_eq!(addrs, vec![2708, 2707], "nur die Freigabe-Literale gehen hinaus");
    for p in ["maxDischargeW", "dvFeedInLimitW"] {
        let x = rep.results.iter().find(|x| x.point == p).expect("Ergebnis");
        assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::BlockedGate, Some("profile_invalid")), "{p}: gesicherter Wert");
    }
}

/// Ein Aufheben von vor dem jüngsten Druck hebt diesen nicht auf.
#[tokio::test]
async fn aufheben_mit_altem_stand_laesst_den_juengeren_druck_stehen() {
    let h = Harness::rig();
    h.gate.request_halt();
    let alt = h.gate.halt_presses();
    h.gate.request_halt();
    assert!(!h.gate.resume_if("api", Some(alt)).await);
    assert!(h.gate.is_halted());
    assert!(h.gate.resume_if("api", Some(h.gate.halt_presses())).await);
    assert!(!h.gate.is_halted());
}
