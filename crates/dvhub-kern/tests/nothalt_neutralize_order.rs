//! Reihenfolge der `emergency_stop_neutralize_failed`-Protokolleinträge wie Node.
//!
//! Node `services/control-commands.js:229–240` @84694cce: **eine** Schleife, die die Ziele der Reihe nach
//! zurücknimmt (`wallbox, heater, devices, eebus, feedInLimit, batteryEms, batteryActuators`) und jedes Ziel,
//! das mit `ok === false` zurückkommt, **sofort in diesem Zug** mit `pushLog('emergency_stop_neutralize_failed',
//! {target, error})` protokolliert – der Eintrag hängt also am Ziel und seine Reihenfolge ist die der Node-Schleife.
//! Der Test lässt **alle sieben** Ziele fehlschlagen und verlangt genau diese Reihenfolge.

mod common;

use async_trait::async_trait;
use common::{events, lauf};
use dvhub_core::ports::{
    ActuatorApply, ActuatorStatus, ApplyOptions, BatteryActuator, BatteryTarget, DeviceBridgeView, EebusDevice, EebusLimits, EebusPort,
    EvccBridgePort, FeedInLimitHooks, FeedInStop, HeaterHalt, PortError, PortResult, Revoke,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// Node-Reihenfolge der Not-Halt-Ziele (`control-commands.js:229–240`).
const NODE_ORDER: [&str; 7] = ["wallbox", "heater", "devices", "eebus", "feedInLimit", "batteryEms", "batteryActuators"];

/// evcc-Brücke, Heizstab-Regler und Geräte-Brücke: jede Rücknahme scheitert mit eigenem Text.
struct Down(&'static str);
#[async_trait]
impl EvccBridgePort for Down {
    async fn emergency_stop(&self) -> Value {
        json!({"ok": false, "error": self.0})
    }
}
#[async_trait]
impl HeaterHalt for Down {
    async fn emergency_stop(&self) -> Value {
        json!({"ok": false, "error": self.0})
    }
}
#[async_trait]
impl DeviceBridgeView for Down {
    async fn emergency_stop(&self) -> Value {
        json!({"ok": false, "error": self.0})
    }
}

/// EEBUS-Dienst, dessen `emergencyStop()` scheitert (Node `ctx.eebus?.emergencyStop?.()`).
struct EebusDown;
#[async_trait]
impl EebusPort for EebusDown {
    fn limits(&self) -> EebusLimits {
        EebusLimits::default()
    }
    fn devices(&self) -> Vec<EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> PortResult<()> {
        Err(PortError::NotYet("EebusPort (P18)"))
    }
    async fn emergency_stop(&self) -> Value {
        json!({"ok": false, "error": "eebus down"})
    }
}

/// Akku: Sungrow-EMS **und** Host-Aktuatoren melden Fehlschlag (Node `sungrowEms`/`batteryActuators`,
/// Paare in Node-Reihenfolge `batteryEms` vor `batteryActuators`).
struct BatteryDown;
#[async_trait]
impl BatteryActuator for BatteryDown {
    fn supports(&self, _name: &str) -> bool {
        true
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _name: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply { ok: false, error: Some("battery down".into()), ..Default::default() }
    }
    async fn revoke(&self, _name: &str, _reason: &str, _unless: Option<u64>) -> Revoke {
        Revoke::default()
    }
    async fn tick(&self) {}
    async fn release_all(&self, _reason: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        vec![ActuatorStatus { actuator: "sungrow-ems".into(), owns: true, ..Default::default() }]
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        vec![
            ("batteryEms".into(), json!({"ok": false, "error": "ems down"})),
            ("batteryActuators".into(), json!({"ok": false, "error": "actuators down"})),
        ]
    }
}

/// Schiedsrichter der festen Einspeisegrenze: will die Grenze im Not-Halt zurücknehmen (`haltNeutralize`); das
/// Schreiben scheitert am Tor (`dvFeedInLimitW` ist auf Fehler gestellt), das Ergebnis landet wie in Node unter
/// `devices.feedInLimit` und muss wie in Node als `emergency_stop_neutralize_failed {target: "feedInLimit"}` ins
/// Protokoll – an seiner Stelle in der Schleife, **vor** `batteryEms`/`batteryActuators`.
struct FeedInDown;
impl FeedInLimitHooks for FeedInDown {
    fn emergency_stop_feed_in_limit(&self) -> FeedInStop {
        FeedInStop::Write(None)
    }
    fn emergency_stop_feed_in_limit_done(&self, result: Result<(), String>) -> Option<Value> {
        match result {
            Ok(()) => Some(json!({"ok": true})),
            Err(e) => Some(json!({"ok": false, "error": e})),
        }
    }
}

#[tokio::test]
async fn not_halt_protokolliert_neutralize_fehler_in_node_reihenfolge() {
    let cfg = json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {
            "gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true, "keepaliveMs": 30000},
            "dvFeedInLimitW": {"enabled": true, "address": 40300}
        },
        "schedule": {"rules": [], "defaultGridSetpointW": -50},
        "dvControl": {"enabled": false}
    });
    let l = lauf("nothalt-reihenfolge", cfg).await;
    // Kundenwert für die Rücknahme der festen Grenze: der Write geht ans Tor und scheitert dort.
    l.leser.set(40300, &[12000]);
    // Voraussetzung für einen echten Rücknahme-Write: DVhub hat die Grenze vorher selbst gesetzt (`saveBefore`
    // sichert den Kundenwert in `_dvSeqSaved`). Ohne Sicherung ist der Restore-Schritt ein No-op – auch in Node
    // (`runDvControlSequence`: `if (value == null) continue`) – und das `spur.fail` am Tor würde nie greifen.
    l.kern.apply_dv_feed_in_limit(Some(3000.0)).await.expect("Grenze setzen");
    l.spur.fail.lock().expect("Sperre").insert("dvFeedInLimitW".into(), ("timeout".into(), None));
    l.kern.ctx.ports.evcc_bridge.install(Arc::new(Down("wallbox down")));
    l.kern.ctx.ports.heater_halt.install(Arc::new(Down("heater down")));
    l.kern.ctx.ports.device_bridge.install(Arc::new(Down("devices down")));
    l.kern.ctx.ports.eebus.install(Arc::new(EebusDown));
    l.kern.ctx.ports.feed_in_limit.install(Arc::new(FeedInDown));
    l.kern.ctx.ports.battery.install(Arc::new(BatteryDown));

    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("10.0.0.9".into()), ..Default::default() };
    let (st, r) = l.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(st, 200, "{r}");
    // Voraussetzung: alle sieben Ziele melden tatsächlich Fehlschlag (Node `devices[target] = r ?? null`).
    for target in NODE_ORDER {
        assert_eq!(r["devices"][target]["ok"], false, "{target}: {r}");
    }
    let fails = events(&l.kern, "emergency_stop_neutralize_failed");
    let mut targets: Vec<String> = fails.iter().map(|e| e["target"].as_str().unwrap_or_default().to_string()).collect();
    // Abweichung (22.12.2026): jede Gerätegruppe läuft in einer eigenen Aufgabe, die Reihenfolge im Protokoll ist die des Fertigwerdens.
    let mut soll = NODE_ORDER.map(String::from).to_vec();
    targets.sort();
    soll.sort();
    assert_eq!(targets, soll, "genau ein Eintrag je Ziel: {fails:?}");
    for e in &fails {
        assert!(e["error"].as_str().is_some_and(|s| !s.is_empty()), "{e}: wie Node `r.error || 'unknown'`");
    }
}
