//! Wechselt die zweite Victron-Anlage zwischen steuerbar und nicht steuerbar, gleicht DVhub erst das Akku-Modell mit
//! EOS ab und plant NUR bei Erfolg neu; Fehlschlag → nach 60 s erneut, höchstens 3 Wiederholungen, ein neuer Wechsel
//! ersetzt einen laufenden Versuch (Node `createEosResyncOnAvailability`, services/multi-gx/index.js:65, server.js:1847).

use async_trait::async_trait;
use dvhub_core::ports::{EosConfigSync, EosReplan};
use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_grid::mg_dienst::EosResync;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Antwortet der Reihe nach (letzte Antwort bleibt), zählt die Aufrufe.
struct Sync(Mutex<Vec<Value>>, AtomicUsize);

#[async_trait]
impl EosConfigSync for Sync {
    async fn sync(&self) -> Value {
        let n = self.1.fetch_add(1, Ordering::SeqCst);
        let l = self.0.lock().expect("lock");
        l[n.min(l.len() - 1)].clone()
    }
}

#[derive(Default)]
struct Replan(Mutex<Vec<String>>);

impl EosReplan for Replan {
    fn request_replan(&self, reason: &str) {
        self.0.lock().expect("lock").push(reason.into());
    }
}

fn ctx() -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-mg-resync-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(SystemClock), Paths::for_tests(&dir))
}

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
    }
}

fn fail() -> Value {
    json!({"ok": false, "errors": {"x": "kaputt"}})
}

fn failed_logs(c: &Ctx) -> Vec<Value> {
    c.events.recent(100).into_iter().filter(|e| e.event == "multi_gx_eos_resync_failed").map(|e| e.details).collect()
}

#[tokio::test(start_paused = true)]
async fn abgleich_ok_plant_sofort_neu() {
    let c = ctx();
    let (s, r) = (Arc::new(Sync(Mutex::new(vec![json!({"ok": true})]), AtomicUsize::new(0))), Arc::new(Replan::default()));
    c.ports.eos_config_sync.install(s.clone());
    c.ports.eos_replan.install(r.clone());
    let rs = EosResync::new();
    rs.trigger(&c, true);
    settle().await;
    rs.trigger(&c, false);
    settle().await;
    assert_eq!(*r.0.lock().expect("lock"), vec!["multi_gx_online", "multi_gx_offline"]);
    assert_eq!(s.1.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn fehlschlag_wiederholt_nach_60_s_und_plant_erst_nach_erfolg() {
    let c = ctx();
    let (s, r) = (Arc::new(Sync(Mutex::new(vec![fail(), fail(), json!({"ok": true})]), AtomicUsize::new(0))), Arc::new(Replan::default()));
    c.ports.eos_config_sync.install(s.clone());
    c.ports.eos_replan.install(r.clone());
    EosResync::new().trigger(&c, true);
    settle().await;
    assert_eq!(s.1.load(Ordering::SeqCst), 1);
    assert!(r.0.lock().expect("lock").is_empty(), "nach Fehlschlag keine Neuplanung");
    assert_eq!(failed_logs(&c), vec![json!({"included": true, "retry": 0, "errors": {"x": "kaputt"}})]);
    tokio::time::sleep(Duration::from_secs(59)).await;
    settle().await;
    assert_eq!(s.1.load(Ordering::SeqCst), 1, "erst nach 60 s");
    tokio::time::sleep(Duration::from_secs(2)).await;
    settle().await;
    assert_eq!(s.1.load(Ordering::SeqCst), 2);
    tokio::time::sleep(Duration::from_secs(61)).await;
    settle().await;
    assert_eq!(s.1.load(Ordering::SeqCst), 3);
    assert_eq!(*r.0.lock().expect("lock"), vec!["multi_gx_online"]);
    assert_eq!(failed_logs(&c).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn nach_drei_wiederholungen_ist_schluss_ohne_neuplanung() {
    let c = ctx();
    let (s, r) = (Arc::new(Sync(Mutex::new(vec![fail()]), AtomicUsize::new(0))), Arc::new(Replan::default()));
    c.ports.eos_config_sync.install(s.clone());
    c.ports.eos_replan.install(r.clone());
    EosResync::new().trigger(&c, false);
    for _ in 0..6 {
        settle().await;
        tokio::time::sleep(Duration::from_secs(61)).await;
    }
    settle().await;
    assert_eq!(s.1.load(Ordering::SeqCst), 4, "1 Versuch + 3 Wiederholungen");
    assert!(r.0.lock().expect("lock").is_empty());
    assert_eq!(failed_logs(&c).iter().map(|l| l["retry"].clone()).collect::<Vec<_>>(), vec![json!(0), json!(1), json!(2), json!(3)]);
}

#[tokio::test(start_paused = true)]
async fn neuer_wechsel_ersetzt_laufenden_versuch() {
    let c = ctx();
    let (s, r) = (Arc::new(Sync(Mutex::new(vec![fail(), json!({"ok": true})]), AtomicUsize::new(0))), Arc::new(Replan::default()));
    c.ports.eos_config_sync.install(s.clone());
    c.ports.eos_replan.install(r.clone());
    let rs = EosResync::new();
    rs.trigger(&c, true);
    settle().await;
    rs.trigger(&c, false); // ersetzt die Wiederholung des ersten
    settle().await;
    tokio::time::sleep(Duration::from_secs(130)).await;
    settle().await;
    assert_eq!(*r.0.lock().expect("lock"), vec!["multi_gx_offline"], "die alte Wiederholung läuft nicht mehr");
    assert_eq!(s.1.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn ohne_abgleich_gilt_ok_wie_node() {
    // Node server.js:1847: `ctx.eosConfigSync ? sync() : { ok: true }`.
    let c = ctx();
    let r = Arc::new(Replan::default());
    c.ports.eos_replan.install(r.clone());
    EosResync::new().trigger(&c, true);
    settle().await;
    assert_eq!(*r.0.lock().expect("lock"), vec!["multi_gx_online"]);
}
