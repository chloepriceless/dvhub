//! Darf ein Akku mit Reserve in einem Slot ungeplanten Verbrauch decken (A-P09-46, `<id>_discharge_allowed`)?
//! Eigene Fassung der Idee aus Akkudoktor-EOS #1689 (`reserve_discharge_allowed`), nicht in Release 5ac39467.
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, simulate};
use crate::objective::Objective;
use crate::search::actions::{held_slots, open_discharge};
use crate::search::settings::SearchSettings;

/// So nah über der festen Reserve gilt der Akku als dort angekommen [%-Punkte].
pub const RESERVE_REACHED_PCT: f64 = 0.05;

/// Slots, in denen der Akku laut Plan an der festen Reserve steht (A-P09-43): am Slotende ist die nötige Reserve erreicht
/// oder unterschritten. Davor zählen auch Slots, in denen der Akku schon auf diesem Stand ruht (nachts vor dem Fenster).
/// DVhub setzt dort die Halteregel (`dvhub-optimizer` `outcome`, `eos_adapter::pull_grid_setpoints`). Unsere Ergänzung ohne
/// Python-Gegenstück (upstream kennt nur `reserve_discharge_allowed` ab Slot 0, Akkudoktor-EOS #1689); die Zählung der
/// Grenzen hält sich an die Reserve-Strafe der Zielfunktion.
pub fn fixed_reserve_holds(capacity_wh: f64, objective: &Objective, result: &SimulationResult, battery: usize) -> Vec<bool> {
    let slots = result.soc_pct.cols;
    let mut out = vec![false; slots];
    if objective.reserve_pct.cols == 0 {
        return out;
    }
    let end = |s: usize| {
        if s + 1 < slots { result.soc_pct[(battery, s + 1)] } else { result.final_soc_wh[battery] / capacity_wh * 100.0 }
    };
    for s in (0..slots).rev() {
        // Die Grenzen des Ziels zählen ab Slot 0 des Laufs, das Ergebnis einer Teilsimulation (`simulate` ab `start_slot`) erst
        // ab diesem Slot: dessen Slot `s` endet an Grenze `start_slot + s + 1` (wie die Reserve-Strafe in `objective`).
        let required = objective.reserve_pct[(battery, result.start_slot + s + 1)];
        let reached = required > 0.0 && end(s) <= required + RESERVE_REACHED_PCT;
        let resting = s + 1 < slots && out[s + 1] && (end(s) - end(s + 1)).abs() <= RESERVE_REACHED_PCT;
        out[s] = reached || resting;
    }
    out
}

/// Unterschied, der als keiner zählt [EUR].
const TOLERANCE_EUR: f64 = 1e-6;

/// Aussagen je Slot zu einem Akku mit Reserve.
#[derive(Clone, Debug, PartialEq)]
pub struct ReserveSlots {
    /// Der Plan lässt Entladen zu, oder er hält, obwohl Entladen in diesem Slot allein die Zielfunktion ohne ihren
    /// Reserveteil nicht verschlechtert.
    pub discharge_allowed: Vec<bool>,
    /// Der Plan hält den Akku nur, um die weiche Reserve zu schonen: wie oben, und Entladen griffe sie an.
    pub spares_soft_reserve: Vec<bool>,
}

/// Prüft je gehaltenem Slot, ob nur die Reserve dagegen spricht, ihn zu entladen. Der Versuch rechnet in seinem Slot ohne
/// Entladeboden der festen Reserve. Halten für einen teureren Slot bleibt `false`, ebenso die Haltezeit einer
/// Vollladung. Bei festem Preis kostet Entladen jetzt genau so viel wie später; auch dann hält nur die Reserve. `None`
/// ohne Reserve.
pub fn reserve_discharge_allowed(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    settings: &SearchSettings,
    battery: usize,
) -> Result<Option<ReserveSlots>, String> {
    let fixed = objective.settings.reserve_targets.get(battery).is_some_and(Option::is_some);
    if !fixed && objective.soft_reserve(battery).is_none() {
        return Ok(None);
    }
    let mut allowed: Vec<bool> = plan.battery_discharge_limit.row(battery).iter().map(|limit| *limit > 0.0).collect();
    let mut spares = vec![false; allowed.len()];
    let levels = settings.discharge_levels_of(battery);
    let Some(&top) = levels.last() else { return Ok(Some(ReserveSlots { discharge_allowed: allowed, spares_soft_reserve: spares })) };
    if problem.batteries[battery].max_discharge_power_w <= 0.0 {
        return Ok(Some(ReserveSlots { discharge_allowed: allowed, spares_soft_reserve: spares }));
    }
    let cost = |problem: &PlanningProblem, plan: &Plan| -> Result<(f64, f64), String> {
        let part = objective.evaluate(plan, &simulate(problem, plan, 0, None, None)?, None);
        Ok((part.total_eur - part.reserve_penalty_eur, part.reserve_penalty_eur))
    };
    let (base, base_penalty) = cost(problem, plan)?;
    for slot in held_slots(problem, battery)..problem.slots() {
        let at = (battery, slot);
        if allowed[slot] || plan.battery_grid_charge[at] != 0.0 || plan.battery_export[at] != 0.0 {
            continue;
        }
        let mut trial = plan.clone();
        open_discharge(problem, settings, &mut trial, battery, slot, top);
        let (total, penalty) = match &problem.batteries[battery].discharge_floor_pct {
            None => cost(problem, &trial)?,
            Some(floor) => {
                let mut open = problem.clone();
                let mut floor = floor.clone();
                if let Some(value) = floor.get_mut(slot) {
                    *value = 0.0;
                }
                open.batteries[battery].discharge_floor_pct = Some(floor);
                cost(&open.validated()?, &trial)?
            }
        };
        allowed[slot] = total <= base + TOLERANCE_EUR;
        spares[slot] = !fixed && allowed[slot] && penalty > base_penalty + TOLERANCE_EUR;
    }
    Ok(Some(ReserveSlots { discharge_allowed: allowed, spares_soft_reserve: spares }))
}
