//! Host mit langsamem Gerät (SMA: ein Write wartet bis zu 90 s in der getakteten Schlange): Sollwerte und Rücknahmen
//! werden sofort vorgemerkt, geschrieben wird im Takt.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::JsResult;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

struct Env {
    start: Instant,
    halted: Mutex<bool>,
    sent: Mutex<Vec<(u64, i64)>>,
}

#[async_trait]
impl HostEnv for Env {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        json!({
            "victron": {"host": "127.0.0.1", "port": 502, "unitId": 3},
            "optimizer": {"maxChargeW": 5000, "maxDischargeW": 5000},
            "sma": {"controlEnabled": true, "alleinigerSteuerer": true},
            "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "sma-speedwire"}}})
        .into()
    }
    fn now(&self) -> f64 {
        1_796_731_200_000.0 + self.mono_now()
    }
    fn mono_now(&self) -> f64 {
        1_000_000.0 + self.start.elapsed().as_millis() as f64
    }
    fn halted(&self) -> bool {
        *self.halted.lock().unwrap()
    }
    fn paused_at(&self) -> f64 {
        1.0
    }
    fn telemetry(&self, _m: Option<f64>) -> Value {
        json!({"gridImportW": 1000.0, "batteryW": 0.0, "pvW": 0.0, "loadW": 1000.0, "socPct": 50.0})
    }
    fn feed_in_blocked(&self) -> bool {
        false
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn push_log(&self, _e: &str, _d: Value, _l: Lv) {}
    async fn read(&self, _fc: u8, a: u32, _c: u32, _u: Option<u16>) -> JsResult<Vec<u16>> {
        Ok(if a == 30051 { vec![0, 8007, 0, 9358] } else { vec![0, 2507, 0, 600] })
    }
    async fn gate_submit(&self, op: Value, _h: bool) -> JsResult<Value> {
        tokio::time::sleep(Duration::from_secs(90)).await;
        let v = &op["legacy"]["args"][0]["values"];
        let w = ((v[0].as_u64().unwrap() << 16) | v[1].as_u64().unwrap()) as u32 as i32;
        self.sent.lock().unwrap().push((op["legacy"]["args"][0]["address"].as_u64().unwrap(), i64::from(w)));
        Ok(json!({"outcome": "ok", "result": null, "delivery": "acked"}))
    }
}

fn aufbau() -> (Arc<Env>, Arc<BatteryActuatorHost>) {
    let env = Arc::new(Env { start: Instant::now(), halted: Mutex::new(false), sent: Mutex::new(Vec::new()) });
    let h = Arc::new(BatteryActuatorHost::new(Arc::clone(&env) as Arc<dyn HostEnv>));
    (env, h)
}

async fn set(h: &BatteryActuatorHost, w: f64) -> Value {
    h.apply_setpoint_raw("sma-speedwire", "gridSetpointW", w, "eos", &json!({})).await
}

#[tokio::test(start_paused = true)]
async fn sollwert_wartet_nicht_auf_den_laufenden_transfer_und_der_neueste_gilt() {
    let (env, h) = aufbau();
    assert_eq!(set(&h, 3000.0).await["pending"], true);
    let h2 = Arc::clone(&h);
    let t = tokio::spawn(async move { h2.tick_all().await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let t0 = Instant::now();
    let r = set(&h, 500.0).await;
    let waited = t0.elapsed();
    assert_eq!(r["pending"], true, "{r}");
    t.await.unwrap();
    assert!(waited < Duration::from_secs(1), "applySetpoint wartete {waited:?}");
    // Der nächste Takt schreibt den zuletzt vorgemerkten Sollwert, ohne die Regelzeit abzuwarten.
    let before = env.sent.lock().unwrap().clone();
    h.tick_all().await;
    let after = env.sent.lock().unwrap().clone();
    assert_eq!(before.last(), Some(&(40151, 802)), "{before:?}");
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    assert_ne!(after.last(), before.first(), "neuer Sollwert: {after:?}");
}

#[tokio::test(start_paused = true)]
async fn ruecknahme_wartet_nicht_und_der_naechste_takt_gibt_zurueck() {
    let (env, h) = aufbau();
    set(&h, 3000.0).await;
    let h2 = Arc::clone(&h);
    let t = tokio::spawn(async move { h2.tick_all().await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let t0 = Instant::now();
    let r = h.revoke_raw("sma-speedwire", "grid_charge", None).await;
    let waited = t0.elapsed();
    assert_eq!(r["revoked"], true, "{r}");
    t.await.unwrap();
    assert!(waited < Duration::from_secs(1), "revoke wartete {waited:?}");
    h.tick_all().await;
    h.tick_all().await;
    let sent = env.sent.lock().unwrap().clone();
    assert_eq!(sent.iter().filter(|x| **x == (40151, 803)).count(), 1, "{sent:?}");
    assert_eq!(sent.last(), Some(&(40151, 803)), "{sent:?}");
}

#[tokio::test(start_paused = true)]
async fn not_halt_waehrend_des_transfers_laesst_keinen_vorgemerkten_sollwert_uebrig() {
    let (env, h) = aufbau();
    set(&h, 3000.0).await;
    let h2 = Arc::clone(&h);
    let t = tokio::spawn(async move { h2.tick_all().await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    set(&h, 500.0).await;
    *env.halted.lock().unwrap() = true;
    assert_eq!(set(&h, 700.0).await["error"], "emergency_stop_active");
    h.emergency_stop().await;
    t.await.unwrap();
    let n = env.sent.lock().unwrap().len();
    *env.halted.lock().unwrap() = false;
    h.tick_all().await;
    assert_eq!(env.sent.lock().unwrap().len(), n, "nach dem Not-Halt wirkt kein alter Sollwert");
}
