//! Einfacher Ringpuffer für Telemetrie-Proben (Messbetrieb; die echte Speicherschicht kommt in M4).

use crate::poller::{CycleReport, MeterState, VictronState};
use serde::Serialize;
use std::collections::VecDeque;

#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    pub ts_ms: i64,
    pub grid_total_w: Option<f64>,
    pub grid_l1_w: Option<f64>,
    pub grid_l2_w: Option<f64>,
    pub grid_l3_w: Option<f64>,
    pub soc: Option<f64>,
    pub battery_power_w: Option<f64>,
    pub pv_total_w: f64,
    pub load_w: Option<f64>,
    pub grid_setpoint_w: Option<f64>,
    pub min_soc_pct: Option<f64>,
    pub max_discharge_w: Option<f64>,
    pub ac_input_limit_a: Option<f64>,
    pub cycle_us: u64,
    pub errors: u32,
}

impl Sample {
    pub fn from_state(m: &MeterState, v: &VictronState, rep: &CycleReport) -> Self {
        let g = |n: &str| v.values.get(n).copied().flatten();
        Self {
            ts_ms: m.updated_at.unwrap_or(rep.started_ms),
            grid_total_w: m.grid_total_w,
            grid_l1_w: m.grid_l1_w,
            grid_l2_w: m.grid_l2_w,
            grid_l3_w: m.grid_l3_w,
            soc: g("soc"),
            battery_power_w: g("batteryPowerW"),
            pv_total_w: v.pv_total_w,
            load_w: g("selfConsumptionW"),
            grid_setpoint_w: g("gridSetpointW"),
            min_soc_pct: g("minSocPct"),
            max_discharge_w: g("maxDischargeW"),
            ac_input_limit_a: g("acInputLimitA"),
            cycle_us: rep.duration_us,
            errors: rep.errors,
        }
    }
}

/// Ringpuffer fester Größe; älteste Probe fällt heraus.
#[derive(Debug)]
pub struct Ring {
    cap: usize,
    buf: VecDeque<Sample>,
    pub total: u64,
}

impl Ring {
    pub fn new(cap: usize) -> Self {
        Self { cap: cap.max(1), buf: VecDeque::with_capacity(cap.max(1)), total: 0 }
    }
    pub fn push(&mut self, s: Sample) {
        if self.buf.len() == self.cap {
            self.buf.pop_front();
        }
        self.buf.push_back(s);
        self.total += 1;
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn capacity(&self) -> usize {
        self.cap
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = &Sample> {
        self.buf.iter()
    }
    /// Alle Proben ab Index `from` (für stapelweises Wegschreiben).
    pub fn drain_since(&self, from_total: u64) -> Vec<Sample> {
        let skip = self.total.saturating_sub(from_total).min(self.buf.len() as u64) as usize;
        self.buf.iter().skip(self.buf.len() - skip).cloned().collect()
    }
}
