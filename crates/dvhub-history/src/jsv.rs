//! Kleine JS-Hilfen für die Historie: `Number(x)`, `Number(x || 0)`, Rundungen aus `server-utils.js` und
//! `history-tariff.js`, lokale Zeit Europe/Berlin (`tz-fast.js`), Datumsrechnung wie `history-runtime.js`.

use dvhub_types::js::math_round;
use dvhub_types::tz;
use serde_json::{Map, Value};

/// `Number(v)` (undefined → NaN, null → 0).
pub use dvhub_config::js::to_number as number;

/// `Number(v || 0)`: falsche Werte (undefined, null, 0, '', false) → 0.
pub use dvhub_config::js::to_number_falsy_zero as num0;

/// `Number.isFinite(Number(v))` und `v != null` → Zahl.
pub fn fin(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        _ => Some(number(v)).filter(|x| x.is_finite()),
    }
}

/// `Number.isFinite(v)` ohne Umwandlung (nur echte Zahlen).
pub fn fin_strict(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// JSON-Zahl wie JS (ganze Zahlen ohne `.0`, nicht endlich → `null`).
pub use dvhub_config::js::num as jn;

/// `Option<f64>` → Zahl oder `null`.
pub fn jo(x: Option<f64>) -> Value {
    x.map_or(Value::Null, jn)
}

/// `round2` aus `server-utils.js` (Vorzeichen + EPSILON, nicht endlich → 0).
pub fn round2(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let r = sign * (math_round((value.abs() + f64::EPSILON) * 100.0) / 100.0);
    if r == 0.0 { 0.0 * sign } else { r }
}

/// `round(value, digits)` aus `history-tariff.js` (EPSILON, kein −0).
pub fn round_d(value: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    let r = math_round((value + f64::EPSILON) * f) / f;
    if r == 0.0 { 0.0 } else { r }
}

/// Wert eines Objektfelds.
pub fn get<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k)
}

/// `Boolean(v)`.
pub use dvhub_config::js::truthy;

// --- Zeit -------------------------------------------------------------------------------------------------------

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// Lokale Bestandteile (Jahr, Monat, Tag, Stunde, Minute) in Europe/Berlin (`tz-fast.localParts`).
pub fn local_parts(utc_ms: i64) -> (i64, u32, u32, u32, u32) {
    let off = tz::berlin_offset_ms(utc_ms.div_euclid(HOUR_MS) * HOUR_MS);
    let l = utc_ms + off;
    let (y, m, d) = tz::civil_from_days(l.div_euclid(DAY_MS));
    let r = l.rem_euclid(DAY_MS);
    (y, m, d, (r / HOUR_MS) as u32, ((r / 60_000) % 60) as u32)
}

/// `localDateString(ts)`.
pub fn local_date(utc_ms: i64) -> String {
    let (y, m, d, _, _) = local_parts(utc_ms);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `localMonthString(ts)`.
pub fn local_month(utc_ms: i64) -> String {
    let (y, m, _, _, _) = local_parts(utc_ms);
    format!("{y:04}-{m:02}")
}

/// `localYearString(ts)`.
pub fn local_year(utc_ms: i64) -> String {
    format!("{:04}", local_parts(utc_ms).0)
}

/// `localTimeLabel(ts)`.
pub fn local_time_label(utc_ms: i64) -> String {
    let (_, _, _, h, mi) = local_parts(utc_ms);
    format!("{h:02}:{mi:02}")
}

/// `isDateOnly(v)`: `^\d{4}-\d{2}-\d{2}$`.
pub fn is_date_only(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// `parseDateOnly(v)` → (Jahr, Monat, Tag).
pub fn parse_date_only(s: &str) -> Option<(i64, u32, u32)> {
    if !is_date_only(s) {
        return None;
    }
    Some((s[0..4].parse().ok()?, s[5..7].parse().ok()?, s[8..10].parse().ok()?))
}

/// `Date.UTC(y, m-1, d)` mit JS-Überlauf (Monat 13 → Januar, Tag 0 → Vormonat).
pub fn date_utc_ms(y: i64, m: i64, d: i64) -> i64 {
    let ym = y * 12 + (m - 1);
    let (yy, mm) = (ym.div_euclid(12), ym.rem_euclid(12) + 1);
    (tz::days_from_civil(yy, mm as u32, 1) + d - 1) * DAY_MS
}

/// `addDays(date, n)` → `YYYY-MM-DD`.
pub fn add_days(s: &str, days: i64) -> Option<String> {
    let (y, m, d) = parse_date_only(s)?;
    let ms = date_utc_ms(y, i64::from(m), i64::from(d)) + days * DAY_MS;
    let (yy, mm, dd) = tz::civil_from_days(ms.div_euclid(DAY_MS));
    Some(format!("{yy:04}-{mm:02}-{dd:02}"))
}

/// Tage im Monat (`new Date(Date.UTC(y, m, 0)).getUTCDate()`).
pub fn days_in_month(y: i64, m: u32) -> u32 {
    tz::days_in_month(y, m)
}

/// `startOfMonth(v)`.
pub fn start_of_month(s: &str) -> Option<String> {
    parse_date_only(s).map(|(y, m, _)| format!("{y:04}-{m:02}-01"))
}

/// `startOfYear(v)`.
pub fn start_of_year(s: &str) -> Option<String> {
    parse_date_only(s).map(|(y, _, _)| format!("{y:04}-01-01"))
}

/// `startOfWeek(v)` (Montag).
pub fn start_of_week(s: &str) -> Option<String> {
    let (y, m, d) = parse_date_only(s)?;
    let days = date_utc_ms(y, i64::from(m), i64::from(d)).div_euclid(DAY_MS);
    // 1970-01-01 war ein Donnerstag (getUTCDay 4).
    let dow = (days + 4).rem_euclid(7);
    let day = if dow == 0 { 7 } else { dow };
    add_days(s, 1 - day)
}

/// `localDateTimeToUtcIso(date, hour, minute)` → UTC-Millisekunden.
pub fn local_date_time_to_utc_ms(s: &str, hour: i64, minute: i64) -> Option<i64> {
    let (y, m, d) = parse_date_only(s)?;
    let desired = date_utc_ms(y, i64::from(m), i64::from(d)) + hour * HOUR_MS + minute * 60_000;
    let mut guess = desired;
    for _ in 0..5 {
        let (ly, lm, ld, lh, lmi) = local_parts(guess);
        let current = date_utc_ms(ly, i64::from(lm), i64::from(ld)) + i64::from(lh) * HOUR_MS + i64::from(lmi) * 60_000;
        let diff_min = math_round((desired - current) as f64 / 60_000.0) as i64;
        if diff_min == 0 {
            return Some(guess);
        }
        guess += diff_min * 60_000;
    }
    Some(guess)
}

/// `localDateTimeToUtcIso(date, 0, 0)` als ISO-Text.
pub fn local_midnight_iso(s: &str) -> Option<String> {
    local_date_time_to_utc_ms(s, 0, 0).map(iso)
}

/// `new Date(ms).toISOString()`.
pub use dvhub_types::jsdate::iso;

/// `Date.parse(text)` für ISO-Zeiten aus der Datenbank.
pub fn parse_ms(s: &str) -> Option<i64> {
    crate::pg::parse_iso_ms(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rundungen_wie_js() {
        assert_eq!(round2(1.005), 1.01);
        assert_eq!(round2(-1.005), -1.01);
        assert_eq!(round2(f64::NAN), 0.0);
        assert_eq!(round_d(-0.001, 2), 0.0);
        assert!(round_d(-0.001, 2).is_sign_positive());
        assert_eq!(round_d(2.345, 2), 2.35);
    }

    #[test]
    fn daten_wie_js() {
        assert_eq!(start_of_week("2026-11-18").as_deref(), Some("2026-11-16"));
        assert_eq!(start_of_week("2026-11-22").as_deref(), Some("2026-11-16"));
        assert_eq!(add_days("2026-12-31", 1).as_deref(), Some("2027-01-01"));
        assert_eq!(add_days("2026-03-01", -1).as_deref(), Some("2026-02-28"));
        assert_eq!(local_midnight_iso("2026-10-25").as_deref(), Some("2026-10-24T22:00:00.000Z"));
        assert_eq!(local_midnight_iso("2026-10-26").as_deref(), Some("2026-10-25T23:00:00.000Z"));
        assert_eq!(local_midnight_iso("2026-03-29").as_deref(), Some("2026-03-28T23:00:00.000Z"));
        assert_eq!(local_date(1_792_879_200_000), "2026-10-25");
        assert!(!is_date_only("11.11.2026"));
        assert_eq!(days_in_month(2024, 2), 29);
    }
}
