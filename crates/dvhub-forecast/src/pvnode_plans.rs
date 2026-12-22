//! pvnode-Tarife (Node `services/forecast/pvnode-plans.js`): Abrufabstand, Monatskontingent, Prognosetage, Nowcast,
//! Kalibrierung je Tarif; Überschreibungen aus `forecast.pvnode`.

use crate::js;
use serde_json::{Value, json};

/// Untergrenze für den Abrufabstand (nie schneller als 15 min).
pub const MIN_FETCH_FLOOR_MS: f64 = 15.0 * 60.0 * 1000.0;
pub const DEFAULT_PVNODE_PLAN: &str = "free";

/// Ein Tarif (Node `PVNODE_PLANS[key]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PvnodePlan {
    pub label: &'static str,
    pub fetch_interval_ms: f64,
    pub monthly_quota: f64,
    pub max_forecast_days: f64,
    pub nowcast: bool,
    pub calibration: bool,
}

pub const PVNODE_PLANS: [(&str, PvnodePlan); 4] = [
    (
        "free",
        PvnodePlan {
            label: "Free",
            fetch_interval_ms: 43_200_000.0,
            monthly_quota: 250.0,
            max_forecast_days: 2.0,
            nowcast: false,
            calibration: false,
        },
    ),
    (
        "light",
        PvnodePlan {
            label: "Light",
            fetch_interval_ms: 3_600_000.0,
            monthly_quota: 3000.0,
            max_forecast_days: 7.0,
            nowcast: false,
            calibration: false,
        },
    ),
    (
        "plus",
        PvnodePlan {
            label: "Plus",
            fetch_interval_ms: 900_000.0,
            monthly_quota: 3000.0,
            max_forecast_days: 7.0,
            nowcast: true,
            calibration: true,
        },
    ),
    (
        "enterprise",
        PvnodePlan {
            label: "Enterprise",
            fetch_interval_ms: 900_000.0,
            monthly_quota: 100_000.0,
            max_forecast_days: 7.0,
            nowcast: true,
            calibration: true,
        },
    ),
];

/// Schlüssel: Text klein geschrieben, wenn es ihn gibt; sonst `free` (auch für `__proto__`, `toString` …).
pub fn pvnode_plan_key(raw: Option<&Value>) -> &'static str {
    let lower = match raw {
        Some(Value::String(s)) => s.to_lowercase(),
        _ => String::new(),
    };
    PVNODE_PLANS.iter().find(|(k, _)| *k == lower).map_or(DEFAULT_PVNODE_PLAN, |(k, _)| k)
}

fn plan_of(key: &str) -> PvnodePlan {
    PVNODE_PLANS.iter().find(|(k, _)| *k == key).map(|(_, p)| *p).unwrap_or(PVNODE_PLANS[0].1)
}

/// Aufgelöster Tarif (Node `resolvePvnodePlan`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPlan {
    pub key: &'static str,
    pub plan: PvnodePlan,
}

impl ResolvedPlan {
    /// Node-Form `{key, label, fetchIntervalMs, monthlyQuota, maxForecastDays, nowcast, calibration}`.
    pub fn to_json(&self) -> Value {
        let mut v = plan_json(&self.plan);
        if let Value::Object(m) = &mut v {
            let mut out = serde_json::Map::new();
            out.insert("key".into(), json!(self.key));
            out.extend(std::mem::take(m));
            return Value::Object(out);
        }
        v
    }
}

fn plan_json(p: &PvnodePlan) -> Value {
    json!({
        "label": p.label,
        "fetchIntervalMs": js::jnum(p.fetch_interval_ms),
        "monthlyQuota": js::jnum(p.monthly_quota),
        "maxForecastDays": js::jnum(p.max_forecast_days),
        "nowcast": p.nowcast,
        "calibration": p.calibration,
    })
}

/// `pvnodePlanFor(raw)`.
pub fn pvnode_plan_for(raw: Option<&Value>) -> PvnodePlan {
    plan_of(pvnode_plan_key(raw))
}

/// `pvnodePlanFor(raw)` als JSON.
pub fn pvnode_plan_for_json(raw: Option<&Value>) -> Value {
    plan_json(&pvnode_plan_for(raw))
}

/// `resolvePvnodePlan(cfg)`: Tarif plus Überschreibungen (`fetchIntervalMs` > 0, nie unter 15 min;
/// `monthlyQuota` > 0).
pub fn resolve_pvnode_plan(cfg: &Value) -> ResolvedPlan {
    let ov = cfg.pointer("/forecast/pvnode");
    let key = pvnode_plan_key(js::get(ov, "plan"));
    let mut plan = plan_of(key);
    let ov = if js::truthy(ov) { ov } else { None };
    let ov_interval = js::number(js::get(ov, "fetchIntervalMs"));
    let interval = if ov_interval.is_finite() && ov_interval > 0.0 { ov_interval } else { plan.fetch_interval_ms };
    plan.fetch_interval_ms = MIN_FETCH_FLOOR_MS.max(interval);
    let ov_quota = js::number(js::get(ov, "monthlyQuota"));
    if ov_quota.is_finite() && ov_quota > 0.0 {
        plan.monthly_quota = ov_quota;
    }
    ResolvedPlan { key, plan }
}
