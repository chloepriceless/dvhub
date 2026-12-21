//! Ensemble (Node `services/forecast/ensemble.js`): Gewichte aus der inversen 7-Tage-MAE, gewichtetes Mittel je Slot,
//! Umrechnung beliebiger Raster auf 15 min.

use crate::js;
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const FIFTEEN_MIN_MS: i64 = 15 * 60 * 1000;
const MAX_SLOTS: i64 = 8000;

/// `computeWeights(mae7d)`: Anbieter mit endlicher MAE > 0 → `(1/mae) / Σ(1/mae)` in Eingabe-Reihenfolge.
pub fn compute_weights(mae7d: Option<&Value>) -> Map<String, Value> {
    let Some(Value::Object(m)) = mae7d else { return Map::new() };
    let entries: Vec<(&String, f64)> = m.iter().map(|(k, v)| (k, js::number(Some(v)))).filter(|(_, n)| n.is_finite() && *n > 0.0).collect();
    if entries.is_empty() {
        return Map::new();
    }
    let inv_sum = entries.iter().fold(0.0, |s, (_, v)| s + 1.0 / v);
    if !inv_sum.is_finite() || inv_sum <= 0.0 {
        return Map::new();
    }
    entries.into_iter().map(|(k, v)| (k.clone(), js::jnum((1.0 / v) / inv_sum))).collect()
}

/// `mergeForecasts(providersBySlot, weights)`: je Zeitpunkt `Σ p·w / Σ w` (1 Nachkommastelle), sortiert nach dem
/// zuerst gesehenen `ts_utc`-Text.
pub fn merge_forecasts(providers_by_slot: Option<&Value>, weights: Option<&Value>) -> Vec<Value> {
    let (Some(Value::Object(providers)), Some(w)) = (providers_by_slot, weights) else { return Vec::new() };
    if !w.is_object() && !w.is_array() {
        return Vec::new();
    }
    let mut order: Vec<i64> = Vec::new();
    let mut repr: HashMap<i64, String> = HashMap::new();
    let mut sum: HashMap<i64, f64> = HashMap::new();
    let mut wsum: HashMap<i64, f64> = HashMap::new();
    for (provider, slots) in providers {
        let wt = js::number(w.get(provider));
        if !wt.is_finite() || wt == 0.0 {
            continue;
        }
        let Value::Array(slots) = slots else { continue };
        for s in slots {
            let Some(ts) = s.get("ts_utc").and_then(Value::as_str) else { continue };
            let p = js::number(s.get("power_w"));
            if !p.is_finite() {
                continue;
            }
            let Some(t) = js::date_parse_tag_ueberlauf(ts) else { continue };
            if let std::collections::hash_map::Entry::Vacant(e) = repr.entry(t) {
                e.insert(ts.to_string());
                order.push(t);
            }
            *sum.entry(t).or_insert(0.0) += p * wt;
            *wsum.entry(t).or_insert(0.0) += wt;
        }
    }
    let mut out: Vec<(String, f64)> = order
        .into_iter()
        .filter_map(|t| {
            let ws = wsum[&t];
            (ws.is_finite() && ws > 0.0).then(|| (repr[&t].clone(), math_round((sum[&t] / ws) * 10.0) / 10.0))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.into_iter().map(|(ts, p)| json!({ "ts_utc": ts, "power_w": js::jnum(p) })).collect()
}

/// `a ?? b ?? c` über Felder: erster Wert, der nicht `null`/fehlend ist; sonst der Wert des letzten Feldes (`null`
/// bleibt `null`, fehlend = `undefined` = `None`).
fn nullish_chain<'a>(s: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| s.get(*k).filter(|v| !v.is_null())).or_else(|| keys.last().and_then(|k| s.get(*k)))
}

/// `resampleTo15min(slots)`: Mittel der Punkte im 15-min-Fenster, sonst linear zwischen den Nachbarn, an den Rändern
/// gehalten.
pub fn resample_to_15min(slots: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(slots)) = slots else { return Vec::new() };
    let mut pts: Vec<(i64, f64)> = slots
        .iter()
        .filter_map(|s| {
            let t = nullish_chain(s, &["ts_utc", "ts", "start"]).and_then(|v| js::ts_of(Some(v)));
            let w = js::number(nullish_chain(s, &["power_w", "powerW"]));
            match t {
                Some(t) if w.is_finite() => Some((t, w)),
                _ => None,
            }
        })
        .collect();
    pts.sort_by_key(|p| p.0);
    let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied()) else { return Vec::new() };
    let start = first.0.div_euclid(FIFTEEN_MIN_MS) * FIFTEEN_MIN_MS;
    let end = last.0.div_euclid(FIFTEEN_MIN_MS) * FIFTEEN_MIN_MS;
    let mut out = Vec::new();
    let mut lo = 0usize;
    // Schutz gegen Ausreißer: nie mehr als ~83 Tage Viertelstunden aufbauen.
    let end = end.min(start + MAX_SLOTS * FIFTEEN_MIN_MS);
    let mut t = start;
    while t <= end {
        let (mut sum, mut n) = (0.0, 0u32);
        let mut k = lo;
        while k < pts.len() && pts[k].0 < t + FIFTEEN_MIN_MS {
            if pts[k].0 >= t {
                sum += pts[k].1;
                n += 1;
            }
            k += 1;
        }
        let w = if n > 0 {
            sum / f64::from(n)
        } else {
            while lo + 1 < pts.len() && pts[lo + 1].0 <= t {
                lo += 1;
            }
            match (pts.get(lo), pts.get(lo + 1)) {
                (Some(a), Some(b)) if t >= a.0 && t <= b.0 => a.1 + ((t - a.0) as f64 / (b.0 - a.0) as f64) * (b.1 - a.1),
                _ if t < first.0 => first.1,
                _ => last.1,
            }
        };
        out.push(json!({ "ts_utc": js::iso(t), "power_w": js::jnum(math_round(w * 10.0) / 10.0) }));
        t += FIFTEEN_MIN_MS;
    }
    out
}
