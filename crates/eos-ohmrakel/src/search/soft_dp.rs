//! Einzelplanung eines Akkus mit weicher Reserve (A-P09-46, nicht in Python).
//!
//! Die Zielfunktion zählt je Fenster-Vorkommen nur die größte Unterschreitung. `dpkernel::solve_single` kennt als Zustand
//! nur den Ladestand und kann das nicht ausdrücken; eine einzelne Ersatzgrenze (Weg von Akkudoktor-EOS #1689) übersieht
//! das Nachladen, sobald der Plan an mehreren Grenzen gleich tief steht. Hier trägt der Zustand innerhalb eines
//! Vorkommens deshalb eine Ebene `d`: die Unterschreitung, die am Eingang des Vorkommens bezahlt wird (`Wert × d`).
//! Was tiefer liegt, kostet an jeder Grenze noch einmal den Wert. Das ist nie billiger als die Zielfunktion und genau
//! gleich, wenn `d` die größte Unterschreitung ist; das Minimum über `d` ist also der gesuchte Plan. Die Physik je Slot
//! wird nur einmal je Ladestand und Aktion gerechnet, die Ebenen kosten nur das Ablesen.
use crate::arr::Arr2;
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::simulate;
use crate::objective::Objective;
use crate::search::actions::{ActionTable, held_slots};
use crate::search::dpkernel::{Kern, MANDATORY, action_of, load_slot, make_one_slot_arrays, run_slot, set_action, usable};
use crate::softreserve::SoftReserve;

/// Gleichmäßig verteilte Ebenen zwischen keiner und der größten möglichen Unterschreitung.
const EVEN_LAYERS: usize = 16;

/// Aufgabe eines Laufs von [`solve_soft`]; Felder wie die Parameter von `solve_single`.
pub struct SoftTask<'a> {
    pub kern: &'a Kern,
    pub battery: usize,
    pub batteries: usize,
    pub pv: &'a [f64],
    pub load: &'a [f64],
    pub price: &'a [f64],
    pub tariff: &'a [f64],
    pub available: &'a Arr2<f64>,
    pub soc_path: &'a Arr2<f64>,
    pub plan_grid: &'a Arr2<f64>,
    pub plan_discharge: &'a Arr2<f64>,
    pub plan_pv: &'a Arr2<f64>,
    pub plan_export: &'a Arr2<f64>,
    pub plan_vehicle: &'a Arr2<f64>,
    pub nodes: &'a [f64],
    pub value_end: &'a [f64],
    pub table: &'a ActionTable,
    pub low_wh: f64,
    pub high_wh: f64,
    pub import_penalty_per_wh: f64,
    pub soc_start: f64,
    pub flag_target_wh: f64,
    pub flag_last: i64,
    pub flag_per_wh: f64,
    pub reserve: &'a SoftReserve,
    pub capacity_wh: f64,
    /// Ebenen [Wh], siehe [`layers_wh`].
    pub layers: &'a [f64],
}

/// Ebenen der Unterschreitung [Wh], aufsteigend: gleichmäßig verteilt, dazu die Werte aus `exact` (Startstand und Plan).
pub fn layers_wh(reserve: &SoftReserve, capacity_wh: f64, low_wh: f64, exact: &[f64]) -> Vec<f64> {
    let highest = reserve.occurrences.iter().flat_map(|o| &o.floor_pct).fold(0.0, |a: f64, b| a.max(*b)) / 100.0 * capacity_wh;
    let deepest = (highest - low_wh).max(0.0);
    let mut out: Vec<f64> = (0..=EVEN_LAYERS).map(|i| deepest * i as f64 / EVEN_LAYERS as f64).collect();
    out.extend(exact.iter().copied().filter(|d| *d > 0.0 && *d < deepest));
    out.sort_by(f64::total_cmp);
    out.dedup_by(|b, a| *b - *a < 1.0);
    out
}

/// Stelle eines Ladestands auf dem Gitter: linker Knoten und Anteil bis zum rechten (außen gehalten).
#[inline]
fn locate(nodes: &[f64], x: f64) -> (usize, f64) {
    let last = nodes.len() - 1;
    if x <= nodes[0] || last == 0 {
        return (0, 0.0);
    }
    if x >= nodes[last] {
        return (last - 1, 1.0);
    }
    let right = nodes.partition_point(|node| *node <= x);
    (right - 1, (x - nodes[right - 1]) / (nodes[right] - nodes[right - 1]))
}

/// Werte an einer Slotgrenze, `(knoten, ebene)` zeilenweise.
#[derive(Clone)]
struct Layer {
    values: Vec<f64>,
    layers: usize,
}

impl Layer {
    fn new(nodes: usize, layers: usize, value: f64) -> Self {
        Self { values: vec![value; nodes * layers], layers }
    }
    #[inline]
    fn at(&self, (node, part): (usize, f64), layer: usize) -> f64 {
        let left = self.values[node * self.layers + layer];
        let right = self.values.get((node + 1) * self.layers + layer).copied().unwrap_or(left);
        if part == 0.0 { left } else { left + (right - left) * part }
    }
}

/// Plant den Akku; schreibt die gewählten Aktionen `(slots, 4)` nach `chosen`. `false`, wenn ein Slot keine zulässige
/// Aktion hat (`chosen` ist dann unvollständig).
pub fn solve_soft(task: &SoftTask<'_>, chosen: &mut Arr2<f64>) -> bool {
    let slots = task.pv.len();
    let nodes = task.nodes;
    let layers = task.layers;
    let per_wh = task.reserve.value_eur_per_kwh / 1000.0;
    let occurrences = &task.reserve.occurrences;
    let storages = task.soc_path.rows;
    let actions = task.table.values.dims[1];
    let flagged = task.flag_target_wh > 0.0 && task.flag_last > 0;
    let mut one = make_one_slot_arrays(storages, task.batteries);
    let mut soc = vec![0.0; storages];

    // Vorkommen, in dem ein Slot liegt (beide Grenzen).
    let inside = |slot: usize| occurrences.iter().position(|o| o.first <= slot && slot < o.last());
    let floor_wh = |occurrence: usize, boundary: usize| occurrences[occurrence].floor(boundary).unwrap_or(0.0) / 100.0 * task.capacity_wh;
    // Kosten unterhalb einer Ebene an einer Grenze.
    let below = |floor: f64, layer: f64, state: f64| (floor - layer - state).max(0.0) * per_wh;
    // Übergang an einer Grenze, von den Werten für den folgenden Slot zu denen für den vorigen.
    let cross = |boundary: usize, value: Layer| -> Layer {
        let mut value = value;
        for (number, occurrence) in occurrences.iter().enumerate().rev() {
            let Some(floor) = occurrence.floor(boundary) else { continue };
            let floor = floor / 100.0 * task.capacity_wh;
            if boundary == occurrence.last() {
                let mut spread = Layer::new(nodes.len(), layers.len(), 0.0);
                for node in 0..nodes.len() {
                    spread.values[node * layers.len()..(node + 1) * layers.len()].fill(value.values[node * value.layers]);
                }
                value = spread;
            }
            debug_assert!(value.layers == layers.len(), "Vorkommen {number}");
            for (node, state) in nodes.iter().enumerate() {
                for (layer, depth) in layers.iter().enumerate() {
                    value.values[node * layers.len() + layer] += below(floor, *depth, *state);
                }
            }
            if boundary == occurrence.first {
                let mut merged = Layer::new(nodes.len(), 1, f64::INFINITY);
                for node in 0..nodes.len() {
                    for (layer, depth) in layers.iter().enumerate() {
                        let total = value.values[node * layers.len() + layer] + depth * per_wh;
                        merged.values[node] = merged.values[node].min(total);
                    }
                }
                value = merged;
            }
        }
        value
    };
    // Ebene „Vollladung noch nicht erreicht“ an ihrer letzten Grenze.
    let still_open = |closed: &Layer| -> Layer {
        let mut open = closed.clone();
        for (node, state) in nodes.iter().enumerate() {
            let missing = (task.flag_target_wh - state).max(0.0) * task.flag_per_wh;
            open.values[node * closed.layers..(node + 1) * closed.layers].iter_mut().for_each(|value| *value += missing);
        }
        open
    };

    let mut closed: Vec<Layer> = vec![Layer::new(0, 1, 0.0); slots + 1];
    let mut open: Vec<Layer> = vec![Layer::new(0, 1, 0.0); slots + 1];
    closed[slots] = cross(slots, Layer { values: task.value_end.to_vec(), layers: 1 });
    if flagged && task.flag_last >= slots as i64 {
        open[slots] = still_open(&closed[slots]);
    }
    for slot in (0..slots).rev() {
        let width = if inside(slot).is_some() { layers.len() } else { 1 };
        let track = flagged && (slot as i64) < task.flag_last;
        let mut value = Layer::new(nodes.len(), width, f64::INFINITY);
        let mut waiting = Layer::new(if track { nodes.len() } else { 0 }, width, f64::INFINITY);
        load_slot(
            slot,
            task.pv,
            task.load,
            task.price,
            task.tariff,
            task.available,
            task.plan_grid,
            task.plan_discharge,
            task.plan_pv,
            task.plan_export,
            task.plan_vehicle,
            &mut one,
        );
        for (node, state) in nodes.iter().enumerate() {
            for action in 0..actions {
                let row = action_of(&task.table.values, slot, action);
                if task.table.valid[(slot, action)] == 0
                    || (task.table.valid[(slot, action)] != MANDATORY && !usable(row, *state, task.low_wh, task.high_wh, false))
                {
                    continue;
                }
                for s in 0..storages {
                    soc[s] = task.soc_path[(s, slot)];
                }
                soc[task.battery] = *state;
                set_action(&mut one, task.battery, task.batteries, row);
                let cost = run_slot(task.kern, slot, &mut soc, &mut one, task.batteries, task.import_penalty_per_wh)
                    + task.table.extra[(slot, action)];
                let next = soc[task.battery];
                let place = locate(nodes, next);
                for layer in 0..width {
                    let total = cost + closed[slot + 1].at(place, layer);
                    let best = &mut value.values[node * width + layer];
                    *best = best.min(total);
                    if track {
                        let total = if next >= task.flag_target_wh - 1e-6 { total } else { cost + open[slot + 1].at(place, layer) };
                        let best = &mut waiting.values[node * width + layer];
                        *best = best.min(total);
                    }
                }
            }
        }
        closed[slot] = cross(slot, value);
        if track {
            open[slot] = cross(slot, waiting);
        } else if flagged && slot as i64 == task.flag_last {
            open[slot] = still_open(&closed[slot]);
        }
    }

    // Vorwärts vom echten Stand: alle Aktionen neu bewerten, am Eingang eines Vorkommens auch die Ebene wählen.
    let mut state = task.soc_start;
    let mut reached = !flagged || state >= task.flag_target_wh - 1e-6;
    let mut depth = 0;
    for slot in 0..slots {
        load_slot(
            slot,
            task.pv,
            task.load,
            task.price,
            task.tariff,
            task.available,
            task.plan_grid,
            task.plan_discharge,
            task.plan_pv,
            task.plan_export,
            task.plan_vehicle,
            &mut one,
        );
        let occurrence = inside(slot);
        let entering = occurrence.filter(|o| occurrences[*o].first == slot);
        let choices = match (occurrence, entering) {
            (None, _) => 0..1,
            (Some(_), None) => depth..depth + 1,
            (Some(_), Some(_)) => 0..layers.len(),
        };
        let mut best = (f64::INFINITY, usize::MAX, state, depth);
        for action in 0..actions {
            let row = action_of(&task.table.values, slot, action);
            if task.table.valid[(slot, action)] == 0
                || (task.table.valid[(slot, action)] != MANDATORY && !usable(row, state, task.low_wh, task.high_wh, false))
            {
                continue;
            }
            for s in 0..storages {
                soc[s] = task.soc_path[(s, slot)];
            }
            soc[task.battery] = state;
            set_action(&mut one, task.battery, task.batteries, row);
            let cost = run_slot(task.kern, slot, &mut soc, &mut one, task.batteries, task.import_penalty_per_wh)
                + task.table.extra[(slot, action)];
            let next = soc[task.battery];
            let done = reached || slot as i64 >= task.flag_last || next >= task.flag_target_wh - 1e-6;
            let values = if done { &closed[slot + 1] } else { &open[slot + 1] };
            let place = locate(nodes, next);
            for layer in choices.clone() {
                let entry = entering.map_or(0.0, |o| layers[layer] * per_wh + below(floor_wh(o, slot), layers[layer], state));
                let total = cost + entry + values.at(place, layer);
                if total < best.0 {
                    best = (total, action, next, layer);
                }
            }
        }
        if best.1 == usize::MAX {
            return false; // keine zulässige Aktion im Slot (wie `solve_single`, EOS d461b80d)
        }
        chosen.row_mut(slot).copy_from_slice(action_of(&task.table.values, slot, best.1));
        state = best.2;
        depth = best.3;
        reached |= state >= task.flag_target_wh - 1e-6;
    }
    true
}

/// Streicht bei Akkus mit weicher Reserve Netzladen, das sich nicht lohnt: erst zusammenhängende Ladezeiten, dann
/// einzelne Slots.
///
/// - Ohne die Ladung ist der Plan billiger. Die Suche behält einen warmen Plan, solange er kaum teurer ist, und mit ihm
///   kleine Ladungen.
/// - Sie kostet mehr als `max_charge_price_eur_per_kwh`. Dann zählt die Reserve nicht als Grund; Laden aus einem anderen
///   (Vollladung, Bezugsgrenze) bleibt.
pub fn drop_losing_charge(problem: &PlanningProblem, objective: &Objective, plan: Plan) -> Result<Plan, String> {
    let mut best = plan;
    let cost = |plan: &Plan| -> Result<(f64, f64), String> {
        let part = objective.evaluate(plan, &simulate(problem, plan, 0, None, None)?, None);
        Ok((part.total_eur, part.total_eur - part.reserve_penalty_eur))
    };
    for battery in 0..problem.batteries.len() {
        let Some(reserve) = objective.soft_reserve(battery) else { continue };
        // Die gehaltene Vollladung behält ihre eigene Aktion.
        let free = held_slots(problem, battery)..problem.slots();
        let charging: Vec<usize> = free.filter(|slot| best.battery_grid_charge[(battery, *slot)] > 0.0).collect();
        if charging.is_empty() {
            continue;
        }
        let highest = reserve.max_charge_price_eur_per_kwh.map_or(f64::INFINITY, |price| price / 1000.0);
        let losing: Vec<usize> = charging.iter().copied().filter(|slot| problem.import_price_per_wh[*slot] > highest).collect();
        let mut now = cost(&best)?;
        for (slots, reserve_counts) in [(&losing, false), (&charging, true)] {
            for block in slots.chunk_by(|a, b| *b == *a + 1).chain(slots.chunks(1)) {
                let mut trial = best.clone();
                block.iter().for_each(|slot| trial.battery_grid_charge[(battery, *slot)] = 0.0);
                if trial == best {
                    continue;
                }
                let after = cost(&trial)?;
                let cheaper = if reserve_counts { after.0 < now.0 } else { after.1 < now.1 };
                if cheaper {
                    (best, now) = (trial, after);
                }
            }
        }
    }
    Ok(best)
}
