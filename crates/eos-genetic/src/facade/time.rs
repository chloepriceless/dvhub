//! Zeitstempel wie in der Node-Fassade: `Date.parse` beim Lesen, `toISOString()` ohne
//! `.000` beim Schreiben (`2026-11-10T12:15:00Z`).

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

/// ISO-8601 → Unix-Millisekunden. Mit Versatz oder `Z` exakt; ohne Versatz als UTC gelesen
/// (`Date.parse` nähme dort die Ortszeit – DVhub schickt immer `Z`).
pub fn parse_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    // `2026-11-10 12:15:00+01:00` (Leerzeichen statt T, wie pandas/pendulum es schreiben)
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f%:z") {
        return Some(dt.timestamp_millis());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&n).timestamp_millis());
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0).map(|n| Utc.from_utc_datetime(&n).timestamp_millis());
    }
    None
}

/// Unix-Millisekunden → `2026-11-10T12:15:00Z` (mit `.123Z`, wenn Millisekunden da sind).
pub fn iso_z(ms: i64) -> String {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(dt) => {
            let fmt = if ms.rem_euclid(1000) == 0 { SecondsFormat::Secs } else { SecondsFormat::Millis };
            dt.to_rfc3339_opts(fmt, true)
        }
        None => String::from("1970-01-01T00:00:00Z"),
    }
}

/// Jetzt (Systemuhr) in Unix-Millisekunden.
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// `--now`: ISO-Zeitstempel oder Unix-Millisekunden.
pub fn parse_now_arg(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        && let Ok(ms) = t.parse::<i64>()
    {
        return Some(ms);
    }
    parse_ms(t)
}

/// Dauer im EOS-Format (`"15 minutes"`, `"1 hour"`, `"900 seconds"`) → ms; Vorgabe 15 min.
pub fn parse_interval_ms(s: &str) -> i64 {
    // Wie `/^(\d+)\s*(second|minute|hour)s?$/i` in eos-remote.js.
    let t = s.trim().to_ascii_lowercase();
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    let Ok(n) = t[..digits].parse::<i64>() else { return 15 * 60_000 };
    let unit = t[digits..].trim_start();
    let unit = unit.strip_suffix('s').unwrap_or(unit);
    match unit {
        "second" => n * 1000,
        "minute" => n * 60_000,
        "hour" => n * 3_600_000,
        _ => 15 * 60_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hin_und_zurueck() {
        let ms = parse_ms("2026-11-10T12:15:00Z").unwrap_or_default();
        assert_eq!(iso_z(ms), "2026-11-10T12:15:00Z");
        assert_eq!(parse_ms("2026-11-10T13:15:00+01:00"), Some(ms));
        assert_eq!(parse_ms("2026-11-10T12:15:00.000Z"), Some(ms));
        assert_eq!(iso_z(ms + 5), "2026-11-10T12:15:00.005Z");
        assert_eq!(parse_ms("kaputt"), None);
        assert_eq!(parse_now_arg("1700000000000"), Some(1_700_000_000_000));
        assert_eq!(parse_interval_ms("1 hour"), 3_600_000);
        assert_eq!(parse_interval_ms("15 Minutes"), 900_000);
        assert_eq!(parse_interval_ms("?"), 900_000);
    }
}
