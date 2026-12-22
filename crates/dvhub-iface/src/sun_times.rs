//! Sonnenauf- und -untergang für die Planung der kleinen Börsenautomatik.
//!
//! * [`compute_sunrise_sunset`]: Node `sun-times-compute.js` `computeSunriseSunset` (NOAA, ohne Abhängigkeiten).
//! * [`SunTimesCache`]: Node `server.js` `getSunTimesCacheForPlanning` + `sun-times-cache.js` `readSunTimesForDate`.
//!   Node legt je Standort und UTC-Jahr eine Jahrestabelle an (Datei `sun-times-cache.json`); hier wird der Tag bei
//!   Bedarf gerechnet – dieselben Werte, dieselbe Jahresgrenze (nur Tage des UTC-Jahrs von `now`). Abweichung P18-3.
//!
//! Eigene Kopie, weil `dvhub-forecast` (Sonnenzeiten für Tag/Nacht) eine Fach-Crate ist und `dvhub-iface` nicht
//! von ihr abhängen darf.

use dvhub_types::js::math_round;
use dvhub_types::tz::{days_from_civil, days_in_month, iso_string};
use serde_json::Value;
use std::f64::consts::PI;

const DEG_TO_RAD: f64 = PI / 180.0;
const RAD_TO_DEG: f64 = 180.0 / PI;
const DAY_MS: i64 = 86_400_000;

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// Ergebnis eines Tages: ISO-UTC-Texte oder `None` (Polarnacht/-tag), `polar` = `night`/`day`.
#[derive(Debug, Clone, PartialEq)]
pub struct SunDay {
    pub sunrise: Option<String>,
    pub sunset: Option<String>,
    pub polar: Option<&'static str>,
}

/// Node `computeSunriseSunset({year, month, day, latitude, longitude})`.
pub fn compute_sunrise_sunset(year: i64, month: u32, day: u32, latitude: f64, longitude: f64) -> SunDay {
    let start = days_from_civil(year, 1, 1);
    let target = days_from_civil(year, month, day);
    let n = (target - start) as f64 + 1.0;
    let days_in_year = if is_leap_year(year) { 366.0 } else { 365.0 };
    let gamma = (2.0 * PI / days_in_year) * (n - 1.0 + 0.5);
    let eqtime = 229.18
        * (0.000075 + 0.001868 * gamma.cos() - 0.032077 * gamma.sin() - 0.014615 * (2.0 * gamma).cos() - 0.040849 * (2.0 * gamma).sin());
    let decl = 0.006918 - 0.399912 * gamma.cos() + 0.070257 * gamma.sin() - 0.006758 * (2.0 * gamma).cos() + 0.000907 * (2.0 * gamma).sin()
        - 0.002697 * (3.0 * gamma).cos()
        + 0.00148 * (3.0 * gamma).sin();
    let lat = latitude * DEG_TO_RAD;
    let zenith = 90.833 * DEG_TO_RAD;
    let cos_ha = (zenith.cos() - lat.sin() * decl.sin()) / (lat.cos() * decl.cos());
    if cos_ha > 1.0 {
        return SunDay { sunrise: None, sunset: None, polar: Some("night") };
    }
    if cos_ha < -1.0 {
        return SunDay { sunrise: None, sunset: None, polar: Some("day") };
    }
    let ha = cos_ha.acos() * RAD_TO_DEG;
    let noon = 720.0 - 4.0 * longitude - eqtime;
    let rise = noon - 4.0 * ha;
    let set = noon + 4.0 * ha;
    let base = (target * DAY_MS) as f64;
    SunDay { sunrise: iso_string(base + math_round(rise * 60_000.0)), sunset: iso_string(base + math_round(set * 60_000.0)), polar: None }
}

/// Planungs-Tabelle eines Standorts für ein UTC-Jahr (Node `getSunTimesCacheForPlanning`).
#[derive(Debug, Clone, PartialEq)]
pub struct SunTimesCache {
    pub latitude: f64,
    pub longitude: f64,
    pub year: i64,
}

impl SunTimesCache {
    /// Aus der Konfig: `schedule.smallMarketAutomation.location`; fehlt/ungültig → `None`; 0/0 → Deutschland.
    pub fn for_planning(cfg: &Value, now_ms: f64) -> Option<Self> {
        let loc = cfg.get("schedule").and_then(|s| s.get("smallMarketAutomation")).and_then(|s| s.get("location"));
        let loc = loc.filter(|l| dvhub_config::js::truthy(Some(l)));
        let lat = dvhub_config::js::to_number(loc.and_then(|l| l.get("latitude")));
        let lon = dvhub_config::js::to_number(loc.and_then(|l| l.get("longitude")));
        if !lat.is_finite() || !lon.is_finite() {
            return None;
        }
        let (lat, lon) = if lat == 0.0 && lon == 0.0 { (51.1657, 10.4515) } else { (lat, lon) };
        if !now_ms.is_finite() {
            return None;
        }
        let (year, _, _) = dvhub_types::tz::civil_from_days((now_ms.floor() as i64).div_euclid(DAY_MS));
        Some(Self { latitude: lat, longitude: lon, year })
    }

    /// Node `readSunTimesForDate({cache, dateKey})`: Eintrag `{sunriseTs, sunsetTs}` oder `None` (Tag nicht im Jahr).
    pub fn read(&self, date_key: &str) -> Option<SunDay> {
        let b = date_key.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let y: i64 = date_key.get(0..4)?.parse().ok()?;
        let m: u32 = date_key.get(5..7)?.parse().ok()?;
        let d: u32 = date_key.get(8..10)?.parse().ok()?;
        if y != self.year || !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
            return None;
        }
        Some(compute_sunrise_sunset(y, m, d, self.latitude, self.longitude))
    }
}
