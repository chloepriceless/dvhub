//! Nebel-Korrektur (Node `services/forecast/fog-correction.js`): Sicht < 1 km → ×0,2, < 3 km → ×0,5,
//! < 5 km bei > 90 % Feuchte → ×0,75.

use dvhub_types::js::math_round;

/// `applyFogCorrection(powerW, visibilityM, humidityPct)` → `(correctedW, fogFactor)`. `None` bei der Sicht = fehlt.
pub fn apply_fog_correction(power_w: f64, visibility_m: Option<f64>, humidity_pct: f64) -> (f64, f64) {
    let Some(vis) = visibility_m.filter(|v| v.is_finite()) else { return (power_w, 1.0) };
    let factor = if vis < 1000.0 {
        0.2
    } else if vis < 3000.0 {
        0.5
    } else if vis < 5000.0 && humidity_pct > 90.0 {
        0.75
    } else {
        1.0
    };
    (math_round(power_w * factor), factor)
}
