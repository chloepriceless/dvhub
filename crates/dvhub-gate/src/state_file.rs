//! `control_state.json` – Not-Halt über Neustarts (gleiches Format wie Node, damit 1.0.x die Datei
//! nach einem Rückweg weiter liest): `{"discretionaryWritesPaused":bool,"pausedAt":ms,"pausedBy":str|null}`.
//!
//! **Abweichung von Node (gewollt, Christin):** Node startet bei unlesbarer Datei im Normalbetrieb
//! (fail-open, `server.js:1200-1203`). Rust startet dann **im Not-Halt ohne Neutralisierung** und
//! meldet einen Alarm. Fehlt die Datei (Erstinstallation), ist das normal.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlState {
    pub discretionary_writes_paused: bool,
    #[serde(default)]
    pub paused_at: i64,
    #[serde(default)]
    pub paused_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Loaded {
    /// Datei fehlt → Normalbetrieb.
    Missing,
    /// Gelesen und gültig.
    Ok(ControlState),
    /// Unlesbar/ungültig → Not-Halt + Alarm (fail-closed).
    Unreadable(String),
}

pub fn load(path: &Path) -> Loaded {
    let text = match std::fs::read(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
        Err(e) => return Loaded::Unreadable(format!("lesen: {e}")),
    };
    let v: serde_json::Value = match serde_json::from_slice(&text) {
        Ok(v) => v,
        Err(e) => return Loaded::Unreadable(format!("JSON: {e}")),
    };
    from_value(&v)
}

/// Strukturprüfung eines gelesenen Zustands (auch für das Replay, Codex 1bf4e88 P2).
pub fn from_value(v: &serde_json::Value) -> Loaded {
    // Node liest nur `discretionaryWritesPaused === true`; alles andere ist „nicht pausiert“.
    // Fail-closed heißt hier: Struktur muss ein Objekt mit Bool-Feld sein, sonst unlesbar.
    let Some(o) = v.as_object() else { return Loaded::Unreadable("Wurzel ist kein Objekt".into()) };
    match o.get("discretionaryWritesPaused") {
        Some(serde_json::Value::Bool(b)) => Loaded::Ok(ControlState {
            discretionary_writes_paused: *b,
            paused_at: o.get("pausedAt").and_then(serde_json::Value::as_i64).unwrap_or(0),
            paused_by: o.get("pausedBy").and_then(|x| x.as_str().map(str::to_string)),
        }),
        other => Loaded::Unreadable(format!("discretionaryWritesPaused fehlt oder ist kein Bool: {other:?}")),
    }
}

/// Atomar schreiben (tmp + rename) wie `atomicWriteControlState`; zusätzlich fsync.
pub fn save(path: &Path, st: &ControlState) -> std::io::Result<()> {
    dvhub_types::disk::blocking(|| {
        use std::io::Write;
        let tmp: PathBuf = {
            let mut p = path.as_os_str().to_owned();
            p.push(".tmp");
            p.into()
        };
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(serde_json::to_string(st).map_err(std::io::Error::other)?.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        // Ohne fsync des Verzeichnisses kann nach Stromausfall der alte Stand zurückkommen (Codex 76df P2).
        // Nach dem rename liegt die neue Datei schon da: ein Fehler hier ist nur eine Warnung, kein
        // „nicht gespeichert“ (sonst glaubte der Aufrufer den alten Zustand, Codex 2f2a6a1 P2).
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
            && let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all())
        {
            tracing::warn!("control_state.json: Verzeichnis-fsync fehlgeschlagen ({e}) – Datei ist ersetzt");
        }
        Ok(())
    })
}
