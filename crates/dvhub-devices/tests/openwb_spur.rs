//! Nachweis H: openWB (Modus pro über HTTP, Modus „Nur Ladepunkt“ über MQTT) gegen die Aufnahme aus Node @84694cce
//! (`tools/openwb-referenz.mjs`, Szenarien `tests/data/openwb-szenarien.json`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use async_trait::async_trait;
use common::{FakeIo, norm};
use dvhub_devices::wallbox_io::Io;
use dvhub_devices::wallbox_openwb::{MqttConnect, OpenWbMqtt, create_openwb_adapter, reset_openwb_connections};
use dvhub_devices::wallbox_steps::StepOpts;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const HOST: &str = "127.0.0.1:30850";

struct FakeMqtt {
    io: Arc<FakeIo>,
    connected: AtomicBool,
    values: Mutex<(Map<String, Value>, f64)>,
    prefix: String,
}
#[async_trait]
impl OpenWbMqtt for FakeMqtt {
    fn connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    async fn publish(&self, topic: &str, payload: String) -> Result<(), String> {
        self.io.push(json!({"t": "pub", "topic": topic, "payload": payload}));
        Ok(())
    }
    fn values(&self) -> (Map<String, Value>, f64) {
        self.values.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn openwb_wie_node() {
    let szen: Vec<Value> = serde_json::from_str(&include_str!("data/openwb-szenarien.json").replace("{HOST}", HOST)).unwrap();
    let refs: Vec<Value> = include_str!("data/openwb-84694cce.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut fails = Vec::new();
    for (sc, rf) in szen.iter().zip(&refs) {
        assert_eq!(sc["name"], rf["name"]);
        reset_openwb_connections();
        let fake = Arc::new(FakeIo::new(sc));
        let io: Io = fake.clone();
        let mq: Arc<Mutex<Option<Arc<FakeMqtt>>>> = Arc::new(Mutex::new(None));
        let (f2, m2) = (Arc::clone(&fake), Arc::clone(&mq));
        let connect: MqttConnect = Arc::new(move |h: &str, cp: u8| {
            f2.push(json!({"t": "connect", "url": format!("mqtt://{h}:1883")}));
            let c = Arc::new(FakeMqtt {
                io: Arc::clone(&f2),
                connected: AtomicBool::new(false),
                values: Mutex::new((Map::new(), 0.0)),
                prefix: format!("openWB/internal_chargepoint/{cp}/get/"),
            });
            *m2.lock().unwrap() = Some(Arc::clone(&c));
            c as Arc<dyn OpenWbMqtt>
        });
        let s = sc["settings"].clone();
        let a = create_openwb_adapter(Arc::new(move || s.clone()), io, Some(connect));
        let mut results = Vec::new();
        for st in sc["steps"].as_array().unwrap() {
            let m = st[0].as_str().unwrap();
            match m {
                "mqttConnect" => {
                    let c = mq.lock().unwrap().clone().unwrap();
                    c.connected.store(true, Ordering::SeqCst);
                    fake.push(json!({"t": "sub", "topic": format!("{}#", c.prefix)}));
                    continue;
                }
                "mqttMsg" => {
                    let c = mq.lock().unwrap().clone().unwrap();
                    let topic = st[1].as_str().unwrap();
                    if let Some(field) = topic.strip_prefix(&c.prefix) {
                        let raw = st[2].as_str().unwrap();
                        let v = serde_json::from_str(raw).unwrap_or(Value::String(raw.into()));
                        let mut g = c.values.lock().unwrap();
                        g.0.insert(field.into(), v);
                        g.1 = fake.now.load(Ordering::SeqCst) as f64;
                    }
                    continue;
                }
                "advance" => {
                    fake.now.fetch_add(st[1].as_u64().unwrap(), Ordering::SeqCst);
                    continue;
                }
                _ => {}
            }
            fake.push(json!({"t": "call", "m": m}));
            let d = StepOpts::default();
            let r = match m {
                "isConfigured" => json!(a.is_configured()),
                "status" => a.status(false).await,
                "charge" => a.charge(st[1].as_f64().unwrap(), &d).await,
                "stop" => a.stop(&d).await,
                "release" => a.release().await,
                "dvhubState" => {
                    let cs: Vec<f64> = st[1].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
                    a.dvhub_state(&cs).await
                }
                other => panic!("{other}"),
            };
            results.push(json!({"m": m, "r": r}));
        }
        let mut trace = fake.trace.lock().unwrap().clone();
        for t in &mut trace {
            if t["t"] == "http" {
                t.as_object_mut().unwrap().remove("auth");
            }
        }
        if norm(&Value::Array(trace.clone())) != norm(&rf["trace"]) {
            fails.push(format!("{} Draht:\n  rust {}\n  node {}", sc["name"], Value::Array(trace), rf["trace"]));
        }
        if norm(&Value::Array(results.clone())) != norm(&rf["results"]) {
            fails.push(format!("{} Ergebnis:\n  rust {}\n  node {}", sc["name"], Value::Array(results), rf["results"]));
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}
