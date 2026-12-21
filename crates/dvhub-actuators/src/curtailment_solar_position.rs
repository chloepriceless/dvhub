//! `services/curtailment/solar-position.js` @84694cce — Sonnenhöhe geschlossen (NOAA), Höhenbänder.

const RAD: f64 = std::f64::consts::PI / 180.0;
const DAY_MS: f64 = 86_400_000.0;

/// Sonnenhöhe in Grad über dem Horizont für einen UTC-Zeitpunkt (ms); `lon` + = Ost. NaN bei ungültiger Eingabe.
pub fn solar_elevation_deg(lat: f64, lon: f64, t_ms: f64) -> f64 {
    if !t_ms.is_finite() || !lat.is_finite() || !lon.is_finite() {
        return f64::NAN;
    }
    let t = t_ms.trunc() as i64;
    let days = t.div_euclid(86_400_000);
    let (y, _, _) = dvhub_types::tz::civil_from_days(days);
    let year_start = dvhub_types::tz::days_from_civil(y, 1, 1) as f64 * DAY_MS;
    let day_of_year = ((t as f64 - year_start) / DAY_MS).floor() + 1.0;
    let ms_of_day = t.rem_euclid(86_400_000);
    let (h, m, s) = (ms_of_day / 3_600_000, (ms_of_day / 60_000) % 60, (ms_of_day / 1000) % 60);
    let hour_utc = h as f64 + m as f64 / 60.0 + s as f64 / 3600.0;
    let gamma = (2.0 * std::f64::consts::PI / 365.0) * (day_of_year - 1.0 + (hour_utc - 12.0) / 24.0);
    let eq_time = 229.18
        * (0.000075 + 0.001868 * gamma.cos() - 0.032077 * gamma.sin() - 0.014615 * (2.0 * gamma).cos() - 0.040849 * (2.0 * gamma).sin());
    let decl = 0.006918 - 0.399912 * gamma.cos() + 0.070257 * gamma.sin() - 0.006758 * (2.0 * gamma).cos() + 0.000907 * (2.0 * gamma).sin()
        - 0.002697 * (3.0 * gamma).cos()
        + 0.001480 * (3.0 * gamma).sin();
    let time_offset = eq_time + 4.0 * lon;
    let tst = hour_utc * 60.0 + time_offset;
    let ha = (tst / 4.0 - 180.0) * RAD;
    let lat_r = lat * RAD;
    let cos_zenith = lat_r.sin() * decl.sin() + lat_r.cos() * decl.cos() * ha.cos();
    let zenith = cos_zenith.clamp(-1.0, 1.0).acos();
    90.0 - zenith / RAD
}

/// Grenzen der Höhenbänder (Grad).
pub const ELEV_BANDS: [f64; 6] = [0.0, 10.0, 20.0, 30.0, 40.0, 50.0];

/// Bandindex 0..5; −1 unter dem Horizont.
pub fn elevation_band(elev_deg: f64) -> i32 {
    if !elev_deg.is_finite() || elev_deg < ELEV_BANDS[0] {
        return -1;
    }
    let mut band = 0;
    for (i, b) in ELEV_BANDS.iter().enumerate() {
        if elev_deg >= *b {
            band = i as i32;
        }
    }
    band
}
