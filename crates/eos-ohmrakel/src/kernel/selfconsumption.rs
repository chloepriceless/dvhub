//! Erwarteter PV-Direktverbrauch eines Slots (Port von `optimization/kernel/selfconsumption.py`).
use std::sync::LazyLock;

use crate::arr::Arr2;
use crate::devices::{py_max, py_min};

/// Tabelle aus `data/regular_grid_interpolator.pkl` als f64 (Little Endian): Anzahl Zeilen,
/// Anzahl Stufen (je u64), dann Achse, Stufen und Werte zeilenweise.
static TABLE_BYTES: &[u8] = include_bytes!("../../data/load_table.bin");

struct LoadTable {
    axis: Vec<f64>,
    levels: Vec<f64>,
    values: Arr2<f64>,
}

static TABLE: LazyLock<LoadTable> = LazyLock::new(|| {
    let mut words = TABLE_BYTES.chunks(8).map(|chunk| {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(chunk);
        u64::from_le_bytes(bytes)
    });
    let rows = words.next().unwrap_or(0) as usize;
    let width = words.next().unwrap_or(0) as usize;
    let numbers: Vec<f64> = words.map(f64::from_bits).collect();
    assert_eq!(numbers.len(), rows + width + rows * width, "load_table.bin ist beschädigt");
    LoadTable {
        axis: numbers[..rows].to_vec(),
        levels: numbers[rows..rows + width].to_vec(),
        values: Arr2 { rows, cols: width, data: numbers[rows + width..].to_vec() },
    }
});

/// Lasttabelle als `(mean_load_axis, minute_load_levels, probabilities)`.
pub fn load_table() -> (&'static [f64], &'static [f64], &'static Arr2<f64>) {
    let table = &*TABLE;
    (&table.axis, &table.levels, &table.values)
}

/// Erwartete Direktleistung PV → Last [W] eines Slots.
pub fn expected_direct_power_w(mean_load_w: f64, pv_power_w: f64, axis: &[f64], levels: &[f64], values: &Arr2<f64>) -> f64 {
    let mean_load_w = py_max(mean_load_w, 0.0);
    let pv_power_w = py_max(pv_power_w, 0.0);
    if mean_load_w == 0.0 || pv_power_w == 0.0 {
        return 0.0;
    }
    let count = axis.len();
    let bounded = py_min(py_max(mean_load_w, axis[0]), axis[count - 1]);
    // Intervall mit axis[i] <= x < axis[i + 1]; das letzte enthält auch den Endpunkt.
    let mut row = 0;
    for position in 0..count {
        if axis[position] <= bounded {
            row = position;
        }
    }
    if row > count - 2 {
        row = count - 2;
    }
    let row_distance = (bounded - axis[row]) / (axis[row + 1] - axis[row]);
    let weight_low = 1.0 - row_distance;
    let low_row = values.row(row);
    let high_row = values.row(row + 1);
    let blend = |low: f64, high: f64| {
        let value = low * weight_low + high * row_distance;
        if value < 0.0 { 0.0 } else { value }
    };
    let mut probability_sum = 0.0;
    let mut weighted_level_sum = 0.0;
    for ((&low, &high), &level) in low_row.iter().zip(high_row).zip(levels) {
        let value = blend(low, high);
        probability_sum += value;
        weighted_level_sum += value * level;
    }
    if probability_sum <= 0.0 {
        return 0.0;
    }
    let modeled_mean_w = weighted_level_sum / probability_sum;
    if modeled_mean_w <= 0.0 {
        return 0.0;
    }
    // Laststufen so strecken, dass der vorhergesagte Mittelwert genau stimmt.
    let level_scale = mean_load_w / modeled_mean_w;
    let mut expected_w = 0.0;
    for ((&low, &high), &level) in low_row.iter().zip(high_row).zip(levels) {
        expected_w += blend(low, high) * py_min(level * level_scale, pv_power_w);
    }
    expected_w /= probability_sum;
    py_min(py_max(expected_w, 0.0), py_min(mean_load_w, pv_power_w))
}
