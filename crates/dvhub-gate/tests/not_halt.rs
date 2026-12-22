//! Not-Halt-Spezifikation (Christin 06./07.11. und 10.11.2026), portiert aus
//! test/emergency-stop-devices.test.js und test/emergency-stop.test.js – angepasst an die neue
//! Regel: im Not-Halt gibt es **keine** Pflicht-Ausnahmen mehr (§51, SoC-Boden, §14a, DV, Wächter).
//! Jeder Test hier war gegen eine absichtlich falsche Implementierung rot (siehe HANDOVER.md).

mod common;
use common::*;
use dvhub_gate::{HaltReason, NeutralPolicy, ReadBack};
use dvhub_record::write::{EngValue, Kind, Layer, Outcome};
use dvhub_types::Clock;

#[tokio::test]
async fn eintritt_neutralisiert_genau_einmal_nur_eigene_ziele() {
    let h = Harness::new();
    send(&h.gate, intent("inverter", "gridSetpointW", -3000.0, "rule:r1")).await;
    send(&h.gate, intent("wallbox", "currentA", 16.0, "eos_optimization")).await;
    send(&h.gate, intent("heater", "powerW", 2000.0, "pv_surplus")).await;
    h.sink.set_readback("inverter", "gridSetpointW", ReadBack::Value(num(-3000.0)));
    h.sink.set_readback("wallbox", "currentA", ReadBack::Unsupported);
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(2000.0)));
    let n0 = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(9)).await;
    assert!(!r.already_halted);
    assert_eq!(h.sink.fences(), 1, "Transport-Warteschlangen sofort entwertet");
    let neu: Vec<_> = h.sink.writes()[n0..].to_vec();
    // Umgedreht am 20.11.2026 (P1 T1, G1): der Netz-Sollwert wird im Not-Halt NIE geschrieben – auch nicht
    // 0 W, auch wenn DVhub ihn besitzt (Christin 10.11.2026, E14a; VCL v6 H-3; Node legacy.js:135@8c0f34ea).
    // Vorher erwartete dieser Test hier einen 0-W-Write auf 2716.
    assert_eq!(neu.len(), 2, "je eigenes Ziel mit Neutralwert genau eine Neutralisierung: {neu:?}");
    assert!(neu.iter().all(|w| w.point != "gridSetpointW"), "Netz-Sollwert bleibt, wie er im Gerät steht");
    assert!(neu.iter().any(|w| w.point == "currentA" && w.value == num(0.0)));
    assert!(neu.iter().any(|w| w.point == "powerW" && w.value == num(0.0)));
    let gs = r.results.iter().find(|x| x.point == "gridSetpointW").expect("gridSetpointW");
    assert_eq!((gs.outcome, gs.detail.as_deref()), (Outcome::SkippedNotOwned, Some("never_neutralized")));
    // Zweites Drücken: nichts.
    let r2 = h.gate.enter_halt("api", tick(10)).await;
    assert!(r2.already_halted);
    assert_eq!(h.sink.writes().len(), n0 + 2, "kein zweites Mal");
    // Nie gesteuerte Ziele melden „not_controlled“ und bekommen nichts.
    let nc = r.results.iter().find(|x| x.point == "maxDischargeW").expect("maxDischargeW in den Richtlinien");
    assert_eq!((nc.outcome, nc.detail.as_deref()), (Outcome::SkippedNotOwned, Some("not_controlled")));
}

/// Der Knopf allein (`request_halt`) sperrt schon: kein Write mehr, auch wenn der Eintritt mit den Rücknahmen noch gar nicht lief.
#[tokio::test]
async fn schon_der_knopf_sperrt_vor_dem_eintritt() {
    let h = Harness::new();
    send(&h.gate, intent("inverter", "gridSetpointW", -3000.0, "rule:r1")).await;
    let n = h.sink.writes().len();
    h.gate.request_halt();
    assert!(h.gate.is_halted());
    send(&h.gate, intent("inverter", "gridSetpointW", -1000.0, "rule:r1")).await;
    assert_eq!(h.sink.writes().len(), n);
}

#[tokio::test]
async fn danach_keine_writes_aus_keiner_quelle() {
    let h = Harness::new();
    send(&h.gate, intent("inverter", "gridSetpointW", -2000.0, "rule:r1")).await;
    h.gate.enter_halt("api", tick(2)).await;
    let n = h.sink.writes().len();
    // Auch die Quellen, die Node heute im Not-Halt noch durchlässt (MANDATORY_CONTROL_SOURCES,
    // §14a, DV-Abregelung, Netzanschluss-Wächter, zweite GX, Keepalive) – alles blockiert.
    for (dev, pt, v, src, kind) in [
        ("inverter", "gridSetpointW", -40.0, "negative_price_protection", Kind::Write),
        ("inverter", "gridSetpointW", -40.0, "negative_price_protection", Kind::Keepalive),
        ("inverter", "minSocPct", 10.0, "manual_override_soc_floor", Kind::Write),
        ("inverter", "gridSetpointW", 0.0, "emergency_stop", Kind::Write),
        ("inverter", "gridSetpointW", 500.0, "paragraph14a_limit", Kind::Write),
        ("inverter", "dvFeedInLimitW", 4200.0, "dv_luox", Kind::Write),
        ("inverter", "feedExcessDcPv", 0.0, "dv_forced_off", Kind::Write),
        ("inverter", "maxDischargeW", 0.0, "peak_shaving_restore", Kind::Restore),
        ("wallbox", "currentA", 6.0, "grid_connection_cap", Kind::Write),
        ("heater", "powerW", 0.0, "device_removed", Kind::Write),
        ("gx2", "gridSetpointW", 0.0, "multi_gx", Kind::Write),
    ] {
        let mut i = intent(dev, pt, v, src);
        i.kind = kind;
        let o = send(&h.gate, i).await.outcome;
        assert_eq!(o, Outcome::BlockedNothalt, "{dev}/{pt} aus {src} muss blockiert sein");
    }
    assert_eq!(h.sink.writes().len(), n, "kein einziger Write im Not-Halt");
    // Jede blockierte Absicht ist protokolliert (semantic, outcome blocked_nothalt), keine wire-Zeile.
    let blocked = h.events().iter().filter(|e| e.outcome == Outcome::BlockedNothalt).count();
    assert_eq!(blocked, 11);
    assert!(
        h.events().iter().filter(|e| e.outcome == Outcome::BlockedNothalt).all(|e| e.layer == Layer::Semantic && e.state_flags.not_halt)
    );
}

#[tokio::test]
async fn handstart_wird_nicht_angefasst() {
    // Wallbox: DVhub hat 16 A vorgegeben, inzwischen steht dort von Hand etwas anderes.
    let h = Harness::new();
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await;
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(1200.0)));
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("app", tick(3)).await;
    assert_eq!(h.sink.writes().len(), n, "fremder Zustand → keine 0 W");
    let x = r.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!(x.detail.as_deref(), Some("not_dvhub_state"));
}

#[tokio::test]
async fn im_zweifel_nicht_senden() {
    let h = Harness::new();
    // Rücklesung scheitert → nicht senden. (Bis 20.11. am Netz-Sollwert geprüft; der ist jetzt `never`, G1.)
    send(&h.gate, intent("heater", "powerW", 1500.0, "pv_surplus")).await;
    h.sink.set_readback("heater", "powerW", ReadBack::Failed("modbus timeout".into()));
    // Rücksetzwert unbekannt (2706: Vorher-Wert nicht lesbar, kein Ersatz) → nicht senden.
    // (Bis 20.11. an minSocPct geprüft; der ist jetzt `never`, H-8.)
    h.sink.set_readback("inverter", "dvFeedInLimitW", ReadBack::Failed("modbus timeout".into()));
    send(&h.gate, intent("inverter", "dvFeedInLimitW", 3000.0, "dv_luox")).await;
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(4)).await;
    assert_eq!(h.sink.writes().len(), n, "nichts gesendet: {:?}", h.sink.writes());
    let d = |p: &str| r.results.iter().find(|x| x.point == p).and_then(|x| x.detail.clone());
    assert_eq!(d("powerW").as_deref(), Some("ownership_unknown"));
    assert_eq!(d("dvFeedInLimitW").as_deref(), Some("no_restore_value"));
}

#[tokio::test]
async fn schon_neutral_oder_selbst_gestoppt_kein_befehl() {
    let h = Harness::new();
    send(&h.gate, intent("heater", "powerW", 0.0, "pv_surplus")).await; // DVhubs Vorgabe ist 0
    send(&h.gate, intent("wallbox", "currentA", 16.0, "eos_optimization")).await;
    h.sink.set_readback("wallbox", "currentA", ReadBack::Value(num(0.0))); // Box steht schon auf 0
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(5)).await;
    assert_eq!(h.sink.writes().len(), n);
    for p in ["powerW", "currentA"] {
        assert_eq!(r.results.iter().find(|x| x.point == p).and_then(|x| x.detail.clone()).as_deref(), Some("already_neutral"), "{p}");
    }
}

#[tokio::test]
async fn neutralisierung_scheitert_geloggt_nicht_wiederholt_halt_bleibt() {
    let h = Harness::new();
    send(&h.gate, intent("wallbox", "currentA", 16.0, "eos_optimization")).await;
    h.sink.set_readback("wallbox", "currentA", ReadBack::Unsupported);
    h.sink.fail_next(dvhub_gate::SinkError::NotSent("evcc nicht erreichbar".into()));
    let r = h.gate.enter_halt("api", tick(6)).await;
    let x = r.results.iter().find(|x| x.point == "currentA").expect("wallbox");
    assert_eq!(x.outcome, Outcome::Error);
    assert!(h.gate.is_halted());
    let n = h.sink.attempts();
    send(&h.gate, intent("wallbox", "currentA", 0.0, "emergency_stop")).await;
    assert_eq!(h.sink.attempts(), n, "kein Wiederholen, auch nicht über eine andere Quelle");
}

#[tokio::test]
async fn laufender_write_vor_dem_eintritt_wird_danach_neutralisiert() {
    // Codex 45b7c40b P1: ein Takt schreibt gerade Leistung, während der Not-Halt kommt.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let inflight = tokio::spawn(async move { send(&g, intent("heater", "powerW", 2500.0, "pv_surplus")).await.outcome });
    h.sink.wait_pending(1).await;
    let g2 = h.gate.clone();
    let stop = tokio::spawn(async move { g2.enter_halt("api", tick(7)).await });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(h.gate.is_halted(), "Flag sofort gesetzt");
    h.sink.hold_writes(false);
    inflight.await.expect("join");
    stop.await.expect("join");
    let w = h.sink.writes();
    assert_eq!(w.last().map(|x| x.value.clone()), Some(num(0.0)), "zuletzt 0 W: {w:?}");
}

#[tokio::test]
async fn befehl_ohne_quittung_zaehlt_als_angekommen() {
    // Codex 148df991 P1: positiver Befehl mit Zeitüberschreitung → Not-Halt schickt 0 W.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    h.sink.fail_next(dvhub_gate::SinkError::Unknown("timeout".into()));
    send(&h.gate, intent("heater", "powerW", 4000.0, "pv_surplus")).await;
    h.gate.enter_halt("api", tick(8)).await;
    assert_eq!(h.sink.writes().last().map(|x| x.value.clone()), Some(num(0.0)));
}

#[tokio::test]
async fn richtet_sich_nach_zuletzt_erfolgreichem_wert() {
    // Codex P2: positiv bestätigt, danach scheitert die 0 (nicht angekommen) → Not-Halt sendet 0.
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await;
    h.sink.fail_next(dvhub_gate::SinkError::Rejected("modbus exception 4".into()));
    send(&h.gate, intent("heater", "powerW", 0.0, "pv_surplus")).await;
    let n = h.sink.writes().len();
    h.gate.enter_halt("api", tick(9)).await;
    assert_eq!(h.sink.writes().len(), n + 1);
    assert_eq!(h.sink.writes().last().map(|x| x.value.clone()), Some(num(0.0)));
}

#[tokio::test]
async fn nach_dem_aufheben_regelt_die_steuerung_wieder() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await;
    h.gate.enter_halt("api", tick(10)).await;
    assert_eq!(send(&h.gate, intent("heater", "powerW", 1000.0, "pv_surplus")).await.outcome, Outcome::BlockedNothalt);
    assert!(h.gate.resume("api").await);
    assert_eq!(send(&h.gate, intent("heater", "powerW", 1000.0, "pv_surplus")).await.outcome, Outcome::Ok);
    assert!(!h.gate.resume("api").await, "zweites Aufheben tut nichts");
}

#[tokio::test]
async fn rueckstellwert_vor_dem_ersten_befehl() {
    // 2704: vor DVhubs erstem Befehl stand 24 000 W → Not-Halt stellt 24 000 W zurück, nicht −1.
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    send(&h.gate, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await;
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(0.0)));
    h.gate.enter_halt("api", tick(11)).await;
    let w = h.sink.writes();
    let last = w.last().expect("write");
    assert_eq!((last.point.as_str(), last.value.clone()), ("maxDischargeW", num(24000.0)));
    // Draht: 2704 FC 6, scale 10 → raw 2400.
    assert_eq!(last.wire.address, Some(2704));
    assert_eq!(last.wire.values.as_deref(), Some(&[2400u16][..]));
    // Umgedreht am 20.11.2026 (P1 T1, G3): ohne Vorher-Wert gibt es KEINEN Ersatz −1 (unbegrenzt) mehr.
    // Node nimmt die Entladegrenze nie auf „unbegrenzt“ zurück (schedule-eval.js:1541-1556@main,
    // legacy.js restoreBefore ohne fallback @8c0f34ea). Vorher erwartete dieser Test raw 32767.
    let h2 = Harness::new();
    h2.sink.set_readback("inverter", "maxDischargeW", ReadBack::Failed("x".into()));
    send(&h2.gate, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await;
    h2.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(0.0)));
    let n = h2.sink.writes().len();
    let r = h2.gate.enter_halt("api", tick(12)).await;
    assert_eq!(h2.sink.writes().len(), n, "kein Write ohne Vorher-Wert: {:?}", h2.sink.writes());
    let x = r.results.iter().find(|x| x.point == "maxDischargeW").expect("2704");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("no_restore_value")));
}

#[tokio::test]
async fn netz_sollwert_nie_auch_an_der_zweiten_gx() {
    // G1 (E14a, H-3): weder 2716 am Haupt-GX noch an der zweiten GX, auch nicht 0 W, auch bei Besitz.
    let h = Harness::new();
    for d in ["inverter", "gx2"] {
        h.sink.set_readback(d, "gridSetpointW", ReadBack::Value(num(-2500.0)));
        assert_eq!(send(&h.gate, intent(d, "gridSetpointW", -2500.0, "rule:r1")).await.outcome, Outcome::Ok, "{d}");
    }
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(13)).await;
    assert_eq!(h.sink.writes().len(), n, "kein Write auf den Netz-Sollwert: {:?}", &h.sink.writes()[n..]);
    for d in ["inverter", "gx2"] {
        let x = r.results.iter().find(|x| x.device == d && x.point == "gridSetpointW").expect("Ergebnis");
        assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("never_neutralized")), "{d}");
    }
}

#[tokio::test]
async fn min_soc_und_ladestrom_werden_nie_zurueckgesetzt() {
    // G2 (H-8, Christin 17.11.2026): 2901 und 2705 bleiben, auch wenn DVhub sie gesetzt hat und der Wert davor
    // bekannt ist.
    let h = Harness::new();
    h.sink.set_readback("inverter", "minSocPct", ReadBack::Value(num(20.0)));
    h.sink.set_readback("inverter", "chargeCurrentA", ReadBack::Value(num(100.0)));
    assert_eq!(send(&h.gate, intent("inverter", "minSocPct", 60.0, "eos_optimization")).await.outcome, Outcome::Ok);
    assert_eq!(send(&h.gate, intent("inverter", "chargeCurrentA", 20.0, "eos_optimization")).await.outcome, Outcome::Ok);
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(14)).await;
    assert_eq!(h.sink.writes().len(), n, "kein Write an Min-SoC/Ladestrom: {:?}", &h.sink.writes()[n..]);
    for p in ["minSocPct", "chargeCurrentA"] {
        let x = r.results.iter().find(|x| x.point == p).expect("Ergebnis");
        assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("never_neutralized")), "{p}");
    }
}

#[tokio::test]
async fn dv_flaggen_mit_freigabe_literal_auch_ohne_vorher_wert() {
    // G4 (VCL v6 A.6, Node legacy.js:127@8c0f34ea): 2707 → 1, 2708 → 0 als festes Literal – nicht der
    // „Wert davor“. Der Vorher-Wert ist hier nicht lesbar; vorher (RestoreBefore) ging deshalb nichts raus.
    let h = Harness::new();
    for p in ["feedExcessDcPv", "dontFeedExcessAcPv"] {
        h.sink.set_readback("inverter", p, ReadBack::Failed("nicht lesbar".into()));
    }
    assert_eq!(send(&h.gate, intent("inverter", "feedExcessDcPv", 0.0, "dv_forced_off")).await.outcome, Outcome::Ok);
    assert_eq!(send(&h.gate, intent("inverter", "dontFeedExcessAcPv", 1.0, "dv_forced_off")).await.outcome, Outcome::Ok);
    for p in ["feedExcessDcPv", "dontFeedExcessAcPv"] {
        h.sink.set_readback("inverter", p, ReadBack::Unsupported);
    }
    let n = h.sink.writes().len();
    h.gate.enter_halt("api", tick(15)).await;
    let neu: Vec<_> = h.sink.writes()[n..].iter().map(|w| (w.point.clone(), w.value.clone(), w.wire.address)).collect();
    assert_eq!(
        neu,
        vec![("dontFeedExcessAcPv".to_string(), num(0.0), Some(2708)), ("feedExcessDcPv".to_string(), num(1.0), Some(2707))],
        "genau ein Write je Flagge, Freigabe-Literal"
    );
}

#[tokio::test]
async fn zustand_ueber_neustart_und_fail_closed() {
    let dir = tempdir();
    let path = dir.join("control_state.json");
    // 1) Datei fehlt → normal.
    let h = Harness::with_state(&path);
    assert!(!h.gate.is_halted());
    // 2) Eintritt speichert im Node-Format.
    h.gate.enter_halt("api", tick(1)).await;
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("datei")).expect("json");
    assert_eq!(v["discretionaryWritesPaused"], true);
    assert!(v["pausedAt"].as_i64().unwrap_or(0) > 0);
    assert_eq!(v["pausedBy"], "api");
    // 3) Neustart: Not-Halt bleibt, ohne erneute Neutralisierung, und blockiert.
    let h2 = Harness::with_state(&path);
    assert!(h2.gate.is_halted());
    assert_eq!(h2.gate.halt_info().await.map(|x| x.reason), Some(HaltReason::Restored));
    assert_eq!(h2.sink.attempts(), 0);
    assert_eq!(send(&h2.gate, intent("inverter", "gridSetpointW", -100.0, "rule:x")).await.outcome, Outcome::BlockedNothalt);
    // 4) Aufheben speichert false.
    assert!(h2.gate.resume("api").await);
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("datei")).expect("json");
    assert_eq!(v["discretionaryWritesPaused"], false);
    // 5) Unlesbar → Not-Halt + Alarm, ohne Neutralisierung (Node wäre hier fail-open).
    for kaputt in ["{\"discretionaryWritesPaused\": tr", "[]", "{\"discretionaryWritesPaused\":\"ja\"}", ""] {
        std::fs::write(&path, kaputt).expect("write");
        let h3 = Harness::with_state(&path);
        assert!(h3.gate.is_halted(), "{kaputt:?} muss fail-closed sein");
        assert!(matches!(h3.gate.halt_info().await.map(|x| x.reason), Some(HaltReason::StateUnreadable(_))));
        assert_eq!(h3.gate.alarms().await.len(), 1);
        assert_eq!(h3.sink.attempts(), 0);
        assert_eq!(send(&h3.gate, intent("inverter", "gridSetpointW", -100.0, "rule:x")).await.outcome, Outcome::BlockedNothalt);
    }
}

#[tokio::test]
async fn ereignisse_auch_fuer_nicht_writes_und_draht_nur_bei_draht() {
    let h = Harness::new();
    send(&h.gate, intent("inverter", "gridSetpointW", -40.0, "negative_price_protection")).await;
    send(&h.gate, intent("inverter", "gridSetpointW", -40.0, "negative_price_protection")).await; // unverändert
    let ev = h.events();
    assert_eq!(ev.len(), 3, "write: semantic+wire, unverändert: nur semantic");
    assert_eq!(ev[0].layer, Layer::Semantic);
    assert_eq!(ev[1].layer, Layer::Wire);
    let w = ev[1].wire.as_ref().expect("Draht-Ebene trägt wire");
    assert_eq!((w.host.as_deref(), w.port, w.unit_id), (Some("192.0.2.10"), Some(502), Some(100)));
    assert_eq!(w.fc, Some(16));
    assert_eq!(w.address, Some(2716));
    assert_eq!(w.values.as_deref(), Some(&[0xffff, 0xffd8][..]), "−40 W als int32 BE");
    assert!(ev[0].wire.is_none(), "Bedeutungs-Ebene ohne wire");
    assert_eq!(ev[0].op_id, ev[1].op_id);
    assert_eq!(ev[0].decision_id, ev[1].decision_id);
    assert_eq!(ev[2].outcome, Outcome::SkippedUnchanged);
    // Keepalive schreibt auch unverändert.
    let mut k = intent("inverter", "gridSetpointW", -40.0, "negative_price_protection");
    k.kind = Kind::Keepalive;
    assert_eq!(send(&h.gate, k).await.outcome, Outcome::Ok);
}

#[tokio::test]
async fn neutralwert_richtlinie_nie() {
    let h = Harness::with_extra(|p| {
        let mut x = p.get("heater", "powerW").cloned().expect("heater");
        x.neutral = NeutralPolicy::Never;
        p.insert("heater", "powerW", x);
    });
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await;
    let n = h.sink.writes().len();
    h.gate.enter_halt("api", tick(1)).await;
    assert_eq!(h.sink.writes().len(), n);
    let _ = EngValue::Bool(true);
}

#[tokio::test]
async fn abgelaufene_absicht_geht_nicht_raus() {
    let h = Harness::new();
    let mut i = intent("inverter", "gridSetpointW", -500.0, "rule:r1");
    i.valid_until_ms = Some(h.clock.now_ms() - 1);
    assert_eq!(send(&h.gate, i).await.outcome, Outcome::BlockedGate);
    assert_eq!(h.events().last().and_then(|e| e.detail.clone()).as_deref(), Some("expired"));
    let mut j = intent("inverter", "gridSetpointW", -500.0, "rule:r1");
    j.valid_until_ms = Some(h.clock.now_ms() + 4000);
    assert_eq!(send(&h.gate, j).await.outcome, Outcome::Ok);
    assert_eq!(h.sink.writes().last().and_then(|w| w.remaining_ms), Some(4000), "Restfrist an den Transport");
    assert_eq!(h.sink.attempts(), 1);
}
