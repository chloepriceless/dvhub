//! Ortszeit europäischer Zonen (Node: `Intl.DateTimeFormat` mit `timeZone`, `tz-fast.js`) – gemeinsam für `dvhub-prices` und
//! `dvhub-optimizer` (vorher Kopien in `dvhub-prices/src/tz.rs` und `dvhub-optimizer/src/tz.rs`, Besitz `dvhub-prices`).
//!
//! Node nimmt jede gültige IANA-Zone (`schedule.timezone`, `epex.timezone`, Freitext); die Preiszonen kommen von
//! dvhub.online und sind alle europäisch. Rust rechnet deshalb alle europäischen Zonen selbst: Grundversatz aus der
//! Tabelle, Sommerzeit nach der EU-Regel (letzter Sonntag im März bis letzter Sonntag im Oktober, je 01:00 UTC) –
//! exakt für die heutigen Regeln (Mitteleuropa über `dvhub_types::tz` seit 1980; Moldau stellt laut tz-Daten wie die EU
//! um), Zonen ohne Sommerzeit fest. Zonen außerhalb Europas fallen auf Berlin zurück (Abweichung A-P14-1).

use crate::jsdate::date_utc;
use crate::tz::{berlin_offset_ms, civil_from_days, days_from_civil};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// Vorgabe-Zone aller Preis-Module.
pub const BERLIN: &str = "Europe/Berlin";

/// Regel einer Zone: Grundversatz in Stunden und Art der Sommerzeit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Sommerzeit nach EU-Regel (Umstellung 01:00 UTC).
    Eu(i64),
    /// Ohne Sommerzeit.
    Fixed(i64),
}

fn rule_of(tz: &str) -> Option<Rule> {
    Some(match tz {
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" | "Etc/Universal" | "Universal" | "Zulu" | "Etc/Zulu" | "Etc/GMT0" | "GMT0" | "Etc/GMT+0"
        | "Etc/GMT-0" | "Etc/Greenwich" | "Greenwich" | "UCT" | "Etc/UCT" | "Atlantic/Reykjavik" | "Iceland" => Rule::Fixed(0),
        "Europe/Lisbon" | "Europe/London" | "Europe/Dublin" | "Europe/Guernsey" | "Europe/Isle_of_Man" | "Europe/Jersey"
        | "Europe/Belfast" | "Atlantic/Canary" | "Atlantic/Madeira" | "Atlantic/Faroe" | "Atlantic/Faeroe" | "Portugal" | "GB"
        | "GB-Eire" | "Eire" | "WET" => Rule::Eu(0),
        "Europe/Berlin"
        | "Europe/Vienna"
        | "Europe/Paris"
        | "Europe/Amsterdam"
        | "Europe/Brussels"
        | "Europe/Luxembourg"
        | "Europe/Zurich"
        | "Europe/Rome"
        | "Europe/Madrid"
        | "Europe/Oslo"
        | "Europe/Stockholm"
        | "Europe/Copenhagen"
        | "Europe/Warsaw"
        | "Europe/Prague"
        | "Europe/Budapest"
        | "Europe/Bratislava"
        | "Europe/Ljubljana"
        | "Europe/Zagreb"
        | "Europe/Belgrade"
        | "Europe/Sarajevo"
        | "Europe/Skopje"
        | "Europe/Podgorica"
        | "Europe/Tirane"
        | "Europe/Malta"
        | "Europe/Monaco"
        | "Europe/Andorra"
        | "Europe/Vaduz"
        | "Europe/San_Marino"
        | "Europe/Vatican"
        | "Europe/Gibraltar"
        | "Europe/Busingen"
        | "Africa/Ceuta"
        | "Arctic/Longyearbyen"
        | "Atlantic/Jan_Mayen"
        | "CET"
        | "MET"
        | "Poland" => Rule::Eu(1),
        "Europe/Helsinki" | "Europe/Tallinn" | "Europe/Riga" | "Europe/Vilnius" | "Europe/Athens" | "Europe/Sofia" | "Europe/Bucharest"
        | "Europe/Kyiv" | "Europe/Kiev" | "Europe/Uzhgorod" | "Europe/Zaporozhye" | "Europe/Mariehamn" | "Asia/Nicosia"
        | "Europe/Nicosia" | "Asia/Famagusta" | "EET" | "Europe/Chisinau" | "Europe/Tiraspol" => Rule::Eu(2),
        "Europe/Kaliningrad" => Rule::Fixed(2),
        "Europe/Istanbul" | "Asia/Istanbul" | "Turkey" | "Europe/Moscow" | "W-SU" | "Europe/Minsk" | "Europe/Simferopol"
        | "Europe/Volgograd" | "Europe/Kirov" => Rule::Fixed(3),
        "Europe/Samara" | "Europe/Saratov" | "Europe/Ulyanovsk" | "Europe/Astrakhan" => Rule::Fixed(4),
        _ => return None,
    })
}

/// Bekannte (europäische) Zone? Sonst rechnen die Preis-Module mit Berlin.
pub fn is_known_zone(tz: &str) -> bool {
    rule_of(tz).is_some()
}

/// Versatz Ortszeit − UTC (ms) zum UTC-Zeitpunkt (Node `zoneOffsetMs`).
pub fn offset_ms(utc_ms: i64, tz: &str) -> i64 {
    match rule_of(tz).unwrap_or(Rule::Eu(1)) {
        Rule::Fixed(h) => h * HOUR_MS,
        Rule::Eu(1) => berlin_offset_ms(utc_ms),
        Rule::Eu(h) => h * HOUR_MS + (berlin_offset_ms(utc_ms) - HOUR_MS),
    }
}

/// `YYYY-MM-DD` der Ortszeit (Node `localDateOf`, `berlinDateString`).
pub fn local_date(utc_ms: i64, tz: &str) -> String {
    let local = utc_ms + offset_ms(utc_ms, tz);
    let (y, m, d) = civil_from_days(local.div_euclid(DAY_MS));
    format_date(y, m, d)
}

fn format_date(y: i64, m: u32, d: u32) -> String {
    if (0..=9999).contains(&y) { format!("{y:04}-{m:02}-{d:02}") } else { format!("{y:+07}-{m:02}-{d:02}") }
}

/// Minute des Tages in Ortszeit (Node `localMinuteOfDay`, `localMinutesOfDay`).
pub fn local_minute_of_day(utc_ms: i64, tz: &str) -> i64 {
    let local = utc_ms + offset_ms(utc_ms, tz);
    local.rem_euclid(DAY_MS) / 60_000
}

/// Datum `YYYY-MM-DD` zerlegen.
pub fn parse_date(date: &str) -> Option<(i64, u32, u32)> {
    let mut it = date.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((y, m, d))
}

/// `addDaysToDate` / `addDays` (Kalendertage, unabhängig von Zeitumstellungen). Ungültig → `None`.
pub fn add_days(date: &str, days: i64) -> Option<String> {
    let (y, m, d) = parse_date(date)?;
    let z = date_utc(y, i64::from(m) - 1, i64::from(d), 0, 0, 0, 0).div_euclid(DAY_MS) + days;
    let (y, m, d) = civil_from_days(z);
    Some(format_date(y, m, d))
}

/// Mitternacht eines Ortsdatums: `(ms, iso)` mit Ortsversatz, z. B. `2026-11-01T00:00:00+01:00`
/// (Node `localMidnight`: Versatz am UTC-Tagesbeginn raten, einmal nachprüfen).
pub fn local_midnight(date: &str, tz: &str) -> Option<(i64, String)> {
    let (y, m, d) = parse_date(date)?;
    let guess = date_utc(y, i64::from(m) - 1, i64::from(d), 0, 0, 0, 0);
    let mut offset = offset_ms(guess, tz);
    let mut ms = guess - offset;
    let check = offset_ms(ms, tz);
    if check != offset {
        offset = check;
        ms = guess - offset;
    }
    let off_min = offset / 60_000;
    let sign = if off_min >= 0 { '+' } else { '-' };
    let abs = off_min.abs();
    Some((ms, format!("{date}T00:00:00{sign}{:02}:{:02}", abs / 60, abs % 60)))
}

/// Mögliche UTC-Zeitpunkte einer Ortszeit (Node `localCandidates` in `luox-data.js`): leer = gibt es nicht
/// (Lücke im März), zwei = doppelt (Oktober). Aufsteigend.
pub fn local_candidates(local_as_utc: i64, tz: &str) -> Vec<i64> {
    let mut offsets = vec![offset_ms(local_as_utc - 3 * HOUR_MS, tz), offset_ms(local_as_utc + 3 * HOUR_MS, tz)];
    offsets.dedup();
    let mut out: Vec<i64> =
        offsets.into_iter().map(|off| local_as_utc - off).filter(|ms| offset_ms(*ms, tz) == local_as_utc - ms).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Ortszeit ohne Versatz (als UTC-Zahl) → UTC wie JS `new Date('YYYY-MM-DDTHH:MM')`: doppelte Zeit = die frühere,
/// Lücke = um die Lücke nach vorn geschoben.
pub fn local_to_utc_first(local_as_utc: i64) -> i64 {
    local_to_utc_first_in(local_as_utc, BERLIN)
}

/// Wie [`local_to_utc_first`] in der Zone `tz`: doppelte Ortszeit = die frühere, fehlende = um die Lücke nach vorn
/// geschoben (Versatz vor der Lücke).
pub fn local_to_utc_first_in(local_as_utc: i64, tz: &str) -> i64 {
    let c = local_candidates(local_as_utc, tz);
    match c.first() {
        Some(x) => *x,
        None => local_as_utc - offset_ms(local_as_utc - 3 * HOUR_MS, tz),
    }
}

/// Tage seit 1970 eines Datums (für Abstände in Kalendertagen).
pub fn day_number(date: &str) -> Option<i64> {
    let (y, m, d) = parse_date(date)?;
    Some(days_from_civil(y, m, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mitternacht_und_umstellung() {
        assert_eq!(local_midnight("2026-10-25", BERLIN).map(|x| x.1).as_deref(), Some("2026-10-25T00:00:00+02:00"));
        assert_eq!(local_midnight("2026-10-26", BERLIN).map(|x| x.1).as_deref(), Some("2026-10-26T00:00:00+01:00"));
        let a = local_midnight("2026-10-25", BERLIN).map(|x| x.0).unwrap_or(0);
        let b = local_midnight("2026-10-26", BERLIN).map(|x| x.0).unwrap_or(0);
        assert_eq!(b - a, 25 * HOUR_MS);
        assert_eq!(local_midnight("2026-01-01", "UTC").map(|x| x.1).as_deref(), Some("2026-01-01T00:00:00+00:00"));
    }

    /// Fehlende Ortszeit in der eigenen Zone nach vorn schieben: London 29.03.2026 01:30 (Lücke 01:00 → 02:00) ist
    /// 02:30 BST = 01:30 UTC, Berlin 02:30 (Lücke 02:00 → 03:00) ist 03:30 MESZ = 01:30 UTC (wie bisher).
    #[test]
    fn luecke_in_der_eigenen_zone() {
        let day = days_from_civil(2026, 3, 29) * 24 * HOUR_MS;
        let utc_0130 = day + 90 * 60_000;
        assert_eq!(local_to_utc_first_in(day + 90 * 60_000, "Europe/London"), utc_0130);
        assert_eq!(local_to_utc_first_in(day + 150 * 60_000, BERLIN), utc_0130);
        assert_eq!(local_to_utc_first(day + 150 * 60_000), utc_0130);
    }

    /// Soll aus Node 22 `Intl.DateTimeFormat` (am 08.12.2026 abgefragt), je Zone Winter/Sommer und die Umstellungsminute.
    #[test]
    fn europaeische_zonen_wie_intl() {
        let w = date_utc(2026, 0, 15, 12, 0, 0, 0);
        let s = date_utc(2026, 6, 15, 12, 0, 0, 0);
        for (tz, winter, sommer) in [
            ("Europe/London", 0, 1),
            ("Europe/Lisbon", 0, 1),
            ("Europe/Dublin", 0, 1),
            ("Europe/Paris", 1, 2),
            ("Europe/Helsinki", 2, 3),
            ("Europe/Athens", 2, 3),
            ("Europe/Chisinau", 2, 3),
            ("Europe/Istanbul", 3, 3),
            ("Europe/Kaliningrad", 2, 2),
            ("Atlantic/Reykjavik", 0, 0),
            ("UTC", 0, 0),
        ] {
            assert_eq!((offset_ms(w, tz) / HOUR_MS, offset_ms(s, tz) / HOUR_MS), (winter, sommer), "{tz}");
        }
        // EU und Moldau: 29.03.2026 01:00 UTC
        let um = date_utc(2026, 2, 29, 1, 0, 0, 0);
        assert_eq!((offset_ms(um - 1, "Europe/Helsinki"), offset_ms(um, "Europe/Helsinki")), (2 * HOUR_MS, 3 * HOUR_MS));
        assert_eq!((offset_ms(um - 1, "Europe/Chisinau"), offset_ms(um, "Europe/Chisinau")), (2 * HOUR_MS, 3 * HOUR_MS));
        let herbst = date_utc(2026, 9, 25, 1, 0, 0, 0);
        assert_eq!((offset_ms(herbst - 1, "Europe/London"), offset_ms(herbst, "Europe/London")), (HOUR_MS, 0));
        assert_eq!(local_date(date_utc(2026, 9, 31, 23, 30, 0, 0), "Europe/Helsinki"), "2026-11-01");
        assert_eq!(local_midnight("2026-07-01", "Europe/Lisbon").map(|x| x.1).as_deref(), Some("2026-07-01T00:00:00+01:00"));
        assert!(!is_known_zone("America/New_York"));
    }

    #[test]
    fn tage_und_minuten() {
        assert_eq!(add_days("2026-12-31", 1).as_deref(), Some("2027-01-01"));
        assert_eq!(add_days("2026-03-01", -1).as_deref(), Some("2026-02-28"));
        let ms = date_utc(2026, 9, 31, 23, 15, 0, 0);
        assert_eq!(local_date(ms, BERLIN), "2026-11-01");
        assert_eq!(local_minute_of_day(ms, BERLIN), 15);
        // Oktober: 02:30 doppelt, März: 02:30 gibt es nicht
        assert_eq!(local_candidates(date_utc(2026, 9, 25, 2, 30, 0, 0), BERLIN).len(), 2);
        assert!(local_candidates(date_utc(2026, 2, 29, 2, 30, 0, 0), BERLIN).is_empty());
    }
}
