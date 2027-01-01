//! Zeitbezug der Strahlung: Eine Wetterzeile `ts_utc` trägt das Mittel der Einstrahlung von `ts_utc` bis eine Stunde danach.
//! Für die PV-Rechnung wird die Stunde auf vier Viertelstunden verteilt: im Verlauf eines klaren Himmels, mit genau dem
//! Stundenmittel als Durchschnitt. Fehlt die Einstrahlung, während die Sonne scheinen kann, endet die Reihe dort: Eine
//! Lücke darf nicht wie Nacht aussehen.

use crate::js;
use crate::pvlib::solar_position;
use serde_json::{Value, json};

const HOUR_MS: i64 = 3_600_000;
const QUARTER_MS: i64 = 900_000;
const EVEN: [f64; 4] = [1.0; 4];

/// Kosinus des Zenitwinkels (≤ 0: Sonne unter dem Horizont).
fn cos_zenith(ms: i64, lat: f64, lon: f64) -> f64 {
    solar_position(ms as f64 / 1000.0, lat, lon, 1013.25, 12.0).0.to_radians().cos()
}

/// Mitten der vier Viertelstunden ab `start`.
fn centres(start: i64) -> [i64; 4] {
    [0, 1, 2, 3].map(|k| start + k * QUARTER_MS + QUARTER_MS / 2)
}

/// Die ersten `n` Anteile auf Mittelwert 1 bringen; ohne Anteil gleichmäßig.
fn normalised(w: [f64; 4], n: usize) -> [f64; 4] {
    let mean = w.iter().take(n).sum::<f64>() / n as f64;
    if mean > 0.0 { w.map(|x| x / mean) } else { EVEN }
}

/// Klarhimmel-Verlauf global (Haurwitz).
fn global_shape(mu: f64) -> f64 {
    if mu > 0.01 { mu * (-0.057 / mu).exp() } else { 0.0 }
}

/// Klarhimmel-Verlauf der Direktstrahlung (Meinel, Luftmasse nach Kasten-Young).
fn beam_shape(mu: f64) -> f64 {
    if mu <= 0.0 {
        return 0.0;
    }
    let elevation = mu.min(1.0).asin().to_degrees();
    let air_mass = 1.0 / (mu + 0.50572 * (elevation + 6.07995).powf(-1.6364));
    0.7f64.powf(air_mass.powf(0.678))
}

/// Anteile der vier Viertelstunden ab `start` an einem Mittelwert über `start..start + 1 h` (Mittel 1), nach dem
/// Klarhimmel-Verlauf am Ort; ohne Ort gleichmäßig.
pub fn quarter_shares(start: i64, location: Option<(f64, f64)>) -> [f64; 4] {
    match location {
        Some((lat, lon)) => normalised(centres(start).map(|c| global_shape(cos_zenith(c, lat, lon))), 4),
        None => EVEN,
    }
}

/// Direkt- und Streustrahlung aus der Globalstrahlung (Erbs), für Quellen, die nur diese liefern: `(dni, dhi)`.
fn split_global(ghi: f64, mu_mean: f64, ms: i64) -> (f64, f64) {
    if mu_mean < 0.065 {
        return (0.0, ghi);
    }
    let day = (ms.div_euclid(86_400_000) % 365) as f64;
    let extra = 1367.0 * (1.0 + 0.033 * (2.0 * std::f64::consts::PI * day / 365.0).cos());
    let kt = (ghi / (extra * mu_mean)).clamp(0.0, 1.0);
    let kd = if kt <= 0.22 {
        1.0 - 0.09 * kt
    } else if kt <= 0.8 {
        0.9511 - 0.1604 * kt + 4.388 * kt.powi(2) - 16.638 * kt.powi(3) + 12.336 * kt.powi(4)
    } else {
        0.165
    };
    let dhi = kd * ghi;
    (((ghi - dhi) / mu_mean).min(extra * 0.8), dhi)
}

/// Meldet eine Lücke einmal, bis die Reihe wieder vollständig war.
#[derive(Debug, Default)]
pub struct GapNotice(std::sync::atomic::AtomicBool);

impl GapNotice {
    pub fn note(&self, env: &crate::env::Env, model: &str, gap: Option<i64>) {
        let before = self.0.swap(gap.is_some(), std::sync::atomic::Ordering::SeqCst);
        if let Some(from) = gap.filter(|_| !before) {
            env.log_at("pv_weather_radiation_gap", json!({ "model": model, "from": js::iso(from) }), "warn");
        }
    }
}

/// Stündliche Wetterzeilen als Viertelstunden.
#[derive(Debug, Default)]
pub struct Quarters {
    /// `ts_utc` = Beginn der Viertelstunde, `sun_ts` = ihre Mitte (für den Sonnenstand).
    pub rows: Vec<Value>,
    /// Erste Stunde ohne Einstrahlung bei Tageslicht (Epoch-ms); dort endet die Reihe.
    pub gap: Option<i64>,
}

/// Verteilt die Zeilen (aufsteigend nach `ts_utc`). `need_beam`: auch Direkt- und Streustrahlung werden gebraucht.
pub fn quarter_rows(weather: &[Value], location: Option<(f64, f64)>, need_beam: bool) -> Quarters {
    let mut out = Quarters::default();
    let up = |start: i64| location.is_some_and(|(lat, lon)| centres(start).iter().any(|c| cos_zenith(*c, lat, lon) > 0.0));
    let mut expected: Option<i64> = None;
    // Länge, für die eine Zeile gilt: bis zur nächsten, höchstens eine Stunde; die letzte wie die davor.
    let starts: Vec<Option<i64>> = weather.iter().map(|w| js::ts_of(w.get("ts_utc"))).collect();
    let mut span = HOUR_MS;
    for (i, w) in weather.iter().enumerate() {
        let Some(start) = starts[i] else { continue };
        if let Some(next) = starts[i + 1..].iter().flatten().next() {
            span = (next - start).clamp(QUARTER_MS, HOUR_MS);
        }
        let quarters = (span / QUARTER_MS) as usize;
        let mut hole = expected.unwrap_or(start);
        while hole + HOUR_MS <= start {
            if up(hole) {
                out.gap = Some(hole);
                return out;
            }
            hole += HOUR_MS;
        }
        expected = Some(start + span);
        let value = |k: &str| {
            let v = w.get(k).filter(|v| !v.is_null());
            v.map(|v| js::number(Some(v))).filter(|x| x.is_finite() && *x >= 0.0)
        };
        // Nachts heißt „fehlt“ dasselbe wie 0.
        let dark = location.is_some() && !up(start);
        let Some(ghi) = value("ghi_wm2").or(dark.then_some(0.0)) else {
            out.gap = Some(start);
            return out;
        };
        let mus = location.map(|(lat, lon)| centres(start).map(|c| cos_zenith(c, lat, lon)));
        let (dni, dhi) = match (value("dni_wm2"), value("dhi_wm2")) {
            (Some(n), Some(d)) => (n, d),
            _ if !need_beam => (0.0, 0.0),
            _ if dark => (0.0, 0.0),
            _ => {
                let Some(mus) = mus else {
                    out.gap = Some(start);
                    return out;
                };
                split_global(ghi, mus.iter().map(|m| m.max(0.0)).sum::<f64>() / 4.0, start)
            }
        };
        let global = mus.map_or(EVEN, |m| normalised(m.map(global_shape), quarters));
        let beam = mus.map_or(EVEN, |m| normalised(m.map(beam_shape), quarters));
        for (k, centre) in centres(start).into_iter().enumerate().take(quarters) {
            let mut row = w.clone();
            row["ts_utc"] = json!(js::iso(centre - QUARTER_MS / 2));
            row["sun_ts"] = json!(js::iso(centre));
            row["ghi_wm2"] = js::jnum(ghi * global[k]);
            row["dni_wm2"] = js::jnum(dni * beam[k]);
            row["dhi_wm2"] = js::jnum(dhi * global[k]);
            out.rows.push(row);
        }
    }
    out
}
