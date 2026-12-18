//! Not-Halt nimmt den Heizstab zurück wie Node (`control-commands.js` Not-Halt-Schleife, gleich nach der Wallbox:
//! `['heater', () => ctx.mypvRegulator?.emergencyStop?.()]` → `devices.heater`). Entscheidung
//! vom 08.12.: genau wie Node, Port `ctx.ports.heater_halt` mit `halt_release::run_once` **im Port** (wie
//! evcc), der Kern (`dvhub-kern`) ruft ihn nach `enter_halt`. Sicherheitsrelevant: vorher rot (`devices.heater = null`, der
//! Heizstab heizte im Not-Halt mit der letzten DVhub-Vorgabe weiter).

use async_trait::async_trait;
use dvhub_core::ports::HeaterHalt;
use dvhub_core::{Ctx, Paths, empty_config};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Attrappe des `dvhub-devices`-Ports: legt den Rücknahme-Lauf je Heizstab selbst und merkt, was im Lauf ankam.
struct Heizstab {
    ctx: Ctx,
    laeufe: Mutex<Vec<Value>>,
}

#[async_trait]
impl HeaterHalt for Heizstab {
    async fn emergency_stop(&self) -> Value {
        let r = dvhub_core::halt_release::run_once(&self.ctx, "mypv-h1", "haltNeutralize", async { json!({ "ok": true }) }).await;
        self.laeufe.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(r.clone());
        r
    }
}

fn ctx(dir: &std::path::Path) -> Ctx {
    let paths =
        Paths::from_config_with_data_dir(&dir.join("config.json"), PathBuf::from("/p"), PathBuf::from("/h"), Some(dir.to_path_buf()));
    Ctx::for_tests(empty_config(dir.join("config.json")), Arc::new(dvhub_core::SystemClock), paths)
}

#[tokio::test]
async fn not_halt_nimmt_den_heizstab_einmal_zurueck() {
    let dir = std::env::temp_dir().join(format!("dvhub-nothalt-heizstab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let c = ctx(&dir);
    let port = Arc::new(Heizstab { ctx: c.clone(), laeufe: Mutex::new(Vec::new()) });
    c.ports.heater_halt.install(port.clone());
    let kern = dvhub_kern::regeltakt::Kern::new(c.clone());
    let actor = dvhub_kern::emergency_stop::Actor::default();
    let (status, body) = kern.set_emergency_stop(true, &actor).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["devices"]["heater"], json!({ "ok": true }), "{body}");
    assert_eq!(port.laeufe.lock().expect("lock").clone(), vec![json!({ "ok": true })], "genau ein Lauf, im Not-Halt");
    // Zweiter Not-Halt-Befehl im selben Halt: keine zweite Rücknahme (Node `alreadyStopped`).
    let (_, again) = kern.set_emergency_stop(true, &actor).await;
    assert_eq!(again["alreadyStopped"], json!(true), "{again}");
    assert_eq!(port.laeufe.lock().expect("lock").len(), 1);
    // Ohne Regler: `devices.heater = null` wie Node ohne `ctx.mypvRegulator`.
    let dir2 = dir.join("ohne");
    std::fs::create_dir_all(&dir2).expect("mkdir");
    let c2 = ctx(&dir2);
    let (_, b2) = dvhub_kern::regeltakt::Kern::new(c2).set_emergency_stop(true, &actor).await;
    assert_eq!(b2["devices"]["heater"], Value::Null, "{b2}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Attrappe der `dvhub-optimizer`-Geräte-Brücke (Node `ctx.eosDeviceBridge.emergencyStop()`), Lauf je Gerät im Port.
struct Bruecke {
    ctx: Ctx,
}

#[async_trait]
impl dvhub_core::ports::DeviceBridgeView for Bruecke {
    async fn emergency_stop(&self) -> Value {
        dvhub_core::halt_release::run_once(&self.ctx, "shelly", "haltNeutralize", async { json!({ "ok": true }) }).await
    }
}

/// Node-Reihenfolge im Not-Halt: wallbox, heater, devices, eebus – die Geräte-Brücke steht in `devices.devices`.
#[tokio::test]
async fn not_halt_nimmt_die_geraete_bruecke_zurueck() {
    let dir = std::env::temp_dir().join(format!("dvhub-nothalt-bruecke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let c = ctx(&dir);
    c.ports.device_bridge.install(Arc::new(Bruecke { ctx: c.clone() }));
    let (_, body) = dvhub_kern::regeltakt::Kern::new(c).set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    assert_eq!(body["devices"]["devices"], json!({ "ok": true }), "{body}");
    let keys: Vec<&String> = body["devices"].as_object().expect("devices").keys().collect();
    let pos = |k: &str| keys.iter().position(|x| x.as_str() == k).expect(k);
    assert!(pos("wallbox") < pos("heater") && pos("heater") < pos("devices") && pos("devices") < pos("eebus"), "{keys:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
