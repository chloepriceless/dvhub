//! Optimierer-Ausgabe → Zeitplan-Regeln (Node `services/optimizer/schedule-builder.js` @84694cce).
//!
//! Die fertigen Regeln (`source: forecast_optimizer`, `displayTone: blue`) gehen über den Bus-Befehl
//! `plan_rules_replace` an den Regeltakt (`dvhub-kern`); siehe [`crate::optimizer`].

use crate::jsv::{num, round, to_number};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// Regel-Quelle der Optimierer-Regeln.
pub const OPTIMIZER_RULE_SOURCE: &str = "forecast_optimizer";

/// `HH:MM` der Ortszeit (Node `formatHHMM` über `Intl.DateTimeFormat('en-GB', {hourCycle: 'h23'})`).
/// Ungültiger Zeitpunkt: Node wirft `RangeError: Invalid time value` → `Err`.
pub fn format_hhmm(ts_ms: f64, timezone: &str) -> Result<String, String> {
    if !ts_ms.is_finite() || ts_ms.abs() > 8.64e15 {
        return Err("RangeError: Invalid time value".into());
    }
    let ms = ts_ms.trunc() as i64;
    let local = ms + crate::tz::offset_ms(ms, timezone);
    let minute = local.div_euclid(60_000).rem_euclid(1440);
    Ok(format!("{:02}:{:02}", minute / 60, minute % 60))
}

/// `new Date(v).getTime()` für einen JSON-Wert: Zahl = ms, Text = `Date.parse`, `null` = 0, Wahrheitswert = 0/1,
/// fehlt = NaN.
pub fn date_value(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(t)) => crate::jsdate::date_parse(t).map_or(f64::NAN, |x| x as f64),
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => f64::NAN,
    }
}

/// Eingaben von Node `buildScheduleRules`.
pub struct RuleInput<'a> {
    pub slots: &'a [Value],
    pub source: &'a str,
    pub optimizer: &'a str,
    /// `getCfg().schedule.timezone || 'Europe/Berlin'`.
    pub timezone: &'a str,
    /// Nur EOS: wann der Plan zuletzt gültig war (plan-age.js).
    pub plan_at: Option<f64>,
}

/// Zeitzone aus der Konfig wie Node (`cfg.schedule.timezone || 'Europe/Berlin'`).
pub fn timezone_of(cfg: &Value) -> String {
    match cfg.get("schedule").and_then(|s| s.get("timezone")) {
        Some(v) if crate::jsv::truthy(Some(v)) => crate::jsv::to_js_string(Some(v)),
        _ => crate::tz::BERLIN.to_string(),
    }
}

fn copy(m: &mut Map<String, Value>, key: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(key.to_string(), v.clone());
    }
}

/// Node `buildScheduleRules`: je Slot eine Regel (`gridSetpointW` oder `dcExportMode`). Ein Slot ohne gültige Zeit
/// lässt Node werfen – dann gibt es keine Regeln (`Err`).
pub fn build_schedule_rules(p: &RuleInput<'_>) -> Result<Vec<Value>, String> {
    p.slots
        .iter()
        .enumerate()
        .map(|(index, slot)| {
            let ts = slot.get("ts");
            let end = slot.get("endTs");
            let mut base = Map::new();
            base.insert("id".into(), json!(format!("opt-{}-{index}", crate::jsv::to_js_string(ts))));
            base.insert("enabled".into(), json!(true));
            base.insert("start".into(), json!(format_hhmm(date_value(ts), p.timezone)?));
            base.insert("end".into(), json!(format_hhmm(date_value(end), p.timezone)?));
            copy(&mut base, "slotTs", ts);
            copy(&mut base, "slotEndTs", end);
            base.insert("source".into(), json!(p.source));
            base.insert("autoManaged".into(), json!(true));
            base.insert("displayTone".into(), json!("blue"));
            copy(&mut base, "confidence", slot.get("confidence"));
            base.insert("optimizer".into(), json!(p.optimizer));
            if p.optimizer == "eos"
                && let Some(at) = p.plan_at.filter(|x| x.is_finite())
            {
                base.insert("planAt".into(), num(at));
            }
            if slot.get("lever").and_then(Value::as_str) == Some("dcExportMode") {
                base.insert("target".into(), json!("dcExportMode"));
                base.insert("value".into(), json!(1));
                copy(&mut base, "pvStretch", slot.get("pvStretch"));
                let reserve = to_number(slot.get("chargeReserveW"));
                if reserve > 0.0 {
                    base.insert("chargeReserveW".into(), num(round(reserve)));
                }
                if let Some(t) = crate::jsv::fin(slot.get("targetSocPct")) {
                    base.insert("targetSocPct".into(), num(t));
                }
                return Ok(Value::Object(base));
            }
            base.insert("target".into(), json!("gridSetpointW"));
            copy(&mut base, "value", slot.get("powerW"));
            if crate::jsv::truthy(slot.get("closedLoopExport")) {
                base.insert("closedLoopExport".into(), json!(true));
                copy(&mut base, "batteryShareW", slot.get("batteryShareW"));
                copy(&mut base, "minSocPct", slot.get("minSocPct"));
            }
            if crate::jsv::truthy(slot.get("closedLoopHold")) {
                base.insert("closedLoopHold".into(), json!(true));
                base.insert("evPlanned".into(), json!(slot.get("evPlanned") == Some(&Value::Bool(true))));
                copy(&mut base, "reserveHold", slot.get("reserveHold"));
            }
            if let Some(t) = crate::jsv::fin(slot.get("peakShavingThresholdW")) {
                base.insert("peakShavingThresholdW".into(), num(t));
            }
            Ok(Value::Object(base))
        })
        .collect()
}

/// Optimierer-Regel? (Quelle oder `opt-`-Kennung; Node `isForecastOptimizerRule`)
pub fn is_forecast_optimizer_rule(rule: Option<&Value>) -> bool {
    let Some(r) = rule.filter(|r| r.is_object()) else { return false };
    r.get("source").and_then(Value::as_str) == Some(OPTIMIZER_RULE_SOURCE)
        || r.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("opt-"))
}

fn slot_key(r: &Value) -> String {
    format!("{}|{}", crate::jsv::to_js_string(r.get("slotTs")), crate::jsv::to_js_string(r.get("target")))
}

/// Alte Optimierer-Regeln durch neue ersetzen, neue zuerst; vom Bediener abgeschaltete Slots bleiben aus
/// (Schlüssel `slotTs|target`; Node `insertOptimizerRules`).
pub fn insert_optimizer_rules(state_rules: &[Value], new_rules: &[Value], source: &str) -> Vec<Value> {
    let is_source = |r: &Value| r.get("source").and_then(Value::as_str) == Some(source);
    let disabled: HashSet<String> = state_rules
        .iter()
        .filter(|r| is_source(r) && r.get("enabled") == Some(&Value::Bool(false)) && to_number(r.get("slotTs")).is_finite())
        .map(slot_key)
        .collect();
    let mut out: Vec<Value> = new_rules
        .iter()
        .map(|r| {
            if !disabled.is_empty() && disabled.contains(&slot_key(r)) {
                let mut c = r.clone();
                if let Value::Object(m) = &mut c {
                    m.insert("enabled".into(), json!(false));
                }
                c
            } else {
                r.clone()
            }
        })
        .collect();
    out.extend(state_rules.iter().filter(|r| !is_source(r)).cloned());
    out
}

/// Akku-Leistungs-Slots des internen Planers → Netz-Sollwert-Slots, Eigenverbrauch fällt weg
/// (Node `optimizerSlotsToGridSetpoints`).
pub fn optimizer_slots_to_grid_setpoints(slots: Option<&Value>, pv: Option<&Value>, load: Option<&Value>, band_w: f64) -> Vec<Value> {
    let Some(slots) = slots.and_then(Value::as_array) else { return Vec::new() };
    let find_at = |arr: Option<&Value>, ts: Option<&Value>| -> f64 {
        let t = to_number(ts);
        let hit =
            arr.and_then(Value::as_array).and_then(|a| a.iter().find(|s| to_number(s.get("ts")) <= t && to_number(s.get("endTs")) > t));
        let w = to_number(hit.and_then(|s| s.get("powerW")));
        if w.is_nan() { 0.0 } else { w }
    };
    let mut out = Vec::new();
    for slot in slots {
        if !crate::jsv::truthy(Some(slot)) {
            continue;
        }
        let battery = to_number(slot.get("powerW"));
        let battery = if battery.is_nan() { 0.0 } else { battery };
        let grid = round(find_at(load, slot.get("ts")) - find_at(pv, slot.get("ts")) + battery);
        if grid.abs() <= band_w {
            continue;
        }
        let mut s = slot.as_object().cloned().unwrap_or_default();
        s.insert("powerW".into(), num(grid));
        out.push(Value::Object(s));
    }
    out
}
