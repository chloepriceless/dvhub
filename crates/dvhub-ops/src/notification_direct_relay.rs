//! Direkte Meldungen (Node `services/notifications/direct-relay.js` @84694cce): Nutzlast prüfen und kürzen. Den
//! Umweg über den Runtime-Worker gibt es in Rust nicht (ein Prozess) – [`crate::notifications::NotificationService`]
//! sendet direkt.

use dvhub_core::Severity;
use serde_json::Value;

/// Node `NOTIFY_DIRECT_LEVELS`.
pub const NOTIFY_DIRECT_LEVELS: [&str; 6] = ["debug", "info", "warning", "warn", "error", "critical"];
/// Node `NOTIFY_DIRECT_MAX` (UTF-16-Einheiten).
pub const MAX_EVENT: usize = 64;
pub const MAX_TITLE: usize = 200;
pub const MAX_BODY: usize = 2000;

/// Geprüfte Nutzlast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectMessage {
    pub event: String,
    pub level: String,
    pub title: String,
    pub body: String,
}

fn or_text(v: Option<&Value>, dflt: &str) -> String {
    if dvhub_config::js::truthy(v) { dvhub_config::js::to_js_string(v) } else { dflt.to_string() }
}

/// Node `directMessagePayload(msg)`.
pub fn direct_message_payload(msg: &Value) -> DirectMessage {
    let level = msg.get("level").and_then(Value::as_str).filter(|l| NOTIFY_DIRECT_LEVELS.contains(l)).unwrap_or("info");
    DirectMessage {
        event: dvhub_config::js::utf16_prefix(&or_text(msg.get("event"), "direct"), MAX_EVENT),
        level: level.to_string(),
        title: dvhub_config::js::utf16_prefix(&or_text(msg.get("title"), "DVhub"), MAX_TITLE),
        body: dvhub_config::js::utf16_prefix(&or_text(msg.get("body"), ""), MAX_BODY),
    }
}

/// Schwere des Ports → Node-Stufe.
pub fn severity_level(s: Severity) -> &'static str {
    match s {
        Severity::Debug => "debug",
        Severity::Info => "info",
        Severity::Warn => "warning",
        Severity::Error => "error",
        Severity::Critical => "critical",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nutzlast_wie_node() {
        let p = direct_message_payload(&json!({}));
        assert_eq!((p.event.as_str(), p.level.as_str(), p.title.as_str(), p.body.as_str()), ("direct", "info", "DVhub", ""));
        let p = direct_message_payload(&json!({ "level": "loud", "title": "x".repeat(300), "event": 7 }));
        assert_eq!((p.level.as_str(), p.title.len(), p.event.as_str()), ("info", 200, "7"));
        assert_eq!(direct_message_payload(&json!({ "level": "warn" })).level, "warn");
    }
}
