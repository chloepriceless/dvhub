//! Nur-Lesen, Schatten, Freigabestufen (read-only-guard.test.js-Absicht auf Tor-Ebene).

mod common;
use common::*;
use dvhub_gate::{ReadBack, TargetClass};
use dvhub_record::write::{Mode, Outcome};

#[tokio::test]
async fn nur_lesen_blockiert_alles_und_protokolliert() {
    let h = Harness::build(|s| s.read_only = true, |_| {});
    for (d, p, v) in [("inverter", "gridSetpointW", -100.0), ("wallbox", "currentA", 10.0), ("heater", "powerW", 500.0)] {
        assert_eq!(send(&h.gate, intent(d, p, v, "rule:x")).await.outcome, Outcome::BlockedReadonly);
    }
    assert_eq!(h.sink.attempts(), 0, "nichts geht raus");
    assert_eq!(h.events().len(), 3);
    assert!(h.events().iter().all(|e| e.outcome == Outcome::BlockedReadonly && e.state_flags.read_only));
    // Auch die Not-Halt-Neutralisierung geht im Nur-Lesen nicht raus.
    h.gate.enter_halt("api", tick(1)).await;
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn schatten_schreibt_nie_rechnet_aber_mit() {
    let h = Harness::build(|s| s.mode = Mode::Shadow, |_| {});
    h.sink.set_readback("heater", "powerW", ReadBack::Value(dvhub_record::write::EngValue::Number(2000.0)));
    assert_eq!(send(&h.gate, intent("heater", "powerW", 2000.0, "pv_surplus")).await.outcome, Outcome::ShadowSuppressed);
    assert_eq!(send(&h.gate, intent("inverter", "gridSetpointW", -500.0, "rule:r")).await.outcome, Outcome::ShadowSuppressed);
    let r = h.gate.enter_halt("api", tick(2)).await;
    assert_eq!(h.sink.attempts(), 0, "Schatten schreibt nie, auch nicht beim Not-Halt");
    let x = r.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!(x.outcome, Outcome::ShadowSuppressed, "würde neutralisieren – vergleichbar mit Node");
    assert!(h.events().iter().all(|e| e.mode == Mode::Shadow));
}

#[tokio::test]
async fn freigabestufen_je_zielklasse() {
    let h = Harness::build(
        |s| {
            s.released.clear();
            s.released.insert(TargetClass::Heater);
        },
        |_| {},
    );
    assert_eq!(send(&h.gate, intent("heater", "powerW", 500.0, "pv_surplus")).await.outcome, Outcome::Ok);
    assert_eq!(send(&h.gate, intent("inverter", "gridSetpointW", -100.0, "rule:x")).await.outcome, Outcome::BlockedGate);
    assert_eq!(send(&h.gate, intent("wallbox", "currentA", 10.0, "eos_optimization")).await.outcome, Outcome::BlockedGate);
    assert_eq!(send(&h.gate, intent("inverter", "x", 1.0, "rule:x")).await.outcome, Outcome::BlockedGate);
    // Ein nie gemeldetes Gerät ist `setupIncomplete` (Vorprüfung 4 vor 5, Node gate-order@8c0f34ea).
    assert_eq!(send(&h.gate, intent("unbekannt", "x", 1.0, "rule:x")).await.outcome, Outcome::BlockedGate);
    let d: Vec<_> = h.events().iter().filter(|e| e.outcome == Outcome::BlockedGate).map(|e| e.detail.clone()).collect();
    assert_eq!(
        d,
        vec![
            Some("stage_not_released".into()),
            Some("stage_not_released".into()),
            Some("unknown_target".into()),
            Some("setup_incomplete".into())
        ]
    );
    assert_eq!(h.sink.attempts(), 1);
}

#[tokio::test]
async fn ziel_pruefungen_vor_dem_draht() {
    // Adresse 0, abgeschaltetes Ziel, Bereichsüberschreitung → nie auf den Draht.
    let h = Harness::with_extra(|p| {
        let mut x = p.get("inverter", "chargeCurrentA").cloned().expect("cc");
        if let Some(w) = x.write.as_mut() {
            w.address = Some(0);
        }
        p.insert("inverter", "chargeCurrentA", x);
        let mut y = p.get("inverter", "minSocPct").cloned().expect("ms");
        if let Some(w) = y.write.as_mut() {
            w.enabled = false;
        }
        p.insert("inverter", "minSocPct", y);
    });
    assert_eq!(send(&h.gate, intent("inverter", "chargeCurrentA", 10.0, "rule:x")).await.outcome, Outcome::BlockedGate);
    assert_eq!(send(&h.gate, intent("inverter", "minSocPct", 20.0, "rule:x")).await.outcome, Outcome::BlockedGate);
    assert_eq!(send(&h.gate, intent("inverter", "gridSetpointW", 3.0e9, "rule:x")).await.outcome, Outcome::BlockedGate);
    assert_eq!(h.sink.attempts(), 0);
    let errs: Vec<_> = h.events().iter().map(|e| e.error.clone().unwrap_or_default()).collect();
    assert!(errs[0].contains("unsafe address 0"), "{errs:?}");
    assert!(errs[1].contains("not enabled"), "{errs:?}");
    assert!(errs[2].contains("int32 range exceeded"), "{errs:?}");
}
