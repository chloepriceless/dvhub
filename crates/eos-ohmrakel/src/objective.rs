//! Objective of a plan: the cost balance plus everything an algorithm must be steered by.
//! Port von `optimization/objective.py`, mit den thermischen Teilen (Komfort, Schutz, Endwert der Wärme).
use crate::arr::{Arr2, Arr3};
use crate::devices::inverter::{InverterParams, reference_dc_to_ac_efficiency};
use crate::devices::py_min;
use crate::devices::storage::StorageParams;
use crate::devices::thermal::{ThermalParams, base_electric_w};
use crate::kernel::core;
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, ThermalResult, shared_thermal_load, simulate_thermal};
use crate::numpy::np_mean;
use crate::softreserve::{self, SoftReserve};
use crate::tailvalue::{TailLimits, build_tail_value_curve};
use crate::terminalvalue::{
    ValueCurve, build_continuation_curve, combine_batteries, highest_soc_wh, interpolate, numpy_order, py_sum, trailing_window,
};

pub const DEFAULT_IMPORT_LIMIT_PENALTY_EUR_PER_KWH: f64 = 10.0;

// Parts of the objective, in the order of the result array.
pub const P_BALANCE: usize = 0;
pub const P_TERMINAL: usize = 1;
pub const P_VEHICLE: usize = 2;
pub const P_FULL_CHARGE: usize = 3;
pub const P_BREAK_EVEN: usize = 4;
pub const P_IMPORT_LIMIT: usize = 5;
pub const P_TOTAL: usize = 6;
pub const P_VEHICLE_VALUE: usize = 7;
pub const P_RESERVE: usize = 8;
pub const N_PARTS: usize = 9;

pub const DEFAULT_COMFORT_EUR_PER_KH: f64 = 100.0;
pub const DEFAULT_PROTECTION_EUR_PER_KH: f64 = 1000.0;

/// `"FIXED"` oder `"AUTO"` im Original.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalValueMode {
    #[default]
    Fixed,
    Auto,
}

/// How the energy left in the batteries is valued.
#[derive(Clone, Debug)]
pub struct TerminalValueSettings {
    pub mode: TerminalValueMode,
    pub fixed_price_per_wh: f64,
    pub lookahead: bool,
    pub window_slots: usize,
    /// Grid charge levels the lookahead may choose; empty for no grid charging.
    pub tail_charge_rates: Vec<f64>,
    /// Ceiling of the local discharge in the lookahead, as factor of the rated discharge power (EOS d461b80d).
    pub tail_discharge_limit: f64,
    pub tail_export_rates: Vec<f64>,
    pub appliance_estimate_window_wh: Option<Vec<f64>>,
    pub appliance_estimate_tail_wh: Option<Vec<f64>>,
    /// Whether the pooled battery may idle without PV charging.
    pub tail_pv_charge_switchable: bool,
}

impl Default for TerminalValueSettings {
    fn default() -> Self {
        Self {
            mode: TerminalValueMode::Fixed,
            fixed_price_per_wh: 0.0,
            lookahead: false,
            window_slots: 96,
            tail_charge_rates: vec![1.0],
            tail_discharge_limit: 1.0,
            tail_export_rates: vec![1.0],
            appliance_estimate_window_wh: None,
            appliance_estimate_tail_wh: None,
            tail_pv_charge_switchable: true,
        }
    }
}

/// Preise der Wärmegeräte. Nur damit Einstellungen vollständig durchgereicht werden; ohne
/// Wärmegeräte haben sie keine Wirkung, mit ihnen bricht `Objective::new` ab.
#[derive(Clone, Debug)]
pub struct ThermalObjectiveSettings {
    pub comfort_eur_per_kh: f64,
    pub protection_eur_per_kh: f64,
    pub terminal_scale: f64,
}

impl Default for ThermalObjectiveSettings {
    fn default() -> Self {
        Self { comfort_eur_per_kh: DEFAULT_COMFORT_EUR_PER_KH, protection_eur_per_kh: DEFAULT_PROTECTION_EUR_PER_KH, terminal_scale: 1.0 }
    }
}

/// Charge target of a vehicle; `deadline_slot` None: end of the horizon.
#[derive(Clone, Debug, PartialEq)]
pub struct VehicleTarget {
    pub target_soc_pct: f64,
    pub deadline_slot: Option<usize>,
    /// Value of the energy stored above the target, judged at the same moment: `(state of charge [%],
    /// value [EUR per stored kWh])` with rising states of charge and values that do not rise.
    pub value_steps: Vec<(f64, f64)>,
}

/// Periodic full charge of a battery: reach `target_soc_pct` once before the deadline.
#[derive(Clone, Debug, PartialEq)]
pub struct FullChargeTarget {
    pub target_soc_pct: f64,
    pub deadline_slot: usize,
    /// Slots, in denen die Batterie am Ziel bleiben muss (`objective.py`: `hold_slots: int = 0`,
    /// Dokumentiert in 179-192 von 0974b4cc; 0: einmal erreichen genügt). Gezählt wird der höchste
    /// Ladestand über `hold_slots + 1` aufeinanderfolgende Slot-Anfangswerte (`held_full_charge_soc`).
    pub hold_slots: i64,
}

/// Reserve of a battery for unplanned consumption in one run, indexed from the current slot
/// (`optimization.reserve.ReserveTargets`). Python computes it from the windows; the kernel only
/// uses `required_percent` (the floor reaches the kernel as `StorageParams::discharge_floor_pct`).
#[derive(Clone, Debug, PartialEq)]
pub struct ReserveTargets {
    /// SoC planned discharge must not go below, per slot [%]; 0.0 outside the windows.
    pub floor_percent: Vec<f64>,
    /// SoC required at each slot boundary [%]: index 0 the start of the current slot, the last one
    /// the end of the run; 0.0 means no requirement.
    pub required_percent: Vec<f64>,
    /// Leading window slots that keep the start SoC (the run started below the reserve).
    pub relaxed_slots: usize,
}

/// Weights and targets of the objective.
#[derive(Clone, Debug)]
pub struct ObjectiveSettings {
    pub terminal_value: TerminalValueSettings,
    pub vehicle_targets: Vec<Option<VehicleTarget>>,
    pub full_charge_targets: Vec<Option<FullChargeTarget>>,
    /// One reserve (or None) per battery; empty for none.
    pub reserve_targets: Vec<Option<ReserveTargets>>,
    /// Weiche Reserve je Akku (A-P09-46, nicht in Python); leer für keine.
    pub soft_reserves: Vec<Option<SoftReserve>>,
    pub vehicle_miss_eur_per_pct: f64,
    pub full_charge_miss_eur_per_pct: f64,
    /// Price of one percent point below the reserve for one hour.
    pub reserve_miss_eur_per_pct_h: f64,
    pub ac_break_even_factor: f64,
    pub import_limit_eur_per_kwh: f64,
    pub thermal: ThermalObjectiveSettings,
}

impl Default for ObjectiveSettings {
    fn default() -> Self {
        Self {
            terminal_value: TerminalValueSettings::default(),
            vehicle_targets: Vec::new(),
            full_charge_targets: Vec::new(),
            reserve_targets: Vec::new(),
            soft_reserves: Vec::new(),
            vehicle_miss_eur_per_pct: 10.0,
            full_charge_miss_eur_per_pct: 10.0,
            reserve_miss_eur_per_pct_h: 10.0,
            ac_break_even_factor: 1.0,
            import_limit_eur_per_kwh: DEFAULT_IMPORT_LIMIT_PENALTY_EUR_PER_KWH,
            thermal: ThermalObjectiveSettings::default(),
        }
    }
}

/// The parts of the objective of one plan [EUR]; `total_eur` is the sum to minimize.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjectiveBreakdown {
    pub balance_eur: f64,
    pub terminal_value_eur: f64,
    pub vehicle_target_penalty_eur: f64,
    pub full_charge_penalty_eur: f64,
    pub ac_break_even_penalty_eur: f64,
    pub import_limit_penalty_eur: f64,
    pub total_eur: f64,
    pub comfort_penalty_eur: f64,
    pub protection_penalty_eur: f64,
    pub heat_terminal_eur: f64,
    pub vehicle_value_eur: f64,
    pub reserve_penalty_eur: f64,
}

/// The parts of the objective of many plans; each field has one entry per plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjectiveBatch {
    pub balance_eur: Vec<f64>,
    pub terminal_value_eur: Vec<f64>,
    pub vehicle_target_penalty_eur: Vec<f64>,
    pub full_charge_penalty_eur: Vec<f64>,
    pub ac_break_even_penalty_eur: Vec<f64>,
    pub import_limit_penalty_eur: Vec<f64>,
    pub total_eur: Vec<f64>,
    pub comfort_penalty_eur: Vec<f64>,
    pub protection_penalty_eur: Vec<f64>,
    pub heat_terminal_eur: Vec<f64>,
    pub vehicle_value_eur: Vec<f64>,
    pub reserve_penalty_eur: Vec<f64>,
}

// Columns of the per-battery array.
pub const B_MIN_SOC_WH: usize = 0;
pub const B_DISCHARGING_EFFICIENCY: usize = 1;
pub const B_REFERENCE_EFFICIENCY: usize = 2;
pub const B_AC_TO_DC: usize = 3;
pub const B_CHARGING_EFFICIENCY: usize = 4;
pub const B_MAX_CHARGE_W: usize = 5;
pub const B_LCOS_PER_WH: usize = 6;
pub const B_BREAK_EVEN_ACTIVE: usize = 7;
pub const B_FULL_TARGET: usize = 8; // NaN without full charge target
pub const B_FULL_DEADLINE: usize = 9;
pub const B_CAPACITY_WH: usize = 10;
pub const B_FULL_WINDOW: usize = 11; // consecutive slots the full charge has to be held
pub const N_BATTERY_COLUMNS: usize = 12;

// Columns of the per-vehicle array.
pub const V_ACTIVE: usize = 0;
pub const V_TARGET: usize = 1;
pub const V_DEADLINE: usize = 2; // -1 for the end of the horizon
pub const V_CAPACITY_WH: usize = 3;
pub const N_VEHICLE_COLUMNS: usize = 4;

// Columns of a segment of the value of the energy stored in a vehicle.
pub const VS_LOWER_WH: usize = 0;
pub const VS_UPPER_WH: usize = 1;
pub const VS_EUR_PER_WH: usize = 2;
pub const N_VALUE_COLUMNS: usize = 3;

/// Return the value of the energy stored in a vehicle [EUR]. `segments` are ascending ranges of
/// stored energy, `N_VALUE_COLUMNS` values each; empty (or zeros) for no value.
#[inline]
pub fn stored_energy_value(segments: &[f64], energy_wh: f64) -> f64 {
    let mut value = 0.0;
    for segment in segments.chunks(N_VALUE_COLUMNS) {
        let upper = py_min(energy_wh, segment[VS_UPPER_WH]);
        if upper > segment[VS_LOWER_WH] {
            value += (upper - segment[VS_LOWER_WH]) * segment[VS_EUR_PER_WH];
        }
    }
    value
}

/// Return the value steps of a vehicle as segments of stored energy, see `VehicleTarget`.
/// Empty if the steps are not active: charging cannot earn any value then.
pub fn value_segments(target: Option<&VehicleTarget>, vehicle: &StorageParams) -> Vec<f64> {
    let mut segments = Vec::new();
    let Some(target) = target else { return segments };
    // Python `max(a, b)` and `min(a, b)`.
    let floor = if target.target_soc_pct > vehicle.initial_soc_pct { target.target_soc_pct } else { vehicle.initial_soc_pct };
    let mut lower = target.target_soc_pct;
    for &(soc_pct, eur_per_kwh) in &target.value_steps {
        let upper = if vehicle.max_soc_pct < soc_pct { vehicle.max_soc_pct } else { soc_pct };
        if upper > lower && eur_per_kwh > 0.0 {
            segments.extend([lower / 100.0 * vehicle.capacity_wh, upper / 100.0 * vehicle.capacity_wh, eur_per_kwh / 1000.0]);
        }
        if upper > lower {
            lower = upper;
        }
    }
    let highest = segments.chunks(N_VALUE_COLUMNS).next_back().map(|segment| segment[VS_UPPER_WH]);
    if highest.is_none_or(|upper| upper <= floor / 100.0 * vehicle.capacity_wh) {
        segments.clear();
    }
    segments
}

/// Start-of-slot state of charge `(storages, slots)` [%] as a strided view, without a copy.
#[derive(Clone, Copy, Debug)]
pub struct SocView<'a> {
    data: &'a [f64],
    offset: usize,
    stride: usize,
    length: usize,
}

impl<'a> SocView<'a> {
    /// The rows `device[:, DV_SOC_PCT]` of the kernel result.
    pub fn of_device(device: &'a Arr3<f64>) -> Self {
        let [_, rows, length] = device.dims;
        Self { data: &device.data, offset: core::DV_SOC_PCT * length, stride: rows * length, length }
    }

    /// A plain `(storages, slots)` array.
    pub fn of_rows(rows: &'a Arr2<f64>) -> Self {
        Self { data: &rows.data, offset: 0, stride: rows.cols, length: rows.cols }
    }

    #[inline]
    fn row(&self, storage: usize) -> &'a [f64] {
        let start = storage * self.stride + self.offset;
        &self.data[start..start + self.length]
    }
}

/// Return per slot the best future price whose load the stored energy does not cover.
pub fn best_uncovered_prices(prices: &[f64], loads: &[f64], free_ac_wh: f64) -> Vec<f64> {
    let count = prices.len();
    let mut best = vec![0.0; count];
    let mut order: Vec<usize> = Vec::with_capacity(count);
    for hour in 0..count {
        if hour + 1 >= count {
            continue;
        }
        order.clear();
        order.extend(hour + 1..count);
        order.sort_by(|&a, &b| numpy_order(-prices[a], -prices[b]));
        let mut remaining = free_ac_wh;
        for &future in &order {
            if remaining >= loads[future] {
                remaining -= loads[future];
            } else {
                best[hour] = prices[future];
                break;
            }
        }
    }
    best
}

/// Return the break-even penalty of grid charging at level 1.0 in one slot [EUR].
#[inline]
pub fn break_even_unit_cost(
    battery_columns: &Arr2<f64>,
    battery: usize,
    charge_price: f64,
    best_uncovered: f64,
    slot_hours: f64,
    break_even_factor: f64,
) -> f64 {
    let row = battery_columns.row(battery);
    if row[B_BREAK_EVEN_ACTIVE] == 0.0 || charge_price <= 0.0 {
        return 0.0;
    }
    let round_trip = row[B_AC_TO_DC] * row[B_CHARGING_EFFICIENCY] * row[B_DISCHARGING_EFFICIENCY] * row[B_REFERENCE_EFFICIENCY];
    if round_trip <= 0.0 {
        return 0.0;
    }
    let break_even_price = charge_price / round_trip + row[B_LCOS_PER_WH] / row[B_REFERENCE_EFFICIENCY];
    if best_uncovered >= break_even_price {
        return 0.0;
    }
    let dc_wh = row[B_MAX_CHARGE_W] * slot_hours;
    let ac_to_dc = row[B_AC_TO_DC];
    let ac_wh = dc_wh / if ac_to_dc < 1e-9 { 1e-9 } else { ac_to_dc };
    ac_wh * (break_even_price - best_uncovered) * break_even_factor
}

/// Usable AC energy of the batteries in a final state [Wh].
#[inline]
fn usable_energy_wh(battery_columns: &Arr2<f64>, final_soc_wh: &[f64]) -> f64 {
    let mut energy = 0.0;
    for battery in 0..battery_columns.rows {
        let row = battery_columns.row(battery);
        // Ein Akku unter seinem Minimum hat nichts zu geben, nimmt aber den anderen nichts (EOS d461b80d).
        let above = final_soc_wh[battery] - row[B_MIN_SOC_WH];
        energy += (if 0.0 > above { 0.0 } else { above }) * row[B_DISCHARGING_EFFICIENCY] * row[B_REFERENCE_EFFICIENCY];
    }
    energy
}

/// `held_full_charge_soc`: höchster Ladestand, der `window` Slots am Stück gehalten wird [%].
/// Die Werte sind `earlier`, die ersten `last` Werte von `current` und, wenn `final_pct` nicht
/// NaN ist, `final_pct`, in dieser Reihenfolge. Ohne Fenster ist es ihr Maximum; mit einem
/// Fenster aus n Slots der höchste Minimalwert über n + 1 aufeinanderfolgenden Werten. Ein
/// Fenster, das nicht passt, rechnet den Minimalwert aller Werte. `-inf` ohne Werte.
pub fn held_full_charge_soc(earlier: &[f64], current: &[f64], last: usize, final_pct: f64, window: i64) -> f64 {
    let head = earlier.len();
    let extra = if final_pct.is_nan() { 0 } else { 1 };
    let count = head + last + extra;
    if count == 0 {
        return f64::NEG_INFINITY;
    }
    let mut values = Vec::with_capacity(count);
    values.extend_from_slice(earlier);
    values.extend_from_slice(&current[..last]);
    if extra > 0 {
        values.push(final_pct);
    }
    if window <= 0 {
        return values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    }
    let count = count as i64;
    if window >= count {
        return values.iter().copied().fold(f64::INFINITY, f64::min);
    }
    let mut best = f64::NEG_INFINITY;
    for begin in 0..count - window {
        let mut lowest = values[begin as usize];
        for position in begin + 1..begin + window + 1 {
            let value = values[position as usize];
            if value < lowest {
                lowest = value;
            }
        }
        if lowest > best {
            best = lowest;
        }
    }
    best
}

/// Compute the parts of the objective of one simulated plan into `parts` (`N_PARTS` entries).
/// Parameter wie im Original; `soc_pct` deckt die Slots ab `start_slot` ab. `earlier_soc_pct`
/// trägt den Verlauf `(batteries, k)` der Slot-Anfangswerte vor `start_slot` flach in
/// Zeilenordnung [%] (Breite `k = len / batteries`); leer `(batteries, 0)` ohne Verlauf.
pub fn objective_parts(
    start_slot: usize,
    slots: usize,
    slot_h: f64,
    first_slot_fraction: f64,
    balance: f64,
    import_excess_wh: f64,
    soc_pct: SocView<'_>,
    earlier_soc_pct: &[f64],
    final_soc_wh: &[f64],
    plan_grid_charge: &Arr2<f64>,
    batteries: usize,
    battery_columns: &Arr2<f64>,
    vehicle_columns: &Arr2<f64>,
    prices: &[f64],
    best_prices: &[f64],
    curve_x: &[f64],
    curve_y: &[f64],
    curve_clamp: bool,
    fixed_price_per_wh: f64,
    break_even_factor: f64,
    vehicle_miss: f64,
    full_charge_miss: f64,
    import_limit_eur_per_kwh: f64,
    vehicle_values: &Arr3<f64>,
    reserve_pct: &Arr2<f64>,
    reserve_miss: f64,
    parts: &mut [f64],
) {
    let length = (slots - start_slot) as i64;

    // Credit for the energy left in the batteries.
    let mut credit = 0.0;
    if batteries > 0 {
        let energy = usable_energy_wh(battery_columns, final_soc_wh);
        credit = if !curve_x.is_empty() { interpolate(curve_x, curve_y, energy, curve_clamp) } else { energy * fixed_price_per_wh };
    }

    // Vehicle targets and the value of the energy above them, at the same moment.
    let mut vehicle_penalty = 0.0;
    let mut vehicle_value = 0.0;
    let valued = vehicle_values.dims[1] > 0;
    let value_width = vehicle_values.dims[1] * vehicle_values.dims[2];
    for vehicle in 0..vehicle_columns.rows {
        let row = vehicle_columns.row(vehicle);
        if row[V_ACTIVE] == 0.0 && !valued {
            continue;
        }
        let storage = batteries + vehicle;
        let capacity = row[V_CAPACITY_WH];
        let mut reached = if capacity > 0.0 { final_soc_wh[storage] / capacity * 100.0 } else { 0.0 };
        let deadline = row[V_DEADLINE] as i64;
        if deadline >= 0 {
            let index = deadline - start_slot as i64;
            if index < length {
                reached = soc_pct.row(storage)[index.max(0) as usize];
            }
        }
        if valued {
            let segments = &vehicle_values.data[vehicle * value_width..(vehicle + 1) * value_width];
            vehicle_value += stored_energy_value(segments, reached / 100.0 * capacity);
        }
        let target = row[V_TARGET];
        if row[V_ACTIVE] != 0.0 && reached < target {
            vehicle_penalty += (target - reached).abs() * vehicle_miss;
        }
    }

    // Periodic full charge: the highest state of charge before the deadline counts, held for
    // the hold window if there is one.
    let mut full_penalty = 0.0;
    if batteries > 0 {
        let history_width = earlier_soc_pct.len() / batteries;
        for battery in 0..batteries {
            let row = battery_columns.row(battery);
            let target = row[B_FULL_TARGET];
            if target.is_nan() {
                continue;
            }
            let before = battery * history_width;
            let earlier_row = &earlier_soc_pct[before..before + history_width];
            let index = row[B_FULL_DEADLINE] as i64 - start_slot as i64;
            let last = (index.max(0) + 1).min(length) as usize;
            let mut final_pct = f64::NAN;
            if index >= length {
                let capacity = row[B_CAPACITY_WH];
                final_pct = if capacity > 0.0 { final_soc_wh[battery] / capacity * 100.0 } else { 0.0 };
            }
            let reached = held_full_charge_soc(earlier_row, &soc_pct.row(battery), last, final_pct, row[B_FULL_WINDOW] as i64);
            if reached < target {
                full_penalty += (target - reached) * full_charge_miss;
            }
        }
    }

    // Grid charging that cannot earn back its losses.
    let mut break_even = 0.0;
    if break_even_factor != 0.0 {
        for battery in 0..batteries {
            if battery_columns[(battery, B_BREAK_EVEN_ACTIVE)] == 0.0 {
                continue;
            }
            let levels = plan_grid_charge.row(battery);
            for slot in start_slot..slots {
                let ac_factor = levels[slot];
                if ac_factor <= 0.0 {
                    continue;
                }
                let scale = if slot == 0 { first_slot_fraction } else { 1.0 };
                break_even += ac_factor
                    * break_even_unit_cost(battery_columns, battery, prices[slot], best_prices[slot], slot_h * scale, break_even_factor);
            }
        }
    }

    // Reserve for unplanned consumption: every slot start it applies to, from the first
    // simulated one on, and the end of the horizon; weighted by the slot duration so that the
    // price does not depend on the slot length.
    let mut reserve_penalty = 0.0;
    if reserve_pct.cols > 0 {
        for battery in 0..batteries {
            let capacity = battery_columns[(battery, B_CAPACITY_WH)];
            for boundary in start_slot..=slots {
                let required = reserve_pct[(battery, boundary)];
                if required <= 0.0 {
                    continue;
                }
                let soc = if boundary < slots {
                    soc_pct.row(battery)[boundary - start_slot]
                } else if capacity > 0.0 {
                    final_soc_wh[battery] / capacity * 100.0
                } else {
                    0.0
                };
                if soc < required - 1e-9 {
                    reserve_penalty += (required - soc) * slot_h * reserve_miss;
                }
            }
        }
    }

    let limit_penalty = import_excess_wh / 1000.0 * import_limit_eur_per_kwh;
    parts[P_BALANCE] = balance;
    parts[P_TERMINAL] = credit;
    parts[P_VEHICLE] = vehicle_penalty;
    parts[P_FULL_CHARGE] = full_penalty;
    parts[P_BREAK_EVEN] = break_even;
    parts[P_IMPORT_LIMIT] = limit_penalty;
    parts[P_TOTAL] = balance - credit + vehicle_penalty + full_penalty + break_even + limit_penalty;
    parts[P_VEHICLE_VALUE] = vehicle_value;
    if valued {
        parts[P_TOTAL] -= vehicle_value;
    }
    parts[P_RESERVE] = reserve_penalty;
    if reserve_pct.cols > 0 {
        parts[P_TOTAL] += reserve_penalty;
    }
}

/// Simulate many plans from slot 0 and write the parts of their objective `(plans, N_PARTS)`.
/// Statt der sechs gestapelten Planfelder des Originals kommen die Pläne selbst (ohne Kopie);
/// das Auffüllen der Startliste mit -1 entfällt, es hat dort keine Wirkung.
pub fn evaluate_plans(
    soc_start: &[f64],
    constants: &[f64],
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    load_axis: &[f64],
    load_levels: &[f64],
    load_values: &Arr2<f64>,
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    s_rates: &Arr2<f64>,
    s_available: &Arr2<f64>,
    s_floor: &Arr2<f64>,
    batteries: usize,
    i_fields: &Arr2<f64>,
    curve_x_inv: &Arr3<f64>,
    curve_y_inv: &Arr3<f64>,
    run_energy: &Arr2<f64>,
    run_slots: &[i64],
    pinned: &Arr2<f64>,
    plans: &[Plan],
    battery_columns: &Arr2<f64>,
    vehicle_columns: &Arr2<f64>,
    best_prices: &[f64],
    curve_x: &[f64],
    curve_y: &[f64],
    curve_clamp: bool,
    fixed_price_per_wh: f64,
    break_even_factor: f64,
    vehicle_miss: f64,
    full_charge_miss: f64,
    import_limit_eur_per_kwh: f64,
    vehicle_values: &Arr3<f64>,
    reserve_pct: &Arr2<f64>,
    reserve_miss: f64,
    parts: &mut Arr2<f64>,
) {
    let slots = pv.len();
    let storages = s_fields.rows;
    let mut series = Arr2::filled(core::N_SERIES, slots, 0.0);
    let mut device = Arr3::filled(storages, core::N_DEVICE, slots, 0.0);
    let mut totals = [0.0; core::N_TOTALS];
    let mut soc = vec![0.0; storages];
    let no_history: Vec<f64> = Vec::new(); // `np.empty((batteries, 0))`: ohne Verlauf
    for (index, plan) in plans.iter().enumerate() {
        soc.copy_from_slice(soc_start);
        core::run_plan(
            0,
            &mut soc,
            constants,
            pv,
            load,
            price,
            tariff,
            load_axis,
            load_levels,
            load_values,
            s_fields,
            s_tables,
            s_rates,
            s_available,
            s_floor,
            batteries,
            i_fields,
            curve_x_inv,
            curve_y_inv,
            run_energy,
            run_slots,
            pinned,
            &plan.battery_grid_charge,
            &plan.battery_discharge_limit,
            &plan.battery_pv_charge,
            &plan.battery_export,
            &plan.vehicle_charge,
            &plan.appliance_starts,
            &mut series,
            &mut device,
            &mut totals,
            None,
            f64::INFINITY,
        );
        objective_parts(
            0,
            slots,
            constants[core::C_SLOT_H],
            constants[core::C_FIRST_SLOT_FRACTION],
            totals[core::TO_BALANCE],
            totals[core::TO_IMPORT_EXCESS],
            SocView::of_device(&device),
            &no_history,
            &soc,
            &plan.battery_grid_charge,
            batteries,
            battery_columns,
            vehicle_columns,
            price,
            best_prices,
            curve_x,
            curve_y,
            curve_clamp,
            fixed_price_per_wh,
            break_even_factor,
            vehicle_miss,
            full_charge_miss,
            import_limit_eur_per_kwh,
            vehicle_values,
            reserve_pct,
            reserve_miss,
            parts.row_mut(index),
        );
    }
}

/// The objective of a planning problem, prepared once and evaluated cheaply per plan.
#[derive(Clone, Debug)]
pub struct Objective {
    pub problem: PlanningProblem,
    pub settings: ObjectiveSettings,
    pub battery_columns: Arr2<f64>,
    pub has_full_charge: bool,
    pub vehicle_columns: Arr2<f64>,
    /// Segments of `stored_energy_value` per vehicle.
    pub vehicle_segments: Vec<Vec<f64>>,
    /// The same, padded with zeros: `(vehicles, segments, N_VALUE_COLUMNS)`.
    pub vehicle_values: Arr3<f64>,
    pub curve: ValueCurve,
    pub break_even_best: Vec<f64>,
    /// Reserve per battery at every slot start and after the last slot `(batteries, slots + 1)` [%];
    /// `(batteries, 0)` without any reserve.
    pub reserve_pct: Arr2<f64>,
    /// Wert einer Wh gespeicherter Wärme am Ende des Horizonts je Wärmegerät [EUR/Wh thermisch].
    pub heat_value: Vec<f64>,
}

/// Netzladen für eine weiche Reserve verdient ihren Wert zurück, auch wenn die Energie im Horizont nicht verbraucht wird
/// (sonst hielte die Amortisationsstrafe es für sinnlos). Die Preise gelten für alle Akkus gemeinsam; bei mehreren Akkus
/// sieht also auch einer ohne weiche Reserve den höheren Wert.
fn raise_for_soft_reserves(best: &mut [f64], reserves: &[Option<SoftReserve>], columns: &Arr2<f64>) {
    for (battery, reserve) in reserves.iter().enumerate() {
        let Some((reserve, last)) = reserve.as_ref().and_then(|r| Some((r, r.last_boundary()?))) else { continue };
        let delivery = columns[(battery, B_DISCHARGING_EFFICIENCY)] * columns[(battery, B_REFERENCE_EFFICIENCY)];
        if delivery <= 0.0 {
            continue;
        }
        let worth = reserve.value_eur_per_kwh / 1000.0 / delivery;
        let last = last.min(best.len());
        best[..last].iter_mut().filter(|price| **price < worth).for_each(|price| *price = worth);
    }
}

/// `heat_shortfall_eur`: Endwertstrafe eines Endzustands: die Wärme unter dem Bezug, bepreist [EUR].
pub fn heat_shortfall_eur(temperature: &[f64], reference: &[f64], capacity_wh_per_k: &[f64], value_per_wh: f64) -> f64 {
    let mut missing = 0.0;
    for state in 0..temperature.len() {
        if temperature[state] < reference[state] {
            missing += (reference[state] - temperature[state]) * capacity_wh_per_k[state];
        }
    }
    missing * value_per_wh
}

/// `heat_value_per_wh`: Wert einer Wh gespeicherter Wärme am Ende des Horizonts [EUR/Wh thermisch].
///
/// Mittlerer Bezugspreis (Endprognose, sonst Horizont) durch die mittlere Leistungszahl der letzten 24 Stunden mal
/// `scale`. 0 ohne Heizlast oder ohne laufbaren Slot, nie negativ.
pub fn heat_value_per_wh(unit: &ThermalParams, problem: &PlanningProblem, scale: f64) -> f64 {
    if scale == 0.0 || unit.reference_heat_w <= 0.0 {
        return 0.0;
    }
    let prices =
        if !problem.tail_import_price_per_wh.is_empty() { &problem.tail_import_price_per_wh } else { &problem.import_price_per_wh };
    // Python `round`: zur geraden Zahl bei genau .5.
    let hours = (24.0 / problem.slot_duration_h).round_ties_even() as usize;
    let last = unit.slots().saturating_sub(hours);
    let mut cops = Vec::new();
    for slot in last..unit.slots() {
        let Some((low, high)) = unit.heat_range_w(slot) else { continue };
        let middle = 0.5 * (low + high);
        let electric = base_electric_w(&unit.operating_heat_w, &unit.operating_electric_w, &unit.operating_count, slot, middle);
        if electric > 0.0 {
            cops.push(middle / electric);
        }
    }
    if cops.is_empty() {
        return 0.0;
    }
    let value = scale * np_mean(prices) / np_mean(&cops);
    crate::devices::py_max(value, 0.0)
}

impl Objective {
    /// Prepare the terminal value curve and the lookup tables of the penalties.
    pub fn new(problem: &PlanningProblem, settings: Option<ObjectiveSettings>) -> Result<Self, String> {
        let settings = settings.unwrap_or_default();
        let batteries = problem.batteries.len();
        let vehicles = problem.vehicles.len();
        if !settings.vehicle_targets.is_empty() && settings.vehicle_targets.len() != vehicles {
            return Err("vehicle_targets needs one entry per vehicle.".to_string());
        }
        if !settings.full_charge_targets.is_empty() && settings.full_charge_targets.len() != batteries {
            return Err("full_charge_targets needs one entry per battery.".to_string());
        }
        if !settings.reserve_targets.is_empty() && settings.reserve_targets.len() != batteries {
            return Err("reserve_targets needs one entry per battery.".to_string());
        }
        if !settings.soft_reserves.is_empty() && settings.soft_reserves.len() != batteries {
            return Err("soft_reserves needs one entry per battery.".to_string());
        }
        for reserve in settings.soft_reserves.iter().flatten() {
            reserve.validate(problem.slots())?;
        }
        let slot_h = problem.slot_duration_h;

        let mut columns = Arr2::filled(batteries, N_BATTERY_COLUMNS, 0.0);
        let mut free_ac_wh = 0.0;
        for (index, battery) in problem.batteries.iter().enumerate() {
            let unit = problem
                .inverters
                .iter()
                .rev()
                .find(|i| i.battery_index == Some(index))
                .ok_or_else(|| format!("No inverter for battery {index}."))?;
            let reference = reference_dc_to_ac_efficiency(unit, slot_h);
            let min_soc_wh = battery.min_soc_pct / 100.0 * battery.capacity_wh;
            let row = columns.row_mut(index);
            row[B_MIN_SOC_WH] = min_soc_wh;
            row[B_DISCHARGING_EFFICIENCY] = battery.discharging_efficiency;
            row[B_REFERENCE_EFFICIENCY] = reference;
            row[B_AC_TO_DC] = unit.ac_to_dc_efficiency;
            row[B_CHARGING_EFFICIENCY] = battery.charging_efficiency;
            row[B_MAX_CHARGE_W] = battery.max_charge_power_w;
            row[B_LCOS_PER_WH] = battery.lcos_per_kwh / 1000.0;
            let ac_possible = unit.ac_to_dc_efficiency > 0.0 && unit.max_ac_charge_power_w.is_none_or(|limit| limit > 0.0);
            row[B_BREAK_EVEN_ACTIVE] = if ac_possible { 1.0 } else { 0.0 };
            row[B_CAPACITY_WH] = battery.capacity_wh;
            let target = settings.full_charge_targets.get(index).and_then(Option::as_ref);
            row[B_FULL_TARGET] = target.map_or(f64::NAN, |t| t.target_soc_pct);
            row[B_FULL_DEADLINE] = target.map_or(0.0, |t| t.deadline_slot as f64);
            row[B_FULL_WINDOW] = target.map_or(0.0, |t| t.hold_slots as f64);
            let initial_wh = battery.initial_soc_pct / 100.0 * battery.capacity_wh;
            let stored = initial_wh - min_soc_wh;
            free_ac_wh += (if stored > 0.0 { stored } else { 0.0 }) * battery.discharging_efficiency * reference;
        }
        let has_full_charge = (0..batteries).any(|b| !columns[(b, B_FULL_TARGET)].is_nan());
        let mut reserve_pct = Arr2::filled(batteries, 0, 0.0);
        if settings.reserve_targets.iter().any(Option::is_some) {
            let width = problem.slots() + 1;
            reserve_pct = Arr2::filled(batteries, width, 0.0);
            for (index, reserve) in settings.reserve_targets.iter().enumerate() {
                let Some(reserve) = reserve else { continue };
                for (boundary, required) in reserve.required_percent.iter().take(width).enumerate() {
                    reserve_pct[(index, boundary)] = *required;
                }
            }
        }

        let mut vehicle_columns = Arr2::filled(vehicles, N_VEHICLE_COLUMNS, 0.0);
        let mut vehicle_segments = Vec::with_capacity(vehicles);
        for (index, vehicle) in problem.vehicles.iter().enumerate() {
            let wanted = settings.vehicle_targets.get(index).and_then(Option::as_ref);
            if wanted.is_some_and(|w| w.value_steps.iter().any(|s| !s.0.is_finite() || !s.1.is_finite())) {
                return Err(format!("vehicle_targets[{index}].value_steps: Every value must be finite."));
            }
            let row = vehicle_columns.row_mut(index);
            row[V_CAPACITY_WH] = vehicle.capacity_wh;
            row[V_DEADLINE] = -1.0;
            let segments = value_segments(wanted, vehicle);
            if let Some(wanted) = wanted {
                if wanted.target_soc_pct > vehicle.initial_soc_pct {
                    row[V_ACTIVE] = 1.0;
                    row[V_TARGET] = wanted.target_soc_pct;
                }
                if let Some(deadline) = wanted.deadline_slot
                    && (row[V_ACTIVE] != 0.0 || !segments.is_empty())
                {
                    row[V_DEADLINE] = deadline as f64;
                }
            }
            vehicle_segments.push(segments);
        }
        let width = vehicle_segments.iter().map(|s| s.len() / N_VALUE_COLUMNS).max().unwrap_or(0);
        let mut vehicle_values = Arr3::filled(vehicles, width, N_VALUE_COLUMNS, 0.0);
        for (index, segments) in vehicle_segments.iter().enumerate() {
            let start = index * width * N_VALUE_COLUMNS;
            vehicle_values.data[start..start + segments.len()].copy_from_slice(segments);
        }

        // Terminal value: one combined battery; mode and curve are decided once.
        let mut curve = ValueCurve::default();
        let mut tail_in_use = false;
        if batteries > 0 {
            let (combined, combined_inverter) = combine_batteries(&problem.batteries, &problem.inverters)?;
            let reference_total = reference_dc_to_ac_efficiency(&combined_inverter, slot_h);
            if settings.terminal_value.mode == TerminalValueMode::Auto {
                curve = build_curve(problem, &settings, &combined, &combined_inverter, reference_total)?;
                tail_in_use = !curve.clamp_at_zero && !curve.empty();
            }
        }
        let heat_value: Vec<f64> =
            problem.thermal.iter().map(|unit| heat_value_per_wh(unit, problem, settings.thermal.terminal_scale)).collect();
        let mut break_even_best = vec![0.0; problem.slots()];
        if batteries > 0 && !tail_in_use {
            break_even_best = best_uncovered_prices(&problem.import_price_per_wh, &problem.load_wh, free_ac_wh);
            raise_for_soft_reserves(&mut break_even_best, &settings.soft_reserves, &columns);
        } else {
            for battery in 0..batteries {
                columns[(battery, B_BREAK_EVEN_ACTIVE)] = 0.0;
            }
        }
        Ok(Self {
            problem: problem.clone(),
            settings,
            battery_columns: columns,
            has_full_charge,
            vehicle_columns,
            vehicle_segments,
            vehicle_values,
            curve,
            break_even_best,
            reserve_pct,
            heat_value,
        })
    }

    /// Endwertstrafe der Endtemperaturen eines Wärmegeräts [EUR].
    pub fn thermal_terminal_eur(&self, device: usize, final_temperature_c: &[f64]) -> f64 {
        let unit = &self.problem.thermal[device];
        heat_shortfall_eur(final_temperature_c, &unit.reference_temperature_c, &unit.capacity_wh_per_k, self.heat_value[device])
    }

    /// Komfort-, Schutz- und Endwertteil eines Wärmeergebnisses [EUR].
    pub fn thermal_penalties(&self, thermal: &ThermalResult) -> (f64, f64, f64) {
        let comfort_price = self.settings.thermal.comfort_eur_per_kh;
        let protection_price = self.settings.thermal.protection_eur_per_kh;
        let mut comfort = 0.0;
        let mut protection = 0.0;
        let mut terminal = 0.0;
        for device in 0..self.problem.thermal.len() {
            comfort += comfort_price * (thermal.under_kh[device] + thermal.over_kh[device]);
            protection += protection_price * thermal.protection_kh[device];
            let last = thermal.temperature_c[device].rows - 1;
            terminal += self.thermal_terminal_eur(device, thermal.temperature_c[device].row(last));
        }
        (comfort, protection, terminal)
    }

    /// Whether a battery has a reserve for unplanned consumption in this problem.
    pub fn has_reserve(&self) -> bool {
        self.reserve_pct.cols > 0
    }

    /// Die weiche Reserve eines Akkus (A-P09-46), `None` ohne.
    pub fn soft_reserve(&self, battery: usize) -> Option<&SoftReserve> {
        self.settings.soft_reserves.get(battery).and_then(Option::as_ref)
    }

    /// Ob ein Akku eine weiche Reserve hat.
    pub fn has_soft_reserve(&self) -> bool {
        self.settings.soft_reserves.iter().any(Option::is_some)
    }

    /// The reserve of a battery at every slot start and after the last slot [Wh]; 0 where none
    /// applies, empty if no battery of the problem has a reserve.
    pub fn reserve_wh(&self, battery: usize) -> Vec<f64> {
        if !self.has_reserve() {
            return Vec::new();
        }
        let capacity = self.problem.batteries[battery].capacity_wh;
        self.reserve_pct.row(battery).iter().map(|pct| pct / 100.0 * capacity).collect()
    }

    /// The penalty of a Wh below the reserve of a battery at one slot start [EUR].
    pub fn reserve_miss_per_wh(&self, battery: usize) -> f64 {
        let capacity = self.problem.batteries[battery].capacity_wh;
        if capacity <= 0.0 {
            return 0.0;
        }
        self.settings.reserve_miss_eur_per_pct_h * self.problem.slot_duration_h * 100.0 / capacity
    }

    /// The terminal value curve; empty for the fixed value.
    pub fn curve(&self) -> &ValueCurve {
        &self.curve
    }

    /// Return usable battery energy at the control horizon end, in AC Wh.
    pub fn terminal_energy_wh(&self, final_soc_wh: &[f64]) -> f64 {
        usable_energy_wh(&self.battery_columns, final_soc_wh)
    }

    /// Return the credit of the usable battery energy at the end of the horizon.
    pub fn terminal_credit(&self, final_soc_wh: &[f64]) -> f64 {
        let energy = self.terminal_energy_wh(final_soc_wh);
        if !self.curve.empty() {
            return interpolate(&self.curve.energy_wh, &self.curve.value_eur, energy, self.curve.clamp_at_zero);
        }
        energy * self.settings.terminal_value.fixed_price_per_wh
    }

    /// Return the credit of the battery energy for many final states `(states, storages)`.
    pub fn terminal_credit_many(&self, final_soc_wh: &Arr2<f64>) -> Vec<f64> {
        if self.battery_columns.rows == 0 {
            return vec![0.0; final_soc_wh.rows];
        }
        (0..final_soc_wh.rows).map(|state| self.terminal_credit(final_soc_wh.row(state))).collect()
    }

    /// Return per slot the break-even penalty of grid charging at level 1.0 [EUR].
    pub fn break_even_cost_per_level(&self, battery: usize) -> Vec<f64> {
        let problem = &self.problem;
        (0..problem.slots())
            .map(|slot| {
                let scale = if slot == 0 { problem.first_slot_fraction } else { 1.0 };
                break_even_unit_cost(
                    &self.battery_columns,
                    battery,
                    problem.import_price_per_wh[slot],
                    self.break_even_best[slot],
                    problem.slot_duration_h * scale,
                    self.settings.ac_break_even_factor,
                )
            })
            .collect()
    }

    /// Return `(target_pct, deadline_slot)` of the periodic full charge of a battery, else None.
    pub fn full_charge_target(&self, battery: usize) -> Option<(f64, usize)> {
        let row = self.battery_columns.row(battery);
        if row[B_FULL_TARGET].is_nan() {
            return None;
        }
        Some((row[B_FULL_TARGET], row[B_FULL_DEADLINE] as usize))
    }

    /// Return the consecutive slots a battery has to hold its full charge (0: einmal genügt).
    pub fn full_charge_window(&self, battery: usize) -> i64 {
        self.battery_columns[(battery, B_FULL_WINDOW)] as i64
    }

    /// Return `(target_pct, deadline_slot)` of an active vehicle target, else None.
    pub fn vehicle_target(&self, vehicle: usize) -> Option<(f64, Option<usize>)> {
        let row = self.vehicle_columns.row(vehicle);
        if row[V_ACTIVE] == 0.0 {
            return None;
        }
        let deadline = row[V_DEADLINE];
        Some((row[V_TARGET], if deadline < 0.0 { None } else { Some(deadline as usize) }))
    }

    /// Return the value of the energy stored in a vehicle, see `stored_energy_value`. Empty without
    /// (active) value steps. The energy counts at `vehicle_deadline`.
    pub fn vehicle_value(&self, vehicle: usize) -> &[f64] {
        &self.vehicle_segments[vehicle]
    }

    /// Return the slot at whose start a vehicle is judged, None for the end of the horizon.
    pub fn vehicle_deadline(&self, vehicle: usize) -> Option<usize> {
        let deadline = self.vehicle_columns[(vehicle, V_DEADLINE)];
        (deadline >= 0.0).then_some(deadline as usize)
    }

    /// Return the parts of the objective of a simulated plan. `earlier_soc_pct`
    /// `(batteries, start_slot)` [%]: a full charge reached there still counts.
    pub fn evaluate(&self, plan: &Plan, result: &SimulationResult, earlier_soc_pct: Option<&Arr2<f64>>) -> ObjectiveBreakdown {
        let problem = &self.problem;
        let settings = &self.settings;
        let mut parts = [0.0; N_PARTS];
        let batteries = problem.batteries.len();
        let mut data = Vec::with_capacity(result.soc_pct.data.len() + result.vehicle_soc_pct.data.len());
        data.extend_from_slice(&result.soc_pct.data);
        data.extend_from_slice(&result.vehicle_soc_pct.data);
        let soc_pct = Arr2 { rows: batteries + problem.vehicles.len(), cols: problem.slots() - result.start_slot, data };
        // Der Verlauf `(batteries, start_slot)` flach in Zeilenordnung, wie ihn Python durchreicht;
        // leer `(batteries, 0)` ohne Verlauf.
        let earlier: &[f64] = match earlier_soc_pct {
            Some(history) if self.has_full_charge && !history.data.is_empty() => &history.data[..batteries * history.cols],
            _ => &[],
        };
        objective_parts(
            result.start_slot,
            problem.slots(),
            problem.slot_duration_h,
            problem.first_slot_fraction,
            result.total_balance_eur,
            result.total_import_excess_wh,
            SocView::of_rows(&soc_pct),
            earlier,
            &result.final_soc_wh,
            &plan.battery_grid_charge,
            batteries,
            &self.battery_columns,
            &self.vehicle_columns,
            &problem.import_price_per_wh,
            &self.break_even_best,
            &self.curve.energy_wh,
            &self.curve.value_eur,
            self.curve.clamp_at_zero,
            settings.terminal_value.fixed_price_per_wh,
            settings.ac_break_even_factor,
            settings.vehicle_miss_eur_per_pct,
            settings.full_charge_miss_eur_per_pct,
            settings.import_limit_eur_per_kwh,
            &self.vehicle_values,
            &self.reserve_pct,
            settings.reserve_miss_eur_per_pct_h,
            &mut parts,
        );
        if self.has_soft_reserve() {
            let penalty = softreserve::penalty_eur(problem, &settings.soft_reserves, result, earlier_soc_pct);
            parts[P_RESERVE] += penalty;
            parts[P_TOTAL] += penalty;
        }
        let mut total = parts[P_TOTAL];
        let (mut comfort, mut protection, mut terminal) = (0.0, 0.0, 0.0);
        if let Some(thermal) = &result.thermal {
            (comfort, protection, terminal) = self.thermal_penalties(thermal);
            total += comfort + protection + terminal;
        }
        ObjectiveBreakdown {
            balance_eur: parts[P_BALANCE],
            terminal_value_eur: parts[P_TERMINAL],
            vehicle_target_penalty_eur: parts[P_VEHICLE],
            full_charge_penalty_eur: parts[P_FULL_CHARGE],
            ac_break_even_penalty_eur: parts[P_BREAK_EVEN],
            import_limit_penalty_eur: parts[P_IMPORT_LIMIT],
            total_eur: total,
            comfort_penalty_eur: comfort,
            protection_penalty_eur: protection,
            heat_terminal_eur: terminal,
            vehicle_value_eur: parts[P_VEHICLE_VALUE],
            reserve_penalty_eur: parts[P_RESERVE],
        }
    }

    /// Pläne einzeln bewerten (Pläne mit verschiedenen Wärmeplänen brauchen je ihre Last).
    fn evaluate_each(&self, plans: &[Plan]) -> Result<ObjectiveBatch, String> {
        let mut batch = ObjectiveBatch {
            balance_eur: Vec::new(),
            terminal_value_eur: Vec::new(),
            vehicle_target_penalty_eur: Vec::new(),
            full_charge_penalty_eur: Vec::new(),
            ac_break_even_penalty_eur: Vec::new(),
            import_limit_penalty_eur: Vec::new(),
            total_eur: Vec::new(),
            comfort_penalty_eur: Vec::new(),
            protection_penalty_eur: Vec::new(),
            heat_terminal_eur: Vec::new(),
            vehicle_value_eur: Vec::new(),
            reserve_penalty_eur: Vec::new(),
        };
        for plan in plans {
            let part = self.evaluate(plan, &crate::kernel::simulate::simulate(&self.problem, plan, 0, None, None)?, None);
            batch.balance_eur.push(part.balance_eur);
            batch.terminal_value_eur.push(part.terminal_value_eur);
            batch.vehicle_target_penalty_eur.push(part.vehicle_target_penalty_eur);
            batch.full_charge_penalty_eur.push(part.full_charge_penalty_eur);
            batch.ac_break_even_penalty_eur.push(part.ac_break_even_penalty_eur);
            batch.import_limit_penalty_eur.push(part.import_limit_penalty_eur);
            batch.total_eur.push(part.total_eur);
            batch.comfort_penalty_eur.push(part.comfort_penalty_eur);
            batch.protection_penalty_eur.push(part.protection_penalty_eur);
            batch.heat_terminal_eur.push(part.heat_terminal_eur);
            batch.vehicle_value_eur.push(part.vehicle_value_eur);
            batch.reserve_penalty_eur.push(part.reserve_penalty_eur);
        }
        Ok(batch)
    }

    /// Simulate many plans from slot 0 and return their objective.
    pub fn evaluate_batch(&self, plans: &[Plan]) -> Result<ObjectiveBatch, String> {
        let problem = &self.problem;
        let settings = &self.settings;
        for plan in plans {
            plan.validate(problem)?;
        }
        if self.has_soft_reserve() {
            return self.evaluate_each(plans);
        }
        let count = plans.len();
        let Some(load) = shared_thermal_load(problem, plans)? else {
            // Verschiedene Wärmepläne: jeder Plan braucht seine eigene Last.
            return self.evaluate_each(plans);
        };
        let mut parts = Arr2::filled(count, N_PARTS, 0.0);
        let data = problem.kernel_arrays();
        evaluate_plans(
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
            &self.battery_columns,
            &self.vehicle_columns,
            &self.break_even_best,
            &self.curve.energy_wh,
            &self.curve.value_eur,
            self.curve.clamp_at_zero,
            settings.terminal_value.fixed_price_per_wh,
            settings.ac_break_even_factor,
            settings.vehicle_miss_eur_per_pct,
            settings.full_charge_miss_eur_per_pct,
            settings.import_limit_eur_per_kwh,
            &self.vehicle_values,
            &self.reserve_pct,
            settings.reserve_miss_eur_per_pct_h,
            &mut parts,
        );
        let column = |part: usize| -> Vec<f64> { (0..count).map(|i| parts[(i, part)]).collect() };
        let mut total = column(P_TOTAL);
        let mut comfort = vec![0.0; count];
        let mut protection = vec![0.0; count];
        let mut terminal = vec![0.0; count];
        if !problem.thermal.is_empty() && count > 0 {
            // Die Pläne teilen ihre Wärmepläne, also sind ihre thermischen Teile gleich.
            let shared = self.thermal_penalties(&simulate_thermal(problem, &plans[0], 0, None)?);
            comfort.fill(shared.0);
            protection.fill(shared.1);
            terminal.fill(shared.2);
            // `sum(shared)` beginnt bei 0: ((0 + c) + p) + t.
            let add = (0.0 + shared.0 + shared.1) + shared.2;
            for value in &mut total {
                *value += add;
            }
        }
        Ok(ObjectiveBatch {
            balance_eur: column(P_BALANCE),
            terminal_value_eur: column(P_TERMINAL),
            vehicle_target_penalty_eur: column(P_VEHICLE),
            full_charge_penalty_eur: column(P_FULL_CHARGE),
            ac_break_even_penalty_eur: column(P_BREAK_EVEN),
            import_limit_penalty_eur: column(P_IMPORT_LIMIT),
            total_eur: total,
            comfort_penalty_eur: comfort,
            protection_penalty_eur: protection,
            heat_terminal_eur: terminal,
            vehicle_value_eur: column(P_VEHICLE_VALUE),
            reserve_penalty_eur: column(P_RESERVE),
        })
    }
}

/// `base + estimate` wie in NumPy: gleiche Länge oder ein Einzelwert, sonst Fehler.
fn add_estimate(mut base: Vec<f64>, estimate: Option<&Vec<f64>>, name: &str) -> Result<Vec<f64>, String> {
    match estimate {
        None => base.iter_mut().for_each(|value| *value += 0.0),
        Some(one) if one.len() == 1 => base.iter_mut().for_each(|value| *value += one[0]),
        Some(values) if values.len() == base.len() => {
            base.iter_mut().zip(values).for_each(|(value, add)| *value += add);
        }
        Some(values) => {
            return Err(format!("{name} has {} values, expected {}.", values.len(), base.len()));
        }
    }
    Ok(base)
}

/// Bound sales at each shared level using the power of each physical inverter pair
/// (`Objective._export_capacity_by_rate_wh`). Wie das dict im Original: eine Stufe kommt nur
/// einmal vor (an der Stelle ihres ersten Auftretens), die Reihenfolge bleibt.
fn export_capacity_by_rate_wh(problem: &PlanningProblem, rates: &[f64]) -> Vec<(f64, f64)> {
    if !problem.direct_marketing || rates.is_empty() {
        return Vec::new();
    }
    let slot_h = problem.slot_duration_h;
    let arrays = problem.kernel_arrays();
    let mut bounds: Vec<(f64, f64)> = Vec::new();
    for &rate in rates {
        // sum() von Python über Gleitkommazahlen (Neumaier), min() wie in Python.
        let capacity = py_sum(problem.inverters.iter().enumerate().filter_map(|(index, inverter)| {
            let battery = inverter.battery_index?;
            Some(py_min(
                inverter.max_power_w * slot_h,
                core::rated_export_energy_ac_wh(
                    &arrays.storage_fields,
                    &arrays.storage_tables,
                    &arrays.inverter_fields,
                    &arrays.curve_x,
                    &arrays.curve_y,
                    index,
                    battery,
                    rate,
                    slot_h,
                    1.0,
                ),
            ))
        }));
        match bounds.iter_mut().find(|(key, _)| *key == rate) {
            Some(entry) => entry.1 = capacity,
            None => bounds.push((rate, capacity)),
        }
    }
    bounds
}

/// Build the concave curve, refined by the tail lookahead (`Objective._build_curve`).
fn build_curve(
    problem: &PlanningProblem,
    settings: &ObjectiveSettings,
    battery: &StorageParams,
    inverter: &InverterParams,
    reference: f64,
) -> Result<ValueCurve, String> {
    let terminal = &settings.terminal_value;
    let tail_slots = problem.tail_pv_wh.len();
    let pv_full = [problem.pv_wh.as_slice(), &problem.tail_pv_wh].concat();
    // EOS #1761 (`objective.py`): Der Wert gespeicherter Energie folgt der Prognose; eine Reserve als Aufschlag auf die Last
    // ist kein Verbrauch, der nach dem Horizont zu erwarten ist.
    let forecast_load: Vec<f64> = if problem.load_margin_wh.is_empty() {
        problem.load_wh.clone()
    } else {
        problem.load_wh.iter().zip(&problem.load_margin_wh).map(|(load, margin)| load - margin).collect()
    };
    let load_full = [forecast_load.as_slice(), &problem.tail_load_wh].concat();
    let price_full = [problem.import_price_per_wh.as_slice(), &problem.tail_import_price_per_wh].concat();
    let tariff_full = [problem.feed_in_tariff_per_wh.as_slice(), &problem.tail_feed_in_tariff_per_wh].concat();
    let end_slot = problem.slots() + tail_slots;
    let highest_wh = highest_soc_wh(battery, &problem.batteries);
    let span = highest_wh - battery.min_soc_pct / 100.0 * battery.capacity_wh;
    let max_energy_wh = (if span < 0.0 { 0.0 } else { span }) * battery.discharging_efficiency * reference;
    let window = |values: &[f64]| trailing_window(Some(values), end_slot, terminal.window_slots);
    let window_load = add_estimate(window(&load_full), terminal.appliance_estimate_window_wh.as_ref(), "appliance_estimate_window_wh")?;
    let export_bounds = export_capacity_by_rate_wh(problem, &terminal.tail_export_rates);
    // max(…, default=0.0) wie in Python: ein späterer Wert ersetzt nur, wenn er größer ist.
    let mut export_capacity_wh = 0.0;
    for (index, (_, capacity)) in export_bounds.iter().enumerate() {
        if index == 0 || *capacity > export_capacity_wh {
            export_capacity_wh = *capacity;
        }
    }
    if let Some(limit) = problem.grid.export_limit_w {
        export_capacity_wh = py_min(export_capacity_wh, limit * problem.slot_duration_h);
    }
    let continuation = build_continuation_curve(
        &window(&price_full),
        &window_load,
        &window(&pv_full),
        &window(&tariff_full),
        max_energy_wh,
        battery.lcos_per_kwh,
        reference,
        export_capacity_wh > 0.0,
        Some(export_capacity_wh),
    );
    if !terminal.lookahead {
        return Ok(continuation);
    }
    let tail_load = add_estimate(problem.tail_load_wh.clone(), terminal.appliance_estimate_tail_wh.as_ref(), "appliance_estimate_tail_wh")?;
    build_tail_value_curve(
        battery,
        inverter,
        problem.slot_duration_h,
        &problem.tail_import_price_per_wh,
        &tail_load,
        &problem.tail_pv_wh,
        &problem.tail_feed_in_tariff_per_wh,
        &continuation,
        &terminal.tail_charge_rates,
        &export_bounds.iter().filter(|(_, capacity)| *capacity > 0.0).map(|(rate, _)| *rate).collect::<Vec<_>>(),
        problem.direct_marketing,
        101,
        problem.grid.export_limit_w,
        Some(&export_bounds),
        terminal.tail_pv_charge_switchable,
        TailLimits {
            discharge_limit: terminal.tail_discharge_limit,
            grid_import_limit_w: problem.grid.import_limit_w,
            import_excess_eur_per_wh: settings.import_limit_eur_per_kwh / 1000.0,
            highest_wh: Some(highest_wh),
        },
    )
}

#[cfg(test)]
#[path = "ziel_tests.rs"]
mod tests;
