//! Reine Rechenbausteine (Kosten, Quellenanteile, anzulegender Wert, erwartete PV).

use super::*;

// ── reine Bausteine ────────────────────────────────────────────────────────

/// `effectiveBatteryCostCtKwh(costs)`.
pub(super) fn effective_battery_cost_ct_kwh(costs: Option<&Value>) -> Option<f64> {
    let pv = number(costs.and_then(|c| c.get("pvCtKwh")));
    let base = number(costs.and_then(|c| c.get("batteryBaseCtKwh")));
    if !base.is_finite() && !pv.is_finite() {
        return None;
    }
    let markup = num0(costs.and_then(|c| c.get("batteryLossMarkupPct")));
    let combined = (if pv.is_finite() { pv } else { 0.0 }) + (if base.is_finite() { base } else { 0.0 });
    Some(round2(combined * (1.0 + markup / 100.0)))
}

/// `proportionalSourceShares(slot)` → (grid, pv, battery, secondBattery).
pub(super) fn proportional_source_shares(slot: &Obj) -> (f64, f64, f64, f64) {
    let load = n0(slot, "loadKwh").max(0.0);
    let grid = n0(slot, "importKwh").max(0.0);
    let pv = n0(slot, "pvKwh").max(0.0);
    let bd = match slot.get("batteryDischargeKwh") {
        Some(v) if !v.is_null() => number(Some(v)),
        _ => match slot.get("batteryKwh") {
            Some(v) if !v.is_null() => number(Some(v)),
            _ => 0.0,
        },
    };
    let battery = (bd - n0(slot, "batteryToSecondBatteryKwh")).max(0.0);
    let second = (n0(slot, "secondBatteryDischargeKwh") - n0(slot, "secondBatteryToBatteryKwh")).max(0.0);
    let total = grid + pv + battery + second;
    let served = if total > 0.0 { load.min(total) } else { 0.0 };
    if served <= 0.0 || total <= 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    (served * (grid / total), served * (pv / total), served * (battery / total), served * (second / total))
}

/// `costForShareEur(kwh, ctKwh)`; `None` = null.
pub(super) fn cost_for_share_eur(kwh: f64, ct: f64) -> Option<f64> {
    let share = if kwh.is_nan() { 0.0 } else { kwh };
    if share <= 0.0 {
        return Some(0.0);
    }
    if !ct.is_finite() {
        return None;
    }
    Some(round2((share * ct) / 100.0))
}

/// `summarizeWeightedApplicableValue({pvPlants, applicableValueSummary, applicableValueOverrideCtKwh})`.
pub fn summarize_weighted_applicable_value(
    pv_plants: Option<&Value>,
    summary: &Value,
    av: &dyn ApplicableValues,
    override_ct: Option<&Value>,
) -> Value {
    let plants: Vec<Value> = pv_plants.and_then(Value::as_array).cloned().unwrap_or_default();
    let count = plants.len() as f64;
    let unresolved = |status: &str, resolved: f64, missing: Vec<String>| {
        json!({ "weightedApplicableValueCtKwh": null, "configuredPlantCount": jn(count), "resolvedPlantCount": jn(resolved),
                "status": status, "missingMonths": missing, "plantRates": [] })
    };
    let ov = number(override_ct);
    if ov.is_finite() && ov > 0.0 {
        return json!({ "weightedApplicableValueCtKwh": jn(round2(ov)), "configuredPlantCount": jn(count), "resolvedPlantCount": jn(count),
                       "status": "override", "missingMonths": [], "plantRates": [{ "awCtKwh": jn(ov), "weight": 1 }] });
    }
    let by_month = summary.get("applicableValueCtKwhByMonth").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    if plants.is_empty() {
        return unresolved("commissioning_missing", 0.0, Vec::new());
    }
    let (mut total, mut weighted, mut resolved) = (0.0, 0.0, 0.0);
    let mut missing: BTreeSet<String> = BTreeSet::new();
    let mut rates = Vec::new();
    let mut commissioning_missing = false;
    for p in &plants {
        let kwp = number(premium_kwp_of(p));
        let at = p.get("commissionedAt").and_then(Value::as_str).unwrap_or_default();
        if !kwp.is_finite() || kwp <= 0.0 {
            continue;
        }
        let b = at.as_bytes();
        let shaped = b.len() >= 7 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-' && b[5..7].iter().all(u8::is_ascii_digit);
        if !shaped {
            total += kwp;
            commissioning_missing = true;
            continue;
        }
        let raw = if av.has_lookup() {
            av.lookup(summary, &json!(at), kwp, None)
        } else {
            by_month.get(&at[..7]).cloned().unwrap_or(Value::Null)
        };
        // finiteOrNull: nur Zahlen bzw. nicht leere Texte.
        let ct = match &raw {
            Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
            Value::String(s) if !s.trim().is_empty() => Some(dvhub_config::js::string_to_number(s)).filter(|x| x.is_finite()),
            _ => None,
        };
        total += kwp;
        let Some(ct) = ct else {
            missing.insert(at[..7].to_string());
            continue;
        };
        weighted += kwp * ct;
        rates.push(json!({ "awCtKwh": jn(ct), "weight": jn(kwp) }));
        resolved += 1.0;
    }
    if total <= 0.0 {
        return unresolved("size_missing", 0.0, Vec::new());
    }
    if commissioning_missing {
        return unresolved("commissioning_missing", resolved, Vec::new());
    }
    if !missing.is_empty() {
        let has_data = truthy(summary.get("updatedAt")) || by_month.as_object().is_some_and(|m| !m.is_empty());
        return if has_data {
            unresolved("aw_month_missing", resolved, missing.into_iter().collect())
        } else {
            unresolved("aw_data_missing", resolved, Vec::new())
        };
    }
    json!({ "weightedApplicableValueCtKwh": jn(round2(weighted / total)), "configuredPlantCount": jn(count), "resolvedPlantCount": jn(resolved),
            "status": "ok", "missingMonths": [], "plantRates": rates })
}

/// `summarizeConfiguredPvCapacity(pvPlants)`.
pub(super) fn summarize_configured_pv_capacity(plants: Option<&Value>) -> Option<f64> {
    let visible = Value::Array(visible_plants(plants));
    let k = round2(control_plants_kwp(Some(&visible)));
    (k > 0.0).then_some(k)
}

/// `summarizePremiumCapacity(pvPlants)` (für MiSpeL).
pub(crate) fn summarize_premium_capacity_pub(plants: Option<&Value>) -> Option<f64> {
    summarize_premium_capacity(plants)
}

/// `summarizePremiumCapacity(pvPlants)`.
pub(super) fn summarize_premium_capacity(plants: Option<&Value>) -> Option<f64> {
    let exact = premium_plants_kwp(plants);
    let linked =
        plants.and_then(Value::as_array).is_some_and(|a| a.iter().any(|p| p.get("kwpSource").and_then(Value::as_str) == Some("plant")));
    let k = if linked { exact } else { round2(exact) };
    (k > 0.0).then_some(k)
}

pub(super) fn market_value_mode(pricing: &Value) -> &'static str {
    if pricing.get("marketValueMode").and_then(Value::as_str) == Some("monthly") { "monthly" } else { "annual" }
}

/// `computeExpectedPvKwh({view, range, pricingConfig})`.
pub(super) fn compute_expected_pv_kwh(view: &str, range: &ViewRange, pricing: &Value, pvgis: Option<Vec<f64>>) -> Option<f64> {
    if view == "all" {
        return None;
    }
    let mut pvgis = pvgis;
    if let Some(p) = pvgis.as_mut() {
        let annual_set = number(pricing.get("pvPotentialKwhAnnual"));
        let sum: f64 = p.iter().map(|v| if v.is_nan() { 0.0 } else { *v }).sum();
        if annual_set.is_finite() && annual_set > 0.0 && sum > 0.0 {
            let f = annual_set / sum;
            for v in p.iter_mut() {
                *v = (if v.is_nan() { 0.0 } else { *v }) * f;
            }
        }
    }
    let annual = {
        let raw = number(pricing.get("pvPotentialKwhAnnual"));
        if raw.is_finite() && raw > 0.0 { Some(raw) } else { summarize_configured_pv_capacity(pricing.get("pvPlants")).map(|k| k * 900.0) }
    };
    if annual.is_none() && pvgis.is_none() {
        return None;
    }
    let dist: Vec<f64> = match pricing.get("pvMonthlyDistributionPct").and_then(Value::as_array) {
        Some(a) if a.len() == 12 => a.iter().map(|v| num0(Some(v))).map(|x| if x.is_nan() { 0.0 } else { x }).collect(),
        _ => vec![2.5, 4.5, 7.5, 11.0, 14.0, 14.5, 14.0, 12.0, 9.5, 6.0, 3.0, 1.5],
    };
    let dsum: f64 = dist.iter().sum();
    let dsum = if dsum == 0.0 { 100.0 } else { dsum };
    parse_date_only(&range.start_date)?;
    parse_date_only(&range.end_date_exclusive)?;
    let mut expected = 0.0;
    let mut cursor = range.start_date.clone();
    while cursor < range.end_date_exclusive {
        let Some((y, m, _)) = parse_date_only(&cursor) else { break };
        // JS: `new Date(Date.UTC(y, m, 0)).getUTCDate()` läuft über (Monat 13 → Januar des Folgejahrs);
        // `arr[monthIdx]` außerhalb 0..11 ist `undefined` → `|| 0` (kein Absturz).
        let ym = y * 12 + i64::from(m) - 1;
        let dim = f64::from(days_in_month(ym.div_euclid(12), ym.rem_euclid(12) as u32 + 1));
        let idx = (m as usize).checked_sub(1);
        let pick = |a: &[f64]| idx.and_then(|i| a.get(i).copied()).filter(|v| !v.is_nan()).unwrap_or(0.0);
        if let Some(p) = &pvgis {
            expected += pick(p) / dim;
        } else {
            expected += (annual.unwrap_or(f64::NAN) * (pick(&dist) / dsum)) / dim;
        }
        cursor = add_days(&cursor, 1).unwrap_or_default();
    }
    Some(round2(expected))
}
