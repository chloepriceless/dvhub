//! Log-Ausgabe wie Node `services/log.js`: `<ISO-Zeit> <STUFE> <Nachricht> <JSON der Felder>`, Stufe über
//! `LOG_LEVEL` (`debug` < `info` < `warn` < `error`, Vorgabe `info`). Ausgabe auf stderr (systemd/Container-Log).
//!
//! Felder werden **nicht** geschwärzt (wie Node): Wer Geheimnisse loggen könnte, schwärzt vorher (`dvhub-api`
//! `config-redaction`).

use serde_json::{Map, Value};
use std::fmt;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

/// Stufe aus `LOG_LEVEL` (wie Node; Unbekanntes → `info`).
pub fn level_from_env(v: Option<&str>) -> Level {
    match v.map(str::to_ascii_lowercase).as_deref() {
        Some("debug") => Level::DEBUG,
        Some("warn") => Level::WARN,
        Some("error") => Level::ERROR,
        _ => Level::INFO,
    }
}

/// Logger einrichten (einmal je Prozess; ein zweiter Aufruf ist wirkungslos).
pub fn init() {
    let level = level_from_env(std::env::var("LOG_LEVEL").ok().as_deref());
    let _ = tracing_subscriber::fmt().with_writer(std::io::stderr).with_max_level(level).event_format(NodeFormat).try_init();
}

/// Zeilenformat wie `services/log.js` `fmt()`.
pub struct NodeFormat;

struct Fields {
    msg: String,
    rest: Map<String, Value>,
}

impl Visit for Fields {
    fn record_str(&mut self, f: &Field, v: &str) {
        if f.name() == "message" {
            self.msg = v.to_string();
        } else {
            self.rest.insert(f.name().into(), v.into());
        }
    }
    fn record_i64(&mut self, f: &Field, v: i64) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_u64(&mut self, f: &Field, v: u64) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_f64(&mut self, f: &Field, v: f64) {
        self.rest.insert(f.name().into(), serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number));
    }
    fn record_bool(&mut self, f: &Field, v: bool) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_debug(&mut self, f: &Field, v: &dyn fmt::Debug) {
        if f.name() == "message" {
            self.msg = format!("{v:?}");
        } else {
            self.rest.insert(f.name().into(), format!("{v:?}").into());
        }
    }
}

/// Eine Zeile formatieren (rein, testbar).
pub fn format_line(ts_ms: i64, level: &Level, msg: &str, fields: &Map<String, Value>) -> String {
    let ts = dvhub_types::tz::iso_string(ts_ms as f64).unwrap_or_default();
    let lvl = match *level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARN",
        Level::INFO => "INFO",
        _ => "DEBUG",
    };
    if fields.is_empty() { format!("{ts} {lvl} {msg}") } else { format!("{ts} {lvl} {msg} {}", Value::Object(fields.clone())) }
}

impl<S, N> FormatEvent<S, N> for NodeFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(&self, _ctx: &FmtContext<'_, S, N>, mut w: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        let mut f = Fields { msg: String::new(), rest: Map::new() };
        event.record(&mut f);
        let ts_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        writeln!(w, "{}", format_line(ts_ms, event.metadata().level(), &f.msg, &f.rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeile_wie_node() {
        let mut m = Map::new();
        assert_eq!(format_line(0, &Level::INFO, "Start", &m), "1970-01-01T00:00:00.000Z INFO Start");
        m.insert("port".into(), 8080.into());
        assert_eq!(format_line(1_500, &Level::WARN, "x", &m), "1970-01-01T00:00:01.500Z WARN x {\"port\":8080}");
        assert_eq!(level_from_env(Some("WARN")), Level::WARN);
        assert_eq!(level_from_env(Some("quatsch")), Level::INFO);
        assert_eq!(level_from_env(None), Level::INFO);
    }
}
