//! JavaScript-Semantik auf losen JSON-Werten – eine Quelle für die Node-Vorlagen von `dvhub-prices` und
//! `dvhub-forecast` (vorher wortgleiche Kopien in beiden `js.rs`) und für den
//! Wahrheitswert `truthy`, den `dvhub-config` und `dvhub-io` brauchen.
//!
//! `Number(x)`, Wahrheitswerte, Rundungen (`roundCtKwh`, `Math.round((v + EPSILON) · 10^d) / 10^d`) und JSON-Zahlen
//! in Node-Form. Damit die Golden-Vektoren 1:1 passen, rechnen die Funktionen auf [`Value`] und wandeln wie JS.
//!
//! Achtung, bewusst **nicht** dasselbe wie `dvhub_config::js::to_number`/`string_to_number`: andere Behandlung von
//! Leerraum, Arrays und Dezimalschreibweise (siehe Test `zahl_wandlung_weicht_von_config_ab`).

use crate::js::{math_round, round_fixed};
use serde_json::{Map, Value};

/// `Number(v)` für einen JSON-Wert (`undefined` = `None` → NaN).
pub fn number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => string_to_number(s),
        // Number([]) = 0, Number([5]) = 5, Number(['7']) = 7, sonst NaN; Objekte NaN.
        Some(Value::Array(a)) => match a.as_slice() {
            [] => 0.0,
            [x] if !x.is_array() && !x.is_object() => match x {
                Value::Null => 0.0,
                Value::Bool(_) => f64::NAN,
                other => number(Some(other)),
            },
            _ => f64::NAN,
        },
        Some(Value::Object(_)) => f64::NAN,
    }
}

/// `Number(v)` für einen Feldwert `obj?.[key]`.
pub fn num_at(obj: &Value, key: &str) -> f64 {
    number(obj.get(key))
}

/// `Number(s)` für eine Zeichenkette (ECMA-262 StringToNumber).
pub fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    let (neg, body) = match t.as_bytes()[0] {
        b'+' => (false, &t[1..]),
        b'-' => (true, &t[1..]),
        _ => (false, t),
    };
    if let Some(rest) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return radix(rest, 16);
    }
    if let Some(rest) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        return radix(rest, 8);
    }
    if let Some(rest) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        return radix(rest, 2);
    }
    if body == "Infinity" {
        return if neg { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    // Nur Dezimalziffern, ein Punkt, ein Exponent – Rusts parse nähme auch „inf“, „nan“.
    let ok = !body.is_empty()
        && body.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        && body.bytes().next().is_some_and(|b| b.is_ascii_digit() || b == b'.');
    if !ok {
        return f64::NAN;
    }
    match body.parse::<f64>() {
        Ok(x) => {
            if neg {
                -x
            } else {
                x
            }
        }
        Err(_) => f64::NAN,
    }
}

fn radix(s: &str, r: u32) -> f64 {
    if s.is_empty() {
        return f64::NAN;
    }
    let mut x = 0.0f64;
    for c in s.chars() {
        match c.to_digit(r) {
            Some(d) => x = x * f64::from(r) + f64::from(d),
            None => return f64::NAN,
        }
    }
    x
}

/// JS-Wahrheitswert.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `v === true`.
pub fn is_true(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true)))
}

/// Objekt aus Paaren in Einfügereihenfolge (wie ein JS-Objektliteral; doppelter Schlüssel überschreibt, behält die Stelle).
pub fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// `{ ...a, ...b }` für zwei Objekte: Schlüssel aus `b` überschreiben (an alter Stelle) oder kommen ans Ende. Ist `a`
/// kein Objekt, bleibt es unverändert (`b` entfällt); ist `b` kein Objekt, ebenso.
pub fn merge(mut a: Value, b: Value) -> Value {
    if let (Some(m), Value::Object(o)) = (a.as_object_mut(), b) {
        m.extend(o);
    }
    a
}

/// `decodeURIComponent` (JS wirft bei kaputter Prozent-Folge oder Nicht-UTF-8 → hier `None`).
pub fn decode_uri_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3)?;
            // Nur Hexziffern: `from_str_radix` ließe auch ein führendes `+` zu (`%+1`), JS wirft dort URIError.
            if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Zahl in der Aufzeichnungsform der Vektoren und Mitschnitte: NaN, ±∞ und −0 als `{"$num": "…"}` (JSON kennt sie nicht),
/// ganze Zahlen ohne `.0`. Anders als [`jnum`], das sie zu `null` bzw. `0` macht.
pub fn num_aufzeichnung(x: f64) -> Value {
    if x.is_nan() {
        return serde_json::json!({"$num": "NaN"});
    }
    if x.is_infinite() {
        return serde_json::json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }});
    }
    if x == 0.0 && x.is_sign_negative() {
        return serde_json::json!({"$num": "-0"});
    }
    if x.fract() == 0.0 && x.abs() < 9.007_199_254_740_992e15 {
        return Value::Number(serde_json::Number::from(x as i64));
    }
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

/// `v?.a?.b?.c`: Objektfelder entlang eines Pfads (fehlt eines oder ist ein Zwischenwert kein Objekt, `None`).
pub fn dig<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut c = v;
    for p in path {
        c = c.get(*p)?;
    }
    Some(c)
}

/// `v == null || v === ''`.
pub fn nullish_or_empty(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || matches!(v, Some(Value::String(s)) if s.is_empty())
}

/// `String(v)` (ohne `undefined`: dann `"undefined"`).
pub fn to_js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.as_f64().map(num_to_string).unwrap_or_default(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => {
            a.iter().map(|x| if x.is_null() { String::new() } else { to_js_string(Some(x)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `String(x)` für eine Zahl (Kurzform wie JS für übliche Größen).
pub fn num_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x == 0.0 {
        return "0".into();
    }
    let a = x.abs();
    if (1e-6..1e21).contains(&a) {
        // Rust gibt die kürzeste Darstellung ohne Exponent aus (wie JS in diesem Bereich; JS wechselt ab < 1e-6, also 1.5e-7).
        format!("{x}")
    } else {
        // Exponentenform wie JS: 1e+21, 1.5e-7
        let s = format!("{x:e}");
        match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => s,
        }
    }
}

/// JSON-Zahl in Node-Form: ganze Zahlen ohne `.0`, NaN/±∞ → `null` (wie `JSON.stringify`), −0 → 0.
pub fn jnum(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x == x.trunc() && x.abs() < 9.007_199_254_740_992e15 {
        return Value::from(x as i64);
    }
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

/// `Option<f64>` als JSON (`None` → `null`).
pub fn jopt(x: Option<f64>) -> Value {
    x.map_or(Value::Null, jnum)
}

/// `Number.isFinite(x) ? x : null` als Option.
pub fn finite(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}

/// `roundCtKwh` (server-utils): `Number(Number(value || 0).toFixed(2))`.
pub fn round_ct_kwh(x: f64) -> f64 {
    let v = if x.is_nan() || x == 0.0 { 0.0 } else { x };
    let r = round_fixed(v, 2);
    if r == 0.0 { 0.0 } else { r }
}

/// `roundCtKwh(value)` für einen JSON-Wert (`Number(value || 0)`).
pub fn round_ct_kwh_value(v: Option<&Value>) -> f64 {
    if truthy(v) { round_ct_kwh(number(v)) } else { 0.0 }
}

/// `Math.round((v + Number.EPSILON) * 10^d) / 10^d`.
pub fn round_eps(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    math_round((v + f64::EPSILON) * f) / f
}

/// `Math.round(v * 10^d) / 10^d`.
pub fn round_plain(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    math_round(v * f) / f
}

/// `round2` aus server-utils mit `nullOnInvalid`: vorzeichenrichtig, EPSILON-korrigiert.
pub fn round2_signed(x: f64) -> Option<f64> {
    if !x.is_finite() {
        return None;
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    Some(sign * (math_round((x.abs() + f64::EPSILON) * 100.0) / 100.0))
}

/// `new Date(v).getTime()` für JSON-Werte (Zahl = ms, Zeichenkette = `Date.parse`); ungültig → `None`.
pub fn ts_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => {
            let x = n.as_f64()?;
            (x.is_finite() && x.abs() <= 8.64e15).then_some(x.trunc() as i64)
        }
        Value::String(s) => crate::jsdate::date_parse(s),
        // new Date(null) = 0, new Date(true) = 1
        Value::Null => Some(0),
        Value::Bool(b) => Some(i64::from(*b)),
        // {"$date": "…"} aus den Golden-Vektoren
        Value::Object(m) => m.get("$date").and_then(Value::as_str).and_then(crate::jsdate::date_parse),
        Value::Array(_) => None,
    }
}

/// Objekt-Zugriff `v?.[key]` als `Option<&Value>`; `null`/`undefined` zählen als fehlend.
pub fn get<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|x| x.get(key)).filter(|x| !x.is_null())
}

/// Leeres Objekt (`{}`).
pub fn empty_obj() -> Value {
    Value::Object(Map::new())
}

/// `encodeURIComponent`.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `new URLSearchParams(pairs).toString()` (application/x-www-form-urlencoded).
pub fn form_urlencode(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"*-._".contains(&b) {
                out.push(char::from(b));
            } else if b == b' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

/// `new URLSearchParams(body).get(key)`. Dekodiert auf Bytes: die Eingabe ist fremd, hinter `%` kann mitten im
/// Zweierfenster ein Mehrbyte-Zeichen liegen (AR-1).
pub fn form_get(body: &str, key: &str) -> Option<String> {
    fn hex(b: Option<&u8>) -> Option<u8> {
        char::from(*b?).to_digit(16).and_then(|d| u8::try_from(d).ok())
    }
    fn dec(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'+' => out.push(b' '),
                b'%' => match (hex(b.get(i + 1)), hex(b.get(i + 2))) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi << 4 | lo);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                },
                c => out.push(c),
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    body.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| dec(k) == key).map(|(_, v)| dec(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// AR-1: jede Eingabe muss ohne Abbruch dekodierbar sein, auch mit Mehrbyte-Zeichen hinter `%`.
    #[test]
    fn form_get_bricht_bei_keiner_eingabe_ab() {
        // Erwartung = `new URLSearchParams(body).get("k")` (Node 22).
        for (body, want) in [
            ("k=%a\u{e9}", "%a\u{e9}"),
            ("k=%\u{e9}", "%\u{e9}"),
            ("k=%\u{20ac}1", "%\u{20ac}1"),
            ("k=1%\u{1f600}", "1%\u{1f600}"),
            ("k=%", "%"),
            ("k=%4", "%4"),
            ("k=%41", "A"),
            ("k=%c3%a9+x", "\u{e9} x"),
            ("k=%zz", "%zz"),
            ("k=%+1", "% 1"),
            ("k=%ff", "\u{fffd}"),
            ("%6b=5", "5"),
        ] {
            assert_eq!(form_get(body, "k").as_deref(), Some(want), "{body}");
        }
        // Alle kurzen Folgen aus kritischen Zeichen, als Wert und als Schlüssel.
        let z = ['%', 'a', '4', '+', '&', '=', '\u{e9}', '\u{20ac}', '\u{1f600}'];
        for a in z {
            for b in z {
                for c in z {
                    for d in z {
                        let t = String::from_iter([a, b, c, d]);
                        let _ = form_get(&format!("k={t}"), "k");
                        let _ = form_get(&format!("{t}=1"), "k");
                    }
                }
            }
        }
    }

    /// Grenzwerte, an denen Varianten der Wahrheits-/Gleichheitshelfer auseinanderlaufen können.
    fn grenzwerte() -> Vec<Option<Value>> {
        vec![
            None,
            Some(json!(null)),
            Some(json!(0)),
            Some(json!(-0.0)),
            Some(json!(0.5)),
            Some(json!(-0.5)),
            Some(json!(1e308)),
            Some(json!(f64::MIN_POSITIVE)),
            Some(json!("")),
            Some(json!(" ")),
            Some(json!("0")),
            Some(json!("abc")),
            Some(json!("1e400")),
            Some(json!(true)),
            Some(json!(false)),
            Some(json!([])),
            Some(json!({})),
            Some(json!([0])),
        ]
    }

    #[test]
    fn is_true_nur_echtes_true() {
        let erwartet =
            [false, false, false, false, false, false, false, false, false, false, false, false, false, true, false, false, false, false];
        for (v, e) in grenzwerte().iter().zip(erwartet) {
            assert_eq!(is_true(v.as_ref()), e, "{v:?}");
        }
    }

    #[test]
    fn obj_behaelt_einfuegereihenfolge_und_letzten_wert() {
        let o = obj(vec![("b", json!(1)), ("a", json!(2)), ("b", json!(3))]);
        let keys: Vec<&String> = o.as_object().map(|m| m.keys().collect()).unwrap_or_default();
        assert_eq!(keys, ["b", "a"], "doppelter Schlüssel behält die erste Stelle, nimmt den letzten Wert");
        assert_eq!(o["b"], json!(3));
        assert_eq!(obj(vec![]), json!({}));
    }

    /// Node 22: `String(1.5e-7)` = "1.5e-7", `String(5e-7)` = "5e-7", `String(1e-6)` = "0.000001",
    /// `String(123e-20)` = "1.23e-18", `String(1e21)` = "1e+21", `String(-0)` = "0".
    #[test]
    fn num_to_string_kleine_zahlen_wie_js() {
        assert_eq!(num_to_string(1.5e-7), "1.5e-7");
        assert_eq!(num_to_string(5e-7), "5e-7");
        assert_eq!(num_to_string(-5e-7), "-5e-7");
        assert_eq!(num_to_string(1e-6), "0.000001");
        assert_eq!(num_to_string(1.5e-6), "0.0000015");
        assert_eq!(num_to_string(123e-20), "1.23e-18");
        assert_eq!(num_to_string(1e21), "1e+21");
        assert_eq!(num_to_string(-0.0), "0");
    }

    /// Node: `decodeURIComponent('%+1')` wirft URIError (nur Hexziffern, kein Vorzeichen).
    #[test]
    fn decode_uri_component_lehnt_vorzeichen_ab() {
        assert_eq!(decode_uri_component("%+1"), None);
        assert_eq!(decode_uri_component("%-1"), None);
        assert_eq!(decode_uri_component("%+a"), None);
        assert_eq!(decode_uri_component("%1+"), None);
        assert_eq!(decode_uri_component("%2b").as_deref(), Some("+"));
    }

    #[test]
    fn decode_uri_component_randwerte() {
        let d = |s: &str| decode_uri_component(s);
        assert_eq!(d("").as_deref(), Some(""));
        assert_eq!(d("a%20b").as_deref(), Some("a b"));
        assert_eq!(d("a%2Fb").as_deref(), Some("a/b"));
        assert_eq!(d("%C3%A4").as_deref(), Some("ä"));
        assert_eq!(d("ä").as_deref(), Some("ä"));
        assert_eq!(d("%"), None);
        assert_eq!(d("%4"), None, "abgeschnitten");
        assert_eq!(d("%ZZ"), None);
        assert_eq!(d("%E4"), None, "kein gültiges UTF-8");
        assert_eq!(d("%E0%A4%A"), None);
        assert_eq!(d("%ä"), None, "Zeichengrenze mitten in der Folge");
        assert_eq!(d("a+b").as_deref(), Some("a+b"), "Plus bleibt (kein Formular-Dekodieren)");
        // Passt zum Gegenstück.
        for t in ["a b/ü?x=1&y=%", "", "100 %"] {
            assert_eq!(d(&encode_uri_component(t)).as_deref(), Some(t));
        }
    }

    #[test]
    fn num_aufzeichnung_randwerte() {
        assert_eq!(num_aufzeichnung(f64::NAN), json!({"$num": "NaN"}));
        assert_eq!(num_aufzeichnung(f64::INFINITY), json!({"$num": "Infinity"}));
        assert_eq!(num_aufzeichnung(f64::NEG_INFINITY), json!({"$num": "-Infinity"}));
        assert_eq!(num_aufzeichnung(-0.0), json!({"$num": "-0"}));
        assert_eq!(num_aufzeichnung(0.0), json!(0));
        assert_eq!(num_aufzeichnung(0.5), json!(0.5));
        assert_eq!(num_aufzeichnung(-0.5), json!(-0.5));
        assert_eq!(num_aufzeichnung(5.0).to_string(), "5", "ganze Zahl ohne .0");
        assert_eq!(num_aufzeichnung(1e300), json!(1e300), "sehr groß bleibt Fließkomma");
        assert_eq!(num_aufzeichnung(9.007_199_254_740_992e15), json!(9.007_199_254_740_992e15), "ab 2^53 Fließkomma");
    }

    #[test]
    fn dig_pfad() {
        let v = json!({"a": {"b": [1, 2], "n": null}, "s": "x"});
        assert_eq!(dig(&v, &[]), Some(&v));
        assert_eq!(dig(&v, &["a", "b"]), Some(&json!([1, 2])));
        assert_eq!(dig(&v, &["a", "n"]), Some(&Value::Null), "null ist vorhanden");
        assert_eq!(dig(&v, &["a", "x"]), None);
        assert_eq!(dig(&v, &["s", "x"]), None, "Zeichenkette hat keine Felder");
        assert_eq!(dig(&v, &["a", "b", "0"]), None, "Arrays nur über get(Name), nicht Index-Text");
    }

    #[test]
    fn merge_wie_objekt_spread() {
        assert_eq!(merge(json!({"a": 1, "b": 2}), json!({"b": 3, "c": 4})), json!({"a": 1, "b": 3, "c": 4}));
        assert_eq!(merge(json!({"a": 1}), json!(null)), json!({"a": 1}), "b kein Objekt");
        assert_eq!(merge(json!({"a": 1}), json!([1])), json!({"a": 1}));
        assert_eq!(merge(json!(5), json!({"a": 1})), json!(5), "a kein Objekt bleibt");
        assert_eq!(merge(json!([1]), json!({"a": 1})), json!([1]));
    }

    #[test]
    fn zahl_wie_js() {
        assert_eq!(number(Some(&json!(null))), 0.0);
        assert_eq!(number(Some(&json!(""))), 0.0);
        assert_eq!(number(Some(&json!(" 12.5 "))), 12.5);
        assert!(number(Some(&json!("12,5"))).is_nan());
        assert!(number(Some(&json!("inf"))).is_nan());
        assert_eq!(number(Some(&json!("-Infinity"))), f64::NEG_INFINITY);
        assert_eq!(number(Some(&json!("0x10"))), 16.0);
        assert_eq!(number(Some(&json!(true))), 1.0);
        assert!(number(None).is_nan());
        assert!(number(Some(&json!({}))).is_nan());
        assert_eq!(number(Some(&json!([]))), 0.0);
        assert_eq!(number(Some(&json!(["7"]))), 7.0);
        assert_eq!(number(Some(&json!(".5"))), 0.5);
        assert_eq!(number(Some(&json!("1e3"))), 1000.0);
    }

    #[test]
    fn json_zahlen() {
        assert_eq!(jnum(900000.0).to_string(), "900000");
        assert_eq!(jnum(30.12).to_string(), "30.12");
        assert_eq!(jnum(f64::NAN), Value::Null);
        assert_eq!(jnum(-0.0).to_string(), "0");
        assert_eq!(num_to_string(30.5), "30.5");
        assert_eq!(num_to_string(30.0), "30");
        assert_eq!(round_ct_kwh(12.345), 12.35);
        assert_eq!(round_ct_kwh(f64::NAN), 0.0);
    }

    #[test]
    fn kodierung() {
        assert_eq!(encode_uri_component("DE-LU a/b"), "DE-LU%20a%2Fb");
        let f = form_urlencode(&[("scope", "openid offline_access"), ("u", "a@b.de")]);
        assert_eq!(f, "scope=openid+offline_access&u=a%40b.de");
        assert_eq!(form_get(&f, "u").as_deref(), Some("a@b.de"));
        assert_eq!(form_get(&f, "scope").as_deref(), Some("openid offline_access"));
    }

    /// Grenzwerte des gemeinsamen Wahrheitswerts (`!!v`): jede Fachstelle verlässt sich darauf.
    #[test]
    fn wahrheitswert_randwerte() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&json!(null))));
        assert!(!truthy(Some(&json!(false))));
        assert!(truthy(Some(&json!(true))));
        assert!(!truthy(Some(&json!(0))));
        assert!(!truthy(Some(&json!(0.0))));
        assert!(!truthy(Some(&json!(-0.0))));
        assert!(truthy(Some(&json!(0.5))));
        assert!(truthy(Some(&json!(-0.5))));
        assert!(truthy(Some(&json!(1e308))));
        assert!(truthy(Some(&json!(-1))));
        assert!(!truthy(Some(&json!(""))));
        assert!(truthy(Some(&json!(" "))));
        assert!(truthy(Some(&json!("0"))));
        assert!(truthy(Some(&json!("false"))));
        assert!(truthy(Some(&json!([]))));
        assert!(truthy(Some(&json!({}))));
        // `v === true` ist enger: nur das Boolesche `true`.
        for (v, erwartet) in [(json!(true), true), (json!(1), false), (json!("true"), false), (json!(null), false)] {
            assert_eq!(is_true(Some(&v)), erwartet, "{v}");
        }
        assert!(!is_true(None));
    }

    /// Grenzwerte der Zahlwandlung (`Number(v)`) und der JSON-Zahl in Node-Form.
    #[test]
    fn zahlwandlung_randwerte() {
        assert!(number(Some(&json!(" "))) == 0.0);
        assert_eq!(number(Some(&json!("0"))), 0.0);
        assert_eq!(number(Some(&json!(1e308))), 1e308);
        assert!(number(Some(&json!([1, 2]))).is_nan());
        assert_eq!(number(Some(&json!([null]))), 0.0);
        assert!(number(Some(&json!([true]))).is_nan());
        assert_eq!(jnum(0.5), json!(0.5));
        assert_eq!(jnum(-0.5), json!(-0.5));
        assert_eq!(jnum(f64::INFINITY), Value::Null);
        assert_eq!(jnum(1e300).as_f64(), Some(1e300));
        assert_eq!(jopt(None), Value::Null);
        assert_eq!(finite(f64::NAN), None);
        assert_eq!(finite(-0.0).map(f64::to_bits), Some((-0.0f64).to_bits()));
        assert_eq!(round_ct_kwh(-0.0).to_bits(), 0.0f64.to_bits());
        assert_eq!(round_ct_kwh(0.5), 0.5);
        assert_eq!(round_ct_kwh_value(Some(&json!(""))), 0.0);
        assert_eq!(round_ct_kwh_value(Some(&json!("1.005"))), 1.0);
        assert_eq!(round2_signed(-0.5), Some(-0.5));
        assert_eq!(round2_signed(f64::NAN), None);
        assert!(nullish_or_empty(None) && nullish_or_empty(Some(&json!(""))) && !nullish_or_empty(Some(&json!("0"))));
        assert_eq!(num_to_string(-0.0), "0");
        assert_eq!(num_to_string(1e21), "1e+21");
        assert_eq!(to_js_string(Some(&json!([1, null, "a"]))), "1,,a");
        assert_eq!(ts_of(Some(&json!(null))), Some(0));
        assert_eq!(ts_of(Some(&json!([]))), None);
        assert_eq!(ts_of(Some(&json!(9e15))), None);
    }
}
