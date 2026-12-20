//! Liest die aus Python aufgenommenen Prüfdaten (`rust/dump_fixtures.py`) in die Datentypen des Ports.
//!
//! Kommazahlen stehen als Text in Python-`repr` (dazu `NaN`, `Infinity`, `-Infinity`), damit kein JSON-Leser
//! etwas rundet. Fehlende und unbekannte Felder sind Fehler; es gibt keine Standardwerte. Ausnahme: die
//! Felder des OHM-Nachzugs (`full_charge_hold_slots`, `hold_slots`, `defrost_*`) nehmen `get_or` mit ihrem
//! Python-Standard an, damit auch Aufnahmen ohne sie lesbar bleiben.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::arr::{Arr2, Arr3};
use crate::devices::appliance::ApplianceParams;
use crate::devices::inverter::InverterParams;
use crate::devices::storage::StorageParams;
use crate::devices::thermal::ThermalParams;
use crate::kernel::problem::{GridConnection, Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, ThermalResult};
use crate::objective::{
    FullChargeTarget, ObjectiveBreakdown, ObjectiveSettings, ReserveTargets, TerminalValueMode, TerminalValueSettings,
    ThermalObjectiveSettings, VehicleTarget,
};
use crate::search::actions::ActionTable;
use crate::search::search::DeviceRef;
use crate::search::settings::{ApplianceSchedule, SearchSettings, SearchSpace};
use crate::softreserve::{SoftOccurrence, SoftReserve};
use crate::terminalvalue::ValueCurve;

pub mod parity;

pub type Res<T> = Result<T, String>;

/// Ein JSON-Objekt, das mitzählt, welche Felder gelesen wurden.
pub struct Obj<'a> {
    path: String,
    map: &'a Map<String, Value>,
    used: RefCell<BTreeSet<&'a str>>,
}

impl<'a> Obj<'a> {
    pub fn new(value: &'a Value, path: &str) -> Res<Self> {
        let map = value.as_object().ok_or_else(|| format!("{path}: Objekt erwartet"))?;
        Ok(Self { path: path.to_string(), map, used: RefCell::new(BTreeSet::new()) })
    }

    /// Feld lesen (mit Fehler, wenn es fehlt) und mit `read` umwandeln.
    pub fn get<T>(&self, key: &str, read: impl Fn(&'a Value, &str) -> Res<T>) -> Res<T> {
        let path = format!("{}.{key}", self.path);
        let (name, value) = self.map.get_key_value(key).ok_or_else(|| format!("{path}: Feld fehlt"))?;
        self.used.borrow_mut().insert(name.as_str());
        read(value, &path)
    }

    /// Feld lesen, wenn es da ist; fehlt es, `default` nehmen. Nur für die neuen Felder des OHM-Nachzugs
    /// (ältere Aufnahmen haben sie nicht); andere unbekannte Felder lehnt [`Obj::finish`] weiterhin ab.
    pub fn get_or<T>(&self, key: &str, default: T, read: impl Fn(&'a Value, &str) -> Res<T>) -> Res<T> {
        let path = format!("{}.{key}", self.path);
        match self.map.get_key_value(key) {
            Some((name, value)) => {
                self.used.borrow_mut().insert(name.as_str());
                read(value, &path)
            }
            None => Ok(default),
        }
    }

    /// Fehler, wenn ein Feld nicht gelesen wurde (unbekanntes Feld).
    pub fn finish(&self) -> Res<()> {
        let used = self.used.borrow();
        let unknown: Vec<&str> = self.map.keys().map(String::as_str).filter(|k| !used.contains(k)).collect();
        if unknown.is_empty() { Ok(()) } else { Err(format!("{}: unbekannte Felder {unknown:?}", self.path)) }
    }
}

pub fn float(v: &Value, path: &str) -> Res<f64> {
    match v {
        Value::String(text) => match text.as_str() {
            "NaN" => Ok(f64::NAN),
            "Infinity" => Ok(f64::INFINITY),
            "-Infinity" => Ok(f64::NEG_INFINITY),
            other if other.ends_with(|c: char| c.is_ascii_digit()) => {
                let x: f64 = other.parse().map_err(|e| format!("{path}: {other:?}: {e}"))?;
                if x.is_finite() { Ok(x) } else { Err(format!("{path}: {other:?} ist nicht endlich")) }
            }
            other => Err(format!("{path}: keine Zahl: {other:?}")),
        },
        // Python-int in einem float-Feld; bis 2^53 verlustfrei.
        Value::Number(n) => match n.as_i64() {
            Some(i) if i.unsigned_abs() <= 1 << 53 => Ok(i as f64),
            _ => Err(format!("{path}: Kommazahl nicht als Text gespeichert: {n}")),
        },
        _ => Err(format!("{path}: Zahl erwartet")),
    }
}

pub fn int(v: &Value, path: &str) -> Res<i64> {
    v.as_i64().ok_or_else(|| format!("{path}: ganze Zahl erwartet"))
}

pub fn size(v: &Value, path: &str) -> Res<usize> {
    usize::try_from(int(v, path)?).map_err(|e| format!("{path}: {e}"))
}

pub fn boolean(v: &Value, path: &str) -> Res<bool> {
    v.as_bool().ok_or_else(|| format!("{path}: true/false erwartet"))
}

pub fn text(v: &Value, path: &str) -> Res<String> {
    Ok(v.as_str().ok_or_else(|| format!("{path}: Text erwartet"))?.to_string())
}

pub fn list<'a, T>(read: impl Fn(&'a Value, &str) -> Res<T>) -> impl Fn(&'a Value, &str) -> Res<Vec<T>> {
    move |v, path| {
        let items = v.as_array().ok_or_else(|| format!("{path}: Liste erwartet"))?;
        items.iter().enumerate().map(|(i, item)| read(item, &format!("{path}[{i}]"))).collect()
    }
}

pub fn option<'a, T>(read: impl Fn(&'a Value, &str) -> Res<T>) -> impl Fn(&'a Value, &str) -> Res<Option<T>> {
    move |v, path| if v.is_null() { Ok(None) } else { read(v, path).map(Some) }
}

pub fn floats(v: &Value, path: &str) -> Res<Vec<f64>> {
    list(float)(v, path)
}

fn pair(v: &Value, path: &str) -> Res<(f64, f64)> {
    match floats(v, path)?.as_slice() {
        [a, b] => Ok((*a, *b)),
        other => Err(format!("{path}: Paar erwartet, {} Werte gefunden", other.len())),
    }
}

/// `{"shape": [...], "data": [...]}` mit genau `dims` Dimensionen.
fn shaped<'a, T>(v: &'a Value, path: &str, dims: usize, read: impl Fn(&'a Value, &str) -> Res<T>) -> Res<(Vec<usize>, Vec<T>)> {
    let o = Obj::new(v, path)?;
    let shape = o.get("shape", list(size))?;
    let data = o.get("data", list(read))?;
    o.finish()?;
    if shape.len() != dims || shape.iter().product::<usize>() != data.len() {
        return Err(format!("{path}: Form {shape:?} passt nicht ({} Werte, {dims} Dimensionen erwartet)", data.len()));
    }
    Ok((shape, data))
}

pub fn arr2<'a, T>(read: impl Fn(&'a Value, &str) -> Res<T>) -> impl Fn(&'a Value, &str) -> Res<Arr2<T>> {
    move |v, path| {
        let (shape, data) = shaped(v, path, 2, &read)?;
        Ok(Arr2 { rows: shape[0], cols: shape[1], data })
    }
}

pub fn arr3(v: &Value, path: &str) -> Res<Arr3<f64>> {
    let (shape, data) = shaped(v, path, 3, float)?;
    Ok(Arr3 { dims: [shape[0], shape[1], shape[2]], data })
}

fn byte(v: &Value, path: &str) -> Res<u8> {
    u8::try_from(int(v, path)?).map_err(|e| format!("{path}: {e}"))
}

/// Liest alle genannten Felder in ein Struct; danach darf kein Feld übrig sein.
macro_rules! read_struct {
    ($name:ident, $ty:ty { $($field:ident : $read:expr),* $(,)? }) => {
        pub fn $name(v: &Value, path: &str) -> Res<$ty> {
            let o = Obj::new(v, path)?;
            $(let $field = o.get(stringify!($field), $read)?;)*
            o.finish()?;
            type Target = $ty;
            Ok(Target { $($field,)* })
        }
    };
    // Mit Standardwerten für die übrigen Felder (Nachzugsfelder, die ein eigener Leser setzt).
    ($name:ident, $ty:ty { $($field:ident : $read:expr),* $(,)? } rest default) => {
        pub fn $name(v: &Value, path: &str) -> Res<$ty> {
            let o = Obj::new(v, path)?;
            $(let $field = o.get(stringify!($field), $read)?;)*
            o.finish()?;
            type Target = $ty;
            Ok(Target { $($field,)* ..Default::default() })
        }
    };
}

/// Speicher- und Fahrzeugparameter; das letzte Feld ist ein Nachzugsfeld und nimmt `get_or`
/// (ältere Aufnahmen haben es nicht), daher ist der Leser handschriftlich wie `thermal_params`.
pub fn storage_params(v: &Value, path: &str) -> Res<StorageParams> {
    let o = Obj::new(v, path)?;
    let capacity_wh = o.get("capacity_wh", float)?;
    let initial_soc_pct = o.get("initial_soc_pct", float)?;
    let min_soc_pct = o.get("min_soc_pct", float)?;
    let max_soc_pct = o.get("max_soc_pct", float)?;
    let charging_efficiency = o.get("charging_efficiency", float)?;
    let discharging_efficiency = o.get("discharging_efficiency", float)?;
    let max_charge_power_w = o.get("max_charge_power_w", float)?;
    let max_discharge_power_w = o.get("max_discharge_power_w", float)?;
    let lcos_per_kwh = o.get("lcos_per_kwh", float)?;
    let charge_rates = o.get("charge_rates", floats)?;
    let peak_shaving = o.get("peak_shaving", boolean)?;
    let charge_power_step_w = o.get("charge_power_step_w", option(float))?;
    let charge_power_limit_w_by_soc = o.get("charge_power_limit_w_by_soc", option(floats))?;
    let discharge_power_limit_w_by_soc = o.get("discharge_power_limit_w_by_soc", option(floats))?;
    let charging_efficiency_curve = o.get("charging_efficiency_curve", option(list(pair)))?;
    let discharging_efficiency_curve = o.get("discharging_efficiency_curve", option(list(pair)))?;
    let is_vehicle = o.get("is_vehicle", boolean)?;
    let available = o.get("available", option(list(boolean)))?;
    let discharge_floor_pct = o.get("discharge_floor_pct", option(floats))?;
    // Nachzugsfeld (`storage.py`: 99-124 von 0974b4cc); ältere Aufnahmen haben es nicht.
    let full_charge_hold_slots = o.get_or("full_charge_hold_slots", 0, int)?;
    o.finish()?;
    Ok(StorageParams {
        capacity_wh,
        initial_soc_pct,
        min_soc_pct,
        max_soc_pct,
        charging_efficiency,
        discharging_efficiency,
        max_charge_power_w,
        max_discharge_power_w,
        lcos_per_kwh,
        charge_rates,
        peak_shaving,
        charge_power_step_w,
        charge_power_limit_w_by_soc,
        discharge_power_limit_w_by_soc,
        charging_efficiency_curve,
        discharging_efficiency_curve,
        is_vehicle,
        available,
        discharge_floor_pct,
        full_charge_hold_slots,
    })
}

read_struct!(
    inverter_params_ohne_neue,
    InverterParams {
        max_power_w: float,
        battery_index: option(size),
        dc_to_ac_efficiency: float,
        ac_to_dc_efficiency: float,
        dc_to_ac_efficiency_curve: option(list(pair)),
        ac_to_dc_efficiency_curve: option(list(pair)),
        max_ac_charge_power_w: option(float),
        ac_charge_limits_total_charge: boolean,
        dc_to_ac_efficiency_reference_load_fraction: float,
    }
);

/// Wechselrichter wie Python v0.4.2: `standby_power_w` (#1750) kennt der Kern noch nicht. Der Standardwert 0.0 ist die Ausgabe von
/// Python bei DVhub-Standardwerten und ändert nichts; ein anderer Wert wäre Kern-Logik, die fehlt, und wird abgelehnt.
pub fn inverter_params(v: &Value, path: &str) -> Res<InverterParams> {
    let v = ohne_vorgabe(v, path, "standby_power_w", |x| float(x, "").is_ok_and(|f| f == 0.0), "Standby des Wechselrichters (#1750)")?;
    inverter_params_ohne_neue(&v, path)
}

/// Gibt `v` ohne das Feld `key` zurück, wenn es fehlt oder den Standardwert hat; sonst Fehler (noch nicht portierte Funktion).
fn ohne_vorgabe(v: &Value, path: &str, key: &str, is_default: impl Fn(&Value) -> bool, was: &str) -> Res<Value> {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut()
        && let Some(x) = m.get(key)
    {
        if !is_default(x) {
            return Err(format!("{path}.{key}: {was} ist noch nicht portiert (EOS v0.4.2); nur der Standardwert ist gültig"));
        }
        m.remove(key);
    }
    Ok(v)
}

read_struct!(appliance_params, ApplianceParams { run_energy_wh: floats, pinned_load_wh: option(floats) });

read_struct!(grid_connection, GridConnection { import_limit_w: option(float), export_limit_w: option(float) });

fn thermal_params(v: &Value, path: &str) -> Res<ThermalParams> {
    let o = Obj::new(v, path)?;
    let initial_temperature_c = o.get("initial_temperature_c", floats)?;
    let initial_running = o.get("initial_running", boolean)?;
    let dynamics_a = o.get("dynamics_a", arr3)?;
    let dynamics_b = o.get("dynamics_b", arr2(float))?;
    let dynamics_e = o.get("dynamics_e", arr2(float))?;
    let outdoor_c = o.get("outdoor_c", floats)?;
    let slot_hours = o.get("slot_hours", floats)?;
    let comfort_min_c = o.get("comfort_min_c", floats)?;
    let comfort_max_c = o.get("comfort_max_c", floats)?;
    let protection_min_c = o.get("protection_min_c", floats)?;
    let operating_heat_w = o.get("operating_heat_w", arr2(float))?;
    let operating_electric_w = o.get("operating_electric_w", arr2(float))?;
    let operating_count = o.get("operating_count", list(size))?;
    let blocked = o.get("blocked", list(boolean))?;
    let fixed_power_w = o.get("fixed_power_w", floats)?;
    let running_auxiliary_power_w = o.get("running_auxiliary_power_w", float)?;
    let startup_energy_wh = o.get("startup_energy_wh", float)?;
    let startup_warmup_s = o.get("startup_warmup_s", float)?;
    let max_electric_power_w = o.get("max_electric_power_w", float)?;
    let capacity_wh_per_k = o.get("capacity_wh_per_k", floats)?;
    let reference_temperature_c = o.get("reference_temperature_c", floats)?;
    let reference_heat_w = o.get("reference_heat_w", float)?;
    let under_weight = o.get("under_weight", arr2(float))?;
    let name = o.get("name", text)?;
    // Neue Felder des OHM-Nachzugs (thermal.py 117-151 von 0974b4cc); ältere Aufnahmen haben sie nicht.
    let defrost_rate_per_hour = o.get_or("defrost_rate_per_hour", None, option(arr2(float)))?;
    let defrost_electric_w = o.get_or("defrost_electric_w", None, option(arr2(float)))?;
    let defrost_flags = o.get_or("defrost_flags", Vec::new(), list(text))?;
    o.finish()?;
    let slots = outdoor_c.len();
    let states = initial_temperature_c.len();
    // Formen wie `as_float` in `ThermalParams.__post_init__`.
    let shapes = [
        ("dynamics_a", dynamics_a.dims.to_vec(), vec![slots, states, states]),
        ("dynamics_b", vec![dynamics_b.rows, dynamics_b.cols], vec![slots, states]),
        ("dynamics_e", vec![dynamics_e.rows, dynamics_e.cols], vec![slots, states]),
        ("slot_hours", vec![slot_hours.len()], vec![slots]),
        ("comfort_min_c", vec![comfort_min_c.len()], vec![slots]),
        ("comfort_max_c", vec![comfort_max_c.len()], vec![slots]),
        ("protection_min_c", vec![protection_min_c.len()], vec![slots]),
        ("fixed_power_w", vec![fixed_power_w.len()], vec![slots]),
        ("capacity_wh_per_k", vec![capacity_wh_per_k.len()], vec![states]),
        ("reference_temperature_c", vec![reference_temperature_c.len()], vec![states]),
        ("under_weight", vec![under_weight.rows, under_weight.cols], vec![slots, 3]),
        ("operating_electric_w", vec![operating_electric_w.rows, operating_electric_w.cols], vec![slots, operating_heat_w.cols]),
        ("operating_heat_w", vec![operating_heat_w.rows], vec![slots]),
    ];
    for (field, got, want) in shapes {
        if got != want {
            return Err(format!("{path}: {field} has shape {got:?}, expected {want:?}."));
        }
    }
    ThermalParams {
        initial_temperature_c,
        initial_running,
        dynamics_a,
        dynamics_b,
        dynamics_e,
        outdoor_c,
        slot_hours,
        comfort_min_c,
        comfort_max_c,
        protection_min_c,
        operating_heat_w,
        operating_electric_w,
        operating_count,
        blocked,
        fixed_power_w,
        running_auxiliary_power_w,
        startup_energy_wh,
        startup_warmup_s,
        max_electric_power_w,
        capacity_wh_per_k,
        reference_temperature_c,
        reference_heat_w,
        under_weight,
        name,
        defrost_rate_per_hour,
        defrost_electric_w,
        defrost_flags,
    }
    .validated()
    .map_err(|e| format!("{path}: {e}"))
}

/// Die Planungsfelder; `kernel_cache` steht nicht in der Aufnahme (Python baut ihn in `__post_init__`).
pub fn problem_fields(v: &Value, path: &str) -> Res<PlanningProblem> {
    let o = Obj::new(v, path)?;
    let slot_duration_h = o.get("slot_duration_h", float)?;
    let pv_wh = o.get("pv_wh", floats)?;
    let load_wh = o.get("load_wh", floats)?;
    let import_price_per_wh = o.get("import_price_per_wh", floats)?;
    let feed_in_tariff_per_wh = o.get("feed_in_tariff_per_wh", floats)?;
    let batteries = o.get("batteries", list(storage_params))?;
    let vehicles = o.get("vehicles", list(storage_params))?;
    let inverters = o.get("inverters", list(inverter_params))?;
    let appliances = o.get("appliances", list(appliance_params))?;
    let appliance_cycles = o.get("appliance_cycles", list(size))?;
    let thermal = o.get("thermal", list(thermal_params))?;
    let grid = o.get("grid", grid_connection)?;
    let first_slot_fraction = o.get("first_slot_fraction", float)?;
    let direct_marketing = o.get("direct_marketing", boolean)?;
    let tail_pv_wh = o.get("tail_pv_wh", floats)?;
    let tail_load_wh = o.get("tail_load_wh", floats)?;
    let tail_import_price_per_wh = o.get("tail_import_price_per_wh", floats)?;
    let tail_feed_in_tariff_per_wh = o.get("tail_feed_in_tariff_per_wh", floats)?;
    // EOS #1761; ältere Aufnahmen kennen das Feld nicht (dort leer).
    let load_margin_wh = o.get_or("load_margin_wh", Vec::new(), floats)?;
    o.finish()?;
    Ok(PlanningProblem {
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
        kernel_cache: Default::default(),
    })
}

pub fn planning_problem(v: &Value, path: &str) -> Res<PlanningProblem> {
    problem_fields(v, path)?.validated().map_err(|e| format!("{path}: {e}"))
}

/// Startslots eines Geräts; `first_gap_slots` ist ein Nachzugsfeld (EOS d461b80d) und fehlt in älteren Aufnahmen.
pub fn appliance_schedule(v: &Value, path: &str) -> Res<ApplianceSchedule> {
    let o = Obj::new(v, path)?;
    let allowed_starts = o.get("allowed_starts", list(list(int)))?;
    let min_gap_slots = o.get("min_gap_slots", int)?;
    let first_gap_slots = o.get_or("first_gap_slots", None, option(int))?;
    o.finish()?;
    Ok(ApplianceSchedule { allowed_starts, min_gap_slots, first_gap_slots })
}

read_struct!(search_space, SearchSpace { appliances: list(appliance_schedule) });

/// Suchparameter wie Python v0.4.2: `battery_pv_limitable` (#1692) je Akku; ohne das Feld (ältere Aufnahmen) darf kein Plan eine PV-Ladegrenze setzen.
pub fn search_settings(v: &Value, path: &str) -> Res<SearchSettings> {
    let limitable = Obj::new(v, path)?.get_or("battery_pv_limitable", Vec::new(), list(boolean))?;
    let mut rest = v.clone();
    if let Some(m) = rest.as_object_mut() {
        m.remove("battery_pv_limitable");
    }
    let mut settings = search_settings_ohne_neue(&rest, path)?;
    settings.battery_pv_limitable = limitable;
    Ok(settings)
}

read_struct!(
    search_settings_ohne_neue,
    SearchSettings {
        discharge_levels: floats,
        export_levels: floats,
        pv_charge_switchable: boolean,
        battery_discharge_levels: list(floats),
        battery_export_levels: list(floats),
        battery_pv_switchable: list(boolean),
        soc_nodes: size,
        soc_nodes_max: size,
        dp_transitions: size,
        pair_levels: size,
        pair_cells: size,
        pair_corridor: size,
        pair_moves: list(text),
        thermal_order: text,
        start_orders: list(text),
        rule_starts: boolean,
        vehicle_frozen_view: boolean,
        warm_start_compare: boolean,
        warm_start_keep_margin_eur: float,
        secure_targets: boolean,
        refine_factor: size,
        random_starts: size,
        random_start_noise: float,
        max_passes: size,
        time_budget_s: option(float),
        min_improvement_eur: float,
        appliance_joint_limit: size,
    }
    rest default
);

read_struct!(
    read_plan,
    Plan {
        battery_grid_charge: arr2(float),
        battery_discharge_limit: arr2(float),
        battery_pv_charge: arr2(float),
        battery_export: arr2(float),
        vehicle_charge: arr2(float),
        appliance_starts: arr2(int),
        thermal_heat_w: arr2(float),
    }
);

fn thermal_result(v: &Value, path: &str) -> Res<Option<ThermalResult>> {
    if v.is_null() {
        return Ok(None);
    }
    let o = Obj::new(v, path)?;
    let start_slot = o.get("start_slot", size)?;
    let temperature_c = o.get("temperature_c", list(arr2(float)))?;
    let heat_w = o.get("heat_w", arr2(float))?;
    let electric_wh = o.get("electric_wh", arr2(float))?;
    let share = o.get("share", arr2(float))?;
    let under_kh = o.get("under_kh", floats)?;
    let over_kh = o.get("over_kh", floats)?;
    let protection_kh = o.get("protection_kh", floats)?;
    let initial_share = o.get("initial_share", floats)?;
    o.finish()?;
    Ok(Some(ThermalResult { start_slot, temperature_c, heat_w, electric_wh, share, under_kh, over_kh, protection_kh, initial_share }))
}

macro_rules! read_simulation {
    ($($field:ident : $read:expr),* $(,)?) => {
        pub fn simulation_result(v: &Value, path: &str) -> Res<SimulationResult> {
            let o = Obj::new(v, path)?;
            $(let $field = o.get(stringify!($field), $read)?;)*
            let thermal = o.get("thermal", thermal_result)?;
            o.finish()?;
            // Aufnahmen kennen die Zusatzreihe nicht (Zusatz für die PV-Ladegrenze): leer.
            let mut result = SimulationResult { $($field,)* inverter_curtailed_wh: Vec::new(), thermal };
            result.inverter_curtailed_wh = vec![0.0; result.export_curtailed_wh.len()];
            Ok(result)
        }
    };
}

read_simulation! {
    start_slot: size, load_wh: floats, grid_import_wh: floats, grid_export_wh: floats, cost_eur: floats,
    revenue_eur: floats, losses_wh: floats, appliance_wh: floats, import_price_per_wh: floats,
    feed_in_tariff_per_wh: floats, import_excess_wh: floats, export_curtailed_wh: floats,
    energy_balance_residual_wh: floats, vehicle_loss_wh: floats, soc_pct: arr2(float),
    vehicle_soc_pct: arr2(float), soc_wh: arr2(float), battery_power_w: arr2(float),
    battery_discharge_ac_wh: arr2(float), battery_pv_charge_wh: arr2(float),
    battery_grid_charge_ac_wh: arr2(float), vehicle_power_w: arr2(float), charge_raw_wh: arr2(float),
    charge_stored_wh: arr2(float), discharge_raw_wh: arr2(float), discharge_dc_wh: arr2(float),
    final_soc_wh: floats, total_cost_eur: float, total_revenue_eur: float, total_balance_eur: float,
    total_losses_wh: float, total_import_excess_wh: float, total_export_curtailed_wh: float,
}

read_struct!(action_table, ActionTable { values: arr3, valid: arr2(byte), extra: arr2(float) });

// Fertige Wertkurve (ohne `trace`, das nur den Bericht betrifft); daher handschriftlich.
pub fn value_curve(v: &Value, path: &str) -> Res<ValueCurve> {
    let o = Obj::new(v, path)?;
    let energy_wh = o.get("energy_wh", floats)?;
    let value_eur = o.get("value_eur", floats)?;
    let operating_eur = o.get("operating_eur", floats)?;
    let continuation_eur = o.get("continuation_eur", floats)?;
    let clamp_at_zero = o.get("clamp_at_zero", boolean)?;
    let residual_energy_wh = o.get("residual_energy_wh", float)?;
    o.finish()?;
    Ok(ValueCurve { energy_wh, value_eur, operating_eur, continuation_eur, clamp_at_zero, residual_energy_wh, trace: None })
}

fn mode(v: &Value, path: &str) -> Res<TerminalValueMode> {
    match v.as_str() {
        Some("FIXED") => Ok(TerminalValueMode::Fixed),
        Some("AUTO") => Ok(TerminalValueMode::Auto),
        _ => Err(format!("{path}: FIXED oder AUTO erwartet")),
    }
}

/// Endwert-Einstellungen; `tail_discharge_limit` ist ein Nachzugsfeld (EOS d461b80d) und fehlt in älteren Aufnahmen.
pub fn terminal_value_settings(v: &Value, path: &str) -> Res<TerminalValueSettings> {
    let o = Obj::new(v, path)?;
    let mode = o.get("mode", mode)?;
    let fixed_price_per_wh = o.get("fixed_price_per_wh", float)?;
    let lookahead = o.get("lookahead", boolean)?;
    let window_slots = o.get("window_slots", size)?;
    let tail_charge_rates = o.get("tail_charge_rates", floats)?;
    let tail_discharge_limit = o.get_or("tail_discharge_limit", 1.0, float)?;
    let tail_export_rates = o.get("tail_export_rates", floats)?;
    let appliance_estimate_window_wh = o.get("appliance_estimate_window_wh", option(floats))?;
    let appliance_estimate_tail_wh = o.get("appliance_estimate_tail_wh", option(floats))?;
    let tail_pv_charge_switchable = o.get("tail_pv_charge_switchable", boolean)?;
    o.finish()?;
    Ok(TerminalValueSettings {
        mode,
        fixed_price_per_wh,
        lookahead,
        window_slots,
        tail_charge_rates,
        tail_discharge_limit,
        tail_export_rates,
        appliance_estimate_window_wh,
        appliance_estimate_tail_wh,
        tail_pv_charge_switchable,
    })
}

read_struct!(
    thermal_objective_settings,
    ThermalObjectiveSettings { comfort_eur_per_kh: float, protection_eur_per_kh: float, terminal_scale: float }
);

read_struct!(vehicle_target, VehicleTarget { target_soc_pct: float, deadline_slot: option(size), value_steps: list(pair) });

/// Periodisches Ziel; `hold_slots` ist ein Nachzugsfeld und nimmt `get_or` (ältere Aufnahmen haben es nicht).
pub fn full_charge_target(v: &Value, path: &str) -> Res<FullChargeTarget> {
    let o = Obj::new(v, path)?;
    let target_soc_pct = o.get("target_soc_pct", float)?;
    let deadline_slot = o.get("deadline_slot", size)?;
    // Nachzugsfeld (`objective.py`: 179-192 von 0974b4cc); ältere Aufnahmen haben es nicht.
    let hold_slots = o.get_or("hold_slots", 0, int)?;
    o.finish()?;
    Ok(FullChargeTarget { target_soc_pct, deadline_slot, hold_slots })
}

read_struct!(reserve_targets, ReserveTargets { floor_percent: floats, required_percent: floats, relaxed_slots: size });

read_struct!(soft_occurrence, SoftOccurrence { first: size, floor_pct: floats });
read_struct!(
    soft_reserve,
    SoftReserve { occurrences: list(soft_occurrence), value_eur_per_kwh: float, max_charge_price_eur_per_kwh: option(float) }
);

/// `soft_reserves` ist ein eigenes Feld (A-P09-46), das keine Python-Aufnahme hat.
pub fn objective_settings(v: &Value, path: &str) -> Res<ObjectiveSettings> {
    let o = Obj::new(v, path)?;
    let settings = ObjectiveSettings {
        terminal_value: o.get("terminal_value", terminal_value_settings)?,
        vehicle_targets: o.get("vehicle_targets", list(option(vehicle_target)))?,
        full_charge_targets: o.get("full_charge_targets", list(option(full_charge_target)))?,
        reserve_targets: o.get("reserve_targets", list(option(reserve_targets)))?,
        soft_reserves: o.get_or("soft_reserves", Vec::new(), list(option(soft_reserve)))?,
        vehicle_miss_eur_per_pct: o.get("vehicle_miss_eur_per_pct", float)?,
        full_charge_miss_eur_per_pct: o.get("full_charge_miss_eur_per_pct", float)?,
        reserve_miss_eur_per_pct_h: o.get("reserve_miss_eur_per_pct_h", float)?,
        ac_break_even_factor: o.get("ac_break_even_factor", float)?,
        import_limit_eur_per_kwh: o.get("import_limit_eur_per_kwh", float)?,
        thermal: o.get("thermal", thermal_objective_settings)?,
    };
    o.finish()?;
    Ok(settings)
}

read_struct!(
    objective_breakdown,
    ObjectiveBreakdown {
        balance_eur: float,
        terminal_value_eur: float,
        vehicle_target_penalty_eur: float,
        full_charge_penalty_eur: float,
        ac_break_even_penalty_eur: float,
        import_limit_penalty_eur: float,
        total_eur: float,
        comfort_penalty_eur: float,
        protection_penalty_eur: float,
        heat_terminal_eur: float,
        vehicle_value_eur: float,
        reserve_penalty_eur: float,
    }
);

/// Gepackte Kernfelder, wie Python sie baut (ohne die Tabelle des Eigenverbrauchs).
#[derive(Clone, Debug)]
pub struct Packed {
    pub constants: Vec<f64>,
    pub storage_fields: Arr2<f64>,
    pub storage_tables: Arr3<f64>,
    pub storage_rates: Arr2<f64>,
    pub storage_available: Arr2<f64>,
    pub storage_floor: Arr2<f64>,
    pub inverter_fields: Arr2<f64>,
    pub curve_x: Arr3<f64>,
    pub curve_y: Arr3<f64>,
    pub run_energy: Arr2<f64>,
    pub run_slots: Vec<i64>,
    pub pinned: Arr2<f64>,
    pub initial_soc_wh: Vec<f64>,
}

read_struct!(
    packed,
    Packed {
        constants: floats,
        storage_fields: arr2(float),
        storage_tables: arr3,
        storage_rates: arr2(float),
        storage_available: arr2(float),
        storage_floor: arr2(float),
        inverter_fields: arr2(float),
        curve_x: arr3,
        curve_y: arr3,
        run_energy: arr2(float),
        run_slots: list(int),
        pinned: arr2(float),
        initial_soc_wh: floats,
    }
);

/// Form und fortlaufende Summe eines Tabellenteils (`load_axis`, `load_levels`, `load_values`).
#[derive(Clone, Debug)]
pub struct TableSum {
    pub shape: Vec<usize>,
    pub sum: f64,
}

read_struct!(table_sum, TableSum { shape: list(size), sum: float });

#[derive(Clone, Debug)]
pub struct LoadTableSums {
    pub load_axis: TableSum,
    pub load_levels: TableSum,
    pub load_values: TableSum,
}

read_struct!(load_table_sums, LoadTableSums { load_axis: table_sum, load_levels: table_sum, load_values: table_sum });

/// Was `Objective.__init__` in Python vorbereitet.
#[derive(Clone, Debug)]
pub struct ObjectiveBuilt {
    pub battery_columns: Arr2<f64>,
    pub vehicle_columns: Arr2<f64>,
    pub vehicle_values: Arr3<f64>,
    pub break_even_best: Vec<f64>,
    pub curve: ValueCurve,
}

read_struct!(
    objective_built,
    ObjectiveBuilt {
        battery_columns: arr2(float),
        vehicle_columns: arr2(float),
        vehicle_values: arr3,
        break_even_best: floats,
        curve: value_curve,
    }
);

#[derive(Clone, Debug)]
pub struct RulePlan {
    pub noise: f64,
    pub seed: u64,
    pub plan: Option<Plan>,
}

fn seed(v: &Value, path: &str) -> Res<u64> {
    v.as_u64().ok_or_else(|| format!("{path}: Startwert erwartet"))
}

read_struct!(rule_plan, RulePlan { noise: float, seed: seed, plan: option(read_plan) });

#[derive(Clone, Debug)]
pub struct Partial {
    pub start_slot: usize,
    pub initial_soc_wh: Vec<f64>,
    pub sim: SimulationResult,
    pub earlier_soc_pct: Arr2<f64>,
    pub objective: ObjectiveBreakdown,
}

read_struct!(
    partial,
    Partial {
        start_slot: size,
        initial_soc_wh: floats,
        sim: simulation_result,
        earlier_soc_pct: arr2(float),
        objective: objective_breakdown,
    }
);

#[derive(Clone, Debug)]
pub struct Actions {
    pub kind: String,
    pub index: usize,
    pub levels_count: Option<usize>,
    pub table: ActionTable,
}

read_struct!(actions, Actions { kind: text, index: size, levels_count: option(size), table: action_table });

#[derive(Clone, Debug)]
pub struct SingleMove {
    pub storage: usize,
    pub plan: Option<Plan>,
}

read_struct!(single_move, SingleMove { storage: size, plan: option(read_plan) });

#[derive(Clone, Debug)]
pub struct PairMove {
    pub first: usize,
    pub second: usize,
    pub plan: Option<Plan>,
}

read_struct!(pair_move, PairMove { first: size, second: size, plan: option(read_plan) });

#[derive(Clone, Debug)]
pub struct Moves {
    pub single: Vec<SingleMove>,
    pub pair: Vec<PairMove>,
}

read_struct!(moves, Moves { single: list(single_move), pair: list(pair_move) });

/// Ein fester Plan mit allen Zwischenwerten.
#[derive(Clone, Debug)]
pub struct Stage {
    pub name: String,
    pub plan: Plan,
    pub sim: SimulationResult,
    pub objective: ObjectiveBreakdown,
    pub partial: Vec<Partial>,
    pub repaired: Plan,
    pub violations: Vec<(String, usize, usize, String)>,
    pub actions: Vec<Actions>,
    pub normalized: Plan,
    pub dropped: Plan,
    /// `release_reserve(problem, plan, settings)` (neu mit der Reserve).
    pub released: Plan,
    pub moves: Option<Moves>,
}

fn violation(v: &Value, path: &str) -> Res<(String, usize, usize, String)> {
    match v.as_array().map(Vec::as_slice) {
        Some([device, index, slot, reason]) => Ok((text(device, path)?, size(index, path)?, size(slot, path)?, text(reason, path)?)),
        _ => Err(format!("{path}: [Gerät, Index, Slot, Grund] erwartet")),
    }
}

read_struct!(
    stage,
    Stage {
        name: text,
        plan: read_plan,
        sim: simulation_result,
        objective: objective_breakdown,
        partial: list(partial),
        repaired: read_plan,
        violations: list(violation),
        actions: list(actions),
        normalized: read_plan,
        dropped: read_plan,
        released: read_plan,
        moves: option(moves),
    }
);

/// Die Suche eines einzelnen Startplans (in der Reihenfolge der Starts).
#[derive(Clone, Debug)]
pub struct Search {
    pub order: String,
    pub refine: usize,
    pub start_plan: Plan,
    pub start_total_eur: f64,
    pub final_total_eur: f64,
    pub trace: Vec<f64>,
    pub passes: usize,
    pub stop: String,
    pub final_plan: Plan,
}

read_struct!(
    search,
    Search {
        order: text,
        refine: size,
        start_plan: read_plan,
        start_total_eur: float,
        final_total_eur: float,
        trace: floats,
        passes: size,
        stop: text,
        final_plan: read_plan,
    }
);

pub type Counts = BTreeMap<String, usize>;

fn counts(v: &Value, path: &str) -> Res<Counts> {
    let map = v.as_object().ok_or_else(|| format!("{path}: Objekt erwartet"))?;
    map.iter().map(|(k, n)| Ok((k.clone(), size(n, &format!("{path}.{k}"))?))).collect()
}

pub fn device_ref(v: &Value, path: &str) -> Res<DeviceRef> {
    match v.as_array().map(Vec::as_slice) {
        Some([kind, index]) => Ok(DeviceRef::new(&text(kind, path)?, size(index, path)?)),
        _ => Err(format!("{path}: [Art, Index] erwartet")),
    }
}

/// Eine ganze Suche: `previous` um `shift` Slots verschoben ergibt `start`.
#[derive(Clone, Debug)]
pub struct Run {
    pub name: String,
    pub previous: Option<Plan>,
    pub shift: usize,
    pub affected: Vec<DeviceRef>,
    pub start: Option<Plan>,
    pub plan: Plan,
    pub objective: ObjectiveBreakdown,
    pub start_objective: ObjectiveBreakdown,
    pub trace: Vec<f64>,
    pub winner: String,
    pub stop: String,
    pub passes: usize,
    pub starts: usize,
    pub accepted: Counts,
    pub rejected: Counts,
    pub unchanged: Counts,
    pub pruned: Counts,
    pub full_simulations: usize,
    pub partial_simulations: usize,
    pub sim: SimulationResult,
    pub searches: Vec<Search>,
}

read_struct!(
    run,
    Run {
        name: text,
        previous: option(read_plan),
        shift: size,
        affected: list(device_ref),
        start: option(read_plan),
        plan: read_plan,
        objective: objective_breakdown,
        start_objective: objective_breakdown,
        trace: floats,
        winner: text,
        stop: text,
        passes: size,
        starts: size,
        accepted: counts,
        rejected: counts,
        unchanged: counts,
        pruned: counts,
        full_simulations: size,
        partial_simulations: size,
        sim: simulation_result,
        searches: list(search),
    }
);

/// Eine vollständige Aufnahme (Eingaben, Zwischenwerte, Ergebnisse).
#[derive(Clone, Debug)]
pub struct Fixture {
    pub schema: usize,
    pub case: String,
    pub source: String,
    pub platform: String,
    pub problem: PlanningProblem,
    pub objective_settings: ObjectiveSettings,
    pub search_settings: SearchSettings,
    pub search_space: SearchSpace,
    pub packed: Packed,
    pub load_table: LoadTableSums,
    pub objective_built: ObjectiveBuilt,
    pub rule_plans: Vec<RulePlan>,
    pub secured_empty: Plan,
    pub runs: Vec<Run>,
    pub stages: Vec<Stage>,
}

read_struct!(
    fixture_value,
    Fixture {
        schema: size,
        case: text,
        source: text,
        platform: text,
        problem: planning_problem,
        objective_settings: objective_settings,
        search_settings: search_settings,
        search_space: search_space,
        packed: packed,
        load_table: load_table_sums,
        objective_built: objective_built,
        rule_plans: list(rule_plan),
        secured_empty: read_plan,
        runs: list(run),
        stages: list(stage),
    }
);

/// Liest eine Aufnahme; nur Schema 1 wird angenommen.
pub fn read_fixture(text: &str) -> Res<Fixture> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("JSON: {e}"))?;
    let fixture = fixture_value(&value, "$")?;
    if fixture.schema != 1 {
        return Err(format!("Schema {} wird nicht unterstützt", fixture.schema));
    }
    if fixture.runs.is_empty() || fixture.stages.is_empty() {
        return Err("Aufnahme ohne Läufe oder Zwischenwerte".to_string());
    }
    Ok(fixture)
}
