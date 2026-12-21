//! Zweite Codex-Runde (55fffb7, 2f2a6a1) als Tests – gegen den Stand davor rot.

mod common;
use common::*;
use dvhub_gate::ReadBack;
use dvhub_record::write::Outcome;
use dvhub_types::Clock;

#[tokio::test]
async fn not_halt_waehrend_erster_ruecklesung_verhindert_den_write() {
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    h.sink.hold_readbacks(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await.outcome });
    h.sink.wait_readback().await; // erste Rücklesung (Ausgangswert) läuft
    let g2 = h.gate.clone();
    let halt = tokio::spawn(async move { g2.enter_halt("api", tick(1)).await });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    h.sink.hold_readbacks(false);
    assert_eq!(w.await.expect("join"), Outcome::BlockedNothalt);
    halt.await.expect("join");
    assert_eq!(h.sink.attempts(), 0, "kein Write nach dem Not-Halt");
}

#[tokio::test]
async fn ruecklesezeit_verlaengert_die_frist_nicht() {
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    h.sink.hold_readbacks(true);
    let mut i = intent("inverter", "maxDischargeW", 0.0, "peak_shaving");
    i.valid_until_ms = Some(h.clock.now_ms() + 50);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, i).await.outcome });
    h.sink.wait_readback().await;
    h.clock.advance(200); // Rücklesung dauert 200 ms
    h.sink.hold_readbacks(false);
    assert_eq!(w.await.expect("join"), Outcome::BlockedGate);
    assert_eq!(h.events().last().and_then(|e| e.detail.clone()).as_deref(), Some("expired"));
    assert_eq!(h.sink.attempts(), 0);
}

#[tokio::test]
async fn zweiter_not_halt_entwertet_die_laufende_neutralisierung_nicht() {
    let h = Harness::new();
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    send(&h.gate, intent("heater", "powerW", 2000.0, "pv_surplus")).await;
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let first = tokio::spawn(async move { g.enter_halt("api", tick(1)).await });
    h.sink.wait_pending(1).await; // Neutralisierung unterwegs
    let g2 = h.gate.clone();
    let second = tokio::spawn(async move { g2.enter_halt("mqtt", tick(2)).await });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    h.sink.hold_writes(false);
    let r = first.await.expect("join");
    second.await.expect("join");
    assert_eq!(h.sink.fences(), 1, "nur der Übergang entwertet");
    assert_eq!(r.results.iter().find(|x| x.point == "powerW").map(|x| x.outcome), Some(Outcome::Ok));
}

#[tokio::test]
async fn not_halt_wird_sofort_gespeichert_auch_wenn_ein_write_haengt() {
    let dir = tempdir();
    let path = dir.join("control_state.json");
    let h = Harness::with_state(&path);
    h.sink.set_readback("heater", "powerW", ReadBack::Unsupported);
    h.sink.hold_writes(true);
    let g = h.gate.clone();
    let w = tokio::spawn(async move { send(&g, intent("heater", "powerW", 2000.0, "pv_surplus")).await.outcome });
    h.sink.wait_pending(1).await;
    let g2 = h.gate.clone();
    let halt = tokio::spawn(async move { g2.enter_halt("api", tick(1)).await });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("datei")).expect("json");
    assert_eq!(v["discretionaryWritesPaused"], true, "gespeichert, bevor der hängende Write fertig ist");
    halt.abort();
    let _ = halt.await;
    h.sink.hold_writes(false);
    w.await.expect("join");
    assert!(h.gate.is_halted());
    assert!(h.gate.resume("api").await, "abgebrochener Eintritt lässt sich aufheben");
}

#[tokio::test]
async fn codex_14a9f6c_neues_ziel_verwirft_alten_besitz() {
    let h = Harness::new();
    assert_eq!(send(&h.gate, intent("inverter", "gridSetpointW", -800.0, "rule:r1")).await.outcome, Outcome::Ok);
    let mut p = victron_policies();
    let mut x = p.get("inverter", "gridSetpointW").cloned().expect("pol");
    if let Some(w) = x.write.as_mut() {
        w.conn.host = Some("192.0.2.99".into()); // anderes Gerät
    }
    p.insert("inverter", "gridSetpointW", x);
    h.gate.set_policies(p).await;
    assert_eq!(
        send(&h.gate, intent("inverter", "gridSetpointW", -800.0, "rule:r1")).await.outcome,
        Outcome::Ok,
        "neues Gerät bekommt den Befehl"
    );
    assert_eq!(h.sink.writes().last().and_then(|w| w.wire.host.clone()).as_deref(), Some("192.0.2.99"));
    // Unverändertes Ziel behält den Besitz (sonst wieder „unverändert“ verloren).
    h.gate
        .set_policies({
            let mut p = victron_policies();
            let mut x = p.get("inverter", "gridSetpointW").cloned().expect("pol");
            if let Some(w) = x.write.as_mut() {
                w.conn.host = Some("192.0.2.99".into());
            }
            p.insert("inverter", "gridSetpointW", x);
            p
        })
        .await;
    assert_eq!(send(&h.gate, intent("inverter", "gridSetpointW", -800.0, "rule:r1")).await.outcome, Outcome::SkippedUnchanged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_14a9f6c_ueberlappende_saves_hinterlassen_gueltigen_endzustand() {
    let dir = tempdir();
    let path = dir.join("control_state.json");
    for _ in 0..30 {
        let h = Harness::with_state(&path);
        let (a, b) = (h.gate.clone(), h.gate.clone());
        let t1 = tokio::spawn(async move { a.enter_halt("api", tick(1)).await });
        let t2 = tokio::spawn(async move { b.resume("api").await });
        let _ = t1.await;
        let _ = t2.await;
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("datei")).expect("json");
        assert_eq!(v["discretionaryWritesPaused"].as_bool(), Some(h.gate.is_halted()), "Datei = Zustand");
        assert!(!dir.join("control_state.json.tmp").exists());
        let _ = std::fs::remove_file(&path);
    }
}
