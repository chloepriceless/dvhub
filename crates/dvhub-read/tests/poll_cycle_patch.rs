//! (sicherheitsrelevant): die Felder der Wächter (`PollCycleListener::state_patch`) liegen schon
//! im **selben** Takt in den Scheiben `victron`/`meter` – wie Node `polling.js:1770` „NACH allen Reads, VOR dem
//! Snapshot“. Sonst sähe der Kern `victron.freeze` einen Takt zu spät (Entlade-Boden bei eingefrorenen Werten).
//!
//! Gegenprobe: legt der Poller die Felder erst nach dem Veröffentlichen auf (oder gar nicht), fehlt `freeze` im ersten
//! veröffentlichten Stand, und die Prüfung in `after_poll` sieht schon den Stand des eigenen Takts.

use async_trait::async_trait;
use dvhub_core::ports::{PollCycle, PollCycleListener, StatePatch};
use dvhub_core::{Ctx, Service, Slice};
use dvhub_read::victron_gx_devices::SharedReader;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Wächter-Ersatz: zählt die Takte, merkt sich, was beim Aufruf schon veröffentlicht war, und liefert je Takt
/// `victron.freeze = {active, cycle}` sowie `meter.ok = false`.
#[derive(Default)]
struct Waechter {
    cycles: AtomicU64,
    ctx: Mutex<Option<Ctx>>,
    /// Je Takt: `freeze.cycle` des beim `after_poll` schon veröffentlichten Stands (`None` = noch keiner).
    seen_before: Mutex<Vec<(u64, Option<u64>)>>,
}

fn cycle_of(v: &Value) -> Option<u64> {
    v.get("freeze").and_then(|f| f.get("cycle")).and_then(Value::as_u64)
}

#[async_trait]
impl PollCycleListener for Waechter {
    async fn after_poll(&self, _c: &PollCycle) {
        let n = self.cycles.fetch_add(1, Ordering::SeqCst) + 1;
        let published = self.ctx.lock().expect("lock").as_ref().map(|c| c.state.get(Slice::Victron));
        self.seen_before.lock().expect("lock").push((n, published.as_deref().and_then(cycle_of)));
    }
    fn state_patch(&self, _c: &PollCycle) -> Option<StatePatch> {
        let n = self.cycles.load(Ordering::SeqCst);
        let mut p = StatePatch::default();
        p.victron.insert("freeze".into(), json!({ "active": true, "cycle": n }));
        p.meter.insert("ok".into(), json!(false));
        p.meter.insert("error".into(), json!("eingefroren (Test)"));
        Some(p)
    }
}

#[tokio::test]
async fn waechter_felder_liegen_im_selben_takt_in_den_scheiben() {
    let mut cfg = dvhub_core::empty_config("/nicht/da/config.json");
    // Kein Gerät auf Port 9: der Takt läuft trotzdem durch und veröffentlicht (meter/victron mit Fehlern).
    cfg.effective_config = json!({"manufacturer": "victron", "victron": {"host": "127.0.0.1", "port": 9, "unitId": 100}});
    let c = Ctx::for_tests(cfg, Arc::new(dvhub_core::SystemClock), dvhub_core::paths::Paths::for_tests("/tmp/p00-pollpatch"));
    let w = Arc::new(Waechter::default());
    *w.ctx.lock().expect("lock") = Some(c.clone());
    c.ports.poll_cycle.add("test.waechter", w.clone());
    let mut rx = c.state.subscribe(Slice::Victron);
    let svc = Arc::new(dvhub_read::poller_service::PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");

    // Jeder veröffentlichte Victron-Stand trägt das Feld des Wächters – schon der erste.
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while seen.len() < 2 {
        tokio::time::timeout_at(deadline, rx.changed()).await.expect("Takt veröffentlicht").expect("Kanal offen");
        let v = rx.borrow_and_update().clone();
        if v.is_null() {
            continue;
        }
        let n = cycle_of(&v).unwrap_or_else(|| panic!("veröffentlicht ohne Wächter-Feld: {v}"));
        seen.push(n);
    }
    assert_eq!(seen[0], 1, "erster veröffentlichter Stand gehört zum ersten Takt: {seen:?}");
    let meter = c.state.get(Slice::Meter);
    assert_eq!(meter["ok"], json!(false), "meter-Felder des Wächters veröffentlicht: {meter}");
    svc.stop().await;

    // In `after_poll` von Takt n ist höchstens Takt n − 1 veröffentlicht (der Wächter läuft vor dem Veröffentlichen).
    let before = w.seen_before.lock().expect("lock").clone();
    assert!(!before.is_empty());
    for (n, published) in before {
        assert_eq!(published, (n > 1).then(|| n - 1), "Takt {n}: beim Wächter-Aufruf schon veröffentlicht {published:?}");
    }
}
