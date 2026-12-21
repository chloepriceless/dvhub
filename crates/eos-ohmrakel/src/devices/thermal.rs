//! Wärmegerät: Wärmepumpe mit Raummodell (Port von `devices/models/thermal.py`).
//!
//! Zustand ist der Temperaturvektor des Raummodells (Raum, Gebäudemasse, bei Luftverteilung der Luftknoten);
//! ein Slot ist die exakte Diskretisierung `T[k+1] = A[k] T[k] + B[k] Q[k] + E[k] T_out[k]`. Rechenreihenfolge wie
//! numba (kein FMA, Summen von links).
use crate::arr::{Arr2, Arr3};
use crate::devices::{py_max, py_min};

/// Wärme darunter gilt als „läuft nicht“ [W]; auch die Toleranz an den Stützgrenzen.
pub const RUN_TOLERANCE_W: f64 = 1e-5;
/// Toleranz der elektrischen Leistungsgrenze [W].
pub const ELECTRIC_LIMIT_TOLERANCE_W: f64 = 1e-6;
/// Breiten der ersten beiden Stufen der Unterschreitung des Komfortminimums [K]; die dritte ist offen.
pub const UNDER_TIER_WIDTHS_K: [f64; 2] = [0.5, 1.0];

/// Parameter und Prognosen eines Wärmegeräts; jede Reihe hat einen Wert je Slot.
#[derive(Clone, Debug, PartialEq)]
pub struct ThermalParams {
    pub initial_temperature_c: Vec<f64>,
    pub initial_running: bool,
    /// `(Slots, n, n)`.
    pub dynamics_a: Arr3<f64>,
    /// `(Slots, n)`.
    pub dynamics_b: Arr2<f64>,
    pub dynamics_e: Arr2<f64>,
    pub outdoor_c: Vec<f64>,
    pub slot_hours: Vec<f64>,
    pub comfort_min_c: Vec<f64>,
    pub comfort_max_c: Vec<f64>,
    pub protection_min_c: Vec<f64>,
    /// `(Slots, Punkte)`.
    pub operating_heat_w: Arr2<f64>,
    pub operating_electric_w: Arr2<f64>,
    pub operating_count: Vec<usize>,
    pub blocked: Vec<bool>,
    pub fixed_power_w: Vec<f64>,
    pub running_auxiliary_power_w: f64,
    pub startup_energy_wh: f64,
    pub startup_warmup_s: f64,
    pub max_electric_power_w: f64,
    pub capacity_wh_per_k: Vec<f64>,
    pub reference_temperature_c: Vec<f64>,
    pub reference_heat_w: f64,
    /// `(Slots, 3)`.
    pub under_weight: Arr2<f64>,
    pub name: String,
    /// `(Slots, Punkte)`: erwartete Abtauungen je Laufstunde je Betriebspunkt (Abtau-Modus `frost_physics`);
    /// `None` ohne ihn (`thermal.py`: `defrost_rate_per_hour: Optional[np.ndarray] = None`, Zeilen 117-151 von 0974b4cc).
    /// Nur Ausgabe: die Elektrizität der Abtauungen steckt bereits in `operating_electric_w`.
    pub defrost_rate_per_hour: Option<Arr2<f64>>,
    /// `(Slots, Punkte)`: Anteil von `operating_electric_w`, den die Abtauungen je Punkt addieren [W];
    /// `None` ohne `frost_physics` (`thermal.py`: `defrost_electric_w: Optional[np.ndarray] = None`).
    pub defrost_electric_w: Option<Arr2<f64>>,
    /// Qualitätsmarken der Abtau-Korrektur (warum sie übersprungen wurde, falls so); Standard leer
    /// (`thermal.py`: `defrost_flags: tuple[str, ...] = ()`).
    pub defrost_flags: Vec<String>,
}

impl ThermalParams {
    /// Prüfungen von `__post_init__` (Formen prüft der Leser); setzt `blocked |= count == 0`.
    pub fn validated(mut self) -> Result<Self, String> {
        let states = self.initial_temperature_c.len();
        if states != 2 && states != 3 {
            return Err(format!(
                "A thermal device has 2 (direct) or 3 (air distribution) states, got {states}. Water and buffer distributions are not supported."
            ));
        }
        let slots = self.outdoor_c.len();
        let points = self.operating_heat_w.cols;
        // Ohne Betriebspunkte (Spalten) liest die Simulation trotzdem Spalte 0: nicht zulassen.
        if slots > 0 && (points == 0 || self.operating_electric_w.cols == 0) {
            return Err("The operating tables need at least one point (column).".to_string());
        }
        if self.operating_count.len() != slots || self.operating_count.iter().any(|&c| c > points) {
            return Err("operating_count needs one value in 0 ... points per slot.".to_string());
        }
        if self.blocked.len() != slots {
            return Err("blocked needs one value per slot.".to_string());
        }
        for slot in 0..slots {
            self.blocked[slot] = self.blocked[slot] || self.operating_count[slot] == 0;
        }
        for slot in 0..slots {
            let heat = &self.operating_heat_w.row(slot)[..self.operating_count[slot]];
            if heat.windows(2).any(|w| w[1] - w[0] < 0.0) || heat.iter().any(|h| *h < 0.0) {
                return Err("Operating points must ascend in heat and be nonnegative.".to_string());
            }
        }
        if self.capacity_wh_per_k.iter().any(|c| *c <= 0.0) {
            return Err("capacity_wh_per_k must be positive.".to_string());
        }
        if self.max_electric_power_w.is_nan() || self.max_electric_power_w < 0.0 {
            return Err("max_electric_power_w must not be negative (inf = no limit).".to_string());
        }
        if self.slot_hours.iter().any(|h| *h <= 0.0) {
            return Err("slot_hours must be positive.".to_string());
        }
        Ok(self)
    }

    pub fn states(&self) -> usize {
        self.initial_temperature_c.len()
    }

    pub fn slots(&self) -> usize {
        self.outdoor_c.len()
    }

    /// Ob die Unterschreitung des Komfortminimums nach Stufe und Slot gewichtet ist.
    pub fn tiered(&self) -> bool {
        self.under_weight.data.iter().any(|w| *w != 1.0)
    }

    /// Erster Betriebspunkt und höchste Wärme eines Slots [W]; `None`, wo die Wärmepumpe nicht laufen darf.
    pub fn heat_range_w(&self, slot: usize) -> Option<(f64, f64)> {
        if self.blocked[slot] {
            return None;
        }
        let count = self.operating_count[slot];
        Some((self.operating_heat_w[(slot, 0)], self.operating_heat_w[(slot, count - 1)]))
    }

    /// Höchste Wärme je Slot [W]; 0, wo die Wärmepumpe nicht laufen darf.
    pub fn heat_limit_w(&self) -> Vec<f64> {
        (0..self.slots())
            .map(|slot| {
                let count = self.operating_count[slot];
                if count > 0 && !self.blocked[slot] { self.operating_heat_w[(slot, count - 1)] } else { 0.0 }
            })
            .collect()
    }

    /// Je Slot: Wärme nicht endlich oder über der Betriebstabelle.
    pub fn unsupported_heat(&self, heat_w: &[f64]) -> Vec<bool> {
        (0..self.slots())
            .map(|slot| {
                let count = self.operating_count[slot];
                let last = count.saturating_sub(1);
                let top = self.operating_heat_w[(slot, last)] * if count > 0 { 1.0 } else { 0.0 };
                !heat_w[slot].is_finite() || heat_w[slot] > top + RUN_TOLERANCE_W
            })
            .collect()
    }
}

/// Elektrische Leistung des Verdichters bei `heat_w` [W]; -1, wo die Wärme nicht unterstützt ist.
pub fn base_electric_w(op_heat: &Arr2<f64>, op_electric: &Arr2<f64>, op_count: &[usize], slot: usize, heat_w: f64) -> f64 {
    if heat_w <= RUN_TOLERANCE_W {
        return 0.0;
    }
    let count = op_count[slot];
    if count == 0 {
        return -1.0;
    }
    let first = op_heat[(slot, 0)];
    let last = op_heat[(slot, count - 1)];
    if heat_w > last + RUN_TOLERANCE_W {
        return -1.0;
    }
    if heat_w < first {
        return op_electric[(slot, 0)] * heat_w / first;
    }
    if heat_w <= first {
        return op_electric[(slot, 0)];
    }
    if heat_w >= last {
        return op_electric[(slot, count - 1)];
    }
    for point in 1..count {
        let upper = op_heat[(slot, point)];
        if heat_w <= upper {
            let lower = op_heat[(slot, point - 1)];
            if upper == lower {
                return op_electric[(slot, point)];
            }
            let weight = (heat_w - lower) / (upper - lower);
            return op_electric[(slot, point - 1)] + weight * (op_electric[(slot, point)] - op_electric[(slot, point - 1)]);
        }
    }
    op_electric[(slot, count - 1)]
}

/// Laufzeitanteil `min(Wärme / erster Punkt, 1)` eines Slots, 0 wo er nicht laufen kann.
pub fn heat_share(unit: &ThermalParams, slot: usize, heat_w: f64) -> f64 {
    if unit.operating_count[slot] == 0 || heat_w <= RUN_TOLERANCE_W {
        return 0.0;
    }
    py_min(heat_w / py_max(unit.operating_heat_w[(slot, 0)], RUN_TOLERANCE_W), 1.0)
}

/// Lineare Interpolation wie `np.interp` (außerhalb der Stützreihe geklemmt); tragen nur die ersten
/// `count` Punkte (Reihen werden bis `MAX_OPERATING_POINTS` aufgefüllt).
fn interp_clamped(x: &[f64], y: &[f64], count: usize, v: f64) -> f64 {
    if v <= x[0] {
        return y[0];
    }
    if v >= x[count - 1] {
        return y[count - 1];
    }
    for point in 1..count {
        if v <= x[point] {
            let (lower, upper) = (x[point - 1], x[point]);
            if upper == lower {
                return y[point];
            }
            let weight = (v - lower) / (upper - lower);
            return y[point - 1] + weight * (y[point] - y[point - 1]);
        }
    }
    y[count - 1]
}

/// Port von `defrost_at` (`thermal.py`:281-330 von 0974b4cc): zu erwartende Abtauungen eines Slots
/// bei geplanter Wärme; `None` ohne `frost_physics`. Liefert `(rate, extra_w, probability)`: die
/// Abtauungen je Laufstunde im geplanten Betriebspunkt (unterhalb des ersten Punkts läuft der
/// Kompressor den Punkt nur einen Teil des Slots; ohne Wärme gilt der Rate des ersten Punkts),
/// das Slot-Mittel der Zusatz-Elektrizität [W] und die Wahrscheinlichkeit für mindestens eine
/// Abtauung im Slot, `1 - exp(-rate * run share * hours)`.
pub fn defrost_at(unit: &ThermalParams, slot: usize, heat_w: f64) -> Option<(f64, f64, f64)> {
    let rates = unit.defrost_rate_per_hour.as_ref()?;
    let extras = unit.defrost_electric_w.as_ref()?;
    let count = unit.operating_count[slot];
    if count == 0 {
        return Some((0.0, 0.0, 0.0));
    }
    let first = py_max(unit.operating_heat_w[(slot, 0)], RUN_TOLERANCE_W);
    if unit.blocked[slot] || !heat_w.is_finite() || heat_w <= RUN_TOLERANCE_W {
        return Some((rates[(slot, 0)], 0.0, 0.0));
    }
    let share = py_min(heat_w / first, 1.0);
    let (rate, extra) = if heat_w < first {
        (rates[(slot, 0)], extras[(slot, 0)] * share)
    } else {
        let heat = unit.operating_heat_w.row(slot);
        let rate_row = rates.row(slot);
        let extra_row = extras.row(slot);
        (interp_clamped(heat, rate_row, count, heat_w), interp_clamped(heat, extra_row, count, heat_w))
    };
    let probability = 1.0 - (-rate * share * unit.slot_hours[slot]).exp();
    Some((rate, extra, probability))
}

/// Elektrische Energie eines Slots [Wh] und ob die Wärme unterstützt ist.
pub fn thermal_electric_wh(unit: &ThermalParams, slot: usize, heat_w: f64, previous_share: f64) -> (f64, bool) {
    let mut base = base_electric_w(&unit.operating_heat_w, &unit.operating_electric_w, &unit.operating_count, slot, heat_w);
    let supported = base >= 0.0;
    if !supported {
        base = 0.0;
    }
    let share = if supported { heat_share(unit, slot, heat_w) } else { 0.0 };
    let power = base + unit.fixed_power_w[slot] + unit.running_auxiliary_power_w * share;
    let mut energy = power * unit.slot_hours[slot];
    let ramp = py_max(share - previous_share, 0.0);
    let start_w = unit.operating_electric_w[(slot, 0)];
    energy += ramp * (unit.startup_energy_wh + unit.startup_warmup_s / 3600.0 * start_w);
    (energy, supported)
}

/// Ob die Elektrizität eines laufenden Slots in der Leistungsgrenze bleibt.
pub fn electric_within_limit(unit: &ThermalParams, slot: usize, heat_w: f64, energy_wh: f64) -> bool {
    if heat_w <= RUN_TOLERANCE_W {
        return true;
    }
    let hours = unit.slot_hours[slot];
    energy_wh <= (unit.max_electric_power_w + ELECTRIC_LIMIT_TOLERANCE_W) * hours
}

/// Ein Slot: schreibt die nächsten Temperaturen, liefert die Elektrizität.
pub fn thermal_step(
    unit: &ThermalParams,
    slot: usize,
    temperature: &[f64],
    heat_w: f64,
    previous_share: f64,
    out: &mut [f64],
) -> (f64, bool) {
    let outdoor = unit.outdoor_c[slot];
    let states = temperature.len();
    for i in 0..states {
        let mut value = unit.dynamics_b[(slot, i)] * heat_w + unit.dynamics_e[(slot, i)] * outdoor;
        for j in 0..states {
            value += unit.dynamics_a[(slot, i, j)] * temperature[j];
        }
        out[i] = value;
    }
    thermal_electric_wh(unit, slot, heat_w, previous_share)
}

/// Ergebnis von [`run_thermal`].
pub struct ThermalRun {
    /// 0 oder der 1-basierte Slot, dessen Wärme außerhalb der Betriebstabelle liegt.
    pub status: usize,
    /// `(Slots - start_slot + 1, n)`.
    pub temperatures: Arr2<f64>,
    pub electric_wh: Vec<f64>,
    pub share: Vec<f64>,
}

/// Simuliert die Slots `start_slot … Slots-1` eines Wärmeplans.
pub fn run_thermal(unit: &ThermalParams, start_slot: usize, temperature0: &[f64], previous_share: f64, heat_w: &[f64]) -> ThermalRun {
    let slots = heat_w.len();
    let states = temperature0.len();
    let length = slots - start_slot;
    let mut temperatures = Arr2::filled(length + 1, states, 0.0);
    let mut electric_wh = vec![0.0; length];
    let mut share = vec![0.0; length];
    temperatures.row_mut(0).copy_from_slice(temperature0);
    let mut status = 0;
    let mut previous = previous_share;
    let mut current = vec![0.0; states];
    let mut following = vec![0.0; states];
    for slot in start_slot..slots {
        let index = slot - start_slot;
        current.copy_from_slice(temperatures.row(index));
        let (energy, supported) = thermal_step(unit, slot, &current, heat_w[slot], previous, &mut following);
        if !supported && status == 0 {
            status = slot + 1;
        }
        temperatures.row_mut(index + 1).copy_from_slice(&following);
        electric_wh[index] = energy;
        previous = heat_share(unit, slot, heat_w[slot]);
        share[index] = previous;
    }
    ThermalRun { status, temperatures, electric_wh, share }
}

/// Verletzung der Raumtemperaturbänder in Kelvinstunden: (unter Komfortminimum, über Komfortmaximum, unter Schutzminimum).
pub fn comfort_hours(temperatures: &Arr2<f64>, start_slot: usize, unit: &ThermalParams) -> [f64; 3] {
    let slots = unit.comfort_min_c.len();
    let mut under = 0.0;
    let mut over = 0.0;
    let mut protection = 0.0;
    for index in 1..temperatures.rows {
        let slot = start_slot + index;
        let band = if slot < slots { slot } else { slots - 1 };
        let room = temperatures[(index, 0)];
        let weight = unit.slot_hours[start_slot + index - 1];
        if room < unit.comfort_min_c[band] {
            let first = py_min(unit.comfort_min_c[band] - room, UNDER_TIER_WIDTHS_K[0]);
            let second = py_min(unit.comfort_min_c[band] - room - first, UNDER_TIER_WIDTHS_K[1]);
            let third = unit.comfort_min_c[band] - room - first - second;
            under += (unit.under_weight[(band, 0)] * first + unit.under_weight[(band, 1)] * second + unit.under_weight[(band, 2)] * third)
                * weight;
        }
        if room > unit.comfort_max_c[band] {
            over += (room - unit.comfort_max_c[band]) * weight;
        }
        if room < unit.protection_min_c[band] {
            protection += (unit.protection_min_c[band] - room) * weight;
        }
    }
    [under, over, protection]
}

/// Größte Wärme bis `heat_w`, deren Slot in der elektrischen Leistungsgrenze bleibt (Halbierung).
pub fn fit_electric_limit(unit: &ThermalParams, slot: usize, heat_w: f64, previous_share: f64, electric_budget_wh: f64) -> f64 {
    let fits = |heat: f64| -> bool {
        let (energy, _) = thermal_electric_wh(unit, slot, heat, previous_share);
        heat <= RUN_TOLERANCE_W || (energy <= electric_budget_wh && electric_within_limit(unit, slot, heat, energy))
    };
    if fits(heat_w) {
        return heat_w;
    }
    let (mut low, mut high) = (0.0, heat_w);
    for _ in 0..60 {
        let middle = 0.5 * (low + high);
        if fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// Wärmeplan auf das zurückgeschnitten, was das Gerät kann.
pub fn clip_heat_plan(unit: &ThermalParams, heat_w: &[f64]) -> Vec<f64> {
    let limit = unit.heat_limit_w();
    let mut result: Vec<f64> = heat_w.iter().zip(&limit).map(|(h, top)| h.max(0.0).min(*top)).collect();
    for value in &mut result {
        if *value <= RUN_TOLERANCE_W {
            *value = 0.0;
        }
    }
    let mut previous = if unit.initial_running { 1.0 } else { 0.0 };
    for slot in 0..unit.slots() {
        if result[slot] > 0.0 {
            result[slot] = fit_electric_limit(unit, slot, result[slot], previous, f64::INFINITY);
            if result[slot] <= RUN_TOLERANCE_W {
                result[slot] = 0.0;
            }
        }
        previous = heat_share(unit, slot, result[slot]);
    }
    result
}

#[cfg(test)]
impl ThermalParams {
    /// Kleines gültiges Wärmegerät für Tests (direkte Verteilung, 2 Zustände, ein Betriebspunkt je Slot).
    pub fn sample(slots: usize) -> Self {
        Self {
            initial_temperature_c: vec![20.0, 20.0],
            initial_running: false,
            dynamics_a: Arr3 { dims: [slots, 2, 2], data: (0..slots).flat_map(|_| [0.9, 0.05, 0.05, 0.9]).collect() },
            dynamics_b: Arr2::filled(slots, 2, 0.001),
            dynamics_e: Arr2::filled(slots, 2, 0.01),
            outdoor_c: vec![5.0; slots],
            slot_hours: vec![1.0; slots],
            comfort_min_c: vec![19.0; slots],
            comfort_max_c: vec![23.0; slots],
            protection_min_c: vec![14.0; slots],
            operating_heat_w: Arr2::filled(slots, 2, 3000.0),
            operating_electric_w: Arr2::filled(slots, 2, 1000.0),
            operating_count: vec![1; slots],
            blocked: vec![false; slots],
            fixed_power_w: vec![5.0; slots],
            running_auxiliary_power_w: 0.0,
            startup_energy_wh: 0.0,
            startup_warmup_s: 0.0,
            max_electric_power_w: f64::INFINITY,
            capacity_wh_per_k: vec![500.0, 2000.0],
            reference_temperature_c: vec![20.0, 20.0],
            reference_heat_w: 0.0,
            under_weight: Arr2::filled(slots, 3, 1.0),
            name: "hp".to_string(),
            defrost_rate_per_hour: None,
            defrost_electric_w: None,
            defrost_flags: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests_befund {
    use super::*;

    /// Befund 07 (14.12.): Betriebstabellen ohne Spalten sind ein Fehler, kein Absturz in der Simulation.
    #[test]
    fn operating_tables_without_points_are_an_error() {
        assert!(ThermalParams::sample(4).validated().is_ok());
        let mut empty = ThermalParams::sample(4);
        empty.operating_heat_w = Arr2::filled(4, 0, 0.0);
        empty.operating_electric_w = Arr2::filled(4, 0, 0.0);
        empty.operating_count = vec![0; 4];
        assert!(empty.validated().is_err());
    }
}
