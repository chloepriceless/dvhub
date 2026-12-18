//! Senken des Schreibtors außer Modbus ([`crate::modbus_sink`]): MQTT (Venus/Brücke, DVhub-Schema), HTTP (Wallboxen,
//! Geräte), EEBUS (Befehle an den Go-Hilfsprozess über stdin), OCPP (DVhubs Zentrale) und der Abholpuffer – dazu der
//! Verteiler [`SinkRouter`], der jedem Gerät seine Senke zuordnet (A12: geschrieben wird nur durchs Tor, auch MQTT,
//! HTTP, EEBUS-Grenzen, OCPP).
//!
//! Die Transporte selbst gehören anderen Paketen (MQTT-Verbindung P05, Wallbox-HTTP und OCPP-Zentrale P08,
//! EEBUS-Prozess P18). Sie kommen hier als schmale, objekt-sichere Schnittstellen herein ([`mqtt::MqttPublisher`],
//! [`http::HttpTransport`], [`eebus::EebusChannel`], [`ocpp::OcppChannel`]); die Senke kodiert das Ziel
//! ([`crate::Sink::encode`], steht im Ereignis der Draht-Ebene) und ordnet den Ausgang in die vier Zustellwerte ein
//! (Node `services/gate/delivery.js` `classifySinkResult`/`classifySinkError`, B.5, H-6).

pub mod eebus;
pub mod http;
pub mod mqtt;
pub mod ocpp;
pub mod pickup;

use crate::{ReadBack, Sink, SinkAck, SinkError, WireOp};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Zukunft hinter einer objekt-sicheren Schnittstelle.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Objekt-sichere Fassung von [`Sink`] (für den Verteiler). Jede [`Sink`] ist eine.
pub trait DynSink: Send + Sync + 'static {
    fn write_ack_dyn<'a>(&'a self, op: &'a WireOp) -> BoxFut<'a, Result<SinkAck, SinkError>>;
    fn read_back_dyn<'a>(&'a self, device: &'a str, point: &'a str) -> BoxFut<'a, ReadBack>;
    fn encode_dyn(&self, op: &mut WireOp) -> Result<(), String>;
    fn fence_dyn(&self);
    fn generation_dyn(&self) -> Option<u64>;
    fn fence_device_dyn(&self, device: &str);
    fn generation_for_dyn(&self, device: &str) -> Option<u64>;
    fn legacy_offered_dyn(&self, sink: &str, func: crate::LegacyFn) -> bool;
    fn legacy_kind_dyn(&self, sink: &str) -> Option<dvhub_record::write::TargetKind>;
    fn legacy_topic_dyn(&self, sink: &str, point: &str) -> Option<String>;
}

impl<S: Sink> DynSink for S {
    fn write_ack_dyn<'a>(&'a self, op: &'a WireOp) -> BoxFut<'a, Result<SinkAck, SinkError>> {
        Box::pin(self.write_ack(op))
    }
    fn read_back_dyn<'a>(&'a self, device: &'a str, point: &'a str) -> BoxFut<'a, ReadBack> {
        Box::pin(self.read_back(device, point))
    }
    fn encode_dyn(&self, op: &mut WireOp) -> Result<(), String> {
        self.encode(op)
    }
    fn fence_dyn(&self) {
        self.fence();
    }
    fn generation_dyn(&self) -> Option<u64> {
        self.generation()
    }
    fn fence_device_dyn(&self, device: &str) {
        self.fence_device(device);
    }
    fn generation_for_dyn(&self, device: &str) -> Option<u64> {
        self.generation_for(device)
    }
    fn legacy_offered_dyn(&self, sink: &str, func: crate::LegacyFn) -> bool {
        self.legacy_offered(sink, func)
    }
    fn legacy_kind_dyn(&self, sink: &str) -> Option<dvhub_record::write::TargetKind> {
        self.legacy_kind(sink)
    }
    fn legacy_topic_dyn(&self, sink: &str, point: &str) -> Option<String> {
        self.legacy_topic(sink, point)
    }
}

/// Fehler beim Anschließen einer Senke.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttachError {
    /// Gerätename leer (Node `attachSink('')` → `TypeError`).
    #[error("Senke ohne Gerätenamen")]
    EmptyDevice,
    /// Zwei Schreiber unter demselben Gerätenamen wären ein Verdrahtungsfehler (R-T4, Node „schon angeschlossen“).
    #[error("Senke {0} ist schon angeschlossen")]
    AlreadyAttached(String),
}

/// Verteiler: je Gerät genau eine Senke (Node: `policy.sink` → `sinks[name]`; in Rust ist der Gerätename der Schlüssel,
/// T5-4). Ein Gerät ohne Senke ist nicht erreichbar → nachweislich nicht gesendet (Node `no_sink`).
///
/// Sperrmarke (R-L6, A13): Der Verteiler hat eine eigene Generation. [`Sink::fence`] erhöht sie und zäunt **jede**
/// angeschlossene Senke; ein Write, der unter einer älteren Generation zugelassen wurde, geht nicht mehr an die Senke.
/// Danach übernimmt die Senke mit ihrer eigenen Generation (Transport-Warteschlange).
#[derive(Default)]
pub struct SinkRouter {
    routes: RwLock<BTreeMap<String, Arc<dyn DynSink>>>,
    generation: AtomicU64,
    /// Zusätzliche Entwertungen je Gerät ([`Sink::fence_device`]).
    device_generation: RwLock<BTreeMap<String, u64>>,
}

impl SinkRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Senke für ein Gerät anschließen (genau einmal je Gerät).
    pub fn attach(&self, device: &str, sink: Arc<dyn DynSink>) -> Result<(), AttachError> {
        if device.is_empty() {
            return Err(AttachError::EmptyDevice);
        }
        let mut r = self.routes.write().unwrap_or_else(|e| e.into_inner());
        if r.contains_key(device) {
            return Err(AttachError::AlreadyAttached(device.to_string()));
        }
        r.insert(device.to_string(), sink);
        Ok(())
    }

    /// Senke lösen (Gerät aus der Config entfernt). Ein laufender Write an sie läuft zu Ende.
    pub fn detach(&self, device: &str) -> bool {
        self.routes.write().unwrap_or_else(|e| e.into_inner()).remove(device).is_some()
    }

    pub fn devices(&self) -> Vec<String> {
        self.routes.read().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }

    fn route(&self, device: &str) -> Option<Arc<dyn DynSink>> {
        self.routes.read().unwrap_or_else(|e| e.into_inner()).get(device).cloned()
    }
}

impl Sink for SinkRouter {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.write_ack(op).await.map(|_| ())
    }

    async fn write_ack(&self, op: &WireOp) -> Result<SinkAck, SinkError> {
        let Some(sink) = self.route(&op.device) else { return Err(SinkError::NotSent(format!("keine Senke für {}", op.device))) };
        let mut child = op.clone();
        // Erst die Generation der Senke lesen, dann die eigene prüfen: `fence` erhöht zuerst die eigene. Ein Zaun
        // dazwischen fällt so entweder hier auf oder die Senke verwirft vor dem Draht – nie bekommt ein alter Befehl die
        // neue Generation.
        child.generation = sink.generation_for_dyn(&op.device);
        // Unter einer älteren Verteiler-Generation zugelassen (Not-Halt, engere Freigabe, neue Epoche dazwischen).
        if op.generation.is_some_and(|g| Some(g) != self.generation_for(&op.device)) {
            return Err(SinkError::NotSent("verworfen (Sperrmarke)".into()));
        }
        sink.write_ack_dyn(&child).await
    }

    async fn read_back(&self, device: &str, point: &str) -> ReadBack {
        match self.route(device) {
            Some(s) => s.read_back_dyn(device, point).await,
            None => ReadBack::Unsupported,
        }
    }

    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        match self.route(&op.device) {
            Some(s) => s.encode_dyn(op),
            None => Ok(()),
        }
    }

    fn fence(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let all: Vec<_> = self.routes.read().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for s in all {
            s.fence_dyn();
        }
    }

    fn generation(&self) -> Option<u64> {
        Some(self.generation.load(Ordering::SeqCst))
    }

    /// Erst die Zählung des Geräts, dann seine Senke (gleiche Reihenfolge wie [`Self::fence`]). Ein Gerät ohne eigene
    /// Senke kann unter fremdem Senkennamen schreiben: dann alles.
    fn fence_device(&self, device: &str) {
        let Some(sink) = self.route(device) else { return self.fence() };
        *self.device_generation.write().unwrap_or_else(|e| e.into_inner()).entry(device.to_string()).or_default() += 1;
        sink.fence_device_dyn(device);
    }

    /// Summe beider Zählungen: beide steigen nur, jede Entwertung ergibt also einen neuen Wert.
    fn generation_for(&self, device: &str) -> Option<u64> {
        let d = self.device_generation.read().unwrap_or_else(|e| e.into_inner()).get(device).copied().unwrap_or(0);
        Some(self.generation.load(Ordering::SeqCst) + d)
    }

    /// Roh-Weg (Modbus und MQTT): die Route `sink` (Gerätename) muss da sein und die Funktion anbieten (Node `no_sink`).
    fn legacy_offered(&self, sink: &str, func: crate::LegacyFn) -> bool {
        self.route(sink).is_some_and(|s| s.legacy_offered_dyn(sink, func))
    }

    fn legacy_kind(&self, sink: &str) -> Option<dvhub_record::write::TargetKind> {
        self.route(sink).and_then(|s| s.legacy_kind_dyn(sink))
    }

    fn legacy_topic(&self, sink: &str, point: &str) -> Option<String> {
        self.route(sink).and_then(|s| s.legacy_topic_dyn(sink, point))
    }
}

/// Wert als Text für Nutzlasten und Vorlagen: ganze Zahlen ohne `.0` (wie JavaScript `String(value)`).
pub(crate) fn value_text(v: &dvhub_record::write::EngValue) -> String {
    match crate::policy::js_value(v) {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    }
}
