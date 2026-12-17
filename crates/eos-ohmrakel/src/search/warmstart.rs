//! Port von `optimization/search/warmstart.py`: leerer Plan, verschobener letzter Plan, Regelstart der
//! E-Autos, gesicherte Vollladung und der Wärme-Startplan nach Zeitablauf.
use std::cmp::Ordering;

use crate::arr::Arr2;
use crate::devices::thermal::{RUN_TOLERANCE_W, ThermalParams, fit_electric_limit};
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::simulate;
use crate::objective::{N_VALUE_COLUMNS, Objective, VS_EUR_PER_WH, VS_LOWER_WH, VS_UPPER_WH, held_full_charge_soc};
use crate::search::actions::{ac_charge_possible, positive_levels};
use crate::search::checks::repair_plan;
use crate::search::settings::{SearchSettings, SearchSpace};

mod numpy_rng;

/// Zwei Tage beim kürzesten unterstützten Takt: Die rollenden Fenster begrenzen Arbeit und Platz des Startplans.
pub const HEAT_SEED_WINDOW_SLOTS: usize = 192;

/// Wärme für einen ungeheizten Raum, wenn die Zeit ablief, bevor die Quelle eingeplant war [W].
///
/// Sucht die wärmste erreichbare Bahn mit der erlaubten Wärme je Slot (ein frischer Verdichterstart wird vorsichtig
/// überall mitgerechnet, wo er laufen darf) und kürzt ihre Wärme von früh nach spät, solange genug bleibt, um die
/// künftigen Komfort- und Schutzminima zu halten. Lange Horizonte laufen in überlappenden Fenstern.
///
/// Hinweis: Das Original rechnet die Matrixprodukte mit numpy (BLAS); hier stehen einfache Schleifen. Der Weg läuft nur
/// nach Zeitablauf (nie ohne Zeitbudget), und der Wächter der Suche entscheidet über den Plan.
pub fn thermal_rule_heat(unit: &ThermalParams, unheated_room_c: &[f64], electric_budget_wh: &[f64]) -> Vec<f64> {
    let slots = unit.slots();
    let mut target: Vec<f64> = (0..slots).map(|t| unit.comfort_min_c[(t + 1).min(slots - 1)]).collect();
    for (t, value) in target.iter_mut().enumerate() {
        // Platz für Rundung in der vollen Simulation, die die Untergrenze direkt vergleicht.
        let protection = unit.protection_min_c[(t + 1).min(slots - 1)] + 1e-6;
        if protection > *value || protection.is_nan() {
            *value = protection;
        }
    }
    let mut heat = vec![0.0; slots];
    let mut top = unit.heat_limit_w();
    if !top.iter().any(|&t| t != 0.0) || !unheated_room_c.iter().zip(&target).any(|(room, target)| room < target) {
        return heat;
    }
    for slot in 0..slots {
        if top[slot] > RUN_TOLERANCE_W && (unit.max_electric_power_w.is_finite() || electric_budget_wh[slot].is_finite()) {
            let previous = if slot == 0 && unit.initial_running { 1.0 } else { 0.0 };
            top[slot] = fit_electric_limit(unit, slot, top[slot], previous, electric_budget_wh[slot]);
        }
    }
    let states = unit.states();
    let mut added_temperature = vec![0.0; states];
    let mut first = 0;
    while first < slots {
        let last = (first + HEAT_SEED_WINDOW_SLOTS).min(slots);
        let next_first = if last == slots { last } else { (first + last) / 2 };
        let window_heat = trim_heat_window(
            unit,
            first,
            &unheated_room_c[first..last],
            &target[first..last],
            top[first..last].to_vec(),
            &added_temperature,
        );
        heat[first..next_first].copy_from_slice(&window_heat[..next_first - first]);
        if next_first < slots {
            for slot in first..next_first {
                let moved = mat_vec(&unit.dynamics_a, slot, &added_temperature);
                added_temperature = (0..states).map(|i| moved[i] + unit.dynamics_b[(slot, i)] * heat[slot]).collect();
            }
        }
        first = next_first;
    }
    heat
}

/// `dynamics_a[slot] @ vector`.
fn mat_vec(a: &crate::arr::Arr3<f64>, slot: usize, vector: &[f64]) -> Vec<f64> {
    (0..vector.len())
        .map(|i| {
            let mut sum = 0.0;
            for (k, v) in vector.iter().enumerate() {
                sum += a[(slot, i, k)] * v;
            }
            sum
        })
        .collect()
}

/// Kürzt die größte Wärme innerhalb eines Startplan-Fensters, die Wirkung früherer Wärme eingeschlossen.
fn trim_heat_window(
    unit: &ThermalParams,
    window_start: usize,
    unheated_room_c: &[f64],
    target: &[f64],
    mut heat: Vec<f64>,
    added_temperature: &[f64],
) -> Vec<f64> {
    let slots = heat.len();
    let states = unit.states();
    // Jede Spalte gibt die Änderung der späteren Raumtemperaturen durch ein Watt in diesem Slot.
    let mut room_gain = Arr2::filled(slots, slots, 0.0);
    let mut gain = Arr2::filled(states, slots, 0.0);
    let mut room_c = unheated_room_c.to_vec();
    let mut added = added_temperature.to_vec();
    for slot in 0..slots {
        let at = window_start + slot;
        added = mat_vec(&unit.dynamics_a, at, &added);
        room_c[slot] += added[0];
        let mut moved = Arr2::filled(states, slot, 0.0);
        for i in 0..states {
            for col in 0..slot {
                let mut sum = 0.0;
                for k in 0..states {
                    sum += unit.dynamics_a[(at, i, k)] * gain[(k, col)];
                }
                moved[(i, col)] = sum;
            }
        }
        for i in 0..states {
            for col in 0..slot {
                gain[(i, col)] = moved[(i, col)];
            }
            gain[(i, slot)] = unit.dynamics_b[(at, i)];
        }
        for col in 0..=slot {
            room_gain[(slot, col)] = gain[(0, col)];
        }
    }
    for i in 0..slots {
        let mut sum = 0.0;
        for j in 0..slots {
            sum += room_gain[(i, j)] * heat[j];
        }
        room_c[i] += sum;
    }
    let minimum: Vec<f64> = target.iter().zip(&room_c).map(|(&t, &r)| if r < t || r.is_nan() { r } else { t }).collect();
    for slot in 0..slots {
        if heat[slot] <= RUN_TOLERANCE_W {
            continue;
        }
        let mut removable = heat[slot];
        for later in slot..slots {
            let response = room_gain[(later, slot)];
            if response > 0.0 {
                let diff = room_c[later] - minimum[later];
                let slack = if diff > 0.0 || diff.is_nan() { diff } else { 0.0 };
                let ratio = slack / response;
                if ratio < removable || ratio.is_nan() {
                    removable = ratio;
                }
            }
        }
        heat[slot] -= removable;
        for later in slot..slots {
            room_c[later] -= removable * room_gain[(later, slot)];
        }
    }
    for value in &mut heat {
        if *value <= RUN_TOLERANCE_W {
            *value = 0.0;
        }
    }
    heat
}

/// `np.argsort(values, kind="stable")`: aufsteigend, NaN ans Ende.
fn argsort_stable(values: &[f64]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (values[a], values[b]);
        x.partial_cmp(&y).unwrap_or_else(|| match (x.is_nan(), y.is_nan()) {
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => Ordering::Equal,
        })
    });
    order
}

/// Plan ohne Entscheidung: Akkus entladen und laden aus PV, Geräte starten so früh wie erlaubt.
pub fn empty_plan(problem: &PlanningProblem, space: Option<&SearchSpace>, settings: Option<&SearchSettings>) -> Result<Plan, String> {
    repair_plan(problem, &Plan::idle(problem), space, settings)
}

/// Letzter Plan um `shift` Slots verschoben; das Ende füllt der leere Plan auf.
pub fn shift_plan(
    problem: &PlanningProblem,
    previous: &Plan,
    shift: i64,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
) -> Result<Plan, String> {
    if shift < 0 {
        return Err("shift must not be negative.".to_string());
    }
    let offset = usize::try_from(shift).map_err(|e| e.to_string())?;
    let mut plan = Plan::idle(problem);
    let slots = problem.slots();
    let previous_slots = [&previous.battery_grid_charge, &previous.vehicle_charge, &previous.thermal_heat_w]
        .iter()
        .filter(|a| !a.data.is_empty())
        .map(|a| a.cols)
        .max()
        .unwrap_or(0);
    let keep = slots.min(previous_slots.saturating_sub(offset));
    if keep > 0 {
        let copy = |target: &mut Arr2<f64>, source: &Arr2<f64>| {
            if target.rows == source.rows {
                for row in 0..target.rows {
                    target.row_mut(row)[..keep].copy_from_slice(&source.row(row)[offset..offset + keep]);
                }
            }
        };
        copy(&mut plan.battery_grid_charge, &previous.battery_grid_charge);
        copy(&mut plan.battery_discharge_limit, &previous.battery_discharge_limit);
        copy(&mut plan.battery_pv_charge, &previous.battery_pv_charge);
        copy(&mut plan.battery_export, &previous.battery_export);
        copy(&mut plan.vehicle_charge, &previous.vehicle_charge);
        copy(&mut plan.thermal_heat_w, &previous.thermal_heat_w);
    }
    for appliance in 0..plan.appliance_starts.rows.min(previous.appliance_starts.rows) {
        let remaining: Vec<i64> = previous.appliance_starts.row(appliance).iter().filter(|&&s| s >= shift).map(|&s| s - shift).collect();
        for (cycle, &start) in remaining.iter().take(plan.appliance_starts.cols).enumerate() {
            plan.appliance_starts[(appliance, cycle)] = start;
        }
    }
    repair_plan(problem, &plan, space, settings)
}

/// Was ein Plan zum Weiterverwenden treffen muss (`planner.signature_of`, ohne Wärmegeräte).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    pub battery_ids: Vec<String>,
    pub vehicle_ids: Vec<String>,
    pub appliance_ids: Vec<String>,
    pub slots: usize,
    pub interval_seconds: i64,
}

/// Plan des letzten Laufs (`planner.WarmStart`); `start_epoch_s` ist der Beginn von Slot 0.
#[derive(Clone, Debug)]
pub struct WarmStart {
    pub plan: Plan,
    pub start_epoch_s: f64,
    pub signature: Signature,
}

/// `planner.shifted_start`: der letzte Plan auf dem Raster dieses Laufs, `None`, wenn er nicht passt.
pub fn shifted_start(
    problem: &PlanningProblem,
    signature: &Signature,
    start_epoch_s: f64,
    previous: Option<&WarmStart>,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
) -> Result<Option<Plan>, String> {
    let Some(previous) = previous else { return Ok(None) };
    if signature.slots != problem.slots() || signature.interval_seconds <= 0 {
        return Err("The signature does not match the problem.".to_string());
    }
    let elapsed = start_epoch_s - previous.start_epoch_s;
    if !elapsed.is_finite() {
        return Err("The start times of the plans are not finite.".to_string());
    }
    if previous.signature != *signature || elapsed < 0.0 {
        return Ok(None);
    }
    // Pythons `elapsed // interval` für Kommazahlen.
    let interval = signature.interval_seconds as f64;
    let quotient = (elapsed - elapsed % interval) / interval;
    let floor = quotient.floor();
    let shift = if quotient - floor > 0.5 { floor + 1.0 } else { floor };
    if shift >= signature.slots as f64 {
        return Ok(None);
    }
    shift_plan(problem, &previous.plan, shift as i64, space, settings).map(Some)
}

/// Leerer Plan, in dem jedes E-Auto mit Ladeziel in seinen günstigsten Slots lädt. Mit Wertstufen nimmt es
/// danach die günstigsten übrigen Slots, in denen die Energie weniger kostet, als sie wert ist. `None`,
/// wenn kein E-Auto lädt.
/// Vorgaben im Original: `noise=0.0`, `seed=0`.
pub fn vehicle_rule_plan(
    problem: &PlanningProblem,
    objective: &Objective,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
    noise: f64,
    seed: u64,
) -> Result<Option<Plan>, String> {
    let mut plan = empty_plan(problem, space, settings)?;
    let batteries = problem.batteries.len();
    let available = &problem.kernel_arrays().storage_available;
    let price = &problem.import_price_per_wh;
    let mut any_rule = false;
    let mut rng = numpy_rng::DefaultRng::new(seed);
    for (index, unit) in problem.vehicles.iter().enumerate() {
        let wanted = objective.vehicle_target(index);
        let mut rates: Vec<f64> = unit.charge_rates.iter().copied().filter(|&r| r > 0.0).collect();
        rates.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
        let values = objective.vehicle_value(index);
        let Some(&top) = rates.last() else { continue };
        if wanted.is_none() && values.is_empty() {
            continue;
        }
        let target_pct = wanted.map_or(unit.initial_soc_pct, |(target_pct, _)| target_pct);
        let deadline = objective.vehicle_deadline(index);
        let missing_pct = target_pct - unit.initial_soc_pct;
        let missing_pct = if 0.0 > missing_pct { 0.0 } else { missing_pct };
        let mut need_wh = missing_pct / 100.0 * unit.capacity_wh;
        let slots: Vec<usize> = (0..problem.slots())
            .filter(|&s| available[(batteries + index, s)] > 0.0)
            .filter(|&s| deadline.is_none_or(|d| s <= d))
            .collect();
        let order_price: Vec<f64> = if noise != 0.0 {
            let normal = rng.standard_normal(price.len());
            price.iter().zip(&normal).map(|(&p, &z)| p * (1.0 + noise * z)).collect()
        } else {
            price.clone()
        };
        let per_slot_wh = top * unit.max_charge_power_w * problem.slot_duration_h * unit.charging_efficiency;
        if (need_wh <= 0.0 && values.is_empty()) || per_slot_wh <= 0.0 || slots.is_empty() {
            continue;
        }
        let slot_price: Vec<f64> = slots.iter().map(|&s| order_price[s]).collect();
        let cheapest: Vec<usize> = argsort_stable(&slot_price).into_iter().map(|pick| slots[pick]).collect();
        for &slot in &cheapest {
            if need_wh <= 0.0 {
                break;
            }
            let level = if need_wh >= per_slot_wh {
                top
            } else {
                // Python bricht hier mit `min()` über eine leere Folge ab; gleiches Verhalten.
                rates
                    .iter()
                    .copied()
                    .find(|&r| r * per_slot_wh / top >= need_wh)
                    .ok_or("vehicle_rule_plan: no charge level covers the rest.")?
            };
            plan.vehicle_charge[(index, slot)] = level;
            need_wh -= level * per_slot_wh / top;
            any_rule = true;
        }
        if values.is_empty() || need_wh > 0.0 {
            continue;
        }
        let initial_wh = unit.initial_soc_pct / 100.0 * unit.capacity_wh;
        let target_wh = target_pct / 100.0 * unit.capacity_wh;
        let mut stored_wh = (if target_wh > initial_wh { target_wh } else { initial_wh }) - need_wh;
        for &slot in &cheapest {
            if plan.vehicle_charge[(index, slot)] > 0.0 || deadline.is_some_and(|d| slot >= d) {
                continue;
            }
            let mut ahead = values.chunks(N_VALUE_COLUMNS).filter(|segment| segment[VS_UPPER_WH] > stored_wh);
            let Some(first) = ahead.next() else { break };
            if first[VS_LOWER_WH] > stored_wh + 1e-6 || order_price[slot] / unit.charging_efficiency >= first[VS_EUR_PER_WH] {
                break;
            }
            let room_wh = ahead.next_back().unwrap_or(first)[VS_UPPER_WH] - stored_wh;
            let fitting = rates.iter().copied().filter(|&rate| rate * per_slot_wh / top <= room_wh).next_back();
            let level = fitting.unwrap_or(rates[0]);
            plan.vehicle_charge[(index, slot)] = level;
            stored_wh += level * per_slot_wh / top;
            any_rule = true;
        }
    }
    if any_rule { Ok(Some(repair_plan(problem, &plan, space, settings)?)) } else { Ok(None) }
}

/// `secure_full_charge` mit den Vorgaben des Originals (beide Grenzen `None`).
pub fn secure_full_charge(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
) -> Result<Plan, String> {
    secure_full_charge_with(problem, objective, plan, space, settings, None, None)
}

/// Startplan mit Netzladen für Akkus mit Vollladefrist.
///
/// Ohne Grenzen vergleichen zwölf Runden die sechzehn günstigsten freien Slots. Reicht das nicht, kommt jeder
/// übrige Slot einmal nach Preis dran. Das Laden darf dabei in keinem Slot die Überschreitung der Bezugsgrenze
/// vergrößern. Mit einer Grenze bleibt es bei der früheren, begrenzten Suche.
pub fn secure_full_charge_with(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
    candidate_slots: Option<usize>,
    rounds: Option<usize>,
) -> Result<Plan, String> {
    let slots = problem.slots();
    let automatic = rounds.is_none() && candidate_slots.is_none();
    let width = candidate_slots.unwrap_or(16);
    let mut secured: Option<Plan> = None; // None: noch derselbe Plan wie der übergebene
    let mut seed_excess: Option<Vec<f64>> = None;
    let exceeds = |excess_wh: &[f64], seed: &[f64]| excess_wh.iter().zip(seed).any(|(now, start)| *now > start + 1e-6);
    let price = &problem.import_price_per_wh;
    for battery in 0..problem.batteries.len() {
        let Some((target_pct, deadline)) = objective.full_charge_target(battery) else { continue };
        if !ac_charge_possible(problem, battery) {
            continue;
        }
        let last = deadline.min(slots);
        let levels = positive_levels(&problem.batteries[battery].charge_rates);
        if automatic && seed_excess.is_none() && problem.grid.import_limit_w.is_some() {
            seed_excess = Some(simulate(problem, plan, 0, None, None)?.import_excess_wh);
        }
        // Höchster Ladestand bis zur Frist und der Stand am Ende des Fensters.
        let reach = |candidate: &Plan| -> Result<(f64, f64), String> {
            let result = simulate(problem, candidate, 0, None, None)?;
            if seed_excess.as_ref().is_some_and(|seed| exceeds(&result.import_excess_wh, seed)) {
                return Ok((f64::NEG_INFINITY, f64::NEG_INFINITY));
            }
            let row = result.soc_pct.row(battery);
            let states = &row[..(last + 1).min(row.len())];
            let Some(&last_state) = states.last() else {
                return Err("secure_full_charge: no slots.".to_string());
            };
            let mut end = last_state;
            let mut final_pct = f64::NAN;
            if deadline >= slots {
                let capacity = problem.batteries[battery].capacity_wh;
                // Python bricht nur in diesem Zweig mit ZeroDivisionError ab; eine frühere Frist rechnet es.
                if !(capacity > 0.0) {
                    return Err(format!(
                        "batteries[{battery}].capacity_wh: A full charge target at the end of the \
                         horizon needs a capacity above 0, got {capacity}."
                    ));
                }
                // Der Stand nach dem letzten Slot zählt wie im Original mit.
                end = result.final_soc_wh[battery] / capacity * 100.0;
                final_pct = end;
            }
            // Mit Haltefenster zählt der höchste Ladestand, der das Fenster lang genug hält
            // (`warmstart.py`:323-337 nutzt `held_full_charge_soc` mit `objective.full_charge_window`).
            let highest = held_full_charge_soc(&[], states, states.len(), final_pct, objective.full_charge_window(battery));
            Ok((highest, end))
        };
        let order = argsort_stable(&price[..last]);
        let mut current = reach(secured.as_ref().unwrap_or(plan))?;
        let mut comparisons_left = rounds.unwrap_or(12);
        let mut remaining = order.iter().copied().take(if automatic { order.len() } else { 0 });
        while current.0 < target_pct - 1e-6 {
            let base = secured.as_ref().unwrap_or(plan);
            let is_free = |slot: &usize| base.battery_grid_charge[(battery, *slot)] == 0.0;
            let free: Vec<usize> = if comparisons_left > 0 {
                comparisons_left -= 1;
                order.iter().copied().filter(is_free).take(width).collect()
            } else {
                let Some(slot) = remaining.next() else { break };
                if !is_free(&slot) {
                    continue;
                }
                vec![slot]
            };
            let mut best: Option<((f64, f64), Plan)> = None;
            for slot in free {
                for &level in &levels {
                    let mut trial = base.clone();
                    trial.battery_grid_charge[(battery, slot)] = level;
                    // Der Akku hält seine Ladung von hier bis zur Frist.
                    trial.battery_discharge_limit.row_mut(battery)[slot..last].fill(0.0);
                    trial.battery_export.row_mut(battery)[slot..last].fill(0.0);
                    trial.battery_pv_charge[(battery, slot)] = 1.0;
                    let value = reach(&trial)?;
                    if best.as_ref().is_none_or(|(b, _)| value > *b) {
                        best = Some((value, trial));
                    }
                }
            }
            match best {
                Some((value, trial)) if value > current => {
                    current = value;
                    secured = Some(trial);
                }
                _ => comparisons_left = 0,
            }
        }
    }
    let Some(secured) = secured else { return Ok(plan.clone()) };
    let secured = repair_plan(problem, &secured, space, settings)?;
    if let Some(seed) = &seed_excess
        && exceeds(&simulate(problem, &secured, 0, None, None)?.import_excess_wh, seed)
    {
        return Ok(plan.clone());
    }
    Ok(secured)
}
