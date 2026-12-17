//! Leistungsregelung modulierender Heizstäbe (Node `services/devices/modulating-heater.js` @84694cce). Rein.
//!
//! Dem PV-Überschuss folgen; reicht er nicht, um das Ziel bis zur Frist zu erreichen, mit Mehrleistung hochfahren
//! (Deadline-Boost); nicht unter der Mindestleistung tröpfeln.

use crate::device_heater_load_reservation::js_round;
use dvhub_config::js::{num, to_number};
use serde_json::{Value, json};

fn opt(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        x => Some(to_number(x)),
    }
}

use dvhub_types::js::or_zero as or0;

/// Node `computeHeaterPowerW(args)` → `{powerW, reason}`. `now_fallback_ms` ersetzt `Date.now()`, wenn `nowMs` fehlt.
pub fn compute_heater_power_w(args: &Value, now_fallback_ms: f64) -> Value {
    let max = or0(to_number(args.get("maxPowerW"))).max(0.0);
    let min = or0(to_number(args.get("minPowerW"))).max(0.0).min(max);
    let surplus = or0(to_number(args.get("surplusW"))).max(0.0);
    let soc = opt(args.get("socPct"));
    let target = opt(args.get("targetPct"));
    let cap = opt(args.get("capacityWh"));
    let deadline = opt(args.get("deadlineMs"));
    let now = match or0(to_number(args.get("nowMs"))) {
        0.0 => now_fallback_ms,
        x => x,
    };
    if max <= 0.0 {
        return json!({"powerW": 0, "reason": "disabled"});
    }
    if let (Some(s), Some(t)) = (soc, target)
        && s >= t
    {
        return json!({"powerW": 0, "reason": "target_reached"});
    }
    let mut power = surplus.clamp(0.0, max);
    let mut reason = "surplus_follow";
    if let (Some(t), Some(s), Some(c), Some(d)) = (target, soc, cap, deadline)
        && c > 0.0
        && d > now
    {
        let need = ((t - s) / 100.0 * c).max(0.0);
        let left_h = (d - now) / 3_600_000.0;
        if need > 0.0 && left_h > 0.0 {
            let req = need / left_h;
            if req > power {
                power = req.max(power).min(max);
                reason = "deadline_boost";
            }
        }
    }
    if reason != "deadline_boost" && power > 0.0 && power < min {
        return json!({"powerW": 0, "reason": "below_min"});
    }
    json!({"powerW": num(js_round(power)), "reason": reason})
}

/// Node `expectedHeaterEnergyWh({socPct, targetPct, capacityWh})`.
pub fn expected_heater_energy_wh(args: &Value) -> f64 {
    let (Some(s), Some(t), Some(c)) = (opt(args.get("socPct")), opt(args.get("targetPct")), opt(args.get("capacityWh"))) else {
        return 0.0;
    };
    let x = (t - s) / 100.0 * c;
    // JS `Math.max(0, NaN)` ist NaN.
    if x.is_nan() { x } else { x.max(0.0) }
}
