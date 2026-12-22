//! Befunde der Codex-Gegenprüfung zu 76df4b1 als Tests (gegen 76df4b1/55fffb7 rot).

mod common;
use common::*;
use dvhub_gate::ReadBack;
use dvhub_record::write::{Mode, Outcome};

#[tokio::test]
async fn p1_unveraendert_auf_kodiertem_wert_nicht_mit_toleranz() {
    let h = Harness::new();
    assert_eq!(send(&h.gate, intent("inverter", "dvFeedInLimitW", 4300.0, "dv_luox")).await.outcome, Outcome::Ok);
    assert_eq!(send(&h.gate, intent("inverter", "dvFeedInLimitW", 4200.0, "dv_luox")).await.outcome, Outcome::Ok, "43 → 42 muss raus");
    let w: Vec<_> = h.sink.writes().iter().filter_map(|w| w.wire.values.clone()).collect();
    assert_eq!(w, vec![vec![43], vec![42]]);
    // Gleiches Register (4250 W wird auf 4200 abgerundet) ist dagegen unverändert.
    assert_eq!(send(&h.gate, intent("inverter", "dvFeedInLimitW", 4250.0, "dv_luox")).await.outcome, Outcome::SkippedUnchanged);
}

#[tokio::test]
async fn p1_aufheben_und_eintritt_ueberholen_sich_nicht() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("heater", "powerW", 2000.0, "pv_surplus")).await.outcome });
    h.sink.wait_pending(1).await;
    let g1 = h.gate.clone();
    let resume = tokio::spawn(async move { g1.resume("api").await });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let g2 = h.gate.clone();
    let halt = tokio::spawn(async move { g2.enter_halt("api", tick(1)).await });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    h.sink.hold_writes(false);
    w.await.expect("join");
    resume.await.expect("join");
    halt.await.expect("join");
    assert!(h.gate.is_halted(), "der spätere Not-Halt muss gelten");
    assert!(h.gate.halt_info().await.is_some());
    assert_eq!(send(&h.gate, intent("heater", "powerW", 1000.0, "pv_surplus")).await.outcome, Outcome::BlockedNothalt);
}

#[tokio::test]
async fn p1_abgebrochener_write_zaehlt_als_womoeglich_angekommen() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("heater", "powerW", 3000.0, "pv_surplus")).await.outcome });
    h.sink.wait_pending(1).await;
    w.abort(); // Aufrufer bricht ab, nachdem der Befehl unterwegs ist
    let _ = w.await;
    h.sink.hold_writes(false);
    let n = h.sink.attempts();
    let r = h.gate.enter_halt("api", tick(2)).await;
    let x = r.results.iter().find(|x| x.point == "powerW").expect("heater");
    assert_eq!(x.outcome, Outcome::Ok, "{x:?}");
    assert_eq!(h.sink.attempts(), n + 1, "Neutralisierung gesendet");
}

#[tokio::test]
async fn p1_abgebrochener_not_halt_wird_fortgesetzt_nicht_vergessen() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    h.sink.set_readback("wallbox", "currentA", ReadBack::Unsupported);
    send(&h.gate, intent("heater", "powerW", 3000.0, "pv_surplus")).await;
    send(&h.gate, intent("wallbox", "currentA", 16.0, "eos_optimization")).await;
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let halt = tokio::spawn(async move { g.enter_halt("api", tick(3)).await });
    h.sink.wait_pending(1).await; // Heizstab-Neutralisierung läuft
    halt.abort();
    let _ = halt.await;
    h.sink.hold_writes(false);
    assert!(h.gate.is_halted());
    let r = h.gate.enter_halt("api", tick(4)).await;
    let wb = r.results.iter().find(|x| x.point == "currentA").expect("wallbox fortgesetzt");
    assert_eq!(wb.outcome, Outcome::Ok);
    assert!(r.results.iter().all(|x| x.point != "powerW"), "Heizstab nicht ein zweites Mal");
    let again = h.gate.enter_halt("api", tick(5)).await;
    assert!(again.already_halted && again.results.is_empty());
}

#[tokio::test]
async fn p2_besitz_auf_kodiertem_wert_2704() {
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    send(&h.gate, intent("inverter", "maxDischargeW", 1.0, "peak_shaving")).await; // → Register 0 = Sperre
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(0.0)));
    h.gate.enter_halt("api", tick(1)).await;
    let last = h.sink.writes().last().cloned().expect("write");
    assert_eq!((last.point.as_str(), last.value.clone()), ("maxDischargeW", num(24000.0)), "Sperre aufgehoben");
}

#[tokio::test]
async fn p2_widerlegter_besitz_wird_verworfen() {
    let h = Harness::new();
    send(&h.gate, intent("wallbox", "currentA", 16.0, "eos_optimization")).await;
    h.sink.set_readback("wallbox", "currentA", ReadBack::Value(num(0.0))); // von außen gestoppt
    h.gate.enter_halt("api", tick(1)).await;
    assert!(h.gate.resume("api").await);
    assert_eq!(send(&h.gate, intent("wallbox", "currentA", 16.0, "eos_optimization")).await.outcome, Outcome::Ok, "nicht „unverändert“");
}

#[tokio::test]
async fn p2_schatten_merkt_ausgangswert_und_gibt_besitz_ab() {
    let h = Harness::build(|s| s.mode = Mode::Shadow, |_| {});
    // (Bis 20.11. an minSocPct geprüft; der ist seit H-8 `never` – jetzt die Entladegrenze 2704.)
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    h.sink.set_readback("heater", "powerW", ReadBack::Value(num(2000.0)));
    send(&h.gate, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await;
    send(&h.gate, intent("heater", "powerW", 2000.0, "pv_surplus")).await;
    let r = h.gate.enter_halt("api", tick(1)).await;
    let ms = r.results.iter().find(|x| x.point == "maxDischargeW").expect("2704");
    assert_eq!(ms.outcome, Outcome::ShadowSuppressed, "würde 24 000 W zurückstellen: {ms:?}");
    assert!(h.gate.resume("api").await);
    assert_eq!(
        send(&h.gate, intent("heater", "powerW", 2000.0, "pv_surplus")).await.outcome,
        Outcome::ShadowSuppressed,
        "nicht „unverändert“"
    );
    assert_eq!(h.sink.attempts(), 0);
}
