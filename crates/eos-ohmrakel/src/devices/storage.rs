//! Speicher: Hausakku und E-Auto (Port von `devices/models/storage.py`).
use crate::arr::{Arr2, Arr3};
use crate::devices::{py_max, py_min};

/// Auflösung der Tabellen: ein Wert je Prozent, Index 0 … 100.
pub const TABLE_POINTS: usize = 101;

/// Ladestufen eines Speichers ohne eigene Angabe.
pub const DEFAULT_CHARGE_RATES: [f64; 11] = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0];

// Spalten des Felds `fields`.
pub const F_CAPACITY_WH: usize = 0;
pub const F_CHARGING_EFFICIENCY: usize = 1;
pub const F_DISCHARGING_EFFICIENCY: usize = 2;
pub const F_MAX_CHARGE_W: usize = 3;
pub const F_MAX_DISCHARGE_W: usize = 4;
pub const F_INITIAL_SOC_PCT: usize = 5;
pub const F_MIN_SOC_PCT: usize = 6;
pub const F_MAX_SOC_PCT: usize = 7;
pub const F_LCOS_PER_KWH: usize = 8;
pub const F_IS_VEHICLE: usize = 9;
pub const F_HAS_CHARGE_LIMIT: usize = 10;
pub const F_HAS_DISCHARGE_LIMIT: usize = 11;
pub const F_HAS_CHARGE_EFFICIENCY: usize = 12;
pub const F_HAS_DISCHARGE_EFFICIENCY: usize = 13;
pub const F_SOC_INDEX_PER_WH: usize = 14;
pub const F_CHARGE_INDEX_PER_WH: usize = 15;
pub const F_DISCHARGE_INDEX_PER_WH: usize = 16;
pub const F_RATED_CHARGE_WH: usize = 17;
pub const F_RATED_DISCHARGE_WH: usize = 18;
pub const F_PEAK_SHAVING: usize = 19;
pub const N_FIELDS: usize = 20;

// Ebenen des Felds `tables`.
pub const T_CHARGE_LIMIT_WH: usize = 0;
pub const T_DISCHARGE_LIMIT_WH: usize = 1;
pub const T_CHARGE_EFFICIENCY: usize = 2;
pub const T_DISCHARGE_EFFICIENCY: usize = 3;
pub const N_TABLES: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct StorageParams {
    pub capacity_wh: f64,
    pub initial_soc_pct: f64,
    pub min_soc_pct: f64,
    pub max_soc_pct: f64,
    pub charging_efficiency: f64,
    pub discharging_efficiency: f64,
    pub max_charge_power_w: f64,
    pub max_discharge_power_w: f64,
    pub lcos_per_kwh: f64,
    pub charge_rates: Vec<f64>,
    /// Nur Hausakku: Ist er gehalten, deckt er den Bezug über der Netzbezugsgrenze. Sein Netzladen wird auf
    /// den Rest der Grenze gekürzt.
    pub peak_shaving: bool,
    /// Feinste Stufe der Ladeleistung [W] (`None`: nur die Ladestufen), um die Netzbezugsgrenze auszunutzen.
    pub charge_power_step_w: Option<f64>,
    /// 101 Ladegrenzen [W], Index = Ladestand in Prozent.
    pub charge_power_limit_w_by_soc: Option<Vec<f64>>,
    /// 101 Entladegrenzen [W], Index = Ladestand in Prozent.
    pub discharge_power_limit_w_by_soc: Option<Vec<f64>>,
    /// Punkte `(Leistungsanteil, Wirkungsgrad)`, ersetzen den festen Wert.
    pub charging_efficiency_curve: Option<Vec<(f64, f64)>>,
    pub discharging_efficiency_curve: Option<Vec<(f64, f64)>>,
    pub is_vehicle: bool,
    /// Nur E-Auto: je Slot, ob es angesteckt ist (`None`: immer).
    /// Im Original `compare=False`: Vergleiche über [`StorageParams::same_params`].
    pub available: Option<Vec<bool>>,
    /// Nur Hausakku: je Slot der Ladestand [%], bei dem geplantes Entladen stoppt, z. B. eine Reserve für
    /// ungeplanten Verbrauch. Hebt nur `min_soc_pct` an; nicht abgedeckte Slots und `None` behalten
    /// `min_soc_pct`. Im Original `compare=False`, wie `available`.
    pub discharge_floor_pct: Option<Vec<f64>>,
    /// Nur Hausakku: Eine Vollladung wird gehalten, bis ihr Abschluss gemeldet ist (`storage.py`: `full_charge_hold_slots: int = 0`,
    /// Dokumentiert in 99-124 von 0974b4cc). In so vielen Slots ab Slot 0 lädt der Akku weiter (Netzladen auf der höchsten
    /// vom Wechselrichter möglichen Stufe, PV-Laden), entlädt aber nicht und exportiert nicht. Nur Empfang, ohne Logik.
    pub full_charge_hold_slots: i64,
}

impl Default for StorageParams {
    fn default() -> Self {
        Self {
            capacity_wh: 0.0,
            initial_soc_pct: 0.0,
            min_soc_pct: 0.0,
            max_soc_pct: 100.0,
            charging_efficiency: 0.88,
            discharging_efficiency: 0.88,
            max_charge_power_w: 5000.0,
            max_discharge_power_w: 5000.0,
            lcos_per_kwh: 0.0,
            charge_rates: DEFAULT_CHARGE_RATES.to_vec(),
            peak_shaving: false,
            charge_power_step_w: None,
            charge_power_limit_w_by_soc: None,
            discharge_power_limit_w_by_soc: None,
            charging_efficiency_curve: None,
            discharging_efficiency_curve: None,
            is_vehicle: false,
            available: None,
            discharge_floor_pct: None,
            full_charge_hold_slots: 0,
        }
    }
}

impl StorageParams {
    /// Gleichheit wie im Original, also ohne `available` und `discharge_floor_pct`.
    pub fn same_params(&self, other: &Self) -> bool {
        let strip = |s: &Self| Self { available: None, discharge_floor_pct: None, ..s.clone() };
        strip(self) == strip(other)
    }
}

/// Entladeuntergrenze je Speicher und Slot [Wh], 0 wo keine gesetzt ist (`pack_discharge_floors`).
///
/// Siehe [`StorageParams::discharge_floor_pct`]; eine Grenze unter dem Mindestladestand wirkt nicht
/// (die Schrittfunktionen nehmen den größeren Wert). Wie `values / 100.0 * capacity_wh` elementweise.
pub fn pack_discharge_floors(storages: &[StorageParams], slots: usize) -> Arr2<f64> {
    let mut floors = Arr2::filled(storages.len(), slots, 0.0);
    for (index, storage) in storages.iter().enumerate() {
        let Some(values) = storage.discharge_floor_pct.as_ref() else { continue };
        if storage.is_vehicle {
            continue;
        }
        for (slot, value) in values.iter().take(slots).enumerate() {
            floors[(index, slot)] = value / 100.0 * storage.capacity_wh;
        }
    }
    floors
}

/// `np.linspace(0, 1, 101)`: Index mal Schrittweite, der letzte Wert genau 1.
fn percent_grid(index: usize) -> f64 {
    if index == TABLE_POINTS - 1 { 1.0 } else { index as f64 * (1.0 / (TABLE_POINTS - 1) as f64) }
}

/// Kurve bei jedem Leistungsprozent 0 … 100 (`np.interp`, außerhalb konstant).
///
/// Bewusst ohne FMA (`mul_add`): Referenz ist Python unter Linux/aarch64, dort rundet `np.interp`
/// (numpy 2.4.6) Produkt und Summe einzeln. Auf dem Mac (arm64) ist es mit FMA übersetzt und weicht
/// in der letzten Stelle ab, z. B. 0,8724 statt 0,8724000000000001. x86 ist ungeprüft.
pub(crate) fn dense_curve(curve: &[(f64, f64)]) -> Vec<f64> {
    (0..TABLE_POINTS).map(|index| np_interp(curve, percent_grid(index))).collect()
}

/// `np.interp(x, xp, fp)` für einen Wert; gerundet wird wie bei [`dense_curve`]. `x` ist nie NaN.
pub(crate) fn np_interp(curve: &[(f64, f64)], x: f64) -> f64 {
    let last = curve.len() - 1;
    // Letzter Stützpunkt mit fp[j] <= x (wie die Binärsuche in NumPy).
    let after = curve.partition_point(|point| point.0 <= x);
    if after == 0 {
        return curve[0].1;
    }
    let j = after - 1;
    if j == last || curve[j].0 == x {
        return curve[j].1;
    }
    let slope = (curve[j + 1].1 - curve[j].1) / (curve[j + 1].0 - curve[j].0);
    let value = slope * (x - curve[j].0) + curve[j].1;
    if !value.is_nan() {
        return value;
    }
    let value = slope * (x - curve[j + 1].0) + curve[j + 1].1;
    if value.is_nan() && curve[j].1 == curve[j + 1].1 { curve[j].1 } else { value }
}

/// Ladestufen und die Vielfachen von `charge_power_step_w`, aufsteigend.
///
/// Die Vielfachen liegen zwischen der kleinsten und der größten positiven Ladestufe.
pub fn levels_with_steps(storage: &StorageParams) -> Vec<f64> {
    let mut levels = storage.charge_rates.clone();
    levels.sort_by(f64::total_cmp);
    levels.dedup();
    let positive: Vec<f64> = levels.iter().copied().filter(|&level| level > 0.0).collect();
    let (Some(step_w), Some(&lowest), Some(&highest)) = (storage.charge_power_step_w, positive.first(), positive.last()) else {
        return levels;
    };
    if storage.max_charge_power_w <= 0.0 {
        return levels;
    }
    let first = (lowest * storage.max_charge_power_w / step_w).ceil() as i64;
    let last = (highest * storage.max_charge_power_w / step_w).floor() as i64;
    for number in first..=last {
        let step = number as f64 * step_w / storage.max_charge_power_w;
        if !positive.iter().any(|level| (step - level).abs() <= 1e-9) {
            levels.push(step);
        }
    }
    levels.sort_by(f64::total_cmp);
    levels
}

/// Speicherparameter als flache Felder `(fields, tables, rates, available)`.
pub fn pack_storages(storages: &[StorageParams], slot_duration_h: f64, slots: usize) -> (Arr2<f64>, Arr3<f64>, Arr2<f64>, Arr2<f64>) {
    let count = storages.len();
    let mut fields = Arr2::filled(count, N_FIELDS, 0.0);
    let mut tables = Arr3::filled(count, N_TABLES, TABLE_POINTS, 0.0);
    let width = storages.iter().map(|s| s.charge_rates.len()).max().unwrap_or(1);
    let mut rates = Arr2::filled(count, width.max(1), -1.0);
    let mut available = Arr2::filled(count, slots, 1.0);
    for (index, storage) in storages.iter().enumerate() {
        let row = fields.row_mut(index);
        row[F_CAPACITY_WH] = storage.capacity_wh;
        row[F_CHARGING_EFFICIENCY] = storage.charging_efficiency;
        row[F_DISCHARGING_EFFICIENCY] = storage.discharging_efficiency;
        row[F_MAX_CHARGE_W] = storage.max_charge_power_w;
        row[F_MAX_DISCHARGE_W] = storage.max_discharge_power_w;
        row[F_INITIAL_SOC_PCT] = storage.initial_soc_pct;
        row[F_MIN_SOC_PCT] = storage.min_soc_pct;
        row[F_MAX_SOC_PCT] = storage.max_soc_pct;
        row[F_LCOS_PER_KWH] = storage.lcos_per_kwh;
        row[F_IS_VEHICLE] = if storage.is_vehicle { 1.0 } else { 0.0 };
        row[F_PEAK_SHAVING] = if storage.peak_shaving && !storage.is_vehicle { 1.0 } else { 0.0 };
        let rated_charge_wh = storage.max_charge_power_w * slot_duration_h;
        let rated_discharge_wh = storage.max_discharge_power_w * slot_duration_h;
        row[F_RATED_CHARGE_WH] = rated_charge_wh;
        row[F_RATED_DISCHARGE_WH] = rated_discharge_wh;
        // Nennleistung oder Kapazität 0 bildet jede Energie auf den Eintrag 0 % ab.
        row[F_SOC_INDEX_PER_WH] = if storage.capacity_wh > 0.0 { 100.0 / storage.capacity_wh } else { 0.0 };
        row[F_CHARGE_INDEX_PER_WH] = if rated_charge_wh > 0.0 { 100.0 / rated_charge_wh } else { 0.0 };
        row[F_DISCHARGE_INDEX_PER_WH] = if rated_discharge_wh > 0.0 { 100.0 / rated_discharge_wh } else { 0.0 };
        let mut set_table = |table: usize, values: Vec<f64>| {
            assert_eq!(values.len(), TABLE_POINTS, "Leistungskurven brauchen {TABLE_POINTS} Werte");
            for (point, value) in values.into_iter().enumerate() {
                tables[(index, table, point)] = value;
            }
        };
        if let Some(limits) = &storage.charge_power_limit_w_by_soc {
            row[F_HAS_CHARGE_LIMIT] = 1.0;
            set_table(T_CHARGE_LIMIT_WH, limits.iter().map(|w| py_min(w * slot_duration_h, rated_charge_wh)).collect());
        }
        if let Some(limits) = &storage.discharge_power_limit_w_by_soc {
            row[F_HAS_DISCHARGE_LIMIT] = 1.0;
            set_table(T_DISCHARGE_LIMIT_WH, limits.iter().map(|w| py_min(w * slot_duration_h, rated_discharge_wh)).collect());
        }
        if let Some(curve) = &storage.charging_efficiency_curve {
            row[F_HAS_CHARGE_EFFICIENCY] = 1.0;
            set_table(T_CHARGE_EFFICIENCY, dense_curve(curve));
        }
        if let Some(curve) = &storage.discharging_efficiency_curve {
            row[F_HAS_DISCHARGE_EFFICIENCY] = 1.0;
            set_table(T_DISCHARGE_EFFICIENCY, dense_curve(curve));
        }
        let mut levels = storage.charge_rates.clone();
        levels.sort_by(|a, b| b.total_cmp(a));
        levels.dedup();
        rates.row_mut(index)[..levels.len()].copy_from_slice(&levels);
        if let Some(window) = &storage.available {
            let target = available.row_mut(index);
            target.fill(0.0);
            for (slot, &plugged) in window.iter().take(slots).enumerate() {
                target[slot] = if plugged { 1.0 } else { 0.0 };
            }
        }
    }
    (fields, tables, rates, available)
}

/// Tabelleneintrag, Index auf `0 … 100` begrenzt.
#[inline]
pub fn table_entry(tables: &Arr3<f64>, storage: usize, table: usize, index: i64) -> f64 {
    tables[(storage, table, index.clamp(0, TABLE_POINTS as i64 - 1) as usize)]
}

/// Wie `tables[storage, table, index]` mit Obergrenze 100 im Original. Ein negativer Index zählt
/// dort wie in NumPy von hinten.
#[inline]
fn table_top_capped(tables: &Arr3<f64>, storage: usize, table: usize, index: i64) -> f64 {
    let last = TABLE_POINTS as i64 - 1;
    let wrapped = if index > last {
        last
    } else if index < 0 {
        index + TABLE_POINTS as i64
    } else {
        index
    };
    tables[(storage, table, wrapped as usize)]
}

/// Rohe Entladeenergie eines Slots [Wh] beim aktuellen Ladestand.
#[inline]
pub fn discharge_slot_cap_wh(fields: &Arr2<f64>, tables: &Arr3<f64>, soc_wh: f64, storage: usize, slot_duration_h: f64, scale: f64) -> f64 {
    if fields[(storage, F_HAS_DISCHARGE_LIMIT)] == 0.0 {
        return fields[(storage, F_MAX_DISCHARGE_W)] * slot_duration_h * scale;
    }
    let index = (soc_wh * fields[(storage, F_SOC_INDEX_PER_WH)] + 0.5) as i64;
    table_entry(tables, storage, T_DISCHARGE_LIMIT_WH, index) * scale
}

/// Entladewirkungsgrad bei der Slotleistung von `slot_raw_wh`.
#[inline]
pub fn discharging_efficiency_at(fields: &Arr2<f64>, tables: &Arr3<f64>, storage: usize, slot_raw_wh: f64, scale: f64) -> f64 {
    if fields[(storage, F_HAS_DISCHARGE_EFFICIENCY)] == 0.0 {
        return fields[(storage, F_DISCHARGING_EFFICIENCY)];
    }
    let index = (slot_raw_wh / scale * fields[(storage, F_DISCHARGE_INDEX_PER_WH)] + 0.5) as i64;
    table_entry(tables, storage, T_DISCHARGE_EFFICIENCY, index)
}

/// DC-Energie, die eine Entladung mit voller Leistung in einem Slot liefert.
#[inline]
pub fn rated_discharge_energy_dc_wh(fields: &Arr2<f64>, tables: &Arr3<f64>, storage: usize, scale: f64) -> f64 {
    let rated_slot_wh = fields[(storage, F_RATED_DISCHARGE_WH)] * scale;
    rated_slot_wh * discharging_efficiency_at(fields, tables, storage, rated_slot_wh, scale)
}

/// DC-Energie, die im Slot noch geliefert werden kann [Wh].
#[inline]
pub fn remaining_discharge_energy_dc_wh(
    fields: &Arr2<f64>,
    tables: &Arr3<f64>,
    soc_wh: f64,
    discharged_raw_wh: f64,
    storage: usize,
    slot_duration_h: f64,
    scale: f64,
    floor_wh: f64,
) -> f64 {
    let cap_wh = discharge_slot_cap_wh(fields, tables, soc_wh, storage, slot_duration_h, scale);
    let power_remaining = py_max(cap_wh - discharged_raw_wh, 0.0);
    let mut min_soc_wh = fields[(storage, F_MIN_SOC_PCT)] / 100.0 * fields[(storage, F_CAPACITY_WH)];
    // `floor_wh` hebt den Mindestladestand für diesen Slot an (siehe `discharge`).
    if floor_wh > min_soc_wh {
        min_soc_wh = floor_wh;
    }
    let soc_available = py_max(soc_wh - min_soc_wh, 0.0);
    let raw_remaining = py_min(power_remaining, soc_available);
    raw_remaining * discharging_efficiency_at(fields, tables, storage, discharged_raw_wh + raw_remaining, scale)
}

/// Entlädt einen Speicher, um `request_dc_wh` (DC-Seite) zu liefern.
/// Rückgabe: `(delivered_dc_wh, losses_wh)`.
#[inline]
pub fn discharge(
    fields: &Arr2<f64>,
    tables: &Arr3<f64>,
    soc: &mut [f64],
    discharged_raw: &mut [f64],
    discharged_dc: &mut [f64],
    storage: usize,
    request_dc_wh: f64,
    slot_duration_h: f64,
    scale: f64,
    limit_factor: f64,
    floor_wh: f64,
) -> (f64, f64) {
    // `floor_wh`: gespeicherte Energie, bei der geplantes Entladen in diesem Slot stoppt (z. B. eine
    // Reserve); hebt nur den Mindestladestand an.
    let mut min_soc_wh = fields[(storage, F_MIN_SOC_PCT)] / 100.0 * fields[(storage, F_CAPACITY_WH)];
    if floor_wh > min_soc_wh {
        min_soc_wh = floor_wh;
    }
    let raw_available_wh = py_max(soc[storage] - min_soc_wh, 0.0);
    if raw_available_wh == 0.0 {
        // Ein gemessener Ladestand unter der Reserve darf durch Entladen nicht steigen.
        return (0.0, 0.0);
    }
    let already_wh = discharged_raw[storage];
    let mut efficiency = fields[(storage, F_DISCHARGING_EFFICIENCY)];
    let mut slot_cap_wh = discharge_slot_cap_wh(fields, tables, soc[storage], storage, slot_duration_h, scale);
    let ceiling_wh = limit_factor * fields[(storage, F_RATED_DISCHARGE_WH)] * scale;
    if ceiling_wh < slot_cap_wh {
        slot_cap_wh = ceiling_wh;
    }
    let mut raw_withdrawal_wh = slot_cap_wh - already_wh;
    if raw_withdrawal_wh < 0.0 {
        raw_withdrawal_wh = 0.0;
    }
    if raw_available_wh < raw_withdrawal_wh {
        raw_withdrawal_wh = raw_available_wh;
    }
    if fields[(storage, F_HAS_DISCHARGE_EFFICIENCY)] != 0.0 {
        // Wirkungsgrad bei der Slotleistung: bisher Entladenes plus diese Anforderung
        // (mit dem festen Wirkungsgrad geschätzt), begrenzt auf die mögliche Entnahme.
        let mut raw_estimate_wh = request_dc_wh / efficiency;
        if raw_estimate_wh > raw_withdrawal_wh {
            raw_estimate_wh = raw_withdrawal_wh;
        }
        let index = ((already_wh + raw_estimate_wh) / scale * fields[(storage, F_DISCHARGE_INDEX_PER_WH)] + 0.5) as i64;
        efficiency = table_top_capped(tables, storage, T_DISCHARGE_EFFICIENCY, index);
    }
    let max_deliverable_wh = raw_withdrawal_wh * efficiency;
    let delivered_wh = py_min(request_dc_wh, max_deliverable_wh);
    let raw_used_wh = delivered_wh / efficiency;
    let new_soc = soc[storage] - raw_used_wh;
    soc[storage] = py_max(new_soc, min_soc_wh);
    discharged_raw[storage] = already_wh + raw_used_wh;
    discharged_dc[storage] += delivered_wh;
    (delivered_wh, raw_used_wh - delivered_wh)
}

/// Lädt einen Speicher mit einer Rohenergie (`by_factor = false`) oder mit einer Ladestufe.
/// Rückgabe: `(stored_wh, losses_wh)`.
#[inline]
pub fn charge(
    fields: &Arr2<f64>,
    tables: &Arr3<f64>,
    rates: &Arr2<f64>,
    soc: &mut [f64],
    charged_raw: &mut [f64],
    charged_stored: &mut [f64],
    charge_cap_raw: &[f64],
    storage: usize,
    request_wh: f64,
    factor: f64,
    by_factor: bool,
    slot_duration_h: f64,
    scale: f64,
) -> (f64, f64) {
    let soc_wh = soc[storage];
    let already_wh = charged_raw[storage];
    let max_per_slot_wh =
        py_max(py_min(fields[(storage, F_MAX_CHARGE_W)] * slot_duration_h * scale, charge_cap_raw[storage]) - already_wh, 0.0);
    let mut efficiency = fields[(storage, F_CHARGING_EFFICIENCY)];
    let has_soc_limit = fields[(storage, F_HAS_CHARGE_LIMIT)] != 0.0;
    let mut soc_limit_raw_wh = 0.0;
    if has_soc_limit {
        let index = (soc_wh * fields[(storage, F_SOC_INDEX_PER_WH)] + 0.5) as i64;
        soc_limit_raw_wh = table_entry(tables, storage, T_CHARGE_LIMIT_WH, index) * scale - already_wh;
        if soc_limit_raw_wh < 0.0 {
            soc_limit_raw_wh = 0.0;
        }
    }
    if fields[(storage, F_HAS_CHARGE_EFFICIENCY)] != 0.0 {
        // Wirkungsgrad bei der Slotleistung: bisher Geladenes plus die gewünschte Energie.
        let mut intended_wh = if by_factor { max_per_slot_wh * factor } else { request_wh };
        if intended_wh > max_per_slot_wh {
            intended_wh = max_per_slot_wh;
        }
        if has_soc_limit && soc_limit_raw_wh < intended_wh {
            intended_wh = soc_limit_raw_wh;
        }
        if intended_wh < 0.0 {
            intended_wh = 0.0;
        }
        let index = ((already_wh + intended_wh) / scale * fields[(storage, F_CHARGE_INDEX_PER_WH)] + 0.5) as i64;
        efficiency = table_top_capped(tables, storage, T_CHARGE_EFFICIENCY, index);
    }

    let max_soc_wh = fields[(storage, F_MAX_SOC_PCT)] / 100.0 * fields[(storage, F_CAPACITY_WH)];
    let raw_charge_wh = py_max(max_soc_wh - soc_wh, 0.0) / efficiency;
    let mut raw_request_wh;
    if !by_factor {
        raw_request_wh = request_wh;
    } else {
        raw_request_wh = max_per_slot_wh * factor;
        if fields[(storage, F_IS_VEHICLE)] != 0.0 {
            // Das E-Auto beendet das Laden, wenn es voll ist, auch mitten im Slot.
            if raw_charge_wh <= 0.0 {
                return (0.0, 0.0);
            }
        } else if raw_request_wh > raw_charge_wh {
            // Auf die Stufen unter der angeforderten ausweichen, höchste zuerst.
            let requested = factor;
            for &level in rates.row(storage) {
                if level < 0.0 {
                    break;
                }
                if level >= requested {
                    continue;
                }
                raw_request_wh = max_per_slot_wh * level;
                if raw_request_wh <= raw_charge_wh {
                    break;
                }
            }
            if raw_request_wh > raw_charge_wh {
                return (0.0, 0.0);
            }
        }
    }

    let mut max_raw_wh = py_min(raw_charge_wh, max_per_slot_wh);
    if has_soc_limit && soc_limit_raw_wh < max_raw_wh {
        max_raw_wh = soc_limit_raw_wh;
    }
    let raw_input_wh = if raw_request_wh < max_raw_wh { raw_request_wh } else { max_raw_wh };
    let stored_wh = raw_input_wh * efficiency;
    soc[storage] = soc_wh + stored_wh;
    charged_raw[storage] = already_wh + raw_input_wh;
    charged_stored[storage] += stored_wh;
    (stored_wh, raw_input_wh - stored_wh)
}
