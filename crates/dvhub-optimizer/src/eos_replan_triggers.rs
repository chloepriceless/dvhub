//! Neuplanung außer der Reihe (Node `services/optimizer/eos-replan-triggers.js` @84694cce).
//!
//! Bei einem EOS-Takt über 15 min lohnen Läufe außer der Reihe: neue Preise (`eos_forecast_push`) und
//! ein davongelaufener Ladestand.

use crate::jsv::{date_parse, fin, num, round, to_number};
use serde_json::{Value, json};

pub const SOC_DRIFT_THRESHOLD_PCT: f64 = 10.0;
pub const SOC_DRIFT_MIN_PLAN_AGE_MS: f64 = 15.0 * 60_000.0;

/// Takt über 15 min? (Node `sparseEosCadence`)
pub fn sparse_eos_cadence(interval_sec: Option<&Value>) -> bool {
    to_number(interval_sec) > 900.0
}

fn soc_of(row: &Value) -> Option<&Value> {
    match row.get("eosSocPct") {
        None | Some(Value::Null) => row.get("socPct"),
        v => v,
    }
}

/// Ladestand laut Plan zum Zeitpunkt `now_ms`, linear zwischen zwei Slots (Node `expectedSocPctAt`).
pub fn expected_soc_pct_at(rows: Option<&Value>, now_ms: f64) -> Option<f64> {
    let rows = rows?.as_array()?;
    for i in 0..rows.len().saturating_sub(1) {
        let a = date_parse(rows[i].get("ts_utc")).map(|x| x as f64);
        let b = date_parse(rows[i + 1].get("ts_utc")).map(|x| x as f64);
        let (Some(a), Some(b)) = (a, b) else { continue };
        if !(now_ms >= a && now_ms < b) {
            continue;
        }
        let (Some(sa), Some(sb)) = (fin(soc_of(&rows[i])), fin(soc_of(&rows[i + 1]))) else { return None };
        return Some(round((sa + ((sb - sa) * (now_ms - a)) / (b - a)) * 10.0) / 10.0);
    }
    None
}

/// Soll EOS wegen eines davongelaufenen Ladestands neu rechnen? (Node `socDriftReplan`)
pub fn soc_drift_replan(
    solution: Option<&Value>,
    live_soc_pct: Option<&Value>,
    now_ms: f64,
    interval_sec: Option<&Value>,
    threshold_pct: f64,
    min_plan_age_ms: f64,
) -> Value {
    let none = json!({"replan": false, "expectedPct": null, "livePct": null, "deltaPct": null});
    let solution = solution.filter(|s| crate::jsv::truthy(Some(s)));
    let (Some(solution), Some(live)) = (solution, fin(live_soc_pct)) else { return none };
    if !sparse_eos_cadence(interval_sec) {
        return none;
    }
    let Some(generated) = date_parse(solution.get("generatedAt")).map(|x| x as f64) else { return none };
    if now_ms - generated < min_plan_age_ms {
        return none;
    }
    let Some(expected) = expected_soc_pct_at(solution.get("rows"), now_ms) else { return none };
    let delta = round((live - expected) * 10.0) / 10.0;
    json!({"replan": delta.abs() >= threshold_pct, "expectedPct": num(expected), "livePct": num(live), "deltaPct": num(delta)})
}
