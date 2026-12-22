//! `dvhub.input/1` – Eingangsaufzeichnung (ENTWURF für den Node-Recorder E3 und das Replay).
//!
//! Ein Replay braucht je Takt genau die Eingänge, die Node gesehen hat: Modbus-Reads mit
//! Rohwörtern **und** Fehlern/Latenz (davon hängen Frische, T-0075 und Backoff ab),
//! MQTT-Nachrichten mit Empfangszeit, HTTP-Antworten (Preise, Prognosen) mit Zeit, den
//! Takt-Anstoß selbst, Config-Revisionen und beim Start die Zustandsdateien
//! (STEUERLOGIK-INVENTAR.md §4.1). Felder sind bewusst flach, damit Node sie billig schreibt.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_ID: &str = "dvhub.input/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SchemaTag {
    #[serde(rename = "dvhub.input/1")]
    V1,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InputEvent {
    pub schema: SchemaTag,
    #[serde(rename = "impl")]
    pub implementation: crate::write::Impl,
    /// Empfangs-/Abschlusszeit beim Erzeuger, ms seit Epoche.
    pub ts_ms: i64,
    /// Laufende Nummer im Strom (lückenlos; Lücke = verlorene Zeilen).
    pub seq: u64,
    #[serde(flatten)]
    pub payload: InputPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputPayload {
    /// Ein Modbus-Lesezugriff (Antwort oder Fehler).
    ModbusRead {
        device: String,
        host: String,
        port: u16,
        unit_id: u8,
        fc: u8,
        address: u16,
        quantity: u16,
        /// Rohwörter bei Erfolg.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        words: Option<Vec<u16>>,
        /// Fehlertext wie in Node (`modbus timeout`, `modbus exception 2`, …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        latency_ms: f64,
    },
    MqttMessage {
        topic: String,
        payload: String,
        #[serde(default)]
        retained: bool,
    },
    HttpResponse {
        url: String,
        status: u16,
        /// Antwortkörper (oder sein sha256, wenn zu groß; dann `body_sha256`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_sha256: Option<String>,
    },
    /// Takt-Anstoß: im Abgriff-Schatten stößt Node den Rust-Takt an (gleiche `seq`).
    Tick {
        #[serde(rename = "loop")]
        loop_: crate::write::Loop,
        tick_seq: u64,
    },
    /// Eingehendes Ereignis (API-Aufruf, DV-Write, EEBUS-Nachricht, Not-Halt …).
    Event {
        source: String,
        name: String,
        #[serde(default)]
        data: serde_json::Value,
    },
    /// Neue effektive Config (Hash + optional Inhalt ohne Geheimnisse).
    ConfigRev {
        rev: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redacted: Option<serde_json::Value>,
    },
    /// Zustandsdatei beim Start (control_state.json, dv_seq_saved.json, …).
    StateFile {
        name: String,
        /// Inhalt oder `null`, wenn die Datei fehlt; `error`, wenn sie unlesbar war.
        #[serde(default)]
        content: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

pub fn json_schema() -> String {
    let s = schemars::schema_for!(InputEvent);
    serde_json::to_string_pretty(&s).unwrap_or_default() + "\n"
}
