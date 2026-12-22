//! Port von `optimization/search/actions.py` (Aktionslisten der Einzelplanung).
use std::time::Instant;

use crate::arr::{Arr2, Arr3};
use crate::devices::storage::{StorageParams, levels_with_steps, np_interp};
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, simulate};
use crate::objective::Objective;
use crate::search::dpkernel::MANDATORY;
use crate::search::settings::SearchSettings;

pub const COL_GRID: usize = 0;
pub const COL_DISCHARGE: usize = 1;
pub const COL_PV: usize = 2;
pub const COL_EXPORT: usize = 3;
pub const N_COLUMNS: usize = 4;

/// Aktionen eines Geräts für jeden Slot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActionTable {
    /// `(slots, actions, 4)`
    pub values: Arr3<f64>,
    /// `(slots, actions)`, 1 = in diesem Slot sinnvoll, `MANDATORY` = gehaltene Vollladung, die einzige Aktion ihres Slots
    pub valid: Arr2<u8>,
    /// `(slots, actions)` zusätzliche Kosten [EUR]
    pub extra: Arr2<f64>,
}

/// Vergleich für `sorted()` über Stufen (nie NaN).
fn ascending(a: &f64, b: &f64) -> std::cmp::Ordering {
    a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
}

/// `count` Stufen, gleichmäßig über die Liste verteilt; die größte bleibt.
pub fn thin(levels: &[f64], count: usize) -> Vec<f64> {
    let mut ordered = levels.to_vec();
    ordered.sort_by(ascending);
    if count >= ordered.len() {
        return ordered;
    }
    // Python-`round` rundet .5 zur geraden Zahl.
    let mut picks: Vec<usize> = (0..count)
        .map(|j| {
            let place = ((j + 1) * ordered.len()) as f64 / count as f64;
            (place.round_ties_even() as i64 - 1).max(0) as usize
        })
        .collect();
    picks.sort_unstable();
    picks.dedup();
    picks.into_iter().map(|i| ordered[i]).collect()
}

/// Positive Ladestufen eines Speichers, aufsteigend und ohne Doppelte.
pub fn positive_levels(rates: &[f64]) -> Vec<f64> {
    let mut out: Vec<f64> = rates.iter().copied().filter(|&rate| rate > 0.0).collect();
    out.sort_by(ascending);
    out.dedup();
    out
}

/// Positive Ladestufen, die ein Plan haben darf, aufsteigend. Mit Bezugsgrenze gehören dazu auch die
/// Vielfachen von `charge_power_step_w` zwischen der kleinsten und der größten Stufe.
pub fn planned_levels(problem: &PlanningProblem, unit: &StorageParams) -> Vec<f64> {
    if problem.grid.import_limit_w.is_none() {
        return positive_levels(&unit.charge_rates);
    }
    positive_levels(&levels_with_steps(unit))
}

/// Kann der Akku über seinen Wechselrichter ins Netz einspeisen? Dazu braucht es Direktvermarktung,
/// eine Einspeisegrenze über 0 (oder keine), Entladeleistung und Kapazität.
pub fn export_possible(problem: &PlanningProblem, battery: usize) -> bool {
    let unit = &problem.batteries[battery];
    let limit = problem.grid.export_limit_w;
    problem.direct_marketing
        && limit.is_none_or(|limit| limit > 0.0)
        && unit.max_discharge_power_w > 0.0
        && unit.capacity_wh > 0.0
        && problem.inverters.iter().any(|unit| unit.battery_index == Some(battery) && unit.max_power_w > 0.0)
}

/// Kann der Wechselrichter des Akkus ihn aus dem Netz laden?
pub fn ac_charge_possible(problem: &PlanningProblem, battery: usize) -> bool {
    for inverter in &problem.inverters {
        if inverter.battery_index == Some(battery) {
            return inverter.ac_to_dc_efficiency > 0.0 && inverter.max_ac_charge_power_w.is_none_or(|limit| limit > 0.0);
        }
    }
    false
}

/// Darf ein Plan die PV-Ladeleistung des Akkus begrenzen, um die Einspeisegrenze zu füllen (EOS v0.4.2, `pv_limit_possible`)?
pub fn pv_limit_possible(problem: &PlanningProblem, settings: &SearchSettings, battery: usize) -> bool {
    let unit = &problem.batteries[battery];
    settings.pv_limitable_of(battery) && problem.grid.export_limit_w.is_some() && unit.max_charge_power_w > 0.0 && unit.capacity_wh > 0.0
}

/// `held_slots`: die Zahl der Slots ab Slot 0, in denen der Akku seine Vollladung hält.
pub fn held_slots(problem: &PlanningProblem, battery: usize) -> usize {
    let hold = problem.batteries[battery].full_charge_hold_slots;
    hold.clamp(0, problem.slots() as i64) as usize
}

/// `held_action`: Steuerwerte einer gehaltenen Vollladung: Netzladen auf höchster Stufe mit
/// PV-Laden, oder nur PV-Laden, wo der Wechselrichter nicht aus dem Netz laden kann; nie
/// Entladen und nie Export.
pub fn held_action(problem: &PlanningProblem, battery: usize) -> [f64; N_COLUMNS] {
    let unit = &problem.batteries[battery];
    let levels = if ac_charge_possible(problem, battery) { positive_levels(&unit.charge_rates) } else { Vec::new() };
    [levels.last().copied().unwrap_or(0.0), 0.0, 1.0, 0.0]
}

/// Simulierter Anteil jedes Slots (kleiner als 1 nur in Slot 0).
pub fn slot_scale(problem: &PlanningProblem) -> Vec<f64> {
    let mut scale = vec![1.0; problem.slots()];
    if let Some(first) = scale.first_mut() {
        *first = problem.first_slot_fraction;
    }
    scale
}

/// Je Slot die größte Stufe, deren Netzenergie noch in den freien Platz passt, sonst 0. Die Netzenergie
/// ist der Anteil an der Nennladeenergie, höchstens `max_energy_wh`: Die Simulation kappt die Stufe,
/// nicht die Nennenergie.
fn fill_level(levels: &[f64], energy_per_level_wh: &[f64], headroom_wh: &[f64], max_energy_wh: &[f64]) -> Vec<f64> {
    let mut fill = vec![0.0; headroom_wh.len()];
    for &level in levels {
        for t in 0..fill.len() {
            let energy = level * energy_per_level_wh[t];
            let energy = if max_energy_wh[t] < energy { max_energy_wh[t] } else { energy };
            if energy <= headroom_wh[t] {
                fill[t] = level;
            }
        }
    }
    fill
}

/// Wie [`fill_level`], aber schnell für viele aufsteigende Stufen.
fn fill_step(levels: &[f64], energy_per_level_wh: &[f64], headroom_wh: &[f64], max_energy_wh: &[f64]) -> Vec<f64> {
    (0..headroom_wh.len())
        .map(|t| {
            let wanted = headroom_wh[t] / energy_per_level_wh[t];
            // `np.searchsorted(..., side="right")` ordnet NaN hinter allen Stufen ein.
            let mut fitting = if wanted.is_nan() { levels.len() } else { levels.partition_point(|&level| level <= wanted) };
            // Die Rundung der Division darf keine Stufe ergeben, die nicht passt.
            if fitting > 0 && levels[fitting - 1] * energy_per_level_wh[t] > headroom_wh[t] {
                fitting -= 1;
            }
            if max_energy_wh[t] <= headroom_wh[t] {
                fitting = levels.len();
            }
            if fitting == 0 { 0.0 } else { levels[fitting - 1] }
        })
        .collect()
}

/// Je Slot die Energie, die ein Gerät innerhalb der Bezugsgrenze noch aus dem Netz ziehen darf [Wh].
/// Das Netzladen der Akkus, die Spitzen kappen, weicht jedem anderen Gerät.
pub fn import_headroom(problem: &PlanningProblem, baseline: &SimulationResult, shaves_peaks: bool) -> Result<Vec<f64>, String> {
    let limit_w = problem.grid.import_limit_w.ok_or("Import headroom requires a grid import limit.")?;
    let mut cut_wh = vec![0.0; baseline.grid_import_wh.len()];
    let mut any_cut = false;
    if !shaves_peaks {
        for battery in (0..problem.batteries.len()).filter(|&b| problem.batteries[b].peak_shaving) {
            any_cut = true;
            for (sum, energy) in cut_wh.iter_mut().zip(baseline.battery_grid_charge_ac_wh.row(battery)) {
                *sum += energy;
            }
        }
    }
    let scale = slot_scale(problem);
    Ok((0..scale.len())
        .map(|t| {
            let used_wh = baseline.grid_import_wh[t];
            let used_wh = if any_cut { used_wh - cut_wh[t] } else { used_wh };
            limit_w * problem.slot_duration_h * scale[t] - used_wh
        })
        .collect())
}

/// Plan ohne Netzladen, das die Bezugsgrenze auf null kürzt; ein solcher Slot ist gehalten. Geändert
/// wird er nur, wenn seine Simulation gleich bleibt.
pub fn drop_cut_charge(problem: &PlanningProblem, plan: &Plan) -> Result<Plan, String> {
    let cut: Vec<usize> = (0..problem.batteries.len()).filter(|&b| problem.batteries[b].peak_shaving).collect();
    let charges = cut.iter().any(|&b| plan.battery_grid_charge.row(b).iter().any(|&level| level != 0.0));
    let mut candidate = plan.clone();
    if problem.grid.import_limit_w.is_none() || !charges {
        return Ok(candidate);
    }
    let reference = simulate(problem, plan, 0, None, None)?;
    let storages = reference.soc_wh.rows;
    for &battery in &cut {
        let level = candidate.battery_grid_charge.row(battery).to_vec();
        let mut empty: Vec<bool> =
            (0..level.len()).map(|t| level[t] > 0.0 && reference.battery_grid_charge_ac_wh[(battery, t)] == 0.0).collect();
        // Die gehaltene Vollladung behält ihre eigene Aktion.
        let held = held_slots(problem, battery).min(level.len());
        empty[..held].fill(false);
        if !empty.contains(&true) {
            continue;
        }
        let mut trial = candidate.clone();
        for t in (0..level.len()).filter(|&t| empty[t]) {
            trial.battery_grid_charge[(battery, t)] = 0.0;
        }
        let result = simulate(problem, &trial, 0, None, Some(&reference.soc_wh))?;
        let mut any = false;
        for t in 0..level.len() {
            let same = empty[t]
                && result.grid_import_wh[t] == reference.grid_import_wh[t]
                && (0..storages).all(|storage| {
                    let at = (storage, t);
                    // Seit 0f55a853 auch die gespeicherte Energie (Fix b).
                    result.charge_raw_wh[at] == reference.charge_raw_wh[at]
                        && result.charge_stored_wh[at] == reference.charge_stored_wh[at]
                        && result.discharge_raw_wh[at] == reference.discharge_raw_wh[at]
                });
            any |= same;
            trial.battery_grid_charge[(battery, t)] = if same { 0.0 } else { level[t] };
        }
        if any {
            candidate = trial;
        }
    }
    Ok(candidate)
}

/// Kopie des Plans, in der ein Gerät nichts tut (Akku: kein Netzladen, Export, Entladen).
pub fn neutral_plan(plan: &Plan, battery: Option<usize>, vehicle: Option<usize>) -> Plan {
    let mut copy = plan.clone();
    if let Some(vehicle) = vehicle {
        copy.vehicle_charge.row_mut(vehicle).fill(0.0);
    }
    if let Some(battery) = battery {
        copy.battery_grid_charge.row_mut(battery).fill(0.0);
        copy.battery_export.row_mut(battery).fill(0.0);
        copy.battery_discharge_limit.row_mut(battery).fill(0.0);
    }
    copy
}

/// Hebt positive Entladeobergrenzen auf die größte Stufe, wo sie dieselbe Energie liefert.
pub fn normalize_discharge(
    problem: &PlanningProblem,
    plan: &Plan,
    settings: &SearchSettings,
    reference: Option<&SimulationResult>,
) -> Result<Plan, String> {
    let mut candidate = plan.clone();
    let mut own: Option<SimulationResult> = None;
    for battery in 0..problem.batteries.len() {
        let levels = settings.discharge_levels_of(battery);
        let Some(&top) = levels.last() else { continue };
        let ceiling = plan.battery_discharge_limit.row(battery);
        let export = plan.battery_export.row(battery);
        let eligible: Vec<bool> = (0..ceiling.len()).map(|t| ceiling[t] > 0.0 && ceiling[t] < top && export[t] == 0.0).collect();
        if !eligible.contains(&true) {
            continue;
        }
        if reference.is_none() && own.is_none() {
            own = Some(simulate(problem, plan, 0, None, None)?);
        }
        let Some(base) = reference.or(own.as_ref()) else { continue };
        let mut trial = candidate.clone();
        for t in 0..eligible.len() {
            if eligible[t] {
                trial.battery_discharge_limit[(battery, t)] = top;
            }
        }
        let result = simulate(problem, &trial, 0, None, Some(&base.soc_wh))?;
        let mut any = false;
        for t in 0..eligible.len() {
            let at = (battery, t);
            let equivalent = eligible[t]
                && result.discharge_raw_wh[at] == base.discharge_raw_wh[at]
                && result.discharge_dc_wh[at] == base.discharge_dc_wh[at]
                && result.battery_discharge_ac_wh[at] == base.battery_discharge_ac_wh[at];
            any |= equivalent;
            trial.battery_discharge_limit[at] = if equivalent { top } else { ceiling[t] };
        }
        if any {
            candidate = trial;
        }
    }
    Ok(candidate)
}

/// Zwei Pläne, die gleich viel kosten, unterscheiden sich um die Rundung ihrer Summen [EUR].
pub const ROUNDING_EUR: f64 = 1e-9;

/// `np.minimum` (NaN bleibt NaN).
fn np_minimum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a <= b {
        a
    } else {
        b
    }
}

/// Je Slot die PV-Obergrenze, die genau den Überschuss aufnimmt, der abgeregelt würde (EOS v0.4.2, `_export_limit_ceiling`).
///
/// Der Überschuss bleibt, während der Akku kein PV lädt: was Einspeisegrenze und Wechselrichter abschneiden, nach den anderen
/// Geräten laut Plan. 0, wo nichts abgeregelt wird; 1, wo der Akku nicht mehr als das Ganze aufnehmen kann.
/// `soc_wh`: Ladestand der Speicher zu Beginn jedes Slots; `None` für einen Akku, der in jedem Slot Energie hat (leer, wo er nicht
/// entladen darf).
pub fn export_limit_ceiling(
    problem: &PlanningProblem,
    plan: &Plan,
    battery: usize,
    discharge_limit: &[f64],
    soc_wh: Option<&Arr2<f64>>,
) -> Result<Vec<f64>, String> {
    let mut idle = neutral_plan(plan, Some(battery), None);
    idle.battery_pv_charge.row_mut(battery).fill(0.0);
    let unit = &problem.batteries[battery];
    let own_soc;
    let soc = match soc_wh {
        Some(soc) => soc,
        None => {
            // Aus dem ganzen Plan weggelassen, würde der Akku die Energie in den anderen verändern.
            let mut soc = simulate(problem, plan, 0, None, None)?.soc_wh;
            // Über dem Minimum würde ein Akku, der Spitzen kappt, selbst bei Grenze 0 entladen.
            let level_pct = if discharge_limit.iter().any(|&x| x != 0.0) { unit.max_soc_pct } else { unit.min_soc_pct };
            soc.row_mut(battery).fill(level_pct / 100.0 * unit.capacity_wh);
            own_soc = soc;
            &own_soc
        }
    };
    idle.battery_discharge_limit.row_mut(battery).copy_from_slice(discharge_limit);
    let result = simulate(problem, &idle, 0, None, Some(soc))?;
    let scale = slot_scale(problem);
    let slots = problem.slots();
    let batteries = result.battery_discharge_ac_wh.rows;
    let mut ceiling = Vec::with_capacity(slots);
    for t in 0..slots {
        // Die AC-Bilanz des Hauses ohne den Akku. Was keine andere Verwendung hat, wird abgeregelt.
        let mut discharged = result.battery_discharge_ac_wh[(0, t)];
        let mut charged = result.battery_pv_charge_wh[(0, t)];
        for b in 1..batteries {
            discharged += result.battery_discharge_ac_wh[(b, t)];
            charged += result.battery_pv_charge_wh[(b, t)];
        }
        let curtailed_wh =
            problem.pv_wh[t] + result.grid_import_wh[t] + discharged - result.load_wh[t] - charged - result.grid_export_wh[t];
        let rated_wh = unit.max_charge_power_w * problem.slot_duration_h * scale[t];
        // Weniger als ein Millionstel der Nennleistung ist Rundung, kein Überschuss.
        ceiling.push(if curtailed_wh > 1e-6 * rated_wh { np_minimum(curtailed_wh / rated_wh, 1.0) } else { 0.0 });
    }
    Ok(ceiling)
}

/// Die Slots, in denen zwei Simulationen in jedem Gerät und am Netz dieselbe Energie bewegen (`_same_slots`).
fn same_slots(result: &SimulationResult, reference: &SimulationResult, tolerance_wh: f64) -> Vec<bool> {
    let slots = result.grid_import_wh.len();
    let mut same = vec![true; slots];
    let apart = |a: f64, b: f64| (a - b).abs() > tolerance_wh;
    for t in 0..slots {
        if apart(result.grid_import_wh[t], reference.grid_import_wh[t]) || apart(result.grid_export_wh[t], reference.grid_export_wh[t]) {
            same[t] = false;
        }
    }
    for (a, b) in [
        (&result.charge_raw_wh, &reference.charge_raw_wh),
        (&result.charge_stored_wh, &reference.charge_stored_wh),
        (&result.discharge_raw_wh, &reference.discharge_raw_wh),
        (&result.discharge_dc_wh, &reference.discharge_dc_wh),
        (&result.battery_discharge_ac_wh, &reference.battery_discharge_ac_wh),
        (&result.battery_grid_charge_ac_wh, &reference.battery_grid_charge_ac_wh),
    ] {
        for row in 0..a.rows {
            for (t, flag) in same.iter_mut().enumerate() {
                if apart(a[(row, t)], b[(row, t)]) {
                    *flag = false;
                }
            }
        }
    }
    same
}

/// Wie viele Slots es bis zum letzten gibt, in dem PV abgeregelt wird; 0 ohne einen. `plan` lässt die Akkus warten.
fn slots_to_last_curtailed(problem: &PlanningProblem, plan: &Plan, batteries: &[usize]) -> Result<usize, String> {
    let slots = problem.slots();
    let mut curtailed = vec![false; slots];
    for &battery in batteries {
        let discharge = if problem.batteries[battery].max_discharge_power_w > 0.0 { 1.0 } else { 0.0 };
        for limit in [0.0, discharge] {
            let ceiling = export_limit_ceiling(problem, plan, battery, &vec![limit; slots], None)?;
            for (flag, value) in curtailed.iter_mut().zip(ceiling) {
                *flag |= value > 0.0;
            }
        }
    }
    Ok(curtailed.iter().rposition(|&flag| flag).map_or(0, |last| last + 1))
}

/// Akkus mit begrenzbarer PV-Ladeleistung (`pv_limit_possible`).
fn limitable_batteries(problem: &PlanningProblem, settings: &SearchSettings) -> Vec<usize> {
    (0..problem.batteries.len()).filter(|&battery| pv_limit_possible(problem, settings, battery)).collect()
}

/// Öffnet das Entladen eines Slots und ändert sonst nichts an der Aktion des Akkus. Das ist der einzige Weg, auf dem Reserve-Code
/// (`release_reserve`, `reserve_discharge_allowed`, das Nachspielen der Freigaben im Dienst) eine Aktion abwandelt: Mit begrenzbarer
/// PV-Ladeleistung gehört die PV-Obergrenze zum Entladen und bleibt (`release_pv_limit` entscheidet darüber), sonst lädt der Akku
/// wie in Python (EOS 0974b4cc) mit PV.
pub fn open_discharge(problem: &PlanningProblem, settings: &SearchSettings, plan: &mut Plan, battery: usize, slot: usize, top: f64) {
    plan.battery_discharge_limit[(battery, slot)] = top;
    if !pv_limit_possible(problem, settings, battery) {
        plan.battery_pv_charge[(battery, slot)] = 1.0;
    }
}

/// Plan ohne die PV-Obergrenzen nach dem letzten Slot, in dem PV abgeregelt wird (`end_waiting`).
/// Der Plan des letzten Laufs kann auf eine Spitze warten, die die neue Prognose nicht mehr hat.
pub fn end_waiting(problem: &PlanningProblem, plan: &Plan, settings: &SearchSettings) -> Result<Plan, String> {
    let batteries = limitable_batteries(problem, settings);
    if batteries.is_empty() || !batteries.iter().any(|&b| plan.battery_pv_charge.row(b).iter().any(|&x| x < 1.0)) {
        return Ok(plan.clone());
    }
    let mut waiting = plan.clone();
    for &b in &batteries {
        waiting.battery_pv_charge.row_mut(b).fill(0.0);
    }
    let last = slots_to_last_curtailed(problem, &waiting, &batteries)?;
    let mut ended = plan.clone();
    for &battery in &batteries {
        // Kein PV-Laden ohne Entladen ist der Leerlauf und Teil des Exportmodus.
        let hold = held_slots(problem, battery);
        for t in last..problem.slots() {
            let limited = plan.battery_pv_charge[(battery, t)] > 0.0 || plan.battery_discharge_limit[(battery, t)] > 0.0;
            if limited && plan.battery_export[(battery, t)] == 0.0 && t >= hold {
                ended.battery_pv_charge[(battery, t)] = 1.0;
            }
        }
    }
    Ok(ended)
}

/// Plan, in dem jeder Akku auf die abgeregelte PV wartet, als Startplan (`feed_in_first`). Mehrere Akkus können sich den Überschuss
/// gegenseitig abnehmen: Einer, der allein wartet, gewinnt nichts, und die Suche macht keinen Zug ohne Gewinn. `None` mit weniger
/// als zwei solchen Akkus oder wo nichts abgeregelt wird.
pub fn feed_in_first(problem: &PlanningProblem, plan: &Plan, settings: &SearchSettings) -> Result<Option<Plan>, String> {
    let mut waiting = plan.clone();
    let batteries = limitable_batteries(problem, settings);
    if batteries.len() < 2 {
        return Ok(None);
    }
    for &battery in &batteries {
        // Ohne Entladen ist kein PV-Laden der Leerlauf, der einen schaltbaren Akku braucht.
        let waits_always = settings.pv_switchable_of(battery);
        let hold = held_slots(problem, battery);
        for t in hold..problem.slots() {
            let waits = (plan.battery_discharge_limit[(battery, t)] > 0.0 || waits_always)
                && problem.pv_wh[t] > 0.0
                && plan.battery_grid_charge[(battery, t)] == 0.0;
            if waits {
                waiting.battery_pv_charge[(battery, t)] = 0.0;
            }
        }
    }
    let later = slots_to_last_curtailed(problem, &waiting, &batteries)?;
    if later == 0 {
        return Ok(None);
    }
    for battery in 0..problem.batteries.len() {
        for t in later..problem.slots() {
            waiting.battery_pv_charge[(battery, t)] = plan.battery_pv_charge[(battery, t)];
        }
    }
    Ok(Some(waiting))
}

/// Hebt die PV-Obergrenzen an, die der Plan nicht braucht, damit der Akku früh voll wird (`release_pv_limit`).
///
/// Wo mehr PV abgeregelt wird, als der Akku speichern kann, kostet es dasselbe, das Erste oder das Letzte zu speichern. Die
/// Prognose weiß nicht, welches kommt, also zählt das Erste: Jede Obergrenze nimmt mindestens das Abgeregelte, wenn die
/// Zielfunktion nicht steigt. Eine Obergrenze, die dann nicht bindet (voller Akku, weniger Überschuss als die Grenze), wird
/// angehoben, wenn die Simulation gleich bleibt: Ein echter Akku, der weniger hält oder mehr PV sieht als die Prognose, lädt
/// auch ohne sie. Eine Grenze, die PV einspeist, bleibt.
///
/// Nach `deadline` wird keine Grenze mehr einzeln versucht.
pub fn release_pv_limit(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    settings: &SearchSettings,
    deadline: Option<Instant>,
) -> Result<Plan, String> {
    let slots = problem.slots();
    let late = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
    let total = |candidate: &Plan, result: &SimulationResult| objective.evaluate(candidate, result, None).total_eur;
    let mut candidate = plan.clone();
    for battery in 0..problem.batteries.len() {
        let ceilings = plan.battery_pv_charge.row(battery).to_vec();
        // Mit Export gehört PV-Laden aus zum Modus, ohne PV darf ein ruhender Akku ruhen.
        let limited: Vec<bool> = (0..slots)
            .map(|t| {
                ceilings[t] < 1.0
                    && plan.battery_export[(battery, t)] == 0.0
                    && (ceilings[t] > 0.0 || plan.battery_discharge_limit[(battery, t)] > 0.0 || problem.pv_wh[t] > 0.0)
            })
            .collect();
        if !pv_limit_possible(problem, settings, battery) || !limited.contains(&true) {
            continue;
        }
        let mut reference = simulate(problem, &candidate, 0, None, None)?;
        let mut trial = candidate.clone();
        let needed =
            export_limit_ceiling(problem, &candidate, battery, plan.battery_discharge_limit.row(battery), Some(&reference.soc_wh))?;
        let raised: Vec<bool> = (0..slots).map(|t| limited[t] && needed[t] > ceilings[t]).collect();
        for t in (0..slots).filter(|&t| raised[t]) {
            trial.battery_pv_charge[(battery, t)] = needed[t];
        }
        let mut now_eur = total(&candidate, &reference);
        let result = simulate(problem, &trial, 0, None, None)?;
        if total(&trial, &result) <= now_eur + ROUNDING_EUR {
            candidate = trial;
            reference = result;
        } else {
            // Eine Obergrenze muss bleiben: die anderen anheben, die frühste zuerst.
            for slot in (0..slots).filter(|&t| raised[t]) {
                if late() {
                    break;
                }
                let mut trial = candidate.clone();
                trial.battery_pv_charge[(battery, slot)] = needed[slot];
                let result = simulate(problem, &trial, 0, None, None)?;
                let trial_eur = total(&trial, &result);
                if trial_eur <= now_eur + ROUNDING_EUR {
                    candidate = trial;
                    reference = result;
                    now_eur = trial_eur;
                }
            }
        }
        let mut trial = candidate.clone();
        for t in (0..slots).filter(|&t| limited[t]) {
            trial.battery_pv_charge[(battery, t)] = 1.0;
        }
        let result = simulate(problem, &trial, 0, None, Some(&reference.soc_wh))?;
        // Ein Akku an seiner oberen Grenze hat Platz für einen Rundungsfehler.
        let same = same_slots(&result, &reference, 1e-6);
        let free: Vec<bool> = (0..slots).map(|t| limited[t] && same[t]).collect();
        if !free.contains(&true) {
            continue;
        }
        let mut released = candidate.clone();
        for t in (0..slots).filter(|&t| free[t]) {
            released.battery_pv_charge[(battery, t)] = 1.0;
        }
        // Die Slots wurden einzeln verglichen: Die Rundungsfehler eines Slots reichen in den nächsten.
        now_eur = total(&candidate, &reference);
        let result = simulate(problem, &released, 0, None, None)?;
        if total(&released, &result) <= now_eur + ROUNDING_EUR {
            candidate = released;
            continue;
        }
        for slot in (0..slots).filter(|&t| free[t]) {
            if late() {
                break;
            }
            let mut released = candidate.clone();
            released.battery_pv_charge[(battery, slot)] = 1.0;
            let result = simulate(problem, &released, 0, None, None)?;
            if total(&released, &result) <= now_eur + ROUNDING_EUR {
                candidate = released;
            }
        }
    }
    Ok(candidate)
}

/// Erlaubt Entladen, wo der Plan einen Akku nur an seiner Reserve hält (`release_reserve`).
///
/// Im Reservefenster stoppt die Simulation geplantes Entladen an der Reserve (der Entladeuntergrenze,
/// [`StorageParams::discharge_floor_pct`]). Ein gehaltener Slot (kein Netzladen, kein Export, kein
/// Entladen) bekommt die größte Entladegrenze mit PV-Laden an, und nur, wenn seine Simulation in
/// allen verglichenen Feldern (inklusive `charge_stored_wh`) gleich bleibt. Wie Python 0974b4cc
/// entscheidet allein die unveränderte Simulation über die Freigabe, nicht der Startladestand:
/// auch ein Halten über der Untergrenze wird freigegeben, sobald es die Simulation nicht ändert. Das Pflicht-Halten
/// einer Vollladung behält seine Aktion (EOS d461b80d). Ein Akku mit begrenzbarer PV-Ladeleistung behält seine PV-Obergrenze.
pub fn release_reserve(
    problem: &PlanningProblem,
    plan: &Plan,
    settings: &SearchSettings,
    reference: Option<&SimulationResult>,
) -> Result<Plan, String> {
    let floors = &problem.kernel_arrays().storage_floor;
    let mut candidate = plan.clone();
    let mut own: Option<SimulationResult> = None;
    let slots = problem.slots();
    for (battery, unit) in problem.batteries.iter().enumerate() {
        let levels = settings.discharge_levels_of(battery);
        let Some(&top) = levels.last() else { continue };
        if unit.max_discharge_power_w <= 0.0 || unit.capacity_wh <= 0.0 {
            continue;
        }
        let min_soc_wh = unit.min_soc_pct / 100.0 * unit.capacity_wh;
        let mut held: Vec<bool> = (0..slots)
            .map(|t| {
                floors[(battery, t)] > min_soc_wh
                    && plan.battery_discharge_limit[(battery, t)] == 0.0
                    && plan.battery_grid_charge[(battery, t)] == 0.0
                    && plan.battery_export[(battery, t)] == 0.0
            })
            .collect();
        // Die gehaltene Vollladung behält ihre Aktion (EOS d461b80d `actions.py` `release_reserve`).
        for t in held.iter_mut().take(held_slots(problem, battery)) {
            *t = false;
        }
        if !held.contains(&true) {
            continue;
        }
        if reference.is_none() && own.is_none() {
            own = Some(simulate(problem, plan, 0, None, None)?);
        }
        let Some(base) = reference.or(own.as_ref()) else { continue };
        let mut trial = candidate.clone();
        for t in (0..slots).filter(|&t| held[t]) {
            open_discharge(problem, settings, &mut trial, battery, t, top);
        }
        let result = simulate(problem, &trial, 0, None, Some(&base.soc_wh))?;
        let same = same_slots(&result, base, 0.0);
        let same: Vec<bool> = (0..slots).map(|t| held[t] && same[t]).collect();
        if same.contains(&true) {
            let mut released = candidate.clone();
            for t in (0..slots).filter(|&t| same[t]) {
                released.battery_discharge_limit[(battery, t)] = top;
                released.battery_pv_charge[(battery, t)] = trial.battery_pv_charge[(battery, t)];
            }
            candidate = released;
        }
    }
    Ok(candidate)
}

/// Aktionsliste eines Akkus gegen den aktuellen Plan der anderen Geräte.
/// `levels_count`: jede Stufenliste auf so viele Einträge ausdünnen (Paarzüge).
pub fn battery_actions(
    problem: &PlanningProblem,
    objective: &Objective,
    settings: &SearchSettings,
    plan: &Plan,
    battery: usize,
    levels_count: Option<usize>,
) -> Result<ActionTable, String> {
    let slots = problem.slots();
    let unit = &problem.batteries[battery];
    let scale = slot_scale(problem);
    let slot_h = problem.slot_duration_h;
    let inverter =
        problem.inverters.iter().find(|i| i.battery_index == Some(battery)).ok_or_else(|| format!("No inverter for battery {battery}."))?;

    let mut grid_levels = if ac_charge_possible(problem, battery) { positive_levels(&unit.charge_rates) } else { Vec::new() };
    let can_discharge = unit.max_discharge_power_w > 0.0 && unit.capacity_wh > 0.0;
    let mut discharge_levels = if can_discharge { settings.discharge_levels_of(battery) } else { Vec::new() };
    let mut export_levels = if export_possible(problem, battery) { settings.export_levels_of(battery) } else { Vec::new() };
    let all_grid_levels = grid_levels.clone();
    if let Some(count) = levels_count {
        grid_levels = thin(&grid_levels, count);
        discharge_levels = thin(&discharge_levels, count);
        export_levels = thin(&export_levels, count);
    }

    let cost_per_level = objective.break_even_cost_per_level(battery);
    // (Netz, Entladen, PV, Export), dazu Rang der Entladestufe und Export-Kennzeichen.
    let mut rows: Vec<([f64; N_COLUMNS], Option<usize>, bool)> = Vec::new();
    let pv_switchable = settings.pv_switchable_of(battery);
    let top_discharge = discharge_levels.last().copied().unwrap_or(0.0);
    // Was neben einem leeren Akku abgeregelt wird und, wo es mehr ist, neben einem entladenden. Jede Spalte mit der Entladegrenze,
    // die zu ihr gehört.
    let mut ceilings: Vec<(f64, Vec<f64>)> = Vec::new();
    if pv_limit_possible(problem, settings, battery) {
        let resting = export_limit_ceiling(problem, plan, battery, &vec![0.0; slots], None)?;
        ceilings.push((0.0, resting.clone()));
        if top_discharge > 0.0 {
            ceilings.push((top_discharge, resting.clone()));
            let discharging = export_limit_ceiling(problem, plan, battery, &vec![top_discharge; slots], None)?;
            let more: Vec<bool> = (0..slots).map(|t| discharging[t] > resting[t] + 1e-9).collect();
            if more.contains(&true) {
                ceilings.push((top_discharge, (0..slots).map(|t| if more[t] { discharging[t] } else { 0.0 }).collect()));
            }
        }
    }
    // Ohne Abregelung gibt es keinen Platz zu schaffen.
    let curtailed: Vec<bool> = (0..slots).map(|t| ceilings.iter().any(|(_, ceiling)| ceiling[t] != 0.0)).collect();
    let limits_pv = curtailed.contains(&true);
    // Ohne Entladen ist gar kein PV-Laden der Leerlauf: nur für einen schaltbaren Akku.
    let feeds_all = limits_pv && (top_discharge > 0.0 || pv_switchable);
    if feeds_all {
        // Zuerst, damit sie einen Gleichstand gewinnt: Ein Akku, der ohnehin kein PV nimmt, steht den Plänen der anderen dann nicht
        // im Weg. `release_pv_limit` hebt eine solche Grenze am Ende an.
        rows.push(([0.0, top_discharge, 0.0, 0.0], None, false));
    }
    if pv_switchable {
        rows.push(([0.0, 0.0, 0.0, 0.0], None, false));
    }
    rows.push(([0.0, 0.0, 1.0, 0.0], None, false));
    for &level in &grid_levels {
        rows.push(([level, 0.0, 1.0, 0.0], None, false));
    }
    for (rank, &level) in discharge_levels.iter().enumerate() {
        rows.push(([0.0, level, 1.0, 0.0], Some(rank), false));
    }
    for &level in &export_levels {
        rows.push(([0.0, 1.0, 0.0, level], None, true));
    }

    // Danach folgt eine Spalte „Netzgrenze auffüllen“ und, wenn möglich, je eine „Einspeisegrenze auffüllen“.
    let fill = rows.len();
    let count = if limits_pv { fill + 1 + ceilings.len() } else { fill + 1 };
    let mut values = Arr3::filled(slots, count, N_COLUMNS, 0.0);
    let mut valid = Arr2::filled(slots, count, 1u8);
    let mut extra = Arr2::filled(slots, count, 0.0);
    for slot in 0..slots {
        for (index, (row, _, is_export)) in rows.iter().enumerate() {
            for column in 0..N_COLUMNS {
                values[(slot, index, column)] = row[column];
            }
            extra[(slot, index)] = row[COL_GRID] * cost_per_level[slot];
            if *is_export {
                valid[(slot, index)] = u8::from(problem.feed_in_tariff_per_wh[slot] > 0.0);
            }
        }
        valid[(slot, fill)] = 0;
    }

    // Nur bei einem Akku mit festem Entladewirkungsgrad: Obergrenzen weglassen, die den
    // Bedarf sicher decken (der schlechteste Wechselrichter-Wirkungsgrad ist die Grenze).
    if !discharge_levels.is_empty() && problem.batteries.len() == 1 && levels_count.is_none() && unit.discharging_efficiency_curve.is_none()
    {
        let neutral = neutral_plan(plan, Some(battery), None);
        let baseline = simulate(problem, &neutral, 0, None, None)?;
        // Der gehaltene Akku kann hier schon die Last über der Bezugsgrenze gedeckt haben.
        let need_wh: Vec<f64> = baseline
            .grid_import_wh
            .iter()
            .zip(baseline.battery_discharge_ac_wh.row(battery))
            .map(|(import, covered)| import + covered)
            .collect();
        let mut efficiency: Option<f64> = None;
        for &(_, point) in inverter.dc_to_ac_efficiency_curve.iter().flatten() {
            if efficiency.is_none_or(|lowest| point < lowest) {
                efficiency = Some(point);
            }
        }
        let efficiency = efficiency.unwrap_or(inverter.dc_to_ac_efficiency);
        for slot in 0..slots {
            let guaranteed_ac_wh = unit.max_discharge_power_w * slot_h * scale[slot] * (unit.discharging_efficiency * efficiency);
            for (index, (_, rank, _)) in rows.iter().enumerate() {
                if let Some(rank) = *rank {
                    let limiting = discharge_levels[rank] * guaranteed_ac_wh <= need_wh[slot];
                    valid[(slot, index)] = u8::from(need_wh[slot] > 0.0 && (limiting || rank == discharge_levels.len() - 1));
                }
            }
        }
    }

    if !grid_levels.is_empty() && problem.grid.import_limit_w.is_some() {
        let neutral = neutral_plan(plan, Some(battery), None);
        let baseline = simulate(problem, &neutral, 0, None, None)?;
        let headroom = import_headroom(problem, &baseline, unit.peak_shaving)?;
        // Python `max(x, 1e-9)`
        let divisor = if 1e-9 > inverter.ac_to_dc_efficiency { 1e-9 } else { inverter.ac_to_dc_efficiency };
        let rated: Vec<f64> = scale.iter().map(|part| unit.max_charge_power_w * slot_h * part).collect();
        let max_energy: Vec<f64> =
            scale.iter().map(|part| inverter.max_ac_charge_power_w.map_or(f64::INFINITY, |limit_w| limit_w * slot_h * part)).collect();
        let level_fill = if unit.charge_power_step_w.is_none() {
            let per_level: Vec<f64> = rated.iter().map(|energy| energy / divisor).collect();
            fill_level(&all_grid_levels, &per_level, &headroom, &max_energy)
        } else {
            // Die feinen Stufen lassen keine Reserve: den freien Platz so umrechnen wie die Simulation.
            let curve = inverter.ac_to_dc_efficiency_curve.as_deref().filter(|curve| !curve.is_empty());
            let dc_headroom: Vec<f64> = (0..slots)
                .map(|slot| {
                    let ac_to_dc = match curve {
                        Some(curve) => {
                            let rated_wh = inverter.max_power_w * slot_h * scale[slot];
                            np_interp(curve, if rated_wh > 0.0 { headroom[slot] / rated_wh } else { 1.0 })
                        }
                        None => inverter.ac_to_dc_efficiency,
                    };
                    headroom[slot] * ac_to_dc
                })
                .collect();
            let max_dc: Vec<f64> = max_energy.iter().map(|energy| energy * inverter.ac_to_dc_efficiency).collect();
            fill_step(&planned_levels(problem, unit), &rated, &dc_headroom, &max_dc)
        };
        for slot in 0..slots {
            let level = level_fill[slot];
            values[(slot, fill, COL_GRID)] = level;
            values[(slot, fill, COL_PV)] = 1.0;
            extra[(slot, fill)] = level * cost_per_level[slot];
            valid[(slot, fill)] = u8::from(level > 0.0 && !grid_levels.contains(&level));
        }
    }
    if limits_pv {
        for (offset, (discharge, ceiling)) in ceilings.iter().enumerate() {
            let column = fill + 1 + offset;
            for slot in 0..slots {
                values[(slot, column, COL_DISCHARGE)] = *discharge;
                values[(slot, column, COL_PV)] = ceiling[slot];
                // 1 ist gewöhnliches PV-Laden.
                valid[(slot, column)] = u8::from(ceiling[slot] > 0.0 && ceiling[slot] < 1.0);
            }
        }
    }
    if feeds_all {
        // Alle PV einspeisen schafft Platz für das, was später abgeregelt wird. Ohne PV ändert es nichts.
        let last = curtailed.iter().rposition(|&flag| flag).unwrap_or(0);
        for slot in 0..slots {
            valid[(slot, 0)] = u8::from(problem.pv_wh[slot] > 0.0 && slot <= last);
        }
    }
    let hold = held_slots(problem, battery);
    if hold > 0 {
        // Die gehaltene Vollladung lässt nur ihre eigene Aktion: eine der Zeilen vor dem Fill, nie den Fill oder eine PV-Obergrenze.
        let wanted = held_action(problem, battery);
        for slot in 0..hold {
            for index in 0..fill {
                let same = (0..N_COLUMNS).all(|column| (values[(slot, index, column)] - wanted[column]).abs() <= 1e-12);
                valid[(slot, index)] = if same { MANDATORY } else { 0 };
            }
            for index in fill..count {
                valid[(slot, index)] = 0;
            }
        }
    }
    Ok(ActionTable { values, valid, extra })
}

/// Aktionsliste eines E-Autos: seine Ladestufen, solange es angesteckt ist.
pub fn vehicle_actions(problem: &PlanningProblem, plan: &Plan, vehicle: usize, levels_count: Option<usize>) -> Result<ActionTable, String> {
    let slots = problem.slots();
    let unit = &problem.vehicles[vehicle];
    let scale = slot_scale(problem);
    let slot_h = problem.slot_duration_h;
    let all_levels = positive_levels(&unit.charge_rates);
    let levels = match levels_count {
        None => all_levels.clone(),
        Some(count) => thin(&all_levels, count),
    };
    let count = 1 + levels.len() + 1;
    let fill = count - 1;
    let mut values = Arr3::filled(slots, count, N_COLUMNS, 0.0);
    let mut valid = Arr2::filled(slots, count, 0u8);
    let available = problem.kernel_arrays().storage_available.row(problem.batteries.len() + vehicle);
    for slot in 0..slots {
        valid[(slot, 0)] = 1;
        for (index, &level) in levels.iter().enumerate() {
            values[(slot, 1 + index, COL_GRID)] = level;
            valid[(slot, 1 + index)] = u8::from(available[slot] > 0.0);
        }
    }
    if !levels.is_empty() && problem.grid.import_limit_w.is_some() {
        let neutral = neutral_plan(plan, None, Some(vehicle));
        let baseline = simulate(problem, &neutral, 0, None, None)?;
        let headroom = import_headroom(problem, &baseline, false)?;
        let per_level: Vec<f64> = scale.iter().map(|part| unit.max_charge_power_w * slot_h * part).collect();
        let unlimited = vec![f64::INFINITY; slots];
        let level_fill = if unit.charge_power_step_w.is_none() {
            fill_level(&all_levels, &per_level, &headroom, &unlimited)
        } else {
            fill_step(&planned_levels(problem, unit), &per_level, &headroom, &unlimited)
        };
        for slot in 0..slots {
            let level = level_fill[slot];
            values[(slot, fill, COL_GRID)] = level;
            valid[(slot, fill)] = u8::from(level > 0.0 && available[slot] > 0.0 && !levels.contains(&level));
        }
    }
    Ok(ActionTable { values, valid, extra: Arr2::filled(slots, count, 0.0) })
}
