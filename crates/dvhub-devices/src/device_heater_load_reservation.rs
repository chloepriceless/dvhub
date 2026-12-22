//! Erwarteter Heizstab-Verbrauch in der Lastprognose für EOS (Node `services/devices/heater-load-reservation.js`
//! @84694cce). Rein (keine I/O).
//!
//! Je Kalendertag höchstens die Speicherenergie (`capacityWh`, heute abzüglich der schon gelieferten), nur in Stunden
//! mit erwartetem PV-Überschuss, je Stunde höchstens der Überschuss und `maxPowerW`, zuerst die Stunden mit dem
//! niedrigsten Einspeisewert, bei Gleichstand die mit dem meisten Überschuss.

use dvhub_config::js::{num, to_number};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;

const HOUR_MS: f64 = 3_600_000.0;

/// JS `Math.round`.
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Node `toMs(v)`: Zahl → Zahl, sonst `Date.parse(String(v))`.
pub(crate) fn to_ms(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => dvhub_types::jsdate::date_parse(s).map_or(f64::NAN, |x| x as f64),
        _ => f64::NAN,
    }
}

fn nn<'a>(slot: &'a Value, a: &str, b: &str) -> Option<&'a Value> {
    match slot.get(a) {
        Some(Value::Null) | None => slot.get(b),
        x => x,
    }
}

fn slot_start_ms(slot: &Value) -> f64 {
    to_ms(nn(slot, "start", "ts"))
}

fn slot_power_w(slot: &Value) -> f64 {
    let v = match nn(slot, "powerW", "watts") {
        Some(Value::Null) | None => 0.0,
        x => to_number(x),
    };
    if v.is_nan() { 0.0 } else { v }
}

/// Mittlere Leistung je voller Stunde (Einfügereihenfolge wie die JS-`Map`).
fn hourly_mean(slots: Option<&Value>) -> Vec<(f64, f64)> {
    let mut acc: Vec<(f64, f64, f64)> = Vec::new();
    for slot in slots.and_then(Value::as_array).into_iter().flatten() {
        let ms = slot_start_ms(slot);
        if !ms.is_finite() {
            continue;
        }
        let hour = (ms / HOUR_MS).floor() * HOUR_MS;
        let p = slot_power_w(slot);
        match acc.iter_mut().find(|(h, _, _)| *h == hour) {
            Some(e) => {
                e.1 += p;
                e.2 += 1.0;
            }
            None => acc.push((hour, p, 1.0)),
        }
    }
    acc.into_iter().map(|(h, s, c)| (h, s / c)).collect()
}

fn get(m: &[(f64, f64)], hour: f64) -> Option<f64> {
    m.iter().find(|(h, _)| *h == hour).map(|(_, v)| *v)
}

struct Cand {
    index: usize,
    surplus: f64,
    feed_in: f64,
}

/// JS-Vergleicher `(a.feedIn - b.feedIn) || (b.surplusW - a.surplusW) || (a.index - b.index)` (NaN/0 → nächster).
fn cmp(a: &Cand, b: &Cand) -> Ordering {
    for d in [a.feed_in - b.feed_in, b.surplus - a.surplus, a.index as f64 - b.index as f64] {
        if d != 0.0 && !d.is_nan() {
            return if d < 0.0 { Ordering::Less } else { Ordering::Greater };
        }
    }
    Ordering::Equal
}

/// Node `reserveHeaterLoad({loadSlots, pvSlots, heaters, feedInSlots, localDateOf, nowMs, deliveredToday})`.
/// `args` in Node-Form ohne `localDateOf`; `local_date_of = None` wie Node ohne Funktion.
/// Ergebnis `{slots, reservedWh, byDay}`.
pub fn reserve_heater_load(args: &Value, local_date_of: Option<&dyn Fn(f64) -> String>) -> Value {
    let mut slots: Vec<Value> = args.get("loadSlots").and_then(Value::as_array).cloned().unwrap_or_default();
    let heaters: Vec<&Value> = args
        .get("heaters")
        .and_then(Value::as_array)
        .map(|h| h.iter().filter(|h| to_number(h.get("maxPowerW")) > 0.0 && to_number(h.get("capacityWh")) > 0.0).collect())
        .unwrap_or_default();
    let (Some(local_date_of), false, false) = (local_date_of, slots.is_empty(), heaters.is_empty()) else {
        return json!({"slots": slots, "reservedWh": 0, "byDay": {}});
    };
    let now_ms = to_number(args.get("nowMs"));
    let pv = hourly_mean(args.get("pvSlots"));
    let feed = hourly_mean(args.get("feedInSlots"));
    let current_hour = (now_ms / HOUR_MS).floor() * HOUR_MS;
    let today = local_date_of(now_ms);
    let delivered = args.get("deliveredToday");

    let mut by_day_index: Vec<(String, Vec<(usize, f64)>)> = Vec::new();
    for (index, slot) in slots.iter().enumerate() {
        let ms = slot_start_ms(slot);
        if !ms.is_finite() || ms < current_hour {
            continue;
        }
        let day = local_date_of(ms);
        match by_day_index.iter_mut().find(|(d, _)| *d == day) {
            Some((_, v)) => v.push((index, ms)),
            None => by_day_index.push((day, vec![(index, ms)])),
        }
    }

    let mut by_day: Vec<(String, f64)> = Vec::new();
    let mut reserved = 0.0;
    for (day, hours) in by_day_index {
        let mut cands: Vec<Cand> = hours
            .iter()
            .map(|&(index, ms)| {
                let hour = (ms / HOUR_MS).floor() * HOUR_MS;
                Cand {
                    index,
                    surplus: (get(&pv, hour).unwrap_or(0.0) - slot_power_w(&slots[index])).max(0.0),
                    feed_in: get(&feed, hour).unwrap_or(f64::INFINITY),
                }
            })
            .filter(|c| c.surplus > 0.0)
            .collect();
        if cands.is_empty() {
            continue;
        }
        cands.sort_by(cmp);
        for heater in &heaters {
            let id = dvhub_config::js::to_js_string(heater.get("id"));
            let d = delivered.and_then(|d| d.get(&id));
            let delivered_wh = if day == today && d.and_then(|d| d.get("date")).and_then(Value::as_str) == Some(today.as_str()) {
                let wh = to_number(d.and_then(|d| d.get("wh")));
                if wh.is_nan() { 0.0 } else { wh.max(0.0) }
            } else {
                0.0
            };
            let mut budget = (to_number(heater.get("capacityWh")) - delivered_wh).max(0.0);
            let max_w = to_number(heater.get("maxPowerW"));
            let min_raw = to_number(heater.get("minPowerW"));
            let min_w = if min_raw.is_nan() { 0.0 } else { min_raw.max(0.0) };
            for c in &mut cands {
                if budget <= 0.0 {
                    break;
                }
                let p = max_w.min(c.surplus).min(budget);
                if p <= 0.0 || p < min_w {
                    continue;
                }
                let slot = &mut slots[c.index];
                let base = slot_power_w(slot);
                let prev_heater = slot.get("heaterW").map(|v| to_number(Some(v))).filter(|v| *v != 0.0 && !v.is_nan()).unwrap_or(0.0);
                if let Value::Object(m) = slot {
                    m.insert("powerW".into(), num(base + p));
                    m.insert("heaterW".into(), num(prev_heater + p));
                }
                c.surplus -= p;
                budget -= p;
                reserved += p;
                match by_day.iter_mut().find(|(d, _)| *d == day) {
                    Some(e) => e.1 += p,
                    None => by_day.push((day.clone(), p)),
                }
            }
        }
    }
    let by_day: Map<String, Value> = by_day.into_iter().map(|(d, v)| (d, num(js_round(v)))).collect();
    json!({"slots": slots, "reservedWh": num(js_round(reserved)), "byDay": by_day})
}
