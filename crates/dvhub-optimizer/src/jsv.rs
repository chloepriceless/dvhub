//! Kleine JS-Semantik-Helfer über `serde_json::Value` für die Node-Ports dieses Pakets (`undefined` = fehlt = `None`).

use serde_json::{Map, Value};

pub use dvhub_config::js::{num, to_js_string, to_number, truthy};

/// `isNum(v)`: `typeof v === 'number' && Number.isFinite(v)`.
pub fn fin(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// `isObj(v)`: Objekt, kein Array, nicht null.
pub fn obj(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

/// `v?.a?.b…` über Objekte (Arrays nach Index wie JS-Eigenschaften).
pub fn at<'a>(v: Option<&'a Value>, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v?;
    for key in path {
        cur = match cur {
            Value::Object(m) => m.get(*key)?,
            Value::Array(a) => a.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// `Math.round(x)` (halb aufwärts, −0 bleibt Vorzeichen egal für JSON).
pub fn round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    if x - f >= 0.5 { f + 1.0 } else { f }
}

/// `Math.min(a, b)` mit NaN-Ausbreitung.
pub fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// `Math.max(a, b)` mit NaN-Ausbreitung.
pub fn max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// Wert eines Feldes, `undefined` (fehlt) bleibt `None`; zum Weiterreichen wie `{ key: dev.key }`.
pub fn field(v: &Value, key: &str) -> Option<Value> {
    v.get(key).cloned()
}

/// Objekt aus Paaren, `None`-Werte (JS `undefined`) fallen weg wie bei `JSON.stringify`.
pub fn object(pairs: impl IntoIterator<Item = (&'static str, Option<Value>)>) -> Map<String, Value> {
    pairs.into_iter().filter_map(|(k, v)| v.map(|v| (k.to_string(), v))).collect()
}

/// `Date.parse(s)` (ISO-Formen wie in DVhub); `None` = NaN.
pub fn date_parse(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_str).and_then(crate::jsdate::date_parse)
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    crate::jsdate::iso(ms)
}
