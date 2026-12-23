//! Zeitraum der Prognosen: eine Rechnung für Optimierer und Prognose-Dienste.

use crate::js::{to_js_string, to_number};
use serde_json::Value;

/// So weit reichen die Prognosen mindestens (h).
pub const FORECAST_WINDOW_MIN_H: f64 = 72.0;
/// Längste Vorhersage, die EOS bekommt (h).
pub const EOS_PREDICTION_HOURS_LIMIT: f64 = 168.0;
/// Automatik: Steuerzeitraum (höchstens 48 h) plus Nachlauf, höchstens 72 h.
const CONTROL_HORIZON_MAX_H: f64 = 48.0;
const TAIL_H: f64 = 48.0;
const AUTO_MAX_H: f64 = 72.0;

fn optimizer<'a>(cfg: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    cfg?.get("optimizer")?.get(key)
}

/// `Math.floor(Number(v))`, nur endlich und > 0.
fn positive_int(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v).floor();
    (n.is_finite() && n > 0.0).then_some(n)
}

/// Vorhersagezeitraum von EOS in Stunden (Node `resolveEosPredictionHours`): die feste Angabe, bei Steuerzeitraum „forecast“ 168,
/// sonst Steuerzeitraum + 48, höchstens 72.
pub fn eos_prediction_hours(cfg: Option<&Value>) -> f64 {
    if let Some(fixed) = positive_int(optimizer(cfg, "eosPredictionHours")) {
        return fixed.min(EOS_PREDICTION_HOURS_LIMIT);
    }
    let control = optimizer(cfg, "eosControlHorizonMaxHours");
    if to_js_string(control).trim().to_lowercase() == "forecast" {
        return EOS_PREDICTION_HOURS_LIMIT;
    }
    (positive_int(control).unwrap_or(CONTROL_HORIZON_MAX_H).min(CONTROL_HORIZON_MAX_H) + TAIL_H).min(AUTO_MAX_H)
}

/// Zeitraum der Prognosen in Stunden: so weit wie EOS vorausschaut, mindestens 72, höchstens 168.
pub fn forecast_window_hours(cfg: Option<&Value>) -> f64 {
    eos_prediction_hours(cfg).clamp(FORECAST_WINDOW_MIN_H, EOS_PREDICTION_HOURS_LIMIT)
}
