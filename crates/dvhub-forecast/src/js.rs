//! JavaScript-Semantik, die die Node-Vorlagen dieses Pakets prägt: `Number(x)`, Wahrheitswerte, `Date.parse`,
//! `toISOString`, Rundungen (`roundCtKwh`, `Math.round((v + EPSILON) · 10^d) / 10^d`) und JSON-Zahlen in Node-Form.
//!
//! Die Node-Module rechnen auf losen JSON-Objekten aus der `config.json` (z. B. `userEnergyPricing`). Damit die
//! Golden-Vektoren 1:1 passen, rechnen die Rust-Funktionen ebenfalls auf [`Value`] und wandeln wie JS.

use serde_json::Value;

// Zahlen, Wahrheitswerte, Rundungen, Kodierung: eine Quelle in `dvhub_types::jsvalue`. `ts_of` ist
// unten eigen, weil es das überlaufende `date_parse_tag_ueberlauf` dieses Pakets benutzt.
pub use dvhub_types::jsdate::{date_utc, iso};
pub use dvhub_types::jsvalue::*;

/// `Date.parse(s)` wie V8 für die Formen, die in DVhub vorkommen (nicht gleich `dvhub_types::jsdate::date_parse`: hier
/// rollt `2026-02-30` auf den 2. März über und ein Leerzeichen trennt Datum und Zeit): ISO-Datum (`YYYY-MM-DD` = UTC), ISO-Zeit mit `Z` oder
/// Versatz (`+01:00`, `+0100`), ISO-Zeit ohne Versatz (= Ortszeit; DVhub läuft in Europe/Berlin, siehe
/// `docs/abweichungen/P14.md`). Alles andere `None` (JS: NaN).
pub fn date_parse_tag_ueberlauf(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(r)?;
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    // Jahr: 4 Ziffern oder ±6 Ziffern
    let (year, mut i) = if b.first().is_some_and(|c| *c == b'+' || *c == b'-') {
        let y = digits(1..7)?;
        (if b[0] == b'-' { -y } else { y }, 7)
    } else {
        (digits(0..4)?, 4)
    };
    let mut month = 1;
    let mut day = 1;
    if b.get(i) == Some(&b'-') {
        month = digits(i + 1..i + 3)?;
        i += 3;
        if b.get(i) == Some(&b'-') {
            day = digits(i + 1..i + 3)?;
            i += 3;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // V8 nimmt in ISO-Texten Tag 1…31 für jeden Monat und rollt über (`2026-02-30` → 2. März).
    if i == b.len() {
        return Some(date_utc(year, month - 1, day, 0, 0, 0, 0));
    }
    if b[i] != b'T' && b[i] != b't' && b[i] != b' ' {
        return None;
    }
    i += 1;
    let h = digits(i..i + 2)?;
    if b.get(i + 2) != Some(&b':') {
        return None;
    }
    let mi = digits(i + 3..i + 5)?;
    i += 5;
    let mut sec = 0;
    let mut ms = 0;
    if b.get(i) == Some(&b':') {
        sec = digits(i + 1..i + 3)?;
        i += 3;
        if b.get(i) == Some(&b'.') || b.get(i) == Some(&b',') {
            let start = i + 1;
            let mut end = start;
            while end < b.len() && b[end].is_ascii_digit() {
                end += 1;
            }
            if end == start {
                return None;
            }
            let frac = &s[start..end];
            let mut f3 = String::from(&frac[..frac.len().min(3)]);
            while f3.len() < 3 {
                f3.push('0');
            }
            ms = f3.parse().ok()?;
            i = end;
        }
    }
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi != 0 || sec != 0 || ms != 0)) {
        return None;
    }
    let local = date_utc(year, month - 1, day, h, mi, sec, ms);
    if i == b.len() {
        // Ohne Versatz: Ortszeit (Europe/Berlin)
        return Some(crate::tz::local_to_utc_first(local));
    }
    match b[i] {
        b'Z' | b'z' if i + 1 == b.len() => Some(local),
        b'+' | b'-' => {
            let sign = if b[i] == b'+' { 1 } else { -1 };
            let rest = &s[i + 1..];
            let (oh, om) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
                (digits(i + 1..i + 3)?, digits(i + 4..i + 6)?)
            } else if rest.len() == 4 {
                (digits(i + 1..i + 3)?, digits(i + 3..i + 5)?)
            } else {
                return None;
            };
            if oh > 23 || om > 59 {
                return None;
            }
            Some(local - sign * (oh * 3_600_000 + om * 60_000))
        }
        _ => None,
    }
}

/// `new Date(v).getTime()` für JSON-Werte (Zahl = ms, Zeichenkette = `Date.parse`); ungültig → `None`.
pub fn ts_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => {
            let x = n.as_f64()?;
            (x.is_finite() && x.abs() <= 8.64e15).then_some(x.trunc() as i64)
        }
        Value::String(s) => date_parse_tag_ueberlauf(s),
        // new Date(null) = 0, new Date(true) = 1
        Value::Null => Some(0),
        Value::Bool(b) => Some(i64::from(*b)),
        // {"$date": "…"} aus den Golden-Vektoren
        Value::Object(m) => m.get("$date").and_then(Value::as_str).and_then(date_parse_tag_ueberlauf),
        Value::Array(_) => None,
    }
}

/// `JSON.stringify` mit Schlüsseln in Einfügereihenfolge (serde_json mit `preserve_order`) und Zahlen wie V8
/// (`dvhub_core::http::json_text`: `101` statt `101.0`, `1e+21`, `123456789012345680000`).
pub fn stringify(v: &Value) -> String {
    dvhub_core::http::json_text(v)
}

/// `parseFloat(s)`: längster Zahl-Anfang nach führendem Leerraum (`Infinity` erlaubt), sonst NaN.
pub fn parse_float(s: &str) -> f64 {
    let t = s.trim_start();
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    if t[i..].starts_with("Infinity") {
        return if b.first() == Some(&b'-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut seen = i > digits_start;
    if i < b.len() && b[i] == b'.' {
        let j = i + 1;
        let mut k = j;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > j || seen {
            seen = seen || k > j;
            i = k;
        }
    }
    if !seen {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut k = i + 1;
        if k < b.len() && (b[k] == b'+' || b[k] == b'-') {
            k += 1;
        }
        let ds = k;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > ds {
            i = k;
        }
    }
    t[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// `JSON.parse(text)` mit den Fehlertexten von V8 für die häufigen Fälle (leer, falsches Zeichen, Rest nach dem
/// Dokument). Andere Fehlerarten (z. B. „Expected ',' or '}' …“) haben einen ähnlichen, nicht wortgleichen Text.
pub fn json_parse(text: &str) -> Result<Value, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(v) => Ok(v),
        Err(e) => Err(v8_json_error(text, &e)),
    }
}

fn v8_json_error(text: &str, e: &serde_json::Error) -> String {
    let chars: Vec<char> = text.chars().collect();
    if text.trim().is_empty() || e.is_eof() {
        return "Unexpected end of JSON input".into();
    }
    // Stelle des Fehlers (serde: Zeile/Spalte 1-basiert, Spalte zeigt auf das Zeichen).
    let mut pos = 0usize;
    let (mut line, mut col) = (1usize, 1usize);
    for (i, c) in chars.iter().enumerate() {
        if line == e.line() && col == e.column() {
            pos = i;
            break;
        }
        pos = i;
        if *c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    let (ln, cl) = {
        let before: String = chars[..pos].iter().collect();
        let l = before.matches('\n').count() + 1;
        let c = pos - before.rfind('\n').map_or(0, |i| before[..i].chars().count() + 1) + 1;
        (l, c)
    };
    if e.to_string().starts_with("trailing characters") {
        return format!("Unexpected non-whitespace character after JSON at position {pos} (line {ln} column {cl})");
    }
    let tok = chars.get(pos).copied().unwrap_or(' ');
    let n = chars.len();
    let s = |a: usize, b: usize| chars[a..b.min(n)].iter().collect::<String>();
    let ctx = if n < 21 {
        format!("\"{}\"", s(0, n))
    } else if pos < 10 {
        format!("\"{}\"...", s(0, pos + 10))
    } else if pos >= n - 10 {
        format!("...\"{}\"", s(pos - 10, n))
    } else {
        format!("...\"{}\"...", s(pos - 10, pos + 10))
    };
    format!("Unexpected token '{tok}', {ctx} is not valid JSON")
}

/// `String.prototype.trim()` (Leerraum und Zeilenenden laut ECMAScript, auch U+FEFF).
pub fn trim(s: &str) -> String {
    let ws = |c: char| c.is_whitespace() || c == '\u{feff}';
    s.trim_matches(ws).to_string()
}

/// `Object.entries(v)`: Feld → Indizes als Text; Objekt → erst ganzzahlige Schlüssel (< 2³²−1) aufsteigend, dann
/// die übrigen in Einfügereihenfolge.
pub fn object_entries(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Array(a) => a.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
        Value::Object(m) => {
            let idx = |k: &str| -> Option<u32> {
                let n: u32 = k.parse().ok()?;
                (n.to_string() == k && n != u32::MAX).then_some(n)
            };
            let mut ints: Vec<(u32, String, Value)> = m.iter().filter_map(|(k, x)| idx(k).map(|n| (n, k.clone(), x.clone()))).collect();
            ints.sort_by_key(|e| e.0);
            let mut out: Vec<(String, Value)> = ints.into_iter().map(|(_, k, x)| (k, x)).collect();
            out.extend(m.iter().filter(|(k, _)| idx(k).is_none()).map(|(k, x)| (k.clone(), x.clone())));
            out
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_parse_err(t: &str) -> String {
        json_parse(t).expect_err("soll Fehler sein")
    }
    use serde_json::json;

    /// `JSON.stringify` mit Zahlen wie V8 (Körper an pvnode, `meta_json` der VRM-Prognose); Erwartung aus Node 22.
    #[test]
    fn stringify_zahlen_wie_v8() {
        let v = json!({ "a": 1e21, "b": 123_456_789_012_345_680_000.0_f64, "c": 1.5e-7, "d": 101.0, "e": [0.1, -0.0], "f": "ä" });
        assert_eq!(stringify(&v), r#"{"a":1e+21,"b":123456789012345680000,"c":1.5e-7,"d":101,"e":[0.1,0],"f":"ä"}"#);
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
    fn datum_lesen() {
        assert_eq!(date_parse_tag_ueberlauf("2026-11-01T00:00:00+01:00"), Some(date_utc(2026, 9, 31, 23, 0, 0, 0)));
        assert_eq!(date_parse_tag_ueberlauf("2026-10-31T23:00:00Z"), Some(date_utc(2026, 9, 31, 23, 0, 0, 0)));
        assert_eq!(date_parse_tag_ueberlauf("2026-10-31T23:00:00.123Z"), Some(date_utc(2026, 9, 31, 23, 0, 0, 123)));
        assert_eq!(date_parse_tag_ueberlauf("2026-11-01"), Some(date_utc(2026, 10, 1, 0, 0, 0, 0)));
        assert_eq!(date_parse_tag_ueberlauf("2026-11-01T00:00:00+0100"), Some(date_utc(2026, 9, 31, 23, 0, 0, 0)));
        // Node 22: new Date("2026-02-30") = 1772409600000 (2. März), "2026-02-32" = NaN
        assert_eq!(date_parse_tag_ueberlauf("2026-02-30"), Some(1_772_409_600_000));
        assert_eq!(date_parse_tag_ueberlauf("2026-02-31T10:00:00Z"), Some(1_772_532_000_000));
        assert_eq!(date_parse_tag_ueberlauf("2026-02-32"), None);
        assert_eq!(parse_float("  12.5kW"), 12.5);
        assert_eq!(parse_float("-.5"), -0.5);
        assert_eq!(parse_float("1e3x"), 1000.0);
        assert_eq!(parse_float("1e"), 1.0);
        assert_eq!(parse_float("5."), 5.0);
        assert!(parse_float(".").is_nan());
        assert!(parse_float("abc").is_nan());
        assert_eq!(parse_float("-Infinityx"), f64::NEG_INFINITY);
        // Leerzeichen statt T (Forecast.Solar), Node 22 mit TZ=Europe/Berlin
        assert_eq!(date_parse_tag_ueberlauf("2026-06-01 05:30"), Some(1_780_284_600_000));
        assert_eq!(date_parse_tag_ueberlauf("2026-06-01 05:30:00Z"), Some(1_780_291_800_000));
        assert_eq!(date_parse_tag_ueberlauf("2026-06-01 05:30:00+02:00"), Some(1_780_284_600_000));
        assert_eq!(date_parse_tag_ueberlauf("kaputt"), None);
        // V8-Texte (Node 22 per Hand)
        assert_eq!(json_parse_err(""), "Unexpected end of JSON input");
        assert_eq!(json_parse_err("<html>"), "Unexpected token '<', \"<html>\" is not valid JSON");
        assert_eq!(
            json_parse_err("<!DOCTYPE html><html><body>Error 502</body></html>"),
            "Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON"
        );
        assert_eq!(json_parse_err("  <cccccccccccccccccccccccccccccc"), "Unexpected token '<', \"  <ccccccccc\"... is not valid JSON");
        assert_eq!(json_parse_err("nope"), "Unexpected token 'o', \"nope\" is not valid JSON");
        assert_eq!(json_parse_err("{\"a\":1}x"), "Unexpected non-whitespace character after JSON at position 7 (line 1 column 8)");
        assert_eq!(json_parse_err("[1,2,]"), "Unexpected token ']', \"[1,2,]\" is not valid JSON");
        assert_eq!(
            json_parse_err("{\"a\":1,\"b\":xyz, \"c\": 3, \"d\": 4, \"e\": 5, \"f\": 6}"),
            "Unexpected token 'x', ...\"\"a\":1,\"b\":xyz, \"c\": \"... is not valid JSON"
        );
        assert_eq!(date_parse_tag_ueberlauf(""), None);
        // ohne Versatz: Ortszeit Berlin
        assert_eq!(date_parse_tag_ueberlauf("2026-07-01T12:00:00"), Some(date_utc(2026, 6, 1, 10, 0, 0, 0)));
        assert_eq!(iso(date_utc(2026, 9, 31, 23, 0, 0, 0)), "2026-10-31T23:00:00.000Z");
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
}
