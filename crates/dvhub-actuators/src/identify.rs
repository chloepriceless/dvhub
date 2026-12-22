//! Gerätekennung über ein Kennungsregister: `evaluateIdentify`/`identifyQuantity` aus
//! `services/inverter/register-identify.js` @84694cce (für Vertrag P, `ensureIdentifiedP`).

use crate::js::{get, js_num, math_round, number_to_string, to_js_string};
use serde_json::Value;

/// Ergebnis von `evaluateIdentify`.
#[derive(Debug, Clone, PartialEq)]
pub struct IdentifyResult {
    pub supported: bool,
    pub retry: bool,
    pub id_raw: Option<f64>,
    pub id_text: Option<String>,
}

/// `identifyQuantity(idc)`.
pub fn identify_quantity(idc: &Value) -> f64 {
    let ascii_len = get(idc, "asciiPrefix").and_then(Value::as_str).map_or(0.0, |s| (s.encode_utf16().count() as f64 / 2.0).ceil());
    let q = js_num(get(idc, "quantity"));
    1f64.max(if q.is_nan() { 0.0 } else { q }).max(ascii_len)
}

use dvhub_drivers::register_identify::ascii_of;

fn squash(s: &str) -> String {
    s.chars().filter(|c| !(c.is_whitespace() || *c == '\0')).collect::<String>().to_uppercase()
}

/// `evaluateIdentify(idc, regs)`.
pub fn evaluate_identify(idc: &Value, regs: &[u16]) -> IdentifyResult {
    let id_raw = regs.first().map(|w| f64::from(*w));
    if let Some(Value::Array(range)) = get(idc, "range") {
        let sc = js_num(get(idc, "scale"));
        let scale = if sc.is_nan() || sc == 0.0 { 1.0 } else { sc };
        let value = id_raw.map(|r| r * scale);
        let supported = value.is_some_and(|v| {
            range.iter().any(|w| {
                let lo = js_num(w.get(0));
                let hi = js_num(w.get(1));
                v >= lo && v <= hi
            })
        });
        return IdentifyResult {
            supported,
            retry: !supported,
            id_raw,
            id_text: value.map(|v| number_to_string(math_round(v * 100.0) / 100.0)),
        };
    }
    let ascii = ascii_of(regs, false);
    let has_prefix = get(idc, "asciiPrefix").and_then(Value::as_str);
    let contains = get(idc, "asciiContains").filter(|v| !v.is_null());
    let id_text = (has_prefix.is_some() || contains.is_some()).then(|| ascii.trim_end_matches('\0').trim().to_string());
    if let Some(Value::Array(acc)) = get(idc, "accept") {
        let supported = id_raw.is_some_and(|r| acc.iter().any(|a| js_num(Some(a)) == r));
        return IdentifyResult { supported, retry: false, id_raw, id_text };
    }
    if let Some(p) = has_prefix {
        return IdentifyResult { supported: ascii.starts_with(p), retry: false, id_raw, id_text };
    }
    if let Some(c) = contains {
        let wanted: Vec<String> = match c {
            Value::Array(a) => a.iter().map(|s| squash(&to_js_string(Some(s)))).collect(),
            v => vec![squash(&to_js_string(Some(v)))],
        };
        let texts = [squash(&ascii), squash(&ascii_of(regs, true))];
        let supported = wanted.iter().any(|w| !w.is_empty() && texts.iter().any(|t| t.contains(w.as_str())));
        return IdentifyResult { supported, retry: false, id_raw, id_text };
    }
    IdentifyResult { supported: false, retry: false, id_raw, id_text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kennung_wie_node() {
        assert!(evaluate_identify(&json!({"accept": [1536, 6]}), &[1536]).supported);
        assert!(!evaluate_identify(&json!({"accept": [1536]}), &[0x500]).supported);
        let r = evaluate_identify(&json!({"range": [[47, 53]], "scale": 0.01}), &[5001]);
        assert!(r.supported);
        assert_eq!(r.id_text.as_deref(), Some("50.01"));
        let r = evaluate_identify(&json!({"range": [[47, 53]], "scale": 0.01}), &[0]);
        assert!(!r.supported && r.retry);
        // "SunS"-artiger Text, Huawei-Präfix.
        assert!(evaluate_identify(&json!({"asciiPrefix": "SUN2000"}), &[0x5355, 0x4e32, 0x3030, 0x3030]).supported);
        assert!(evaluate_identify(&json!({"asciiContains": "solax"}), &[0x6f53, 0x616c, 0x0078]).supported, "vertauschte Bytes");
        assert_eq!(identify_quantity(&json!({"asciiPrefix": "SUN2000", "quantity": 2})), 4.0);
    }
}
