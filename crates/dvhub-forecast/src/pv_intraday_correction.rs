//! PV-Tageskorrektur: Kommt am laufenden Tag weniger an als vorhergesagt, wird der Rest gekürzt – nur nach unten, mit
//! Abklingen. Liegt Schnee, klingt nichts ab und die Kürzung gilt auch am nächsten Tag (höchstens 48 h).
//!
//! Regel (alle 15 Minuten, nur laufender Tag):
//! 1. Fenster: die letzten 6 abgeschlossenen Viertelstunden mit Prognose über 0, ohne abgeregelte und fehlende; mindestens 3.
//! 2. p = mittlere Prognose im Fenster. Nur auswerten, wenn p mindestens 20 % der Tagesspitze ist.
//! 3. f = gemessen / p in Stufen von 0,05, begrenzt auf 0,2 bis 1; Änderung erst ab 0,1. Neuer Tag: f = 1.
//! 4. Jede künftige Viertelstunde u: Prognose × (1 − (1 − f) × 0,5^((u − jetzt) / 2 h)).
//!
//! Reines Rechenmodul: der Zustand geht als [`Input::state`] hinein und als [`Output::state`] heraus. Angeschlossen in
//! [`crate::forecast`] (Planung und Anzeige), Gespeichertes bleibt unverändert.

use crate::tz;
use std::collections::{HashMap, HashSet};

const SLOT_MS: i64 = 15 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;
const WINDOW_SLOTS: i64 = 6;
const WINDOW_MIN: usize = 3;
const MIN_SHARE_OF_PEAK: f64 = 0.2;
const STEP: f64 = 0.05;
const MIN_CHANGE: f64 = 0.1;
const MIN_FACTOR: f64 = 0.2;

/// Viertelstunden mit einem Börsenpreis von null oder darunter (`[{ts, ct_kwh}]`). Eine Zeile gilt bis zur nächsten, höchstens
/// eine Stunde; die Rasterweite ist der kleinste Abstand. Ein fehlender Preis sperrt nichts.
pub fn non_positive_price_quarters(prices: &serde_json::Value) -> Vec<i64> {
    let mut rows: Vec<(i64, Option<f64>)> = prices
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let price = r.get("ct_kwh").filter(|v| !v.is_null()).map(|v| crate::js::number(Some(v)));
            Some((r.get("ts")?.as_i64()?, price))
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    let step = rows.windows(2).map(|w| w[1].0 - w[0].0).filter(|d| *d > 0).min().unwrap_or(HOUR_MS).min(HOUR_MS);
    rows.iter()
        .filter(|(_, p)| p.is_some_and(|p| p <= 0.0))
        .flat_map(|(t, _)| (0..(step / SLOT_MS).max(1)).map(move |q| t + q * SLOT_MS))
        .collect()
}
const HALF_LIFE_MS: f64 = 2.0 * HOUR_MS as f64;
/// Bei Schnee und weniger Ertrag als das gilt die Kürzung weiter.
const SNOW_CARRY_BELOW: f64 = 0.7;
const CARRY_TTL_MS: i64 = 48 * HOUR_MS;
const SNOW_LOOKBACK_MS: i64 = 72 * HOUR_MS;

/// Viertelstunde ab `start_ms`; `power_w: None` = fehlt.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub start_ms: i64,
    pub power_w: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeatherHour {
    pub ts: i64,
    pub snowfall_cm: Option<f64>,
    pub snow_depth_cm: Option<f64>,
    pub temperature_c: Option<f64>,
    pub weather_code: Option<f64>,
    pub visibility_m: Option<f64>,
}

/// Schnee-Übertrag in den Folgetag.
#[derive(Debug, Clone, PartialEq)]
pub struct Carry {
    pub factor: f64,
    pub since_ms: i64,
    pub day: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub factor: f64,
    pub day: String,
    pub carry: Option<Carry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    /// `none`, `stage1` (laufender Tag) oder `carry` (nur der Schnee-Übertrag).
    pub stage: &'static str,
    pub ratio: Option<f64>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub slots: Vec<Slot>,
    pub state: State,
    pub info: Info,
}

pub struct Input<'a> {
    pub now_ms: i64,
    pub time_zone: &'a str,
    /// Prognose von heute 00:00 an (Vergangenes und Künftiges).
    pub forecast: &'a [Slot],
    pub measured: &'a [Slot],
    pub weather: &'a [WeatherHour],
    pub state: Option<&'a State>,
    pub curtailed_starts: &'a [i64],
    /// Gerade begrenzt: nichts neu entscheiden.
    pub hold_reason: Option<&'a str>,
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite())
}

/// Schneefall in den letzten 72 h oder Schnee liegt, höchstens +1 °C und kein Nebel.
pub fn is_snow_condition(weather: &[WeatherHour], now_ms: i64) -> bool {
    let Some(hour) = weather.iter().find(|w| w.ts <= now_ms && w.ts.saturating_add(HOUR_MS) > now_ms) else { return false };
    let fallen: f64 = weather
        .iter()
        .filter(|w| w.ts <= now_ms && w.ts > now_ms.saturating_sub(SNOW_LOOKBACK_MS))
        .filter_map(|w| finite(w.snowfall_cm))
        .sum();
    let snow = fallen >= 0.5 || finite(hour.snow_depth_cm).is_some_and(|d| d >= 1.0);
    let cold = finite(hour.temperature_c).is_some_and(|t| t <= 1.0);
    let fog =
        matches!(finite(hour.weather_code), Some(c) if c == 45.0 || c == 48.0) || finite(hour.visibility_m).is_some_and(|v| v < 1000.0);
    snow && cold && !fog
}

/// Korrigiert die Viertelstunden ab jetzt.
pub fn correct_pv_forecast(input: &Input<'_>) -> Output {
    let today = tz::local_date(input.now_ms, input.time_zone);
    let now = input.now_ms.div_euclid(SLOT_MS) * SLOT_MS;
    let snow = is_snow_condition(input.weather, input.now_ms);
    let mut factor = input.state.filter(|s| s.day == today).map_or(1.0, |s| s.factor);
    let mut carry = input.state.and_then(|s| s.carry.clone()).filter(|c| snow && input.now_ms.saturating_sub(c.since_ms) <= CARRY_TTL_MS);
    let forecast: HashMap<i64, f64> = input.forecast.iter().filter_map(|s| Some((s.start_ms, finite(s.power_w)?))).collect();
    let measured: HashMap<i64, f64> = input.measured.iter().filter_map(|s| Some((s.start_ms, finite(s.power_w)?))).collect();
    let curtailed: HashSet<i64> = input.curtailed_starts.iter().copied().collect();
    let mut ratio = None;
    if input.hold_reason.is_none() {
        let window: Vec<(f64, f64)> = (1..=WINDOW_SLOTS)
            .map(|i| now - i * SLOT_MS)
            .filter(|t| !curtailed.contains(t) && tz::local_date(*t, input.time_zone) == today)
            .filter_map(|t| Some((*forecast.get(&t).filter(|w| **w > 0.0)?, *measured.get(&t)?)))
            .collect();
        let peak = forecast.iter().filter(|(t, _)| tz::local_date(**t, input.time_zone) == today).fold(0.0, |m, (_, w)| w.max(m));
        let n = window.len() as f64;
        let (f, m) = window.iter().fold((0.0, 0.0), |(a, b), (f, m)| (a + f, b + m));
        if window.len() >= WINDOW_MIN && f / n >= MIN_SHARE_OF_PEAK * peak {
            ratio = Some(m / f);
            let target = ((m / f / STEP).round() * STEP).clamp(MIN_FACTOR, 1.0);
            if (target - factor).abs() >= MIN_CHANGE - 1e-9 {
                factor = target;
            }
            carry = (snow && factor < SNOW_CARRY_BELOW)
                .then(|| tz::add_days(&today, 1).map(|day| Carry { factor, since_ms: input.now_ms, day }))
                .flatten();
        }
    }
    let lasting = snow && factor < SNOW_CARRY_BELOW;
    let mut slots = input.forecast.to_vec();
    let mut carried = false;
    for s in slots.iter_mut().filter(|s| s.start_ms >= now) {
        let day = tz::local_date(s.start_ms, input.time_zone);
        let mut scale = 1.0;
        if day == today {
            let fade = if lasting { 1.0 } else { 0.5_f64.powf((s.start_ms - now) as f64 / HALF_LIFE_MS) };
            scale = 1.0 - (1.0 - factor) * fade;
        }
        if let Some(c) = carry.as_ref().filter(|c| c.day == day && c.factor < scale) {
            scale = c.factor;
            carried = true;
        }
        s.power_w = s.power_w.map(|w| w * scale);
    }
    let info = if factor < 1.0 {
        let r = ratio.map_or_else(|| "–".to_string(), |r| format!("{r:.2}"));
        Info { stage: "stage1", ratio, reason: format!("Faktor {factor:.2} (gemessen/Prognose {r})") }
    } else if carried {
        let f = carry.as_ref().map_or(1.0, |c| c.factor);
        Info { stage: "carry", ratio, reason: format!("Schnee-Übertrag, Faktor {f:.2}") }
    } else {
        let reason = input.hold_reason.map_or_else(|| "keine Korrektur".to_string(), |h| format!("keine Entscheidung: {h}"));
        Info { stage: "none", ratio, reason }
    };
    Output { slots, state: State { factor, day: today, carry }, info }
}
