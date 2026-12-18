//! Ende-zu-Ende über einen echten Broker: der eingebettete `dvhub-read`-Broker auf 127.0.0.1:31720 (nur im Testprozess),
//! ein kleiner Hub-Adapter auf `rumqttc` als `MqttHubPort` und ein zweiter Client als „Home Assistant“.
//! Geprüft: Publisher + HA-Discovery kommen retained an, ein Befehl läuft über die Fassade (nie direkt), ein
//! retained nachgelieferter Befehl wird verworfen (Node `retained_replay`).
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_mobile::app_services::{AppServices, set_app_services};
use dvhub_read::mqtt_broker::{MiniBroker, topic_matches};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PORT: u16 = 31720;

type Subs = Arc<Mutex<Vec<(String, MqttHandler)>>>;

struct RumqttHub {
    client: AsyncClient,
    subs: Subs,
}

impl RumqttHub {
    async fn connect(id: &str) -> Arc<Self> {
        let mut o = MqttOptions::new(id, "127.0.0.1", PORT);
        o.set_keep_alive(Duration::from_secs(10));
        let (client, mut ev) = AsyncClient::new(o, 256);
        let subs: Subs = Arc::default();
        let s2 = subs.clone();
        tokio::spawn(async move {
            while let Ok(e) = ev.poll().await {
                if let Event::Incoming(Packet::Publish(p)) = e {
                    let hs: Vec<MqttHandler> =
                        s2.lock().unwrap().iter().filter(|(f, _)| topic_matches(&p.topic, f)).map(|(_, h)| h.clone()).collect();
                    for h in hs {
                        h(&p.topic, &p.payload, p.retain);
                    }
                }
            }
        });
        Arc::new(Self { client, subs })
    }
}

#[async_trait]
impl MqttHubPort for RumqttHub {
    fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) {
        let q = if qos == 0 { QoS::AtMostOnce } else { QoS::AtLeastOnce };
        self.client.try_publish(topic, q, retain, payload).expect("publish");
    }
    fn subscribe(&self, pattern: &str, h: MqttHandler) -> u64 {
        let mut s = self.subs.lock().unwrap();
        s.push((pattern.into(), h));
        self.client.try_subscribe(pattern, QoS::AtMostOnce).expect("subscribe");
        s.len() as u64
    }
    fn connected(&self) -> bool {
        true
    }
}

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Value>>,
}
#[async_trait]
impl AppServices for Fake {
    async fn manual_control_write(&self, target: &str, value: f64, actor: &Value, reason: &str) -> Option<Value> {
        self.calls.lock().unwrap().push(json!(["manual", target, value, actor["actor_ip"], reason]));
        Some(json!({ "ok": true }))
    }
    async fn set_emergency_stop(&self, on: bool, _actor: &Value) -> Option<Value> {
        self.calls.lock().unwrap().push(json!(["estop", on]));
        Some(json!({ "ok": true }))
    }
}

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("Zeitüberschreitung: {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publisher_discovery_und_befehle_ueber_echten_broker() {
    let broker = MiniBroker::start(PORT).await.expect("Broker auf 127.0.0.1:31720");
    assert!(broker.local_addr().ip().is_loopback());

    // „Home Assistant“: hört mit und legt vorab einen retained Befehl ab (darf nie ausgeführt werden).
    let ha = RumqttHub::connect("ha-test").await;
    let seen: Arc<Mutex<Vec<(String, String, bool)>>> = Arc::default();
    let s2 = seen.clone();
    ha.subscribe(
        "#",
        Arc::new(move |t: &str, p: &[u8], r: bool| s2.lock().unwrap().push((t.into(), String::from_utf8_lossy(p).into(), r))),
    );
    ha.publish("dvhub/cmd/emergency_stop", b"ON".to_vec(), 1, true);
    tokio::time::sleep(Duration::from_millis(300)).await;

    let cfg = json!({ "mqtt": { "haDiscovery": { "enabled": true }, "publishIntervalMs": 500 } });
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.raw_config = cfg.clone();
    c.effective_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(1_796_740_632_000)), Paths::for_tests("/x/p17-e2e"));
    let hub = RumqttHub::connect("dvhub-test").await;
    ctx.ports.mqtt_hub.install(hub.clone());
    let fake = Arc::new(Fake::default());
    set_app_services(Some(fake.clone()));

    dvhub_mobile::mqtt_output::start(&ctx, 0);

    // Publisher-Zustand und HA-Discovery kommen retained beim Mithörer an (Live-Zustellung: retain-Bit aus, MQTT 3.1.1).
    wait_for("Zustand", || seen.lock().unwrap().iter().any(|(t, _, _)| t == "dvhub/control/grid_setpoint_w")).await;
    wait_for("Discovery", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(t, p, _)| t.starts_with("homeassistant/") && t.ends_with("/config") && p.contains("\"unique_id\""))
    })
    .await;
    // Ein neuer Abonnent bekommt die retained Discovery nachgeliefert.
    let late = RumqttHub::connect("ha-spaet").await;
    let got: Arc<Mutex<Vec<bool>>> = Arc::default();
    let g2 = got.clone();
    late.subscribe("homeassistant/#", Arc::new(move |_t: &str, _p: &[u8], r: bool| g2.lock().unwrap().push(r)));
    wait_for("retained Discovery", || got.lock().unwrap().iter().any(|r| *r)).await;

    // Retained Befehl beim Abo nachgeliefert → verworfen.
    wait_for("Abo-Protokoll", || {
        ctx.events.recent(200).iter().any(|e| e.event == "mqtt_command_ignored" && e.details["reason"] == json!("retained_replay"))
    })
    .await;
    assert!(fake.calls.lock().unwrap().is_empty(), "retained Befehl wurde ausgeführt");

    // Live-Befehl → Fassade (`dvhub-kern`-Weg), Wert und Absender wie Node.
    ha.publish("dvhub/cmd/grid_setpoint_w", b"-2500".to_vec(), 0, false);
    wait_for("Befehl", || !fake.calls.lock().unwrap().is_empty()).await;
    assert_eq!(*fake.calls.lock().unwrap(), vec![json!(["manual", "gridSetpointW", -2500.0, "mqtt", "mqtt_command"])]);

    dvhub_mobile::mqtt_output::stop();
    set_app_services(None);
    ha.publish("dvhub/cmd/emergency_stop", Vec::new(), 1, true);
    broker.shutdown().await;
}
