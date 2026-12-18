//! Einspeisegrenze am Netzanschluss in W, wie sie die Planung braucht: der kleinere Wert aus der festen Grenze
//! (`feedInCap`, z. B. 60 % nach § 9 Abs. 2 EEG) und `gridConnectionExportLimitW`.
//!
//! Die Auflösung von `feedInCap` ist eine Kopie von `dvhub_watch::feed_in_cap::resolve_feed_in_cap` (Fach-Crates hängen
//! nicht aneinander); `dvhub-optimizer/tests/einspeisegrenze.rs` hält beide gleich.

use dvhub_config::js::to_number;
use dvhub_types::js::math_round;
use serde_json::Value;

fn num(v: Option<&Value>) -> f64 {
    v.map_or(f64::NAN, |x| to_number(Some(x)))
}

fn installed_kwp(cfg: &Value) -> Option<f64> {
    let sum: f64 = cfg
        .pointer("/userEnergyPricing/pvPlants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|p| num(p.get("baseKwp").filter(|v| !v.is_null()).or_else(|| p.get("kwp"))))
        .filter(|k| k.is_finite() && *k > 0.0)
        .sum();
    if sum > 0.0 {
        return Some(math_round(sum * 1000.0) / 1000.0);
    }
    Some(num(cfg.pointer("/forecast/pv/totalKwp"))).filter(|t| t.is_finite() && *t > 0.0)
}

/// Feste Grenze aus `feedInCap`; `None` = keine, nicht gewählt oder ungültig. 0 W heißt Nulleinspeisung.
pub fn feed_in_cap_limit_w(cfg: &Value) -> Option<f64> {
    let c = cfg.get("feedInCap")?;
    let pct = match c.get("mode").and_then(Value::as_str)? {
        "watts" => {
            let w = c.get("watts").filter(|v| !v.is_null() && v.as_str() != Some(""));
            return Some(math_round(num(w))).filter(|w| w.is_finite() && *w >= 0.0 && num(c.get("watts")) >= 0.0);
        }
        "pct60" => 60.0,
        "pct70" => 70.0,
        "pct" => num(c.get("percent")),
        _ => return None,
    };
    if !(pct > 0.0 && pct <= 100.0) {
        return None;
    }
    installed_kwp(cfg).map(|k| math_round(k * 10.0 * pct))
}

/// Kleinere der beiden Grenzen; `None` = keine. `gridConnectionExportLimitW` 0 heißt „nicht eingetragen“.
pub fn export_limit_w(cfg: &Value) -> Option<f64> {
    let connection = crate::power_limits::get_power_limits(Some(cfg)).grid_connection_export_limit_w.value;
    let connection = Some(connection).filter(|w| w.is_finite() && *w > 0.0);
    match (connection, feed_in_cap_limit_w(cfg)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
