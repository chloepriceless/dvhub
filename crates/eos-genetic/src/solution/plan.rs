//! `GeneticSolution.energy_management_plan()` → `EnergyManagementPlan` (`core/emplan.py`).
//!
//! Der GENETIC-Planbauer erzeugt nur zwei Anweisungsarten: `FRBCInstruction` (Hausakku und
//! E-Auto, Fill Rate Based Control) und `DDBCInstruction` (Haushaltsgeräte, RUN/OFF). Neue
//! Anweisung nur bei Wechsel von Betriebsart oder Faktor; beide ohne Dauer (gelten bis zur
//! nächsten), daher ist `valid_until` immer `null`.

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

use super::model::{GeneticSolution, pydt};
use super::{
    BatteryOperationMode, InstructionIds, SolutionContext, SolutionError, SplitMix64, add_seconds, battery_operation_from_solution, err,
    ev_device_id, format_pendulum, peak_shaving_threshold_w, slot_shaved_peak, soc_clamped_operation_factors, start_datetime,
    start_day_slot,
};

/// Diskriminator `type` der Anweisung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstructionType {
    #[serde(rename = "FRBCInstruction")]
    Frbc,
    #[serde(rename = "DDBCInstruction")]
    Ddbc,
}

/// Eine Plan-Anweisung (`FRBCInstruction` / `DDBCInstruction`), Felder in Python-Reihenfolge;
/// `resource_id` ist dort ein `computed_field` (Teil von `id` vor dem letzten `@`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanInstruction {
    /// `{resource_id}@{uuid4}`.
    pub id: String,
    /// Ausführungszeitpunkt (Zone `general.timezone`).
    #[serde(with = "pydt")]
    pub execution_time: DateTime<FixedOffset>,
    pub abnormal_condition: bool,
    #[serde(rename = "type")]
    pub kind: InstructionType,
    pub actuator_id: String,
    /// FRBC: `BatteryOperationMode` (z. B. `SELF_CONSUMPTION`); DDBC: `RUN`/`OFF`.
    pub operation_mode_id: String,
    /// Faktor 0–1 (Pydantic prüft `ge=0, le=1`).
    pub operation_mode_factor: f64,
    /// D (#1531): Netzbezugsschwelle der Spitzenkappung [W] (`FRBCInstruction`). Wie in der
    /// Referenz db8aa0a7 steht der Schlüssel an jeder FRBC-Anweisung: am Hausakku die Grenze des
    /// Wechselrichters (ohne Grenze `null`), am E-Auto immer `null`. `DDBCInstruction` kennt das Feld
    /// nicht (äußeres `None` = Schlüssel fehlt).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_or_null")]
    pub peak_shaving_threshold_w: Option<Option<f64>>,
    pub resource_id: String,
}

/// Vorhandener Schlüssel → `Some(Wert oder None)`; fehlt er, setzt `#[serde(default)]` `None`.
fn present_or_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}

/// `EnergyManagementPlan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyManagementPlan {
    /// `plan-genetic@<generated_at im pendulum-Format>`.
    pub id: String,
    #[serde(with = "pydt")]
    pub generated_at: DateTime<FixedOffset>,
    /// Früheste Ausführungszeit; ohne Anweisungen der Laufbeginn.
    #[serde(with = "pydt::opt")]
    pub valid_from: Option<DateTime<FixedOffset>>,
    #[serde(with = "pydt::opt")]
    pub valid_until: Option<DateTime<FixedOffset>>,
    pub instructions: Vec<PlanInstruction>,
    pub comment: Option<String>,
}

struct Ids {
    seeded: Option<SplitMix64>,
    list: std::vec::IntoIter<String>,
}

impl Ids {
    fn new(src: &InstructionIds) -> Self {
        match src {
            InstructionIds::Seeded(s) => Ids { seeded: Some(SplitMix64::new(*s)), list: Vec::new().into_iter() },
            InstructionIds::List(l) => Ids { seeded: None, list: l.clone().into_iter() },
        }
    }

    fn next(&mut self) -> Result<String, SolutionError> {
        match &mut self.seeded {
            Some(g) => Ok(g.next_uuid4()),
            None => self.list.next().map_or_else(|| err("instruction id list exhausted"), Ok),
        }
    }
}

struct Builder {
    ids: Ids,
    out: Vec<PlanInstruction>,
}

impl Builder {
    /// `threshold`: `peak_shaving_threshold_w` einer FRBC-Anweisung (`Some(None)` = `null`), `None`
    /// für DDBC (ohne das Feld).
    fn add(
        &mut self,
        kind: InstructionType,
        resource_id: &str,
        execution_time: DateTime<FixedOffset>,
        mode: &str,
        factor: f64,
        threshold: Option<Option<f64>>,
    ) -> Result<(), SolutionError> {
        if !(0.0..=1.0).contains(&factor) {
            return err(format!("operation_mode_factor {factor} not in [0, 1] ({resource_id}, {mode})"));
        }
        let uuid = self.ids.next()?;
        self.out.push(PlanInstruction {
            id: format!("{resource_id}@{uuid}"),
            execution_time,
            abnormal_condition: false,
            kind,
            actuator_id: resource_id.to_string(),
            operation_mode_id: mode.to_string(),
            operation_mode_factor: factor,
            peak_shaving_threshold_w: threshold,
            // `id.rsplit("@", 1)[0]`
            resource_id: resource_id.to_string(),
        });
        Ok(())
    }
}

/// Den Plan als Struktur bauen (Python `energy_management_plan()`).
pub fn energy_management_plan_struct(sol: &GeneticSolution, ctx: &SolutionContext) -> Result<EnergyManagementPlan, SolutionError> {
    let start = start_datetime(sol, ctx)?;
    let interval_s = sol.interval_seconds;
    let day_slot = start_day_slot(sol, &start, ctx).max(0) as usize;
    let mut b = Builder { ids: Ids::new(&ctx.instruction_ids), out: Vec::new() };
    let at = |slot: i64| add_seconds(&start, interval_s * slot).fixed_offset();

    // --- Hausakku
    if let Some(bat) = &sol.parameters.pv_battery {
        let rid = bat.device_id.as_str();
        // Mit Grenze trägt jede Akku-Anweisung sie als Schwelle, ab der ein gehaltener Akku kappt.
        let threshold = Some(peak_shaving_threshold_w(sol));
        let mut last: Option<(BatteryOperationMode, f64)> = None;
        for hour_idx in day_slot..sol.ac_charge.len() {
            let result_idx = hour_idx - day_slot;
            let soc_pct = sol.result.battery_soc_per_hour.get(result_idx).copied().unwrap_or(0.0);
            let export = sol.battery_grid_export_allowed.get(hour_idx).is_some_and(|&v| v != 0);
            let Some(&dc) = sol.dc_charge.get(hour_idx) else {
                return err(format!("list index out of range: dc_charge[{hour_idx}]"));
            };
            let Some(&dis) = sol.discharge_allowed.get(hour_idx) else {
                return err(format!("list index out of range: discharge_allowed[{hour_idx}]"));
            };
            let shaved = slot_shaved_peak(sol, result_idx);
            let (e_ac, e_dc, e_dis, e_exp) =
                soc_clamped_operation_factors(sol, sol.ac_charge[hour_idx], dc, dis != 0, soc_pct, export, shaved)?;
            let factor_in = sol.battery_grid_export_factor.get(hour_idx).copied().unwrap_or(1.0);
            let (mode, factor) = battery_operation_from_solution(e_ac, e_dc, e_dis, e_exp, factor_in)?;
            if last.is_some_and(|(m, f)| m == mode && f == factor) {
                continue;
            }
            last = Some((mode, factor));
            b.add(InstructionType::Frbc, rid, at(result_idx as i64), mode.as_str(), factor, threshold)?;
        }
    }

    // --- E-Auto
    if sol.ev_obj.is_some() {
        let rid = ev_device_id(sol, ctx);
        match &sol.ev_charge_hours_float {
            None => b.add(InstructionType::Frbc, &rid, at(0), BatteryOperationMode::Idle.as_str(), 1.0, Some(None))?,
            Some(rates) => {
                let mut last: Option<(BatteryOperationMode, f64)> = None;
                for (hour_idx, &rate) in rates.iter().enumerate() {
                    if hour_idx < day_slot {
                        continue;
                    }
                    let (mode, factor) = battery_operation_from_solution(rate, 0.0, false, false, 1.0)?;
                    if last.is_some_and(|(m, f)| m == mode && f == factor) {
                        continue;
                    }
                    last = Some((mode, factor));
                    b.add(InstructionType::Frbc, &rid, at((hour_idx - day_slot) as i64), mode.as_str(), factor, Some(None))?;
                }
            }
        }
    }

    // --- Haushaltsgeräte: Anweisung nur beim Wechsel OFF ↔ RUN
    for (rid, energy_wh) in sol.result.home_appliance_energy_wh.iter() {
        let running_slots = sol.result.home_appliance_running.get(rid).map_or(&[][..], |v| v.as_slice());
        let mut last: Option<bool> = None;
        for (slot, &energy) in energy_wh.iter().enumerate() {
            let running = running_slots.get(slot).copied().unwrap_or(energy > 0.0);
            if last != Some(running) {
                let mode = if running { "RUN" } else { "OFF" };
                b.add(InstructionType::Ddbc, rid, at(slot as i64), mode, 1.0, None)?;
                last = Some(running);
            }
        }
    }

    // `add_instruction` sortiert nach jedem Einfügen stabil nach Zeit = einmal stabil sortieren.
    let mut instructions = b.out;
    instructions.sort_by_key(|i| i.execution_time.timestamp_micros());
    let valid_from = match instructions.first() {
        Some(first) => Some(first.execution_time),
        None => Some(start.fixed_offset()),
    };
    let generated = ctx.generated_at_local();
    Ok(EnergyManagementPlan {
        id: format!("plan-genetic@{}", format_pendulum(&generated)),
        generated_at: generated.fixed_offset(),
        valid_from,
        valid_until: None,
        instructions,
        comment: Some("Energy management plan derived from GeneticSolution.".into()),
    })
}
