//! JavaScript-Semantik, die die Node-Vorlagen dieses Pakets prägt: `Number(x)`, Wahrheitswerte, `Date.parse`,
//! `toISOString`, Rundungen (`roundCtKwh`, `Math.round((v + EPSILON) · 10^d) / 10^d`) und JSON-Zahlen in Node-Form.
//!
//! Die Node-Module rechnen auf losen JSON-Objekten aus der `config.json` (z. B. `userEnergyPricing`). Damit die
//! Golden-Vektoren 1:1 passen, rechnen die Rust-Funktionen ebenfalls auf [`Value`] und wandeln wie JS.

use serde_json::Value;

// Zahlen, Wahrheitswerte, Rundungen, Kodierung: eine Quelle in `dvhub_types::jsvalue`.
pub use dvhub_types::jsvalue::*;
// `Date.UTC`, `toISOString`, `Date.parse`: eine Quelle in `dvhub_types::jsdate`.
pub use dvhub_types::jsdate::{date_parse, date_utc, iso};

/// `JSON.stringify` mit Schlüsseln in Einfügereihenfolge (serde_json mit `preserve_order`) und Zahlen wie V8
/// (`dvhub_core::http::json_text`: `101` statt `101.0`, `1e+21`, `123456789012345680000`).
pub fn stringify(v: &Value) -> String {
    dvhub_core::http::json_text(v)
}

/// Nur echte Zahlen und nichtleere numerische Texte akzeptieren. Insbesondere
/// null, false und Leerraum haben an der Börse keine Bedeutung als Nullpreis.
pub(crate) fn price_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `JSON.stringify` mit Zahlen wie V8 (Prüfsumme `luox_service.rs:85`, Abrufkörper, Cache-Schlüssel,
    /// `price_outlook`-Datei); Erwartung aus Node 22.
    #[test]
    fn stringify_zahlen_wie_v8() {
        let v = json!({ "a": 1e21, "b": 123_456_789_012_345_680_000.0_f64, "c": 1.5e-7, "d": 101.0, "e": [0.1, -0.0], "f": "ä" });
        assert_eq!(stringify(&v), r#"{"a":1e+21,"b":123456789012345680000,"c":1.5e-7,"d":101,"e":[0.1,0],"f":"ä"}"#);
    }

    #[test]
    fn datum_lesen() {
        assert_eq!(date_parse("2026-11-01T00:00:00+01:00"), Some(date_utc(2026, 9, 31, 23, 0, 0, 0)));
        assert_eq!(date_parse("2026-10-31T23:00:00Z"), Some(date_utc(2026, 9, 31, 23, 0, 0, 0)));
        assert_eq!(date_parse("2026-10-31T23:00:00.123Z"), Some(date_utc(2026, 9, 31, 23, 0, 0, 123)));
        assert_eq!(date_parse("2026-11-01"), Some(date_utc(2026, 10, 1, 0, 0, 0, 0)));
        assert_eq!(date_parse("2026-11-01T00:00:00+0100"), Some(date_utc(2026, 9, 31, 23, 0, 0, 0)));
        assert_eq!(date_parse("2026-02-30"), None);
        assert_eq!(date_parse("kaputt"), None);
        assert_eq!(date_parse(""), None);
        // ohne Versatz: Ortszeit Berlin
        assert_eq!(date_parse("2026-07-01T12:00:00"), Some(date_utc(2026, 6, 1, 10, 0, 0, 0)));
        assert_eq!(iso(date_utc(2026, 9, 31, 23, 0, 0, 0)), "2026-10-31T23:00:00.000Z");
    }
}
