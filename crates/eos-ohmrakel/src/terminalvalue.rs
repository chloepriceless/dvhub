//! Terminal value of the energy left in the house batteries at the end of the horizon.
//! Port von `optimization/terminalvalue.py`.
use std::sync::Arc;

use crate::devices::inverter::InverterParams;
use crate::devices::storage::StorageParams;
use crate::tailvalue::TailTrace;

/// Value of usable AC battery energy at the end of the horizon, piecewise linear.
#[derive(Clone, Debug)]
pub struct ValueCurve {
    pub energy_wh: Vec<f64>,
    pub value_eur: Vec<f64>,
    pub operating_eur: Vec<f64>,
    pub continuation_eur: Vec<f64>,
    pub clamp_at_zero: bool,
    pub residual_energy_wh: f64,
    pub trace: Option<Arc<TailTrace>>,
}

impl Default for ValueCurve {
    fn default() -> Self {
        Self {
            energy_wh: Vec::new(),
            value_eur: Vec::new(),
            operating_eur: Vec::new(),
            continuation_eur: Vec::new(),
            clamp_at_zero: true,
            residual_energy_wh: 0.0,
            trace: None,
        }
    }
}

impl ValueCurve {
    /// Whether the curve has no breakpoints.
    pub fn empty(&self) -> bool {
        self.energy_wh.is_empty()
    }

    /// Return the credit for `energy_wh` of usable AC energy [EUR].
    pub fn value(&self, energy_wh: f64) -> f64 {
        if self.empty() {
            return 0.0;
        }
        interpolate(&self.energy_wh, &self.value_eur, energy_wh, self.clamp_at_zero)
    }
}

/// Interpolate linearly like `numpy.interp`; `clamp_at_zero` gives 0 for `x <= 0`.
#[inline]
pub fn interpolate(xp: &[f64], fp: &[f64], x: f64, clamp_at_zero: bool) -> f64 {
    let count = xp.len();
    if count == 0 || (clamp_at_zero && x <= 0.0) {
        return 0.0;
    }
    if x <= xp[0] {
        return fp[0];
    }
    if x >= xp[count - 1] {
        return fp[count - 1];
    }
    let mut low = 0;
    let mut high = count - 1;
    while high - low > 1 {
        let middle = (low + high) / 2;
        if xp[middle] <= x {
            low = middle;
        } else {
            high = middle;
        }
    }
    if xp[low] == x {
        return fp[low];
    }
    let slope = (fp[low + 1] - fp[low]) / (xp[low + 1] - xp[low]);
    slope * (x - xp[low]) + fp[low]
}

/// Return the `window_slots` values in front of `end_slot` (less if the data is short).
pub fn trailing_window(values: Option<&[f64]>, end_slot: usize, window_slots: usize) -> Vec<f64> {
    let Some(values) = values else {
        return Vec::new();
    };
    let end = end_slot.min(values.len());
    let start = end.saturating_sub(window_slots);
    values[start..end].to_vec()
}

/// Python `max(a, b)`: `b` nur, wenn `b > a`.
#[inline]
fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// Python `min(a, b)`: `b` nur, wenn `b < a`.
#[inline]
fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// Sortierschlüssel wie NumPy: aufsteigend, NaN ans Ende.
pub(crate) fn numpy_order(a: f64, b: f64) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// Wie `np.median` einer nicht leeren Liste ohne NaN.
fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| numpy_order(*a, *b));
    let half = sorted.len() / 2;
    if sorted.len() % 2 == 1 { sorted[half] } else { (sorted[half - 1] + sorted[half]) / 2.0 }
}

/// Wie das eingebaute `sum` von Python ab 3.12 über Gleitkommazahlen (Neumaier-Ausgleich).
pub fn py_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut result = 0.0_f64;
    let mut c = 0.0_f64;
    for x in values {
        let t = result + x;
        if result.abs() >= x.abs() {
            c += (result - t) + x;
        } else {
            c += (x - t) + result;
        }
        result = t;
    }
    if c != 0.0 && c.is_finite() {
        result += c;
    }
    result
}

/// Build the concave terminal value curve from the trailing window.
pub fn build_continuation_curve(
    prices_per_wh: &[f64],
    load_wh: &[f64],
    pv_wh: &[f64],
    feed_in_per_wh: &[f64],
    max_energy_wh: f64,
    lcos_per_kwh: f64,
    dc_to_ac_efficiency: f64,
    grid_export_allowed: bool,
    max_export_wh_per_slot: Option<f64>,
) -> ValueCurve {
    let window = prices_per_wh.len().min(load_wh.len()).min(pv_wh.len());
    if window == 0 || max_energy_wh <= 0.0 {
        return ValueCurve::default();
    }
    // np.maximum(load - pv, 0.0): NaN bleibt NaN.
    let residual: Vec<f64> = (0..window)
        .map(|i| {
            let rest = load_wh[i] - pv_wh[i];
            if rest >= 0.0 || rest.is_nan() { rest } else { 0.0 }
        })
        .collect();
    let prices = &prices_per_wh[..window];
    let lcos_per_wh_ac = (lcos_per_kwh / 1000.0) / py_max(dc_to_ac_efficiency, 1e-9);
    let mut order: Vec<usize> = (0..window).collect();
    order.sort_by(|&a, &b| numpy_order(-prices[a], -prices[b]));
    let mut energy_points = vec![0.0];
    let mut value_points = vec![0.0];
    let mut cumulative_energy = 0.0;
    let mut cumulative_value = 0.0;
    for index in order {
        let mut slot_energy = residual[index];
        if slot_energy <= 0.0 {
            continue;
        }
        let marginal = py_max(prices[index] - lcos_per_wh_ac, 0.0);
        if marginal <= 0.0 {
            continue;
        }
        slot_energy = py_min(slot_energy, max_energy_wh - cumulative_energy);
        if slot_energy <= 0.0 {
            break;
        }
        cumulative_energy += slot_energy;
        cumulative_value += slot_energy * marginal;
        energy_points.push(cumulative_energy);
        value_points.push(cumulative_value);
    }
    let residual_energy_wh = cumulative_energy;
    if grid_export_allowed && cumulative_energy < max_energy_wh {
        let positive: Vec<f64> = feed_in_per_wh.iter().take(window).copied().filter(|value| *value > 0.0).collect();
        let middle = if positive.is_empty() { 0.0 } else { median(&positive) };
        let export_marginal = py_max(middle - lcos_per_wh_ac, 0.0);
        let mut remaining = max_energy_wh - cumulative_energy;
        // Obergrenze der Exportbandbreite je Slot mit positivem Tarif (vor PV, Last und Ladestand).
        if let Some(per_slot) = max_export_wh_per_slot {
            remaining = py_min(remaining, per_slot * positive.len() as f64);
        }
        if export_marginal > 0.0 && remaining > 0.0 {
            cumulative_energy += remaining;
            cumulative_value += remaining * export_marginal;
            energy_points.push(cumulative_energy);
            value_points.push(cumulative_value);
        }
    }
    if energy_points.len() <= 1 {
        return ValueCurve::default();
    }
    ValueCurve { energy_wh: energy_points, value_eur: value_points, residual_energy_wh, ..ValueCurve::default() }
}

/// Return the most energy batteries can hold at the end of the control horizon [Wh] (`highest_soc_wh`, EOS d461b80d).
///
/// That is their operating ceiling plus what each of them holds above its own at the start. `pool` is the combined
/// battery (see [`combine_batteries`]), `batteries` the batteries it consists of.
pub fn highest_soc_wh(pool: &StorageParams, batteries: &[StorageParams]) -> f64 {
    let above_wh = py_sum(batteries.iter().map(|b| py_max(b.initial_soc_pct - b.max_soc_pct, 0.0) / 100.0 * b.capacity_wh));
    pool.max_soc_pct / 100.0 * pool.capacity_wh + above_wh
}

/// Combine house batteries and their inverters into one battery and one inverter. The combined battery shaves peaks
/// only if all do (EOS d461b80d).
pub fn combine_batteries(batteries: &[StorageParams], inverters: &[InverterParams]) -> Result<(StorageParams, InverterParams), String> {
    if batteries.is_empty() {
        return Err("No battery to combine.".to_string());
    }
    // Wie das dict im Original: bei doppeltem Index gilt der letzte Wechselrichter.
    let by_battery = |index: usize| -> Result<&InverterParams, String> {
        inverters
            .iter()
            .rev()
            .find(|i| i.battery_index.is_some_and(|b| b as i64 == index as i64))
            .ok_or_else(|| format!("No inverter for battery {index}."))
    };
    if batteries.len() == 1 {
        return Ok((batteries[0].clone(), by_battery(0)?.clone()));
    }
    let capacity = py_sum(batteries.iter().map(|b| b.capacity_wh));
    let weights: Vec<f64> =
        batteries.iter().map(|b| if capacity > 0.0 { b.capacity_wh / capacity } else { 1.0 / batteries.len() as f64 }).collect();
    let weighted = |value: fn(&StorageParams) -> f64| -> f64 { py_sum(weights.iter().zip(batteries).map(|(w, b)| w * value(b))) };
    let soc_share = |value: fn(&StorageParams) -> f64, default: f64| -> f64 {
        if capacity > 0.0 { py_sum(batteries.iter().map(|b| value(b) / 100.0 * b.capacity_wh)) / capacity * 100.0 } else { default }
    };
    let summed_table = |table: fn(&StorageParams) -> Option<&Vec<f64>>| -> Option<Vec<f64>> {
        let tables: Vec<&Vec<f64>> = batteries.iter().map(table).collect::<Option<_>>()?;
        let width = tables.iter().map(|t| t.len()).min().unwrap_or(0);
        Some((0..width).map(|i| py_sum(tables.iter().map(|t| t[i]))).collect())
    };
    let first = &batteries[0];
    let mut combined = first.clone();
    combined.capacity_wh = capacity;
    combined.initial_soc_pct = soc_share(|b| b.initial_soc_pct, 0.0);
    combined.min_soc_pct = soc_share(|b| b.min_soc_pct, 0.0);
    combined.max_soc_pct = soc_share(|b| b.max_soc_pct, 100.0);
    combined.charging_efficiency = weighted(|b| b.charging_efficiency);
    combined.discharging_efficiency = weighted(|b| b.discharging_efficiency);
    combined.max_charge_power_w = py_sum(batteries.iter().map(|b| b.max_charge_power_w));
    combined.max_discharge_power_w = py_sum(batteries.iter().map(|b| b.max_discharge_power_w));
    combined.lcos_per_kwh = weighted(|b| b.lcos_per_kwh);
    if !batteries.iter().all(|b| b.charge_rates == first.charge_rates) {
        combined.charge_rates = vec![0.0, 1.0];
    }
    combined.peak_shaving = batteries.iter().all(|b| b.peak_shaving);
    combined.charge_power_limit_w_by_soc = summed_table(|b| b.charge_power_limit_w_by_soc.as_ref());
    combined.discharge_power_limit_w_by_soc = summed_table(|b| b.discharge_power_limit_w_by_soc.as_ref());
    if !batteries.iter().all(|b| b.charging_efficiency_curve == first.charging_efficiency_curve) {
        combined.charging_efficiency_curve = None;
    }
    if !batteries.iter().all(|b| b.discharging_efficiency_curve == first.discharging_efficiency_curve) {
        combined.discharging_efficiency_curve = None;
    }
    let units: Vec<&InverterParams> = (0..batteries.len()).map(by_battery).collect::<Result<_, _>>()?;
    let power = py_sum(units.iter().map(|u| u.max_power_w));
    let power_weights: Vec<f64> =
        units.iter().map(|u| if power > 0.0 { u.max_power_w / power } else { 1.0 / units.len() as f64 }).collect();
    let mut inverter = units[0].clone();
    inverter.max_power_w = power;
    inverter.battery_index = Some(0);
    inverter.dc_to_ac_efficiency = py_sum(power_weights.iter().zip(&units).map(|(w, u)| w * u.dc_to_ac_efficiency));
    inverter.ac_to_dc_efficiency = py_sum(power_weights.iter().zip(&units).map(|(w, u)| w * u.ac_to_dc_efficiency));
    if !units.iter().all(|u| u.dc_to_ac_efficiency_curve == units[0].dc_to_ac_efficiency_curve) {
        inverter.dc_to_ac_efficiency_curve = None;
    }
    if !units.iter().all(|u| u.ac_to_dc_efficiency_curve == units[0].ac_to_dc_efficiency_curve) {
        inverter.ac_to_dc_efficiency_curve = None;
    }
    let ac_limits: Option<Vec<f64>> = units.iter().map(|u| u.max_ac_charge_power_w).collect();
    inverter.max_ac_charge_power_w = ac_limits.map(py_sum);
    inverter.ac_charge_limits_total_charge = units.iter().any(|u| u.ac_charge_limits_total_charge);
    Ok((combined, inverter))
}
