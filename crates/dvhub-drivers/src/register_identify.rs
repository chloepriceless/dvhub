//! Gerätekennung über ein Kennungsregister (`identify.kind = "register"`): `services/inverter/register-identify.js`
//! @ 84694cce. Nur Lesen und Bewerten; ob geschrieben werden darf, entscheidet das Schreibtor anhand von
//! [`device_matches_identify`] und `supported`.

use dvhub_config::js::{is_js_space, number_to_string, stringify, to_js_string, to_number};
use dvhub_types::js::math_round;
use serde::Serialize;
use serde_json::Value;

/// `registerIdentifyKey(cfg)`: Schlüssel, an den eine Erkennung gebunden ist (Hersteller + Kennungsregel).
pub fn register_identify_key(manufacturer: Option<&Value>, identify: Option<&Value>) -> String {
    let g = |k: &str| identify.and_then(|i| i.get(k)).cloned().unwrap_or(Value::Null);
    let arr = vec![
        manufacturer.cloned().unwrap_or(Value::Null),
        g("fc"),
        g("address"),
        g("quantity"),
        g("accept"),
        g("asciiPrefix"),
        g("asciiContains"),
        g("range"),
        g("scale"),
    ];
    stringify(Some(&Value::Array(arr)))
}

/// `deviceMatchesIdentify(cfg, device)`: Kennungsregister nur mit gleichem Schlüssel; ein Gerät der jeweils anderen
/// Erkennungsart gilt nie (Gerät ohne `kind` zählt als Sungrow).
pub fn device_matches_identify(
    identify_kind: Option<&str>,
    key_now: &str,
    device_kind: Option<&str>,
    device_identify_key: Option<&str>,
) -> bool {
    let dev_kind = device_kind.unwrap_or("sungrow");
    if identify_kind == Some("register") {
        return dev_kind == "register" && device_identify_key == Some(key_now);
    }
    dev_kind != "register"
}

/// `identifyQuantity(idc)`: `max(1, Number(quantity) || 0, ceil(asciiPrefix.length / 2))`.
pub fn identify_quantity(identify: Option<&Value>) -> f64 {
    let ascii_len = match identify.and_then(|i| i.get("asciiPrefix")) {
        Some(Value::String(s)) => (s.encode_utf16().count() as f64 / 2.0).ceil(),
        _ => 0.0,
    };
    let q = to_number(identify.and_then(|i| i.get("quantity")));
    let q = if q.is_nan() { 0.0 } else { q };
    1f64.max(q).max(ascii_len)
}

/// Ergebnis von `evaluateIdentify`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Evaluation {
    pub supported: bool,
    pub retry: bool,
    pub id_raw: Option<f64>,
    pub id_text: Option<String>,
}

pub fn ascii_of(regs: &[u16], swap: bool) -> String {
    regs.iter()
        .flat_map(|w| {
            let (hi, lo) = ((w >> 8) as u8, (w & 0xff) as u8);
            if swap { [lo, hi] } else { [hi, lo] }
        })
        .map(char::from)
        .collect()
}

/// `squash(s)`: Leerraum und NUL weg, Großbuchstaben (JS `toUpperCase`).
fn squash(s: &str) -> String {
    s.chars().filter(|c| !is_js_space(*c) && *c != '\0').collect::<String>().to_uppercase()
}

/// JS `Number(x)` mit SameValueZero-Vergleich (`includes`): NaN gleich NaN.
fn same_value_zero(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

/// `evaluateIdentify(idc, regs)`. `Err` = Node würfe (ein Fenster in `range` ist kein Array/Text) – der Aufrufer behandelt
/// es wie einen Lesefehler.
pub fn evaluate_identify(identify: Option<&Value>, regs: &[u16]) -> Result<Evaluation, String> {
    let get = |k: &str| identify.and_then(|i| i.get(k));
    let raw = regs.first().map_or(f64::NAN, |w| f64::from(*w));
    let id_raw = raw.is_finite().then_some(raw);
    if let Some(Value::Array(range)) = get("range") {
        let scale = to_number(get("scale"));
        let scale = if scale == 0.0 || scale.is_nan() { 1.0 } else { scale };
        let value = id_raw.map(|r| r * scale);
        let mut supported = false;
        for win in range {
            // `([lo, hi]) => …`: Arrays und Texte lassen sich zerlegen, alles andere wirft in Node.
            let (lo, hi) = match win {
                Value::Array(a) => (to_number(a.first()), to_number(a.get(1))),
                Value::String(s) => {
                    let mut ch = s.encode_utf16().map(|u| Value::String(String::from_utf16_lossy(&[u])));
                    (to_number(ch.next().as_ref()), to_number(ch.next().as_ref()))
                }
                _ => return Err(format!("{} is not iterable", to_js_string(Some(win)))),
            };
            if let Some(v) = value
                && v >= lo
                && v <= hi
            {
                supported = true;
                break;
            }
        }
        let id_text = value.map(|v| number_to_string(math_round(v * 100.0) / 100.0));
        return Ok(Evaluation { supported, retry: !supported, id_raw, id_text });
    }
    let ascii = ascii_of(regs, false);
    let prefix = match get("asciiPrefix") {
        Some(Value::String(p)) => Some(p.as_str()),
        _ => None,
    };
    let contains = get("asciiContains").filter(|v| !v.is_null());
    let id_text = (prefix.is_some() || contains.is_some()).then(|| dvhub_config::js::trim(ascii.trim_end_matches('\0')).to_string());
    if let Some(Value::Array(accept)) = get("accept") {
        let supported = accept.iter().any(|a| same_value_zero(to_number(Some(a)), raw));
        return Ok(Evaluation { supported, retry: false, id_raw, id_text });
    }
    if let Some(p) = prefix {
        return Ok(Evaluation { supported: ascii.starts_with(p), retry: false, id_raw, id_text });
    }
    if let Some(c) = contains {
        let wanted: Vec<String> = match c {
            Value::Array(a) => a.iter().map(|s| squash(&to_js_string(Some(s)))).collect(),
            other => vec![squash(&to_js_string(Some(other)))],
        };
        let texts = [squash(&ascii), squash(&ascii_of(regs, true))];
        let supported = wanted.iter().any(|w| !w.is_empty() && texts.iter().any(|t| t.contains(w.as_str())));
        return Ok(Evaluation { supported, retry: false, id_raw, id_text });
    }
    Ok(Evaluation { supported: false, retry: false, id_raw, id_text })
}

/// `state.victron.device` eines Kennungsregister-Profils.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterDevice {
    pub vendor: String,
    pub kind: &'static str,
    pub supported: bool,
    pub retry: bool,
    pub endpoint_key: String,
    pub identify_key: String,
    pub identified_at: i64,
    pub id_raw: Option<f64>,
    pub id_text: Option<String>,
}
