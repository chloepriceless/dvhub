//! Hybrid-Wechselrichter (Port von `devices/models/inverter.py`).
use crate::arr::{Arr2, Arr3};
use crate::devices::{py_max, py_min};

// Spalten des Felds `fields`.
pub const F_MAX_POWER_W: usize = 0;
pub const F_DC_TO_AC_EFFICIENCY: usize = 1;
pub const F_AC_TO_DC_EFFICIENCY: usize = 2;
pub const F_MAX_AC_CHARGE_W: usize = 3; // NaN: keine Grenze
pub const F_AC_LIMITS_TOTAL_CHARGE: usize = 4;
pub const F_DC_TO_AC_POINTS: usize = 5;
pub const F_AC_TO_DC_POINTS: usize = 6;
pub const F_BATTERY: usize = 7; // Index des Akkus, -1 ohne
pub const N_FIELDS: usize = 8;

pub const DC_TO_AC: usize = 0;
pub const AC_TO_DC: usize = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct InverterParams {
    pub max_power_w: f64,
    pub battery_index: Option<usize>,
    pub dc_to_ac_efficiency: f64,
    pub ac_to_dc_efficiency: f64,
    pub dc_to_ac_efficiency_curve: Option<Vec<(f64, f64)>>,
    pub ac_to_dc_efficiency_curve: Option<Vec<(f64, f64)>>,
    pub max_ac_charge_power_w: Option<f64>,
    pub ac_charge_limits_total_charge: bool,
    pub dc_to_ac_efficiency_reference_load_fraction: f64,
}

impl Default for InverterParams {
    fn default() -> Self {
        Self {
            max_power_w: 0.0,
            battery_index: Some(0),
            dc_to_ac_efficiency: 1.0,
            ac_to_dc_efficiency: 1.0,
            dc_to_ac_efficiency_curve: None,
            ac_to_dc_efficiency_curve: None,
            max_ac_charge_power_w: None,
            ac_charge_limits_total_charge: false,
            dc_to_ac_efficiency_reference_load_fraction: 0.06,
        }
    }
}

/// DC→AC-Wirkungsgrad, mit dem gespeicherte Energie ohne bekannte Umwandlung bewertet wird.
pub fn reference_dc_to_ac_efficiency(inverter: &InverterParams, slot_duration_h: f64) -> f64 {
    let (fields, curve_x, curve_y) = pack_inverters(std::slice::from_ref(inverter));
    let max_power_wh = inverter.max_power_w * slot_duration_h;
    let ac_wh = inverter.dc_to_ac_efficiency_reference_load_fraction * max_power_wh;
    dc_to_ac_efficiency_at(&fields, &curve_x, &curve_y, 0, ac_wh, slot_duration_h, 1.0)
}

/// Wechselrichterparameter als flache Felder `(fields, curve_x, curve_y)`.
pub fn pack_inverters(inverters: &[InverterParams]) -> (Arr2<f64>, Arr3<f64>, Arr3<f64>) {
    let count = inverters.len();
    let mut fields = Arr2::filled(count, N_FIELDS, 0.0);
    let mut width = 2;
    for inverter in inverters {
        for curve in [&inverter.dc_to_ac_efficiency_curve, &inverter.ac_to_dc_efficiency_curve].into_iter().flatten() {
            width = width.max(curve.len());
        }
    }
    let mut curve_x = Arr3::filled(count, 2, width, 0.0);
    let mut curve_y = Arr3::filled(count, 2, width, 0.0);
    for (index, inverter) in inverters.iter().enumerate() {
        let row = fields.row_mut(index);
        row[F_MAX_POWER_W] = inverter.max_power_w;
        row[F_DC_TO_AC_EFFICIENCY] = inverter.dc_to_ac_efficiency;
        row[F_AC_TO_DC_EFFICIENCY] = inverter.ac_to_dc_efficiency;
        row[F_MAX_AC_CHARGE_W] = inverter.max_ac_charge_power_w.unwrap_or(f64::NAN);
        row[F_AC_LIMITS_TOTAL_CHARGE] = if inverter.ac_charge_limits_total_charge { 1.0 } else { 0.0 };
        row[F_BATTERY] = inverter.battery_index.map_or(-1.0, |battery| battery as f64);
        for (kind, curve) in [(DC_TO_AC, &inverter.dc_to_ac_efficiency_curve), (AC_TO_DC, &inverter.ac_to_dc_efficiency_curve)] {
            let Some(curve) = curve else { continue };
            row[F_DC_TO_AC_POINTS + kind] = curve.len() as f64;
            for (point, &(x, y)) in curve.iter().enumerate() {
                curve_x[(index, kind, point)] = x;
                curve_y[(index, kind, point)] = y;
            }
        }
    }
    (fields, curve_x, curve_y)
}

/// DC→AC-Wirkungsgrad einer Umwandlung, die `ac_wh` in einem Slot liefert.
pub fn dc_to_ac_efficiency_at(
    fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    inverter: usize,
    ac_wh: f64,
    slot_duration_h: f64,
    scale: f64,
) -> f64 {
    let points = fields[(inverter, F_DC_TO_AC_POINTS)];
    if points == 0.0 {
        return fields[(inverter, F_DC_TO_AC_EFFICIENCY)];
    }
    let slot_max_power_wh = fields[(inverter, F_MAX_POWER_W)] * slot_duration_h * scale;
    let load_fraction = if slot_max_power_wh > 0.0 { ac_wh / slot_max_power_wh } else { 0.0 };
    interpolate_curve_points(curve_x, curve_y, inverter, DC_TO_AC, points as usize, load_fraction)
}

/// Wirkungsgrad der ersten `points` Kurvenpunkte bei einem Lastanteil.
pub fn interpolate_curve_points(
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    inverter: usize,
    kind: usize,
    points: usize,
    load_fraction: f64,
) -> f64 {
    let mut first_fraction = curve_x[(inverter, kind, 0)];
    let mut first_efficiency = curve_y[(inverter, kind, 0)];
    if load_fraction <= first_fraction {
        return first_efficiency;
    }
    for position in 1..points {
        let fraction = curve_x[(inverter, kind, position)];
        let efficiency = curve_y[(inverter, kind, position)];
        if load_fraction <= fraction {
            return first_efficiency + (load_fraction - first_fraction) / (fraction - first_fraction) * (efficiency - first_efficiency);
        }
        first_fraction = fraction;
        first_efficiency = efficiency;
    }
    first_efficiency
}

/// Netzladestufe (Anteil der Nennladeleistung des Akkus), die der Wechselrichter ausführen kann.
#[inline]
pub fn ac_charge_factor(fields: &Arr2<f64>, max_charge_w: f64, inverter: usize, factor: f64) -> f64 {
    let mut factor = factor;
    if factor <= 0.0 || fields[(inverter, F_BATTERY)] < 0.0 || fields[(inverter, F_AC_TO_DC_EFFICIENCY)] <= 0.0 {
        return 0.0;
    }
    let max_ac = fields[(inverter, F_MAX_AC_CHARGE_W)];
    if !max_ac.is_nan() && max_charge_w > 0.0 {
        let capped = max_ac * fields[(inverter, F_AC_TO_DC_EFFICIENCY)] / max_charge_w;
        if capped < factor {
            factor = capped;
        }
    }
    py_max(factor, 0.0)
}

/// AC-Energie, die `dc_wh` bei lastabhängiger DC→AC-Umwandlung ergibt: der größte passende
/// Wert bis `upper_ac_wh`, auf jedem Kurvenstück exakt gelöst.
pub fn solve_ac_for_dc_energy(
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    inverter: usize,
    points: usize,
    dc_wh: f64,
    rated_wh: f64,
    upper_ac_wh: f64,
) -> f64 {
    if dc_wh <= 0.0 || rated_wh <= 0.0 || upper_ac_wh <= 0.0 {
        return 0.0;
    }
    let tolerance = 1e-9;
    let mut best = -1.0;
    let first_fraction = curve_x[(inverter, DC_TO_AC, 0)];
    let first_efficiency = curve_y[(inverter, DC_TO_AC, 0)];
    let last_fraction = curve_x[(inverter, DC_TO_AC, points - 1)];
    let last_efficiency = curve_y[(inverter, DC_TO_AC, points - 1)];
    // Ränder: fester Wirkungsgrad unter dem ersten und über dem letzten Punkt.
    for (ac_wh, low, high) in
        [(dc_wh * first_efficiency, f64::NEG_INFINITY, first_fraction), (dc_wh * last_efficiency, last_fraction, f64::INFINITY)]
    {
        let fraction = ac_wh / rated_wh;
        if low - tolerance <= fraction
            && fraction <= high + tolerance
            && 0.0 < ac_wh
            && ac_wh <= upper_ac_wh * (1.0 + tolerance)
            && ac_wh > best
        {
            best = ac_wh;
        }
    }
    for position in 0..points - 1 {
        let x0 = curve_x[(inverter, DC_TO_AC, position)];
        let e0 = curve_y[(inverter, DC_TO_AC, position)];
        let x1 = curve_x[(inverter, DC_TO_AC, position + 1)];
        let e1 = curve_y[(inverter, DC_TO_AC, position + 1)];
        let slope = (e1 - e0) / (x1 - x0);
        let denominator = 1.0 - dc_wh * slope / rated_wh;
        if denominator.abs() < 1e-12 {
            continue;
        }
        let ac_wh = dc_wh * (e0 - slope * x0) / denominator;
        let fraction = ac_wh / rated_wh;
        if x0 - tolerance <= fraction
            && fraction <= x1 + tolerance
            && 0.0 < ac_wh
            && ac_wh <= upper_ac_wh * (1.0 + tolerance)
            && ac_wh > best
        {
            best = ac_wh;
        }
    }
    if best >= 0.0 {
        return py_min(best, upper_ac_wh);
    }
    // Kein Stück enthält eine Lösung (nur numerisch an einem Knick): von der Grenze annähern.
    let mut ac_wh = py_min(upper_ac_wh, dc_wh);
    for _ in 0..50 {
        let efficiency = interpolate_curve_points(curve_x, curve_y, inverter, DC_TO_AC, points, ac_wh / rated_wh);
        let next_ac_wh = py_min(dc_wh * efficiency, upper_ac_wh);
        if (next_ac_wh - ac_wh).abs() <= tolerance {
            break;
        }
        ac_wh = next_ac_wh;
    }
    ac_wh
}

/// AC-Energie, die eine AC→DC-Umwandlung für `dc_wh` aufnimmt: der kleinste passende Wert,
/// je Kurvenstück als quadratische Gleichung exakt gelöst.
pub fn solve_ac_for_charge_dc_energy(
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    inverter: usize,
    points: usize,
    dc_wh: f64,
    rated_wh: f64,
) -> f64 {
    if dc_wh <= 0.0 {
        return 0.0;
    }
    if rated_wh <= 0.0 {
        return dc_wh / curve_y[(inverter, AC_TO_DC, points - 1)];
    }
    let tolerance = 1e-9;
    let mut best = f64::INFINITY;
    let first_fraction = curve_x[(inverter, AC_TO_DC, 0)];
    let first_efficiency = curve_y[(inverter, AC_TO_DC, 0)];
    let last_fraction = curve_x[(inverter, AC_TO_DC, points - 1)];
    let last_efficiency = curve_y[(inverter, AC_TO_DC, points - 1)];
    for (ac_wh, low, high) in
        [(dc_wh / first_efficiency, f64::NEG_INFINITY, first_fraction), (dc_wh / last_efficiency, last_fraction, f64::INFINITY)]
    {
        let fraction = ac_wh / rated_wh;
        if low - tolerance <= fraction && fraction <= high + tolerance && 0.0 < ac_wh && ac_wh < best {
            best = ac_wh;
        }
    }
    for position in 0..points - 1 {
        let x0 = curve_x[(inverter, AC_TO_DC, position)];
        let e0 = curve_y[(inverter, AC_TO_DC, position)];
        let x1 = curve_x[(inverter, AC_TO_DC, position + 1)];
        let e1 = curve_y[(inverter, AC_TO_DC, position + 1)];
        let slope = (e1 - e0) / (x1 - x0);
        let c = e0 - slope * x0;
        let k = slope / rated_wh;
        if k.abs() < 1e-15 {
            if c > 0.0 {
                let ac_wh = dc_wh / c;
                let fraction = ac_wh / rated_wh;
                if x0 - tolerance <= fraction && fraction <= x1 + tolerance && 0.0 < ac_wh && ac_wh < best {
                    best = ac_wh;
                }
            }
            continue;
        }
        let discriminant = c * c + 4.0 * k * dc_wh;
        if discriminant < 0.0 {
            continue;
        }
        let root = discriminant.sqrt();
        for ac_wh in [(-c + root) / (2.0 * k), (-c - root) / (2.0 * k)] {
            let fraction = ac_wh / rated_wh;
            if x0 - tolerance <= fraction && fraction <= x1 + tolerance && 0.0 < ac_wh && ac_wh < best {
                best = ac_wh;
            }
        }
    }
    if best < f64::INFINITY {
        return best;
    }
    // Nur numerisch an einem Knick: annähern.
    let mut ac_wh = dc_wh / interpolate_curve_points(curve_x, curve_y, inverter, AC_TO_DC, points, 1.0);
    for _ in 0..50 {
        let efficiency = interpolate_curve_points(curve_x, curve_y, inverter, AC_TO_DC, points, ac_wh / rated_wh);
        let next_ac_wh = dc_wh / efficiency;
        if (next_ac_wh - ac_wh).abs() <= tolerance {
            break;
        }
        ac_wh = next_ac_wh;
    }
    ac_wh
}
