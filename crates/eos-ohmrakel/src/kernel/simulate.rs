//! Simulation eines Plans: einzeln, ab einem Slot, und im Stapel (Port von `optimization/kernel/simulate.py`).
use crate::arr::{Arr2, Arr3};
use crate::devices::thermal::{comfort_hours, run_thermal};
use crate::kernel::core;
use crate::kernel::problem::{Plan, PlanningProblem};

/// Zustand der Wärmegeräte zu Beginn eines Slots (für eine Simulation ab dort).
#[derive(Clone, Debug, PartialEq)]
pub struct ThermalStart {
    /// Temperaturen je Wärmegerät.
    pub temperature_c: Vec<Vec<f64>>,
    /// Laufanteil jeder Wärmepumpe im Slot davor (0 … 1).
    pub share: Vec<f64>,
}

/// Verläufe der Wärmegeräte eines simulierten Plans.
#[derive(Clone, Debug, PartialEq)]
pub struct ThermalResult {
    pub start_slot: usize,
    /// Je Gerät `(Slots - start_slot + 1, Zustände)`: Temperaturen zu Beginn jedes Slots und nach dem letzten [°C].
    pub temperature_c: Vec<Arr2<f64>>,
    /// `(Geräte, Slots - start_slot)` [W].
    pub heat_w: Arr2<f64>,
    /// Elektrische Energie je Slot [Wh] (auch in der Last des Hauses).
    pub electric_wh: Arr2<f64>,
    pub share: Arr2<f64>,
    pub under_kh: Vec<f64>,
    pub over_kh: Vec<f64>,
    pub protection_kh: Vec<f64>,
    pub initial_share: Vec<f64>,
}

impl ThermalResult {
    /// Wärmezustand zu Beginn von `slot` (im simulierten Bereich).
    pub fn state_at(&self, slot: usize) -> Result<ThermalStart, String> {
        let index = slot.checked_sub(self.start_slot).filter(|i| *i <= self.heat_w.cols);
        let Some(index) = index else {
            return Err(format!("Slot {slot} is outside of the simulated thermal range."));
        };
        let share = (0..self.heat_w.rows).map(|d| if index > 0 { self.share[(d, index - 1)] } else { self.initial_share[d] }).collect();
        Ok(ThermalStart { temperature_c: self.temperature_c.iter().map(|t| t.row(index).to_vec()).collect(), share })
    }
}

/// Zeitreihen und Summen eines simulierten Plans (Felder wie im Original).
/// Slotreihen decken `start_slot … slots - 1` ab; Gerätefelder haben die Form `(Geräte, Slots)`,
/// Akkus vor E-Autos.
#[derive(Clone, Debug)]
pub struct SimulationResult {
    pub start_slot: usize,
    pub load_wh: Vec<f64>,
    pub grid_import_wh: Vec<f64>,
    pub grid_export_wh: Vec<f64>,
    pub cost_eur: Vec<f64>,
    pub revenue_eur: Vec<f64>,
    pub losses_wh: Vec<f64>,
    pub appliance_wh: Vec<f64>,
    pub import_price_per_wh: Vec<f64>,
    pub feed_in_tariff_per_wh: Vec<f64>,
    pub import_excess_wh: Vec<f64>,
    pub export_curtailed_wh: Vec<f64>,
    /// PV, die weder lädt noch durch die Wechselrichter passt [Wh] (Zusatz, nicht in Python).
    pub inverter_curtailed_wh: Vec<f64>,
    pub energy_balance_residual_wh: Vec<f64>,
    pub vehicle_loss_wh: Vec<f64>,
    pub soc_pct: Arr2<f64>,
    pub vehicle_soc_pct: Arr2<f64>,
    pub soc_wh: Arr2<f64>,
    pub battery_power_w: Arr2<f64>,
    pub battery_discharge_ac_wh: Arr2<f64>,
    pub battery_pv_charge_wh: Arr2<f64>,
    pub battery_grid_charge_ac_wh: Arr2<f64>,
    pub vehicle_power_w: Arr2<f64>,
    pub charge_raw_wh: Arr2<f64>,
    pub charge_stored_wh: Arr2<f64>,
    pub discharge_raw_wh: Arr2<f64>,
    pub discharge_dc_wh: Arr2<f64>,
    pub final_soc_wh: Vec<f64>,
    pub total_cost_eur: f64,
    pub total_revenue_eur: f64,
    pub total_balance_eur: f64,
    pub total_losses_wh: f64,
    pub total_import_excess_wh: f64,
    pub total_export_curtailed_wh: f64,
    /// Verläufe der Wärmegeräte, `None` ohne Wärmegeräte.
    pub thermal: Option<ThermalResult>,
}

/// Summen vieler Pläne, je Feld ein Wert pro Plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatchResult {
    pub total_cost_eur: Vec<f64>,
    pub total_revenue_eur: Vec<f64>,
    pub total_balance_eur: Vec<f64>,
    pub total_losses_wh: Vec<f64>,
    pub total_import_excess_wh: Vec<f64>,
    pub total_export_curtailed_wh: Vec<f64>,
}

/// Ladestand aller Speicher bei Slot 0 [Wh], Akkus vor E-Autos.
pub fn initial_state(problem: &PlanningProblem) -> Vec<f64> {
    problem.kernel_arrays().initial_soc_wh.clone()
}

/// Zustand der Wärmegeräte bei Slot 0.
pub fn initial_thermal_state(problem: &PlanningProblem) -> ThermalStart {
    ThermalStart {
        temperature_c: problem.thermal.iter().map(|u| u.initial_temperature_c.clone()).collect(),
        share: problem.thermal.iter().map(|u| if u.initial_running { 1.0 } else { 0.0 }).collect(),
    }
}

/// Simuliert die Wärmegeräte eines Plans ab `start_slot`.
pub fn simulate_thermal(
    problem: &PlanningProblem,
    plan: &Plan,
    start_slot: usize,
    start: Option<&ThermalStart>,
) -> Result<ThermalResult, String> {
    let slots = problem.slots();
    let length = slots - start_slot;
    let devices = problem.thermal.len();
    let initial;
    let start = match start {
        Some(start) => start,
        None if start_slot != 0 => return Err("A thermal simulation from a later slot needs its start state.".to_string()),
        None => {
            initial = initial_thermal_state(problem);
            &initial
        }
    };
    let mut temperatures = Vec::new();
    let mut heat = Arr2::filled(devices, length, 0.0);
    let mut electric = Arr2::filled(devices, length, 0.0);
    let mut share = Arr2::filled(devices, length, 0.0);
    let mut measures = Arr2::filled(devices, 3, 0.0);
    for (device, unit) in problem.thermal.iter().enumerate() {
        let heat_row = plan.thermal_heat_w.row(device);
        let run = run_thermal(unit, start_slot, &start.temperature_c[device], start.share[device], heat_row);
        if run.status != 0 {
            return Err(format!(
                "Thermal device {device}: the heat {:.1} W of slot {} is outside of its operating table.",
                heat_row[run.status - 1],
                run.status - 1
            ));
        }
        measures.row_mut(device).copy_from_slice(&comfort_hours(&run.temperatures, start_slot, unit));
        electric.row_mut(device).copy_from_slice(&run.electric_wh);
        share.row_mut(device).copy_from_slice(&run.share);
        heat.row_mut(device).copy_from_slice(&heat_row[start_slot..]);
        temperatures.push(run.temperatures);
    }
    Ok(ThermalResult {
        start_slot,
        temperature_c: temperatures,
        heat_w: heat,
        electric_wh: electric,
        share,
        under_kh: (0..devices).map(|d| measures[(d, 0)]).collect(),
        over_kh: (0..devices).map(|d| measures[(d, 1)]).collect(),
        protection_kh: (0..devices).map(|d| measures[(d, 2)]).collect(),
        initial_share: start.share.clone(),
    })
}

/// Elektrizität aller Wärmegeräte je Slot des ganzen Horizonts [Wh].
pub fn thermal_load_wh(problem: &PlanningProblem, result: &ThermalResult) -> Vec<f64> {
    let mut load = vec![0.0; problem.slots()];
    for index in 0..result.electric_wh.cols {
        // `sum(axis=0)`: Zeile für Zeile addiert.
        let mut total = result.electric_wh[(0, index)];
        for device in 1..result.electric_wh.rows {
            total += result.electric_wh[(device, index)];
        }
        load[result.start_slot + index] = total;
    }
    load
}

/// Last des Hauses für einen Stapel, dessen Pläne ihre Wärmepläne teilen: Grundlast plus Elektrizität der Wärmegeräte.
/// `None`, wenn sich die Wärmepläne unterscheiden (jeder braucht dann seine eigene Last).
pub fn shared_thermal_load(problem: &PlanningProblem, plans: &[Plan]) -> Result<Option<Vec<f64>>, String> {
    if problem.thermal.is_empty() || plans.is_empty() {
        return Ok(Some(problem.load_wh.clone()));
    }
    let first = &plans[0].thermal_heat_w;
    if plans[1..].iter().any(|plan| plan.thermal_heat_w != *first) {
        return Ok(None);
    }
    let result = simulate_thermal(problem, &plans[0], 0, None)?;
    let heat = thermal_load_wh(problem, &result);
    Ok(Some(problem.load_wh.iter().zip(&heat).map(|(l, h)| l + h).collect()))
}

/// Simuliert einen Plan ab `start_slot`.
///
/// `initial_soc_wh` ist der Ladestand aller Speicher zu Beginn von `start_slot` (Vorgabe: der
/// Anfangszustand, nur bei Slot 0). Mit `slot_soc_wh` der Form `(Speicher, slots - start_slot)`
/// beginnt jeder Slot mit diesem Bezugsladestand. Wärme ab einem späteren Slot braucht [`simulate_from`].
pub fn simulate(
    problem: &PlanningProblem,
    plan: &Plan,
    start_slot: usize,
    initial_soc_wh: Option<&[f64]>,
    slot_soc_wh: Option<&Arr2<f64>>,
) -> Result<SimulationResult, String> {
    simulate_from(problem, plan, start_slot, initial_soc_wh, None, slot_soc_wh)
}

/// Wie [`simulate`], mit dem Zustand der Wärmegeräte zu Beginn von `start_slot` (`initial_thermal`).
pub fn simulate_from(
    problem: &PlanningProblem,
    plan: &Plan,
    start_slot: usize,
    initial_soc_wh: Option<&[f64]>,
    initial_thermal: Option<&ThermalStart>,
    slot_soc_wh: Option<&Arr2<f64>>,
) -> Result<SimulationResult, String> {
    let slots = problem.slots();
    if start_slot > slots {
        return Err(format!("start_slot {start_slot} is outside of 0 ... {slots}."));
    }
    let mut soc = match initial_soc_wh {
        Some(state) => state.to_vec(),
        None if start_slot != 0 => return Err("A simulation from a later slot needs initial_soc_wh.".to_string()),
        None => initial_state(problem),
    };
    let batteries = problem.batteries.len();
    let storages = batteries + problem.vehicles.len();
    if soc.len() != storages {
        return Err(format!("initial_soc_wh needs {storages} values, got {}.", soc.len()));
    }
    let length = slots - start_slot;
    if let Some(reference) = slot_soc_wh
        && (reference.rows, reference.cols) != (storages, length)
    {
        return Err(format!("slot_soc_wh needs shape ({storages}, {length}), got ({}, {}).", reference.rows, reference.cols));
    }
    plan.validate(problem)?;
    let mut thermal = None;
    let mut thermal_load = None;
    if !problem.thermal.is_empty() {
        let result = simulate_thermal(problem, plan, start_slot, initial_thermal)?;
        let heat = thermal_load_wh(problem, &result);
        thermal_load = Some(problem.load_wh.iter().zip(&heat).map(|(l, h)| l + h).collect::<Vec<f64>>());
        thermal = Some(result);
    }
    let load_wh: &[f64] = thermal_load.as_deref().unwrap_or(&problem.load_wh);
    let mut series = Arr2::filled(core::N_SERIES, length, 0.0);
    let mut device = Arr3::filled(storages, core::N_DEVICE, length, 0.0);
    let mut totals = [0.0; core::N_TOTALS];
    let data = problem.kernel_arrays();
    core::run_plan(
        start_slot,
        &mut soc,
        &data.constants,
        &problem.pv_wh,
        load_wh,
        &problem.import_price_per_wh,
        &problem.feed_in_tariff_per_wh,
        data.load_axis,
        data.load_levels,
        data.load_values,
        &data.storage_fields,
        &data.storage_tables,
        &data.storage_rates,
        &data.storage_available,
        &data.storage_floor,
        batteries,
        &data.inverter_fields,
        &data.curve_x,
        &data.curve_y,
        &data.run_energy,
        &data.run_slots,
        &data.pinned,
        &plan.battery_grid_charge,
        &plan.battery_discharge_limit,
        &plan.battery_pv_charge,
        &plan.battery_export,
        &plan.vehicle_charge,
        &plan.appliance_starts,
        &mut series,
        &mut device,
        &mut totals,
        slot_soc_wh,
        f64::INFINITY,
    );
    let slot_h = problem.slot_duration_h;
    let hours = |index: usize| {
        let scale = if start_slot == 0 && index == 0 { problem.first_slot_fraction } else { 1.0 };
        slot_h * scale
    };
    let row = |kind: usize| series.row(kind).to_vec();
    // Feld der Geräte `first..last` aus einer Funktion von (Gerät, Slot).
    let grid = |first: usize, last: usize, value: &dyn Fn(usize, usize) -> f64| Arr2 {
        rows: last - first,
        cols: length,
        data: (first..last).flat_map(|storage| (0..length).map(move |index| value(storage, index))).collect(),
    };
    let column = |first: usize, last: usize, kind: usize| grid(first, last, &|storage, index| device[(storage, kind, index)]);
    Ok(SimulationResult {
        start_slot,
        load_wh: row(core::SR_LOAD),
        grid_import_wh: row(core::SR_IMPORT),
        grid_export_wh: row(core::SR_FEED_IN),
        cost_eur: row(core::SR_COST),
        revenue_eur: row(core::SR_REVENUE),
        losses_wh: row(core::SR_LOSSES),
        appliance_wh: row(core::SR_APPLIANCE),
        import_price_per_wh: problem.import_price_per_wh[start_slot..].to_vec(),
        feed_in_tariff_per_wh: problem.feed_in_tariff_per_wh[start_slot..].to_vec(),
        import_excess_wh: row(core::SR_IMPORT_EXCESS),
        export_curtailed_wh: row(core::SR_EXPORT_CURTAILED),
        inverter_curtailed_wh: row(core::SR_INVERTER_CURTAILED),
        energy_balance_residual_wh: row(core::SR_BALANCE_RESIDUAL),
        vehicle_loss_wh: row(core::SR_VEHICLE_LOSS),
        soc_pct: column(0, batteries, core::DV_SOC_PCT),
        vehicle_soc_pct: column(batteries, storages, core::DV_SOC_PCT),
        soc_wh: column(0, storages, core::DV_SOC_WH),
        // Leistung auf der Speicherseite: Rohenergie des Slots durch die simulierten Stunden.
        battery_power_w: grid(0, batteries, &|storage, index| {
            (device[(storage, core::DV_CHARGE_RAW, index)] - device[(storage, core::DV_DISCHARGE_RAW, index)]) / hours(index)
        }),
        battery_discharge_ac_wh: column(0, batteries, core::DV_DISCHARGE_AC),
        battery_pv_charge_wh: column(0, batteries, core::DV_PV_CHARGE_RAW),
        battery_grid_charge_ac_wh: column(0, batteries, core::DV_GRID_CHARGE_AC),
        vehicle_power_w: grid(batteries, storages, &|storage, index| device[(storage, core::DV_CHARGE_RAW, index)] / hours(index)),
        charge_raw_wh: column(0, storages, core::DV_CHARGE_RAW),
        charge_stored_wh: column(0, storages, core::DV_CHARGE_STORED),
        discharge_raw_wh: column(0, storages, core::DV_DISCHARGE_RAW),
        discharge_dc_wh: column(0, storages, core::DV_DISCHARGE_DC),
        final_soc_wh: soc,
        total_cost_eur: totals[core::TO_COST],
        total_revenue_eur: totals[core::TO_REVENUE],
        total_balance_eur: totals[core::TO_BALANCE],
        total_losses_wh: totals[core::TO_LOSSES],
        total_import_excess_wh: totals[core::TO_IMPORT_EXCESS],
        total_export_curtailed_wh: totals[core::TO_EXPORT_CURTAILED],
        thermal,
    })
}

/// Simuliert viele Pläne ab Slot 0; die Summen sind gleich denen von `simulate` je Plan.
pub fn simulate_batch(problem: &PlanningProblem, plans: &[Plan]) -> Result<BatchResult, String> {
    for plan in plans {
        plan.validate(problem)?;
    }
    let Some(load) = shared_thermal_load(problem, plans)? else {
        // Verschiedene Wärmepläne: jeder Plan braucht seine eigene Last.
        let mut batch = BatchResult::default();
        for plan in plans {
            let single = simulate(problem, plan, 0, None, None)?;
            batch.total_cost_eur.push(single.total_cost_eur);
            batch.total_revenue_eur.push(single.total_revenue_eur);
            batch.total_balance_eur.push(single.total_balance_eur);
            batch.total_losses_wh.push(single.total_losses_wh);
            batch.total_import_excess_wh.push(single.total_import_excess_wh);
            batch.total_export_curtailed_wh.push(single.total_export_curtailed_wh);
        }
        return Ok(batch);
    };
    let data = problem.kernel_arrays();
    let mut totals = Arr2::filled(plans.len(), core::N_TOTALS, 0.0);
    core::run_batch(
        &data.initial_soc_wh,
        &data.constants,
        &problem.pv_wh,
        &load,
        &problem.import_price_per_wh,
        &problem.feed_in_tariff_per_wh,
        data.load_axis,
        data.load_levels,
        data.load_values,
        &data.storage_fields,
        &data.storage_tables,
        &data.storage_rates,
        &data.storage_available,
        &data.storage_floor,
        problem.batteries.len(),
        &data.inverter_fields,
        &data.curve_x,
        &data.curve_y,
        &data.run_energy,
        &data.run_slots,
        &data.pinned,
        plans,
        &mut totals,
    );
    let column = |kind: usize| (0..plans.len()).map(|plan| totals[(plan, kind)]).collect();
    Ok(BatchResult {
        total_cost_eur: column(core::TO_COST),
        total_revenue_eur: column(core::TO_REVENUE),
        total_balance_eur: column(core::TO_BALANCE),
        total_losses_wh: column(core::TO_LOSSES),
        total_import_excess_wh: column(core::TO_IMPORT_EXCESS),
        total_export_curtailed_wh: column(core::TO_EXPORT_CURTAILED),
    })
}
