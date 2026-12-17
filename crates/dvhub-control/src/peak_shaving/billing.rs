//! Leistungsentgelt in € für RLM-Anschlüsse (P4). Port von Node `services/peak-shaving/billing.js` @84694cce.
//!
//! StromNEV § 17 Abs. 2: Netzentgelt = Leistungspreis (€/kW·a) × Jahreshöchstleistung + Arbeitspreis (ct/kWh) × Arbeit,
//! beide in zwei Stufen nach der Benutzungsdauer T = Jahresarbeit / Jahreshöchstleistung (unter 2 500 h niedriger
//! Leistungs- und hoher Arbeitspreis, ab 2 500 h umgekehrt). § 19 Abs. 1: wahlweise Monatsleistungspreis auf die
//! Monatshöchstleistung. „Vermieden“ vergleicht mit der Spitze OHNE Akku-Beitrag bei GLEICHER Arbeit (Obergrenze).
//!
//! Rein: Eingaben sind die Monatswerte aus `energy_slots_15m` (Node `getPeakBillingMonths`) als JSON, so wie die
//! Datenbank sie liefert (Zahlen werden wie in Node mit `Number(v)` gelesen). Die Ergebnisse sind die JSON-Antwort der
//! Historie (`GET /api/history/peak-billing`) in Node-Schlüsselreihenfolge.

use crate::import_limit::finite_value;
use crate::js::max;
use dvhub_config::js::{prop, to_number, truthy};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

pub const USAGE_HOURS_THRESHOLD: f64 = 2500.0;

/// `nonNeg`: endliche Zahl ≥ 0 (nicht `null`/`undefined`/`''`), sonst `None`.
pub fn non_neg(v: Option<&Value>) -> Option<f64> {
    finite_value(v).filter(|n| *n >= 0.0)
}

fn round2(v: Option<f64>) -> Option<f64> {
    v.map(|x| math_round(x * 100.0) / 100.0)
}

fn round1(v: Option<f64>) -> Option<f64> {
    v.map(|x| math_round(x * 10.0) / 10.0)
}

fn n(v: Option<f64>) -> Value {
    v.map_or(Value::Null, |x| {
        if x.fract() == 0.0 && x.abs() < 9.0e15 && !(x == 0.0 && x.is_sign_negative()) { json!(x as i64) } else { json!(x) }
    })
}

/// Tarifmodell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TariffModel {
    /// Jahresleistungspreis mit zwei Stufen.
    Year,
    /// Monatsleistungspreis (§ 19 Abs. 1).
    Month,
}

impl TariffModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Year => "year",
            Self::Month => "month",
        }
    }
}

/// Eine Preisstufe: Leistungspreis (€/kW·a bzw. €/kW·Monat) und Arbeitspreis (ct/kWh); `None` = nicht eingetragen.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Prices {
    pub lp: Option<f64>,
    pub ap_ct_per_kwh: Option<f64>,
}

/// Preise aus `peakShaving.tariff` (Node `resolveTariff`). Leer = unbekannt; DVhub rät keine Preise.
#[derive(Debug, Clone, PartialEq)]
pub struct Tariff {
    pub model: TariffModel,
    pub low: Prices,
    pub high: Prices,
    pub month: Prices,
    pub complete: bool,
    /// fehlende Schlüssel in Node-Reihenfolge
    pub missing: Vec<&'static str>,
}

impl Tariff {
    /// Node-Form (`{ model, low, high, month, complete, missing }`).
    pub fn to_json(&self) -> Value {
        let year = |p: &Prices| json!({"lpEurPerKwYear": n(p.lp), "apCtPerKwh": n(p.ap_ct_per_kwh)});
        json!({
            "model": self.model.as_str(), "low": year(&self.low), "high": year(&self.high),
            "month": {"lpEurPerKwMonth": n(self.month.lp), "apCtPerKwh": n(self.month.ap_ct_per_kwh)},
            "complete": self.complete, "missing": self.missing,
        })
    }
}

/// Node `resolveTariff(cfg)`.
pub fn resolve_tariff(cfg: Option<&Value>) -> Tariff {
    // `cfg?.peakShaving?.tariff || {}`
    let t = prop(prop(cfg, "peakShaving"), "tariff").filter(|v| truthy(Some(v)));
    let get = |k: &str| non_neg(prop(t, k));
    let model = if prop(t, "model") == Some(&Value::String("month".into())) { TariffModel::Month } else { TariffModel::Year };
    let low = Prices { lp: get("lpLowEurPerKwYear"), ap_ct_per_kwh: get("apLowCtPerKwh") };
    let high = Prices { lp: get("lpHighEurPerKwYear"), ap_ct_per_kwh: get("apHighCtPerKwh") };
    let month = Prices { lp: get("lpMonthEurPerKwMonth"), ap_ct_per_kwh: get("apMonthCtPerKwh") };
    let need: Vec<(&'static str, Option<f64>)> = match model {
        TariffModel::Month => vec![("lpMonthEurPerKwMonth", month.lp), ("apMonthCtPerKwh", month.ap_ct_per_kwh)],
        TariffModel::Year => vec![
            ("lpLowEurPerKwYear", low.lp),
            ("apLowCtPerKwh", low.ap_ct_per_kwh),
            ("lpHighEurPerKwYear", high.lp),
            ("apHighCtPerKwh", high.ap_ct_per_kwh),
        ],
    };
    let missing: Vec<&'static str> = need.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| *k).collect();
    Tariff { model, low, high, month, complete: missing.is_empty(), missing }
}

/// Stufe nach Benutzungsdauer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Low,
    High,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::High => "high",
        }
    }
}

/// Node `tierFor(usageHours)`.
pub fn tier_for(usage_hours: Option<f64>) -> Tier {
    if usage_hours.is_some_and(|h| h >= USAGE_HOURS_THRESHOLD) { Tier::High } else { Tier::Low }
}

/// Netzentgelt eines Jahres nach Jahresleistungspreis (Node-Ergebnis von `yearCharge`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YearCharge {
    pub tier: Tier,
    pub usage_hours: f64,
    pub lp_eur_per_kw_year: Option<f64>,
    pub ap_ct_per_kwh: Option<f64>,
    pub demand_charge_eur: Option<f64>,
    pub energy_charge_eur: Option<f64>,
    pub total_eur: Option<f64>,
    pub effective_ct_per_kwh: Option<f64>,
}

impl YearCharge {
    pub fn to_json(&self) -> Value {
        json!({
            "tier": self.tier.as_str(), "usageHours": n(Some(self.usage_hours)), "lpEurPerKwYear": n(self.lp_eur_per_kw_year),
            "apCtPerKwh": n(self.ap_ct_per_kwh), "demandChargeEur": n(self.demand_charge_eur),
            "energyChargeEur": n(self.energy_charge_eur), "totalEur": n(self.total_eur),
            "effectiveCtPerKwh": n(self.effective_ct_per_kwh),
        })
    }
}

/// Node `yearCharge({ energyKwh, peakW, tariff, usageHoursForTier })`; `None` ohne Arbeit oder ohne positive Spitze.
pub fn year_charge(energy_kwh: Option<f64>, peak_w: Option<f64>, tariff: &Tariff, usage_hours_for_tier: Option<f64>) -> Option<YearCharge> {
    let e = energy_kwh.filter(|x| x.is_finite() && *x >= 0.0)?;
    let p = peak_w.filter(|x| x.is_finite() && *x >= 0.0 && *x > 0.0)?;
    let t = e / (p / 1000.0);
    let tier = tier_for(usage_hours_for_tier.or(Some(t)));
    let pr = if tier == Tier::High { tariff.high } else { tariff.low };
    let (Some(lp), Some(ap)) = (pr.lp, pr.ap_ct_per_kwh) else {
        return Some(YearCharge {
            tier,
            usage_hours: t,
            lp_eur_per_kw_year: pr.lp,
            ap_ct_per_kwh: pr.ap_ct_per_kwh,
            demand_charge_eur: None,
            energy_charge_eur: None,
            total_eur: None,
            effective_ct_per_kwh: None,
        });
    };
    let demand = (p / 1000.0) * lp;
    let energy = (e * ap) / 100.0;
    let basis_t = usage_hours_for_tier.unwrap_or(t);
    Some(YearCharge {
        tier,
        usage_hours: t,
        lp_eur_per_kw_year: Some(lp),
        ap_ct_per_kwh: Some(ap),
        demand_charge_eur: Some(demand),
        energy_charge_eur: Some(energy),
        total_eur: Some(demand + energy),
        // AP + LP / T (€/kW·a ÷ h = €/kWh → × 100 ct)
        effective_ct_per_kwh: (basis_t > 0.0).then(|| ap + (lp * 100.0) / basis_t),
    })
}

fn hours_between(start_ms: f64, end_ms: f64) -> f64 {
    max(0.0, (end_ms - start_ms) / 3_600_000.0)
}

fn get<'a>(m: &'a Value, k: &str) -> Option<&'a Value> {
    prop(Some(m), k)
}

/// `Number(m.batterySlots || 0) > 0`
fn has_battery_slots(m: &Value) -> bool {
    let b = get(m, "batterySlots");
    truthy(b) && to_number(b) > 0.0
}

/// `m.peakSlot ?? null`
fn peak_slot(m: &Value) -> Value {
    match get(m, "peakSlot") {
        None | Some(Value::Null) => Value::Null,
        Some(x) => x.clone(),
    }
}

/// Eine Monatszeile (Node `monthRow`). Monatsleistungspreis: volle Monatsabrechnung. Jahresleistungspreis: nur das
/// Arbeitsentgelt des Monats in der Stufe des Jahres.
pub fn month_row(m: &Value, tariff: &Tariff, year_tier: Option<Tier>) -> Value {
    let e = non_neg(get(m, "energyKwh"));
    let p = non_neg(get(m, "peakW"));
    let pu = if has_battery_slots(m) { non_neg(get(m, "uncappedPeakW")) } else { None };
    let mut o = Map::new();
    if let Some(ym) = get(m, "ym") {
        o.insert("ym".into(), ym.clone());
    }
    o.insert("energyKwh".into(), n(round2(e)));
    o.insert("peakW".into(), n(p));
    o.insert("peakSlot".into(), peak_slot(m));
    o.insert("uncappedPeakW".into(), n(pu));
    match tariff.model {
        TariffModel::Month => {
            let (lp, ap) = (tariff.month.lp, tariff.month.ap_ct_per_kwh);
            if let (Some(lp), Some(ap), Some(e), Some(p)) = (lp, ap, e, p) {
                let demand = (p / 1000.0) * lp;
                let energy = (e * ap) / 100.0;
                o.insert("demandChargeEur".into(), n(round2(Some(demand))));
                o.insert("energyChargeEur".into(), n(round2(Some(energy))));
                o.insert("totalEur".into(), n(round2(Some(demand + energy))));
                o.insert("avoidedEur".into(), n(round2(pu.map(|u| max(0.0, (u - p) / 1000.0) * lp))));
            } else {
                for k in ["demandChargeEur", "energyChargeEur", "totalEur", "avoidedEur"] {
                    o.insert(k.into(), Value::Null);
                }
            }
        }
        TariffModel::Year => {
            let pr = match year_tier {
                Some(Tier::High) => Some(tariff.high),
                Some(Tier::Low) => Some(tariff.low),
                None => None,
            };
            let ap = pr.and_then(|p| p.ap_ct_per_kwh);
            o.insert("energyChargeEur".into(), n(round2(ap.zip(e).map(|(ap, e)| (e * ap) / 100.0))));
        }
    }
    Value::Object(o)
}

/// Jahresabrechnung aus Monatswerten (Node `computeYearBilling({ months, tariff, period, nowMs })`); `period` =
/// `[start_ms, end_ms)` des Kalenderjahres, `now_ms` für die Hochrechnung, wenn das Jahr noch läuft.
pub fn compute_year_billing(months: &[Value], tariff: &Tariff, start_ms: f64, end_ms: f64, now_ms: f64) -> Value {
    let rows: Vec<&Value> = months.iter().filter(|m| non_neg(get(m, "energyKwh")).is_some()).collect();
    let e = rows.iter().fold(0.0, |s, m| s + to_number(get(m, "energyKwh")));
    let mut peak_row: Option<&Value> = None;
    for m in &rows {
        if non_neg(get(m, "peakW")).is_some() && peak_row.is_none_or(|b| to_number(get(m, "peakW")) > to_number(get(b, "peakW"))) {
            peak_row = Some(m);
        }
    }
    let p = peak_row.map(|r| to_number(get(r, "peakW")));
    let with_battery: Vec<f64> = rows
        .iter()
        .filter(|m| non_neg(get(m, "uncappedPeakW")).is_some() && has_battery_slots(m))
        .map(|m| to_number(get(m, "uncappedPeakW")))
        .collect();
    // Gibt es überhaupt Akku-Werte, ist die gemessene Jahresspitze die Untergrenze.
    let pu = (!with_battery.is_empty()).then(|| with_battery.iter().fold(p.unwrap_or(0.0), |a, &b| max(a, b)));
    let running = now_ms >= start_ms && now_ms < end_ms;
    let year_h = hours_between(start_ms, end_ms);
    let elapsed_h = if running { hours_between(start_ms, now_ms) } else { year_h };
    let p_pos = p.is_some_and(|p| p > 0.0);
    let usage_hours = p.filter(|_| p_pos).map(|p| e / (p / 1000.0));
    let usage_hours_projected = usage_hours.filter(|_| elapsed_h > 0.0).map(|u| u * (year_h / elapsed_h));

    let mut out = Map::new();
    out.insert("model".into(), json!(tariff.model.as_str()));
    out.insert("running".into(), json!(running));
    out.insert("energyKwh".into(), n(round2(Some(e))));
    out.insert("peakW".into(), n(p));
    out.insert("peakSlot".into(), peak_row.map_or(Value::Null, peak_slot));
    out.insert("uncappedPeakW".into(), n(pu));
    out.insert("usageHours".into(), n(round1(usage_hours)));
    out.insert("usageHoursProjected".into(), n(round1(if running { usage_hours_projected } else { usage_hours })));
    out.insert("tier".into(), Value::Null);
    out.insert("tariffComplete".into(), json!(tariff.complete));
    out.insert("tariffMissing".into(), json!(tariff.missing));
    out.insert("months".into(), Value::Array(rows.iter().map(|m| month_row(m, tariff, None)).collect()));

    if tariff.model == TariffModel::Month {
        let mrows: Vec<Value> = rows.iter().map(|m| month_row(m, tariff, None)).collect();
        let (mut total, mut demand, mut energy, mut avoided, mut avoided_known) = (Some(0.0), 0.0, 0.0, 0.0, false);
        for r in &mrows {
            let Some(t) = r.get("totalEur").and_then(Value::as_f64) else {
                total = None;
                break;
            };
            total = total.map(|x| x + t);
            demand += r["demandChargeEur"].as_f64().unwrap_or(f64::NAN);
            energy += r["energyChargeEur"].as_f64().unwrap_or(f64::NAN);
            if let Some(a) = r.get("avoidedEur").and_then(Value::as_f64) {
                avoided += a;
                avoided_known = true;
            }
        }
        out.insert("months".into(), Value::Array(mrows));
        out.insert("lpEurPerKwMonth".into(), n(tariff.month.lp));
        out.insert("apCtPerKwh".into(), n(tariff.month.ap_ct_per_kwh));
        out.insert("demandChargeEur".into(), n(total.and(round2(Some(demand)))));
        out.insert("energyChargeEur".into(), n(total.and(round2(Some(energy)))));
        out.insert("totalEur".into(), n(round2(total)));
        out.insert("effectiveCtPerKwh".into(), n(total.filter(|_| e > 0.0).and_then(|t| round2(Some((t / e) * 100.0)))));
        out.insert("avoidedEur".into(), n(total.filter(|_| avoided_known).and(round2(Some(avoided)))));
        return Value::Object(out);
    }
    // Jahresleistungspreis: Stufe nach der (hochgerechneten) Benutzungsdauer.
    let basis = if running { usage_hours_projected } else { usage_hours };
    let c = if p_pos { year_charge(Some(e), p, tariff, basis) } else { None };
    let mut avoided_eur = None;
    let mut uncapped = None;
    if let (Some(_), Some(pu)) = (c.and_then(|c| c.total_eur), pu.filter(|u| *u > 0.0)) {
        // Gleiche Arbeit, Spitze ohne Akku-Beitrag; im laufenden Jahr beide Seiten mit der aufs Jahr hochgerechneten
        // Arbeit (sonst stünde ein voller Jahres-Leistungspreis gegen ein anteiliges Arbeitsentgelt).
        let e_year = if running && elapsed_h > 0.0 { e * (year_h / elapsed_h) } else { e };
        let capped = year_charge(Some(e_year), p, tariff, None);
        uncapped = year_charge(Some(e_year), Some(pu), tariff, None);
        if let (Some(u), Some(c)) = (uncapped.and_then(|u| u.total_eur), capped.and_then(|c| c.total_eur)) {
            avoided_eur = Some(max(0.0, u - c));
        }
    }
    let tier = c.map(|c| c.tier);
    out.insert("tier".into(), tier.map_or(Value::Null, |t| json!(t.as_str())));
    out.insert("months".into(), Value::Array(rows.iter().map(|m| month_row(m, tariff, tier)).collect()));
    out.insert("lpEurPerKwYear".into(), n(c.and_then(|c| c.lp_eur_per_kw_year)));
    out.insert("apCtPerKwh".into(), n(c.and_then(|c| c.ap_ct_per_kwh)));
    out.insert("demandChargeEur".into(), n(round2(c.and_then(|c| c.demand_charge_eur))));
    out.insert("energyChargeEur".into(), n(round2(c.and_then(|c| c.energy_charge_eur))));
    out.insert("totalEur".into(), n(round2(c.and_then(|c| c.total_eur))));
    out.insert("effectiveCtPerKwh".into(), n(round2(c.and_then(|c| c.effective_ct_per_kwh))));
    out.insert("uncappedTier".into(), uncapped.map_or(Value::Null, |u| json!(u.tier.as_str())));
    out.insert("uncappedTotalEur".into(), n(round2(uncapped.and_then(|u| u.total_eur))));
    out.insert("avoidedEur".into(), n(round2(avoided_eur)));
    Value::Object(out)
}
