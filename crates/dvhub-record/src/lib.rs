//! Gemeinsame Aufzeichnungsformate für Node (Recorder, E3) und Rust (Schreibtor, Replay, Schatten).
//!
//! * [`write`] – `dvhub.write/2`: ein Ereignis je Schreibabsicht, **auch Nicht-Writes** (übersprungen, gesperrt),
//!   zwei Ebenen `semantic`/`wire` über `decision_id`/`op_id` verknüpft. Das Schema ist eine Datei für beide Seiten:
//!   `schema/dvhub.write.2.json` im Repo-Wurzelordner, mit Hash-Test (`tests/schema.rs`); Feldnamen wie das Node-Tor.
//! * [`input`] – `dvhub.input/1` (Entwurf): Eingänge eines Takts (Modbus-Read mit Frische und
//!   Fehler, MQTT-Nachricht, HTTP-Antwort, Takt-Anstoß, Config-Revision, Zustandsdatei). Sein JSON-Schema unter
//!   `crates/dvhub-record/schema/` wird aus den Typen erzeugt (`cargo run -p dvhub-record --example gen-record-schema`).

pub mod input;
pub mod write;

/// Eine NDJSON-Zeile lesen (eine Zeile = ein Ereignis).
pub fn parse_line<T: serde::de::DeserializeOwned>(line: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line)
}

/// Ein Ereignis als NDJSON-Zeile (ohne Zeilenumbruch) schreiben.
pub fn to_line<T: serde::Serialize>(ev: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(ev)
}
