//! Alter eines gemerkten EOS-Plans (Node `services/optimizer/plan-age.js` @84694cce).
//!
//! Die Marke `{ageMs, mono}` hängt an Regeln aus einem gemerkten Plan (`_stored`); `dvhub-kern` liest `ageMs`
//! (`dvhub-kern` `plan_rule_age_state`). `mono` ist hier die monotone Zeit in ms seit dem Start des Dienstes
//! (Node `monoNow()`), nicht die Wanduhr.

use serde_json::{Value, json};

/// Node `PLAN_FUTURE_TOLERANCE_MS`.
pub const PLAN_FUTURE_TOLERANCE_MS: f64 = 5.0 * 60_000.0;

/// Node `eosPlanKeepMs(cfg)`: `optimizer.eosPlanKeepHours` (≥ 0), sonst 12 h.
pub fn eos_plan_keep_ms(cfg: &Value) -> f64 {
    let h = crate::jsv::to_number(cfg.pointer("/optimizer/eosPlanKeepHours"));
    (if h.is_finite() && h >= 0.0 { h } else { 12.0 }) * 3_600_000.0
}

/// Node `storedPlanMark(planAt, nowMs, monoMs)`.
pub fn stored_plan_mark(plan_at: f64, now_ms: f64, mono_ms: f64) -> Value {
    let age = if plan_at.is_finite() { (now_ms - plan_at).max(0.0) } else { 0.0 };
    json!({"ageMs": age, "mono": mono_ms})
}

/// Node `storedPlanState(planAt, mark, keepMs, nowMs, monoMs)`: `unknown`, `expired`, `future` oder `ok`.
pub fn stored_plan_state(plan_at: f64, mark: Option<&Value>, keep_ms: f64, now_ms: f64, mono_ms: f64) -> &'static str {
    if !plan_at.is_finite() {
        return "unknown";
    }
    if keep_ms.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return "expired";
    }
    let wall_age = now_ms - plan_at;
    let mono_age = mark.map_or(0.0, |m| crate::jsv::to_number(m.get("ageMs")) + (mono_ms - crate::jsv::to_number(m.get("mono"))));
    if crate::jsv::max(wall_age, mono_age) > keep_ms {
        return "expired";
    }
    if wall_age < -PLAN_FUTURE_TOLERANCE_MS { "future" } else { "ok" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alter_aus_wand_und_monotoner_uhr() {
        let keep = eos_plan_keep_ms(&json!({}));
        assert_eq!(keep, 12.0 * 3_600_000.0);
        assert_eq!(eos_plan_keep_ms(&json!({"optimizer": {"eosPlanKeepHours": 0}})), 0.0);
        let mark = stored_plan_mark(1_000.0, 61_000.0, 5_000.0);
        assert_eq!(mark, json!({"ageMs": 60_000.0, "mono": 5_000.0}));
        assert_eq!(stored_plan_state(1_000.0, Some(&mark), keep, 61_000.0, 5_000.0), "ok");
        // Wanduhr springt zurück, die monotone Uhr läuft weiter: trotzdem abgelaufen.
        assert_eq!(stored_plan_state(1_000.0, Some(&mark), keep, 61_000.0, 5_000.0 + keep), "expired");
        assert_eq!(stored_plan_state(1_000.0, None, keep, 1_000.0 + keep + 1.0, 0.0), "expired");
        assert_eq!(stored_plan_state(1_000.0, None, keep, 1_000.0 - PLAN_FUTURE_TOLERANCE_MS - 1.0, 0.0), "future");
        assert_eq!(stored_plan_state(f64::NAN, None, keep, 0.0, 0.0), "unknown");
        assert_eq!(stored_plan_state(1_000.0, None, 0.0, 1_000.0, 0.0), "expired");
    }
}
