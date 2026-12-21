//! Ports `Telemetry` (`dvhub-read` liefert die Live-Werte) und `TelemetrySink` (`dvhub-store` schreibt sie und Steuerereignisse weg).

pub use dvhub_types::telemetry::{LiveSample, LiveSnapshot, SampleSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::watch;

/// Live-Werte lesen (Node `state.meter`/`state.victron` + `telemetry-runtime.js`).
pub trait Telemetry: Send + Sync {
    /// Letzter Wert je Reihe.
    fn snapshot(&self) -> Arc<LiveSnapshot>;
    /// Änderungen abonnieren (ein neuer Stand je Poll-Durchlauf).
    fn subscribe(&self) -> watch::Receiver<Arc<LiveSnapshot>>;
}

/// Leer: keine Werte; das Abo liefert nie einen neuen Stand.
pub struct NoTelemetry {
    tx: watch::Sender<Arc<LiveSnapshot>>,
}

impl Default for NoTelemetry {
    fn default() -> Self {
        Self { tx: watch::channel(Arc::new(LiveSnapshot::default())).0 }
    }
}

impl Telemetry for NoTelemetry {
    fn snapshot(&self) -> Arc<LiveSnapshot> {
        self.tx.borrow().clone()
    }
    fn subscribe(&self) -> watch::Receiver<Arc<LiveSnapshot>> {
        self.tx.subscribe()
    }
}

/// Ein Steuerereignis (Tabelle `control_events`, Node `telemetryStore.writeControlEvent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlEvent {
    /// Wanduhr (ms).
    pub ts_ms: i64,
    /// Node `eventType` (`control_write`, `schedule_apply`, …).
    pub event_type: String,
    /// Ziel (`gridSetpointW`, `feedExcessDcPv`, …).
    pub target: Option<String>,
    pub value_num: Option<f64>,
    pub value_text: Option<String>,
    pub reason: Option<String>,
    /// Regelquelle (`schedule`, `eos`, `manual`, …).
    pub source: Option<String>,
    /// Wer (Node `actorContext`: `actor_ip`, `actor_ua`, `actor_session`); `None` bei Takt/Wächter.
    pub actor: Option<crate::events::Actor>,
    /// Zusatzfelder wortgleich wie Node.
    pub meta: Value,
}

/// Messwerte und Steuerereignisse wegschreiben. Darf nicht blockieren: der Anbieter puffert (Node
/// `liveTelemetryBuffer`/`controlEventBuffer`) und schreibt in Paketen; beim Herunterfahren leert er in der Stufe
/// [`crate::StopStage::Drain`].
pub trait TelemetrySink: Send + Sync {
    fn push(&self, samples: &[LiveSample]);
    /// Wie [`Self::push`] für einen Abfragezyklus des Pollers, mit dessen Takt in Sekunden (Node `capture({resolutionSeconds})`):
    /// die erste Probe nach dem Start trägt diesen Abstand statt einer Sekunde (V-DB P2). Vorgabe: [`Self::push`].
    fn push_polled(&self, samples: &[LiveSample], _resolution_seconds: f64) {
        self.push(samples);
    }
    fn push_event(&self, ev: ControlEvent);
    /// Fertige Zeilen in Node-Form (`{seriesKey, scope, source, quality, ts, resolutionSeconds, value, valueText, unit,
    /// meta}`) mit in das nächste Paket der Live-Werte (Node `ctx.enqueueTelemetry(rows)` →
    /// `liveTelemetryBuffer.enqueue`, ohne Puffer `telemetryStore.writeSamples(rows)`); z. B. TeslaMate
    /// `historiseField`. Darf nicht blockieren. Vorgabe: verwerfen (wie Node ohne Store).
    fn enqueue_rows(&self, _rows: Vec<Value>) {}
}

/// Leer: verwirft alles (Telemetrie aus, wie Node ohne `telemetry.enabled`).
pub struct NoTelemetrySink;

impl TelemetrySink for NoTelemetrySink {
    fn push(&self, _samples: &[LiveSample]) {}
    fn push_event(&self, _ev: ControlEvent) {}
}
