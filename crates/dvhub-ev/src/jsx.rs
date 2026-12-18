//! Kleine JS-Helfer der E-Auto-Module (Node `num`, `pctOf`, `toMs`, `Date.parse`, `toISOString`) – gleiche Semantik
//! wie die lokalen Helfer in `ev-soc.js`, `ev-arrival.js`, `ev-registration.js`, `ev-targets.js`.

use dvhub_config::js::to_number;
use serde_json::Value;

/// `undefined`/`null` (für `??`).
pub fn nullish(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || v.is_some_and(dvhub_vectors_undefined)
}

/// `{"$undefined":true}` aus den Vektoren zählt wie fehlend.
fn dvhub_vectors_undefined(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// Feld lesen; `undefined` (fehlend oder `$undefined`) → `None`.
pub fn get<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|o| o.get(key)).filter(|x| !dvhub_vectors_undefined(x))
}

/// Node `num(v)`: `v !== null && v !== undefined && v !== '' && Number.isFinite(Number(v)) ? Number(v) : null`.
pub fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) if dvhub_vectors_undefined(x) => None,
        Some(x) => {
            let n = to_number(Some(x));
            n.is_finite().then_some(n)
        }
    }
}

/// Node `pctOf`/`validPct`: Zahl in 0…100, sonst `None`.
pub fn pct_of(v: Option<&Value>) -> Option<f64> {
    num(v).filter(|n| (0.0..=100.0).contains(n))
}

/// `Number(v)` wie `dvhub_config::js::to_number`, aber `{"$undefined":true}` (Vektor-Marke) zählt als fehlend, also NaN.
pub fn number_undef_marke(v: Option<&Value>) -> f64 {
    match v {
        Some(x) if dvhub_vectors_undefined(x) => f64::NAN,
        other => to_number(other),
    }
}

/// `Number.isFinite(Number(v))`.
pub fn finite(v: Option<&Value>) -> Option<f64> {
    let n = number_undef_marke(v);
    n.is_finite().then_some(n)
}

/// `Date.parse(String(v))` (nur Zeichenketten, sonst NaN → `None`).
pub fn date_parse(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::String(s)) => dvhub_types::jsdate::date_parse(s).map(|x| x as f64),
        Some(Value::Object(o)) => o.get("$date").and_then(Value::as_str).and_then(dvhub_types::jsdate::date_parse).map(|x| x as f64),
        _ => None,
    }
}

/// Node `toMs`: `Date` → `getTime()`, Zahl → sie selbst, sonst `Date.parse`; nicht endlich → `None`.
pub fn to_ms(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) if dvhub_vectors_undefined(x) => None,
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        Some(Value::Object(o)) if o.contains_key("$num") => None,
        Some(x) => date_parse(Some(x)),
    }
}

/// `new Date(ms).toISOString()`; ungültig → JS wirft (`RangeError`) – hier `None`.
pub use dvhub_types::tz::iso_string as iso;

/// JSON-Zahl in Node-Form (ganze Zahlen ohne `.0`, NaN/∞ → `null`).
pub use dvhub_config::js::num as jnum;

/// Optionale Zahl → JSON (`null` bei `None`).
pub fn onum(x: Option<f64>) -> Value {
    x.map_or(Value::Null, jnum)
}

/// Optionale Zeichenkette → JSON.
pub fn ostr(x: Option<String>) -> Value {
    x.map_or(Value::Null, Value::String)
}

/// Objekt aus Paaren (Einfügereihenfolge wie Node).
pub use dvhub_types::jsvalue::obj;

/// `{ ...a, k: v }`: Schlüssel überschreiben behält die Position, neue kommen ans Ende (JS-Objektreihenfolge).
pub fn assign(base: &Value, pairs: Vec<(&str, Value)>) -> Value {
    let mut m = base.as_object().cloned().unwrap_or_default();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// `Math.floor`.
pub fn floor(x: f64) -> f64 {
    x.floor()
}

/// `Math.round` (JS: halbe aufwärts).
pub fn round(x: f64) -> f64 {
    dvhub_types::js::math_round(x)
}

/// `opt.x` eines Objekts als `&str`, wenn es eine Zeichenkette ist.
pub fn str_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

/// `x === true`.
pub use dvhub_types::jsvalue::is_true;

/// JS-Wahrheitswert wie `dvhub_config::js::truthy`, aber `{"$undefined":true}` (Vektor-Marke) zählt als fehlend, also falsch.
pub fn truthy_undef_marke(v: Option<&Value>) -> bool {
    match v {
        Some(x) if dvhub_vectors_undefined(x) => false,
        other => dvhub_config::js::truthy(other),
    }
}

/// JS-Wahrheitswert eines vorhandenen Werts (für `.filter`).
pub fn is_truthy_value(v: &Value) -> bool {
    truthy_undef_marke(Some(v))
}

/// `JSON.stringify(v)`.
pub fn stringify(v: &Value) -> String {
    dvhub_config::js::stringify(Some(v))
}
