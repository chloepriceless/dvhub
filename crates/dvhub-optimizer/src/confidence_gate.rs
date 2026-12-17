//! Konfidenz-Anpassung der Planer-Parameter (Node `services/optimizer/confidence-gate.js` @84694cce, D-10):
//! unter 0,5 ganz vorsichtig, über 0,7 ganz wie eingestellt, dazwischen linear.

use crate::jsv::{max, min, num};
use serde_json::{Value, json};

/// `lerp(a, b, t)`.
pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Grundwerte aus der Config (`baseParams`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BaseParams {
    pub min_soc_pct: f64,
    pub max_soc_pct: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
}

/// Ergebnis von [`apply_confidence_gating`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gate {
    pub min_soc_pct: f64,
    pub max_discharge_w: f64,
    pub allow_sell: bool,
    pub charge_window_multiplier: f64,
}

impl Gate {
    pub fn to_json(&self) -> Value {
        json!({
            "minSocPct": num(self.min_soc_pct), "maxDischargeW": num(self.max_discharge_w),
            "allowSell": self.allow_sell, "chargeWindowMultiplier": num(self.charge_window_multiplier),
        })
    }
}

/// `applyConfidenceGating(baseParams, confidence)`.
pub fn apply_confidence_gating(base: &BaseParams, confidence: f64) -> Gate {
    let t = max(0.0, min(1.0, (confidence - 0.5) / 0.2));
    Gate {
        min_soc_pct: lerp(30.0, base.min_soc_pct, t),
        max_discharge_w: lerp(base.max_discharge_w * 0.6, base.max_discharge_w, t),
        allow_sell: t > 0.3,
        charge_window_multiplier: lerp(0.7, 1.0, t),
    }
}
