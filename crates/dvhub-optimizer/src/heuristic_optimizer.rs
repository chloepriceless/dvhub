//! Regelbasierter Planer, Stufe 1 (Node `services/optimizer/heuristic-optimizer.js` @84694cce, D-03): in den
//! billigsten Slots laden (< 70 % des Mittels), in den teuersten entladen (> 130 %), danach mit [`simulate_soc`]
//! auf Machbarkeit kürzen.
//!
//! Sicherheitsregeln (wie Node): Netzladen nur mit `allow_grid_charge`; ohne `allow_grid_discharge` **und**
//! Konfidenz-Freigabe (`allowSell`) entlädt er höchstens bis zur erwarteten Last (Eigenverbrauch), nie ins Netz.
//! Zusätzlich (Abweichung P09b-3): in Slots mit negativem Spot auch mit Freigabe nur Eigenverbrauch.

use crate::battery_model::{SimParams, SimStep, simulate_soc};
use crate::confidence_gate::Gate;
use crate::forecast_normalizer::{Slot, js_cmp};
use crate::jsv::{min, num, round};
use serde_json::{Map, Value};

/// Akku-Werte (`batteryModel`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BatteryModel {
    pub capacity_wh: f64,
    pub max_soc_pct: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub current_soc_pct: f64,
}

/// Eingaben beider Planer (`{priceSlots, pvSlots, loadSlots, batteryModel, confidenceGate, allowGridCharge,
/// allowGridDischarge}`).
#[derive(Clone, Copy, Debug)]
pub struct PlanInput<'a> {
    pub price_slots: &'a [Slot],
    pub pv_slots: &'a [Slot],
    pub load_slots: &'a [Slot],
    pub battery: BatteryModel,
    pub gate: Gate,
    pub allow_grid_charge: bool,
    pub allow_grid_discharge: bool,
}

/// Ein Plan-Slot (positiv = Laden, negativ = Entladen). Die MILP-Felder fehlen beim Regel-Planer.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanSlot {
    pub ts: f64,
    pub end_ts: f64,
    pub power_w: f64,
    pub discharge_self_w: Option<f64>,
    pub discharge_export_w: Option<f64>,
    pub confidence: Option<f64>,
}

impl PlanSlot {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("ts".into(), num(self.ts));
        m.insert("endTs".into(), num(self.end_ts));
        m.insert("powerW".into(), num(self.power_w));
        if let Some(x) = self.discharge_self_w {
            m.insert("dischargeSelfW".into(), num(x));
        }
        if let Some(x) = self.discharge_export_w {
            m.insert("dischargeExportW".into(), num(x));
        }
        if let Some(c) = self.confidence {
            m.insert("confidence".into(), num(c));
        }
        Value::Object(m)
    }
}

/// Liste als JSON.
pub fn plan_to_json(p: &[PlanSlot]) -> Value {
    Value::Array(p.iter().map(PlanSlot::to_json).collect())
}

/// `buildHeuristicSchedule(params)`.
pub fn build_heuristic_schedule(p: &PlanInput<'_>) -> Vec<PlanSlot> {
    let prices = p.price_slots;
    if prices.is_empty() {
        return Vec::new();
    }
    let avg = prices.iter().fold(0.0, |a, s| a + s.import_or_ct()) / prices.len() as f64;
    let mut cheap: Vec<&Slot> = prices.iter().filter(|s| s.import_or_ct() < avg * 0.7).collect();
    cheap.sort_by(|a, b| js_cmp(a.import_or_ct() - b.import_or_ct()));
    let can_grid_discharge = p.allow_grid_discharge && p.gate.allow_sell;
    let revenue = |s: &Slot| if can_grid_discharge { s.feed_in_or_ct() } else { s.import_or_ct() };
    let mut expensive: Vec<&Slot> = prices.iter().filter(|s| s.import_or_ct() > avg * 1.3).collect();
    expensive.sort_by(|a, b| js_cmp(revenue(b) - revenue(a)));

    let mut schedule: Vec<PlanSlot> = Vec::new();
    let slot = |s: &Slot, w: f64| PlanSlot {
        ts: s.ts,
        end_ts: s.end_ts,
        power_w: w,
        discharge_self_w: None,
        discharge_export_w: None,
        confidence: s.confidence,
    };
    if p.allow_grid_charge {
        let charge_w = round(p.battery.max_charge_w * p.gate.charge_window_multiplier);
        for s in &cheap {
            // PV-Überschuss > 500 W: der Akku lädt ohnehin aus PV.
            if p.pv_slots.iter().find(|pv| pv.covers(s.ts)).is_some_and(|pv| pv.power() > 500.0) {
                continue;
            }
            schedule.push(slot(s, charge_w));
        }
    }
    for s in &expensive {
        let load_w = p.load_slots.iter().find(|l| l.covers(s.ts)).map_or(0.0, Slot::power);
        // Schutzregel P09b-3: bei negativem Spot nie mit voller Leistung ins Netz, höchstens Eigenverbrauch.
        if can_grid_discharge && !s.ct_kwh.is_some_and(|c| c < 0.0) {
            schedule.push(slot(s, -p.gate.max_discharge_w));
        } else if load_w > 100.0 {
            schedule.push(slot(s, -min(p.gate.max_discharge_w, load_w)));
        }
    }
    schedule.sort_by(|a, b| js_cmp(a.ts - b.ts));
    if schedule.is_empty() {
        return Vec::new();
    }
    let sim = simulate_soc(&SimParams {
        initial_soc_pct: p.battery.current_soc_pct,
        capacity_wh: p.battery.capacity_wh,
        max_charge_w: p.battery.max_charge_w,
        max_discharge_w: p.battery.max_discharge_w,
        min_soc_pct: p.gate.min_soc_pct,
        max_soc_pct: p.battery.max_soc_pct,
        schedule: schedule.iter().map(|s| SimStep { ts: s.ts, power_w: s.power_w, dt_hours: (s.end_ts - s.ts) / 3_600_000.0 }).collect(),
        ..SimParams::default()
    });
    schedule
        .into_iter()
        .zip(sim)
        .filter_map(|(s, t)| {
            // S13-Planer P1: eine SoC-Begrenzung darf die Leistung nur Richtung null zurücknehmen. Steht der SoC schon unter
            // der Untergrenze, rechnet `simulate_soc` (wie Node) `min − soc` als Leistung aus – positiv, aus dem geplanten
            // Entladen würde Netzladen. Abweichung von Node: docs/abweichungen/S13-planer.md (S13-P1d).
            let adjusted = if t.clip_reason.is_none() {
                s.power_w
            } else if s.power_w < 0.0 {
                t.applied_power_w.min(0.0).max(s.power_w)
            } else {
                t.applied_power_w
            };
            // `Math.abs(x) < 1` (NaN → falsch: bleibt drin)
            if adjusted.abs() < 1.0 {
                return None;
            }
            Some(PlanSlot { power_w: round(adjusted), ..s })
        })
        .collect()
}
