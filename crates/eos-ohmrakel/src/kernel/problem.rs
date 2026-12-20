//! Planungsaufgabe und Plan (Port von `optimization/kernel/problem.py`).
use std::sync::OnceLock;

use crate::arr::{Arr2, Arr3};
use crate::devices::appliance::{ApplianceParams, pack_appliances};
use crate::devices::inverter::{InverterParams, pack_inverters};
use crate::devices::storage::{
    F_CAPACITY_WH, F_INITIAL_SOC_PCT, StorageParams, TABLE_POINTS, dense_curve, levels_with_steps, pack_discharge_floors, pack_storages,
};
use crate::devices::thermal::ThermalParams;
use crate::kernel::selfconsumption::load_table;

/// Meldung, wenn ein Problem Wärmegeräte enthält.
/// Mehr Stufen aus `charge_power_step_w` lehnt der Port ab (Speicher und Rechenzeit).
pub const MAX_CHARGE_STEPS: f64 = 100_000.0;

/// Grenzen des Netzanschlusses; `None` heißt unbegrenzt.
/// Die Einspeisegrenze ist physikalisch (Abregelung), die Bezugsgrenze nur eine Meldung.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridConnection {
    pub import_limit_w: Option<f64>,
    pub export_limit_w: Option<f64>,
}

/// Flache Felder des Kerns (`kernel_arrays()` im Original).
#[derive(Clone, Debug)]
pub struct KernelArrays {
    pub constants: Vec<f64>,
    pub storage_fields: Arr2<f64>,
    pub storage_tables: Arr3<f64>,
    pub storage_rates: Arr2<f64>,
    pub storage_available: Arr2<f64>,
    /// Entladeuntergrenze je Speicher und Slot [Wh] (`storage_floor`, neu mit der Reserve).
    pub storage_floor: Arr2<f64>,
    pub inverter_fields: Arr2<f64>,
    pub curve_x: Arr3<f64>,
    pub curve_y: Arr3<f64>,
    pub run_energy: Arr2<f64>,
    pub run_slots: Vec<i64>,
    pub pinned: Arr2<f64>,
    pub load_axis: &'static [f64],
    pub load_levels: &'static [f64],
    pub load_values: &'static Arr2<f64>,
    pub initial_soc_wh: Vec<f64>,
}

/// Einmal gebaute Kernfelder. Ein Klon beginnt leer, damit `clone()` mit geänderten Feldern
/// (wie `dataclasses.replace`) nie veraltete Felder erbt.
#[derive(Debug, Default)]
pub struct KernelCache(OnceLock<KernelArrays>);

impl Clone for KernelCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Vorgaben einer Planungsaufgabe. Anlegen mit `PlanningProblem { …, ..Default::default() }.validated()?`
/// (`validated` entspricht `__post_init__`). Nach dem ersten `kernel_arrays()` die Felder nicht
/// mehr am selben Objekt ändern, sondern an einem Klon.
#[derive(Clone, Debug)]
pub struct PlanningProblem {
    pub slot_duration_h: f64,
    pub pv_wh: Vec<f64>,
    pub load_wh: Vec<f64>,
    pub import_price_per_wh: Vec<f64>,
    pub feed_in_tariff_per_wh: Vec<f64>,
    pub batteries: Vec<StorageParams>,
    pub vehicles: Vec<StorageParams>,
    pub inverters: Vec<InverterParams>,
    pub appliances: Vec<ApplianceParams>,
    /// Läufe je Gerät; leer bedeutet je 1 (setzt `validated`).
    pub appliance_cycles: Vec<usize>,
    /// Wärmegeräte (Wärmepumpen mit Raummodell); die Wärmepläne folgen dieser Reihenfolge.
    pub thermal: Vec<ThermalParams>,
    pub grid: GridConnection,
    pub first_slot_fraction: f64,
    pub direct_marketing: bool,
    pub tail_pv_wh: Vec<f64>,
    pub tail_load_wh: Vec<f64>,
    pub tail_import_price_per_wh: Vec<f64>,
    pub tail_feed_in_tariff_per_wh: Vec<f64>,
    /// Teil von `load_wh`, der die Reserven der Akkus als Aufschlag auf die Lastprognose trägt (EOS #1761,
    /// `reserve_mode = "load_margin"`) [Wh]; leer ohne solchen Akku. Der Plan sorgt dafür vor wie für die übrige Last,
    /// der Endwert lässt ihn weg (wie der Nachlauf).
    pub load_margin_wh: Vec<f64>,
    pub kernel_cache: KernelCache,
}

impl Default for PlanningProblem {
    fn default() -> Self {
        Self {
            slot_duration_h: 0.0,
            pv_wh: Vec::new(),
            load_wh: Vec::new(),
            import_price_per_wh: Vec::new(),
            feed_in_tariff_per_wh: Vec::new(),
            batteries: Vec::new(),
            vehicles: Vec::new(),
            inverters: Vec::new(),
            appliances: Vec::new(),
            appliance_cycles: Vec::new(),
            thermal: Vec::new(),
            grid: GridConnection::default(),
            first_slot_fraction: 1.0,
            direct_marketing: false,
            tail_pv_wh: Vec::new(),
            tail_load_wh: Vec::new(),
            tail_import_price_per_wh: Vec::new(),
            tail_feed_in_tariff_per_wh: Vec::new(),
            load_margin_wh: Vec::new(),
            kernel_cache: KernelCache::default(),
        }
    }
}

impl PlanningProblem {
    /// Prüfungen und Vorgabewerte von `__post_init__`; lehnt Wärmegeräte ab.
    pub fn validated(mut self) -> Result<Self, String> {
        let slots = self.pv_wh.len();
        for (name, series) in [
            ("load_wh", &self.load_wh),
            ("import_price_per_wh", &self.import_price_per_wh),
            ("feed_in_tariff_per_wh", &self.feed_in_tariff_per_wh),
        ] {
            if series.len() != slots {
                return Err(format!("{name} must have {slots} values like pv_wh."));
            }
        }
        let tail = self.tail_pv_wh.len();
        if self.tail_load_wh.len() != tail || self.tail_import_price_per_wh.len() != tail || self.tail_feed_in_tariff_per_wh.len() != tail {
            return Err("The four tail series must have equal length.".to_string());
        }
        // EOS #1761 (`problem.py` `__post_init__`): leer oder so lang wie `pv_wh`, nie negativ (NaN fällt erst in
        // `check_supported` auf, wie bei den übrigen Reihen).
        if !self.load_margin_wh.is_empty() && self.load_margin_wh.len() != slots {
            return Err(format!("load_margin_wh must be empty or have {slots} values like pv_wh."));
        }
        if self.load_margin_wh.iter().any(|value| *value < 0.0) {
            return Err("load_margin_wh must not be negative.".to_string());
        }
        // NaN gilt wie im Original als ungültig.
        if self.slot_duration_h.is_nan() || self.slot_duration_h <= 0.0 {
            return Err("slot_duration_h must be positive.".to_string());
        }
        if !(self.first_slot_fraction > 0.0 && self.first_slot_fraction <= 1.0) {
            return Err(format!("first_slot_fraction must be in (0, 1], got {}.", self.first_slot_fraction));
        }
        if self.inverters.is_empty() {
            return Err("At least one inverter is required.".to_string());
        }
        let mut attached: Vec<usize> = self.inverters.iter().filter_map(|i| i.battery_index).collect();
        attached.sort_unstable();
        if !attached.iter().copied().eq(0..self.batteries.len()) {
            return Err("Each battery needs exactly one inverter that refers to its index.".to_string());
        }
        if self.vehicles.iter().any(|vehicle| !vehicle.is_vehicle) {
            return Err("Vehicles must be storages with is_vehicle=True.".to_string());
        }
        if self.appliance_cycles.is_empty() {
            self.appliance_cycles = vec![1; self.appliances.len()];
        }
        if self.appliance_cycles.len() != self.appliances.len() {
            return Err("appliance_cycles needs one entry per appliance.".to_string());
        }
        for unit in &self.thermal {
            if unit.slots() != slots {
                return Err(format!("A thermal device covers {} slots, the problem has {slots}.", unit.slots()));
            }
        }
        self.kernel_cache = KernelCache::default();
        Ok(self)
    }

    /// Lehnt Aufgaben ab, die im Rust-Port zu Inf oder NaN führen könnten. Einmal am öffentlichen
    /// Einstieg aufrufen, nach `validated` und vor `kernel_arrays()`; der Kern selbst ruft sie nicht auf.
    ///
    /// **Bewusst strenger als Python:** numba meldet eine Teilung durch null (`ZeroDivisionError`)
    /// erst, wenn der Wert gebraucht wird, und NaN gar nicht. Rust würde still weiterrechnen.
    /// Deshalb gilt eine Ablehnung auch dann, wenn ein Plan den Wert nie braucht.
    ///
    /// Geprüft wird, was in einem Nenner stehen kann:
    /// - Laden (Akku, E-Auto) und Entladen (nur Akku): die Werte der dichten Kurve, sonst der feste
    ///   Wert. Der feste Entladewert zählt immer (`discharge` schätzt damit auch bei einer Kurve).
    /// - DC→AC bei Wechselrichtern mit Akku: alle Kurvenpunkte, sonst der feste Wert.
    /// - AC→DC ebenso, aber nur bei einem festen Wert über 0: 0 oder weniger schaltet das Netzladen ab.
    /// - Haben mehrere Akkus verschiedene Kurven, rechnet `combine_batteries` mit den festen Werten
    ///   aller Geräte; dann zählen auch diese.
    /// - Wechselrichterkurven brauchen streng steigende x-Werte (`solve_ac_*` teilt durch `x1 - x0`).
    ///   Speicherkurven dürfen x-Werte doppelt enthalten (`dense_curve` teilt nie durch 0), aber nicht
    ///   fallen: Dafür ist `np.interp` nicht definiert.
    ///
    /// Erlaubt bleiben z. B. Leistung oder Kapazität 0 und unbegrenzte Netzgrenzen.
    pub fn check_supported(&self) -> Result<(), String> {
        require_finite("slot_duration_h", &[self.slot_duration_h])?;
        for (name, series) in [
            ("pv_wh", &self.pv_wh),
            ("load_wh", &self.load_wh),
            ("import_price_per_wh", &self.import_price_per_wh),
            ("feed_in_tariff_per_wh", &self.feed_in_tariff_per_wh),
            ("tail_pv_wh", &self.tail_pv_wh),
            ("tail_load_wh", &self.tail_load_wh),
            ("tail_import_price_per_wh", &self.tail_import_price_per_wh),
            ("tail_feed_in_tariff_per_wh", &self.tail_feed_in_tariff_per_wh),
            ("load_margin_wh", &self.load_margin_wh),
        ] {
            require_finite(name, series)?;
        }
        for (index, appliance) in self.appliances.iter().enumerate() {
            require_finite(&format!("appliances[{index}].run_energy_wh"), &appliance.run_energy_wh)?;
            if let Some(load) = &appliance.pinned_load_wh {
                require_finite(&format!("appliances[{index}].pinned_load_wh"), load)?;
            }
        }

        let first = self.batteries.first();
        let charge_combined =
            self.batteries.iter().any(|b| Some(&b.charging_efficiency_curve) != first.map(|f| &f.charging_efficiency_curve));
        for (index, battery) in self.batteries.iter().enumerate() {
            check_storage(&format!("batteries[{index}]"), battery, charge_combined)?;
        }
        for (index, vehicle) in self.vehicles.iter().enumerate() {
            check_storage(&format!("vehicles[{index}]"), vehicle, false)?;
        }
        // Bis 097d796a lehnte der Port Spitzen kappen mit Netzladen über einen Wechselrichter mit 0 W und
        // AC→DC-Kurve ab (Python überschritt dort die Bezugsgrenze). Seit dem Fix e6e56592 rechnet die Kappung
        // wie das Laden mit dem letzten Kurvenpunkt; der Port folgt 1:1 und lässt den Fall zu.

        // Nur Wechselrichter mit Akku wandeln über ihren Wirkungsgrad um.
        let units: Vec<&InverterParams> = self.inverters.iter().filter(|unit| unit.battery_index.is_some()).collect();
        let to_ac_combined = units.iter().any(|u| u.dc_to_ac_efficiency_curve != units[0].dc_to_ac_efficiency_curve);
        for (index, inverter) in self.inverters.iter().enumerate() {
            let name = format!("inverters[{index}]");
            require_finite(&format!("{name}.max_power_w"), &[inverter.max_power_w])?;
            if inverter.battery_index.is_none() {
                continue;
            }
            // Eine leere Kurve zählt wie keine (0 Punkte).
            let curve = inverter.dc_to_ac_efficiency_curve.as_deref().filter(|curve| !curve.is_empty());
            if curve.is_none() || to_ac_combined {
                require_efficiency(&format!("{name}.dc_to_ac_efficiency"), inverter.dc_to_ac_efficiency)?;
            }
            check_inverter_curve(&format!("{name}.dc_to_ac_efficiency_curve"), curve)?;
            require_finite(&format!("{name}.ac_to_dc_efficiency"), &[inverter.ac_to_dc_efficiency])?;
            if inverter.ac_to_dc_efficiency > 0.0 {
                check_inverter_curve(&format!("{name}.ac_to_dc_efficiency_curve"), inverter.ac_to_dc_efficiency_curve.as_deref())?;
            }
        }
        Ok(())
    }

    /// Ob beide Aufgaben dieselben Daten haben: alle Felder außer `kernel_cache` (daraus abgeleitet).
    /// Das Struct wird ohne `..` zerlegt, damit ein neues Feld hier schon beim Übersetzen auffällt.
    pub fn same_data(&self, other: &Self) -> bool {
        let Self {
            slot_duration_h,
            pv_wh,
            load_wh,
            import_price_per_wh,
            feed_in_tariff_per_wh,
            batteries,
            vehicles,
            inverters,
            appliances,
            appliance_cycles,
            thermal,
            grid,
            first_slot_fraction,
            direct_marketing,
            tail_pv_wh,
            tail_load_wh,
            tail_import_price_per_wh,
            tail_feed_in_tariff_per_wh,
            load_margin_wh,
            kernel_cache: _,
        } = self;
        same(slot_duration_h, &other.slot_duration_h)
            && same(pv_wh, &other.pv_wh)
            && same(load_wh, &other.load_wh)
            && same(import_price_per_wh, &other.import_price_per_wh)
            && same(feed_in_tariff_per_wh, &other.feed_in_tariff_per_wh)
            && same(batteries, &other.batteries)
            && same(vehicles, &other.vehicles)
            && same(inverters, &other.inverters)
            && same(appliances, &other.appliances)
            && same(appliance_cycles, &other.appliance_cycles)
            && same(thermal, &other.thermal)
            && same(grid, &other.grid)
            && same(first_slot_fraction, &other.first_slot_fraction)
            && same(direct_marketing, &other.direct_marketing)
            && same(tail_pv_wh, &other.tail_pv_wh)
            && same(tail_load_wh, &other.tail_load_wh)
            && same(tail_import_price_per_wh, &other.tail_import_price_per_wh)
            && same(tail_feed_in_tariff_per_wh, &other.tail_feed_in_tariff_per_wh)
            && same(load_margin_wh, &other.load_margin_wh)
    }

    /// Anzahl der Slots des Horizonts.
    pub fn slots(&self) -> usize {
        self.pv_wh.len()
    }

    /// Flache Felder des Kerns (einmal gebaut).
    pub fn kernel_arrays(&self) -> &KernelArrays {
        self.kernel_cache.0.get_or_init(|| self.build_kernel_arrays())
    }

    fn build_kernel_arrays(&self) -> KernelArrays {
        let mut storages: Vec<StorageParams> = self.batteries.iter().chain(&self.vehicles).cloned().collect();
        if self.grid.import_limit_w.is_some() {
            // Ein Akku, der eine Stufe nicht aufnehmen kann, fällt auf die nächstkleinere einstellbare zurück.
            for battery in &mut storages[..self.batteries.len()] {
                battery.charge_rates = levels_with_steps(battery);
            }
        }
        let (fields, tables, rates, available) = pack_storages(&storages, self.slot_duration_h, self.slots());
        let (inverter_fields, curve_x, curve_y) = pack_inverters(&self.inverters);
        let (run_energy, run_slots, pinned) = pack_appliances(&self.appliances, self.slots());
        let (load_axis, load_levels, load_values) = load_table();
        let constants = vec![
            self.slot_duration_h,
            self.first_slot_fraction,
            if self.direct_marketing { 1.0 } else { 0.0 },
            self.grid.import_limit_w.unwrap_or(f64::NAN),
            self.grid.export_limit_w.unwrap_or(f64::NAN),
        ];
        // Nicht an der Obergrenze gekappt: ein Akku darüber, etwa nach einer Vollladung, behält die Energie. Die
        // Obergrenze sperrt nur weiteres Laden (EOS d461b80d `problem.py`).
        let initial_soc_wh =
            (0..storages.len()).map(|storage| fields[(storage, F_INITIAL_SOC_PCT)] / 100.0 * fields[(storage, F_CAPACITY_WH)]).collect();
        KernelArrays {
            constants,
            storage_fields: fields,
            storage_tables: tables,
            storage_rates: rates,
            storage_available: available,
            storage_floor: pack_discharge_floors(&storages, self.slots()),
            inverter_fields,
            curve_x,
            curve_y,
            run_energy,
            run_slots,
            pinned,
            load_axis,
            load_levels,
            load_values,
            initial_soc_wh,
        }
    }
}

/// Gleichheit, bei der NaN gleich NaN ist (`check_supported` lässt NaN dort zu, wo es nie rechnet). Der Text
/// entsteht nur bei `!=`; er gibt jede Zahl eindeutig wieder.
fn same<T: PartialEq + std::fmt::Debug>(a: &T, b: &T) -> bool {
    a == b || format!("{a:?}") == format!("{b:?}")
}

/// Fehler beim ersten nicht endlichen Wert (NaN oder unendlich).
fn require_finite(name: &str, values: &[f64]) -> Result<(), String> {
    match values.iter().position(|value| !value.is_finite()) {
        Some(index) => Err(format!("{name}: Wert {} an Stelle {index} ist nicht endlich.", values[index])),
        None => Ok(()),
    }
}

/// Fehler, wenn ein Wirkungsgrad, der im Nenner steht, nicht endlich oder nicht größer als 0 ist.
fn require_efficiency(name: &str, value: f64) -> Result<(), String> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(format!("{name}: Wirkungsgrad {value} wird nicht unterstützt (muss endlich und größer als 0 sein)."))
    }
}

/// Prüft die Zahlen, Tabellen und Kurven eines Speichers. `charge_combined`: Auch der feste
/// Ladewirkungsgrad zählt, weil die Akkus verschiedene Kurven haben.
fn check_storage(name: &str, storage: &StorageParams, charge_combined: bool) -> Result<(), String> {
    for (field, value) in [
        ("capacity_wh", storage.capacity_wh),
        ("initial_soc_pct", storage.initial_soc_pct),
        ("min_soc_pct", storage.min_soc_pct),
        ("max_soc_pct", storage.max_soc_pct),
        ("max_charge_power_w", storage.max_charge_power_w),
        ("max_discharge_power_w", storage.max_discharge_power_w),
        ("lcos_per_kwh", storage.lcos_per_kwh),
    ] {
        require_finite(&format!("{name}.{field}"), &[value])?;
    }
    require_finite(&format!("{name}.charge_rates"), &storage.charge_rates)?;
    if let Some(step_w) = storage.charge_power_step_w {
        require_finite(&format!("{name}.charge_power_step_w"), &[step_w])?;
        let highest = storage.charge_rates.iter().copied().fold(0.0, f64::max);
        if step_w <= 0.0 {
            return Err(format!("{name}.charge_power_step_w: Wert {step_w} muss größer als 0 sein."));
        }
        if highest * storage.max_charge_power_w / step_w > MAX_CHARGE_STEPS {
            return Err(format!("{name}.charge_power_step_w: Wert {step_w} ergibt mehr als {MAX_CHARGE_STEPS} Stufen."));
        }
    }
    for (field, table) in [
        ("charge_power_limit_w_by_soc", &storage.charge_power_limit_w_by_soc),
        ("discharge_power_limit_w_by_soc", &storage.discharge_power_limit_w_by_soc),
    ] {
        let Some(table) = table else { continue };
        if table.len() != TABLE_POINTS {
            return Err(format!("{name}.{field}: {} Werte statt {TABLE_POINTS}.", table.len()));
        }
        require_finite(&format!("{name}.{field}"), table)?;
    }
    if storage.charging_efficiency_curve.is_none() || charge_combined {
        require_efficiency(&format!("{name}.charging_efficiency"), storage.charging_efficiency)?;
    }
    check_storage_curve(&format!("{name}.charging_efficiency_curve"), storage.charging_efficiency_curve.as_deref(), true)?;
    // Ein E-Auto entlädt nie; seine Entladekurve wird nur gepackt, nicht benutzt.
    if !storage.is_vehicle {
        require_efficiency(&format!("{name}.discharging_efficiency"), storage.discharging_efficiency)?;
    }
    check_storage_curve(
        &format!("{name}.discharging_efficiency_curve"),
        storage.discharging_efficiency_curve.as_deref(),
        !storage.is_vehicle,
    )
}

/// Prüft die Stützpunkte einer Speicherkurve und, wenn sie benutzt wird, jeden Wert der dichten Kurve.
fn check_storage_curve(name: &str, curve: Option<&[(f64, f64)]>, used: bool) -> Result<(), String> {
    let Some(curve) = curve else { return Ok(()) };
    if curve.is_empty() {
        return Err(format!("{name}: Die Kurve hat keine Punkte."));
    }
    check_points_finite(name, curve)?;
    if let Some(index) = curve.windows(2).position(|pair| pair[1].0 < pair[0].0) {
        return Err(format!("{name}: x-Wert fällt an Punkt {} ({} nach {}).", index + 1, curve[index + 1].0, curve[index].0));
    }
    if used {
        for (percent, value) in dense_curve(curve).into_iter().enumerate() {
            require_efficiency(&format!("{name} bei {percent} %"), value)?;
        }
    }
    Ok(())
}

/// Prüft eine Wechselrichterkurve: Wirkungsgrade größer als 0 und streng steigende x-Werte.
fn check_inverter_curve(name: &str, curve: Option<&[(f64, f64)]>) -> Result<(), String> {
    let Some(curve) = curve else { return Ok(()) };
    check_points_finite(name, curve)?;
    for (index, &(_, efficiency)) in curve.iter().enumerate() {
        require_efficiency(&format!("{name}[{index}]"), efficiency)?;
    }
    match curve.windows(2).position(|pair| pair[1].0 <= pair[0].0) {
        Some(index) => {
            Err(format!("{name}: x-Werte müssen streng steigen, Punkt {} hat {} nach {}.", index + 1, curve[index + 1].0, curve[index].0))
        }
        None => Ok(()),
    }
}

fn check_points_finite(name: &str, curve: &[(f64, f64)]) -> Result<(), String> {
    match curve.iter().position(|point| !point.0.is_finite() || !point.1.is_finite()) {
        Some(index) => Err(format!("{name}: Punkt {index} {:?} ist nicht endlich.", curve[index])),
        None => Ok(()),
    }
}

/// Entscheidungen eines Plans: ein Wert je Gerät und Slot (Form jeweils `(Geräte, Slots)`).
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Netzladestufe je Akku als Anteil der Nennladeleistung.
    pub battery_grid_charge: Arr2<f64>,
    /// Entladeobergrenze je Akku als Anteil der Nennentladeleistung, 0 sperrt.
    pub battery_discharge_limit: Arr2<f64>,
    /// 1, wo der Akku aus PV-Überschuss laden darf, sonst 0; dazwischen die PV-Obergrenze (#1692).
    pub battery_pv_charge: Arr2<f64>,
    /// Exportstufe je Akku (nur Direktvermarktung).
    pub battery_export: Arr2<f64>,
    /// Ladestufe je E-Auto.
    pub vehicle_charge: Arr2<f64>,
    /// Startslot je Gerätelauf (-1 = nicht laufen), Form `(Geräte, Läufe)`.
    pub appliance_starts: Arr2<i64>,
    /// Wärmeleistung je Wärmegerät und Slot [W], Form `(Geräte, Slots)`; ohne Wärmegeräte leer.
    pub thermal_heat_w: Arr2<f64>,
}

impl Plan {
    /// Akkus dürfen entladen und aus PV laden, sonst nichts.
    pub fn idle(problem: &PlanningProblem) -> Self {
        let batteries = problem.batteries.len();
        let slots = problem.slots();
        let cycles = problem.appliance_cycles.iter().copied().max().unwrap_or(1);
        Self {
            battery_grid_charge: Arr2::filled(batteries, slots, 0.0),
            battery_discharge_limit: Arr2::filled(batteries, slots, 1.0),
            battery_pv_charge: Arr2::filled(batteries, slots, 1.0),
            battery_export: Arr2::filled(batteries, slots, 0.0),
            vehicle_charge: Arr2::filled(problem.vehicles.len(), slots, 0.0),
            appliance_starts: Arr2::filled(problem.appliances.len(), cycles, -1),
            thermal_heat_w: Arr2::filled(problem.thermal.len(), slots, 0.0),
        }
    }

    /// Fehler, wenn der Plan nicht zum Problem passt.
    pub fn validate(&self, problem: &PlanningProblem) -> Result<(), String> {
        let batteries = problem.batteries.len();
        let slots = problem.slots();
        for (name, array, rows) in [
            ("battery_grid_charge", &self.battery_grid_charge, batteries),
            ("battery_discharge_limit", &self.battery_discharge_limit, batteries),
            ("battery_pv_charge", &self.battery_pv_charge, batteries),
            ("battery_export", &self.battery_export, batteries),
            ("vehicle_charge", &self.vehicle_charge, problem.vehicles.len()),
        ] {
            if (array.rows, array.cols) != (rows, slots) {
                return Err(format!("{name} has shape ({}, {}), expected ({rows}, {slots}).", array.rows, array.cols));
            }
        }
        if self.appliance_starts.rows != problem.appliances.len() {
            return Err("appliance_starts needs one row per appliance.".to_string());
        }
        // Eine Spalte je Lauf: sonst greift die Reparatur ins Leere.
        for (index, cycles) in problem.appliance_cycles.iter().enumerate() {
            if self.appliance_starts.cols < *cycles {
                return Err(format!("appliance_starts needs {cycles} columns for appliance {index}, has {}.", self.appliance_starts.cols));
            }
        }
        let heat = (self.thermal_heat_w.rows, self.thermal_heat_w.cols);
        if !problem.thermal.is_empty() {
            if heat != (problem.thermal.len(), slots) {
                return Err(format!("thermal_heat_w has shape ({}, {}), expected ({}, {slots}).", heat.0, heat.1, problem.thermal.len()));
            }
        } else if !self.thermal_heat_w.data.is_empty() {
            return Err("thermal_heat_w must be empty without thermal devices.".to_string());
        }
        Ok(())
    }
}
