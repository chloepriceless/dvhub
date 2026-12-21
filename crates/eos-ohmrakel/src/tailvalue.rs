//! Terminal value with a lookahead: the finite tail solved backwards once.
//! Port von `optimization/tailvalue.py`.
use std::sync::Arc;

use crate::arr::{Arr2, Arr3};
use crate::devices::inverter::{self as inv, InverterParams, pack_inverters, reference_dc_to_ac_efficiency};
use crate::devices::storage::{StorageParams, pack_storages};
use crate::kernel::core;
use crate::kernel::selfconsumption::load_table;
use crate::terminalvalue::{ValueCurve, highest_soc_wh, interpolate};

/// A tail action: (PV charging allowed, discharge ceiling, grid charge level, export level).
pub type TailAction = (i64, f64, f64, f64);

/// Grenzen des Lookahead wie im Steuerhorizont (EOS d461b80d `build_tail_value_curve`).
#[derive(Clone, Copy, Debug)]
pub struct TailLimits {
    /// Highest ceiling of the local discharge, as factor of the rated power (0 for none).
    pub discharge_limit: f64,
    /// Grid import power limit [W]; None means unlimited. A battery that shaves peaks keeps to it.
    pub grid_import_limit_w: Option<f64>,
    /// Price of import above that limit [EUR/Wh].
    pub import_excess_eur_per_wh: f64,
    /// Most energy the battery can hold at the start of the tail [Wh]; None for the operating ceiling or the higher
    /// initial state of the battery.
    pub highest_wh: Option<f64>,
}

impl Default for TailLimits {
    fn default() -> Self {
        Self { discharge_limit: 1.0, grid_import_limit_w: None, import_excess_eur_per_wh: 0.0, highest_wh: None }
    }
}

/// Load table, storage and inverter arrays in the order the kernel takes them:
/// `(axis, levels, values, s_fields, s_tables, s_rates, i_fields, curve_x, curve_y)`.
pub type KernelArgs = (Vec<f64>, Vec<f64>, Arr2<f64>, Arr2<f64>, Arr3<f64>, Arr2<f64>, Arr2<f64>, Arr3<f64>, Arr3<f64>);

/// What the backward recursion leaves behind so the tail path can be walked forwards.
#[derive(Clone, Debug)]
pub struct TailTrace {
    /// Prices [EUR/Wh], load [Wh], PV [Wh] and feed-in tariff [EUR/Wh] of the tail.
    pub arrays: (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>),
    pub states: Vec<f64>,
    pub value_table: Arr2<f64>,
    pub actions: Arr2<f64>,
    pub constants: Vec<f64>,
    pub kernel_args: KernelArgs,
    pub capacity_wh: f64,
    pub min_soc_wh: f64,
    pub conversion: f64,
    pub slot_duration_h: f64,
    /// Price of import above the limit [EUR/Wh].
    pub import_excess_eur_per_wh: f64,
}

/// Forecast summary of the tail (`solutionmodel.TailDiagnostics`).
#[derive(Clone, Debug, Default)]
pub struct TailDiagnostics {
    pub slots: usize,
    pub slot_hours: f64,
    pub soc_grid_points: usize,
    pub min_import_price_euro_per_kwh: f64,
    pub max_import_price_euro_per_kwh: f64,
    pub min_feed_in_tariff_euro_per_kwh: f64,
    pub max_feed_in_tariff_euro_per_kwh: f64,
    pub negative_import_price_slots: usize,
    pub positive_battery_export_slots: usize,
}

/// One slot of the optimal battery path inside the tail, a diagnostic and never a control
/// (`solutionmodel.TailPlanSlot`).
#[derive(Clone, Debug, PartialEq)]
pub struct TailPlanSlot {
    pub slot: usize,
    pub hour_from_start: f64,
    pub action: String,
    pub alternative_action: String,
    pub decision_margin_euro: f64,
    pub soc_start_percentage: f64,
    pub soc_end_percentage: f64,
    pub pv_wh: f64,
    pub load_wh: f64,
    pub grid_import_wh: f64,
    pub grid_export_wh: f64,
    pub battery_charge_wh: f64,
    pub battery_discharge_wh: f64,
    pub import_price_euro_per_kwh: f64,
    pub feed_in_tariff_euro_per_kwh: f64,
    pub slot_value_euro: f64,
    pub remaining_value_euro: f64,
    pub ac_charge_factor: f64,
    pub dc_charge_allowed: i64,
    pub discharge_allowed: i64,
    pub battery_grid_export_factor: f64,
}

/// Return the actions the lookahead chooses from in every slot.
///
/// Local discharge takes the highest ceiling the battery may have (`discharge_limit`, 0 for none).
///
/// Local discharge and grid charging allow PV charging. A switchable battery may idle
/// with PV charging disabled. Direct battery sales always disable PV charging.
pub fn tail_actions(
    charge_rates: &[f64],
    export_rates: &[f64],
    direct_marketing: bool,
    pv_charge_switchable: bool,
    discharge_limit: f64,
) -> Vec<TailAction> {
    let mut actions: Vec<TailAction> = vec![(1, 0.0, 0.0, 0.0)];
    if discharge_limit > 0.0 {
        actions.push((1, discharge_limit, 0.0, 0.0));
    }
    actions.extend(charge_rates.iter().filter(|r| **r > 0.0).map(|r| (1, 0.0, *r, 0.0)));
    if pv_charge_switchable {
        actions.push((0, 0.0, 0.0, 0.0));
    }
    if direct_marketing {
        actions.extend(export_rates.iter().filter(|r| **r > 0.0).map(|r| (0, 1.0, 0.0, *r)));
    }
    actions
}

/// Buffers of the one-slot problem the lookahead simulates.
struct Scratch {
    soc: [f64; 1],
    pv1: [f64; 1],
    load1: [f64; 1],
    price1: [f64; 1],
    tariff1: [f64; 1],
    grid_charge: Arr2<f64>,
    discharge_limit: Arr2<f64>,
    pv_charge: Arr2<f64>,
    export: Arr2<f64>,
    vehicle_charge: Arr2<f64>,
    starts: Arr2<i64>,
    s_available: Arr2<f64>,
    /// Entladeuntergrenze: nach dem Steuerhorizont keine (`np.zeros((1, 1))` im Original).
    s_floor: Arr2<f64>,
    run_energy: Arr2<f64>,
    run_slots: Vec<i64>,
    pinned: Arr2<f64>,
    series: Arr2<f64>,
    device: Arr3<f64>,
    totals: [f64; core::N_TOTALS],
}

fn _scratch() -> Scratch {
    Scratch {
        soc: [0.0],
        pv1: [0.0],
        load1: [0.0],
        price1: [0.0],
        tariff1: [0.0],
        grid_charge: Arr2::filled(1, 1, 0.0),
        discharge_limit: Arr2::filled(1, 1, 0.0),
        pv_charge: Arr2::filled(1, 1, 0.0),
        export: Arr2::filled(1, 1, 0.0),
        vehicle_charge: Arr2::filled(0, 1, 0.0),
        starts: Arr2::filled(0, 1, 0),
        s_available: Arr2::filled(1, 1, 1.0),
        s_floor: Arr2::filled(1, 1, 0.0),
        run_energy: Arr2::filled(0, 1, 0.0),
        run_slots: Vec::new(),
        pinned: Arr2::filled(0, 1, 0.0),
        series: Arr2::filled(core::N_SERIES, 1, 0.0),
        device: Arr3::filled(1, core::N_DEVICE, 1, 0.0),
        totals: [0.0; core::N_TOTALS],
    }
}

/// Apply one tail action in one slot from one stored-energy state; return the next state.
#[inline]
fn _step(
    buffers: &mut Scratch,
    state: f64,
    slot: usize,
    prices: &[f64],
    loads: &[f64],
    pvs: &[f64],
    tariffs: &[f64],
    action: &[f64],
    constants: &[f64],
    load_axis: &[f64],
    load_levels: &[f64],
    load_values: &Arr2<f64>,
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    s_rates: &Arr2<f64>,
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
) -> f64 {
    let max_ac = i_fields[(0, inv::F_MAX_AC_CHARGE_W)];
    let ac_enabled = i_fields[(0, inv::F_AC_TO_DC_EFFICIENCY)] > 0.0 && (max_ac.is_nan() || max_ac > 0.0);
    let ac_rate = action[2];
    let export_rate = action[3];
    buffers.soc[0] = state;
    buffers.pv1[0] = pvs[slot];
    buffers.load1[0] = loads[slot];
    buffers.price1[0] = prices[slot];
    buffers.tariff1[0] = tariffs[slot];
    buffers.grid_charge.data[0] = ac_rate;
    // PV charging is allowed where the battery may charge at all.
    buffers.pv_charge.data[0] = if ac_rate > 0.0 && ac_enabled { 1.0 } else { action[0] };
    buffers.discharge_limit.data[0] = action[1];
    buffers.export.data[0] = export_rate;
    let rated_export_limit_wh = if action.len() > 4 { action[4] } else { f64::INFINITY };
    core::run_plan(
        0,
        &mut buffers.soc,
        constants,
        &buffers.pv1,
        &buffers.load1,
        &buffers.price1,
        &buffers.tariff1,
        load_axis,
        load_levels,
        load_values,
        s_fields,
        s_tables,
        s_rates,
        &buffers.s_available,
        &buffers.s_floor,
        1,
        i_fields,
        curve_x,
        curve_y,
        &buffers.run_energy,
        &buffers.run_slots,
        &buffers.pinned,
        &buffers.grid_charge,
        &buffers.discharge_limit,
        &buffers.pv_charge,
        &buffers.export,
        &buffers.vehicle_charge,
        &buffers.starts,
        &mut buffers.series,
        &mut buffers.device,
        &mut buffers.totals,
        None,
        rated_export_limit_wh,
    );
    buffers.soc[0]
}

/// Solve the tail backwards; write values, operating and continuation part per state.
pub fn solve_tail(
    prices: &[f64],
    loads: &[f64],
    pvs: &[f64],
    tariffs: &[f64],
    states: &[f64],
    continuation_values: &[f64],
    actions: &Arr2<f64>,
    constants: &[f64],
    load_axis: &[f64],
    load_levels: &[f64],
    load_values: &Arr2<f64>,
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    s_rates: &Arr2<f64>,
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    values_out: &mut [f64],
    operating_out: &mut [f64],
    continuation_out: &mut [f64],
    value_table: &mut Arr2<f64>,
    import_excess_eur_per_wh: f64,
) {
    let slots = prices.len();
    let count = states.len();
    let mut operating = vec![0.0; count];
    let mut continuation = continuation_values.to_vec();
    let mut best = vec![0.0; count];
    let mut best_operating = vec![0.0; count];
    let mut best_continuation = vec![0.0; count];
    let mut buffers = _scratch();
    let mut next_states = vec![0.0; count];
    let mut rewards = vec![0.0; count];
    value_table.row_mut(slots).copy_from_slice(continuation_values);
    for slot in (0..slots).rev() {
        best.fill(f64::NEG_INFINITY);
        best_operating.fill(0.0);
        best_continuation.fill(0.0);
        for action in 0..actions.rows {
            // Verkauf nur bei positivem Tarif.
            if actions[(action, 3)] > 0.0 && tariffs[slot] <= 0.0 {
                continue;
            }
            for i in 0..count {
                next_states[i] = _step(
                    &mut buffers,
                    states[i],
                    slot,
                    prices,
                    loads,
                    pvs,
                    tariffs,
                    actions.row(action),
                    constants,
                    load_axis,
                    load_levels,
                    load_values,
                    s_fields,
                    s_tables,
                    s_rates,
                    i_fields,
                    curve_x,
                    curve_y,
                );
                // Import above the limit is priced as in the control horizon (EOS d461b80d).
                rewards[i] = buffers.totals[core::TO_REVENUE]
                    - buffers.totals[core::TO_COST]
                    - buffers.totals[core::TO_IMPORT_EXCESS] * import_excess_eur_per_wh;
            }
            for i in 0..count {
                let candidate_operating = rewards[i] + interpolate(states, &operating, next_states[i], false);
                let candidate_continuation = interpolate(states, &continuation, next_states[i], false);
                let candidate = candidate_operating + candidate_continuation;
                if candidate > best[i] {
                    best[i] = candidate;
                    best_operating[i] = candidate_operating;
                    best_continuation[i] = candidate_continuation;
                }
            }
        }
        operating.copy_from_slice(&best_operating);
        continuation.copy_from_slice(&best_continuation);
        values_out.copy_from_slice(&best);
        value_table.row_mut(slot).copy_from_slice(&best);
    }
    operating_out.copy_from_slice(&operating);
    continuation_out.copy_from_slice(&continuation);
}

// Columns of the trace `replay_tail` writes per slot.
pub const RP_ACTION: usize = 0;
pub const RP_SOC_START_WH: usize = 1;
pub const RP_SOC_END_WH: usize = 2;
pub const RP_REWARD: usize = 3;
pub const RP_REMAINING: usize = 4;
pub const RP_IMPORT: usize = 5;
pub const RP_EXPORT: usize = 6;
pub const RP_CHARGE: usize = 7;
pub const RP_DISCHARGE: usize = 8;
pub const RP_COLUMNS: usize = 9;

/// Walk the tail forwards from one state, choosing the action the recursion chose.
pub fn replay_tail(
    prices: &[f64],
    loads: &[f64],
    pvs: &[f64],
    tariffs: &[f64],
    states: &[f64],
    value_table: &Arr2<f64>,
    actions: &Arr2<f64>,
    constants: &[f64],
    load_axis: &[f64],
    load_levels: &[f64],
    load_values: &Arr2<f64>,
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    s_rates: &Arr2<f64>,
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    start_state_wh: f64,
    trace: &mut Arr2<f64>,
    candidates: &mut Arr2<f64>,
    import_excess_eur_per_wh: f64,
) {
    let mut buffers = _scratch();
    let mut state = start_state_wh;
    for slot in 0..prices.len() {
        let mut best = f64::NEG_INFINITY;
        for action in 0..actions.rows {
            if actions[(action, 3)] > 0.0 && tariffs[slot] <= 0.0 {
                candidates[(slot, action)] = f64::NEG_INFINITY;
                continue;
            }
            let next_state = _step(
                &mut buffers,
                state,
                slot,
                prices,
                loads,
                pvs,
                tariffs,
                actions.row(action),
                constants,
                load_axis,
                load_levels,
                load_values,
                s_fields,
                s_tables,
                s_rates,
                i_fields,
                curve_x,
                curve_y,
            );
            let reward = buffers.totals[core::TO_REVENUE]
                - buffers.totals[core::TO_COST]
                - buffers.totals[core::TO_IMPORT_EXCESS] * import_excess_eur_per_wh;
            let remaining = interpolate(states, value_table.row(slot + 1), next_state, false);
            let candidate = reward + remaining;
            candidates[(slot, action)] = candidate;
            if candidate > best {
                best = candidate;
                let row = trace.row_mut(slot);
                row[RP_ACTION] = action as f64;
                row[RP_SOC_START_WH] = state;
                row[RP_SOC_END_WH] = next_state;
                row[RP_REWARD] = reward;
                row[RP_REMAINING] = remaining;
                row[RP_IMPORT] = buffers.series[(core::SR_IMPORT, 0)];
                row[RP_EXPORT] = buffers.series[(core::SR_FEED_IN, 0)];
                row[RP_CHARGE] = buffers.device[(0, core::DV_CHARGE_STORED, 0)];
                row[RP_DISCHARGE] = buffers.device[(0, core::DV_DISCHARGE_RAW, 0)];
            }
        }
        state = trace[(slot, RP_SOC_END_WH)];
    }
}

/// Wie `np.linspace(start, stop, num)` (Endpunkt eingeschlossen).
fn linspace(start: f64, stop: f64, num: usize) -> Vec<f64> {
    if num == 0 {
        return Vec::new();
    }
    let div = (num - 1) as f64;
    let delta = stop - start;
    let step = delta / div;
    let mut y: Vec<f64> = (0..num)
        .map(|i| {
            let i = i as f64;
            // NumPy teilt erst, wenn die Schrittweite 0 ist (auch bei Unterlauf).
            let offset = if div > 0.0 { if step == 0.0 { i / div * delta } else { i * step } } else { i * delta };
            offset + start
        })
        .collect();
    if num > 1 {
        y[num - 1] = stop;
    }
    y
}

/// Solve the finite tail once, backwards in time. `grid_points` ist im Original 101.
///
/// `grid_export_limit_w`: Einspeisegrenze [W], None = unbegrenzt. `export_capacity_by_rate_wh`:
/// gemeinsame AC-Energie zum Verkauf je Exportstufe [Wh/Slot] (wie das dict im Original, Reihenfolge
/// des Einfügens). `pv_charge_switchable`: ob alle zusammengefassten Akkus PV-Laden abschalten dürfen.
pub fn build_tail_value_curve(
    battery: &StorageParams,
    inverter: &InverterParams,
    slot_duration_h: f64,
    prices_per_wh: &[f64],
    load_wh: &[f64],
    pv_wh: &[f64],
    feed_in_per_wh: &[f64],
    continuation: &ValueCurve,
    charge_rates: &[f64],
    export_rates: &[f64],
    direct_marketing: bool,
    grid_points: usize,
    grid_export_limit_w: Option<f64>,
    export_capacity_by_rate_wh: Option<&[(f64, f64)]>,
    pv_charge_switchable: bool,
    limits: TailLimits,
) -> Result<ValueCurve, String> {
    let slots = prices_per_wh.len();
    let series = [prices_per_wh, load_wh, pv_wh, feed_in_per_wh];
    if series.iter().any(|a| a.len() != slots || a.iter().any(|v| !v.is_finite())) {
        return Err("Tail forecasts must have equal lengths and contain only finite values".to_string());
    }
    let (fields, tables, rates, _) = pack_storages(std::slice::from_ref(battery), slot_duration_h, 1);
    let (i_fields, curve_x, curve_y) = pack_inverters(std::slice::from_ref(inverter));
    let (axis, levels, values) = load_table();
    let capacity = battery.capacity_wh;
    let min_soc_wh = battery.min_soc_pct / 100.0 * capacity;
    let highest_wh = limits.highest_wh.unwrap_or_else(|| highest_soc_wh(battery, std::slice::from_ref(battery)));
    let states = linspace(min_soc_wh, highest_wh, grid_points);
    let reference = reference_dc_to_ac_efficiency(inverter, slot_duration_h);
    let usable: Vec<f64> = states.iter().map(|state| (state - min_soc_wh) * battery.discharging_efficiency * reference).collect();
    let continuation_values: Vec<f64> = usable.iter().map(|e| continuation.value(*e)).collect();
    let export_rates: &[f64] = match grid_export_limit_w {
        Some(limit) if limit <= 0.0 => &[],
        _ => export_rates,
    };
    let table = tail_actions(charge_rates, export_rates, direct_marketing, pv_charge_switchable, limits.discharge_limit);
    // Mit Exportgrenzen je Stufe eine fünfte Spalte (dict.get(Stufe, 0.0) im Original).
    let columns = if export_capacity_by_rate_wh.is_some() { 5 } else { 4 };
    let mut actions = Arr2::filled(table.len(), columns, 0.0);
    for (index, action) in table.iter().enumerate() {
        let row = actions.row_mut(index);
        row[..4].copy_from_slice(&[action.0 as f64, action.1, action.2, action.3]);
        if let Some(bounds) = export_capacity_by_rate_wh {
            row[4] = bounds.iter().find(|(rate, _)| *rate == action.3).map_or(0.0, |(_, capacity)| *capacity);
        }
    }
    let constants = vec![
        slot_duration_h,
        1.0,
        if direct_marketing { 1.0 } else { 0.0 },
        limits.grid_import_limit_w.unwrap_or(f64::NAN),
        grid_export_limit_w.unwrap_or(f64::NAN),
    ];
    let mut result_values = vec![0.0; grid_points];
    let mut result_operating = vec![0.0; grid_points];
    let mut result_continuation = vec![0.0; grid_points];
    let mut value_table = Arr2::filled(slots + 1, grid_points, 0.0);
    let mut trace = None;
    if slots == 0 {
        result_values.copy_from_slice(&continuation_values);
        result_continuation.copy_from_slice(&continuation_values);
    } else {
        solve_tail(
            prices_per_wh,
            load_wh,
            pv_wh,
            feed_in_per_wh,
            &states,
            &continuation_values,
            &actions,
            &constants,
            &axis,
            &levels,
            &values,
            &fields,
            &tables,
            &rates,
            &i_fields,
            &curve_x,
            &curve_y,
            &mut result_values,
            &mut result_operating,
            &mut result_continuation,
            &mut value_table,
            limits.import_excess_eur_per_wh,
        );
        trace = Some(Arc::new(TailTrace {
            arrays: (prices_per_wh.to_vec(), load_wh.to_vec(), pv_wh.to_vec(), feed_in_per_wh.to_vec()),
            states,
            value_table,
            actions,
            constants,
            kernel_args: (axis.to_vec(), levels.to_vec(), values.clone(), fields, tables, rates, i_fields, curve_x, curve_y),
            capacity_wh: capacity,
            min_soc_wh,
            conversion: battery.discharging_efficiency * reference,
            slot_duration_h,
            import_excess_eur_per_wh: limits.import_excess_eur_per_wh,
        }));
    }
    Ok(ValueCurve {
        energy_wh: usable,
        value_eur: result_values,
        operating_eur: result_operating,
        continuation_eur: result_continuation,
        clamp_at_zero: false,
        residual_energy_wh: 0.0,
        trace,
    })
}

/// Return the name of a tail action as the former optimizer reported it.
pub fn action_name(action: &TailAction) -> &'static str {
    let (dc, discharge, ac_rate, export_rate) = *action;
    if export_rate > 0.0 {
        "BATTERY_EXPORT"
    } else if ac_rate > 0.0 {
        "GRID_CHARGE"
    } else if dc != 0 && discharge != 0.0 {
        "SELF_CONSUMPTION"
    } else if dc != 0 {
        "PV_CHARGE_ONLY"
    } else if discharge != 0.0 {
        "DISCHARGE_ONLY"
    } else {
        "HOLD"
    }
}

/// Derive the optimal battery path of the tail from the value curve, forwards (never a control).
pub fn tail_plan(curve: &ValueCurve, energy_wh: f64, control_horizon_hours: f64) -> Vec<TailPlanSlot> {
    let Some(trace) = curve.trace.as_deref() else {
        return Vec::new();
    };
    let (prices, loads, pvs, tariffs) = &trace.arrays;
    let slots = prices.len();
    if slots == 0 {
        return Vec::new();
    }
    let mut start = trace.min_soc_wh + if trace.conversion > 0.0 { energy_wh / trace.conversion } else { 0.0 };
    // np.clip: erst untere, dann obere Grenze.
    let (lowest, highest) = (trace.states[0], trace.states[trace.states.len() - 1]);
    if start < lowest {
        start = lowest;
    }
    if start > highest {
        start = highest;
    }
    let mut steps = Arr2::filled(slots, RP_COLUMNS, 0.0);
    let mut candidates = Arr2::filled(slots, trace.actions.rows, 0.0);
    let (axis, levels, values, s_fields, s_tables, s_rates, i_fields, curve_x, curve_y) = &trace.kernel_args;
    replay_tail(
        prices,
        loads,
        pvs,
        tariffs,
        &trace.states,
        &trace.value_table,
        &trace.actions,
        &trace.constants,
        axis,
        levels,
        values,
        s_fields,
        s_tables,
        s_rates,
        i_fields,
        curve_x,
        curve_y,
        start,
        &mut steps,
        &mut candidates,
        trace.import_excess_eur_per_wh,
    );
    let table: Vec<TailAction> = (0..trace.actions.rows)
        .map(|index| {
            let a = trace.actions.row(index);
            (a[0] as i64, a[1], a[2], a[3])
        })
        .collect();
    let names: Vec<&str> = table.iter().map(action_name).collect();
    (0..slots)
        .map(|slot| {
            let row = steps.row(slot);
            let chosen = row[RP_ACTION] as usize;
            let (dc, discharge, ac_rate, export_rate) = table[chosen];
            let best = candidates[(slot, chosen)];
            // Wie max() über (Wert, Nummer): bei gleichem Wert gewinnt die höhere Nummer.
            // Übersprungene Aktionen (Wert -inf) zählen nicht.
            let mut alternative: Option<(f64, usize)> = None;
            for index in (0..table.len()).filter(|i| names[*i] != names[chosen]) {
                let value = candidates[(slot, index)];
                if !value.is_finite() {
                    continue;
                }
                if alternative.is_none_or(|(other, _)| value >= other) {
                    alternative = Some((value, index));
                }
            }
            let margin = alternative.map_or(0.0, |(value, _)| best - value);
            TailPlanSlot {
                slot,
                hour_from_start: control_horizon_hours + slot as f64 * trace.slot_duration_h,
                action: names[chosen].to_string(),
                alternative_action: alternative.map_or("", |(_, i)| names[i]).to_string(),
                decision_margin_euro: if margin < 0.0 { 0.0 } else { margin },
                soc_start_percentage: row[RP_SOC_START_WH] / trace.capacity_wh * 100.0,
                soc_end_percentage: row[RP_SOC_END_WH] / trace.capacity_wh * 100.0,
                pv_wh: pvs[slot],
                load_wh: loads[slot],
                grid_import_wh: row[RP_IMPORT],
                grid_export_wh: row[RP_EXPORT],
                battery_charge_wh: row[RP_CHARGE],
                battery_discharge_wh: row[RP_DISCHARGE],
                import_price_euro_per_kwh: prices[slot] * 1000.0,
                feed_in_tariff_euro_per_kwh: tariffs[slot] * 1000.0,
                slot_value_euro: row[RP_REWARD],
                remaining_value_euro: row[RP_REMAINING],
                ac_charge_factor: ac_rate,
                dc_charge_allowed: dc,
                discharge_allowed: i64::from(discharge > 0.0),
                battery_grid_export_factor: export_rate,
            }
        })
        .collect()
}

/// Summarize the forecasts and count positive tariffs when battery sale is allowed.
pub fn tail_diagnostics(curve: &ValueCurve) -> Option<TailDiagnostics> {
    let trace = curve.trace.as_deref()?;
    let (prices, _, _, tariffs) = &trace.arrays;
    if prices.is_empty() {
        return None;
    }
    // Die Reihen sind endlich (build_tail_value_curve prüft das), also ohne NaN.
    let lowest = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min) * 1000.0;
    let highest = |values: &[f64]| values.iter().copied().fold(f64::NEG_INFINITY, f64::max) * 1000.0;
    Some(TailDiagnostics {
        slots: prices.len(),
        slot_hours: trace.slot_duration_h,
        soc_grid_points: trace.states.len(),
        min_import_price_euro_per_kwh: lowest(prices),
        max_import_price_euro_per_kwh: highest(prices),
        min_feed_in_tariff_euro_per_kwh: lowest(tariffs),
        max_feed_in_tariff_euro_per_kwh: highest(tariffs),
        negative_import_price_slots: prices.iter().filter(|price| **price < 0.0).count(),
        positive_battery_export_slots: if (0..trace.actions.rows).any(|row| trace.actions[(row, 3)] > 0.0) {
            tariffs.iter().filter(|tariff| **tariff > 0.0).count()
        } else {
            0
        },
    })
}
