//! Lokale Zeit in Europe/Berlin aus einem UTC-Zeitstempel (ms) – ohne Zeitzonen-Datenbank (BAUPLAN A11; früher
//! in `dvhub-control`, dort jetzt nur weitergereicht).
//!
//! Ersatz für Node `tz-fast.js` (`localDate`) für die eine Zone, die DVhub nutzt (alle Aufrufer übergeben
//! Europe/Berlin oder nichts). Regeln wie tzdb `Europe/Berlin`: ab 1980 EU-Sommerzeit, Umstellung um 01:00 UTC –
//! 1980 erster Sonntag im April bis letzter Sonntag im September, 1981–1995 letzter Sonntag im März bis letzter Sonntag
//! im September, seit 1996 letzter Sonntag im März bis letzter Sonntag im Oktober. 1950–1979 ganzjährig MEZ (+1 h).
//! **Vor 1950 nicht exakt** (tzdb kennt dort Kriegs- und Nachkriegsregeln; für DVhub ohne Belang).

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// Tage seit 1970-01-01 für ein proleptisch-gregorianisches Datum.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Datum (Jahr, Monat 1–12, Tag) zu Tagen seit 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Schaltjahr (gregorianisch).
pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// Tage im Monat.
pub fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Wochentag (0 = Sonntag) zu Tagen seit 1970-01-01 (ein Donnerstag).
fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

fn last_sunday(y: i64, m: u32) -> i64 {
    let last = days_from_civil(y, m, days_in_month(y, m));
    last - weekday(last)
}

fn first_sunday(y: i64, m: u32) -> i64 {
    let first = days_from_civil(y, m, 1);
    first + (7 - weekday(first)) % 7
}

/// Abstand Europe/Berlin zu UTC (ms) für einen UTC-Zeitpunkt; lokal = UTC + Abstand.
pub fn berlin_offset_ms(utc_ms: i64) -> i64 {
    let (y, _, _) = civil_from_days(utc_ms.div_euclid(DAY_MS));
    if y < 1980 {
        return HOUR_MS;
    }
    let start = if y == 1980 { first_sunday(y, 4) } else { last_sunday(y, 3) } * DAY_MS + HOUR_MS;
    let end = last_sunday(y, if y < 1996 { 9 } else { 10 }) * DAY_MS + HOUR_MS;
    if (start..end).contains(&utc_ms) { 2 * HOUR_MS } else { HOUR_MS }
}

/// Größter Betrag eines gültigen JS-Zeitwerts (±8,64·10¹⁵ ms).
pub const JS_TIME_MAX: f64 = 8.64e15;

/// `Date#toISOString` für einen gültigen JS-Zeitwert (ganze ms); `None` außerhalb des Bereichs (JS: RangeError).
pub fn iso_string(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > JS_TIME_MAX {
        return None;
    }
    let ms = ms.trunc() as i64;
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    let r = ms.rem_euclid(DAY_MS);
    let (h, mi, s, frac) = (r / HOUR_MS, (r / 60_000) % 60, (r / 1000) % 60, r % 1000);
    let year = if (0..=9999).contains(&y) { format!("{y:04}") } else { format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs()) };
    Some(format!("{year}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{frac:03}Z"))
}

/// Lokales Kalenderdatum `YYYY-MM-DD` in Europe/Berlin. Node `localDate(ms)` (tz-fast): nicht endlich → `None`.
pub fn local_date_berlin(utc_ms: f64) -> Option<String> {
    if !utc_ms.is_finite() {
        return None;
    }
    // tz-fast: Abstand je UTC-Stunde, bestimmt am Stundenbeginn – Umstellungen liegen auf vollen UTC-Stunden.
    let bucket = (utc_ms / HOUR_MS as f64).floor();
    if bucket.abs() > (JS_TIME_MAX / HOUR_MS as f64) + 1.0 {
        return None;
    }
    let off = berlin_offset_ms(bucket as i64 * HOUR_MS);
    iso_string(utc_ms + off as f64).map(|s| s.chars().take(10).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i64, m: u32, d: u32, h: i64, mi: i64) -> i64 {
        days_from_civil(y, m, d) * DAY_MS + h * HOUR_MS + mi * 60_000
    }

    #[test]
    fn umstellungen() {
        // 2026: 29.03. 01:00 UTC → MESZ, 25.10. 01:00 UTC → MEZ
        assert_eq!(berlin_offset_ms(utc(2026, 3, 29, 0, 59)), HOUR_MS);
        assert_eq!(berlin_offset_ms(utc(2026, 3, 29, 1, 0)), 2 * HOUR_MS);
        assert_eq!(berlin_offset_ms(utc(2026, 10, 25, 0, 59)), 2 * HOUR_MS);
        assert_eq!(berlin_offset_ms(utc(2026, 10, 25, 1, 0)), HOUR_MS);
        // 1995 endete die Sommerzeit noch im September, 1980 begann sie am 6. April
        assert_eq!(berlin_offset_ms(utc(1995, 10, 1, 12, 0)), HOUR_MS);
        assert_eq!(berlin_offset_ms(utc(1980, 4, 6, 1, 0)), 2 * HOUR_MS);
        assert_eq!(berlin_offset_ms(utc(1980, 3, 30, 12, 0)), HOUR_MS);
        assert_eq!(berlin_offset_ms(utc(1979, 7, 1, 12, 0)), HOUR_MS);
    }

    #[test]
    fn lokales_datum() {
        // Node test/battery-stages.test.js localDateOf: 23:30 UTC am 14.03. ist in Berlin schon der 15.03.
        assert_eq!(local_date_berlin(utc(2026, 3, 14, 23, 30) as f64).as_deref(), Some("2026-03-15"));
        assert_eq!(local_date_berlin(utc(2026, 7, 31, 22, 0) as f64).as_deref(), Some("2026-08-01"), "Sommer +2 h");
        assert_eq!(local_date_berlin(utc(2026, 7, 31, 21, 59) as f64).as_deref(), Some("2026-07-31"));
        assert_eq!(local_date_berlin(0.0).as_deref(), Some("1970-01-01"));
        assert_eq!(local_date_berlin(f64::NAN), None);
        assert_eq!(iso_string(-1.0).as_deref(), Some("1969-12-31T23:59:59.999Z"));
    }
}
