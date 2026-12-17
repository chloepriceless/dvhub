//! Protokoll-Anschluss (Node `pushLog(event, data, level)`; ohne Stufe = `info`).

use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn severity(self) -> dvhub_core::Severity {
        match self {
            Self::Info => dvhub_core::Severity::Info,
            Self::Warn => dvhub_core::Severity::Warn,
            Self::Error => dvhub_core::Severity::Error,
        }
    }
}

/// `pushLog(event, data, level)`.
pub type PushLog = Arc<dyn Fn(&str, Value, Level) + Send + Sync>;
