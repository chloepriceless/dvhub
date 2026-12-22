//! Endpunkt-Aktor für planbare Geräte (Node `services/devices/actuator.js` @84694cce).
//!
//! Setzt den gewollten Zustand am Endpunkt um: `shelly` (über den Geräte-Dienst, nur An/Aus), `mqtt_publish` (fremdes
//! Befehls-/Leistungs-Topic), `mqtt_expose` (`<prefix>/device/<id>/desired`, retained). Zustandslos; Dedup macht der
//! Aufrufer (EOS-Gerätebrücke, `dvhub-optimizer`) über [`command_key`].
//!
//! Abweichung (A12, A-P08-22): MQTT-Veröffentlichen ist ein Schreibweg. Am `Ctx` ([`CtxActuatorIo`]) geht er nur
//! durchs Tor: `submit_raw` mit dem Hub-Publish als Sendeaufruf (Gerät `actuator`, Klasse `devices`, Punkt = Topic);
//! ohne freigegebene Stufe `devices` (`dvhub`) wird nichts veröffentlicht.

use crate::device_heater_load_reservation::js_round;
use async_trait::async_trait;
use dvhub_config::js::{num, number_to_string, to_number};
use serde_json::{Value, json};
use std::sync::Arc;

/// Draht des Aktors.
#[async_trait]
pub trait ActuatorIo: Send + Sync {
    /// Node `deviceService.setDeviceOutput(id, on)`; `None` = kein Geräte-Dienst.
    async fn set_device_output(&self, id: &str, on: bool) -> Option<Value>;
    /// Node `publish(topic, payload, {retain})` → `Err(code)` (`mqtt_hub_unavailable`, `mqtt_disconnected`, Tor).
    async fn publish(&self, topic: &str, payload: &str, retain: bool) -> Result<(), String>;
    /// `mqtt.topicPrefix` (Standard `dvhub`).
    fn prefix(&self) -> String;
    fn log(&self, _event: &str, _data: Value) {}
}

fn is_mod(device: &Value) -> bool {
    device.get("kind").and_then(Value::as_str) == Some("modulating")
}

fn power_of(command: &Value) -> f64 {
    let p = to_number(command.get("powerW"));
    js_round(if p.is_nan() { 0.0 } else { p }).max(0.0)
}

fn err(e: String) -> Value {
    json!({"ok": false, "error": e})
}

/// Node `apply(device, command)`.
pub async fn apply(io: &dyn ActuatorIo, device: &Value, command: &Value) -> Value {
    let Some(ep) = device.get("endpoint").filter(|e| dvhub_config::js::truthy(Some(e))) else {
        return json!({"ok": false, "error": "no_endpoint"});
    };
    let m = is_mod(device);
    let power = if m { power_of(command) } else { 0.0 };
    let on = if m { power > 0.0 } else { command.get("on") == Some(&Value::Bool(true)) };
    let typ = ep.get("type").and_then(Value::as_str).unwrap_or_default();
    let s = |k: &str| ep.get(k).map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_else(|| "undefined".into());
    match typ {
        "shelly" => {
            let id = ep.get("shellyDeviceId").and_then(Value::as_str).unwrap_or_default();
            match io.set_device_output(id, on).await {
                None => json!({"ok": false, "error": "device_service_unavailable"}),
                Some(r) if r.get("ok") == Some(&Value::Bool(true)) => json!({"ok": true, "endpoint": "shelly", "on": on}),
                Some(r) if dvhub_config::js::truthy(Some(&r)) => r,
                Some(_) => json!({"ok": false, "error": "shelly_failed"}),
            }
        }
        "mqtt_publish" => {
            if m {
                let tpl = match ep.get("powerTemplate") {
                    Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
                    _ => "{value}".into(),
                };
                let payload = tpl.replacen("{value}", &number_to_string(power), 1);
                return match io.publish(&s("powerTopic"), &payload, false).await {
                    Ok(()) => json!({"ok": true, "endpoint": "mqtt_publish", "powerW": num(power)}),
                    Err(e) => err(e),
                };
            }
            let payload = if on { s("onPayload") } else { s("offPayload") };
            match io.publish(&s("commandTopic"), &payload, false).await {
                Ok(()) => json!({"ok": true, "endpoint": "mqtt_publish", "on": on}),
                Err(e) => err(e),
            }
        }
        "mqtt_expose" => {
            let id = device.get("id").map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_else(|| "undefined".into());
            let base = format!("{}/device/{id}", io.prefix());
            let desired = if on { "ON" } else { "OFF" };
            if m {
                if let Err(e) = io.publish(&format!("{base}/desired_power_w"), &number_to_string(power), true).await {
                    return err(e);
                }
                return match io.publish(&format!("{base}/desired"), desired, true).await {
                    Ok(()) => json!({"ok": true, "endpoint": "mqtt_expose", "powerW": num(power), "on": on}),
                    Err(e) => err(e),
                };
            }
            match io.publish(&format!("{base}/desired"), desired, true).await {
                Ok(()) => json!({"ok": true, "endpoint": "mqtt_expose", "on": on}),
                Err(e) => err(e),
            }
        }
        _ => json!({"ok": false, "error": "unknown_endpoint_type"}),
    }
}

/// Node `commandKey(device, command)`.
pub fn command_key(device: &Value, command: &Value) -> String {
    if is_mod(device) {
        format!("p:{}", number_to_string(power_of(command)))
    } else {
        format!("o:{}", u8::from(command.get("on") == Some(&Value::Bool(true))))
    }
}

/// Der Aktor am `Ctx`: Shelly über den Geräte-Dienst-Port `ctx.ports.device_service` (dessen Schalten geht
/// ebenfalls durchs Tor, siehe [`crate::devices::CtxShellyHttp`]), MQTT durchs Tor mit dem Hub-Publish als
/// Sendeaufruf.
pub struct CtxActuatorIo {
    pub ctx: dvhub_core::Ctx,
    dev: crate::gate_raw::GateDevice,
    /// Beim Aufbau mitgegebenes Start-Handle (`None` = nur den Port nutzen): Node `createDeviceActuator`
    /// (`server.js:2232–2237`) versieht den Aktor mit `deviceService`; Fallback, falls der Port-Slot leer ist.
    device_service: Option<Arc<dyn dvhub_core::ports::DeviceServiceView>>,
}

/// Gerätename des MQTT-Aktors im Tor.
pub const ACTUATOR_GATE_DEVICE: &str = "actuator";

impl CtxActuatorIo {
    /// `device_service`: wie Node `server.js:2232–2237` (`createDeviceActuator({hub: mqttHub, deviceService, …})`)
    /// das optionale DeviceService-Handle; `None` (auch für die EOS-Brücke) heißt: es wird ausschließlich der
    /// Port `ctx.ports.device_service` je Aufruf fresh genutzt (A-P09-26 Nacheinanderstellung).
    pub fn new(ctx: dvhub_core::Ctx, device_service: Option<Arc<dyn dvhub_core::ports::DeviceServiceView>>) -> Self {
        let dev = crate::gate_raw::GateDevice::new(
            ctx.gate.clone(),
            ACTUATOR_GATE_DEVICE,
            dvhub_gate::TargetClass::Devices,
            "devices",
            dvhub_record::write::Loop::DeviceBridge,
        )
        // Die eine Not-Halt-Rücknahme der Geräte-Brücke (0 W/OFF, `halt_release::run_once(ctx, "actuator", …)`) darf
        // durchs Tor; außerhalb dieses Laufs sperrt das Tor im Not-Halt weiterhin alles (S13-Planer P0).
        .with_neutral(dvhub_gate::NeutralPolicy::RestoreBefore { fallback: None });
        Self { ctx, dev, device_service }
    }
}

#[async_trait]
impl ActuatorIo for CtxActuatorIo {
    /// Handle fresh je Aufruf (A-P09-26 Nacheinanderstellung): der Port `ctx.ports.device_service` (gesetzt
    /// von `devices_hub::DevicesService::start`, bei `stop` wieder geleert) — der Geräte-Dienst darf NACH
    /// diesem Aktor starten; ein beim Start eingefrorener Handle bliebe `None`. Nur wenn der Port leer ist,
    /// greift ein beim Aufbau mitgegebenes Start-Handle (Constructor-Argument `device_service`).
    async fn set_device_output(&self, id: &str, on: bool) -> Option<Value> {
        let from_port = self.ctx.ports.device_service.get().set_device_output(id, on).await;
        match from_port {
            Some(r) => Some(r),
            // Fallback: nur ein beim Aufbau mitgegebenes Start-Handle, wenn der Port-Slot nichts trägt.
            None => match &self.device_service {
                Some(ds) => ds.set_device_output(id, on).await,
                None => None,
            },
        }
    }
    /// Node `publish`: Hub fehlt/getrennt → `mqtt_disconnected`, Lese-Modus → `read_only` (Codes wie Node), sonst
    /// durchs Tor; der Hub übergibt ohne Quittung (`no_ack`).
    async fn publish(&self, topic: &str, payload: &str, retain: bool) -> Result<(), String> {
        let hub = self.ctx.ports.mqtt_hub.get();
        if !hub.connected() {
            return Err("mqtt_disconnected".into());
        }
        if self.ctx.gate.is_read_only() {
            return Err("read_only".into());
        }
        let wire = dvhub_record::write::Wire { topic: Some(topic.to_string()), ..Default::default() };
        let (t, p) = (topic.to_string(), payload.as_bytes().to_vec());
        let send: dvhub_gate::RawSend = Box::new(move || {
            Box::pin(async move {
                // Lokal verworfen (Verbindung weg, Warteschlange voll) heißt nicht gesendet, nie „ok“.
                if hub.try_publish(&t, p, 0, retain) {
                    Ok(dvhub_gate::SinkAck::no_ack())
                } else {
                    Err(dvhub_gate::SinkError::NotSent("mqtt_publish_dropped".into()))
                }
            })
        });
        self.dev.raw(topic, json!(payload), dvhub_record::write::TargetKind::Mqtt, wire, send).await
    }
    fn prefix(&self) -> String {
        let cfg = self.ctx.config.current().effective_config.clone();
        match cfg.pointer("/mqtt/topicPrefix") {
            Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
            _ => "dvhub".into(),
        }
    }
}
