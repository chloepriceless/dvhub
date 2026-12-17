//! JS-Datum (`Date.UTC`, `Date.parse`, `toISOString`) – gemeinsam für `dvhub-prices` und `dvhub-optimizer` (vorher Kopien in
//! `dvhub-prices/src/js.rs` und `dvhub-optimizer/src/jsdate.rs`, Besitz `dvhub-prices`).

use crate::tz::{days_from_civil, iso_string};

/// `Date.UTC(y, m0, d, h, mi, s, ms)` mit JS-Überlauf (Monat 12 = Januar des Folgejahres, Tag 0 = Vortag …).
pub fn date_utc(y: i64, m0: i64, d: i64, h: i64, mi: i64, s: i64, ms: i64) -> i64 {
    let y2 = y + m0.div_euclid(12);
    let m = (m0.rem_euclid(12) + 1) as u32;
    let days = days_from_civil(y2, m, 1) + d - 1;
    days * 86_400_000 + h * 3_600_000 + mi * 60_000 + s * 1000 + ms
}

/// `new Date(ms).toISOString()` (ganze ms); außerhalb des gültigen Bereichs leer.
pub fn iso(ms: i64) -> String {
    iso_string(ms as f64).unwrap_or_default()
}

/// `new Date(ms).toISOString()` für eine Zahl (auch Bruchteile); NaN, ±∞ und alles außerhalb des gültigen Bereichs → leer.
pub fn iso_f64(ms: f64) -> String {
    iso_string(ms).unwrap_or_default()
}

/// `new Date(ms).toISOString()` als JSON-Wert; NaN, ±∞ und alles außerhalb des gültigen Bereichs → `null` (nicht leer wie
/// bei [`iso_f64`]).
pub fn iso_or_null(ms: f64) -> serde_json::Value {
    iso_string(ms).map_or(serde_json::Value::Null, serde_json::Value::String)
}

/// `Date.parse(s)` für die Formen, die in DVhub vorkommen: ISO-Datum (`YYYY-MM-DD` = UTC), ISO-Zeit mit `Z` oder
/// Versatz (`+01:00`, `+0100`), ISO-Zeit ohne Versatz (= Ortszeit; DVhub läuft in Europe/Berlin, siehe
/// `docs/abweichungen/P14.md`). Alles andere `None` (JS: NaN).
pub fn date_parse(s: &str) -> Option<i64> {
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
    if day > i64::from(crate::tz::days_in_month(year, month as u32)) {
        return None;
    }
    if i == b.len() {
        return Some(date_utc(year, month - 1, day, 0, 0, 0, 0));
    }
    if b[i] != b'T' && b[i] != b't' {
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
        return Some(crate::zones::local_to_utc_first(local));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_or_null_randwerte() {
        use serde_json::Value;
        assert_eq!(iso_or_null(0.0), Value::String("1970-01-01T00:00:00.000Z".into()));
        assert_eq!(iso_or_null(-0.0), Value::String("1970-01-01T00:00:00.000Z".into()));
        assert_eq!(iso_or_null(0.5), iso_or_null(0.0), "Bruchteile werden abgeschnitten wie bei Date");
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300, 8.64e15 + 1.0] {
            assert_eq!(iso_or_null(bad), Value::Null, "{bad}");
        }
    }

    /// Grenzwerte der gemeinsamen `toISOString`-Helfer (ganze und Zahl-Form müssen für ganze ms gleich sein).
    #[test]
    fn iso_randwerte() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(-1), "1969-12-31T23:59:59.999Z");
        assert_eq!(iso(1_796_724_000_000), "2026-12-08T10:00:00.000Z");
        assert_eq!(iso(8_640_000_000_000_000), "+275760-09-13T00:00:00.000Z");
        assert_eq!(iso(8_640_000_000_000_001), "");
        assert_eq!(iso(i64::MAX), "");
        assert_eq!(iso_f64(f64::NAN), "");
        assert_eq!(iso_f64(f64::INFINITY), "");
        assert_eq!(iso_f64(-0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_f64(0.5), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_f64(-0.5), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_f64(1.9), iso(1));
        for ms in [0_i64, 1, -1, 1_796_724_000_123, -62_135_596_800_000] {
            assert_eq!(iso_f64(ms as f64), iso(ms), "{ms}");
        }
    }
}
