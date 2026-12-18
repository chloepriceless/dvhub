//! Ortszeit für die Preis-Module (Node: `Intl.DateTimeFormat` mit `timeZone`, `tz-fast.js`).
//!
//! Die Zonen-Rechnung (alle europäischen Zonen, EU-Sommerzeit) liegt in einer Quelle: [`dvhub_types::zones`]. Hier
//! kommt nur die Ortszeit des Prozesses (`TZ`, `schedule.timezone`) dazu, die Node mit `Date#setHours`/`setDate`
//! rechnet.

pub use dvhub_types::zones::*;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

// ── Ortszeit des Prozesses (Node rechnet mit `Date#setHours`/`setDate` in der Zone des Prozesses) ─────────────────

/// Zone des Prozesses wie Node: `TZ`, wenn bekannt; sonst Berlin (Annahme: Boxen laufen in Europe/Berlin).
pub fn process_tz() -> String {
    // Node stellt `process.env.TZ` auf `schedule.timezone`; Rust merkt sich diese Zone beim Laden der Konfiguration.
    let applied = dvhub_config::system_timezone::process_time_zone().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    applied
        .filter(|z| is_known_zone(z))
        .or_else(|| std::env::var("TZ").ok().filter(|z| is_known_zone(z)))
        .unwrap_or_else(|| BERLIN.to_string())
}

/// Ortszeit ohne Versatz (als UTC-Zahl) → UTC wie V8 (doppelt = früher, Lücke = nach vorn geschoben).
pub fn local_wall_to_utc(local_as_utc: i64, tz: &str) -> i64 {
    let c = local_candidates(local_as_utc, tz);
    match c.first() {
        Some(x) => *x,
        None => local_as_utc - offset_ms(local_as_utc - 3 * HOUR_MS, tz),
    }
}

/// `d.setHours(h, mi, s, ms)` in Ortszeit.
pub fn set_local_hms(utc_ms: i64, tz: &str, h: i64, mi: i64, s: i64, ms: i64) -> i64 {
    let local = utc_ms + offset_ms(utc_ms, tz);
    let wall = local.div_euclid(DAY_MS) * DAY_MS + h * HOUR_MS + mi * 60_000 + s * 1000 + ms;
    local_wall_to_utc(wall, tz)
}

/// `d.setDate(d.getDate() + n)` in Ortszeit (Uhrzeit bleibt).
pub fn add_local_days(utc_ms: i64, tz: &str, n: i64) -> i64 {
    let local = utc_ms + offset_ms(utc_ms, tz);
    local_wall_to_utc(local + n * DAY_MS, tz)
}
