//! Senken des echten Tors, die der Transport der Anlage bestimmt: das Gerät `inverter` (Modbus **und** MQTT) und die
//! Client-Einstellungen aller Modbus-Schreibsenken (RTU über TCP, Takt, gemeinsamer Bus mit dem Poller).
//!
//! Node hat **einen** Transport für Lesen und Schreiben (`server.js:482`): `inverterLegacySink(transport)`,
//! `modbusLegacySink(transport)`. Rust trennt die Griffe; hier werden sie wieder auf dieselben Regeln gestellt.

use dvhub_core::ConfigHandle;
use dvhub_core::ports::MqttTransportPort;
use dvhub_gate::modbus_sink::{Endpoint, ModbusSink};
use dvhub_gate::sinks::mqtt::{MqttPublisher, MqttSchema, MqttSink};
use dvhub_gate::{LegacyFn, ReadBack, Sink, SinkAck, SinkError, WireOp};
use dvhub_io::modbus::{ClientOptions, LinkRulesSource, SharedBus};
use dvhub_record::write::TargetKind;
use serde_json::Value;
use std::sync::Arc;

/// Client-Einstellungen der Schreibsenken: Rahmen und Takt der Anlagen-Verbindung je Anfrage aus der gültigen Konfig
/// (Node `modbusPacingFromConfig(() => cfg)`, `modbusFramingFromConfig(() => cfg)`), geregelte Verbindungen gemeinsam mit
/// dem Poller, bei Sungrow beide Wechselrichter (WiNet-S bedient nur eine Verbindung). Andere Gegenstellen (Wallbox, Heizstab, zweite GX) bleiben ungetaktetes Modbus TCP.
pub fn modbus_optionen(config: &ConfigHandle) -> ClientOptions {
    let c = config.clone();
    ClientOptions {
        rules: Some(LinkRulesSource::new(move || dvhub_drivers::plan::link_rules(&c.current().effective_config))),
        bus: Some(SharedBus::plant()),
        device_bus: Some(SharedBus::devices()),
        ..ClientOptions::default()
    }
}

/// Kein Rückfall-Ziel: der Schreibweg nennt Host und Port immer selbst (Wallbox, zweite GX, Spitzenkappung). Fehlt es, geht
/// nichts hinaus, nie an ein anderes Gerät.
pub fn kein_ziel() -> Endpoint {
    Arc::new(|| None)
}

/// Senke `inverter`: FC 6/16 über Modbus, `mqttWrite` über den laufenden MQTT-Transport (`dvhub-read`). Beide Wege sind immer
/// angeschlossen; welchen ein Lauf nimmt, entscheidet der Regeltakt aus seinem Konfig-Stand.
pub struct InverterSenke {
    modbus: ModbusSink,
    config: ConfigHandle,
    transport: dvhub_core::Slot<dyn MqttTransportPort>,
    publisher: Arc<dyn MqttPublisher>,
}

impl InverterSenke {
    pub fn new(ctx: &dvhub_core::Ctx, endpoint: Endpoint) -> Self {
        let transport = ctx.ports.mqtt_transport.clone();
        Self {
            modbus: ModbusSink::legacy(endpoint, &modbus_optionen(&ctx.config)),
            config: ctx.config.clone(),
            publisher: Arc::new(dvhub_core::MqttPortPublisher::new(transport.clone())),
            transport,
        }
    }

    /// Schema, Präfix/Portal und QoS wie der Transport sie aus derselben Konfig liest (`transport-mqtt.js:275–305`).
    fn mqtt(&self, cfg: &Value) -> MqttSink {
        let t = dvhub_read::transport::transport_config(cfg);
        let schema = match t.schema {
            dvhub_io::mqtt::Schema::Venus => MqttSchema::Venus { portal_id: t.portal_id.clone() },
            dvhub_io::mqtt::Schema::Dvhub => MqttSchema::Dvhub { prefix: dvhub_io::mqtt::dvhub_prefix(t.topic_prefix.as_deref()) },
        };
        MqttSink::new(schema, u8::from(t.qos >= 1.0), self.publisher.clone())
    }
}

fn ist_mqtt(op: &WireOp) -> bool {
    op.target.kind == Some(TargetKind::Mqtt)
}

impl Sink for InverterSenke {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.write_ack(op).await.map(|_| ())
    }

    async fn write_ack(&self, op: &WireOp) -> Result<SinkAck, SinkError> {
        if !ist_mqtt(op) {
            return self.modbus.write_ack(op).await;
        }
        let cfg = self.config.current();
        // Nach einem Konfig-Wechsel läuft bis zum nächsten Poll noch der alte Transport: neue Topics am alten Broker träfen
        // niemanden und gälten trotzdem als gesendet. Nicht senden, der nächste Takt holt es nach.
        if !self.transport.get().serves(&cfg.effective_config) {
            return Err(SinkError::NotSent("MQTT-Verbindung wird erneuert".into()));
        }
        // Not-Halt seit der Zulassung: der Sendeaufruf unten ist synchron, also hier die letzte Prüfung davor.
        if op.generation.is_some_and(|g| Some(g) != self.modbus.generation()) {
            return Err(SinkError::NotSent("verworfen (Sperrmarke)".into()));
        }
        self.mqtt(&cfg.effective_config).write_ack(op).await
    }

    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        if ist_mqtt(op) { self.mqtt(&self.config.current().effective_config).encode(op) } else { self.modbus.encode(op) }
    }

    async fn read_back(&self, device: &str, point: &str) -> ReadBack {
        self.modbus.read_back(device, point).await
    }

    fn fence(&self) {
        self.modbus.fence();
    }

    fn generation(&self) -> Option<u64> {
        self.modbus.generation()
    }

    /// Wie Node `inverterLegacySink`: alle drei Funktionen (FC 5 gibt es dort nicht).
    fn legacy_offered(&self, _sink: &str, func: LegacyFn) -> bool {
        func != LegacyFn::WriteCoil
    }

    /// Art nach dem Transport der Anlage (Node `transport.type`).
    fn legacy_kind(&self, _sink: &str) -> Option<TargetKind> {
        let cfg = self.config.current();
        let mqtt = cfg.effective_config.pointer("/victron/transport").and_then(Value::as_str) == Some("mqtt");
        Some(if mqtt { TargetKind::Mqtt } else { TargetKind::Modbus })
    }

    fn legacy_topic(&self, sink: &str, point: &str) -> Option<String> {
        self.mqtt(&self.config.current().effective_config).legacy_topic(sink, point)
    }
}

#[cfg(test)]
mod tests;
