//! [`EventLog`] – das Ereignis-Protokoll (Node `pushLog(event, details, level)` in `server.js`).
//!
//! Ringpuffer im Speicher (Leitstand „Protokoll“, `/api/log`) plus ein Rundruf-Kanal, über den `dvhub-store` die Einträge in
//! `audit_log` spiegelt (Node: DB-Spiegel, solange der Pool lebt). Wer protokolliert, hängt nicht an der DB.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

/// Vorgabe-Größe des Ringpuffers.
pub const DEFAULT_CAPACITY: usize = 500;

/// Schwere wie Node (`audit_log.severity`; `pushLog` kennt zusätzlich `critical`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Debug,
    Info,
    Warn,
    Error,
    Critical,
}

/// Schwere aus dem Stufentext der Dienste, die nur `error` und `warn` kennen (alles andere, auch fehlend: `info`).
pub fn severity_error_warn(level: Option<&str>) -> Severity {
    match level {
        Some("error") => Severity::Error,
        Some("warn") => Severity::Warn,
        _ => Severity::Info,
    }
}

/// Schwere aus dem Node-Stufentext `debug|info|warn|error|critical` (alles andere, auch fehlend: `info`).
pub fn severity_all_levels(level: Option<&str>) -> Severity {
    match level {
        Some("debug") => Severity::Debug,
        Some("warn") => Severity::Warn,
        Some("error") => Severity::Error,
        Some("critical") => Severity::Critical,
        _ => Severity::Info,
    }
}

/// Wer einen Eintrag ausgelöst hat (Node `actorContext(req)` → Spalten `actor_ip`, `actor_ua`, `actor_session` in
/// `audit_log`/`control_events`/`manual_overrides`, Migration 016). Alle Felder optional; Dienste ohne Anfrage
/// (Regeltakt, Wächter) haben keinen Absender.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub ip: Option<String>,
    pub ua: Option<String>,
    /// Sitzung bzw. Handy-Kopplung (Node `actor_session`).
    pub session: Option<String>,
}

/// Ein Protokolleintrag.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogEntry {
    /// Wanduhr (ms).
    pub ts_ms: i64,
    pub event: String,
    pub details: Value,
    pub severity: Severity,
    /// Absender, wenn der Eintrag aus einer Anfrage stammt (Not-Halt, Hand-Write, Config …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
}

#[derive(Clone)]
pub struct EventLog {
    ring: Arc<Mutex<VecDeque<LogEntry>>>,
    cap: usize,
    tx: broadcast::Sender<LogEntry>,
}

impl EventLog {
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(256);
        Self { ring: Arc::new(Mutex::new(VecDeque::with_capacity(capacity.max(1)))), cap: capacity.max(1), tx }
    }

    /// Eintrag anhängen (Zeit = Wanduhr jetzt).
    pub fn push(&self, event: &str, details: Value, severity: Severity) {
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        self.push_at(ts_ms, event, details, severity);
    }

    /// Eintrag mit Absender (aus einer HTTP-/App-Anfrage), Zeit = Wanduhr jetzt.
    pub fn push_by(&self, event: &str, details: Value, severity: Severity, actor: Actor) {
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        self.push_entry(LogEntry { ts_ms, event: event.to_string(), details, severity, actor: Some(actor) });
    }

    /// Eintrag mit vorgegebener Zeit (gestellte Uhr in Tests/Replay).
    pub fn push_at(&self, ts_ms: i64, event: &str, details: Value, severity: Severity) {
        self.push_entry(LogEntry { ts_ms, event: event.to_string(), details, severity, actor: None });
    }

    /// Fertigen Eintrag anhängen (Zeit und Absender vom Aufrufer).
    pub fn push_entry(&self, e: LogEntry) {
        {
            let mut r = self.ring.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if r.len() == self.cap {
                r.pop_front();
            }
            r.push_back(e.clone());
        }
        let _ = self.tx.send(e);
    }

    /// Die letzten `n` Einträge, älteste zuerst.
    pub fn recent(&self, n: usize) -> Vec<LogEntry> {
        let r = self.ring.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        r.iter().skip(r.len().saturating_sub(n)).cloned().collect()
    }

    /// Neue Einträge abonnieren (DB-Spiegel, Benachrichtigungen).
    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stufen_aus_text() {
        use Severity::*;
        let faelle = [
            None,
            Some(""),
            Some(" "),
            Some("0"),
            Some("info"),
            Some("INFO"),
            Some("warning"),
            Some("debug"),
            Some("warn"),
            Some("error"),
            Some("critical"),
        ];
        // Soll: nur error/warn; error/warn/critical/debug, alles andere Info (auch Groß-/Kleinschreibung, „warning“).
        let nur_ew = [Info, Info, Info, Info, Info, Info, Info, Info, Warn, Error, Info];
        let alle = [Info, Info, Info, Info, Info, Info, Info, Debug, Warn, Error, Critical];
        for (i, f) in faelle.iter().enumerate() {
            assert_eq!(severity_error_warn(*f), nur_ew[i], "{f:?}");
            assert_eq!(severity_all_levels(*f), alle[i], "{f:?}");
        }
    }

    #[test]
    fn ring_haelt_die_neuesten() {
        let log = EventLog::new(2);
        let mut rx = log.subscribe();
        log.push_at(1, "a", Value::Null, Severity::Info);
        log.push_at(2, "b", Value::Null, Severity::Warn);
        log.push_at(3, "c", serde_json::json!({"x": 1}), Severity::Critical);
        let r = log.recent(10);
        assert_eq!(r.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(), vec!["b", "c"]);
        assert_eq!(rx.try_recv().map(|e| e.event).ok().as_deref(), Some("a"));
        assert_eq!(serde_json::to_value(Severity::Critical).ok(), Some(Value::from("critical")));
    }

    #[test]
    fn absender_bleibt_am_eintrag() {
        let log = EventLog::new(4);
        let a = Actor { ip: Some("192.0.2.7".into()), ua: Some("DVhub-App".into()), session: Some("s1".into()) };
        log.push_by("emergency_stop", serde_json::json!({"by": "user"}), Severity::Critical, a.clone());
        log.push("tick", Value::Null, Severity::Debug);
        let r = log.recent(2);
        assert_eq!(r[0].actor.as_ref(), Some(&a));
        assert_eq!(r[1].actor, None);
        let v = serde_json::to_value(&r[1]).expect("json");
        assert!(v.get("actor").is_none(), "ohne Absender kein Feld");
    }
}
