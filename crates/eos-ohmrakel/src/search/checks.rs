//! Port von `optimization/search/checks.py` (Prüfung und Reparatur von Plänen).
// `!(x > 0.0)` steht bewusst so da: NaN verhält sich damit wie im Original.
#![allow(clippy::neg_cmp_op_on_partial_ord)]
use crate::devices::thermal::{ELECTRIC_LIMIT_TOLERANCE_W, RUN_TOLERANCE_W, clip_heat_plan};
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::simulate;
use crate::search::actions::{
    COL_DISCHARGE, COL_EXPORT, COL_GRID, COL_PV, ac_charge_possible, export_possible, held_action, held_slots, normalize_discharge,
    planned_levels, pv_limit_possible,
};
use crate::search::settings::{ApplianceSchedule, SearchSettings, SearchSpace};

/// Ein nicht erlaubter Wert eines Plans.
#[derive(Clone, Debug, PartialEq)]
pub struct Violation {
    /// `"battery"`, `"vehicle"`, `"thermal"` oder `"appliance"`
    pub device: String,
    pub index: usize,
    /// Slot (bei Haushaltsgeräten der Lauf)
    pub slot: usize,
    pub reason: String,
}

pub const TOLERANCE: f64 = 1e-9;
pub const THERMAL_TOLERANCE_W: f64 = 1e-6;

/// Erlaubte Stufen eines Akkus, jeweils mit 0 vorneweg: Netzladen, Entladen, Export.
fn allowed_levels(problem: &PlanningProblem, settings: &SearchSettings, battery: usize) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let with_zero = |levels: Vec<f64>| {
        let mut out = vec![0.0];
        out.extend(levels);
        out
    };
    let unit = &problem.batteries[battery];
    let grid = if ac_charge_possible(problem, battery) { planned_levels(problem, unit) } else { Vec::new() };
    let can_discharge = unit.max_discharge_power_w > 0.0;
    let discharge = if can_discharge { settings.discharge_levels_of(battery) } else { Vec::new() };
    let export = if export_possible(problem, battery) { settings.export_levels_of(battery) } else { Vec::new() };
    (with_zero(grid), with_zero(discharge), with_zero(export))
}

/// Liegt der Wert auf einer der Stufen? (NaN: nein)
fn on_levels(value: f64, levels: &[f64]) -> bool {
    !value.is_nan() && levels.iter().any(|level| (value - level).abs() <= TOLERANCE)
}

/// Nächste Stufe, bei Gleichstand die erste (tiefere); NaN wie `np.argmin`: die erste Stufe.
fn snap(value: f64, levels: &[f64]) -> f64 {
    let mut pick = levels[0];
    let mut best = (value - pick).abs();
    for &level in &levels[1..] {
        let distance = (value - level).abs();
        if distance < best {
            best = distance;
            pick = level;
        }
    }
    pick
}

/// Erlaubte Starts mit Mindestabstand zum vorigen Lauf.
fn start_options(window: &[i64], previous: Option<i64>, schedule: &ApplianceSchedule) -> Vec<i64> {
    window.iter().copied().filter(|&start| previous.is_none_or(|p| start >= schedule.next_start(p))).collect()
}

/// Die Halte-Slots einer Batterie ab Slot 0: wie Python (`checks.py`:94-110, :289-298) immer das
/// Problem-Feld `full_charge_hold_slots` über `held_slots` (`actions.py`:110-112), gezählt als
/// `min(max(halt, 0), slots)`. Das Objective-Fenster nutzen nur `objective_parts` und
/// `secure_full_charge` (`objective.py`:640-665, `warmstart.py`:323-337).
fn hold_window(problem: &PlanningProblem, battery: usize) -> usize {
    held_slots(problem, battery)
}

/// `_hold_broken` (`checks.py`:94-110): je Slot, ob ein Slot der gehaltenen Vollladung die Haltezeile
/// (`held_action`) nicht trägt.
fn hold_broken(problem: &PlanningProblem, battery: usize, grid: &[f64], discharge: &[f64], pv: &[f64], export: &[f64]) -> Vec<bool> {
    let hold = hold_window(problem, battery);
    let mut broken = vec![false; grid.len()];
    if hold > 0 {
        let wanted = held_action(problem, battery);
        let near = |value: f64, level: f64| (value - level).abs() <= TOLERANCE;
        for slot in 0..hold.min(broken.len()) {
            broken[slot] = !(near(grid[slot], wanted[COL_GRID])
                && near(discharge[slot], wanted[COL_DISCHARGE])
                && near(pv[slot], wanted[COL_PV])
                && near(export[slot], wanted[COL_EXPORT]));
        }
    }
    broken
}

/// Alle Verstöße gegen die erlaubten Steuerwerte (leer bei einem gültigen Plan). Der Prüfgrund
/// „full charge hold not kept“ (`checks.py`:158-166) zählt die Halte-Slots wie Python über
/// `held_slots`: das Problem-Feld `full_charge_hold_slots`.
pub fn check_plan(
    problem: &PlanningProblem,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
) -> Result<Vec<Violation>, String> {
    let own_space;
    let space = match space {
        Some(space) => space,
        None => {
            own_space = SearchSpace::default_for(problem);
            &own_space
        }
    };
    let own_settings;
    let settings = match settings {
        Some(settings) => settings,
        None => {
            own_settings = SearchSettings::default();
            &own_settings
        }
    };
    plan.validate(problem)?;
    let mut found: Vec<Violation> = Vec::new();
    let mut report = |device: &str, index: usize, slot: usize, reason: &str| {
        found.push(Violation { device: device.to_string(), index, slot, reason: reason.to_string() });
    };
    let tariff = &problem.feed_in_tariff_per_wh;
    let slots = problem.slots();

    for battery in 0..problem.batteries.len() {
        let (grid_levels, discharge_levels, export_levels) = allowed_levels(problem, settings, battery);
        let pv_switchable = settings.pv_switchable_of(battery);
        let limitable = pv_limit_possible(problem, settings, battery);
        let grid = plan.battery_grid_charge.row(battery);
        let discharge = plan.battery_discharge_limit.row(battery);
        let pv = plan.battery_pv_charge.row(battery);
        let export = plan.battery_export.row(battery);
        let hold = hold_broken(problem, battery, grid, discharge, pv, export);
        // Wie im Original: erst nach Grund, dann nach Slot geordnet.
        type Check<'a> = (&'a str, &'a dyn Fn(usize) -> bool);
        let checks: [Check; 11] = [
            ("grid charge level not allowed", &|t| !on_levels(grid[t], &grid_levels)),
            ("discharge ceiling not allowed", &|t| !on_levels(discharge[t], &discharge_levels) && !(export[t] > 0.0)),
            ("PV charge value not allowed", &|t| {
                let off = pv[t].abs() <= TOLERANCE;
                // Eine Obergrenze zwischen 0 und 1 gibt es nur bei begrenzbarem Akku; 0 nur mit Entladen (sonst ist es der Leerlauf).
                let ceiling = limitable && pv[t] >= 0.0 && pv[t] < 1.0 && (pv[t] > 0.0 || discharge[t] > 0.0);
                !((pv[t] - 1.0).abs() <= TOLERANCE || (pv_switchable && off) || (export[t] > 0.0 && off) || ceiling)
            }),
            ("export level not allowed", &|t| !(on_levels(export[t], &export_levels) && (export[t] <= 0.0 || tariff[t] > 0.0))),
            ("grid charging together with discharging", &|t| grid[t] > 0.0 && discharge[t] > 0.0),
            ("grid charging together with export", &|t| grid[t] > 0.0 && export[t] > 0.0),
            ("grid charging without PV charging", &|t| grid[t] > 0.0 && pv[t] < 1.0 - TOLERANCE),
            ("PV charging off together with discharging", &|t| {
                pv[t] <= TOLERANCE && discharge[t] > 0.0 && !(export[t] > 0.0) && !limitable
            }),
            ("export with PV charging on", &|t| export[t] > 0.0 && pv[t] > TOLERANCE),
            ("export with a discharge ceiling below 1", &|t| export[t] > 0.0 && (discharge[t] - 1.0).abs() > TOLERANCE),
            ("full charge hold not kept", &|t| hold[t]),
        ];
        for (reason, bad) in checks {
            for slot in (0..slots).filter(|&t| bad(t)) {
                report("battery", battery, slot, reason);
            }
        }
    }

    // Eine Wärme, die die Simulation nicht nehmen kann, wird vor dem Simulieren gemeldet; der Planer repariert sie.
    let mut broken = false;
    for (device, unit) in problem.thermal.iter().enumerate() {
        for (slot, bad) in unit.unsupported_heat(plan.thermal_heat_w.row(device)).into_iter().enumerate() {
            if bad {
                report("thermal", device, slot, "heat not finite or above the table");
                broken = true;
            }
        }
    }
    if broken {
        return Ok(found);
    }
    let result = simulate(problem, plan, 0, None, None)?;
    let batteries = problem.batteries.len();
    let available = &problem.kernel_arrays().storage_available;
    for (vehicle, unit) in problem.vehicles.iter().enumerate() {
        let charge = plan.vehicle_charge.row(vehicle);
        let mut levels = vec![0.0];
        levels.extend(planned_levels(problem, unit));
        let plugged = available.row(batteries + vehicle);
        let soc_wh = result.soc_wh.row(batteries + vehicle);
        for slot in (0..slots).filter(|&t| !on_levels(charge[t], &levels)) {
            report("vehicle", vehicle, slot, "charge level not allowed");
        }
        for slot in (0..slots).filter(|&t| charge[t] > 0.0 && plugged[t] <= 0.0) {
            report("vehicle", vehicle, slot, "charging while away");
        }
        let full_wh = unit.max_soc_pct / 100.0 * unit.capacity_wh;
        for slot in (0..slots).filter(|&t| charge[t] > 0.0 && soc_wh[t] >= full_wh - 1e-6) {
            report("vehicle", vehicle, slot, "charging at full state of charge");
        }
    }

    for (device, heat_pump) in problem.thermal.iter().enumerate() {
        let heat = plan.thermal_heat_w.row(device);
        for slot in (0..slots).filter(|&t| heat_pump.blocked[t] && heat[t] > THERMAL_TOLERANCE_W) {
            report("thermal", device, slot, "heat while blocked");
        }
        for slot in (0..slots).filter(|&t| heat[t] < -THERMAL_TOLERANCE_W) {
            report("thermal", device, slot, "heat below zero");
        }
        let thermal =
            result.thermal.as_ref().ok_or_else(|| "The simulation did not return results for the thermal devices.".to_string())?;
        // Die Elektrizität eines laufenden Slots, Startenergie eingeschlossen, bleibt in der Leistungsgrenze der Quelle
        // (was die Betriebstabelle allein nicht garantiert).
        let energy = thermal.electric_wh.row(device);
        for slot in (0..slots).filter(|&t| {
            let power = energy[t] / heat_pump.slot_hours[t];
            heat[t] > RUN_TOLERANCE_W && power > heat_pump.max_electric_power_w + ELECTRIC_LIMIT_TOLERANCE_W
        }) {
            report("thermal", device, slot, "electric power above the limit");
        }
    }

    for (index, schedule) in space.appliances.iter().enumerate() {
        let starts = plan.appliance_starts.row(index);
        let cycles = problem.appliance_cycles[index];
        let (count, windows) = schedule.runnable(cycles);
        let mut previous: Option<i64> = None;
        for cycle in 0..cycles {
            let start = starts[cycle];
            if cycle >= count {
                if start >= 0 {
                    report("appliance", index, cycle, "cycle cannot run");
                }
                continue;
            }
            if start < 0 {
                report("appliance", index, cycle, "cycle not run");
                continue;
            }
            let options = start_options(&windows[cycle], previous, schedule);
            if !options.contains(&start) {
                report("appliance", index, cycle, "start slot not allowed");
            }
            previous = Some(start);
        }
        for cycle in cycles..starts.len() {
            if starts[cycle] >= 0 {
                report("appliance", index, cycle, "start beyond the cycles");
            }
        }
    }
    Ok(found)
}

/// Bildet einen Plan auf die erlaubten Steuerwerte ab. Die Halte-Slots (Problem-Feld
/// `full_charge_hold_slots`, wie `_hold_broken` in `check_plan`) tragen die Haltezeile (`checks.py`:289-298).
pub fn repair_plan(
    problem: &PlanningProblem,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
) -> Result<Plan, String> {
    let own_space;
    let space = match space {
        Some(space) => space,
        None => {
            own_space = SearchSpace::default_for(problem);
            &own_space
        }
    };
    let own_settings;
    let settings = match settings {
        Some(settings) => settings,
        None => {
            own_settings = SearchSettings::default();
            &own_settings
        }
    };
    plan.validate(problem)?;
    space.check_cycles(problem)?;
    let mut repaired = plan.clone();
    let slots = problem.slots();
    for (device, heat_pump) in problem.thermal.iter().enumerate() {
        let clipped = clip_heat_plan(heat_pump, repaired.thermal_heat_w.row(device));
        repaired.thermal_heat_w.row_mut(device).copy_from_slice(&clipped);
    }
    for battery in 0..problem.batteries.len() {
        let (grid_levels, discharge_levels, export_levels) = allowed_levels(problem, settings, battery);
        let pv_switchable = settings.pv_switchable_of(battery);
        let limitable = pv_limit_possible(problem, settings, battery);
        for slot in 0..slots {
            let at = (battery, slot);
            let grid = snap(repaired.battery_grid_charge[at], &grid_levels);
            let mut discharge = snap(repaired.battery_discharge_limit[at], &discharge_levels);
            let mut export = snap(repaired.battery_export[at], &export_levels);
            if !(problem.feed_in_tariff_per_wh[slot] > 0.0) {
                export = 0.0;
            }
            let mut pv = if repaired.battery_pv_charge[at] > 0.5 { 1.0 } else { 0.0 };
            if limitable {
                let ceiling = repaired.battery_pv_charge[at];
                // Ein fehlender Wert lässt den Akku dort frei, wo er entlädt, wie ohne Grenze.
                pv = if ceiling.is_nan() { if discharge > 0.0 { 1.0 } else { pv } } else { ceiling.clamp(0.0, 1.0) };
            }
            if !pv_switchable && !(pv > 0.0 || (limitable && discharge > 0.0)) {
                pv = 1.0;
            }
            let charging = grid > 0.0;
            // Export nur mit voller Obergrenze und PV-Laden aus, Entladen sonst nur mit PV-Laden an (ohne PV-Grenze).
            if export > 0.0 {
                discharge = 1.0;
            }
            if discharge > 0.0 && !limitable {
                pv = 1.0;
            }
            if export > 0.0 {
                pv = 0.0;
            }
            repaired.battery_grid_charge[at] = grid;
            repaired.battery_discharge_limit[at] = if charging { 0.0 } else { discharge };
            repaired.battery_export[at] = if charging { 0.0 } else { export };
            repaired.battery_pv_charge[at] = if charging { 1.0 } else { pv };
        }
        // Die Halte-Slots tragen die Haltezeile (über dieselben Slots wie `_hold_broken` in `check_plan`).
        let hold = hold_window(problem, battery);
        if hold > 0 {
            let wanted = held_action(problem, battery);
            for slot in 0..hold {
                let at = (battery, slot);
                repaired.battery_grid_charge[at] = wanted[COL_GRID];
                repaired.battery_discharge_limit[at] = wanted[COL_DISCHARGE];
                repaired.battery_pv_charge[at] = wanted[COL_PV];
                repaired.battery_export[at] = wanted[COL_EXPORT];
            }
        }
    }
    let batteries = problem.batteries.len();
    let available = &problem.kernel_arrays().storage_available;
    for (vehicle, unit) in problem.vehicles.iter().enumerate() {
        let mut levels = vec![0.0];
        levels.extend(planned_levels(problem, unit));
        for slot in 0..slots {
            let charge = snap(repaired.vehicle_charge[(vehicle, slot)], &levels);
            repaired.vehicle_charge[(vehicle, slot)] = if available[(batteries + vehicle, slot)] > 0.0 { charge } else { 0.0 };
        }
    }
    if !problem.vehicles.is_empty() {
        let result = simulate(problem, &repaired, 0, None, None)?;
        for (vehicle, unit) in problem.vehicles.iter().enumerate() {
            let full_wh = unit.max_soc_pct / 100.0 * unit.capacity_wh;
            for slot in 0..slots {
                if result.soc_wh[(batteries + vehicle, slot)] >= full_wh - 1e-6 {
                    repaired.vehicle_charge[(vehicle, slot)] = 0.0;
                }
            }
        }
    }
    for (index, schedule) in space.appliances.iter().enumerate() {
        let cycles = problem.appliance_cycles[index];
        let (count, windows) = schedule.runnable(cycles);
        let mut previous: Option<i64> = None;
        for cycle in 0..cycles {
            if cycle >= count {
                repaired.appliance_starts[(index, cycle)] = -1;
                continue;
            }
            let options = start_options(&windows[cycle], previous, schedule);
            let mut wanted = repaired.appliance_starts[(index, cycle)];
            let Some(&first) = options.first() else {
                return Err(format!("No start slot for cycle {cycle} of appliance {index}."));
            };
            if wanted < 0 {
                wanted = first;
            }
            // `np.argmin`: bei gleichem Abstand der erste.
            let mut pick = first;
            for &option in &options {
                if (option - wanted).abs() < (pick - wanted).abs() {
                    pick = option;
                }
            }
            repaired.appliance_starts[(index, cycle)] = pick;
            previous = Some(pick);
        }
        for cycle in cycles..repaired.appliance_starts.cols {
            repaired.appliance_starts[(index, cycle)] = -1;
        }
    }
    normalize_discharge(problem, &repaired, settings, None)
}
