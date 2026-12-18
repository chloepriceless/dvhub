//! Not-Halt-Rücknahme genau einmal durchs echte Tor (sicherheitsrelevant).
//! Node `control-commands.js:229` `eosEvccBridge.emergencyStop()`: einmal beim Not-Halt-Eintritt, danach nichts.

use dvhub_core::Ctx;
use dvhub_core::gate::{GateHandle, LegacyRun};
use dvhub_core::halt_release::{current, run_once};
use dvhub_gate::{
    Action, EventOut, NeutralPolicy, PointPolicy, Policies, RawCall, ReadBack, ReleaseState, Settings, Sink, SinkAck, SinkError,
    TargetClass, WireOp,
};
use dvhub_record::write::{EngValue, Kind, Loop, Outcome, TargetKind, Tick, Wire};
use dvhub_types::FakeClock;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Leer;
impl EventOut for Leer {
    fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
}
struct KeineSenke;
impl Sink for KeineSenke {
    async fn write(&self, _: &WireOp) -> Result<(), SinkError> {
        Err(SinkError::NotSent("keine".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
}

fn pol(neutral: NeutralPolicy) -> PointPolicy {
    PointPolicy {
        class: TargetClass::Wallbox,
        resource: "wallboxCharge".into(),
        order: dvhub_gate::DEFAULT_ORDER,
        neutral,
        tolerance: 0.5,
        unit: None,
        target_kind: TargetKind::Http,
        write: None,
        floor: false,
    }
}

fn op(point: &str, action: Action) -> dvhub_gate::GateOp {
    dvhub_gate::GateOp {
        device: "wallbox".into(),
        point: point.into(),
        value: EngValue::Text("off".into()),
        requested: None,
        source: "evccBridge".into(),
        kind: Kind::Write,
        action,
        lease: None,
        constraints: dvhub_gate::ConstraintSet::default(),
        valid_until_ms: None,
        tick: Tick { loop_: Loop::Event, seq: 1 },
        step: 0,
        rule_id: None,
        confirmed_by: None,
    }
}

fn call(n: &Arc<AtomicUsize>) -> RawCall {
    let n = n.clone();
    RawCall {
        kind: TargetKind::Http,
        wire: Wire { url: Some("http://192.0.2.40/api/loadpoints/1/mode/off".into()), ..Wire::default() },
        send: Box::new(move || -> dvhub_gate::sinks::BoxFut<'static, Result<SinkAck, SinkError>> {
            Box::pin(async move {
                n.fetch_add(1, Ordering::SeqCst);
                Ok(SinkAck::acked())
            })
        }),
    }
}

/// So reicht der Schreibweg des Geräts (`dvhub-devices`) die Rücknahme ein: Lauf aus dem Bereich, `haltNeutralize`.
async fn senden(g: &GateHandle, point: &str, n: &Arc<AtomicUsize>) -> Outcome {
    let run: Option<LegacyRun> = current("wallbox");
    g.submit_raw(op(point, Action::HaltNeutralize), call(n), run.as_ref()).await.outcome
}

#[tokio::test]
async fn ruecknahme_genau_einmal_je_not_halt() {
    let clock = FakeClock::new(1_765_000_000_000);
    let mut p = Policies::default();
    // `dvhub-devices`: Wallbox-Punkte „Grundzustand = Stand vor DVhub“ (nicht `never`, sonst sperrt das Tor auch die Rücknahme).
    p.insert("wallbox", "mode", pol(NeutralPolicy::RestoreBefore { fallback: None }));
    p.insert("wallbox", "phases", pol(NeutralPolicy::Never));
    let settings = Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [TargetClass::Wallbox].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let g: GateHandle = Arc::new(dvhub_gate::Gate::new(KeineSenke, clock.clone(), Arc::new(Leer), settings, p));
    g.set_release("wallbox", ReleaseState::Open);
    let mut ctx =
        Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests("/x"));
    ctx.gate = g.clone();
    let n = Arc::new(AtomicUsize::new(0));
    let gelaufen = Arc::new(AtomicUsize::new(0));
    let ruecknahme = |g: GateHandle, n: Arc<AtomicUsize>, gelaufen: Arc<AtomicUsize>| async move {
        gelaufen.fetch_add(1, Ordering::SeqCst);
        assert!(current("victron").is_none(), "Lauf nur für das eigene Gerät");
        let o = senden(&g, "mode", &n).await;
        let never = senden(&g, "phases", &n).await;
        json!({"ok": o == Outcome::Ok, "mode": format!("{o:?}"), "phases": format!("{never:?}")})
    };

    // Ohne Not-Halt: keine Rücknahme (nichts zurückzunehmen, „haltNeutralize“ ohne Literal wäre ohnehin gesperrt).
    let r = run_once(&ctx, "wallbox", "evccEmergencyStop", ruecknahme(g.clone(), n.clone(), gelaufen.clone())).await;
    assert_eq!(r["skipped"], json!("not_halted"), "{r}");
    assert_eq!(gelaufen.load(Ordering::SeqCst), 0);

    assert!(!g.enter_halt("test", Tick { loop_: Loop::Event, seq: 2 }).await.already_halted);
    // Außerhalb des Bereichs: weder Rücknahme noch Befehl.
    assert!(current("wallbox").is_none());
    assert_ne!(senden(&g, "mode", &n).await, Outcome::Ok);
    let cmd = g.submit_raw(op("mode", Action::Command), call(&n), None).await;
    assert_eq!(cmd.outcome, Outcome::BlockedNothalt);
    assert_eq!(n.load(Ordering::SeqCst), 0, "im Not-Halt ohne Rücknahme-Lauf nichts auf dem Draht");

    // Die eine Rücknahme: geht durchs Tor; `never`-Punkte bleiben gesperrt (H-8).
    let r = run_once(&ctx, "wallbox", "evccEmergencyStop", ruecknahme(g.clone(), n.clone(), gelaufen.clone())).await;
    assert_eq!(r["mode"], json!("Ok"), "{r}");
    assert_eq!(r["phases"], json!("SkippedNotOwned"), "{r}");
    assert_eq!(n.load(Ordering::SeqCst), 1);

    // Danach nichts mehr: zweiter Aufruf im selben Not-Halt läuft nicht, späte Absichten ohne Lauf sind gesperrt.
    let r = run_once(&ctx, "wallbox", "evccEmergencyStop", ruecknahme(g.clone(), n.clone(), gelaufen.clone())).await;
    assert_eq!(r["skipped"], json!("halt_release_used"), "{r}");
    assert_eq!(gelaufen.load(Ordering::SeqCst), 1);
    assert_ne!(senden(&g, "mode", &n).await, Outcome::Ok);
    // Auch eine neue Task (ohne Bereich) bekommt keinen Lauf.
    let g2 = g.clone();
    let n2 = n.clone();
    let spaet = run_once(&ctx, "wallbox", "x", async move {
        let o = tokio::spawn(async move { senden(&g2, "mode", &n2).await }).await.expect("task");
        json!({"mode": format!("{o:?}")})
    })
    .await;
    assert_eq!(spaet, json!({"ok": true, "skipped": "halt_release_used"}));
    assert_eq!(n.load(Ordering::SeqCst), 1);

    // Neuer Not-Halt (anderer Beginn): wieder genau eine Rücknahme.
    assert!(g.resume("test").await);
    clock.advance(60_000);
    assert!(!g.enter_halt("test", Tick { loop_: Loop::Event, seq: 3 }).await.already_halted);
    let r = run_once(&ctx, "wallbox", "evccEmergencyStop", ruecknahme(g.clone(), n.clone(), gelaufen.clone())).await;
    assert_eq!(r["mode"], json!("Ok"), "{r}");
    assert_eq!(n.load(Ordering::SeqCst), 2);
}

/// 02 P1: nach Aufheben und Zurückstellen der Uhr beginnt ein zweiter Not-Halt mit demselben Zeitstempel – er ist trotzdem
/// ein neuer und bekommt seine eine Rücknahme.
#[tokio::test]
async fn zweiter_not_halt_mit_gleichem_zeitstempel_nimmt_wieder_zurueck() {
    let clock = FakeClock::new(1_765_000_000_000);
    let settings = Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [TargetClass::Wallbox].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let g: GateHandle = Arc::new(dvhub_gate::Gate::new(KeineSenke, clock.clone(), Arc::new(Leer), settings, Policies::default()));
    let mut ctx =
        Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests("/x"));
    ctx.gate = g.clone();
    for runde in 1..=2 {
        g.enter_halt("test", Tick { loop_: Loop::Event, seq: runde }).await;
        assert_eq!(g.halt_info().await.map(|h| h.at_ms), Some(1_765_000_000_000));
        let r = run_once(&ctx, "mypv-h1", "mypv_emergency_stop", async { json!({"gelaufen": true}) }).await;
        assert_eq!(r, json!({"gelaufen": true}), "Runde {runde}");
        let r = run_once(&ctx, "mypv-h1", "mypv_emergency_stop", async { json!({"gelaufen": true}) }).await;
        assert_eq!(r, dvhub_core::halt_release::already_released(), "Runde {runde}");
        assert!(g.resume("test").await);
    }
}
