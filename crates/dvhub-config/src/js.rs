//! JavaScript-Semantik für JSON-Werte, so wie `config-model.js` sie benutzt.
//!
//! `undefined` ist `None`, alles andere ein [`Value`]. Zahlen werden wie JS-Doubles behandelt:
//! [`num`] legt ganze Werte als Ganzzahl ab (damit `1` nicht als `1.0` geschrieben wird),
//! `NaN`/`±Infinity` als `null` (so schreibt sie `JSON.stringify`). Für die Ausgabe gibt es einen
//! eigenen Serialisierer ([`stringify`], [`stringify_pretty`]) mit JS-Zahlenformat und
//! JS-Schlüsselreihenfolge (Array-Index-Schlüssel zuerst, aufsteigend).

use serde_json::{Map, Number, Value};

/// Eigenschaften, die `key in obj` für jedes einfache Objekt über `Object.prototype` findet.
const OBJECT_PROTO_KEYS: &[&str] = &[
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

/// `isPlainObject(v)`: Objekt, kein Array, nicht `null`.
pub fn is_plain(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_)))
}

/// `key in obj` für ein einfaches Objekt (eigene Schlüssel oder `Object.prototype`).
pub fn obj_in(m: &Map<String, Value>, key: &str) -> bool {
    m.contains_key(key) || OBJECT_PROTO_KEYS.contains(&key)
}

/// `key in v` für Objekte und Arrays (`hasPath` in config-model.js lässt beide zu).
pub fn value_in(v: &Value, key: &str) -> bool {
    match v {
        Value::Object(m) => obj_in(m, key),
        Value::Array(a) => key == "length" || array_index(key).is_some_and(|i| (i as usize) < a.len()),
        _ => false,
    }
}

/// `v?.[key]` – Eigenschaft lesen; für Nicht-Objekte `undefined` (Arrays nur per Index).
pub fn prop<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    match v? {
        Value::Object(m) => m.get(key),
        Value::Array(a) => array_index(key).and_then(|i| a.get(i as usize)),
        _ => None,
    }
}

/// Kanonischer Array-Index-Schlüssel (`"0"`, `"12"`, nicht `"01"`, `< 2^32 − 1`).
pub fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n < u64::from(u32::MAX) { Some(n as u32) } else { None }
}

/// JS-Wahrheitswert (`!!v`) – eine Quelle: [`dvhub_types::jsvalue::truthy`].
pub use dvhub_types::jsvalue::truthy;

/// `v == null` (null oder undefined).
pub fn nullish(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

/// `v === ''`.
pub fn is_empty_str(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if s.is_empty())
}

/// `a === b` für JSON-Werte (Objekte/Arrays sind nie gleich, sie stammen nie vom selben Objekt).
pub fn strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x == y,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(Value::String(x)), Some(Value::String(y))) => x == y,
        _ => false,
    }
}

/// JS-Leerraum (WhiteSpace + LineTerminator), wie ihn `String.prototype.trim` und `\s` kennen.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// `s.trim()`.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `typeof v` für JSON-Werte.
pub fn type_of(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(_) => "object",
    }
}

/// JS-Double als JSON-Wert: ganze Zahlen bis 2^53 als Ganzzahl, `-0` als `0`,
/// nicht endliche als `null` (wie `JSON.stringify`).
pub fn num(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x == 0.0 {
        return Value::Number(Number::from(0));
    }
    if x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_992.0 {
        return Value::Number(Number::from(x as i64));
    }
    Number::from_f64(x).map_or(Value::Null, Value::Number)
}

/// Zahlen eines frisch gelesenen JSON auf JS-Doubles abbilden (große Ganzzahlen verlieren
/// Stellen wie bei `JSON.parse`).
pub fn normalize_numbers(v: &mut Value) {
    match v {
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            *v = num(x);
        }
        Value::Array(a) => a.iter_mut().for_each(normalize_numbers),
        Value::Object(m) => m.values_mut().for_each(normalize_numbers),
        _ => {}
    }
}

/// `Number(v)` (ToNumber) für JSON-Werte; `undefined` → NaN.
pub fn to_number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => string_to_number(s),
        Some(a @ Value::Array(_)) => string_to_number(&to_js_string(Some(a))),
        Some(Value::Object(_)) => f64::NAN,
    }
}

/// `Number(v)`, aber NaN (auch fehlend) wird 0; `-0` bleibt (siehe [`dvhub_types::js::nan_to_zero`]).
pub fn to_number_or_zero(v: Option<&Value>) -> f64 {
    dvhub_types::js::nan_to_zero(to_number(v))
}

/// `v == null ? d : Number(v)`: fehlend und `null` geben den Vorgabewert, alles andere `Number(v)` (auch NaN).
pub fn to_number_or(v: Option<&Value>, d: f64) -> f64 {
    match v {
        None | Some(Value::Null) => d,
        x => to_number(x),
    }
}

/// `Number(v || 0)`: falsche Werte (fehlend, `null`, 0, NaN, `""`, `false`) → 0, sonst `Number(v)` (auch NaN, z. B.
/// für `"abc"`). Anders als [`to_number_or_zero`] (`Number(v) || 0`), das nur NaN zu 0 macht.
pub fn to_number_falsy_zero(v: Option<&Value>) -> f64 {
    if truthy(v) { to_number(v) } else { 0.0 }
}

/// `String(v)` für einen vorhandenen Wert; Zeichenketten unverändert (ohne Umweg über [`to_js_string`]).
pub fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => to_js_string(Some(other)),
    }
}

/// StringToNumber (ECMA-262 7.1.4.1.1).
pub fn string_to_number(s: &str) -> f64 {
    let t = trim(s);
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = t.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            if let Ok(n) = u128::from_str_radix(digits, radix) {
                return n as f64;
            }
            let mut acc = 0.0f64;
            for c in digits.chars() {
                acc = acc * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0));
            }
            return acc;
        }
    }
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    if body == "Infinity" {
        return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    if !is_decimal_literal(body) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// StrUnsignedDecimalLiteral ohne `Infinity`: `1`, `1.`, `.5`, `1.5e-3`.
fn is_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let fs = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - fs;
    }
    if int_digits + frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let es = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == es {
            return false;
        }
    }
    i == b.len()
}

/// `String(v)`; `undefined` → `"undefined"`.
pub fn to_js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => {
            a.iter().map(|e| if e.is_null() { String::new() } else { to_js_string(Some(e)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `Number.prototype.toString()` (Basis 10) – eine Quelle: [`dvhub_types::js::number_to_string`] (bei genauer Mitte die gerade Ziffer wie V8).
pub fn number_to_string(x: f64) -> String {
    dvhub_types::js::number_to_string(x)
}

/// Länge in UTF-16-Einheiten (`s.length`).
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `s.slice(0, n)` in UTF-16-Einheiten. Ein dabei halbiertes Ersatzpaar fällt weg (Node behielte
/// ein einzelnes Surrogat, das Rust-Strings nicht darstellen können).
pub fn utf16_prefix(s: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        let w = c.len_utf16();
        if used + w > n {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// Schlüssel in JS-Reihenfolge: Array-Indizes aufsteigend, dann der Rest in Einfügereihenfolge.
pub fn js_key_order(m: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut idx: Vec<(u32, &String, &Value)> = Vec::new();
    let mut rest = Vec::new();
    for (k, v) in m {
        match array_index(k) {
            Some(i) => idx.push((i, k, v)),
            None => rest.push((k, v)),
        }
    }
    idx.sort_by_key(|(i, _, _)| *i);
    idx.into_iter().map(|(_, k, v)| (k, v)).chain(rest).collect()
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_value(out: &mut String, v: &Value, indent: Option<&str>, level: usize) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            if x.is_finite() { out.push_str(&number_to_string(x)) } else { out.push_str("null") }
        }
        Value::String(s) => quote(out, s),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, e) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, indent, level + 1);
                write_value(out, e, indent, level + 1);
            }
            newline(out, indent, level);
            out.push(']');
        }
        Value::Object(m) => {
            if m.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, e)) in js_key_order(m).into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, indent, level + 1);
                quote(out, k);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_value(out, e, indent, level + 1);
            }
            newline(out, indent, level);
            out.push('}');
        }
    }
}

fn newline(out: &mut String, indent: Option<&str>, level: usize) {
    if let Some(ind) = indent {
        out.push('\n');
        for _ in 0..level {
            out.push_str(ind);
        }
    }
}

/// `JSON.stringify(v)`; `undefined` → `"undefined"` (wie Template-Literale es zeigen würden).
pub fn stringify(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(v) => {
            let mut s = String::new();
            write_value(&mut s, v, None, 0);
            s
        }
    }
}

/// `JSON.stringify(v, null, 2)`.
pub fn stringify_pretty(v: &Value) -> String {
    let mut s = String::new();
    write_value(&mut s, v, Some("  "), 0);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `to_number_or_zero` ersetzt die lokalen `num_or0`-Kopien (`Number(x) || 0` ohne Null-Vereinheitlichung):
    /// Vergleich mit der alten Schreibweise `if n.is_nan() { 0.0 } else { n }` an allen Grenzwerten, auch im Vorzeichenbit.
    #[test]
    fn to_number_or_und_falsy_zero_und_js_string() {
        let werte = [
            None,
            Some(json!(null)),
            Some(json!(0)),
            Some(json!(-0.0)),
            Some(json!(0.5)),
            Some(json!(-0.5)),
            Some(json!(1e308)),
            Some(json!("")),
            Some(json!(" ")),
            Some(json!("0")),
            Some(json!("abc")),
            Some(json!(false)),
            Some(json!(true)),
            Some(json!([])),
            Some(json!({})),
        ];
        // Soll `Number(v || 0)`: nur Falsches wird 0; "abc" bleibt NaN, "0" ist wahr → 0, " " ist wahr → 0, [] wahr → 0, {} → NaN.
        let soll_falsy = [0.0, 0.0, 0.0, 0.0, 0.5, -0.5, 1e308, 0.0, 0.0, 0.0, f64::NAN, 0.0, 1.0, 0.0, f64::NAN];
        for (v, s) in werte.iter().zip(soll_falsy) {
            let g = to_number_falsy_zero(v.as_ref());
            assert!(g == s || (g.is_nan() && s.is_nan()), "{v:?}: {g} statt {s}");
            let o = to_number_or(v.as_ref(), 7.0);
            let erwartet = if matches!(v, None | Some(Value::Null)) { 7.0 } else { to_number(v.as_ref()) };
            assert!(o == erwartet || (o.is_nan() && erwartet.is_nan()), "{v:?}");
        }
        assert_eq!(js_string(&json!("a")), "a");
        assert_eq!(js_string(&json!(1.5)), "1.5");
        assert_eq!(js_string(&json!(null)), "null");
        assert_eq!(js_string(&json!([1, null, "x"])), "1,,x");
        assert_eq!(js_string(&json!({})), "[object Object]");
        assert_eq!(js_string(&json!("")), "");
    }

    #[test]
    fn to_number_or_zero_wie_alte_num_or0() {
        let alt = |v: Option<&Value>| {
            let n = to_number(v);
            if n.is_nan() { 0.0 } else { n }
        };
        let werte = [
            None,
            Some(json!(null)),
            Some(json!(0)),
            Some(json!(-0.0)),
            Some(json!(0.5)),
            Some(json!(-0.5)),
            Some(json!(1e308)),
            Some(json!("")),
            Some(json!(" ")),
            Some(json!("0")),
            Some(json!("-0")),
            Some(json!("abc")),
            Some(json!("1e400")),
            Some(json!(true)),
            Some(json!([])),
            Some(json!({})),
            Some(json!([5])),
            Some(json!([1, 2])),
        ];
        for v in &werte {
            assert_eq!(to_number_or_zero(v.as_ref()).to_bits(), alt(v.as_ref()).to_bits(), "{v:?}");
        }
        assert_eq!(to_number_or_zero(None), 0.0, "fehlend → 0");
        assert!(to_number_or_zero(Some(&json!("-0"))).is_sign_negative(), "-0 bleibt -0");
        assert_eq!(to_number_or_zero(Some(&json!(" "))), 0.0);
        assert_eq!(to_number_or_zero(Some(&json!("abc"))), 0.0);
        assert_eq!(to_number_or_zero(Some(&json!([1, 2]))), 0.0);
        assert_eq!(to_number_or_zero(Some(&json!("1e400"))), f64::INFINITY);
    }

    #[test]
    fn zahl_zu_text_wie_v8() {
        // node -e 'for (const x of [...]) console.log(String(x))'
        let cases = [
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (1.5e-7, "1.5e-7"),
            (1e-6, "0.000001"),
            (1.2e-6, "0.0000012"),
            (0.1, "0.1"),
            (-2.5, "-2.5"),
            (123456789012345680000.0, "123456789012345680000"),
            (5e-324, "5e-324"),
            (1e300, "1e+300"),
            (0.1 + 0.2, "0.30000000000000004"),
        ];
        for (x, s) in cases {
            assert_eq!(number_to_string(x), s, "{x}");
        }
    }

    #[test]
    fn text_zu_zahl_wie_js() {
        assert_eq!(string_to_number(" 2500 "), 2500.0);
        assert_eq!(string_to_number("0x10"), 16.0);
        assert_eq!(string_to_number("0b101"), 5.0);
        assert_eq!(string_to_number(".5e1"), 5.0);
        assert_eq!(string_to_number("5."), 5.0);
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
        assert!(string_to_number("inf").is_nan());
        assert!(string_to_number("1_0").is_nan());
        assert!(string_to_number("-0x10").is_nan());
        assert!(string_to_number("12,5").is_nan());
        assert_eq!(to_number(Some(&json!([7]))), 7.0);
        assert_eq!(to_number(Some(&json!([]))), 0.0);
        assert!(to_number(Some(&json!(["1", "2"]))).is_nan());
        assert_eq!(to_js_string(Some(&json!([1, null, [2, 3]]))), "1,,2,3");
    }

    #[test]
    fn schluesselreihenfolge_wie_js() {
        let v: Value = serde_json::from_str(r#"{"b":1,"10":2,"a":3,"2":4,"01":5,"-1":6}"#).expect("json");
        assert_eq!(stringify(Some(&v)), r#"{"2":4,"10":2,"b":1,"a":3,"01":5,"-1":6}"#);
    }

    #[test]
    fn zahl_oder_null_randwerte() {
        use serde_json::json;
        assert_eq!(to_number_or_zero(None), 0.0);
        for v in [json!(null), json!(""), json!(" "), json!("0"), json!("abc"), json!({}), json!([]), json!(false), json!([1, 2])] {
            assert_eq!(to_number_or_zero(Some(&v)), 0.0, "{v}");
        }
        assert_eq!(to_number_or_zero(Some(&json!("-0"))).to_bits(), (-0.0f64).to_bits(), "-0 bleibt");
        assert_eq!(to_number_or_zero(Some(&json!(0.5))), 0.5);
        assert_eq!(to_number_or_zero(Some(&json!(-0.5))), -0.5);
        assert_eq!(to_number_or_zero(Some(&json!(true))), 1.0);
        assert_eq!(to_number_or_zero(Some(&json!(1e308))), 1e308);
        assert_eq!(to_number_or_zero(Some(&json!("Infinity"))), f64::INFINITY);
    }
}
