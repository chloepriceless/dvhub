//! Dienst `mqttCrossCheck`: Client an den Anschluss der Kreuzprobe (`dvhub-watch` `poll_takt::crosscheck()`) – verbinden,
//! abonnieren, Keepalive, Status `connected`, Stopp. Eigenes Testprogramm (der Anschluss ist prozessweit).
//! Der Anschluss wird hier so eingesetzt, wie es der Kern-Port tun soll.

use dvhub_core::{Ctx, Service};
use dvhub_read::crosscheck_client::{CrossCheckConn, CrossCheckPeer, CrossCheckWire, MqttCrossCheckService};
use dvhub_read::mqtt_broker::MiniBroker;
use dvhub_types::FakeClock;
use dvhub_watch::mqtt_crosscheck::{CrossCheckClient, resolve_crosscheck_options};
use dvhub_watch::poll_takt::CrossCheckHandle;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/nicht/da/config.json");
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(1_765_000_000_000)), dvhub_core::paths::Paths::for_tests("/tmp/p05-crosscheck"))
}

struct Wire(Arc<CrossCheckHandle>);
struct Peer(Arc<dyn CrossCheckPeer>);

impl CrossCheckClient for Peer {
    fn connected(&self) -> bool {
        self.0.connected()
    }
    fn subscribe(&self, topics: &[String]) {
        self.0.subscribe(topics);
    }
    fn publish(&self, topic: &str, payload: &[u8]) {
        self.0.publish(topic, payload);
    }
}

impl CrossCheckWire for Wire {
    fn conn(&self, cfg: &Value) -> Option<CrossCheckConn> {
        let o = resolve_crosscheck_options(cfg);
        (o.enabled && !o.portal_id.is_empty() && !o.broker.is_empty()).then_some(CrossCheckConn {
            broker: o.broker,
            username: o.username,
            password: o.password,
            reject_unauthorized: o.reject_unauthorized,
            keepalive_ms: o.keepalive_ms,
        })
    }
    fn on_connect(&self, client: Arc<dyn CrossCheckPeer>) {
        self.0.on_connect(Arc::new(Peer(client)));
    }
    fn on_message(&self, topic: &str, payload: &[u8], retain: bool) {
        self.0.on_message(topic, payload, retain);
    }
    fn on_error(&self, text: &str) {
        self.0.on_error(text, false);
    }
    fn keepalive(&self) {
        self.0.keepalive();
    }
}

fn wire() -> Option<Arc<dyn CrossCheckWire>> {
    dvhub_watch::poll_takt::crosscheck().map(|h| Arc::new(Wire(h)) as Arc<dyn CrossCheckWire>)
}

async fn until(f: impl Fn() -> bool) -> bool {
    for _ in 0..200 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dienst_verbindet_kreuzprobe() {
    let b = MiniBroker::start(0).await.expect("broker");
    let port = b.local_addr().port();
    let mut mo = rumqttc::MqttOptions::new("mithoerer", "127.0.0.1", port);
    mo.set_keep_alive(Duration::from_secs(30));
    let (helper, mut el) = rumqttc::AsyncClient::new(mo, 32);
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s2 = seen.clone();
    tokio::spawn(async move {
        while let Ok(ev) = el.poll().await {
            if let rumqttc::Event::Incoming(rumqttc::Packet::Publish(p)) = ev {
                s2.lock().expect("l").push(p.topic.clone());
            }
        }
    });
    helper.subscribe("R/#", rumqttc::QoS::AtMostOnce).await.expect("sub");
    let c = ctx(json!({
        "updateChannel": "dev",
        "victron": { "host": "127.0.0.1", "mqttCrossCheck": {
            "enabled": true, "broker": format!("mqtt://127.0.0.1:{port}"), "portalId": "p05x", "keepaliveMs": 5000 } }
    }));
    dvhub_watch::poll_takt::install(&c);
    // Ohne Anschluss: startet, verbindet nicht.
    let leer = Arc::new(MqttCrossCheckService::new());
    leer.clone().start(c.clone()).await.expect("start");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(leer.client().is_none());
    let svc = Arc::new(MqttCrossCheckService::with_wire(Arc::new(wire)));
    assert_eq!(svc.name(), "mqttCrossCheck");
    svc.clone().start(c.clone()).await.expect("start");
    let h = dvhub_watch::poll_takt::crosscheck().expect("anschluss");
    assert!(until(|| h.status()["connected"] == json!(true)).await, "{}", h.status());
    assert!(until(|| c.events.recent(50).iter().any(|e| e.event == "mqtt_crosscheck_connected")).await);
    assert!(until(|| seen.lock().expect("l").iter().any(|t| t == "R/p05x/keepalive")).await, "Keepalive beim Verbinden");
    assert!(svc.client().expect("client").connected());
    svc.stop().await;
    assert!(svc.client().is_none());
    assert!(until(|| b.client_count() == 1).await, "nur der Mithörer bleibt");
    assert_eq!(h.status()["connected"], json!(false));
    b.shutdown().await;
    // Gleiches Testprogramm, nacheinander: der Anschluss ist prozessweit.
    aus_oder_unvollstaendig_kein_client();
}

fn aus_oder_unvollstaendig_kein_client() {
    let c = ctx(
        json!({ "updateChannel": "stable", "victron": { "host": "127.0.0.1", "mqttCrossCheck": { "enabled": true, "portalId": "x" } } }),
    );
    dvhub_watch::poll_takt::install(&c);
    let h = dvhub_watch::poll_takt::crosscheck().expect("anschluss");
    let h: Arc<dyn CrossCheckWire> = Arc::new(Wire(h));
    assert!(dvhub_read::crosscheck_client::connect_crosscheck(&c, h.clone()).is_none(), "Stable-Kanal: Beta-Sperre");
    let c2 = ctx(json!({ "updateChannel": "dev", "victron": { "mqttCrossCheck": { "enabled": true } } }));
    assert!(dvhub_read::crosscheck_client::connect_crosscheck(&c2, h).is_none(), "ohne Portal/Broker");
}
