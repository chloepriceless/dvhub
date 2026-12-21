//! Eingebaute Peak-Shaving-Funktion des Wechselrichters (P5) – reine Teile von Node
//! `services/peak-shaving/builtin.js` @84694cce: Kodierung der Register und Tor-Richtlinien. Der Dienst
//! (`createBuiltinPeakShaving`: Sichern, Schreiben über das Tor, Rücknahme) sitzt in `dvhub-grid`.
//!
//! Die Register stehen im Herstellerprofil im Block `peakShavingBuiltin` – ungetestet, an keinem Gerät geprüft.
//! Geschrieben werden ausschließlich diese Adressen, nur bei Abweichung, höchstens alle 15 min je Punkt, eine
//! geänderte Grenze erst ab 500 W Unterschied; Reserve-SoC nie zurück (H-8).

use crate::js::{max, min};
use dvhub_config::js::{prop, to_number};
use serde_json::{Value, json};

pub const BUILTIN_GATE_DEVICE: &str = "ps-builtin";
pub const BUILTIN_MIN_WRITE_INTERVAL_MS: f64 = 15.0 * 60_000.0;
pub const BUILTIN_LIMIT_STEP_W: f64 = 500.0;
const RESOURCE: &str = "peakShavingBuiltin";

/// Tor-Richtlinien der drei möglichen Punkte (Node `builtinGatePolicies()`): Grenze/Betriebsart einmal zurück,
/// Reserve-SoC nie (H-8).
pub fn builtin_gate_policies() -> Value {
    let base = |extra: Value| {
        let mut o = json!({"class": "battery_grid", "resource": RESOURCE, "sink": BUILTIN_GATE_DEVICE, "targetKind": "modbus"});
        if let (Some(o), Value::Object(e)) = (o.as_object_mut(), extra) {
            o.extend(e);
        }
        o
    };
    json!({
        "psLimit": base(json!({"unit": "W", "neutral": {"kind": "restoreBefore"}})),
        "psMode": base(json!({"neutral": {"kind": "restoreBefore"}})),
        "psReserveSoc": base(json!({"unit": "%", "neutral": {"kind": "never"}})),
    })
}

/// JS `ToInt32` (für `& 0xffff`).
fn to_int32(x: f64) -> i64 {
    if !x.is_finite() {
        return 0;
    }
    let m = x.trunc().rem_euclid(4_294_967_296.0);
    let m = if m >= 2_147_483_648.0 { m - 4_294_967_296.0 } else { m };
    m as i64
}

fn is_uint32(spec: &Value) -> bool {
    prop(Some(spec), "writeType") == Some(&Value::String("uint32".into()))
}

fn little_endian(spec: &Value) -> bool {
    prop(Some(spec), "wordOrder") == Some(&Value::String("le".into()))
}

/// Schreibskala des Punkts: `Number(spec.scale) > 0 ? Number(spec.scale) : 1`.
pub fn spec_scale(spec: &Value) -> f64 {
    let s = to_number(prop(Some(spec), "scale"));
    if s > 0.0 { s } else { 1.0 }
}

/// Rohwert und Wörter einer Grenze.
#[derive(Debug, Clone, PartialEq)]
pub struct Encoded {
    /// Rohwert (NaN, wenn Node NaN rechnet: Watt keine Zahl).
    pub raw: f64,
    pub words: Vec<f64>,
}

/// Rohwörter für eine Grenze in W nach Profilpunkt (uint16 bzw. uint32 mit Wortreihenfolge). Abgerundet: die Grenze des
/// Geräts darf das Ziel nie überschreiten. Node `encodeLimit(spec, watts)`.
pub fn encode_limit(spec: &Value, watts: f64) -> Encoded {
    let scale = spec_scale(spec);
    let cap = if is_uint32(spec) { 4_294_967_295.0 } else { 65_535.0 };
    // `Number(spec.max ?? max)`
    let spec_max = match prop(Some(spec), "max") {
        None | Some(Value::Null) => cap,
        m => to_number(m),
    };
    let raw = max(0.0, min(min(spec_max, cap), (watts / scale + 1e-9).floor()));
    if is_uint32(spec) {
        let hi = (to_int32((raw / 65_536.0).floor()) & 0xffff) as f64;
        let lo = (to_int32(raw) & 0xffff) as f64;
        return Encoded { raw, words: if little_endian(spec) { vec![lo, hi] } else { vec![hi, lo] } };
    }
    Encoded { raw, words: vec![raw] }
}

/// Wörter → Rohwert (Node `decodeWords(spec, words)`); `None` ohne (genug) Wörter.
pub fn decode_words(spec: &Value, words: &[f64]) -> Option<f64> {
    if words.is_empty() {
        return None;
    }
    let w: Vec<f64> = words.iter().map(|x| (to_int32(*x) & 0xffff) as f64).collect();
    if is_uint32(spec) {
        if w.len() < 2 {
            return None;
        }
        let (a, b) = if little_endian(spec) { (w[1], w[0]) } else { (w[0], w[1]) };
        return Some(a * 65_536.0 + b);
    }
    Some(w[0])
}

/// Anzahl der Register des Punkts.
pub fn quantity(spec: &Value) -> u16 {
    if is_uint32(spec) { 2 } else { 1 }
}

fn integer(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v);
    (n.is_finite() && n.fract() == 0.0).then_some(n)
}

/// Betriebsart: fester Wert (`value`) oder Bits setzen (`setBits`, Lesen-Ändern-Schreiben). Node
/// `desiredMode(spec, currentRaw)`.
pub fn desired_mode(spec: &Value, current_raw: Option<f64>) -> Option<f64> {
    if let Some(v) = integer(prop(Some(spec), "value")) {
        return Some((to_int32(v) & 0xffff) as f64);
    }
    let bits = integer(prop(Some(spec), "setBits"))?;
    let cur = current_raw.filter(|c| c.is_finite() && c.fract() == 0.0)?;
    Some(((to_int32(cur) | to_int32(bits)) & 0xffff) as f64)
}
