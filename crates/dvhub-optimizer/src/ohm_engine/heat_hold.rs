//! Ersetzen ungültiger Heizpläne (`optimization/planner.py::_hold_valid_heat`, OHMRAKEL fab6332f).
//!
//! Die Vorbereitung eines Wärmeplans beendet einen Lauf nie: Für jedes Gerät mit einem Verstoß wird
//! sein Wärmeplan durch den ersten gültigen ersetzt – aus der Reihenfolge: der aus dem letzten Lauf
//! gehaltene Plan (`start`, bereits verschoben), der reparierte Plan der Suche (`clip_heat_plan`),
//! keine Wärme. Verstöße anderer Geräte bleiben stehen; das Ergebnis trägt den Zielwert des
//! ersetzten Plans.

use std::collections::BTreeMap;

use eos_ohmrakel::devices::thermal::clip_heat_plan;
use eos_ohmrakel::kernel::problem::{Plan, PlanningProblem};
use eos_ohmrakel::kernel::simulate::simulate;
use eos_ohmrakel::objective::Objective;
use eos_ohmrakel::search::checks::check_plan;
use eos_ohmrakel::search::search::SearchResult;
use eos_ohmrakel::search::settings::{SearchSettings, SearchSpace};

/// Ersetzt den Wärmeplan jedes Wärmegeräts, das die erlaubten Werte verletzt (siehe Modul).
///
/// Gibt das Ergebnis mit ersetztem Plan (Verstöße anderer Geräte bleiben) und die Zahl der Verstöße
/// je ersetztem Wärmegerät zurück (Gerät → Zahl).
pub fn hold_valid_heat(
    problem: &PlanningProblem,
    objective: &Objective,
    space: &SearchSpace,
    settings: &SearchSettings,
    found: SearchResult,
    start: Option<&Plan>,
) -> Result<(SearchResult, BTreeMap<usize, usize>), String> {
    let slots = problem.slots();
    let mut plan = found.plan.clone();
    let mut held: BTreeMap<usize, usize> = BTreeMap::new();
    let mut violations: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for violation in &found.violations {
        if violation.device == "thermal" {
            violations.entry(violation.index).or_default().push(violation.reason.clone());
        }
    }
    for (device, reasons) in &violations {
        let device = *device;
        let unit = &problem.thermal[device];
        let mut candidates: Vec<Vec<f64>> = Vec::new();
        if let Some(start) = start {
            candidates.push(start.thermal_heat_w.row(device).to_vec());
        }
        candidates.push(clip_heat_plan(unit, found.plan.thermal_heat_w.row(device)));
        candidates.push(vec![0.0; slots]);
        for heat in &candidates {
            plan.thermal_heat_w.row_mut(device).copy_from_slice(heat);
            let checked = check_plan(problem, &plan, Some(space), Some(settings))?;
            if !checked.iter().any(|v| v.device == "thermal" && v.index == device) {
                break;
            }
        }
        held.insert(device, reasons.len());
    }
    let result = simulate(problem, &plan, 0, None, None)?;
    let objective = objective.evaluate(&plan, &result, None);
    let violations = check_plan(problem, &plan, Some(space), Some(settings))?;
    Ok((SearchResult { plan, objective, start_objective: found.start_objective, stats: found.stats, trace: found.trace, violations }, held))
}
