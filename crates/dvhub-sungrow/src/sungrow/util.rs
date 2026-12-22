//! Kleine JS-Semantik-Helfer für den Sungrow-Aktuator (Node `fin`, `Number(v) || 0`, Zahl als JSON wie JS).

use dvhub_config::js::to_number;
use serde_json::Value;

/// Node `v != null && v !== '' && Number.isFinite(Number(v))`.
pub fn fin(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s.is_empty() => false,
        x => to_number(x).is_finite(),
    }
}

/// Node `v != null && Number.isFinite(Number(v))` (`''` gilt als 0).
pub fn fin_loose(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        x => to_number(x).is_finite(),
    }
}

pub use dvhub_config::js::to_number_or_zero as num_or0;

/// Zahl als JSON wie JavaScript (ganze Zahlen ohne `.0`; NaN/∞ → null wie `JSON.stringify`).
pub fn num(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        return Value::from(x as i64);
    }
    Value::from(x)
}

/// `Option<f64>` als JSON (`None` → null).
pub fn opt(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

/// Zahl als Text wie JavaScript `String(x)` (ganze Zahlen ohne Nachkommastellen).
pub fn js_num_text(x: f64) -> String {
    match num(x) {
        Value::Null if x.is_nan() => "NaN".into(),
        Value::Null => {
            if x > 0.0 {
                "Infinity".into()
            } else {
                "-Infinity".into()
            }
        }
        v => v.to_string(),
    }
}

/// Pfad in einem JSON-Objekt.
pub fn at<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for k in keys {
        cur = cur.get(*k)?;
    }
    Some(cur)
}

/// Node `x === true`.
pub use dvhub_types::jsvalue::is_true;
