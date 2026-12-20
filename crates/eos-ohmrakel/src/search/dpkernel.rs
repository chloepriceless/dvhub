//! Port von `optimization/search/dpkernel.py`: Planung eines Speichers oder eines Speicherpaars
//! gegen den Rest des Hauses. Die Physik je Slot ist `kernel::core::run_plan` auf einem
//! Ein-Slot-Problem. Mit `thermal_cost_curve` (Kostenkurve der Wärmestufen für den Heizplan).
use crate::arr::{Arr2, Arr3};
use crate::devices::thermal::{ThermalParams, thermal_electric_wh};
use crate::kernel::core;
use crate::objective::stored_energy_value;
use crate::terminalvalue::interpolate;

/// Feste Felder des Kerns (Python: Tupel `kern` mit den Einträgen `K_*`).
#[derive(Clone, Debug)]
pub struct Kern {
    pub constants_first: Vec<f64>,
    /// wie `constants_first`, aber `first_slot_fraction` = 1
    pub constants_rest: Vec<f64>,
    pub load_axis: &'static [f64],
    pub load_levels: &'static [f64],
    pub load_values: &'static Arr2<f64>,
    pub s_fields: Arr2<f64>,
    pub s_tables: Arr3<f64>,
    pub s_rates: Arr2<f64>,
    pub i_fields: Arr2<f64>,
    pub curve_x: Arr3<f64>,
    pub curve_y: Arr3<f64>,
    /// Entladeuntergrenze je Speicher und Slot [Wh] (`K_S_FLOOR`, neu mit der Reserve).
    pub s_floor: Arr2<f64>,
}

/// Eintrag der Gültigkeitstabelle einer Aktion, die das Gerät nehmen muss (die gehaltene Vollladung): sie wird nie als
/// nutzlos übersprungen, auch wo sie nichts ändert (Netzladen eines vollen Akkus). Wie EOS d461b80d `dpkernel.py` `MANDATORY`.
pub const MANDATORY: u8 = 2;

/// Felder des Ein-Slot-Problems (Python: Tupel `one` mit den Einträgen `O_*`).
#[derive(Clone, Debug)]
pub struct OneSlot {
    pub pv: Vec<f64>,
    pub load: Vec<f64>,
    pub price: Vec<f64>,
    pub tariff: Vec<f64>,
    pub available: Arr2<f64>,
    pub run_energy: Arr2<f64>,
    pub run_slots: Vec<i64>,
    pub pinned: Arr2<f64>,
    pub grid: Arr2<f64>,
    pub discharge: Arr2<f64>,
    pub pv_charge: Arr2<f64>,
    pub export: Arr2<f64>,
    pub vehicle: Arr2<f64>,
    pub starts: Arr2<i64>,
    pub series: Arr2<f64>,
    pub device: Arr3<f64>,
    pub totals: Vec<f64>,
    /// Entladeuntergrenze des Slots je Speicher (`O_FLOOR`).
    pub floor: Arr2<f64>,
}

/// Python/numba `max(x, 0.0)` (NaN und -0.0 bleiben stehen, anders als bei `f64::max`).
#[inline]
fn max_zero(x: f64) -> f64 {
    if 0.0 > x { 0.0 } else { x }
}

pub fn make_one_slot_arrays(storages: usize, batteries: usize) -> OneSlot {
    let vehicles = storages - batteries;
    OneSlot {
        pv: vec![0.0; 1],
        load: vec![0.0; 1],
        price: vec![0.0; 1],
        tariff: vec![0.0; 1],
        available: Arr2::filled(storages, 1, 1.0),
        run_energy: Arr2::filled(0, 1, 0.0),
        run_slots: Vec::new(),
        pinned: Arr2::filled(0, 1, 0.0),
        grid: Arr2::filled(batteries, 1, 0.0),
        discharge: Arr2::filled(batteries, 1, 0.0),
        pv_charge: Arr2::filled(batteries, 1, 0.0),
        export: Arr2::filled(batteries, 1, 0.0),
        vehicle: Arr2::filled(vehicles, 1, 0.0),
        starts: Arr2::filled(0, 1, 0),
        series: Arr2::filled(core::N_SERIES, 1, 0.0),
        device: Arr3::filled(storages, core::N_DEVICE, 1, 0.0),
        totals: vec![0.0; core::N_TOTALS],
        floor: Arr2::filled(storages, 1, 0.0),
    }
}

pub(crate) fn load_slot(
    slot: usize,
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    available: &Arr2<f64>,
    plan_grid: &Arr2<f64>,
    plan_discharge: &Arr2<f64>,
    plan_pv: &Arr2<f64>,
    plan_export: &Arr2<f64>,
    plan_vehicle: &Arr2<f64>,
    one: &mut OneSlot,
) {
    one.pv[0] = pv[slot];
    one.load[0] = load[slot];
    one.price[0] = price[slot];
    one.tariff[0] = tariff[slot];
    for storage in 0..available.rows {
        one.available[(storage, 0)] = available[(storage, slot)];
    }
    for battery in 0..plan_grid.rows {
        one.grid[(battery, 0)] = plan_grid[(battery, slot)];
        one.discharge[(battery, 0)] = plan_discharge[(battery, slot)];
        one.pv_charge[(battery, 0)] = plan_pv[(battery, slot)];
        one.export[(battery, 0)] = plan_export[(battery, slot)];
    }
    for vehicle in 0..plan_vehicle.rows {
        one.vehicle[(vehicle, 0)] = plan_vehicle[(vehicle, slot)];
    }
}

/// Die vier Steuerwerte einer Aktion.
#[inline]
pub(crate) fn action_of(values: &Arr3<f64>, slot: usize, action: usize) -> &[f64] {
    let start = (slot * values.dims[1] + action) * values.dims[2];
    &values.data[start..start + values.dims[2]]
}

#[inline]
pub(crate) fn set_action(one: &mut OneSlot, storage: usize, batteries: usize, action: &[f64]) {
    if storage < batteries {
        one.grid[(storage, 0)] = action[0];
        one.discharge[(storage, 0)] = action[1];
        one.pv_charge[(storage, 0)] = action[2];
        one.export[(storage, 0)] = action[3];
    } else {
        one.vehicle[(storage - batteries, 0)] = action[0];
    }
}

/// Einen Slot rechnen; Ergebnis ist die Bilanz plus Strafe für Bezug über der Netzgrenze.
#[inline]
pub(crate) fn run_slot(kern: &Kern, slot: usize, soc: &mut [f64], one: &mut OneSlot, batteries: usize, import_penalty_per_wh: f64) -> f64 {
    let floors = &kern.s_floor;
    for storage in 0..floors.rows {
        one.floor[(storage, 0)] = floors[(storage, slot)];
    }
    core::run_plan(
        0,
        soc,
        if slot == 0 { &kern.constants_first } else { &kern.constants_rest },
        &one.pv,
        &one.load,
        &one.price,
        &one.tariff,
        kern.load_axis,
        kern.load_levels,
        kern.load_values,
        &kern.s_fields,
        &kern.s_tables,
        &kern.s_rates,
        &one.available,
        &one.floor,
        batteries,
        &kern.i_fields,
        &kern.curve_x,
        &kern.curve_y,
        &one.run_energy,
        &one.run_slots,
        &one.pinned,
        &one.grid,
        &one.discharge,
        &one.pv_charge,
        &one.export,
        &one.vehicle,
        &one.starts,
        &mut one.series,
        &mut one.device,
        &mut one.totals,
        None,
        f64::INFINITY,
    );
    one.totals[core::TO_BALANCE] + one.totals[core::TO_IMPORT_EXCESS] * import_penalty_per_wh
}

/// `false` für eine Aktion, die in diesem Zustand nichts ändern kann (oder darf).
#[inline]
pub(crate) fn usable(action: &[f64], state: f64, low_wh: f64, high_wh: f64, is_vehicle: bool) -> bool {
    if is_vehicle {
        return action[0] <= 0.0 || state < high_wh - 1e-6;
    }
    if state >= high_wh - 1e-6 && action[0] > 0.0 {
        return false;
    }
    if state <= low_wh + 1e-6 && (action[1] > 0.0 || action[3] > 0.0) {
        // Ein leerer Akku entlädt nicht, aber die PV-Obergrenze der Aktion zählt (EOS v0.4.2, #1692).
        return action[2] < 1.0 && action[3] <= 0.0;
    }
    true
}

/// Plant einen Speicher (rückwärts über das Ladestandsgitter, dann vorwärts vom echten Stand).
/// Schreibt die gewählten Aktionen `(slots, 4)` nach `chosen` und liefert den Wert des Wegs; `inf`, wenn ein Slot
/// keine zulässige Aktion hat (`chosen` ist dann unvollständig). `valid`: 0 nicht erlaubt, 1 versucht, wo sie etwas
/// ändern kann, `MANDATORY` immer versucht. `high_wh`: Stand, ab dem der Speicher nicht geladen wird.
/// `deadline`: -1 für keine; `flag_last`: Position wie in Python.
pub fn solve_single(
    kern: &Kern,
    storage: usize,
    batteries: usize,
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    available: &Arr2<f64>,
    soc_path: &Arr2<f64>,
    plan_grid: &Arr2<f64>,
    plan_discharge: &Arr2<f64>,
    plan_pv: &Arr2<f64>,
    plan_export: &Arr2<f64>,
    plan_vehicle: &Arr2<f64>,
    nodes: &[f64],
    value_end: &[f64],
    values: &Arr3<f64>,
    valid: &Arr2<u8>,
    extra: &Arr2<f64>,
    low_wh: f64,
    high_wh: f64,
    deadline: i64,
    penalty_target_wh: f64,
    penalty_per_wh: f64,
    vehicle_value: &[f64],
    import_penalty_per_wh: f64,
    soc_start: f64,
    flag_target_wh: f64,
    flag_last: i64,
    reserve_wh: &[f64],
    reserve_per_wh: f64,
    chosen: &mut Arr2<f64>,
) -> f64 {
    let slots = pv.len();
    let count = nodes.len();
    let actions = values.dims[1];
    let storages = soc_path.rows;
    let is_vehicle = storage >= batteries;
    let mut one = make_one_slot_arrays(storages, batteries);
    let mut soc = vec![0.0; storages];
    let mut value = Arr2::filled(slots + 1, count, 0.0);
    // Ebene „Volladung noch nicht erreicht“ (nur bis Position `flag_last`).
    let flagged = flag_target_wh > 0.0 && flag_last > 0;
    // Reserve je Slotbeginn, der letzte Eintrag für das Horizontende [Wh]; leer für keine.
    let reserved = !reserve_wh.is_empty();
    let mut open_value = Arr2::filled(slots + 1, count, 0.0);
    value.row_mut(slots).copy_from_slice(&value_end[..count]);
    if flagged && flag_last >= slots as i64 {
        for i in 0..count {
            open_value[(slots, i)] = value_end[i] + max_zero(flag_target_wh - nodes[i]) * penalty_per_wh;
        }
    }
    for slot in (0..slots).rev() {
        // Die Strafe der Frist gilt für den Stand zu Beginn des Fristslots.
        let only_idle = valid.row(slot)[1..].iter().all(|&v| v == 0);
        if is_vehicle && only_idle {
            for i in 0..count {
                value[(slot, i)] = value[(slot + 1, i)];
            }
            if slot as i64 == deadline {
                for i in 0..count {
                    value[(slot, i)] += max_zero(penalty_target_wh - nodes[i]) * penalty_per_wh;
                    if !vehicle_value.is_empty() {
                        value[(slot, i)] -= stored_energy_value(vehicle_value, nodes[i]);
                    }
                }
            }
            continue;
        }
        load_slot(slot, pv, load, price, tariff, available, plan_grid, plan_discharge, plan_pv, plan_export, plan_vehicle, &mut one);
        if flagged && slot as i64 + 1 == flag_last && flag_last < slots as i64 {
            for i in 0..count {
                open_value[(slot + 1, i)] = value[(slot + 1, i)] + max_zero(flag_target_wh - nodes[i]) * penalty_per_wh;
            }
        }
        let track = flagged && (slot as i64) < flag_last;
        for i in 0..count {
            let mut best = f64::INFINITY;
            let mut best_open = f64::INFINITY;
            for action in 0..actions {
                if valid[(slot, action)] == 0 {
                    continue;
                }
                let row = action_of(values, slot, action);
                if valid[(slot, action)] != MANDATORY && !usable(row, nodes[i], low_wh, high_wh, is_vehicle) {
                    continue;
                }
                for s in 0..storages {
                    soc[s] = soc_path[(s, slot)];
                }
                soc[storage] = nodes[i];
                set_action(&mut one, storage, batteries, row);
                let cost = run_slot(kern, slot, &mut soc, &mut one, batteries, import_penalty_per_wh);
                let total = cost + extra[(slot, action)] + interpolate(nodes, value.row(slot + 1), soc[storage], false);
                if total < best {
                    best = total;
                }
                if track {
                    let total_open = if soc[storage] >= flag_target_wh - 1e-6 {
                        total
                    } else {
                        cost + extra[(slot, action)] + interpolate(nodes, open_value.row(slot + 1), soc[storage], false)
                    };
                    if total_open < best_open {
                        best_open = total_open;
                    }
                }
            }
            value[(slot, i)] = best;
            if track {
                open_value[(slot, i)] = best_open;
            }
        }
        if reserved && reserve_wh[slot] > 0.0 {
            // Die Reserve gilt für den Stand zu Beginn des Slots, wie die Frist.
            for i in 0..count {
                let missing = max_zero(reserve_wh[slot] - nodes[i]) * reserve_per_wh;
                value[(slot, i)] += missing;
                if track {
                    open_value[(slot, i)] += missing;
                }
            }
        }
        if slot as i64 == deadline {
            for i in 0..count {
                value[(slot, i)] += max_zero(penalty_target_wh - nodes[i]) * penalty_per_wh;
                if !vehicle_value.is_empty() {
                    value[(slot, i)] -= stored_energy_value(vehicle_value, nodes[i]);
                }
            }
        }
    }

    // Vorwärts vom echten Stand: alle Aktionen am tatsächlichen Stand neu bewerten.
    let mut state = soc_start;
    let mut total_value = 0.0;
    let mut reached = !flagged || soc_start >= flag_target_wh - 1e-6;
    for slot in 0..slots {
        load_slot(slot, pv, load, price, tariff, available, plan_grid, plan_discharge, plan_pv, plan_export, plan_vehicle, &mut one);
        let mut best = f64::INFINITY;
        let mut best_action = None;
        let mut best_state = state;
        let mut best_cost = 0.0;
        for action in 0..actions {
            if valid[(slot, action)] == 0 {
                continue;
            }
            let row = action_of(values, slot, action);
            if valid[(slot, action)] != MANDATORY && !usable(row, state, low_wh, high_wh, is_vehicle) {
                continue;
            }
            for s in 0..storages {
                soc[s] = soc_path[(s, slot)];
            }
            soc[storage] = state;
            set_action(&mut one, storage, batteries, row);
            let mut cost = run_slot(kern, slot, &mut soc, &mut one, batteries, import_penalty_per_wh);
            cost += extra[(slot, action)];
            let closed = reached || slot as i64 >= flag_last || soc[storage] >= flag_target_wh - 1e-6;
            let next = if closed { value.row(slot + 1) } else { open_value.row(slot + 1) };
            let total = cost + interpolate(nodes, next, soc[storage], false);
            if total < best {
                best = total;
                best_action = Some(action);
                best_state = soc[storage];
                best_cost = cost;
            }
        }
        // Ohne zulässige Aktion im Slot: `inf`, `chosen` ist dann unvollständig (EOS d461b80d).
        let Some(best_action) = best_action else { return f64::INFINITY };
        chosen.row_mut(slot).copy_from_slice(action_of(values, slot, best_action));
        state = best_state;
        if state >= flag_target_wh - 1e-6 {
            reached = true;
        }
        total_value += best_cost;
    }
    total_value
}

/// Zelle eines Ladestands; `int(x + 0.5)` schneidet zur Null hin ab.
#[inline]
fn cell(state: f64, low: f64, width: f64) -> i64 {
    ((state - low) / width + 0.5) as i64
}

/// Gemeinsamer Plan zweier Speicher: Vorwärtssuche mit Marken in einem Korridor aus Zellen.
/// `geometry`: `(2, 6)` mit low, Zellbreite, voll (Stand, ab dem nicht geladen wird), Ziel, Strafe je fehlender Wh, Auto-Kennzeichen.
pub fn solve_pair(
    kern: &Kern,
    storage_a: usize,
    storage_b: usize,
    batteries: usize,
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    available: &Arr2<f64>,
    soc_path: &Arr2<f64>,
    soc_final: &[f64],
    plan_grid: &Arr2<f64>,
    plan_discharge: &Arr2<f64>,
    plan_pv: &Arr2<f64>,
    plan_export: &Arr2<f64>,
    plan_vehicle: &Arr2<f64>,
    values_a: &Arr3<f64>,
    valid_a: &Arr2<u8>,
    extra_a: &Arr2<f64>,
    values_b: &Arr3<f64>,
    valid_b: &Arr2<u8>,
    extra_b: &Arr2<f64>,
    geometry: &Arr2<f64>,
    corridor: usize,
    deadlines: &[i64],
    // Wert der Energie je Speicher, ohne die Nullzeilen des Originals (sie zählen nichts).
    vehicle_values: [&[f64]; 2],
    import_penalty_per_wh: f64,
    // `(2, slots + 1)` Reserve der beiden Speicher je Slotbeginn [Wh], `(2, 0)` für keine.
    reserve_wh: &Arr2<f64>,
    // Strafe je fehlender Wh der Reserve an einem Slotbeginn.
    reserve_per_wh: [f64; 2],
    label_cost: &mut Arr2<f64>,
    label_a: &mut Arr2<f64>,
    label_b: &mut Arr2<f64>,
    back_label: &mut Arr2<i64>,
    back_action_a: &mut Arr2<i64>,
    back_action_b: &mut Arr2<i64>,
) {
    let slots = pv.len();
    let storages = soc_path.rows;
    let width = 2 * corridor + 1;
    let mut one = make_one_slot_arrays(storages, batteries);
    let mut soc = vec![0.0; storages];
    let vehicle_a = geometry[(0, 5)] != 0.0;
    let vehicle_b = geometry[(1, 5)] != 0.0;
    for slot in 0..=slots {
        for label in 0..width * width {
            label_cost[(slot, label)] = f64::INFINITY;
        }
    }
    let middle = corridor * width + corridor;
    label_cost[(0, middle)] = 0.0;
    label_a[(0, middle)] = soc_path[(storage_a, 0)];
    label_b[(0, middle)] = soc_path[(storage_b, 0)];
    for slot in 0..slots {
        load_slot(slot, pv, load, price, tariff, available, plan_grid, plan_discharge, plan_pv, plan_export, plan_vehicle, &mut one);
        // Zellen des aktuellen Verlaufs im nächsten Slot.
        let (next_a, next_b) = if slot + 1 < slots {
            (soc_path[(storage_a, slot + 1)], soc_path[(storage_b, slot + 1)])
        } else {
            (soc_final[storage_a], soc_final[storage_b])
        };
        for label in 0..width * width {
            let mut base_cost = label_cost[(slot, label)];
            if base_cost.is_infinite() {
                continue;
            }
            let state_a = label_a[(slot, label)];
            let state_b = label_b[(slot, label)];
            if slot as i64 == deadlines[0] {
                base_cost += max_zero(geometry[(0, 3)] - state_a) * geometry[(0, 4)];
                base_cost -= stored_energy_value(vehicle_values[0], state_a);
            }
            if slot as i64 == deadlines[1] {
                base_cost += max_zero(geometry[(1, 3)] - state_b) * geometry[(1, 4)];
                base_cost -= stored_energy_value(vehicle_values[1], state_b);
            }
            if reserve_wh.cols > 0 {
                base_cost += max_zero(reserve_wh[(0, slot)] - state_a) * reserve_per_wh[0];
                base_cost += max_zero(reserve_wh[(1, slot)] - state_b) * reserve_per_wh[1];
            }
            for action_a in 0..values_a.dims[1] {
                if valid_a[(slot, action_a)] == 0 {
                    continue;
                }
                let row_a = action_of(values_a, slot, action_a);
                if valid_a[(slot, action_a)] != MANDATORY && !usable(row_a, state_a, geometry[(0, 0)], geometry[(0, 2)], vehicle_a) {
                    continue;
                }
                for action_b in 0..values_b.dims[1] {
                    if valid_b[(slot, action_b)] == 0 {
                        continue;
                    }
                    let row_b = action_of(values_b, slot, action_b);
                    if valid_b[(slot, action_b)] != MANDATORY && !usable(row_b, state_b, geometry[(1, 0)], geometry[(1, 2)], vehicle_b) {
                        continue;
                    }
                    for s in 0..storages {
                        soc[s] = soc_path[(s, slot)];
                    }
                    soc[storage_a] = state_a;
                    soc[storage_b] = state_b;
                    set_action(&mut one, storage_a, batteries, row_a);
                    set_action(&mut one, storage_b, batteries, row_b);
                    let mut cost = run_slot(kern, slot, &mut soc, &mut one, batteries, import_penalty_per_wh);
                    cost += base_cost + extra_a[(slot, action_a)] + extra_b[(slot, action_b)];
                    let new_a = soc[storage_a];
                    let new_b = soc[storage_b];
                    let cell_a = cell(new_a, geometry[(0, 0)], geometry[(0, 1)]);
                    let cell_b = cell(new_b, geometry[(1, 0)], geometry[(1, 1)]);
                    let center_a = cell(next_a, geometry[(0, 0)], geometry[(0, 1)]);
                    let center_b = cell(next_b, geometry[(1, 0)], geometry[(1, 1)]);
                    let row = cell_a - center_a + corridor as i64;
                    let column = cell_b - center_b + corridor as i64;
                    let limit = width as i64;
                    if row < 0 || row >= limit || column < 0 || column >= limit {
                        continue;
                    }
                    let target = (row * limit + column) as usize;
                    if cost < label_cost[(slot + 1, target)] {
                        label_cost[(slot + 1, target)] = cost;
                        label_a[(slot + 1, target)] = new_a;
                        label_b[(slot + 1, target)] = new_b;
                        back_label[(slot + 1, target)] = label as i64;
                        back_action_a[(slot + 1, target)] = action_a as i64;
                        back_action_b[(slot + 1, target)] = action_b as i64;
                    }
                }
            }
        }
    }
}

/// Ergebnis von [`thermal_cost_curve`]: `curve[(slot, stufe, anlauf)]` und der Ladestand nach dem letzten Slot.
#[derive(Clone, Debug)]
pub struct ThermalCurve {
    pub curve: Arr3<f64>,
    /// `final_soc[((slot * stufen + stufe) * 2 + anlauf) * speicher + speicher_nr]`
    pub final_soc: Vec<f64>,
    pub storages: usize,
}

/// Eingaben der Plan-Arrays der Kostenkurve (Python: `plan_grid` bis `plan_vehicle`).
pub struct PlanArrays<'a> {
    pub grid: &'a Arr2<f64>,
    pub discharge: &'a Arr2<f64>,
    pub pv_charge: &'a Arr2<f64>,
    pub export: &'a Arr2<f64>,
    pub vehicle: &'a Arr2<f64>,
}

/// Port von `dpkernel.thermal_cost_curve`: die genauen Kosten jedes (Slot, Wärmestufe, Anlauf) mit verfolgten Folgen [EUR].
///
/// `curve[slot, stufe, anlauf]` ist die Bilanz plus Strafe für Bezug über der Netzgrenze der Slots ab `slot`, wenn die
/// Wärmepumpe in `slot` diese Stufe fährt und alles andere im jetzigen Plan bleibt. `anlauf` 0: Slot nach einem Slot
/// mit gleichem Laufanteil (keine Startenergie), 1: nach einer Pause (nur für die oberste Stufe). `inf`: nicht gerechnet.
#[allow(clippy::too_many_arguments)]
pub fn thermal_cost_curve(
    kern: &Kern,
    batteries: usize,
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    available: &Arr2<f64>,
    soc_path: &Arr2<f64>,
    plan: &PlanArrays<'_>,
    unit: &ThermalParams,
    levels: &Arr2<f64>,
    counts: &[usize],
    import_penalty_per_wh: f64,
    current_wh: &[f64],
) -> ThermalCurve {
    let slots = pv.len();
    let storages = soc_path.rows;
    let mut one = make_one_slot_arrays(storages, batteries);
    let mut soc = vec![0.0; storages];
    let mut curve = Arr3::filled(slots, levels.cols, 2, f64::INFINITY);
    let mut final_soc = vec![0.0; slots * levels.cols * 2 * storages];
    // Der jetzige Plan: Kosten je Slot und die Zustände danach.
    let mut base_cost = vec![0.0; slots];
    let mut after = Arr2::filled(slots, storages, 0.0);
    for storage in 0..storages {
        soc[storage] = soc_path[(storage, 0)];
    }
    macro_rules! load_it {
        ($slot:expr) => {
            load_slot(
                $slot,
                pv,
                load,
                price,
                tariff,
                available,
                plan.grid,
                plan.discharge,
                plan.pv_charge,
                plan.export,
                plan.vehicle,
                &mut one,
            )
        };
    }
    for slot in 0..slots {
        load_it!(slot);
        base_cost[slot] = run_slot(kern, slot, &mut soc, &mut one, batteries, import_penalty_per_wh);
        for storage in 0..storages {
            after[(slot, storage)] = soc[storage];
        }
    }
    let mut base_tail = vec![0.0; slots + 1];
    for slot in (0..slots).rev() {
        base_tail[slot] = base_tail[slot + 1] + base_cost[slot];
    }
    for slot in 0..slots {
        for level in 0..counts[slot] {
            let heat = levels[(slot, level)];
            for ramp in 0..2usize {
                if ramp == 1 && level + 1 < counts[slot] {
                    continue; // nur die oberste Stufe braucht den Start (ihr Preis je Einheit Rampe)
                }
                let previous = if ramp == 1 { 0.0 } else { 1.0 };
                let (energy, _) = thermal_electric_wh(unit, slot, heat, previous);
                for storage in 0..storages {
                    soc[storage] = soc_path[(storage, slot)];
                }
                load_it!(slot);
                one.load[0] = load[slot] - current_wh[slot] + energy;
                let mut total = run_slot(kern, slot, &mut soc, &mut one, batteries, import_penalty_per_wh);
                let mut follow = slot + 1;
                while follow < slots {
                    let mut same = true;
                    for storage in 0..storages {
                        if (soc[storage] - after[(follow - 1, storage)]).abs() > 1e-9 {
                            same = false;
                        }
                    }
                    if same {
                        break;
                    }
                    load_it!(follow);
                    total += run_slot(kern, follow, &mut soc, &mut one, batteries, import_penalty_per_wh);
                    follow += 1;
                }
                if follow < slots {
                    total += base_tail[follow];
                    for storage in 0..storages {
                        soc[storage] = after[(slots - 1, storage)];
                    }
                }
                curve[(slot, level, ramp)] = total;
                let base = ((slot * levels.cols + level) * 2 + ramp) * storages;
                final_soc[base..base + storages].copy_from_slice(&soc);
            }
        }
    }
    ThermalCurve { curve, final_soc, storages }
}

#[cfg(test)]
#[path = "dp_tests.rs"]
mod tests;
