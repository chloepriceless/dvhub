//! MQTT-Senke: Sollwerte an die Victron-GX (Venus `W/<portalId>/…`, Nutzlast `{"value": x}`) oder an eine Brücke im
//! DVhub-Schema (`<prefix>/control/…/set`, Nutzlast als Text) – Node `transport-mqtt.js` `mqttWrite` @84694cce.
//!
//! Zustellung wie Node `classifySinkResult('mqtt', …)`:
//! * ohne Broker (`pushOnly`): nichts gesendet, der Wert liegt abholbereit (`/api/integration/loxone`) →
//!   `unknown` + `pickupPending`;
//! * mit Broker: QoS 0 an den Client übergeben, keine Quittung der Gegenstelle → `unknown` + `no_ack`; nur wenn der
//!   Publisher die Wirkung belegt (`acked`), `acked`;
//! * Fehler (nicht verbunden, Publish gescheitert) → `unknown` wie Node `classifySinkError` (kein Raten aus
//!   Meldungstexten); ein Publisher, der „nachweislich nicht gesendet“ meint, sagt es ausdrücklich
//!   ([`PublishError::NotSent`]).
//!
//! * Lese-Modus des Transports ([`PublishError::ReadOnly`], P05 `MqttTransportPort::publish` → `Err((true, …))`) →
//!   `notSent` wie Node `classifySinkError(ReadOnlyViolation)`.
//!
//! Abweichung P03-2: Ein Punkt ohne Topic ist für Vertragsoperationen in Rust ein Kodierfehler (`blocked_gate`/`encode`,
//! nie gesendet); Node wirft erst in der Senke („Kein MQTT-Write-Mapping“) und ordnet das als `unknown` ein. Auf dem
//! Roh-Weg (`legacy.fn = 'mqttWrite'`, WUNSCH-P02-4 Nr. 2) wie Node: Fehler der Senke, `unknown`.
//!
//! Den Transport liefert P05 als `dvhub_core::ports::MqttTransportPort`; `dvhub_core::gate::MqttPortPublisher` macht
//! daraus einen [`MqttPublisher`] (dvhub-gate kennt dvhub-core nicht).

use super::{BoxFut, value_text};
use crate::{ReadBack, Sink, SinkAck, SinkError, WireOp};
use dvhub_record::write::EngValue;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Topic-Schema der MQTT-Verbindung (Node `buildVenusTopics` / `buildDvhubTopics`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqttSchema {
    /// Victron Venus OS: `W/<portalId>/settings/0/Settings/…`, Nutzlast JSON `{"value": x}`.
    Venus { portal_id: String },
    /// DVhub-Schema (Brücke, z. B. Deye über Node-RED): `<prefix>/control/<name>/set`, Nutzlast `String(value)`.
    Dvhub { prefix: String },
}

impl MqttSchema {
    /// Schreib-Topics je Punkt (Node `WRITE_TOPICS`).
    pub fn write_topics(&self) -> BTreeMap<&'static str, String> {
        match self {
            Self::Venus { portal_id } => {
                let t = |p: &str| format!("W/{portal_id}/settings/0/Settings/{p}");
                [
                    ("gridSetpointW", t("CGwacs/AcPowerSetPoint")),
                    ("chargeCurrentA", t("SystemSetup/MaxChargeCurrent")),
                    ("minSocPct", t("CGwacs/BatteryLife/MinimumSocLimit")),
                    ("maxDischargeW", t("CGwacs/MaxDischargePower")),
                    ("feedExcessDcPv", t("CGwacs/OvervoltageFeedIn")),
                    ("dontFeedExcessAcPv", t("CGwacs/PreventFeedback")),
                ]
                .into_iter()
                .collect()
            }
            Self::Dvhub { prefix } => {
                let t = |p: &str| format!("{prefix}/control/{p}/set");
                [
                    ("gridSetpointW", t("grid_setpoint_w")),
                    ("chargeCurrentA", t("charge_current_a")),
                    ("minSocPct", t("min_soc_pct")),
                    ("maxDischargeW", t("max_discharge_w")),
                ]
                .into_iter()
                .collect()
            }
        }
    }

    /// Nutzlast (Node `encodeWrite`): DVhub-Schema `String(value)`, sonst `JSON.stringify({ value })`.
    pub fn payload(&self, v: &EngValue) -> Vec<u8> {
        match self {
            Self::Dvhub { .. } => value_text(v).into_bytes(),
            Self::Venus { .. } => serde_json::json!({ "value": crate::policy::js_value(v) }).to_string().into_bytes(),
        }
    }
}

/// Ausgang eines Publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PublishAck {
    /// Wirkung belegt (z. B. Rücklesung des `N/`-Topics mit dem neuen Wert) – sonst nur übergeben.
    pub acked: bool,
}

/// Fehler eines Publish.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PublishError {
    /// Nachweislich nicht gesendet (z. B. Warteschlange voll, vor dem Socket verworfen).
    #[error("nicht gesendet: {0}")]
    NotSent(String),
    /// Vom Lese-Modus des Transports abgelehnt (Node `ReadOnlyViolation`) – nicht gesendet.
    #[error("{0}")]
    ReadOnly(String),
    /// Alles andere – Ausgang unbestimmt (Node: `unknown`).
    #[error("{0}")]
    Other(String),
}

/// Die MQTT-Verbindung, wie die Senke sie braucht (Umsetzung: P05, `rumqttc`).
pub trait MqttPublisher: Send + Sync + 'static {
    /// Ohne Broker konfiguriert (Node `pushOnly`): es wird nie gesendet.
    fn push_only(&self) -> bool;
    fn connected(&self) -> bool;
    fn publish<'a>(&'a self, topic: &'a str, payload: Vec<u8>, qos: u8) -> BoxFut<'a, Result<PublishAck, PublishError>>;
    /// Zuletzt gelesener Wert eines Punkts (Venus `N/…`-Cache) für die Besitzprüfung; `None` = nicht lesbar.
    fn read_point(&self, _point: &str) -> Option<EngValue> {
        None
    }
}

/// MQTT-Senke für ein Gerät (Punkte → Topics aus dem Schema, optional ergänzt).
pub struct MqttSink {
    schema: MqttSchema,
    topics: BTreeMap<String, String>,
    qos: u8,
    publisher: Arc<dyn MqttPublisher>,
}

impl MqttSink {
    pub fn new(schema: MqttSchema, qos: u8, publisher: Arc<dyn MqttPublisher>) -> Self {
        let topics = schema.write_topics().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        Self { schema, topics, qos, publisher }
    }

    /// Weiteres Topic für einen Punkt (z. B. Wallbox/Gerät per `mqtt_publish`).
    pub fn with_topic(mut self, point: &str, topic: &str) -> Self {
        self.topics.insert(point.to_string(), topic.to_string());
        self
    }

    pub fn topic(&self, point: &str) -> Option<&str> {
        self.topics.get(point).map(String::as_str)
    }
}

impl Sink for MqttSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.write_ack(op).await.map(|_| ())
    }

    async fn write_ack(&self, op: &WireOp) -> Result<SinkAck, SinkError> {
        // Reihenfolge wie Node `mqttWrite`: Topic, (Lese-Modus: im Tor), ohne Broker, Verbindung, Publish.
        let Some(topic) = op.wire.topic.clone().or_else(|| self.topic(&op.point).map(str::to_string)) else {
            // Node: Error ohne Zustellangabe → classifySinkError → unknown.
            return Err(SinkError::Unknown(format!("Kein MQTT-Write-Mapping für: {}", op.point)));
        };
        if self.publisher.push_only() {
            return Ok(SinkAck::pickup_pending());
        }
        if !self.publisher.connected() {
            // Node: Error('MQTT nicht verbunden') → classifySinkError → unknown.
            return Err(SinkError::Unknown("MQTT nicht verbunden".into()));
        }
        match self.publisher.publish(&topic, self.schema.payload(&op.value), self.qos).await {
            Ok(PublishAck { acked: true }) => Ok(SinkAck::acked()),
            Ok(_) => Ok(SinkAck::no_ack()),
            Err(PublishError::NotSent(m) | PublishError::ReadOnly(m)) => Err(SinkError::NotSent(m)),
            Err(PublishError::Other(m)) => Err(SinkError::Unknown(m)),
        }
    }

    async fn read_back(&self, _device: &str, point: &str) -> ReadBack {
        match self.publisher.read_point(point) {
            Some(v) => ReadBack::Value(v),
            None => ReadBack::Unsupported,
        }
    }

    /// Roh-Weg: nur `mqttWrite` (Node `inverterLegacySink(transport).legacy.mqttWrite`).
    fn legacy_offered(&self, _sink: &str, func: crate::LegacyFn) -> bool {
        func == crate::LegacyFn::MqttWrite
    }

    fn legacy_kind(&self, _sink: &str) -> Option<dvhub_record::write::TargetKind> {
        Some(dvhub_record::write::TargetKind::Mqtt)
    }

    fn legacy_topic(&self, _sink: &str, point: &str) -> Option<String> {
        self.topic(point).map(str::to_string)
    }

    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        let Some(topic) = self.topic(&op.point) else { return Err(format!("Kein MQTT-Write-Mapping für: {}", op.point)) };
        op.wire.topic = Some(topic.to_string());
        Ok(())
    }
}
