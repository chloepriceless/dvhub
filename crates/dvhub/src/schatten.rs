//! Schatten-Betrieb (`DVHUB_SHADOW=1` zusammen mit `DVHUB_READ_ONLY=1`): `serve` rechnet mit dem echten Tor im Modus
//! `Shadow` („rechnet wie live, schreibt nie“, `dvhub-gate`), und jede Entscheidung (Schreibabsicht samt Urteil
//! `shadow_suppressed`, `skipped_unchanged`, `blocked_*`) landet hier in einer begrenzten, rotierenden NDJSON-Datei.
//!
//! * Datei: `DVHUB_SHADOW_EVENTS` (ohne Angabe nur Protokollzeile auf Stufe `debug`).
//! * Größe: `DVHUB_SHADOW_EVENTS_MAX_BYTES` (Vorgabe 4 MiB), dann wird zu `<Datei>.1` rotiert (die alte `.1` fällt weg):
//!   höchstens zwei Dateien, also höchstens das Doppelte auf der Platte.
//! * Wiederholungen derselben Entscheidung (gleicher Punkt, gleiches Urteil, gleicher Wert) werden gezählt und nur
//!   alle [`HEARTBEAT_MS`] als eine Zeile mit `wiederholt` geschrieben. Der Regeltakt reicht jeden Punkt in jedem Takt
//!   ein, ohne Verdichtung wären das Hunderttausende Zeilen am Tag.
//!
//! Nichts hiervon schreibt an ein Gerät: das Tor kommt im Modus `Shadow` nie bis zur Senke.

use dvhub_gate::EventOut;
use dvhub_record::write::WriteEvent;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

/// Eine unveränderte Entscheidung wird frühestens nach so vielen ms erneut geschrieben.
pub const HEARTBEAT_MS: i64 = 300_000;
/// Vorgabe für die Größe einer Datei.
pub const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Felder des Ereignisses, die in der Datei landen (der Rest, z. B. `inputs_ref`, `stateFlags`, ist für den Vergleich ohne Wert).
const KEEP: [&str; 10] = ["ts_ms", "target", "point", "value", "outcome", "detail", "kind", "action", "cause", "decision_id"];

struct Last {
    fingerprint: String,
    logged_at_ms: i64,
    suppressed: u64,
}

struct Inner {
    last: HashMap<String, Last>,
    file: Option<File>,
    size: u64,
}

pub struct SchattenEreignisse {
    path: Option<PathBuf>,
    max_bytes: u64,
    inner: Mutex<Inner>,
}

impl SchattenEreignisse {
    pub fn new(path: Option<PathBuf>, max_bytes: u64) -> Self {
        let size = path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
        Self { path, max_bytes: max_bytes.max(4096), inner: Mutex::new(Inner { last: HashMap::new(), file: None, size }) }
    }

    pub fn from_env() -> Self {
        let path = std::env::var_os("DVHUB_SHADOW_EVENTS").filter(|v| !v.is_empty()).map(PathBuf::from);
        let max =
            std::env::var("DVHUB_SHADOW_EVENTS_MAX_BYTES").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_MAX_BYTES);
        Self::new(path, max)
    }

    /// Ein Ereignis (als JSON, camelCase) verbuchen. Gibt die geschriebene Zeile zurück (Tests).
    pub fn record(&self, ev: &Value, now_ms: i64) -> Option<String> {
        let obj = ev.as_object()?;
        let get = |k: &str| obj.get(k).cloned().unwrap_or(Value::Null);
        let device = obj.get("target").and_then(|t| t.get("device")).and_then(Value::as_str).unwrap_or("?");
        let point = obj.get("point").and_then(Value::as_str).unwrap_or("?");
        let key = format!("{device}/{point}");
        let fingerprint = format!("{}|{}|{}", get("outcome"), get("detail"), get("value"));
        let mut inner = dvhub_core::disk::lock(&self.inner);
        let mut repeated = 0;
        match inner.last.get_mut(&key) {
            Some(l) if l.fingerprint == fingerprint && now_ms - l.logged_at_ms < HEARTBEAT_MS => {
                l.suppressed += 1;
                return None;
            }
            Some(l) => {
                repeated = l.suppressed;
                l.fingerprint = fingerprint;
                l.logged_at_ms = now_ms;
                l.suppressed = 0;
            }
            None => {
                inner.last.insert(key, Last { fingerprint, logged_at_ms: now_ms, suppressed: 0 });
            }
        }
        let mut line: Map<String, Value> = Map::new();
        for k in KEEP {
            if let Some(v) = obj.get(k) {
                line.insert(k.to_string(), v.clone());
            }
        }
        line.insert("geschriebenMs".into(), json!(now_ms));
        line.insert("wiederholt".into(), json!(repeated));
        let text = Value::Object(line).to_string();
        self.append(&mut inner, &text);
        Some(text)
    }

    fn append(&self, inner: &mut Inner, text: &str) {
        dvhub_core::disk::blocking(|| {
            let Some(path) = &self.path else {
                tracing::debug!(target: "dvhub::schatten", "{text}");
                return;
            };
            if inner.size >= self.max_bytes {
                inner.file = None;
                let mut old = path.clone().into_os_string();
                old.push(".1");
                if let Err(e) = std::fs::rename(path, PathBuf::from(old)) {
                    tracing::warn!("Schatten-Ereignisse: Rotation: {e}");
                }
                inner.size = 0;
            }
            if inner.file.is_none() {
                match OpenOptions::new().create(true).append(true).open(path) {
                    Ok(f) => inner.file = Some(f),
                    Err(e) => {
                        tracing::warn!("Schatten-Ereignisse: {}: {e}", path.display());
                        return;
                    }
                }
            }
            if let Some(f) = inner.file.as_mut() {
                let bytes = format!("{text}\n");
                if f.write_all(bytes.as_bytes()).is_ok() {
                    inner.size += bytes.len() as u64;
                }
            }
        })
    }
}

impl EventOut for SchattenEreignisse {
    fn emit(&self, ev: &WriteEvent) {
        if let Ok(v) = serde_json::to_value(ev) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            self.record(&v, now);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn ev(value: i64, outcome: &str) -> Value {
        json!({"ts_ms": 1, "target": {"kind": "modbus", "device": "inverter"}, "point": "gridSetpointW", "value": value,
               "outcome": outcome, "detail": null, "kind": "write", "action": "command", "cause": {"source": "rule:x", "gates": []},
               "decision_id": "eval-1-gridSetpointW", "inputs_ref": null})
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-schatten-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("ereignisse.ndjson")
    }

    #[test]
    fn gleiche_entscheidung_wird_gezaehlt_nicht_geschrieben() {
        let s = SchattenEreignisse::new(None, 1 << 20);
        assert!(s.record(&ev(-100, "shadow_suppressed"), 0).is_some());
        for t in 1..50 {
            assert!(s.record(&ev(-100, "shadow_suppressed"), t * 2000).is_none(), "{t}");
        }
        // anderer Wert → neue Zeile, und sie trägt die Zahl der unterdrückten Wiederholungen
        let l: Value = serde_json::from_str(&s.record(&ev(-50, "shadow_suppressed"), 100_000).unwrap()).unwrap();
        assert_eq!((l["value"].clone(), l["wiederholt"].clone()), (json!(-50), json!(49)));
        // Heartbeat: nach 5 min wieder eine Zeile
        assert!(s.record(&ev(-50, "shadow_suppressed"), 100_000 + HEARTBEAT_MS - 1).is_none());
        assert!(s.record(&ev(-50, "shadow_suppressed"), 100_000 + HEARTBEAT_MS).is_some());
        // anderes Urteil beim gleichen Wert zählt als Änderung
        assert!(s.record(&ev(-50, "blocked_gate"), 100_000 + HEARTBEAT_MS + 1).is_some());
    }

    #[test]
    fn datei_rotiert_und_bleibt_begrenzt() {
        let p = tmp("rot");
        let s = SchattenEreignisse::new(Some(p.clone()), 4096);
        for i in 0..400 {
            s.record(&ev(i, "shadow_suppressed"), i * 10);
        }
        let a = std::fs::metadata(&p).unwrap().len();
        let mut old = p.clone().into_os_string();
        old.push(".1");
        let b = std::fs::metadata(PathBuf::from(old)).unwrap().len();
        assert!(a < 4096 + 600 && b < 4096 + 600 && b > 0, "{a} {b}");
        let dir = p.parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2, "nie mehr als zwei Dateien");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nur_benannte_felder_landen_in_der_datei() {
        let s = SchattenEreignisse::new(None, 1 << 20);
        let l: Value = serde_json::from_str(&s.record(&ev(1, "shadow_suppressed"), 5).unwrap()).unwrap();
        assert!(l.get("inputs_ref").is_none() && l.get("point").is_some());
    }
}
