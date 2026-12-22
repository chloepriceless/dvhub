//! Feste Einspeisegrenze als Regelschleife bei Zählerausfall: echter Dienst `FeedInCapService` am echten Kern
//! (Befund „Zählerausfall“). Der Poller behält bei Lesefehlern den letzten Wert, setzt `ok = false` und erneuert
//! den Stempel – die Drosselung bleibt dann stehen (Node `capLoopStep`: `!meterFresh` → letzte Grenze halten).

mod common;

use common::lauf;
use dvhub_core::Service;
use dvhub_core::ports::Telemetry;
use dvhub_types::Clock;
use dvhub_types::telemetry::{LiveSample, LiveSnapshot, SampleSource};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::watch;

struct Live(watch::Sender<Arc<LiveSnapshot>>);
impl Telemetry for Live {
    fn snapshot(&self) -> Arc<LiveSnapshot> {
        self.0.borrow().clone()
    }
    fn subscribe(&self) -> watch::Receiver<Arc<LiveSnapshot>> {
        self.0.subscribe()
    }
}

#[tokio::test]
async fn zaehlerausfall_haelt_die_drosselung() {
    let cfg: Value = json!({
        "victron": {"transport": "modbus"},
        "feedInCap": {"mode": "watts", "watts": 7000},
        "controlWrite": {
            "wMaxLimPct": {"enabled": true, "address": 40242, "scale": 0.01},
            "wMaxLimEna": {"enabled": true, "address": 40246}
        },
        "schedule": {"rules": []},
        "dvControl": {"enabled": false}
    });
    let l = lauf("zaehlerausfall", cfg).await;
    let ctx = l.kern.ctx.clone();
    let live = Arc::new(Live(watch::channel(Arc::new(LiveSnapshot::default())).0));
    ctx.ports.telemetry.install(live.clone());
    Arc::new(dvhub_watch::betrieb::FeedInCapService).start(ctx.clone()).await.expect("Start");
    // Wie der Poller: Scheiben und Proben desselben Takts; `total` > 0 = Bezug.
    let takt = |ok: bool, import: f64, export: f64| {
        let now = l.clock.now_ms();
        l.victron.set(json!({"gridImportW": import, "gridExportW": export, "pvTotalW": 7000}));
        l.meter.set(json!({"ok": ok, "updatedAt": now, "grid_total_w": import - export}));
        let mut s = (**live.0.borrow()).clone();
        s.apply(LiveSample {
            series: "grid_total_w".into(),
            ts_ms: now,
            mono: l.clock.mono(),
            value: Some(import - export),
            unit: None,
            source: SampleSource::LocalPoll,
            stale: !ok,
        });
        live.0.send_replace(Arc::new(s));
    };
    let pct = || l.spur.take().into_iter().filter(|w| w.0 == "wMaxLimPct").map(|w| w.1).collect::<Vec<_>>();
    takt(true, 0.0, 9000.0);
    l.kern.feed_in_cap_tick().await;
    l.clock.advance(5000);
    takt(true, 500.0, 0.0);
    l.kern.feed_in_cap_tick().await;
    let vorher = *pct().last().expect("Drosselung aktiv");
    for _ in 0..30 {
        l.clock.advance(5000);
        takt(false, 500.0, 0.0);
        l.kern.feed_in_cap_tick().await;
    }
    assert!(pct().iter().all(|p| *p == vorher), "bei ok=false darf die Drosselung nicht gelockert werden");
    assert!(l.kern.ctx.events.recent(1000).iter().all(|e| e.event != "feed_in_cap_loop_off"), "Drosselung darf nicht enden");
    // Zähler wieder da: es wird weiter geregelt.
    l.clock.advance(5000);
    takt(true, 500.0, 0.0);
    l.kern.feed_in_cap_tick().await;
    assert!(pct().iter().any(|p| *p > vorher));
}
