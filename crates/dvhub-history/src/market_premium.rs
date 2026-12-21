//! `services/market-premium.js` @84694cce – eine gemeinsame Marktprämien-Rechnung (M34, C5).

use crate::eeg_extension::VLVS_MONTH_TABLE;
use crate::jsv::{jn, jo, number};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Monate, für die Null-Grenze oder Formel nicht belegt sind (Entwurf 12.5).
pub const UNCHECKED_MONTH_RANGES: [(&str, &str); 2] = [("0000-01", "2014-07"), ("2021-01", "2021-07")];

fn is_month(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 7 && b[4] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit())
}

/// Node `round(v, d)` dieser Datei (EPSILON mit Vorzeichen).
fn round(v: f64, d: i32) -> f64 {
    let f = 10f64.powi(d);
    let sign = if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    };
    dvhub_types::js::math_round((v + f64::EPSILON * sign) * f) / f
}

/// Node `finite(v)`.
fn finite(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        _ => Some(number(v)).filter(|x| x.is_finite()),
    }
}

/// `isCheckedMonth(monthKey)`.
pub fn is_checked_month(m: &str) -> bool {
    is_month(m) && !UNCHECKED_MONTH_RANGES.iter().any(|(a, b)| m >= *a && m <= *b)
}

/// `isCheckedYear(year)`.
pub fn is_checked_year(year: i64) -> bool {
    (1..=12).all(|mo| is_checked_month(&format!("{year}-{mo:02}")))
}

/// Ergebnis von `mergeMarketValueSummaries`.
#[derive(Debug, Clone, Default)]
pub struct MarketValues {
    pub monthly: HashMap<String, f64>,
    pub annual: BTreeMap<i64, f64>,
    pub running: BTreeMap<i64, f64>,
}

/// `mergeMarketValueSummaries(summaries)`.
pub fn merge_market_value_summaries(summaries: &[Value]) -> MarketValues {
    let mut out = MarketValues::default();
    for s in summaries {
        if !s.is_object() {
            continue;
        }
        if let Some(m) = s.get("monthlyCtKwhByMonth").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(ct) = finite(Some(v))
                    && is_month(k)
                {
                    out.monthly.insert(k.clone(), ct);
                }
            }
        }
        if let Some(m) = s.get("annualCtKwhByYear").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(ct) = finite(Some(v))
                    && k.len() == 4
                    && k.bytes().all(|c| c.is_ascii_digit())
                    && ct > 0.0
                {
                    out.annual.insert(k.parse().unwrap_or_default(), ct);
                }
            }
        }
        let running = finite(s.get("runningAnnualCtKwh"));
        let year = number(s.get("year"));
        if year.is_finite()
            && year.fract() == 0.0
            && let Some(r) = running
        {
            out.running.insert(year as i64, r);
        }
    }
    out
}

/// Marktwert eines Monats.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedMv {
    pub ct_kwh: f64,
    pub kind: String,
    pub provisional: bool,
    pub running_months: Option<f64>,
}

fn stored_month_count(mv: &MarketValues, year: i64) -> f64 {
    (1..=12).filter(|mo| mv.monthly.contains_key(&format!("{year:04}-{mo:02}"))).count() as f64
}

fn derived_annual(mv: &MarketValues, year: i64) -> Option<f64> {
    let (mut w, mut ct) = (0.0, 0.0);
    for mo in 1..=12usize {
        if let Some(v) = mv.monthly.get(&format!("{year:04}-{mo:02}")) {
            w += VLVS_MONTH_TABLE[mo - 1];
            ct += VLVS_MONTH_TABLE[mo - 1] * v;
        }
    }
    (w > 0.0).then(|| ct / w)
}

/// `resolveMarketValue({mode, monthKey, mv})`.
pub fn resolve_market_value(monthly_mode: bool, month_key: &str, mv: &MarketValues) -> Option<ResolvedMv> {
    let year: i64 = month_key.get(0..4).and_then(|y| y.parse().ok()).unwrap_or(i64::MIN);
    let annual = || -> Option<ResolvedMv> {
        if let Some(o) = mv.annual.get(&year) {
            return Some(ResolvedMv { ct_kwh: *o, kind: "official_annual".into(), provisional: false, running_months: None });
        }
        let stored = stored_month_count(mv, year);
        if let Some(r) = mv.running.get(&year) {
            return Some(ResolvedMv { ct_kwh: *r, kind: "running_annual".into(), provisional: true, running_months: Some(stored) });
        }
        derived_annual(mv, year).map(|d| ResolvedMv {
            ct_kwh: d,
            kind: "derived_annual".into(),
            provisional: true,
            running_months: Some(stored),
        })
    };
    if monthly_mode {
        if let Some(m) = mv.monthly.get(month_key) {
            return Some(ResolvedMv { ct_kwh: *m, kind: "official_monthly".into(), provisional: false, running_months: None });
        }
        return annual().map(|f| ResolvedMv { kind: format!("{}_fallback", f.kind), provisional: true, ..f });
    }
    annual()
}

/// Ein Monat mit förderfähigen kWh.
#[derive(Debug, Clone)]
pub struct MonthKwh {
    pub month: String,
    pub eligible_kwh: f64,
}

/// `computeMarketPremium({mode, months, applicableValue, mv, displayMonths})` → Node-Objekt.
pub fn compute_market_premium(
    mode: &str,
    months: &[MonthKwh],
    applicable_value: &Value,
    mv: &MarketValues,
    display_months: Option<&[String]>,
) -> Value {
    let monthly = mode == "monthly";
    let list: Vec<MonthKwh> = months
        .iter()
        .filter(|m| is_month(&m.month))
        .map(|m| MonthKwh { month: m.month.clone(), eligible_kwh: if m.eligible_kwh.is_nan() { 0.0 } else { m.eligible_kwh.max(0.0) } })
        .collect();
    let show: Vec<String> = match display_months {
        Some(d) if !d.is_empty() => d.to_vec(),
        _ => list.iter().map(|m| m.month.clone()).collect(),
    };
    let rates: Vec<(f64, f64)> = applicable_value
        .get("plantRates")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| {
                    let aw = finite(r.get("awCtKwh"))?;
                    let w = number(r.get("weight"));
                    (w > 0.0).then_some((aw, w))
                })
                .collect()
        })
        .unwrap_or_default();
    let weight_sum: f64 = rates.iter().map(|r| r.1).sum();
    let aw_known = !rates.is_empty() && weight_sum > 0.0;
    let aw_ct = aw_known.then(|| rates.iter().map(|(a, w)| a * w).sum::<f64>() / weight_sum);
    let mut mv_by: HashMap<String, Option<ResolvedMv>> = HashMap::new();
    for m in show.iter().chain(list.iter().map(|m| &m.month)) {
        mv_by.entry(m.clone()).or_insert_with(|| resolve_market_value(monthly, m, mv));
    }
    let checked =
        |m: &str| if monthly { is_checked_month(m) } else { is_checked_year(m.get(0..4).and_then(|y| y.parse().ok()).unwrap_or(i64::MIN)) };
    let mut eligible = 0.0;
    let mut premium_ct = 0.0;
    let (mut mv_w_ct, mut mv_w_kwh) = (0.0, 0.0);
    let (mut missing_mv, mut unchecked, mut provisional) = (false, false, false);
    let mut kinds: Vec<String> = Vec::new();
    let mut running_months: Option<f64> = None;
    for m in &list {
        eligible += m.eligible_kwh;
    }
    for month in &show {
        let Some(Some(v)) = mv_by.get(month) else { continue };
        if !kinds.contains(&v.kind) {
            kinds.push(v.kind.clone());
        }
        if v.provisional {
            provisional = true;
        }
        if let Some(r) = v.running_months {
            running_months = Some(running_months.map_or(r, |x| x.min(r)));
        }
        if !checked(month) {
            unchecked = true;
        }
    }
    for m in &list {
        let Some(Some(v)) = mv_by.get(&m.month) else {
            if m.eligible_kwh > 0.0 {
                missing_mv = true;
            }
            continue;
        };
        if !checked(&m.month) {
            unchecked = true;
        }
        mv_w_ct += m.eligible_kwh * v.ct_kwh;
        mv_w_kwh += m.eligible_kwh;
        if !aw_known {
            continue;
        }
        let floor = checked(&m.month);
        let rate = rates.iter().fold(0.0, |s, (aw, w)| {
            let d = aw - v.ct_kwh;
            s + (if floor { d.max(0.0) } else { d }) * w
        }) / weight_sum;
        premium_ct += m.eligible_kwh * rate;
    }
    let mut mv_ct: Option<f64> = None;
    if mv_w_kwh > 0.0 && !missing_mv {
        mv_ct = Some(mv_w_ct / mv_w_kwh);
    } else if !missing_mv {
        let mut distinct: Vec<f64> = Vec::new();
        for mo in &show {
            if let Some(Some(v)) = mv_by.get(mo)
                && !distinct.iter().any(|d| d.to_bits() == v.ct_kwh.to_bits())
            {
                distinct.push(v.ct_kwh);
            }
        }
        if distinct.len() == 1 {
            mv_ct = Some(distinct[0]);
        }
    }
    let status = applicable_value.get("status").filter(|s| crate::jsv::truthy(Some(s)));
    let reason: Value = if !aw_known {
        match status.and_then(Value::as_str) {
            Some(s) if s != "ok" && s != "override" => json!(s),
            _ => json!("aw_missing"),
        }
    } else if missing_mv {
        json!("market_value_missing")
    } else {
        Value::Null
    };
    let computable = aw_known && !missing_mv;
    let mut exact: Option<f64> = None;
    if computable {
        if eligible > 0.0 {
            exact = Some(premium_ct / eligible);
        } else if let Some(mvc) = mv_ct {
            exact = Some(
                rates.iter().fold(0.0, |s, (aw, w)| {
                    let d = aw - mvc;
                    s + (if unchecked { d } else { d.max(0.0) }) * w
                }) / weight_sum,
            );
        }
    }
    let kind = match kinds.len() {
        1 => json!(kinds[0]),
        0 => Value::Null,
        _ => json!("mixed"),
    };
    json!({
        "mode": if monthly { "monthly" } else { "annual" },
        "applicableValueCtKwh": jo(aw_ct.map(|a| round(a, 3))),
        "applicableValueStatus": status.cloned().unwrap_or(Value::Null),
        "missingApplicableValueMonths": applicable_value.get("missingMonths").filter(|m| m.is_array()).cloned().unwrap_or(json!([])),
        "marketValueCtKwh": jo(mv_ct.map(|a| round(a, 3))),
        "marketValueKind": kind,
        "provisional": provisional,
        "runningMonths": if provisional { jo(running_months) } else { Value::Null },
        "eligibleKwh": jn(round(eligible, 2)),
        "premiumCtKwhExact": jo(exact.map(|a| round(a, 3))),
        "premiumCtKwh": jo(exact.map(|a| round(a, 2))),
        "premiumEur": if computable { jn(round(premium_ct / 100.0, 2)) } else { Value::Null },
        "unchecked": unchecked,
        "reason": reason,
    })
}

/// Jahre in den Marktwerten (für Tests).
pub fn years_of(mv: &MarketValues) -> BTreeSet<i64> {
    mv.annual.keys().chain(mv.running.keys()).copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn praemie_wie_node() {
        let mv = merge_market_value_summaries(&[json!({"year": 2026, "monthlyCtKwhByMonth": {"2026-05": 3.0}, "runningAnnualCtKwh": 4.0})]);
        let aw = json!({"status": "ok", "plantRates": [{"awCtKwh": 8.0, "weight": 1}]});
        let r = compute_market_premium("annual", &[MonthKwh { month: "2026-05".into(), eligible_kwh: 100.0 }], &aw, &mv, None);
        assert_eq!(r["premiumEur"], json!(4));
        assert_eq!(r["marketValueKind"], json!("running_annual"));
        assert_eq!(r["runningMonths"], json!(1));
        let r = compute_market_premium("monthly", &[MonthKwh { month: "2026-05".into(), eligible_kwh: 100.0 }], &aw, &mv, None);
        assert_eq!(r["premiumEur"], json!(5));
        let r = compute_market_premium("annual", &[], &json!({"status": "size_missing"}), &mv, Some(&["2026-05".to_string()]));
        assert_eq!(r["reason"], json!("size_missing"));
        assert_eq!(r["premiumEur"], Value::Null);
    }
}
