//! Ports, die `dvhub-ops` setzt (Koordinator 08.12.): `alert_push` (Uptime-Kuma-Puls als Dienst `monitoring`, Node
//! `ctx.monitoringAlertPush(status, msg, { clears })`) und `request_tracker` (Node `trackRequest`, Dienst `ops`).

use async_trait::async_trait;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_ops::monitoring::Heartbeat;
use dvhub_ops::notifications::{OutPost, Poster};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Cap(Mutex<Vec<String>>);
#[async_trait]
impl Poster for Cap {
    async fn post(&self, p: OutPost) -> Result<(u16, String), String> {
        self.0.lock().expect("l").push(p.url);
        Ok((200, String::new()))
    }
}

fn mk(cfg: Value) -> Ctx {
    let mut l = dvhub_core::empty_config("/x/config.json");
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests("/x"))
}

async fn settle() {
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}

#[tokio::test]
async fn alarm_puls_mit_clears() {
    let ctx = mk(json!({ "monitoring": { "pushUrl": "https://kuma.example.com/api/push/abc" } }));
    let v = ctx.state.writer(Slice::Victron).expect("v");
    v.set(json!({ "soc": 55, "freeze": { "active": true, "since": "t0" } }));
    let cap = Arc::new(Cap::default());
    let hb = Heartbeat::new(ctx.clone(), cap.clone(), "1.1.0".into());
    hb.restart();
    ctx.ports.alert_push.install(hb.clone());
    let push = ctx.ports.alert_push.get();
    // Einfrier-Alarm läuft: „up“ wird zu „down“ …
    push.alert_push("up", "Entwarnung", None);
    settle().await;
    // … außer der Einfrier-Wächter hebt gerade selbst auf.
    push.alert_push("up", "Entwarnung", Some(json!({ "clears": "freeze" })));
    settle().await;
    push.alert_push("down", "Alarm", None);
    settle().await;
    hb.stop();
    let urls = cap.0.lock().expect("l").clone();
    assert_eq!(urls.len(), 3, "{urls:?}");
    assert!(urls[0].contains("status=down") && urls[0].contains("eingefroren"), "{}", urls[0]);
    assert!(urls[1].contains("status=up&msg=Entwarnung"), "{}", urls[1]);
    assert!(urls[2].contains("status=down&msg=Alarm"), "{}", urls[2]);
}

#[tokio::test]
async fn dienste_setzen_die_ports() {
    let ctx = mk(json!({}));
    assert!(ctx.ports.request_tracker.get().track("GET", "/api/x", 1).is_none(), "Vorgabe: kein Merker");
    let ops = Arc::new(dvhub_ops::ops_control::OpsDienst::default());
    ops.clone().start(ctx.clone()).await.expect("ops");
    let m = ctx.ports.request_tracker.get().track("GET", "/api/vpn/status", 1_796_724_000_000).expect("Merker");
    let snap = dvhub_ops::memory_watch::snapshot_activity(1_796_724_000_500);
    assert!(snap["requests"].as_array().expect("a").iter().any(|r| r["path"] == "/api/vpn/status"), "{snap}");
    drop(m);
    let snap = dvhub_ops::memory_watch::snapshot_activity(1_796_724_000_500);
    assert!(!snap["requests"].as_array().expect("a").iter().any(|r| r["path"] == "/api/vpn/status"), "{snap}");
    ops.stop().await;

    let mon = Arc::new(dvhub_ops::monitoring::HeartbeatDienst::default());
    mon.clone().start(ctx.clone()).await.expect("monitoring");
    assert!(ctx.ports.config_saved.names().iter().any(|n| n == "monitoring"), "Neuaufsetzen nach dem Speichern");
    // Ohne pushUrl sendet der Alarm nichts (Node: `monitoringHeartbeatSend` null) und wirft nicht.
    ctx.ports.alert_push.get().alert_push("down", "x", None);
    mon.stop().await;
}
