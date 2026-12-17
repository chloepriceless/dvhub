//! Lineare SoC-Simulation (Node `services/optimizer/battery-model.js` @84694cce, D-05/D-06/D-07).
//!
//! Positive Leistung = Laden, negative = Entladen; der Rundlauf-Wirkungsgrad gilt je zur Hälfte (Wurzel) beim Laden
//! und beim Entladen. Je Schritt: Leistung auf die Grenzen kappen, Energie mit Wirkungsgrad, SoC auf die Grenzen
//! kappen und die tatsächlich mögliche Leistung (`appliedPowerW`) zurückrechnen.

use crate::jsv::{num, round};
use serde_json::{Value, json};

/// Ein Schritt des Fahrplans (`{ts, powerW, dtHours}`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimStep {
    pub ts: f64,
    pub power_w: f64,
    pub dt_hours: f64,
}

/// Eingaben von `simulateSoc` mit den Node-Vorgaben.
#[derive(Clone, Debug, PartialEq)]
pub struct SimParams {
    pub initial_soc_pct: f64,
    pub capacity_wh: f64,
    pub round_trip_efficiency: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub min_soc_pct: f64,
    pub max_soc_pct: f64,
    pub schedule: Vec<SimStep>,
}

impl Default for SimParams {
    fn default() -> Self {
        SimParams {
            initial_soc_pct: f64::NAN,
            capacity_wh: f64::NAN,
            round_trip_efficiency: 0.92,
            max_charge_w: 3000.0,
            max_discharge_w: 3000.0,
            min_soc_pct: 10.0,
            max_soc_pct: 100.0,
            schedule: Vec::new(),
        }
    }
}

/// Grund der Kappung.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipReason {
    PowerMax,
    SocMin,
    SocMax,
}

impl ClipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ClipReason::PowerMax => "power_max",
            ClipReason::SocMin => "soc_min",
            ClipReason::SocMax => "soc_max",
        }
    }
}

/// Ein Punkt der SoC-Bahn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SocPoint {
    pub ts: f64,
    pub soc_pct: f64,
    pub power_w: f64,
    pub applied_power_w: f64,
    pub clip_reason: Option<ClipReason>,
}

impl SocPoint {
    pub fn to_json(&self) -> Value {
        json!({
            "ts": num(self.ts), "socPct": num(self.soc_pct), "powerW": num(self.power_w),
            "appliedPowerW": num(self.applied_power_w), "clipReason": self.clip_reason.map(ClipReason::as_str),
        })
    }
}

/// `simulateSoc(params)`.
pub fn simulate_soc(p: &SimParams) -> Vec<SocPoint> {
    let eff_charge = p.round_trip_efficiency.sqrt();
    let eff_discharge = p.round_trip_efficiency.sqrt();
    let mut soc_wh = (p.initial_soc_pct / 100.0) * p.capacity_wh;
    let mut out = Vec::with_capacity(p.schedule.len());
    for step in &p.schedule {
        let mut power_w = step.power_w;
        let mut clip = None;
        if power_w > p.max_charge_w {
            power_w = p.max_charge_w;
            clip = Some(ClipReason::PowerMax);
        }
        if power_w < -p.max_discharge_w {
            power_w = -p.max_discharge_w;
            clip = Some(ClipReason::PowerMax);
        }
        let energy_wh = if power_w > 0.0 {
            power_w * step.dt_hours * eff_charge
        } else if power_w < 0.0 {
            power_w * step.dt_hours / eff_discharge
        } else {
            0.0
        };
        let mut new_soc_wh = soc_wh + energy_wh;
        let min_wh = (p.min_soc_pct / 100.0) * p.capacity_wh;
        let max_wh = (p.max_soc_pct / 100.0) * p.capacity_wh;
        let mut applied = power_w;
        if new_soc_wh > max_wh {
            let actual = max_wh - soc_wh;
            if step.dt_hours > 0.0 && eff_charge > 0.0 {
                applied = actual / (step.dt_hours * eff_charge);
            }
            new_soc_wh = max_wh;
            clip = Some(ClipReason::SocMax);
        }
        if new_soc_wh < min_wh {
            let actual = min_wh - soc_wh;
            if step.dt_hours > 0.0 && eff_discharge > 0.0 {
                applied = actual * eff_discharge / step.dt_hours;
            }
            new_soc_wh = min_wh;
            clip = Some(ClipReason::SocMin);
        }
        soc_wh = new_soc_wh;
        out.push(SocPoint {
            ts: step.ts,
            soc_pct: round((soc_wh / p.capacity_wh) * 1000.0) / 10.0,
            power_w,
            applied_power_w: applied,
            clip_reason: clip,
        });
    }
    out
}
