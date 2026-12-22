//! Not-Halt über MQTT bei Rückstau in der Befehlsreihe (T1-2): `cmd/emergency_stop ON` sperrt beim Empfang, wartende Sollwerte
//! und eine ältere Freigabe aus der Reihe wirken danach nicht mehr. Echter Regeltakt, echtes Befehls-Abo, Hub im Speicher.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::ports::actuators::{ActuatorApply, ActuatorStatus, ApplyOptions, BatteryActuator, BatteryTarget, Revoke};
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use dvhub_core::service::Supervisor;
use dvhub_core::{Ctx, FakeClock, Slice};
use dvhub_mobile::app_services::{AppServices, set_app_services};
use dvhub_mobile::mqtt_output::{ensure_command_subscription, stop};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const NOON: i64 = 1_796_727_600_000;

#[derive(Default)]
struct Hub(Mutex<Vec<MqttHandler>>);
impl Hub {
    fn empfang(&self, cmd: &str, payload: &str) {
        let hs = self.0.lock().unwrap().clone();
        for h in hs {
            h(&format!("dvhub/cmd/{cmd}"), payload.as_bytes(), false);
        }
    }
}
#[async_trait]
impl MqttHubPort for Hub {
    fn subscribe(&self, _pattern: &str, h: MqttHandler) -> u64 {
        self.0.lock().unwrap().push(h);
        1
    }
}

/// Wie `dvhub/src/fassade.rs`: über den Befehlsbus an den Regler.
struct UeberBus(Ctx);
impl UeberBus {
    async fn ruf(&self, name: &str, body: Value) -> Option<Value> {
        let cmd = Command::new(name, json!({"body": body, "actor": {}}), CommandOrigin::Mqtt);
        let r = self.0.bus.call("scheduler", cmd, Duration::from_secs(30)).await;
        Some(r.map_or_else(|e| json!({"ok": false, "error": e.to_string()}), |v| v["body"].clone()))
    }
}
#[async_trait]
impl AppServices for UeberBus {
    async fn set_emergency_stop(&self, on: bool, _actor: &Value) -> Option<Value> {
        self.ruf(if on { "emergency_stop" } else { "emergency_resume" }, json!({})).await
    }
    async fn manual_control_write(&self, target: &str, value: f64, _actor: &Value, _reason: &str) -> Option<Value> {
        self.ruf("control_write", json!({"target": target, "value": value})).await
    }
}

/// Akku, dessen Sollwert 5 s dauert.
#[derive(Default)]
struct Traege(Mutex<Vec<f64>>);
#[async_trait]
impl BatteryActuator for Traege {
    fn supports(&self, _n: &str) -> bool {
        true
    }
    fn accept_seq(&self, _n: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        self.0.lock().unwrap().push(v);
        tokio::time::sleep(Duration::from_secs(5)).await;
        ActuatorApply { ok: true, ..ActuatorApply::default() }
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {}
    async fn release_all(&self, _r: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        Vec::new()
    }
}

#[tokio::test(start_paused = true)]
async fn rueckstau_in_der_befehlsreihe() {
    let dir = std::env::temp_dir().join(format!("dvhub-nothalt-mqtt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = json!({
        "mqtt": {"haDiscovery": {"enabled": true}, "topicPrefix": "dvhub"},
        "manufacturer": "test",
        "victron": {"transport": "modbus", "host": "127.0.0.1", "port": 1, "unitId": 1},
        "optimizer": {"allowGridCharge": true, "allowGridDischarge": true},
        "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "test-akku"}},
        "schedule": {"rules": []}
    });
    let clock = FakeClock::new(NOON);
    let ctx = Ctx::for_tests(c, Arc::new(clock.clone()), dvhub_core::Paths::for_tests(&dir));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON + 86_400_000}}));
    let akku = Arc::new(Traege::default());
    ctx.ports.battery.install(akku.clone());
    let hub = Arc::new(Hub::default());
    ctx.ports.mqtt_hub.install(hub.clone());
    set_app_services(Some(Arc::new(UeberBus(ctx.clone()))));
    let mut sup = Supervisor::new();
    for s in dvhub_kern::services(&ctx) {
        sup.add(s);
    }
    sup.start_all(&ctx).await;
    ensure_command_subscription(&ctx);

    // 60 Sollwerte in der Reihe, dahinter eine Freigabe, dann der Stopp.
    for i in 0..60 {
        hub.empfang("grid_setpoint_w", &format!("{}", -1000 - i));
    }
    hub.empfang("emergency_stop", "OFF");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let vor = akku.0.lock().unwrap().clone();
    assert_eq!(vor.len(), 1, "{vor:?}");
    let t = Instant::now();
    hub.empfang("emergency_stop", "ON");
    while !ctx.gate.is_halted() && t.elapsed() < Duration::from_secs(600) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    println!("MQTT-Rückstau von 60 Sollwerten: Tor zu nach {:?}", t.elapsed());
    assert!(t.elapsed() <= Duration::from_millis(20), "Tor erst nach {:?} zu", t.elapsed());
    tokio::time::sleep(Duration::from_secs(900)).await;
    assert!(ctx.gate.is_halted(), "die ältere Freigabe hat den Stopp aufgehoben");
    assert_eq!(*akku.0.lock().unwrap(), vor, "wartende Sollwerte nach dem Stopp ausgeführt");
    // Eine neue Freigabe gilt; ein gespeichert wiederholter Stopp (retained) zählt nicht.
    hub.empfang("emergency_stop", "OFF");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!ctx.gate.is_halted());
    let h = hub.0.lock().unwrap()[0].clone();
    h("dvhub/cmd/emergency_stop", b"ON", true);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!ctx.gate.is_halted());
    stop();
    set_app_services(None);
    sup.shutdown(&ctx).await;
}
