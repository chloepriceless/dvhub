//! `services/optimizer/eos-forecast-bridge.js` @84694cce, **Teil 1**: die reinen Bausteine (Z. 93–738) – Reihen in
//! EOS-Rahmen, Auffüllen bis jetzt, lückenlose Preise, Einspeise-Basis, Raster-Filter, Prognose- und Steuerzeitraum,
//! Fristen-Verlängerung, Preisschwanz.
//!
//! `createEosForecastBridge` (push/pushOnce, SoC für den Lauf, Heizstab- und Netzspeicher-Reihen, Marktprämie) und
//! `collectPlanningDeadlines` (Abfahrt, planbare Geräte) liegen in [`crate::eos_push`] (`push_once`,
//! `collect_planning_deadlines`).
//!
//! Slots sind JSON-Objekte wie in Node (`{start, powerW}` bzw. `{start, ctKwh, estimated?}`); `Date.parse` nur für
//! Zeichenketten. Fernbetrieb gibt es seit 1.0.10 nicht mehr (`eosRemoteActive` = false).

use serde_json::{Map, Value, json};

use crate::jsv::{to_number, truthy};

pub const SLOT_MS_15MIN: i64 = 15 * 60_000;
/// Node `CONTROL_HORIZON_ABS_MAX_H`.
pub const CONTROL_HORIZON_ABS_MAX_H: f64 = 48.0;
/// Node `CONTROL_HORIZON_FORECAST_MAX_H`.
pub const CONTROL_HORIZON_FORECAST_MAX_H: f64 = 120.0;
/// Node `EOS_TAIL_HOURS`.
pub const EOS_TAIL_HOURS: f64 = 48.0;
/// Node `EOS_PREDICTION_HOURS_MAX`.
pub const EOS_PREDICTION_HOURS_MAX: f64 = 72.0;
/// Node `EOS_PREDICTION_HOURS_LIMIT`.
pub const EOS_PREDICTION_HOURS_LIMIT: f64 = 168.0;
/// Node `EOS_MIN_TAIL_HOURS`.
pub const EOS_MIN_TAIL_HOURS: f64 = 12.0;
/// Node `AUTO_CONTROL_MIN_HOURS`.
pub const AUTO_CONTROL_MIN_HOURS: f64 = 6.0;
/// Node `PRICE_FILL_MAX_MS`.
pub const PRICE_FILL_MAX_MS: f64 = EOS_PREDICTION_HOURS_LIMIT * 3_600_000.0;
/// Node `ASSUMED_EOS_RUN_MS`.
pub const ASSUMED_EOS_RUN_MS: f64 = 60.0 * 60_000.0;

/// `Date.parse(v)` für Zeichenketten, sonst NaN.
fn parse(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_str).and_then(crate::jsdate::date_parse).map_or(f64::NAN, |x| x as f64)
}

/// `new Date(v).getTime()`: Zahl bleibt Zahl, Zeichenkette wird gelesen.
fn date_of(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        _ => parse(v),
    }
}

fn iso(ms: f64) -> String {
    crate::jsv::iso(ms as i64)
}

fn arr(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Node `positiveInt(v)`.
use crate::eos_horizon_hint::positive_int;

/// Kleinster Abstand der sortierten Startzeiten, sonst 15 min.
fn step_of(starts: &[f64]) -> f64 {
    let mut step = f64::INFINITY;
    for w in starts.windows(2) {
        step = step.min(w[1] - w[0]);
    }
    if !step.is_finite() || step <= 0.0 { SLOT_MS_15MIN as f64 } else { step }
}

fn sorted_unique(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(f64::total_cmp);
    v.dedup();
    v
}

/// Node `slotsToTimeMap(slots)`; `None` = ein Start ist kein Datum (`toISOString` wirft).
pub fn slots_to_time_map(slots: &[Value]) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for s in slots {
        if !s.get("start").is_some_and(|x| truthy(Some(x))) {
            continue;
        }
        let p = s.get("powerW");
        if p.is_none_or(Value::is_null) {
            continue;
        }
        let v = to_number(p);
        if !v.is_finite() {
            continue;
        }
        let t = date_of(s.get("start"));
        if !t.is_finite() {
            return None;
        }
        out.insert(iso(t).replace(".000Z", "Z"), crate::jsv::num(v));
    }
    Some(out)
}

/// Node `buildDataFrameBody(columnKey, slots, tz)`.
pub fn build_data_frame_body(column: &str, slots: &[Value], tz: &str) -> Option<Value> {
    let map = slots_to_time_map(slots)?;
    let data: Map<String, Value> = map.into_iter().map(|(k, v)| (k, json!({ column: v }))).collect();
    Some(json!({"data": data, "dtypes": {column: "float64"}, "tz": tz, "datetime_columns": []}))
}

/// Node `contiguousPriceEndMs(slots, nowMs)`: Ende der lückenlosen Preise ab jetzt, sonst −∞.
pub fn contiguous_price_end_ms(slots: &[Value], now_ms: f64) -> f64 {
    let starts = sorted_unique(
        slots
            .iter()
            .filter(|s| truthy(Some(s)) && to_number(s.get("ctKwh")).is_finite())
            .map(|s| parse(s.get("start")))
            .filter(|t| t.is_finite())
            .collect(),
    );
    let step = step_of(&starts);
    let mut end = f64::NEG_INFINITY;
    for t in starts {
        if t + step <= now_ms {
            continue;
        }
        if !end.is_finite() {
            if t > now_ms {
                break;
            }
            end = t + step;
            continue;
        }
        if t > end {
            break;
        }
        end = end.max(t + step);
    }
    end
}

/// `{...first, start: iso, padded: true}`.
fn padded(first: &Value, t: f64) -> Value {
    let mut m = first.as_object().cloned().unwrap_or_default();
    m.insert("start".into(), json!(iso(t)));
    m.insert("padded".into(), json!(true));
    Value::Object(m)
}

/// Node `padSeriesBackToNow(slots, nowMs)`.
pub fn pad_series_back_to_now(slots: &[Value], now_ms: f64) -> Vec<Value> {
    let list: Vec<&Value> = slots.iter().filter(|s| parse(s.get("start")).is_finite()).collect();
    if list.is_empty() {
        return slots.to_vec();
    }
    let starts = sorted_unique(list.iter().map(|s| parse(s.get("start"))).collect());
    let step = step_of(&starts);
    let first = list.iter().find(|s| parse(s.get("start")) == starts[0]).copied().unwrap_or(&Value::Null);
    if starts[0] <= now_ms {
        return slots.to_vec();
    }
    let mut pad = Vec::new();
    let mut t = starts[0] - step;
    loop {
        pad.push(padded(first, t));
        if t <= now_ms {
            break;
        }
        t -= step;
    }
    pad.reverse();
    pad.extend(slots.iter().cloned());
    pad
}

/// Node `padSlotsBackToNow(slots, nowMs, {padHours})`.
pub fn pad_slots_back_to_now(slots: &[Value], now_ms: f64, pad_hours: f64) -> Vec<Value> {
    const HOUR: f64 = 3_600_000.0;
    let Some(first) = slots.first() else { return Vec::new() };
    let v = first.get("start").filter(|x| !x.is_null()).or_else(|| first.get("ts"));
    let first_ms = date_of(v);
    if !first_ms.is_finite() {
        return slots.to_vec();
    }
    let target = (now_ms / HOUR).floor() * HOUR - pad_hours * HOUR;
    let mut pad = Vec::new();
    let mut t = first_ms - HOUR;
    while t >= target {
        pad.push(padded(first, t));
        t -= HOUR;
    }
    if pad.is_empty() {
        return slots.to_vec();
    }
    pad.reverse();
    pad.extend(slots.iter().cloned());
    pad
}

/// Node `expandHourlyToQuarterHourly(hourlySlots)`; `None` = Start ist kein Datum (wirft).
pub fn expand_hourly_to_quarter_hourly(slots: &[Value]) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    for s in slots {
        if !s.get("start").is_some_and(|x| truthy(Some(x))) {
            continue;
        }
        let base = date_of(s.get("start"));
        for q in 0..4 {
            let t = base + (q * SLOT_MS_15MIN) as f64;
            if !t.is_finite() {
                return None;
            }
            let mut m = Map::new();
            m.insert("start".into(), json!(iso(t)));
            m.insert("powerW".into(), s.get("powerW").cloned().unwrap_or(Value::Null));
            out.push(Value::Object(m));
        }
    }
    Some(out)
}

/// Node `priceSlotsToEosFormat(slots)`: ct/kWh → €/Wh im Feld `powerW`.
pub fn price_slots_to_eos_format(slots: &[Value]) -> Vec<Value> {
    slots
        .iter()
        .filter(|s| s.get("start").is_some_and(|x| truthy(Some(x))) && to_number(s.get("ctKwh")).is_finite())
        .map(|s| json!({"start": s["start"], "powerW": crate::jsv::num(to_number(s.get("ctKwh")) / 100.0 / 1000.0)}))
        .collect()
}

/// Feste Vergütung (ct/kWh), Standard 7,78.
fn fixed_feed_in_ct(tariff: Option<&Value>) -> f64 {
    let c = to_number(tariff.and_then(|t| t.get("feedInCtKwh")));
    if c.is_finite() { c } else { 7.78 }
}

/// Node `fixedFeedInSlots(priceSlotsCt, tariff)`.
pub fn fixed_feed_in_slots(price_slots_ct: &[Value], tariff: Option<&Value>) -> Vec<Value> {
    let fixed = fixed_feed_in_ct(tariff);
    price_slots_ct
        .iter()
        .filter(|s| truthy(Some(s)) && s.get("start").is_some_and(|x| truthy(Some(x))))
        .map(|s| {
            let spot = to_number(s.get("ctKwh"));
            let ct = if spot.is_finite() && spot < 0.0 { 0.0 } else { fixed };
            let mut m = Map::new();
            m.insert("start".into(), s["start"].clone());
            m.insert("powerW".into(), crate::jsv::num(ct / 100.0 / 1000.0));
            if truthy(s.get("estimated")) {
                m.insert("estimated".into(), json!(true));
            }
            Value::Object(m)
        })
        .collect()
}

/// Node `eosFeedInBasis(cfg)`: `fixed` | `spot` | `spot_premium`.
pub fn eos_feed_in_basis(cfg: &Value) -> &'static str {
    let tariff = crate::jsv::at(Some(cfg), &["optimizer", "tariff"]);
    let mode = tariff.and_then(|t| t.get("feedInMode")).filter(|m| truthy(Some(m)));
    let mode = mode.map_or_else(|| "fixed".to_string(), |m| crate::jsv::to_js_string(Some(m)));
    if mode.to_lowercase() != "spot" {
        return "fixed";
    }
    if tariff.and_then(|t| t.get("feedInIncludeMarketPremium")) == Some(&Value::Bool(true)) { "spot_premium" } else { "spot" }
}

/// Node `eosPlanFeedInBasis(opt, cfg, planGeneratedMs, runMs)`.
pub fn eos_plan_feed_in_basis(opt: Option<&Value>, cfg: &Value, plan_generated_ms: f64, run_ms: f64) -> Value {
    let strip = |b: Option<&Value>| -> Value {
        match b.filter(|b| truthy(Some(b))) {
            None => Value::Null,
            Some(b) => {
                let mut m = Map::new();
                if let Some(f) = b.get("feedIn") {
                    m.insert("feedIn".into(), f.clone());
                }
                if let Some(c) = b.get("fixedCtKwh") {
                    m.insert("fixedCtKwh".into(), c.clone());
                }
                Value::Object(m)
            }
        }
    };
    let cur = opt.and_then(|o| o.get("eosFeedInBasis")).filter(|c| truthy(Some(c)));
    let Some(cur) = cur else {
        let feed_in = eos_feed_in_basis(cfg);
        return if feed_in == "fixed" {
            json!({"feedIn": feed_in, "fixedCtKwh": crate::jsv::num(fixed_feed_in_ct(crate::jsv::at(Some(cfg), &["optimizer", "tariff"])))})
        } else {
            json!({"feedIn": feed_in})
        };
    };
    if !plan_generated_ms.is_finite() {
        return strip(Some(cur));
    }
    let plan_start = plan_generated_ms - if run_ms > 0.0 { run_ms } else { ASSUMED_EOS_RUN_MS };
    let held_at = |b: Option<&Value>| {
        b.filter(|b| truthy(Some(b))).is_some_and(|b| {
            let since = to_number(b.get("since"));
            // JS `!(b.since > 0)`: NaN zählt als „nicht größer“.
            since.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || since <= plan_start
        })
    };
    if held_at(Some(cur)) {
        return strip(Some(cur));
    }
    if to_number(cur.get("since")) < plan_generated_ms {
        return Value::Null;
    }
    let prev = opt.and_then(|o| o.get("eosFeedInBasisPrev"));
    if held_at(prev) { strip(prev) } else { Value::Null }
}

/// Node `keepOnGridSlots(slots, slotMs)`: nur Stempel auf dem Raster.
pub fn keep_on_grid_slots(slots: &[Value], slot_ms: i64) -> Vec<Value> {
    slots
        .iter()
        .filter(|s| {
            let v = s.get("start").filter(|x| !x.is_null()).or_else(|| s.get("ts"));
            let ms = parse(v);
            ms.is_finite() && (ms as i64) % slot_ms == 0
        })
        .cloned()
        .collect()
}

/// Node `controlHorizonMode(cfg)`: `full` | `cap` | `auto` | `forecast`.
pub fn control_horizon_mode(cfg: &Value) -> &'static str {
    let v = crate::jsv::at(Some(cfg), &["optimizer", "eosControlHorizonMaxHours"]);
    let t = match v {
        None => "undefined".to_string(),
        Some(v) => crate::jsv::to_js_string(Some(v)),
    };
    match t.trim().to_lowercase().as_str() {
        "auto" => "auto",
        "forecast" => "forecast",
        _ if positive_int(v).is_some() => "cap",
        _ => "full",
    }
}

/// Node `resolveEosPredictionHours(cfg)`.
pub fn resolve_eos_prediction_hours(cfg: &Value) -> f64 {
    if let Some(fixed) = positive_int(crate::jsv::at(Some(cfg), &["optimizer", "eosPredictionHours"])) {
        return fixed.min(EOS_PREDICTION_HOURS_LIMIT);
    }
    if control_horizon_mode(cfg) == "forecast" {
        return EOS_PREDICTION_HOURS_LIMIT;
    }
    let ctrl = positive_int(crate::jsv::at(Some(cfg), &["optimizer", "eosControlHorizonMaxHours"]))
        .unwrap_or(CONTROL_HORIZON_ABS_MAX_H)
        .min(CONTROL_HORIZON_ABS_MAX_H);
    (ctrl + EOS_TAIL_HOURS).min(EOS_PREDICTION_HOURS_MAX)
}

/// Node `resolveControlHorizonMaxHours(cfg)`.
pub fn resolve_control_horizon_max_hours(cfg: &Value) -> f64 {
    let user = positive_int(crate::jsv::at(Some(cfg), &["optimizer", "eosControlHorizonMaxHours"]));
    let with_tail = (resolve_eos_prediction_hours(cfg) - EOS_MIN_TAIL_HOURS).max(1.0);
    if control_horizon_mode(cfg) == "forecast" {
        return CONTROL_HORIZON_FORECAST_MAX_H.min(with_tail);
    }
    user.unwrap_or(CONTROL_HORIZON_ABS_MAX_H).min(CONTROL_HORIZON_ABS_MAX_H).min(with_tail)
}

/// Node `computeControlHorizonHours(slotLists, nowMs, {slotMs, maxHours})`; `None` = null.
pub fn compute_control_horizon_hours(lists: &[&[Value]], now_ms: f64, slot_ms: f64, max_hours: f64) -> Option<f64> {
    let mut covered = f64::INFINITY;
    let mut any = false;
    for list in lists {
        let starts = sorted_unique(
            list.iter()
                .filter(|s| truthy(Some(s)) && to_number(s.get("powerW")).is_finite())
                .map(|s| parse(s.get("start")))
                .filter(|t| t.is_finite())
                .collect(),
        );
        if starts.is_empty() {
            continue;
        }
        let mut step = slot_ms;
        for i in 1..starts.len() {
            let d = starts[i] - starts[i - 1];
            if d > 0.0 && (i == 1 || d < step) {
                step = d;
            }
        }
        let mut end: Option<f64> = None;
        for &t in &starts {
            if t + step <= now_ms {
                continue;
            }
            match end {
                None => {
                    if t > now_ms {
                        break;
                    }
                    end = Some(t + step);
                }
                Some(e) => {
                    if t > e {
                        break;
                    }
                    end = Some(e.max(t + step));
                }
            }
        }
        let e = end?;
        any = true;
        covered = covered.min(e);
    }
    if !any {
        return None;
    }
    let hours = ((covered - now_ms - slot_ms) / 3_600_000.0).floor();
    Some(1.0_f64.max(max_hours.min(hours)))
}

/// Node `extendIntoForecast(decision, {fullHours, estimatedFrom})`.
pub fn extend_into_forecast(decision: &Value, full_hours: Option<f64>, estimated_from: Option<&Value>) -> Value {
    let est = estimated_from.filter(|e| truthy(Some(e)));
    let hours = decision.get("hours").filter(|h| !h.is_null());
    let (Some(h), Some(est)) = (hours, est) else { return decision.clone() };
    if decision.get("mode").and_then(Value::as_str) != Some("forecast") {
        return decision.clone();
    }
    let Some(full) = full_hours.filter(|f| f.is_finite()) else { return decision.clone() };
    if full <= to_number(Some(h)) {
        return decision.clone();
    }
    let mut d = decision.as_object().cloned().unwrap_or_default();
    d.insert("hours".into(), crate::jsv::num(full));
    d.insert("reason".into(), json!("price_forecast"));
    d.insert("estimatedFrom".into(), est.clone());
    Value::Object(d)
}

/// Eine Frist (Node `collectPlanningDeadlines`).
#[derive(Debug, Clone, PartialEq)]
pub struct Deadline {
    pub kind: String,
    pub id: Option<String>,
    pub at_ms: f64,
}

/// Node `decideControlHorizon({realHours, mode, deadlines, windowStartMs})`.
pub fn decide_control_horizon(real_hours: Option<f64>, mode: &str, deadlines: &[Deadline], window_start_ms: f64) -> Value {
    let rh = real_hours.map_or(Value::Null, crate::jsv::num);
    let mut base = json!({"hours": rh, "realHours": rh, "mode": mode, "reason": if real_hours.is_none() { Value::Null } else { json!("prices") }, "deadline": null});
    let Some(real) = real_hours else { return base };
    if mode != "auto" {
        return base;
    }
    let mut latest: Option<&Deadline> = None;
    for d in deadlines {
        if d.at_ms.is_finite() && d.at_ms > window_start_ms && latest.is_none_or(|l| d.at_ms > l.at_ms) {
            latest = Some(d);
        }
    }
    let to_deadline = latest.map_or(0.0, |l| ((l.at_ms - window_start_ms) / 3_600_000.0).ceil());
    let want = AUTO_CONTROL_MIN_HOURS.max(to_deadline);
    let hours = real.min(want);
    let reason = if want > real {
        "prices"
    } else if to_deadline > AUTO_CONTROL_MIN_HOURS {
        "deadline"
    } else {
        "min"
    };
    let deadline = match latest {
        Some(l) if reason != "min" => {
            let mut m = Map::new();
            m.insert("kind".into(), json!(l.kind));
            m.insert("at".into(), json!(iso(l.at_ms)));
            if let Some(id) = l.id.as_ref().filter(|i| !i.is_empty()) {
                m.insert("id".into(), json!(id));
            }
            Value::Object(m)
        }
        _ => Value::Null,
    };
    base["hours"] = crate::jsv::num(hours);
    base["reason"] = json!(reason);
    base["deadline"] = deadline;
    base
}

/// Eingaben von Node `extendForEvDeadline`.
pub struct EvDeadlineInput<'a> {
    pub ev_at_ms: Option<f64>,
    pub full_hours: Option<f64>,
    pub window_start_ms: f64,
    pub real_covered_end_ms: Option<f64>,
    pub estimated_from: Option<&'a Value>,
}

/// Node `extendForEvDeadline(decision, …)`.
pub fn extend_for_ev_deadline(decision: &Value, p: &EvDeadlineInput<'_>) -> Value {
    let hours = decision.get("hours").filter(|h| !h.is_null());
    let est = p.estimated_from.filter(|e| truthy(Some(e)));
    let (Some(h), Some(ev_at), Some(est)) = (hours, p.ev_at_ms.filter(|x| x.is_finite()), est) else { return decision.clone() };
    let Some(real_end) = p.real_covered_end_ms.filter(|x| x.is_finite()) else { return decision.clone() };
    if ev_at <= real_end {
        return decision.clone();
    }
    let cur = to_number(Some(h));
    let Some(full) = p.full_hours.filter(|f| f.is_finite() && *f > cur) else { return decision.clone() };
    let to_departure = ((ev_at - p.window_start_ms) / 3_600_000.0).ceil();
    let hours = to_departure.min(full);
    if hours <= cur {
        return decision.clone();
    }
    let mut d = decision.as_object().cloned().unwrap_or_default();
    d.insert("hours".into(), crate::jsv::num(hours));
    d.insert("reason".into(), json!("ev_deadline"));
    d.insert("deadline".into(), json!({"kind": "ev", "at": iso(ev_at)}));
    d.insert("estimatedFrom".into(), est.clone());
    d.insert("deadlineCovered".into(), json!(hours >= to_departure));
    Value::Object(d)
}

/// Node `resolveEosTailHours(cfg)`: `None` = EOS-Standard lassen.
pub fn resolve_eos_tail_hours(cfg: &Value) -> Option<f64> {
    let p = resolve_eos_prediction_hours(cfg);
    (p > EOS_PREDICTION_HOURS_MAX).then_some(p)
}

/// Node `priceFillUntilMs(pvSlots, loadSlots, nowMs, maxMs)`.
pub fn price_fill_until_ms(pv: &[Value], load: &[Value], now_ms: f64, max_ms: f64) -> f64 {
    let mut end = f64::NEG_INFINITY;
    for (list, step) in [(pv, SLOT_MS_15MIN as f64), (load, 3_600_000.0)] {
        for s in list {
            let ms = parse(s.get("start"));
            if ms.is_finite() && to_number(s.get("powerW")).is_finite() {
                end = end.max(ms + step);
            }
        }
    }
    if !end.is_finite() {
        end = now_ms + 48.0 * 3_600_000.0;
    }
    end.min(now_ms + max_ms.min(PRICE_FILL_MAX_MS))
}

/// Hilfe für Aufrufer mit `Value`-Listen.
pub fn slots_of(v: Option<&Value>) -> &[Value] {
    arr(v)
}
