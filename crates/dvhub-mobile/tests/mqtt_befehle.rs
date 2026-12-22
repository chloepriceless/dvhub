//! Befehls-Abo über MQTT: Reihenfolge bis ins Postfach des Reglers und genau ein Handler je Präfix.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_mobile::app_services::{AppServices, set_app_services};
use dvhub_mobile::mqtt_output::{ensure_command_subscription, stop};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Abo und Fassade sind prozessweit: Tests nacheinander.
static REIHE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Hub im Speicher; stellt wie der echte synchron auf seinem Empfangsweg zu, je Anmeldung ein Handler.
#[derive(Default)]
struct Hub(Mutex<Vec<(String, u64, MqttHandler)>>, std::sync::atomic::AtomicU64);

impl Hub {
    fn empfang(&self, topic: &str, payload: &str) {
        let hs: Vec<MqttHandler> = {
            let g = self.0.lock().unwrap();
            g.iter().filter(|(p, ..)| topic.starts_with(p.trim_end_matches('#'))).map(|(.., h)| h.clone()).collect()
        };
        for h in hs {
            h(topic, payload.as_bytes(), false);
        }
    }
}

#[async_trait]
impl MqttHubPort for Hub {
    fn subscribe(&self, pattern: &str, h: MqttHandler) -> u64 {
        let id = self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        self.0.lock().unwrap().push((pattern.into(), id, h));
        id
    }
    fn unsubscribe(&self, pattern: &str, id: u64) {
        self.0.lock().unwrap().retain(|(p, i, _)| !(p == pattern && *i == id));
    }
}

/// Not-Halt wie `dvhub/src/fassade.rs`: über den Befehlsbus an den Regler.
struct UeberBus(Ctx, Mutex<u32>);

#[async_trait]
impl AppServices for UeberBus {
    async fn set_emergency_stop(&self, on: bool, _actor: &Value) -> Option<Value> {
        let name = if on { "emergency_stop" } else { "emergency_resume" };
        let r = self.0.bus.call("scheduler", Command::new(name, json!({}), CommandOrigin::Mqtt), Duration::from_secs(20)).await;
        Some(json!({ "ok": r.is_ok() }))
    }
    async fn manual_control_write(&self, target: &str, value: f64, _actor: &Value, _reason: &str) -> Option<Value> {
        let payload = json!({ "body": { "target": target, "value": value } });
        let r = self.0.bus.call("scheduler", Command::new("control_write", payload, CommandOrigin::Mqtt), Duration::from_secs(20)).await;
        Some(json!({ "ok": r.is_ok() }))
    }
    async fn device_output(&self, _id: &str, _on: bool) -> Option<Value> {
        *self.1.lock().unwrap() += 1;
        Some(json!({ "ok": true }))
    }
}

fn anlage(prefix: &str) -> (Ctx, Arc<Hub>, Arc<UeberBus>) {
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.effective_config = json!({ "mqtt": { "haDiscovery": { "enabled": true }, "topicPrefix": prefix } });
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(1_796_740_632_000)), Paths::for_tests("/x/mqtt-befehle"));
    let hub = Arc::new(Hub::default());
    ctx.ports.mqtt_hub.install(hub.clone());
    let svc = Arc::new(UeberBus(ctx.clone(), Mutex::new(0)));
    set_app_services(Some(svc.clone()));
    (ctx, hub, svc)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn befehle_kommen_genau_einmal_und_freigaben_in_empfangsreihenfolge_an() {
    let _g = REIHE.lock().await;
    let (ctx, hub, _) = anlage("dvhub");
    let mut inbox = ctx.bus.register("scheduler", 4).unwrap();
    let names: Arc<Mutex<Vec<String>>> = Arc::default();
    let n2 = names.clone();
    tokio::spawn(async move {
        while let Some(e) = inbox.recv().await {
            let value = e.cmd.payload["body"]["value"].as_f64();
            n2.lock().unwrap().push(value.map_or(e.cmd.name.clone(), |v| format!("{v}")));
            if let Some(tx) = e.reply {
                let _ = tx.send(Ok(json!({})));
            }
        }
    });
    ensure_command_subscription(&ctx);
    const N: usize = 1000;
    // Empfang auf einem eigenen Thread wie die Ereignisschleife des Hubs.
    let h = hub.clone();
    tokio::task::spawn_blocking(move || {
        for i in 0..N {
            h.empfang("dvhub/cmd/emergency_stop", "OFF");
            h.empfang("dvhub/cmd/grid_setpoint_w", &format!("{i}"));
            h.empfang("dvhub/cmd/emergency_stop", "ON");
        }
    })
    .await
    .unwrap();
    for _ in 0..500 {
        if names.lock().unwrap().len() == 3 * N {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop();
    set_app_services(None);
    let got = names.lock().unwrap().clone();
    assert_eq!(got.len(), 3 * N, "jeder Befehl genau einmal");
    // Der Not-Halt wartet nicht in der Reihe (seine Wirkung gegen ältere Befehle: `dvhub/tests/nothalt_mqtt.rs`).
    let reihe: Vec<_> = got.iter().filter(|n| *n != "emergency_stop").collect();
    assert_eq!(reihe.len(), 2 * N);
    let falsch = reihe.chunks(2).enumerate().filter(|(i, c)| c[0] != "emergency_resume" || *c[1] != format!("{i}")).count();
    assert_eq!(falsch, 0, "vertauschte Paare");
}

#[tokio::test]
async fn praefixwechsel_hin_und_zurueck_fuehrt_befehle_einmal_aus() {
    let _g = REIHE.lock().await;
    let (ctx, hub, svc) = anlage("a");
    let praefix = |p: &str| {
        let mut c = dvhub_core::empty_config("/x/config.json");
        c.effective_config = json!({ "mqtt": { "haDiscovery": { "enabled": true }, "topicPrefix": p } });
        ctx.config.publish(c);
        ensure_command_subscription(&ctx);
    };
    ensure_command_subscription(&ctx);
    praefix("b");
    praefix("a");
    hub.empfang("a/cmd/device/sh1", "ON");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(*svc.1.lock().unwrap(), 1, "ein Befehl, ein Schreibvorgang");
    stop();
    assert!(hub.0.lock().unwrap().is_empty(), "nach dem Stoppen kein Handler mehr");
    set_app_services(None);
}
