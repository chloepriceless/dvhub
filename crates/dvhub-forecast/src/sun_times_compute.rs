//! Sonnenauf- und -untergang (Node `sun-times-compute.js`, NOAA-Näherung, Zenit 90,833°).

use crate::js;
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

const DEG_TO_RAD: f64 = std::f64::consts::PI / 180.0;
const RAD_TO_DEG: f64 = 180.0 / std::f64::consts::PI;
const DAY_MS: i64 = 86_400_000;

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// Ergebnis von `computeSunriseSunset`: ISO-Zeiten oder Polartag/-nacht.
#[derive(Debug, Clone, PartialEq)]
pub struct SunTimes {
    pub sunrise_ts: Option<String>,
    pub sunset_ts: Option<String>,
    pub polar: Option<&'static str>,
}

impl SunTimes {
    pub fn to_json(&self) -> Value {
        json!({ "sunriseTs": self.sunrise_ts, "sunsetTs": self.sunset_ts, "polar": self.polar })
    }
}

/// `computeSunriseSunset({year, month, day, latitude, longitude})`.
pub fn compute_sunrise_sunset(year: i64, month: i64, day: i64, latitude: f64, longitude: f64) -> SunTimes {
    let start = js::date_utc(year, 0, 1, 0, 0, 0, 0);
    let target = js::date_utc(year, month - 1, day, 0, 0, 0, 0);
    let n = math_round((target - start) as f64 / DAY_MS as f64) + 1.0;
    let days_in_year = if is_leap_year(year) { 366.0 } else { 365.0 };
    let gamma = (2.0 * std::f64::consts::PI / days_in_year) * (n - 1.0 + 0.5);
    let eqtime = 229.18
        * (0.000075 + 0.001868 * gamma.cos() - 0.032077 * gamma.sin() - 0.014615 * (2.0 * gamma).cos() - 0.040849 * (2.0 * gamma).sin());
    let decl = 0.006918 - 0.399912 * gamma.cos() + 0.070257 * gamma.sin() - 0.006758 * (2.0 * gamma).cos() + 0.000907 * (2.0 * gamma).sin()
        - 0.002697 * (3.0 * gamma).cos()
        + 0.00148 * (3.0 * gamma).sin();
    let lat = latitude * DEG_TO_RAD;
    let zenith = 90.833 * DEG_TO_RAD;
    let cos_ha = (zenith.cos() - lat.sin() * decl.sin()) / (lat.cos() * decl.cos());
    if cos_ha > 1.0 {
        return SunTimes { sunrise_ts: None, sunset_ts: None, polar: Some("night") };
    }
    if cos_ha < -1.0 {
        return SunTimes { sunrise_ts: None, sunset_ts: None, polar: Some("day") };
    }
    let ha = cos_ha.acos() * RAD_TO_DEG;
    let noon = 720.0 - 4.0 * longitude - eqtime;
    let (rise, set) = (noon - 4.0 * ha, noon + 4.0 * ha);
    let base = js::date_utc(year, month - 1, day, 0, 0, 0, 0);
    SunTimes {
        sunrise_ts: Some(js::iso(base + math_round(rise * 60000.0) as i64)),
        sunset_ts: Some(js::iso(base + math_round(set * 60000.0) as i64)),
        polar: None,
    }
}

/// `buildSunTimesYearCache({year, latitude, longitude})`: `YYYY-MM-DD` → `{sunriseTs, sunsetTs}`.
pub fn build_sun_times_year_cache(year: i64, latitude: f64, longitude: f64) -> Map<String, Value> {
    let days = if is_leap_year(year) { 366 } else { 365 };
    let mut cache = Map::new();
    for n in 1..=days {
        let ms = js::date_utc(year, 0, n, 0, 0, 0, 0);
        let (y, m, d) = dvhub_types::tz::civil_from_days(ms.div_euclid(DAY_MS));
        let sun = compute_sunrise_sunset(year, i64::from(m), i64::from(d), latitude, longitude);
        cache.insert(format!("{y:04}-{m:02}-{d:02}"), json!({ "sunriseTs": sun.sunrise_ts, "sunsetTs": sun.sunset_ts }));
    }
    cache
}
