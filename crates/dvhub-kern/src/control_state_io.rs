//! Not-Halt-Zustand auf der Platte (`control_state.json`), fail-closed.
//!
//! Port von Node `control-state-io.js` @84694cce (+ `server.js` `persistControlState`/`loadControlState`):
//! * Schreiben atomar über `<datei>.tmp` + `rename` (kein `fsync`, wie Node).
//! * Lesen unterscheidet **fehlt** (Erstinstallation → normal starten), **unlesbar** (Datei da, aber kein JSON oder
//!   ohne Boolean `discretionaryWritesPaused` → fail-safe im Not-Halt starten, Christin 10.11.2026) und **gültig**.

use serde_json::{Value, json};
use std::path::Path;

/// Dateiname im Datenverzeichnis.
pub const FILE_NAME: &str = "control_state.json";
/// Nur 1.1, nur im Not-Halt und nur, wenn etwas offen ist: je Ziel ein Eintrag mit Wert, Stand und Versuchen (`halt_retry`). Node und ältere
/// Stände übergehen das Feld.
pub const RELEASE_OPEN: &str = "releaseOpen";

/// Vorgemerkte Schreibvorgänge von `control_state.json`: es gilt immer der jüngste Stand.
#[derive(Debug)]
pub(crate) struct ControlFile {
    queue: std::sync::Mutex<Queued>,
    /// Nummer des zuletzt geschriebenen Stands und ob es gelang.
    pub(crate) done: tokio::sync::watch::Sender<(u64, bool)>,
}

#[derive(Debug, Default)]
pub(crate) struct Queued {
    pub(crate) view: Value,
    pub(crate) seq: u64,
    /// Ein Schreiber läuft und nimmt Jüngeres mit.
    pub(crate) writing: bool,
    /// Wer gedrückt bzw. aufgehoben hat, bis dessen Stand geschrieben ist.
    pub(crate) actor: Option<dvhub_core::Actor>,
}

impl Default for ControlFile {
    fn default() -> Self {
        Self { queue: Default::default(), done: tokio::sync::watch::Sender::new((0, true)) }
    }
}

impl ControlFile {
    pub(crate) fn queue(&self) -> std::sync::MutexGuard<'_, Queued> {
        self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Ergebnis von [`read_control_state`] (Node `{status, saved?, error?}`).
#[derive(Debug, Clone, PartialEq)]
pub enum ControlStateRead {
    /// Datei fehlt (ENOENT).
    Missing,
    /// Datei da, aber nicht verwertbar → fail-safe Not-Halt.
    Unreadable { error: String },
    /// Gültig; `discretionaryWritesPaused` ist ein Boolean.
    Ok { saved: Value },
}

/// Node `readControlState(filePath)`.
pub fn read_control_state(path: &Path) -> ControlStateRead {
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ControlStateRead::Missing,
        Err(e) => return ControlStateRead::Unreadable { error: e.to_string() },
    };
    let saved: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return ControlStateRead::Unreadable { error: e.to_string() },
    };
    if !saved.get("discretionaryWritesPaused").is_some_and(Value::is_boolean) || !saved.is_object() {
        return ControlStateRead::Unreadable { error: "control_state.json ohne gültiges Feld discretionaryWritesPaused".into() };
    }
    ControlStateRead::Ok { saved }
}

/// Node `atomicWriteControlState(filePath, stateObj)`: `JSON.stringify(obj) + "\n"` nach `.tmp`, dann `rename`.
pub fn atomic_write_control_state(path: &Path, obj: &Value) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    dvhub_core::durable::replace_file(path, &tmp, control_state_text(obj), false)
}

pub(crate) fn control_state_text(obj: &Value) -> String {
    format!("{}\n", dvhub_core::http::json_text(obj))
}

/// Der gespeicherte Ausschnitt von `state.ctrl` (Node `persistControlState`).
pub fn persisted_view(ctrl: &Value) -> Value {
    let b = |k: &str| dvhub_config::js::truthy(ctrl.get(k));
    let or_null = |k: &str| match ctrl.get(k) {
        Some(v) if dvhub_config::js::truthy(Some(v)) => v.clone(),
        _ => Value::Null,
    };
    let paused_at = match ctrl.get("pausedAt") {
        Some(v) if dvhub_config::js::truthy(Some(v)) => v.clone(),
        _ => json!(0),
    };
    json!({
        "discretionaryWritesPaused": b("discretionaryWritesPaused"),
        "pausedAt": paused_at,
        "pausedBy": or_null("pausedBy"),
        "pausedReason": or_null("pausedReason"),
    })
}

/// Startzustand aus der Datei (Node `loadControlState`): was in `state.ctrl` gesetzt wird, ob neu gespeichert werden
/// muss, und die Meldung.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadOutcome {
    /// Felder für `state.ctrl` (leer bei fehlender Datei bzw. gespeichertem `false`).
    pub ctrl: serde_json::Map<String, Value>,
    /// `(event, details, severity)` für das Protokoll.
    pub log: Option<(&'static str, Value, &'static str)>,
    /// Systemwarnung `control_state_unreadable` setzen.
    pub warn_unreadable: bool,
    /// Kopie der kaputten Datei anlegen und neu speichern (nur bei „unlesbar“).
    pub broken_copy: bool,
}

/// Text der Systemwarnung bei unlesbarer Datei (Node `CONTROL_STATE_UNREADABLE_WARNING`).
pub const UNREADABLE_WARNING: &str = "Not-Halt aktiv: Der gespeicherte Not-Halt-Zustand (control_state.json) war beim Start unlesbar. DVhub steuert deshalb nichts, bis der Not-Halt bewusst aufgehoben wird (Leitstand → Steuerung → „Fortsetzen“).";

/// Node `loadControlState` als reine Entscheidung (`now_ms` = Wanduhr beim Start).
pub fn load_outcome(r: &ControlStateRead, now_ms: i64, file: &str) -> LoadOutcome {
    let mut ctrl = serde_json::Map::new();
    match r {
        ControlStateRead::Missing => LoadOutcome { ctrl, log: None, warn_unreadable: false, broken_copy: false },
        ControlStateRead::Unreadable { error } => {
            ctrl.insert("discretionaryWritesPaused".into(), json!(true));
            ctrl.insert("pausedAt".into(), json!(now_ms));
            ctrl.insert("pausedBy".into(), json!("system"));
            ctrl.insert("pausedReason".into(), json!("control_state_unreadable"));
            LoadOutcome {
                ctrl,
                log: Some(("emergency_stop_restored_failsafe", json!({"error": error, "file": file}), "error")),
                warn_unreadable: true,
                broken_copy: true,
            }
        }
        ControlStateRead::Ok { saved } => {
            if saved.get("discretionaryWritesPaused") != Some(&Value::Bool(true)) {
                return LoadOutcome { ctrl, log: None, warn_unreadable: false, broken_copy: false };
            }
            let at = dvhub_config::js::to_number(saved.get("pausedAt"));
            let paused_at = if at.is_finite() && at != 0.0 { dvhub_config::js::num(at) } else { json!(now_ms) };
            let by = match saved.get("pausedBy") {
                Some(v) if dvhub_config::js::truthy(Some(v)) => v.clone(),
                _ => Value::Null,
            };
            let reason = saved.get("pausedReason").and_then(Value::as_str).unwrap_or("operator").to_owned();
            ctrl.insert("discretionaryWritesPaused".into(), json!(true));
            ctrl.insert("pausedAt".into(), paused_at.clone());
            ctrl.insert("pausedBy".into(), by.clone());
            ctrl.insert("pausedReason".into(), json!(reason));
            LoadOutcome {
                ctrl,
                log: Some(("emergency_stop_restored", json!({"pausedAt": paused_at, "pausedBy": by, "reason": reason}), "warn")),
                warn_unreadable: reason == "control_state_unreadable",
                broken_copy: false,
            }
        }
    }
}

/// Name der Diagnose-Kopie einer kaputten Datei (Node `.broken-<ISO mit - statt :.>`).
pub fn broken_copy_name(file: &Path, now_ms: i64) -> std::path::PathBuf {
    let iso = dvhub_types::tz::iso_string(now_ms as f64).unwrap_or_default().replace([':', '.'], "-");
    let mut s = file.as_os_str().to_owned();
    s.push(format!(".broken-{iso}"));
    s.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-kern-csio-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d.join(FILE_NAME)
    }

    /// Datei wie Node `JSON.stringify(obj) + "\n"`: Zahlen ohne `.0`.
    #[test]
    fn datei_mit_zahlen_wie_node() {
        let p = tmp("zahlen");
        atomic_write_control_state(&p, &json!({"discretionaryWritesPaused": false, "x": 2.0, "y": 1e21})).expect("schreiben");
        assert_eq!(std::fs::read_to_string(&p).expect("lesen"), "{\"discretionaryWritesPaused\":false,\"x\":2,\"y\":1e+21}\n");
    }

    // Node test/control-state-io.test.js: fehlt → normal, kaputt/ohne Feld → unlesbar, gültig → ok; Rundlauf.
    #[test]
    fn fehlt_unlesbar_gueltig() {
        let p = tmp("a");
        let _ = std::fs::remove_file(&p);
        assert_eq!(read_control_state(&p), ControlStateRead::Missing);
        std::fs::write(&p, "{halb").expect("schreiben");
        assert!(matches!(read_control_state(&p), ControlStateRead::Unreadable { .. }));
        std::fs::write(&p, "{\"discretionaryWritesPaused\":\"ja\"}").expect("schreiben");
        assert!(matches!(read_control_state(&p), ControlStateRead::Unreadable { .. }));
        std::fs::write(&p, "[]").expect("schreiben");
        assert!(matches!(read_control_state(&p), ControlStateRead::Unreadable { .. }));
        let v = json!({"discretionaryWritesPaused": true, "pausedAt": 5, "pausedBy": "1.2.3.4", "pausedReason": "operator"});
        atomic_write_control_state(&p, &v).expect("atomar");
        assert_eq!(std::fs::read_to_string(&p).expect("lesen"), format!("{v}\n"));
        assert!(!p.with_extension("json.tmp").exists());
        assert_eq!(read_control_state(&p), ControlStateRead::Ok { saved: v });
    }

    #[test]
    fn start_fail_safe_bei_unlesbar() {
        let o = load_outcome(&ControlStateRead::Unreadable { error: "x".into() }, 1000, "/d/control_state.json");
        assert_eq!(o.ctrl["discretionaryWritesPaused"], true);
        assert_eq!(o.ctrl["pausedReason"], "control_state_unreadable");
        assert!(o.warn_unreadable && o.broken_copy);
        let ok = load_outcome(&ControlStateRead::Ok { saved: json!({"discretionaryWritesPaused": true, "pausedAt": 0}) }, 77, "f");
        assert_eq!((ok.ctrl["pausedAt"].clone(), ok.ctrl["pausedReason"].clone()), (json!(77), json!("operator")));
        let off = load_outcome(&ControlStateRead::Ok { saved: json!({"discretionaryWritesPaused": false}) }, 77, "f");
        assert!(off.ctrl.is_empty() && off.log.is_none());
        assert_eq!(
            persisted_view(&json!({"discretionaryWritesPaused": true, "pausedAt": 9, "x": 1})),
            json!({"discretionaryWritesPaused": true, "pausedAt": 9, "pausedBy": null, "pausedReason": null})
        );
    }
}
