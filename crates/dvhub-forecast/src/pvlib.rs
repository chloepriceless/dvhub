//! Native pvlib-Teilmenge für `services/python-bridge/scripts/pv_forecast.py` @84694cce (A-P13-1) – kein Python zur
//! Laufzeit. Nachgebaut ist genau, was das Skript über `ModelChain` im Betrieb mit Wetterzeilen rechnet:
//!
//! * Sonnenstand: NREL-SPA (`pvlib.spa`, Weg „numpy“, `delta_t = 67`, Refraktion 0,5667°), Druck aus der Höhe
//!   (`alt2pres`), Lufttemperatur je Zeile aus dem Wetter. Koeffiziententabellen: [`crate::spa_tables`].
//! * Außerirdische Strahlung `get_extra_radiation` (Spencer), Transposition **Hay-Davies** (Vorgabe von
//!   `ModelChain`), Bodenreflexion mit Albedo 0,25, `aoi_model = spectral_model = 'no_loss'`.
//! * Zelltemperatur SAPM `open_rack_glass_glass` (a −3,47, b −0,0594, ΔT 3), PVWatts-DC (`gamma_pdc = −0,004`,
//!   `temp_ref = 25`) und PVWatts-AC (`pdc0` des Wechselrichters = `kWp · 1000`, η 0,96/0,9637).
//! * Mehrere Flächen (`strings`) einzeln gerechnet, je Fläche auf 0,1 W gerundet, nach Zeitstempel summiert und
//!   nach Zeichenkette sortiert; Ergebnis `fillna(0).clip(lower=0)`, `round(x, 1)`.
//!
//! Bewusste Unterschiede zu Python (siehe `docs/abweichungen/P13.md`, A-P13-1): Höhe über Meer 0 (pvlib schlägt sie in
//! einer 1,3-MB-Höhenkarte nach; wirkt nur über den Brechungsdruck), und **ohne Wetterzeilen keine Klarhimmel-Rechnung**
//! (Ineichen braucht die 220-MB-Linke-Trübungskarte): Antwort `None`.

use crate::env::Env;
use crate::js;
use crate::pv_forecast::PvlibEngine;
use crate::spa_tables as t;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DELTA_T: f64 = 67.0;
const ATMOS_REFRACT: f64 = 0.5667;
const ALBEDO: f64 = 0.25;
const SOLAR_CONSTANT: f64 = 1366.1;
const GAMMA_PDC: f64 = -0.004;
const TEMP_REF: f64 = 25.0;
const SAPM_A: f64 = -3.47;
const SAPM_B: f64 = -0.0594;
const SAPM_DELTA_T: f64 = 3.0;
const ETA_INV_NOM: f64 = 0.96;
const ETA_INV_REF: f64 = 0.9637;

fn rad(x: f64) -> f64 {
    x.to_radians()
}
fn cosd(x: f64) -> f64 {
    rad(x).cos()
}
fn sind(x: f64) -> f64 {
    rad(x).sin()
}
/// `np.maximum` / `np.minimum`: NaN gewinnt (Rusts `f64::max` verschluckt es).
fn nmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
fn nmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
/// Python `%` für Gleitkommazahlen (Vorzeichen des Teilers).
fn pymod(a: f64, m: f64) -> f64 {
    let r = a % m;
    if r != 0.0 && (r < 0.0) != (m < 0.0) { r + m } else { r }
}

fn sum_mult_cos_add_mult<const N: usize>(arr: &[[f64; 3]; N], x: f64) -> f64 {
    let mut s = 0.0;
    for r in arr {
        s += r[0] * (r[1] + r[2] * x).cos();
    }
    s
}

/// `pvlib.atmosphere.alt2pres` (Pa).
pub fn alt2pres(altitude: f64) -> f64 {
    100.0 * ((44331.514 - altitude) / 11880.516).powf(1.0 / 0.1902632)
}

/// Scheinbarer Zenit und Azimut (Grad) nach `pvlib.spa.solar_position_numpy` für Höhe 0.
/// `unixtime` in Sekunden, `pressure_hpa` in Millibar.
pub fn solar_position(unixtime: f64, lat: f64, lon: f64, pressure_hpa: f64, temp: f64) -> (f64, f64) {
    let jd = unixtime / 86400.0 + 2_440_587.5;
    let jde = jd + DELTA_T / 86400.0;
    let jc = (jd - 2_451_545.0) / 36525.0;
    let jce = (jde - 2_451_545.0) / 36525.0;
    let jme = jce / 10.0;
    let r = (sum_mult_cos_add_mult(&t::R0, jme)
        + sum_mult_cos_add_mult(&t::R1, jme) * jme
        + sum_mult_cos_add_mult(&t::R2, jme) * jme.powi(2)
        + sum_mult_cos_add_mult(&t::R3, jme) * jme.powi(3)
        + sum_mult_cos_add_mult(&t::R4, jme) * jme.powi(4))
        / 1e8;
    let l_rad = (sum_mult_cos_add_mult(&t::L0, jme)
        + sum_mult_cos_add_mult(&t::L1, jme) * jme
        + sum_mult_cos_add_mult(&t::L2, jme) * jme.powi(2)
        + sum_mult_cos_add_mult(&t::L3, jme) * jme.powi(3)
        + sum_mult_cos_add_mult(&t::L4, jme) * jme.powi(4)
        + sum_mult_cos_add_mult(&t::L5, jme) * jme.powi(5))
        / 1e8;
    let l = pymod(l_rad.to_degrees(), 360.0);
    let b = ((sum_mult_cos_add_mult(&t::B0, jme) + sum_mult_cos_add_mult(&t::B1, jme) * jme) / 1e8).to_degrees();
    let theta = pymod(l + 180.0, 360.0);
    let beta = -b;
    let x0 = 297.85036 + 445267.11148 * jce - 0.0019142 * jce.powi(2) + jce.powi(3) / 189474.0;
    let x1 = 357.52772 + 35999.05034 * jce - 0.0001603 * jce.powi(2) - jce.powi(3) / 300000.0;
    let x2 = 134.96298 + 477198.867398 * jce + 0.0086972 * jce.powi(2) + jce.powi(3) / 56250.0;
    let x3 = 93.27191 + 483202.017538 * jce - 0.0036825 * jce.powi(2) + jce.powi(3) / 327270.0;
    let x4 = 125.04452 - 1934.136261 * jce + 0.0020708 * jce.powi(2) + jce.powi(3) / 450000.0;
    let (mut psi_sum, mut eps_sum) = (0.0, 0.0);
    for (abcd, y) in t::NUTATION_ABCD.iter().zip(t::NUTATION_YTERM.iter()) {
        let arg = rad(y[0] * x0 + y[1] * x1 + y[2] * x2 + y[3] * x3 + y[4] * x4);
        psi_sum += (abcd[0] + abcd[1] * jce) * arg.sin();
        eps_sum += (abcd[2] + abcd[3] * jce) * arg.cos();
    }
    let delta_psi = psi_sum / 36_000_000.0;
    let delta_eps = eps_sum / 36_000_000.0;
    let u = jme / 10.0;
    let eps0 =
        84381.448 - 4680.93 * u - 1.55 * u.powi(2) + 1999.25 * u.powi(3) - 51.38 * u.powi(4) - 249.67 * u.powi(5) - 39.05 * u.powi(6)
            + 7.12 * u.powi(7)
            + 27.87 * u.powi(8)
            + 5.79 * u.powi(9)
            + 2.45 * u.powi(10);
    let eps = eps0 / 3600.0 + delta_eps;
    let delta_tau = -20.4898 / (3600.0 * r);
    let lamd = theta + delta_psi + delta_tau;
    let v0 = pymod(280.46061837 + 360.98564736629 * (jd - 2_451_545.0) + 0.000387933 * jc.powi(2) - jc.powi(3) / 38_710_000.0, 360.0);
    let v = v0 + delta_psi * rad(eps).cos();
    let (eps_r, lamd_r) = (rad(eps), rad(lamd));
    let num = lamd_r.sin() * eps_r.cos() - rad(beta).tan() * eps_r.sin();
    let alpha = pymod(num.atan2(lamd_r.cos()).to_degrees(), 360.0);
    let beta_r = rad(beta);
    let delta = (beta_r.sin() * eps_r.cos() + beta_r.cos() * eps_r.sin() * lamd_r.sin()).asin().to_degrees();
    let h = pymod(v + lon - alpha, 360.0);
    let xi = 8.794 / (3600.0 * r);
    let uu = (0.99664719 * rad(lat).tan()).atan();
    let x = uu.cos(); // Höhe 0: `observer_elevation / 6378140 * …` entfällt
    let y = 0.99664719 * uu.sin();
    let xi_r = rad(xi);
    let h_r = rad(h);
    let d_alpha = (-x * xi_r.sin() * h_r.sin()).atan2(rad(delta).cos() - x * xi_r.sin() * h_r.cos()).to_degrees();
    let delta_r = rad(delta);
    let delta_p = ((delta_r.sin() - y * xi_r.sin()) * rad(d_alpha).cos()).atan2(delta_r.cos() - x * xi_r.sin() * h_r.cos()).to_degrees();
    let h_p = h - d_alpha;
    let lat_r = rad(lat);
    let e0 = (lat_r.sin() * rad(delta_p).sin() + lat_r.cos() * rad(delta_p).cos() * rad(h_p).cos()).asin().to_degrees();
    let switch = if e0 >= -(0.26667 + ATMOS_REFRACT) { 1.0 } else { 0.0 };
    let delta_e = pressure_hpa / 1010.0 * (283.0 / (273.0 + temp)) * 1.02 / (60.0 * rad(e0 + 10.3 / (e0 + 5.11)).tan()) * switch;
    let e = e0 + delta_e;
    let app_zenith = 90.0 - e;
    let hp_r = rad(h_p);
    let gamma_num = hp_r.sin();
    let gamma_den = hp_r.cos() * lat_r.sin() - rad(delta_p).tan() * lat_r.cos();
    let gamma = pymod(gamma_num.atan2(gamma_den).to_degrees(), 360.0);
    let phi = pymod(gamma + 180.0, 360.0);
    (app_zenith, phi)
}

/// Ordnungszahl des Tages im Jahr (UTC), wie `pandas.DatetimeIndex.dayofyear`.
fn day_of_year(ms: i64) -> f64 {
    let days = ms.div_euclid(86_400_000);
    let year = civil_year(days);
    let jan1 = js::date_utc(year, 0, 1, 0, 0, 0, 0).div_euclid(86_400_000);
    (days - jan1 + 1) as f64
}

fn civil_year(days_since_epoch: i64) -> i64 {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let y = yoe + era * 400;
    if mp >= 10 { y + 1 } else { y }
}

/// `get_extra_radiation(..., method='spencer')`.
fn extra_radiation(doy: f64) -> f64 {
    let b = 2.0 * std::f64::consts::PI / 365.0 * (doy - 1.0);
    let r2 = 1.00011 + 0.034221 * b.cos() + 0.00128 * b.sin() + 0.000719 * (2.0 * b).cos() + 7.7e-05 * (2.0 * b).sin();
    SOLAR_CONSTANT * r2
}

/// Eine Wetterzeile samt fertigem Sonnenstand (für alle Flächen gleich).
struct Step {
    ms: i64,
    zenith: f64,
    azimuth: f64,
    ghi: f64,
    dni: f64,
    dhi: f64,
    temp_air: f64,
    wind: f64,
    dni_extra: f64,
}

fn num(v: Option<&Value>) -> Result<f64, String> {
    match v {
        Some(Value::Number(n)) => n.as_f64().ok_or_else(|| "bad number".to_string()),
        Some(Value::Null) => Ok(f64::NAN),
        _ => Err("TypeError: unsupported operand".into()),
    }
}

/// Anteil der Direktstrahlung, der durch das Glas kommt (`pvlib.iam.physical`, Fresnel mit n = 1,526, K = 4 /m, L = 2 mm),
/// bezogen auf senkrechten Einfall.
pub fn iam_physical(aoi_deg: f64) -> f64 {
    const N: f64 = 1.526;
    const KL: f64 = 4.0 * 0.002;
    if !aoi_deg.is_finite() || aoi_deg >= 90.0 {
        return 0.0;
    }
    let a = rad(aoi_deg.abs());
    if a < 1e-6 {
        return 1.0;
    }
    let r = (a.sin() / N).asin();
    let rs = ((r - a).sin() / (r + a).sin()).powi(2);
    let rp = ((r - a).tan() / (r + a).tan()).powi(2);
    let through = (-KL / r.cos()).exp() * (1.0 - 0.5 * (rs + rp));
    let straight = (-KL).exp() * (1.0 - ((1.0 - N) / (1.0 + N)).powi(2));
    nmax(through / straight, 0.0)
}

/// Leistung einer Fläche in W je Schritt (vor Rundung): ModelChain-PVWatts mit Hay-Davies. `glass`: mit dem Verlust bei
/// schrägem Einfall ([`iam_physical`]).
fn string_power(s: &Step, kwp: f64, tilt: f64, azimuth: f64, glass: bool) -> f64 {
    let pdc0 = kwp * 1000.0;
    let proj = (cosd(tilt) * cosd(s.zenith) + sind(tilt) * sind(s.zenith) * cosd(s.azimuth - azimuth)).clamp(-1.0, 1.0);
    let cos_tt = nmax(proj, 0.0);
    let rb = cos_tt / nmax(cosd(s.zenith), 0.01745);
    let ai = s.dni / s.dni_extra;
    let term1 = 1.0 - ai;
    let term2 = 0.5 * (1.0 + cosd(tilt));
    let poa_iso = nmax(s.dhi * term1 * term2, 0.0);
    let poa_circ = nmax(s.dhi * (ai * rb), 0.0);
    let sky = poa_iso + poa_circ;
    let ground = s.ghi * ALBEDO * (1.0 - rad(tilt).cos()) * 0.5;
    let aoi_deg = proj.acos().to_degrees();
    let poa_direct = nmax(s.dni * rad(aoi_deg).cos(), 0.0);
    let poa_diffuse = sky + ground;
    let poa_global = poa_direct + poa_diffuse;
    let effective = poa_direct * if glass { iam_physical(aoi_deg) } else { 1.0 } + poa_diffuse;
    let temp_module = poa_global * (SAPM_A + SAPM_B * s.wind).exp() + s.temp_air;
    let temp_cell = temp_module + poa_global / 1000.0 * SAPM_DELTA_T;
    let pdc = effective * 0.001 * pdc0 * (1.0 + GAMMA_PDC * (temp_cell - TEMP_REF));
    // inverter.pvwatts
    let pac0 = ETA_INV_NOM * pdc0;
    let zeta = pdc / pdc0;
    let eta0 = if pdc == 0.0 { 0.0 } else { 0.0059 / zeta };
    let eta = ETA_INV_NOM / ETA_INV_REF * (-0.0162 * zeta - eta0 + 0.9858);
    let p = nmin(pac0, eta * pdc);
    nmax(0.0, p)
}

/// `str(pandas.Timestamp)` für UTC.
fn pandas_ts(ms: i64) -> String {
    let iso = js::iso(ms); // 2026-12-13T12:00:00.000Z
    let (date, rest) = iso.split_once('T').unwrap_or((&iso, ""));
    let time = rest.trim_end_matches('Z');
    let (hms, frac) = time.split_once('.').unwrap_or((time, "000"));
    if frac == "000" { format!("{date} {hms}+00:00") } else { format!("{date} {hms}.{frac}000+00:00") }
}

/// Python `round(x, 1)`: exakt (Rusts `{:.1}` rundet ebenfalls auf dem exakten Binärwert, Halbe zur geraden Ziffer).
fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// Rechnet wie `pv_forecast.py` (`compute_multi_string` bzw. `compute_pv_forecast`) mit Wetterzeilen. Dazu wahlweise
/// `aoi = "physical"` (Verlust bei schrägem Einfall), `lossPct` (Systemverlust) und `acLimitKw` (Grenze der ganzen Anlage).
/// `Ok(None)`: keine Wetterzeilen (Klarhimmel-Zweig, nicht nachgebaut). `Err`: das Skript wäre mit einem Fehler beendet.
pub fn compute(input: &Value) -> Result<Option<Vec<Value>>, String> {
    let weather = match input.get("weather") {
        Some(Value::Array(w)) if !w.is_empty() => w,
        _ => return Ok(None),
    };
    let lat = num(input.get("lat"))?;
    let lon = num(input.get("lon"))?;
    // Flächen: (kwp, tilt, azimuth)
    let strings = input.get("strings").and_then(Value::as_array).filter(|s| !s.is_empty());
    let mut areas: Vec<(f64, f64, f64)> = Vec::new();
    if let Some(list) = strings {
        for s in list {
            let kwp = num(s.get("kwp"))?;
            let tilt = if s.get("tiltDeg").is_some() { num(s.get("tiltDeg"))? } else { 35.0 };
            let az = if s.get("azimuthDeg").is_some() { num(s.get("azimuthDeg"))? } else { 180.0 };
            areas.push((kwp, tilt, az));
        }
    } else {
        let tilt = if input.get("tilt").is_some() { num(input.get("tilt"))? } else { 35.0 };
        let az = if input.get("azimuth").is_some() { num(input.get("azimuth"))? } else { 180.0 };
        areas.push((num(input.get("kwp"))?, tilt, az));
    }
    let pressure_hpa = alt2pres(0.0) / 100.0;
    let mut steps = Vec::with_capacity(weather.len());
    for w in weather {
        let ts = w.get("timestamp").and_then(Value::as_str).ok_or("ValueError: timestamp")?;
        let ms = js::date_parse_tag_ueberlauf(ts).ok_or("ValueError: timestamp")?;
        let temp_air = num(w.get("temperature"))?;
        // Mit `sun_timestamp` gilt die Zeile für einen Abschnitt; der Sonnenstand zählt in seiner Mitte.
        let sun = w.get("sun_timestamp").and_then(Value::as_str).and_then(js::date_parse_tag_ueberlauf).unwrap_or(ms);
        let (zenith, azimuth) = solar_position(sun as f64 / 1000.0, lat, lon, pressure_hpa, temp_air);
        steps.push(Step {
            ms,
            zenith,
            azimuth,
            ghi: num(w.get("ghi"))?,
            dni: num(w.get("dni"))?,
            dhi: num(w.get("dhi"))?,
            temp_air,
            wind: num(w.get("wind_speed"))?,
            dni_extra: extra_radiation(day_of_year(ms)),
        });
    }
    let fin = |p: f64| if p.is_nan() { 0.0 } else { nmax(p, 0.0) };
    let glass = input.get("aoi").and_then(Value::as_str) == Some("physical");
    let single = |kwp: f64, tilt: f64, az: f64| -> Vec<(String, f64)> {
        steps.iter().map(|s| (pandas_ts(s.ms), round1(fin(string_power(s, kwp, tilt, az, glass))))).collect()
    };
    let rows: Vec<(String, f64)> = if strings.is_some() {
        let mut merged: BTreeMap<String, f64> = BTreeMap::new();
        for (kwp, tilt, az) in &areas {
            for (ts, p) in single(*kwp, *tilt, *az) {
                *merged.entry(ts).or_insert(0.0) += p;
            }
        }
        merged.into_iter().map(|(k, v)| (k, round1(v))).collect()
    } else {
        let (kwp, tilt, az) = areas[0];
        single(kwp, tilt, az)
    };
    let keep = input.get("lossPct").and_then(Value::as_f64).map_or(1.0, |l| 1.0 - l.clamp(0.0, 100.0) / 100.0);
    let cap = input.get("acLimitKw").and_then(Value::as_f64).filter(|k| *k > 0.0).map(|k| k * 1000.0);
    let limited = |p: f64| if keep == 1.0 && cap.is_none() { p } else { round1(cap.map_or(p * keep, |c| nmin(p * keep, c))) };
    Ok(Some(rows.into_iter().map(|(ts, p)| json!({ "ts": ts, "power_w": js::jnum(limited(p)) })).collect()))
}

/// Die native Umsetzung des Ports [`PvlibEngine`] (ersetzt `pythonBridge.call(pv_forecast.py, …)`).
pub struct NativePvlib {
    env: Env,
}

impl NativePvlib {
    pub fn new(env: Env) -> Self {
        Self { env }
    }
}

#[async_trait]
impl PvlibEngine for NativePvlib {
    async fn call(&self, input: &Value) -> Result<Option<Vec<Value>>, String> {
        match compute(input) {
            Ok(rows) => Ok(rows),
            Err(error) => {
                // wie `python_error` der Brücke: Fehler protokollieren, Ergebnis `null` (→ leer)
                self.env.log_at("python_error", json!({ "script": "pv_forecast.py", "error": error }), "info");
                Ok(None)
            }
        }
    }
}
