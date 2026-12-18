//! Eine Messwert-Zeile, wie `writeSamples` sie in Node bekommt (`{seriesKey, scope, source, quality, ts,
//! resolutionSeconds, value, valueText, unit, meta}`), und JSON-Zahlen wie JavaScript.

use crate::sql::{iso, ts_ms};
use serde_json::{Map, Value};

/// Node-Zeile für `timeseries_samples` (fehlende Felder → Node-Vorgaben beim Schreiben).
#[derive(Debug, Clone, PartialEq)]
pub struct SampleRow {
    pub series_key: String,
    /// `None` → `live`.
    pub scope: Option<String>,
    /// `None` → `local_poll`.
    pub source: Option<String>,
    /// `None` → `raw`.
    pub quality: Option<String>,
    /// Wanduhr (ms); Node `ts` (ISO-Text oder Date).
    pub ts_ms: i64,
    /// Node `resolutionSeconds` (Zahl; beim Schreiben `Number(x || 1)`).
    pub resolution_seconds: Option<f64>,
    pub value: Option<f64>,
    pub value_text: Option<String>,
    pub unit: Option<String>,
    pub meta: Option<Value>,
}

impl SampleRow {
    pub fn live(series_key: &str, ts_ms: i64, resolution_seconds: f64, value: Option<f64>, unit: &str) -> Self {
        Self {
            series_key: series_key.into(),
            scope: Some("live".into()),
            source: Some("local_poll".into()),
            quality: Some("raw".into()),
            ts_ms,
            resolution_seconds: Some(resolution_seconds),
            value,
            value_text: None,
            unit: Some(unit.into()),
            meta: None,
        }
    }
    pub fn scope(&self) -> &str {
        nonempty(self.scope.as_deref()).unwrap_or("live")
    }
    pub fn source(&self) -> &str {
        nonempty(self.source.as_deref()).unwrap_or("local_poll")
    }
    pub fn quality(&self) -> &str {
        nonempty(self.quality.as_deref()).unwrap_or("raw")
    }
    /// `Number(row.resolutionSeconds || 1)`.
    pub fn resolution_or_one(&self) -> f64 {
        match self.resolution_seconds {
            Some(r) if r != 0.0 && !r.is_nan() => r,
            _ => 1.0,
        }
    }
    /// `meta.stale === true`.
    pub fn stale(&self) -> bool {
        self.meta.as_ref().and_then(|m| m.get("stale")) == Some(&Value::Bool(true))
    }

    /// Aus der Node-Form (Vektoren, Tests).
    pub fn from_json(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            series_key: s("seriesKey").unwrap_or_default(),
            scope: s("scope"),
            source: s("source"),
            quality: s("quality"),
            ts_ms: ts_ms(v.get("ts"))?,
            resolution_seconds: v.get("resolutionSeconds").and_then(js_number),
            value: match v.get("value") {
                None | Some(Value::Null) => None,
                Some(x) => js_number(x),
            },
            value_text: v.get("valueText").and_then(|x| match x {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            }),
            unit: s("unit"),
            meta: v.get("meta").filter(|m| !m.is_null()).cloned(),
        })
    }

    /// Node-Form (ts als ISO-Text).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("seriesKey".into(), Value::String(self.series_key.clone()));
        m.insert("scope".into(), opt_str(&self.scope));
        m.insert("source".into(), opt_str(&self.source));
        m.insert("quality".into(), opt_str(&self.quality));
        m.insert("ts".into(), Value::String(iso(self.ts_ms)));
        m.insert("resolutionSeconds".into(), self.resolution_seconds.map(js_num).unwrap_or(Value::Null));
        m.insert("value".into(), self.value.map(js_num).unwrap_or(Value::Null));
        m.insert("valueText".into(), opt_str(&self.value_text));
        m.insert("unit".into(), opt_str(&self.unit));
        m.insert("meta".into(), self.meta.clone().unwrap_or(Value::Null));
        Value::Object(m)
    }
}

fn nonempty(s: Option<&str>) -> Option<&str> {
    s.filter(|x| !x.is_empty())
}

fn opt_str(s: &Option<String>) -> Value {
    s.as_ref().map(|x| Value::String(x.clone())).unwrap_or(Value::Null)
}

/// JS `Number(x)` (Zahl oder Zahltext), `None` wenn nicht endlich.
pub fn js_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) if s.trim().is_empty() => Some(0.0),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

/// `JSON.stringify(v)` als Parameter (Spalten `meta_json`, `payload`, `rules_json` …, die Node wieder liest): Zahlen wie
/// V8 (`123456789012345680000` statt `1.2345678901234568e20`).
pub fn json_param(v: &Value) -> Value {
    Value::String(dvhub_core::http::json_text(v))
}

/// JSON-Zahl wie `JSON.stringify` in JS: ganze Werte ohne `.0`.
pub fn js_num(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        if x == 0.0 {
            return Value::from(0);
        }
        return Value::from(x as i64);
    }
    serde_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rundlauf() {
        let v = json!({"seriesKey": "a_w", "ts": "2026-12-02T07:00:10.000Z", "resolutionSeconds": 5, "value": 30, "unit": "W"});
        let r = SampleRow::from_json(&v).unwrap_or_else(|| SampleRow::live("x", 0, 1.0, None, "W"));
        assert_eq!((r.scope(), r.source(), r.quality(), r.ts_ms), ("live", "local_poll", "raw", 1_796_194_810_000));
        assert_eq!(serde_json::to_string(&js_num(5.0)).unwrap_or_default(), "5");
        assert_eq!(serde_json::to_string(&js_num(-0.0)).unwrap_or_default(), "0");
        assert_eq!(serde_json::to_string(&js_num(1038.8530583143445)).unwrap_or_default(), "1038.8530583143445");
    }
}
