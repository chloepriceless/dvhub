//! Sperrwechsel des Netzstrom-Zählers (Node server.js `onLockChange`, P04-32): Steuerereignis
//! `grid_share_lock_on|off` (Ziel `battery`, Wert `gridKwh`, Grund `grid_share`, Quelle `runtime`, `meta.sharePct`),
//! danach EOS-Config abgleichen und erst dann neu planen (`grid_share_lock`).

use dvhub_core::ports::{ControlEvent, EosConfigSync, EosReplan, TelemetrySink};
use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_types::telemetry::LiveSample;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Spur(Mutex<Vec<String>>, Mutex<Vec<ControlEvent>>);

impl TelemetrySink for Spur {
    fn push(&self, _samples: &[LiveSample]) {}
    fn push_event(&self, ev: ControlEvent) {
        self.0.lock().expect("spur").push("event".into());
        self.1.lock().expect("spur").push(ev);
    }
}
struct Sync(Arc<Spur>);
#[async_trait::async_trait]
impl EosConfigSync for Sync {
    async fn sync(&self) -> Value {
        tokio::task::yield_now().await;
        self.0.0.lock().expect("spur").push("sync".into());
        Value::Null
    }
}
struct Replan(Arc<Spur>);
impl EosReplan for Replan {
    fn request_replan(&self, reason: &str) {
        self.0.0.lock().expect("spur").push(format!("replan:{reason}"));
    }
}

#[tokio::test]
async fn sperrwechsel_wie_node() {
    let dir = std::env::temp_dir().join(format!("p04-gs-sperre-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(SystemClock), Paths::for_tests(&dir));
    let spur = Arc::new(Spur::default());
    ctx.ports.telemetry_sink.install(spur.clone());
    ctx.ports.eos_config_sync.install(Arc::new(Sync(spur.clone())));
    ctx.ports.eos_replan.install(Arc::new(Replan(spur.clone())));
    dvhub_grid::grid_share::lock_change(&ctx, true, &json!({"gridKwh": 3.25, "sharePct": 41.5}));
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(*spur.0.lock().expect("spur"), ["event", "sync", "replan:grid_share_lock"]);
    let ev = spur.1.lock().expect("spur")[0].clone();
    assert_eq!(
        (ev.event_type.as_str(), ev.target.as_deref(), ev.value_num, ev.reason.as_deref(), ev.source.as_deref(), ev.meta),
        ("grid_share_lock_on", Some("battery"), Some(3.25), Some("grid_share"), Some("runtime"), json!({"sharePct": 41.5}))
    );
    dvhub_grid::grid_share::lock_change(&ctx, false, &json!({}));
    let ev = spur.1.lock().expect("spur")[1].clone();
    assert_eq!((ev.event_type.as_str(), ev.value_num, ev.meta), ("grid_share_lock_off", None, json!({"sharePct": null})));
}
