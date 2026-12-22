//! Auswertung Anbieterpreis ↔ Day-Ahead (Node `services/tariff-provider/price-stats.js` @84694cce).
//!
//! Mittelwerte, Formel Anbieterpreis ≈ a + b × Day-Ahead (kleinste Quadrate, netto über die MwSt), Abweichung und R².
//! Anders als `fitProviderEstimate` ohne Plausibilitätsgrenzen.

use crate::js::{self, jnum, round_eps};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const STATS_MIN_PAIRS: usize = 16;
pub const STATS_DEFAULT_DAYS: i64 = 30;
pub const STATS_MAX_DAYS: i64 = 365;
const QUARTER_MS: i64 = 15 * 60 * 1000;

/// `clampStatsDays(days)`: ganze Zahl 1 … 365, sonst 30.
pub fn clamp_stats_days(days: Option<&Value>) -> i64 {
    let n = js::number(days).floor();
    if js::nullish_or_empty(days) || !n.is_finite() {
        return STATS_DEFAULT_DAYS;
    }
    (n as i64).clamp(1, STATS_MAX_DAYS)
}

fn not_blank(v: Option<&Value>) -> f64 {
    if js::nullish_or_empty(v) { f64::NAN } else { js::number(v) }
}

fn market_ct_kwh(slot: &Value) -> f64 {
    let ct = not_blank(slot.get("priceCtKwh"));
    if ct.is_finite() {
        return ct;
    }
    let eur = not_blank(slot.get("priceEurMwh"));
    if eur.is_finite() { eur / 10.0 } else { f64::NAN }
}

fn ts_ms(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map(|x| x as i64),
        other => js::ts_of(other),
    }
}

/// Ein Paar je Viertelstunde.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pair {
    pub ts: i64,
    pub provider: f64,
    pub market: f64,
}

/// `pairProviderWithMarket(providerRows, marketSlots)`: ein Stundenpreis des Anbieters gilt für alle vier Viertel.
pub fn pair_provider_with_market(provider_rows: &[Value], market_slots: &[Value]) -> Vec<Pair> {
    let mut market: BTreeMap<i64, f64> = BTreeMap::new();
    for s in market_slots {
        let ct = market_ct_kwh(s);
        if let Some(ts) = ts_ms(s.get("ts"))
            && ct.is_finite()
        {
            market.insert(ts, ct);
        }
    }
    let mut by_ts: BTreeMap<i64, Pair> = BTreeMap::new();
    for row in provider_rows {
        let value = not_blank(row.get("value"));
        let Some(ts) = ts_ms(row.get("ts")) else { continue };
        if !value.is_finite() {
            continue;
        }
        let res = js::number(row.get("resolutionSeconds"));
        let res = if res.is_nan() || res == 0.0 { 900.0 } else { res };
        let quarters = (dvhub_types::js::math_round(res / 900.0) as i64).max(1);
        for q in 0..quarters {
            let slot = ts + q * QUARTER_MS;
            if let Some(m) = market.get(&slot) {
                by_ts.insert(slot, Pair { ts: slot, provider: value, market: *m });
            }
        }
    }
    by_ts.into_values().collect()
}

pub fn pairs_json(p: &[Pair]) -> Value {
    Value::Array(p.iter().map(|p| json!({ "ts": p.ts, "provider": jnum(p.provider), "market": jnum(p.market) })).collect())
}

/// `computeProviderPriceStats(pairs, {vatPct, priceBasis})`.
pub fn compute_provider_price_stats(pairs: &[Pair], vat_pct: Option<&Value>, price_basis: Option<&str>) -> Value {
    let basis = if price_basis == Some("net_energy") { "net_energy" } else { "gross_total" };
    let vat = match vat_pct {
        // Vorgabe 19 nur bei undefined; Number(null) = 0
        None => 19.0,
        v => {
            let n = js::number(v);
            if n.is_finite() { n } else { 19.0 }
        }
    };
    let clean: Vec<Pair> = pairs.iter().copied().filter(|p| p.provider.is_finite() && p.market.is_finite()).collect();
    let n = clean.len();
    let mut out = json!({
        "pairs": n,
        "priceBasis": basis,
        "vatPct": jnum(vat),
        "firstSlot": clean.first().map_or(Value::Null, |p| Value::from(js::iso(p.ts))),
        "lastSlot": clean.last().map_or(Value::Null, |p| Value::from(js::iso(p.ts))),
        "meanProviderCtKwh": null,
        "meanMarketCtKwh": null,
        "meanSpreadCtKwh": null,
        "formula": null,
    });
    if n == 0 {
        return out;
    }
    let nf = n as f64;
    let mx = clean.iter().fold(0.0, |s, p| s + p.market) / nf;
    let my = clean.iter().fold(0.0, |s, p| s + p.provider) / nf;
    out["meanProviderCtKwh"] = jnum(round_eps(my, 3));
    out["meanMarketCtKwh"] = jnum(round_eps(mx, 3));
    out["meanSpreadCtKwh"] = jnum(round_eps(my - mx, 3));
    if n < STATS_MIN_PAIRS {
        return out;
    }
    let (mut sxx, mut sxy, mut syy) = (0.0, 0.0, 0.0);
    for p in &clean {
        sxx += (p.market - mx).powi(2);
        sxy += (p.market - mx) * (p.provider - my);
        syy += (p.provider - my).powi(2);
    }
    if sxx / nf < 1e-6 {
        return out;
    }
    let slope = sxy / sxx;
    let intercept = my - slope * mx;
    let (mut abs_sum, mut abs_max, mut sse) = (0.0f64, 0.0f64, 0.0);
    for p in &clean {
        let r = p.provider - (intercept + slope * p.market);
        abs_sum += r.abs();
        abs_max = abs_max.max(r.abs());
        sse += r * r;
    }
    let to_net = if basis == "gross_total" { 1.0 / (1.0 + vat / 100.0) } else { 1.0 };
    out["formula"] = json!({
        "gross": { "interceptCtKwh": jnum(round_eps(intercept, 3)), "slope": jnum(round_eps(slope, 4)) },
        "net": { "interceptCtKwh": jnum(round_eps(intercept * to_net, 3)), "slope": jnum(round_eps(slope * to_net, 4)) },
        "r2": if syy > 1e-12 { jnum(round_eps((1.0 - sse / syy).max(0.0), 4)) } else { json!(1) },
        "meanAbsDeviationCtKwh": jnum(round_eps(abs_sum / nf, 3)),
        "maxAbsDeviationCtKwh": jnum(round_eps(abs_max, 3)),
    });
    out
}

/// Paare aus JSON `{ts, provider, market}` (Number.isFinite ohne Umwandlung).
pub fn pairs_from_json(v: &Value) -> Vec<Pair> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|p| Pair {
                    ts: p.get("ts").and_then(Value::as_f64).unwrap_or(f64::NAN) as i64,
                    provider: p.get("provider").and_then(Value::as_f64).unwrap_or(f64::NAN),
                    market: p.get("market").and_then(Value::as_f64).unwrap_or(f64::NAN),
                })
                .collect()
        })
        .unwrap_or_default()
}
