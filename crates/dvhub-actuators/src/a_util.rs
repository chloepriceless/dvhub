//! Gemeinsames der Vertrag-A-Treiber (Deye, SolaX, Growatt).

use crate::battery_core::{Io, IoWrite};
use crate::js::{JsError, JsResult};
use serde_json::Value;

/// `/exception [12]\b/.test(msg)`.
pub fn exception_12(msg: &str) -> bool {
    msg.match_indices("exception ").any(|(i, _)| {
        let rest = &msg[i + "exception ".len()..];
        let mut ch = rest.chars();
        matches!(ch.next(), Some('1' | '2')) && ch.next().is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// `/modbus exception/i.test(msg)`.
pub fn modbus_exception(msg: &str) -> bool {
    msg.to_lowercase().contains("modbus exception")
}

/// `io.write(point, { fc: 16, address, words, kind?, action? })`.
pub async fn fc16(io: &Io, point: &str, address: u32, words: Vec<u16>, kind: Option<&str>, action: Option<&str>) -> JsResult<Value> {
    io.write(
        point,
        IoWrite { fc: Some(16), address, words, kind: kind.map(str::to_string), action: action.map(str::to_string), ..IoWrite::default() },
    )
    .await
}

/// Fehler mit `code`.
pub fn coded(code: &str, msg: String) -> JsError {
    JsError::coded(code, msg)
}

/// Zahl eines Objektfelds, NaN wenn fehlt.
pub fn f(v: &Value, k: &str) -> f64 {
    crate::js::js_num(crate::js::get(v, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ausnahmen_erkennen() {
        assert!(exception_12("modbus exception 2 (illegal data address)"));
        assert!(exception_12("exception 1"));
        assert!(!exception_12("exception 11"));
        assert!(!exception_12("exception 3"));
        assert!(modbus_exception("Modbus Exception 3"));
    }
}
