//! Tagespläne über 10 KB am echten Hub (`dvhub_read::mqtt_hub`) dürfen die Verbindung nicht trennen (T3-1/T11-1).
//! Broker nur auf 127.0.0.1, Port vom System.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use async_trait::async_trait;
use dvhub_mobile::app_services::AppServices;
use dvhub_mobile::mqtt_publisher::{Extras, publish_once_messages};
use dvhub_read::mqtt_broker::MiniBroker;
use dvhub_read::mqtt_hub::MqttHub;
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Leer;
#[async_trait]
impl AppServices for Leer {}

const NOW: i64 = 1_796_740_632_000;
type Log = Arc<Mutex<Vec<String>>>;

fn hub(port: u16) -> (MqttHub, Log) {
    let cfg = json!({"mqtt": {"enabled": true, "brokerUrl": format!("mqtt://127.0.0.1:{port}"), "reconnectPeriodMs": 1000}});
    let log: Log = Arc::default();
    let l2 = log.clone();
    let h = MqttHub::new(
        Arc::new(move || cfg.clone()),
        Arc::new(move |m: &str, _, _: &str| l2.lock().unwrap().push(m.to_string())),
        Arc::new(|| NOW),
    );
    (h, log)
}

async fn bis(what: &str, f: impl Fn() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("nicht eingetreten: {what}");
}

fn runde(slots: i64) -> Vec<(String, String)> {
    let start = NOW - NOW.rem_euclid(900_000);
    let rules: Vec<Value> = (0..slots)
        .map(|i| {
            json!({"id": format!("opt-{NOW}-{i}"), "enabled": true, "source": "forecast_optimizer", "autoManaged": true,
                   "slotTs": start + i * 900_000, "slotEndTs": start + (i + 1) * 900_000,
                   "target": "gridSetpointW", "value": -4000 + (i % 7) * 100})
        })
        .collect();
    let state = json!({"schedule": {"rules": rules, "active": {"gridSetpointW": {"value": 1000}}},
                       "optimizer": {"source": "eos", "enabled": true}, "meter": {"ok": true, "grid_total_w": 100}});
    let ex = Extras { pickup: None, halted: false, read_only: false, uptime_sec: 1.0 };
    publish_once_messages(&state, &json!({}), NOW, &Leer, &ex)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_ueber_10_kb_trennt_nicht() {
    for slots in [8, 96, 192] {
        let broker = MiniBroker::start(0).await.unwrap();
        let port = broker.local_addr().port();
        let seen: Arc<Mutex<BTreeMap<String, usize>>> = Arc::default();
        let s2 = seen.clone();
        let mut o = MqttOptions::new("zeuge", "127.0.0.1", port);
        o.set_max_packet_size(1 << 20, 1 << 20);
        let (c, mut ev) = AsyncClient::new(o, 64);
        c.subscribe("dvhub/#", QoS::AtMostOnce).await.unwrap();
        tokio::spawn(async move {
            while let Ok(e) = ev.poll().await {
                if let Event::Incoming(Packet::Publish(p)) = e {
                    *s2.lock().unwrap().entry(p.topic).or_default() += 1;
                }
            }
        });
        let (hub, _) = hub(port);
        hub.start().await;
        bis("verbunden", || hub.connected() && broker.client_count() == 2).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let msgs = runde(slots);
        let plan = msgs.iter().find(|(t, _)| t.ends_with("optimizer/plan")).unwrap().1.len();
        assert!(slots < 60 || plan > 10_240, "{slots} Slots: nur {plan} Byte");
        for _ in 0..5 {
            for (t, p) in &msgs {
                hub.publish(t, p.clone().into_bytes(), 0, true);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let st = hub.status();
        assert_eq!(st["reconnects"], 0, "{slots} Slots ({plan} Byte): {}", st["lastError"]);
        let seen = seen.lock().unwrap();
        for (t, _) in &msgs {
            assert_eq!(seen.get(t), Some(&5), "{slots} Slots: {t}");
        }
        assert!(seen.contains_key("dvhub/control/grid_setpoint_w") && seen.contains_key("dvhub/control/paused"));
    }
}
