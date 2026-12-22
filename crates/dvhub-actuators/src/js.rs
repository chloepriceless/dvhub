//! JS-nahe Hilfen für die zeilentreue Übersetzung der Akku-Aktoren (Node 84694cce).
//!
//! Die Aktoren reichen Objekte (Entscheidungen, Befehle, Gerätedaten, Sicherungen) zwischen Kern, Treiber und Host
//! durch, wie Node sie formt — als [`Value`]. So bleiben die aufgezeichneten Sitzungen (battery-core-Vektoren)
//! Wert für Wert vergleichbar.

use dvhub_config::js::{to_number, truthy};
use serde_json::{Map, Value};

pub use dvhub_config::js::{nullish, number_to_string, to_js_string};

/// Ein geworfener JS-Fehler (`new Error(message)` mit `code` und Zusatzfeldern).
#[derive(Debug, Clone, PartialEq)]
pub struct JsError {
    pub message: String,
    pub code: Option<String>,
    pub name: String,
    /// Zusatzfelder (`batteryPoint`, `batteryAddress`, `written`, `readback`, …).
    pub extra: Box<Map<String, Value>>,
}

impl JsError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, name: "Error".into(), extra: Box::default() }
    }

    /// `codedError(code, message)`.
    pub fn coded(code: &str, message: impl Into<String>) -> Self {
        let m: String = message.into();
        Self { message: if m.is_empty() { code.to_string() } else { m }, code: Some(code.into()), ..Self::new("") }
    }

    pub fn with(mut self, k: &str, v: Value) -> Self {
        self.extra.insert(k.into(), v);
        self
    }

    pub fn code_is(&self, c: &str) -> bool {
        self.code.as_deref() == Some(c)
    }

    /// Aus einem aufgezeichneten Wurf (`{"$error": {...}}` oder ein beliebiger geworfener Wert).
    pub fn from_value(v: &Value) -> Self {
        if let Some(e) = v.get("$error").and_then(Value::as_object) {
            let mut extra = e.clone();
            let message = extra.remove("message").map(|m| to_js_string(Some(&m))).unwrap_or_default();
            let name = extra.remove("name").and_then(|n| n.as_str().map(str::to_string)).unwrap_or_else(|| "Error".into());
            let code = extra.remove("code").and_then(|c| c.as_str().map(str::to_string));
            extra.remove("stack");
            return Self { message, code, name, extra: Box::new(extra) };
        }
        // `throw 'text'` u. ä.: `e?.message` ist undefined, `String(e)` der Text.
        Self::new(to_js_string(Some(v)))
    }

    /// Zusatzfeld lesen (`e.batteryPoint ?? null`).
    pub fn extra_or_null(&self, k: &str) -> Value {
        self.extra.get(k).cloned().unwrap_or(Value::Null)
    }
}

impl std::fmt::Display for JsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsError {}

pub type JsResult<T> = Result<T, JsError>;

/// JS-Zahl als JSON: ganze Zahlen als Ganzzahl, nicht endliche/`-0` wie die Aufzeichnung (`{"$num": …}`).
pub use dvhub_types::jsvalue::num_aufzeichnung as num;

/// Aufzeichnungsform von `undefined` (`{"$undefined": true}`)?
pub fn is_undefined_marker(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.len() == 1 && m.get("$undefined") == Some(&Value::Bool(true)))
}

/// `Option<f64>` → Zahl oder `null`.
pub fn num_or_null(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

/// Zahl aus JSON lesen, auch die Aufzeichnungsform `{"$num": …}`; `undefined` → NaN (wie `Number(x)`).
pub fn js_num(v: Option<&Value>) -> f64 {
    if let Some(Value::Object(m)) = v
        && let Some(s) = m.get("$num").and_then(Value::as_str)
    {
        return match s {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            "-0" => -0.0,
            _ => f64::NAN,
        };
    }
    to_number(v)
}

/// `fin(v)`: `v != null && v !== '' && Number.isFinite(Number(v))`.
pub fn fin(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s.is_empty() => false,
        _ => js_num(v).is_finite(),
    }
}

/// `fin(x) ? Number(x) : null`.
pub fn fin_num(v: Option<&Value>) -> Option<f64> {
    if fin(v) { Some(js_num(v)) } else { None }
}

/// `Number(x) > 0 ? Number(x) : null`-artige Prüfung: `Number(x) > 0`.
pub fn pos(v: Option<&Value>) -> bool {
    js_num(v) > 0.0
}

/// `x === true`.
pub use dvhub_types::jsvalue::is_true;

/// `!!x`.
pub fn js_truthy(v: Option<&Value>) -> bool {
    truthy(v)
}

/// Feld eines Objekts (`v?.[k]`).
pub fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object().and_then(|m| m.get(k))
}

/// Pfad `a.b.c` (`v?.a?.b?.c`).
pub fn path<'a>(v: &'a Value, p: &str) -> Option<&'a Value> {
    p.split('.').try_fold(v, |cur, k| get(cur, k))
}

/// `typeof v === 'object' && v` (kein Array-Ausschluss, wie die Vorlage).
pub fn is_obj(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_) | Value::Array(_)))
}

/// `typeof v === 'string'`.
pub fn str_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

/// `String(v ?? '')`.
pub fn string_or_empty(v: Option<&Value>) -> String {
    if nullish(v) { String::new() } else { to_js_string(v) }
}

/// `Math.round` wie JS (halbe Werte nach +∞).
pub fn math_round(x: f64) -> f64 {
    dvhub_types::js::math_round(x)
}

/// `Number(x) & 0xffff`.
pub fn u16_of(v: Option<&Value>) -> u16 {
    let x = js_num(v);
    if !x.is_finite() {
        return 0;
    }
    (x.trunc() as i64 & 0xffff) as u16
}

/// Liste von Registerwörtern (`regs.map((x) => Number(x) & 0xffff)`).
pub fn words_of(v: &Value) -> Vec<u16> {
    v.as_array().map(|a| a.iter().map(|x| u16_of(Some(x))).collect()).unwrap_or_default()
}

/// Wörter als JSON-Liste.
pub fn words_json(ws: &[u16]) -> Value {
    Value::Array(ws.iter().map(|w| Value::from(*w)).collect())
}

/// `JSON.stringify(words)` für Meldungen.
pub fn words_text<T: std::fmt::Display>(ws: &[T]) -> String {
    format!("[{}]", ws.iter().map(ToString::to_string).collect::<Vec<_>>().join(","))
}

/// `Math.min(...xs)` über die positiven, endlichen Zahlen, sonst `null`.
pub fn min_positive(xs: &[Option<&Value>]) -> Option<f64> {
    xs.iter().filter(|x| js_num(**x) > 0.0).map(|x| js_num(*x)).reduce(f64::min)
}

/// Objekt aus Schlüssel-Wert-Paaren.
pub fn obj(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// `{ ...a, ...b }`.
pub fn spread(a: &Value, b: &Value) -> Value {
    let mut m = a.as_object().cloned().unwrap_or_default();
    if let Some(bm) = b.as_object() {
        for (k, v) in bm {
            m.insert(k.clone(), v.clone());
        }
    }
    Value::Object(m)
}

/// Lokales Datum Europe/Berlin wie `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}` (ohne führende Nullen).
pub fn day_key_berlin(ms: f64) -> String {
    if !ms.is_finite() {
        return "NaN-NaN-NaN".into();
    }
    let utc = ms.trunc() as i64;
    let local = utc + dvhub_types::tz::berlin_offset_ms(utc);
    let (y, m, d) = dvhub_types::tz::civil_from_days(local.div_euclid(86_400_000));
    format!("{y}-{m}-{d}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn zahlen_wie_die_aufzeichnung() {
        assert_eq!(num(3.0), json!(3));
        assert_eq!(num(0.5), json!(0.5));
        assert_eq!(num(f64::INFINITY), json!({"$num": "Infinity"}));
        assert_eq!(num(-0.0), json!({"$num": "-0"}));
        assert!(js_num(Some(&json!({"$num": "Infinity"}))).is_infinite());
        assert!(fin(Some(&json!("12"))));
        assert!(!fin(Some(&json!(""))));
        assert!(!fin(Some(&Value::Null)));
        assert!(fin(Some(&json!(true))));
    }

    #[test]
    fn fehler_aus_der_aufzeichnung() {
        let e = JsError::from_value(&json!({"$error": {"code": "device_not_supported", "message": "x", "name": "Error"}}));
        assert_eq!(e.code.as_deref(), Some("device_not_supported"));
        assert_eq!(e.message, "x");
    }

    #[test]
    fn tagesschluessel_ortszeit_ohne_nullen() {
        // 2026-12-07 23:30 UTC = 2026-12-08 00:30 Berlin.
        assert_eq!(day_key_berlin(1_796_686_200_000.0), "2026-12-8");
    }
}
