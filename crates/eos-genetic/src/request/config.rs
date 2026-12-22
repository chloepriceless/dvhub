//! EOS-Konfiguration, soweit sie den GENETIC-Lauf betrifft (Spiegel von `config/config.py`,
//! `devices/devices.py`, `devices/settings/*`, `optimization/optimization.py`,
//! `optimization/genetic/geneticsettings.py`, `prediction/prediction.py`, `core/emsettings.py`).
//!
//! Modell wie EOS' `PUT /v1/config/<pfad>`: Jeder Aufruf ersetzt den Wert unter dem Pfad
//! (`set_nested_value`), danach wird geprüft; ein abgelehnter Wert bleibt nicht stehen.
//! Hier: Baum der gesetzten Werte + vollständige Neuauswertung je Aufruf (Standardwerte für
//! alles Ungesetzte). Abschnitte, die den Lauf nicht betreffen (`server`, `database`,
//! `logging`, …), werden angenommen und ignoriert.

use chrono::DateTime;
use chrono_tz::Tz;
use serde_json::{Map, Value, json};

use super::coerce::*;
use super::zeit;
use crate::settings::{GeneticSettings, TerminalValueMode};

/// Abschnitte von `SettingsEOS`. Andere Pfade lehnt EOS ab.
const SECTIONS: &[&str] = &[
    "general",
    "cache",
    "database",
    "ems",
    "logging",
    "devices",
    "measurement",
    "optimization",
    "prediction",
    "elecfee",
    "elecprice",
    "feedintariff",
    "load",
    "pvforecast",
    "weather",
    "server",
    "utils",
    "adapter",
    "eosdash",
];

pub const PV_PROVIDERS: &[&str] = &[
    "PVForecastAkkudoktor",
    "PVForecastAdaptiveAkkudoktor",
    "PVForecastForecastSolar",
    "PVForecastHomeAssistant",
    "PVForecastImport",
    "PVForecastPVLib",
    "PVForecastPVNode",
    "PVForecastSolcast",
    "PVForecastVrm",
];
pub const LOAD_PROVIDERS: &[&str] = &["LoadAkkudoktor", "LoadAkkudoktorAdjusted", "LoadImport", "LoadVrm"];
pub const ELECPRICE_PROVIDERS: &[&str] =
    &["ElecPriceAkkudoktor", "ElecPriceEnergyCharts", "ElecPriceFixed", "ElecPriceImport", "ElecPriceSMARD", "ElecPriceTibber"];
pub const FEEDIN_PROVIDERS: &[&str] = &[
    "FeedInTariffAkkudoktor",
    "FeedInTariffDvhubOnline",
    "FeedInTariffEnergyCharts",
    "FeedInTariffFixed",
    "FeedInTariffImport",
    "FeedInTariffSMARD",
    "FeedInTariffTibber",
];

/// `BATTERY_DEFAULT_CHARGE_RATES`.
pub const BATTERY_DEFAULT_CHARGE_RATES: [f64; 11] = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0];
/// `BATTERY_DEFAULT_GRID_EXPORT_RATES`.
pub const BATTERY_DEFAULT_GRID_EXPORT_RATES: [f64; 4] = [0.25, 0.5, 0.75, 1.0];

const GENETIC_FIELDS: &[&str] = &[
    "interval_sec",
    "horizon_hours",
    "individuals",
    "generations",
    "seed",
    "fitness_cache_max_entries",
    "workers",
    "pin_workers",
    "measurement_max_age_seconds",
    "tail_horizon_hours",
    "terminal_value_mode",
    "terminal_value_euro_per_kwh",
    "terminal_value_window_hours",
    "penalties",
];
const BATTERY_FIELDS: &[&str] = &[
    "device_id",
    "capacity_estimation",
    "capacity_estimate",
    "capacity_wh",
    "charging_efficiency",
    "discharging_efficiency",
    "levelized_cost_of_storage_amt_kwh",
    "max_charge_power_w",
    "min_charge_power_w",
    "charge_rates",
    "min_soc_percentage",
    "max_soc_percentage",
    "grid_export_rates",
    "min_soc_deadline_datetime",
    "min_soc_max_duration_h",
    "charge_start_datetime",
    "soc_value_steps",
];
const INVERTER_FIELDS: &[&str] = &[
    "device_id",
    "max_power_w",
    "ac_to_dc_efficiency",
    "dc_to_ac_efficiency",
    "dc_to_ac_efficiency_curve",
    "dc_to_ac_efficiency_reference_load_fraction",
    "max_ac_charge_power_w",
    "ac_charge_limits_total_charge",
    "max_grid_import_power_w",
    "battery_id",
    "off_state_power_consumption_w",
    "on_state_power_consumption_w",
    "pv_to_ac_efficiency",
    "pv_to_battery_efficiency",
    "pv_max_power_w",
    "pv_min_power_w",
    "pv_power_w_key",
    "battery_capacity_wh",
    "battery_charge_rates",
    "battery_min_charge_rate",
    "battery_max_charge_rate",
    "battery_min_discharge_rate",
    "battery_max_discharge_rate",
    "battery_min_soc_factor",
    "battery_max_soc_factor",
    "battery_initial_soc_factor_key",
    "battery_lcos_amt_kwh",
    "battery_discharge_reward_amt_kwh",
];
const APPLIANCE_FIELDS: &[&str] = &[
    "device_id",
    "consumption_wh",
    "duration_h",
    "num_cycles",
    "cycle_time_windows",
    "min_cycle_gap_h",
    "cycles_completed_measurement_key",
    "load_profile_power_w",
    "load_profile_interval_seconds",
    "schedule_mode",
    "time_windows",
    "earliest_start_datetime",
    "deadline_datetime",
    "deadline_policy",
];
const DEVICES_FIELDS: &[&str] = &[
    "batteries",
    "max_batteries",
    "electric_vehicles",
    "max_electric_vehicles",
    "inverters",
    "max_inverters",
    "home_appliances",
    "max_home_appliances",
];
const GENERAL_FIELDS: &[&str] = &[
    "config_save_mode",
    "config_save_interval_sec",
    "home_assistant_addon",
    "version",
    "data_folder_path",
    "data_output_subpath",
    "latitude",
    "longitude",
    "timezone_override",
];

// ---------------------------------------------------------------------------------------------
// Geräte
// ---------------------------------------------------------------------------------------------

/// `BatteriesCommonSettings` (Hausakku und E-Auto), Stand rc3 + #1532. Felder von main #1486
/// (`cell_chemistry`, `full_charge_*`) kennt rc3 nicht: pydantic (`extra="ignore"`) nimmt sie im PUT
/// an und verwirft sie, auch ungültige Werte – hier ebenso (nicht gelesen, nicht ausgegeben).
#[derive(Debug, Clone, PartialEq)]
pub struct BatteryCfg {
    pub device_id: String,
    pub capacity_estimation: Value,
    pub capacity_estimate: Value,
    pub capacity_wh: i64,
    pub charging_efficiency: f64,
    pub discharging_efficiency: f64,
    pub levelized_cost_of_storage_amt_kwh: f64,
    pub max_charge_power_w: Option<f64>,
    pub min_charge_power_w: Option<f64>,
    pub charge_rates: Vec<f64>,
    pub min_soc_percentage: i64,
    pub max_soc_percentage: i64,
    pub grid_export_rates: Vec<f64>,
    pub min_soc_deadline_datetime: Option<DateTime<Tz>>,
    pub min_soc_max_duration_h: Option<f64>,
    pub charge_start_datetime: Option<DateTime<Tz>>,
    /// E (#1532): Wert der Energie über dem Ziel-SoC `(soc_percentage, Betrag je kWh)`; `[]` → `None`.
    /// Am Hausakku angenommen und ignoriert (nur `to_genetic_ev_bat_param` liest es).
    pub soc_value_steps: Option<Vec<(f64, f64)>>,
}

/// `InverterCommonSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct InverterCfg {
    pub device_id: String,
    pub max_power_w: Option<f64>,
    pub ac_to_dc_efficiency: f64,
    pub dc_to_ac_efficiency: f64,
    pub dc_to_ac_efficiency_curve: Option<Vec<(f64, f64)>>,
    pub dc_to_ac_efficiency_reference_load_fraction: f64,
    pub max_ac_charge_power_w: Option<f64>,
    pub ac_charge_limits_total_charge: bool,
    pub max_grid_import_power_w: Option<f64>,
    pub battery_id: Option<String>,
    /// Felder ohne Bedeutung für GENETIC (`x-scope: UNUSED`), nur geprüft und zurückgegeben.
    pub unused: Map<String, Value>,
}

/// `HomeApplianceCommonSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplianceCfg {
    pub device_id: String,
    pub consumption_wh: Option<i64>,
    pub duration_h: Option<i64>,
    pub num_cycles: i64,
    pub cycle_time_windows: Option<Value>,
    pub min_cycle_gap_h: i64,
    pub cycles_completed_measurement_key: Option<String>,
    pub load_profile_power_w: Option<Vec<f64>>,
    pub load_profile_interval_seconds: Option<i64>,
    pub schedule_mode: String,
    pub time_windows: Option<Value>,
    pub earliest_start_datetime: Option<DateTime<Tz>>,
    pub deadline_datetime: Option<DateTime<Tz>>,
    pub deadline_policy: String,
}

impl BatteryCfg {
    pub fn measurement_key_soc_factor(&self) -> String {
        format!("{}-soc-factor", self.device_id)
    }
    pub fn measurement_keys(&self) -> Vec<String> {
        let id = &self.device_id;
        vec![
            format!("{id}-soc-factor"),
            format!("{id}-power-l1-w"),
            format!("{id}-power-l2-w"),
            format!("{id}-power-l3-w"),
            format!("{id}-power-3-phase-sym-w"),
        ]
    }
}

impl InverterCfg {
    pub fn measurement_keys(&self) -> Vec<String> {
        match self.unused.get("battery_initial_soc_factor_key").and_then(Value::as_str) {
            Some(k) if !k.is_empty() => vec![k.to_string()],
            _ => Vec::new(),
        }
    }
}

impl ApplianceCfg {
    pub fn cycles_key(&self) -> String {
        self.cycles_completed_measurement_key.clone().unwrap_or_else(|| format!("{}.cycles_completed", self.device_id))
    }
    /// `effective_num_cycles`.
    pub fn effective_num_cycles(&self) -> Result<i64, String> {
        match &self.cycle_time_windows {
            None => Ok(self.num_cycles),
            Some(_) => Err("cycle_time_windows are not supported by the native optimizer".into()),
        }
    }
}

struct Fields<'a> {
    obj: &'a Map<String, Value>,
    model: &'static str,
}

impl<'a> Fields<'a> {
    fn get(&self, k: &str) -> Option<&'a Value> {
        self.obj.get(k)
    }
    fn err(&self, field: &str, msg: String) -> String {
        format!("1 validation error for {}\n{field}\n  {msg}", self.model)
    }
    fn int(&self, k: &str, default: i64) -> Result<i64, String> {
        self.get(k).map_or(Ok(default), |v| py_int(v).map_err(|e| self.err(k, e)))
    }
    fn opt_int(&self, k: &str, default: Option<i64>) -> Result<Option<i64>, String> {
        self.get(k).map_or(Ok(default), |v| py_opt_int(v).map_err(|e| self.err(k, e)))
    }
    fn float(&self, k: &str, default: f64) -> Result<f64, String> {
        self.get(k).map_or(Ok(default), |v| py_float(v).map_err(|e| self.err(k, e)))
    }
    fn opt_float(&self, k: &str, default: Option<f64>) -> Result<Option<f64>, String> {
        self.get(k).map_or(Ok(default), |v| py_opt_float(v).map_err(|e| self.err(k, e)))
    }
    fn bool(&self, k: &str, default: bool) -> Result<bool, String> {
        self.get(k).map_or(Ok(default), |v| py_bool(v).map_err(|e| self.err(k, e)))
    }
    fn opt_str(&self, k: &str, default: Option<String>) -> Result<Option<String>, String> {
        self.get(k).map_or(Ok(default), |v| py_opt_str(v).map_err(|e| self.err(k, e)))
    }
    fn str(&self, k: &str, default: &str) -> Result<String, String> {
        self.get(k).map_or(Ok(default.to_string()), |v| py_str(v).map_err(|e| self.err(k, e)))
    }
    fn opt_dt(&self, k: &str, tz: Tz) -> Result<Option<DateTime<Tz>>, String> {
        match self.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => zeit::parse_value(v, tz).map(Some).map_err(|e| self.err(k, format!("Value error, {e}"))),
        }
    }
    fn bound(&self, r: Result<(), String>) -> Result<(), String> {
        r.map_err(|e| {
            let (f, m) = e.split_once(": ").unwrap_or(("", e.as_str()));
            self.err(f, m.to_string())
        })
    }
}

fn as_object<'a>(v: &'a Value, model: &'static str) -> Result<&'a Map<String, Value>, String> {
    v.as_object().ok_or_else(|| format!("1 validation error for {model}\n  Input should be a valid dictionary or instance of {model}"))
}

/// `validate_and_sort_charge_rates`/`…grid_export_rates`: Liste (oder Text) → sortiert, eindeutig.
fn rate_list(v: Option<&Value>) -> Result<Option<Vec<f64>>, String> {
    let v = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    let arr: Vec<f64> = match v {
        Value::String(s) => {
            let inner = s.trim_matches(|c| c == '[' || c == ']');
            inner
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|x| !x.is_empty())
                .map(|x| x.parse::<f64>().map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?
        }
        Value::Array(_) => py_float_list(v)?,
        _ => return Err("Input should be a valid list".into()),
    };
    Ok(Some(arr))
}

fn unique_sorted(mut arr: Vec<f64>) -> Vec<f64> {
    arr.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    arr.dedup_by(|a, b| a == b);
    arr
}

/// `soc_value_steps: Optional[list[tuple[float, float]]]` (Lax-Zahlen wie pydantic, auch Text) und
/// danach `devicesabc.validate_soc_value_steps` (Meldungen wie Python); `[]` → `None`.
fn soc_value_steps(f: &Fields, k: &str) -> Result<Option<Vec<(f64, f64)>>, String> {
    let items = match f.get(k) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(f.err(k, "Input should be a valid list".into())),
    };
    let mut steps = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let Value::Array(pair) = item else {
            return Err(f.err(&format!("{k}.{i}"), "Input should be a valid tuple".into()));
        };
        if pair.len() > 2 {
            return Err(f.err(&format!("{k}.{i}"), format!("Tuple should have at most 2 items after validation, not {}", pair.len())));
        }
        let mut xy = [0.0; 2];
        for (j, slot) in xy.iter_mut().enumerate() {
            let Some(v) = pair.get(j) else {
                return Err(f.err(&format!("{k}.{i}.{j}"), "Field required".into()));
            };
            *slot = py_float(v).map_err(|e| f.err(&format!("{k}.{i}.{j}"), e))?;
        }
        steps.push((xy[0], xy[1]));
    }
    if steps.is_empty() {
        return Ok(None);
    }
    crate::params::validate_soc_value_steps(&steps).map_err(|e| f.err(k, format!("Value error, {e}")))?;
    Ok(Some(steps))
}

impl BatteryCfg {
    pub fn from_value(key: &str, v: &Value, tz: Tz) -> Result<BatteryCfg, String> {
        let obj = as_object(v, "BatteriesCommonSettings")?;
        let f = Fields { obj, model: "BatteriesCommonSettings" };
        let device_id = f.str("device_id", key)?;
        let charge_rates = match rate_list(f.get("charge_rates")).map_err(|e| f.err("charge_rates", e))? {
            None => BATTERY_DEFAULT_CHARGE_RATES.to_vec(),
            Some(arr) => {
                if arr.is_empty() {
                    return Err(f.err("charge_rates", "Value error, charge_rates must contain at least one value.".into()));
                }
                if arr.iter().any(|x| *x < 0.0 || *x > 1.0) {
                    return Err(f.err("charge_rates", "Value error, charge_rates must be within [0.0, 1.0].".into()));
                }
                unique_sorted(arr)
            }
        };
        let grid_export_rates = match rate_list(f.get("grid_export_rates")).map_err(|e| f.err("grid_export_rates", e))? {
            None => BATTERY_DEFAULT_GRID_EXPORT_RATES.to_vec(),
            Some(arr) => {
                if arr.is_empty() {
                    return Err(
                        f.err("grid_export_rates", "Value error, grid_export_rates must be a nonempty one-dimensional list.".into())
                    );
                }
                if arr.iter().any(|x| !x.is_finite()) {
                    return Err(f.err("grid_export_rates", "Value error, grid_export_rates must contain finite values.".into()));
                }
                if arr.iter().any(|x| *x <= 0.0 || *x > 1.0) {
                    return Err(f.err("grid_export_rates", "Value error, grid_export_rates must be within ]0.0, 1.0].".into()));
                }
                unique_sorted(arr)
            }
        };
        let b = BatteryCfg {
            device_id,
            capacity_estimation: f.get("capacity_estimation").cloned().unwrap_or(Value::Null),
            capacity_estimate: f.get("capacity_estimate").cloned().unwrap_or(Value::Null),
            capacity_wh: f.int("capacity_wh", 8000)?,
            charging_efficiency: f.float("charging_efficiency", 0.88)?,
            discharging_efficiency: f.float("discharging_efficiency", 0.88)?,
            levelized_cost_of_storage_amt_kwh: f.float("levelized_cost_of_storage_amt_kwh", 0.0)?,
            max_charge_power_w: f.opt_float("max_charge_power_w", Some(5000.0))?,
            min_charge_power_w: f.opt_float("min_charge_power_w", Some(50.0))?,
            charge_rates,
            min_soc_percentage: f.int("min_soc_percentage", 0)?,
            max_soc_percentage: f.int("max_soc_percentage", 100)?,
            grid_export_rates,
            min_soc_deadline_datetime: f.opt_dt("min_soc_deadline_datetime", tz)?,
            min_soc_max_duration_h: f.opt_float("min_soc_max_duration_h", None)?,
            charge_start_datetime: f.opt_dt("charge_start_datetime", tz)?,
            soc_value_steps: soc_value_steps(&f, "soc_value_steps")?,
        };
        f.bound(check_gt("capacity_wh", b.capacity_wh as f64, 0.0))?;
        for (n, x) in [("charging_efficiency", b.charging_efficiency), ("discharging_efficiency", b.discharging_efficiency)] {
            f.bound(check_gt(n, x, 0.0))?;
            f.bound(check_le(n, x, 1.0))?;
        }
        for (n, x) in [("max_charge_power_w", b.max_charge_power_w), ("min_charge_power_w", b.min_charge_power_w)] {
            if let Some(x) = x {
                f.bound(check_gt(n, x, 0.0))?;
            }
        }
        for (n, x) in [("min_soc_percentage", b.min_soc_percentage), ("max_soc_percentage", b.max_soc_percentage)] {
            f.bound(check_ge(n, x as f64, 0.0))?;
            f.bound(check_le(n, x as f64, 100.0))?;
        }
        if let Some(x) = b.min_soc_max_duration_h {
            f.bound(check_finite("min_soc_max_duration_h", x))?;
            f.bound(check_gt("min_soc_max_duration_h", x, 0.0))?;
        }
        if b.min_soc_percentage > b.max_soc_percentage {
            return Err(f.err("", "Value error, min_soc_percentage must be <= max_soc_percentage".into()));
        }
        if let (Some(lo), Some(hi)) = (b.min_charge_power_w, b.max_charge_power_w) {
            if lo > hi {
                return Err(f.err("", "Value error, min_charge_power_w must be <= max_charge_power_w".into()));
            }
        }
        Ok(b)
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("device_id".into(), json!(self.device_id));
        m.insert("capacity_estimation".into(), self.capacity_estimation.clone());
        m.insert("capacity_estimate".into(), self.capacity_estimate.clone());
        m.insert("capacity_wh".into(), json!(self.capacity_wh));
        m.insert("charging_efficiency".into(), json!(self.charging_efficiency));
        m.insert("discharging_efficiency".into(), json!(self.discharging_efficiency));
        m.insert("levelized_cost_of_storage_amt_kwh".into(), json!(self.levelized_cost_of_storage_amt_kwh));
        m.insert("max_charge_power_w".into(), json!(self.max_charge_power_w));
        m.insert("min_charge_power_w".into(), json!(self.min_charge_power_w));
        m.insert("charge_rates".into(), json!(self.charge_rates));
        m.insert("min_soc_percentage".into(), json!(self.min_soc_percentage));
        m.insert("max_soc_percentage".into(), json!(self.max_soc_percentage));
        m.insert("grid_export_rates".into(), json!(self.grid_export_rates));
        m.insert("min_soc_deadline_datetime".into(), dt_json(&self.min_soc_deadline_datetime));
        m.insert("min_soc_max_duration_h".into(), json!(self.min_soc_max_duration_h));
        m.insert("charge_start_datetime".into(), dt_json(&self.charge_start_datetime));
        m.insert("soc_value_steps".into(), json!(self.soc_value_steps));
        let keys = self.measurement_keys();
        m.insert("measurement_key_soc_factor".into(), json!(keys[0]));
        m.insert("measurement_key_power_l1_w".into(), json!(keys[1]));
        m.insert("measurement_key_power_l2_w".into(), json!(keys[2]));
        m.insert("measurement_key_power_l3_w".into(), json!(keys[3]));
        m.insert("measurement_key_power_3_phase_sym_w".into(), json!(keys[4]));
        m.insert("measurement_keys".into(), json!(keys));
        Value::Object(m)
    }
}

/// Zeitpunkt wie pydantic/pendulum ihn in JSON schreibt (ISO-8601 mit Versatz).
pub fn dt_json(dt: &Option<DateTime<Tz>>) -> Value {
    match dt {
        None => Value::Null,
        Some(d) => Value::String(zeit::iso(d)),
    }
}

/// (Name, Standard, Prüfung) der UNUSED-Felder des Wechselrichters.
enum Rule {
    Ge0,
    Gt0Le1,
    Ge0Le1,
    Ge0Lt1,
    OptGt0,
    OptStr,
    Str,
    OptRateList,
}

const INVERTER_UNUSED: &[(&str, f64, Rule)] = &[
    ("off_state_power_consumption_w", 0.0, Rule::Ge0),
    ("on_state_power_consumption_w", 0.0, Rule::Ge0),
    ("pv_to_ac_efficiency", 1.0, Rule::Gt0Le1),
    ("pv_to_battery_efficiency", 1.0, Rule::Gt0Le1),
    ("pv_max_power_w", f64::NAN, Rule::OptGt0),
    ("pv_min_power_w", 0.0, Rule::Ge0),
    ("pv_power_w_key", f64::NAN, Rule::OptStr),
    ("battery_capacity_wh", f64::NAN, Rule::OptGt0),
    ("battery_charge_rates", f64::NAN, Rule::OptRateList),
    ("battery_min_charge_rate", 0.0, Rule::Ge0Le1),
    ("battery_max_charge_rate", 1.0, Rule::Gt0Le1),
    ("battery_min_discharge_rate", 0.0, Rule::Ge0Le1),
    ("battery_max_discharge_rate", 1.0, Rule::Gt0Le1),
    ("battery_min_soc_factor", 0.0, Rule::Ge0Lt1),
    ("battery_max_soc_factor", 1.0, Rule::Gt0Le1),
    ("battery_initial_soc_factor_key", f64::NAN, Rule::Str),
    ("battery_lcos_amt_kwh", 0.0, Rule::Ge0),
    ("battery_discharge_reward_amt_kwh", 0.02, Rule::Ge0),
];

impl InverterCfg {
    pub fn from_value(key: &str, v: &Value) -> Result<InverterCfg, String> {
        let obj = as_object(v, "InverterCommonSettings")?;
        let f = Fields { obj, model: "InverterCommonSettings" };
        let curve = match f.get("dc_to_ac_efficiency_curve") {
            None | Some(Value::Null) => None,
            Some(Value::Array(points)) => {
                let mut out = Vec::with_capacity(points.len());
                for (i, p) in points.iter().enumerate() {
                    match p {
                        Value::Array(xy) if xy.len() == 2 => {
                            let x = py_float(&xy[0]).map_err(|e| f.err(&format!("dc_to_ac_efficiency_curve.{i}.0"), e))?;
                            let y = py_float(&xy[1]).map_err(|e| f.err(&format!("dc_to_ac_efficiency_curve.{i}.1"), e))?;
                            out.push((x, y));
                        }
                        _ => {
                            return Err(
                                f.err(&format!("dc_to_ac_efficiency_curve.{i}"), "Input should be a valid tuple of two numbers".into())
                            );
                        }
                    }
                }
                Some(out)
            }
            Some(_) => return Err(f.err("dc_to_ac_efficiency_curve", "Input should be a valid list".into())),
        };
        if let Some(c) = &curve {
            validate_curve(c).map_err(|e| f.err("dc_to_ac_efficiency_curve", format!("Value error, {e}")))?;
        }
        let mut unused = Map::new();
        for (name, default, rule) in INVERTER_UNUSED {
            let val = match rule {
                Rule::OptGt0 => {
                    let x = f.opt_float(name, None)?;
                    if let Some(x) = x {
                        f.bound(check_gt(name, x, 0.0))?;
                    }
                    json!(x)
                }
                Rule::OptStr => json!(f.opt_str(name, None)?),
                Rule::Str => json!(f.str(name, "")?),
                Rule::OptRateList => match f.get(name) {
                    None | Some(Value::Null) => Value::Null,
                    Some(v) => json!(py_float_list(v).map_err(|e| f.err(name, e))?),
                },
                _ => {
                    let x = f.float(name, *default)?;
                    match rule {
                        Rule::Ge0 => f.bound(check_ge(name, x, 0.0))?,
                        Rule::Gt0Le1 => {
                            f.bound(check_gt(name, x, 0.0))?;
                            f.bound(check_le(name, x, 1.0))?;
                        }
                        Rule::Ge0Le1 => {
                            f.bound(check_ge(name, x, 0.0))?;
                            f.bound(check_le(name, x, 1.0))?;
                        }
                        Rule::Ge0Lt1 => {
                            f.bound(check_ge(name, x, 0.0))?;
                            f.bound(check_lt(name, x, 1.0))?;
                        }
                        _ => {}
                    }
                    json!(x)
                }
            };
            unused.insert((*name).to_string(), val);
        }
        let mut inv = InverterCfg {
            device_id: f.str("device_id", key)?,
            max_power_w: f.opt_float("max_power_w", None)?,
            ac_to_dc_efficiency: f.float("ac_to_dc_efficiency", 1.0)?,
            dc_to_ac_efficiency: f.float("dc_to_ac_efficiency", 1.0)?,
            dc_to_ac_efficiency_curve: curve,
            dc_to_ac_efficiency_reference_load_fraction: f.float("dc_to_ac_efficiency_reference_load_fraction", 0.06)?,
            max_ac_charge_power_w: f.opt_float("max_ac_charge_power_w", None)?,
            ac_charge_limits_total_charge: f.bool("ac_charge_limits_total_charge", false)?,
            // `reject_bool_power_w` (vor der Wandlung, die `true` sonst als 1 W läse).
            max_grid_import_power_w: match f.get("max_grid_import_power_w") {
                Some(Value::Bool(b)) => {
                    return Err(f.err(
                        "max_grid_import_power_w",
                        format!("Value error, Expected a power in watts, got the boolean {}.", py_bool_repr(*b)),
                    ));
                }
                _ => f.opt_float("max_grid_import_power_w", None)?,
            },
            battery_id: f.opt_str("battery_id", None)?,
            unused,
        };
        if let Some(x) = inv.max_power_w {
            f.bound(check_gt("max_power_w", x, 0.0))?;
        }
        f.bound(check_ge("ac_to_dc_efficiency", inv.ac_to_dc_efficiency, 0.0))?;
        f.bound(check_le("ac_to_dc_efficiency", inv.ac_to_dc_efficiency, 1.0))?;
        f.bound(check_gt("dc_to_ac_efficiency", inv.dc_to_ac_efficiency, 0.0))?;
        f.bound(check_le("dc_to_ac_efficiency", inv.dc_to_ac_efficiency, 1.0))?;
        f.bound(check_ge("dc_to_ac_efficiency_reference_load_fraction", inv.dc_to_ac_efficiency_reference_load_fraction, 0.0))?;
        f.bound(check_le("dc_to_ac_efficiency_reference_load_fraction", inv.dc_to_ac_efficiency_reference_load_fraction, 1.0))?;
        if let Some(x) = inv.max_ac_charge_power_w {
            f.bound(check_ge("max_ac_charge_power_w", x, 0.0))?;
        }
        if let Some(x) = inv.max_grid_import_power_w {
            f.bound(check_finite("max_grid_import_power_w", x))?;
            f.bound(check_ge("max_grid_import_power_w", x, 0.0))?;
            // `positive_zero`: −0 wird +0 (nach der Schranke, die −0 durchlässt).
            if x == 0.0 {
                inv.max_grid_import_power_w = Some(0.0);
            }
        }
        let lo = inv.unused.get("battery_min_soc_factor").and_then(Value::as_f64).unwrap_or(0.0);
        let hi = inv.unused.get("battery_max_soc_factor").and_then(Value::as_f64).unwrap_or(1.0);
        if lo >= hi {
            return Err(f.err("", "Value error, battery_min_soc_factor must be strictly less than battery_max_soc_factor".into()));
        }
        Ok(inv)
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("device_id".into(), json!(self.device_id));
        m.insert("max_power_w".into(), json!(self.max_power_w));
        m.insert("ac_to_dc_efficiency".into(), json!(self.ac_to_dc_efficiency));
        m.insert("dc_to_ac_efficiency".into(), json!(self.dc_to_ac_efficiency));
        m.insert(
            "dc_to_ac_efficiency_curve".into(),
            match &self.dc_to_ac_efficiency_curve {
                None => Value::Null,
                Some(c) => Value::Array(c.iter().map(|(x, y)| json!([x, y])).collect()),
            },
        );
        m.insert("dc_to_ac_efficiency_reference_load_fraction".into(), json!(self.dc_to_ac_efficiency_reference_load_fraction));
        m.insert("max_ac_charge_power_w".into(), json!(self.max_ac_charge_power_w));
        m.insert("ac_charge_limits_total_charge".into(), json!(self.ac_charge_limits_total_charge));
        m.insert("max_grid_import_power_w".into(), json!(self.max_grid_import_power_w));
        m.insert("battery_id".into(), json!(self.battery_id));
        for (k, v) in &self.unused {
            m.insert(k.clone(), v.clone());
        }
        m.insert("measurement_keys".into(), json!(self.measurement_keys()));
        Value::Object(m)
    }
}

/// `devicesabc.validate_efficiency_curve` (Meldungen wie Python).
pub fn validate_curve(curve: &[(f64, f64)]) -> Result<(), String> {
    if curve.len() < 2 {
        return Err("An efficiency curve needs at least two points.".into());
    }
    let mut prev: Option<f64> = None;
    for &(x, e) in curve {
        if !x.is_finite() || !(0.0..=1.0).contains(&x) {
            return Err(format!("Efficiency curve load fraction {} is outside of [0, 1].", py_float_repr(x)));
        }
        if !e.is_finite() || !(e > 0.0 && e <= 1.0) {
            return Err(format!("Efficiency curve efficiency {} is outside of (0, 1].", py_float_repr(e)));
        }
        if let Some(p) = prev {
            if x <= p {
                return Err(format!(
                    "Efficiency curve load fractions must be strictly increasing (sorted, no duplicates); got {} after {}.",
                    py_float_repr(x),
                    py_float_repr(p)
                ));
            }
        }
        prev = Some(x);
    }
    Ok(())
}

/// Python `repr(float)` für Meldungen: kürzeste Darstellung, dezimal mit Nachkommastelle für
/// Exponenten in [-4, 16), sonst wissenschaftlich mit zweistelligem Exponenten (`1e+20`, `1.5e-05`).
pub fn py_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if !(-4..16).contains(&exp) {
        return format!("{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let s = format!("{x}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// Python `repr(bool)`.
pub fn py_bool_repr(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// Nicht druckbar wie Pythons `str.isprintable()` (Kategorien Cc, Cf, Co, Zl, Zp, Zs außer dem
/// Leerzeichen; Cs gibt es in Rust nicht). Ohne Unicode-Tabellen: Cc und Leerraum aus der
/// Standardbibliothek, Cf und Co als feste Bereiche; nicht vergebene Zeichen (Cn) bleiben wie sie sind.
fn py_unprintable(c: char) -> bool {
    if c == ' ' {
        return false;
    }
    let u = c as u32;
    c.is_control()
        || c.is_whitespace()
        || matches!(u,
            0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F
            | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
            | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F
            | 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

/// Python `repr(str)` (einfache Anführungszeichen, außer der Text enthält nur `'`; nicht druckbare
/// Zeichen als `\xNN`, `\uNNNN`, `\UNNNNNNNN`).
pub fn py_str_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if py_unprintable(c) => {
                let u = c as u32;
                out.push_str(&match u {
                    0..=0xFF => format!("\\x{u:02x}"),
                    0x100..=0xFFFF => format!("\\u{u:04x}"),
                    _ => format!("\\U{u:08x}"),
                });
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Python `float(text)`: Leerraum außen, `inf`/`nan`, Unterstriche nur zwischen Ziffern. Bewusst nur
/// ASCII-Ziffern (Review 27a9764 [P3]): Python liest auch andere Unicode-Dezimalziffern (z. B. „５“) –
/// so ein Wert wird hier abgelehnt statt angenommen; DVhub schickt Strafen nie als Text.
pub fn py_float_text(text: &str) -> Option<f64> {
    let t = text.trim();
    let b = t.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'_' && !(i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit()) {
            return None;
        }
    }
    let t = t.replace('_', "");
    match t.to_ascii_lowercase().as_str() {
        "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
        "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
        "nan" | "+nan" | "-nan" => Some(f64::NAN),
        _ => t.parse::<f64>().ok(),
    }
}

/// Python `repr` einer JSON-Zahl (ganze Zahl ohne, Gleitkommazahl mit Nachkommastelle).
fn py_number_repr(n: &serde_json::Number) -> String {
    match (n.as_i64(), n.as_u64()) {
        (Some(i), _) => i.to_string(),
        (None, Some(u)) => u.to_string(),
        _ => py_float_repr(n.as_f64().unwrap_or(f64::NAN)),
    }
}

/// `GeneticCommonSettings._validate_penalties` (#1531): `grid_import_limit_excess` muss sich mit
/// `float()` lesen lassen und endlich und ≥ 0 sein; ohne den Schlüssel gilt der Standard.
fn validate_grid_import_limit_penalty(penalties: &Map<String, Value>) -> Result<(), String> {
    let Some(raw) = penalties.get("grid_import_limit_excess") else {
        return Ok(());
    };
    let (penalty, repr) = match raw {
        Value::Number(n) => (n.as_f64(), py_number_repr(n)),
        Value::String(s) => (py_float_text(s), py_str_repr(s)),
        other => (None, other.to_string()),
    };
    match penalty {
        None => Err(format!("penalties.grid_import_limit_excess must be a number, got {repr}.")),
        Some(p) if !p.is_finite() || p < 0.0 => Err(format!("penalties.grid_import_limit_excess must be finite and >= 0, got {repr}.")),
        Some(_) => Ok(()),
    }
}

impl ApplianceCfg {
    pub fn from_value(key: &str, v: &Value, tz: Tz) -> Result<ApplianceCfg, String> {
        let obj = as_object(v, "HomeApplianceCommonSettings")?;
        let f = Fields { obj, model: "HomeApplianceCommonSettings" };
        // `_profile_replaces_flat_defaults`: mit Profil entfallen die flachen Standardwerte.
        let profile_given = matches!(f.get("load_profile_power_w"), Some(v) if !v.is_null());
        let (cons_default, dur_default) = if profile_given { (None, None) } else { (Some(3000), Some(3)) };
        let opt_window = |k: &str| -> Option<Value> {
            match f.get(k) {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.clone()),
            }
        };
        let load_profile_power_w = match f.get("load_profile_power_w") {
            None | Some(Value::Null) => None,
            Some(v) => Some(py_float_list(v).map_err(|e| f.err("load_profile_power_w", e))?),
        };
        let a = ApplianceCfg {
            device_id: f.str("device_id", key)?,
            consumption_wh: f.opt_int("consumption_wh", cons_default)?,
            duration_h: f.opt_int("duration_h", dur_default)?,
            num_cycles: f.int("num_cycles", 1)?,
            cycle_time_windows: opt_window("cycle_time_windows"),
            min_cycle_gap_h: f.int("min_cycle_gap_h", 0)?,
            cycles_completed_measurement_key: f.opt_str("cycles_completed_measurement_key", None)?,
            load_profile_power_w,
            load_profile_interval_seconds: f.opt_int("load_profile_interval_seconds", None)?,
            schedule_mode: match f.get("schedule_mode") {
                None => "ONCE".into(),
                Some(v) => py_str_enum(v, &["ONCE", "DAILY"]).map_err(|e| f.err("schedule_mode", e))?,
            },
            time_windows: opt_window("time_windows"),
            earliest_start_datetime: f.opt_dt("earliest_start_datetime", tz)?,
            deadline_datetime: f.opt_dt("deadline_datetime", tz)?,
            deadline_policy: match f.get("deadline_policy") {
                None => "BEST_EFFORT".into(),
                Some(v) => py_str_enum(v, &["BEST_EFFORT", "STRICT"]).map_err(|e| f.err("deadline_policy", e))?,
            },
        };
        if let Some(x) = a.consumption_wh {
            f.bound(check_gt("consumption_wh", x as f64, 0.0))?;
        }
        if let Some(x) = a.duration_h {
            f.bound(check_gt("duration_h", x as f64, 0.0))?;
            f.bound(check_le("duration_h", x as f64, 24.0))?;
        }
        f.bound(check_ge("num_cycles", a.num_cycles as f64, 1.0))?;
        f.bound(check_ge("min_cycle_gap_h", a.min_cycle_gap_h as f64, 0.0))?;
        if let Some(x) = a.load_profile_interval_seconds {
            f.bound(check_gt("load_profile_interval_seconds", x as f64, 0.0))?;
        }
        validate_load_definition(&a.load_profile_power_w, a.load_profile_interval_seconds, a.consumption_wh, a.duration_h)
            .map_err(|e| f.err("", format!("Value error, {e}")))?;
        if let (Some(e), Some(d)) = (&a.earliest_start_datetime, &a.deadline_datetime) {
            if d <= e {
                return Err(f.err(
                    "",
                    format!("Value error, deadline_datetime {} must be after earliest_start_datetime {}.", zeit::iso(d), zeit::iso(e)),
                ));
            }
        }
        Ok(a)
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("device_id".into(), json!(self.device_id));
        m.insert("consumption_wh".into(), json!(self.consumption_wh));
        m.insert("duration_h".into(), json!(self.duration_h));
        m.insert("num_cycles".into(), json!(self.num_cycles));
        m.insert("cycle_time_windows".into(), self.cycle_time_windows.clone().unwrap_or(Value::Null));
        m.insert("min_cycle_gap_h".into(), json!(self.min_cycle_gap_h));
        m.insert("cycles_completed_measurement_key".into(), json!(self.cycles_completed_measurement_key));
        m.insert("load_profile_power_w".into(), json!(self.load_profile_power_w));
        m.insert("load_profile_interval_seconds".into(), json!(self.load_profile_interval_seconds));
        m.insert("schedule_mode".into(), json!(self.schedule_mode));
        m.insert("time_windows".into(), self.time_windows.clone().unwrap_or(Value::Null));
        m.insert("earliest_start_datetime".into(), dt_json(&self.earliest_start_datetime));
        m.insert("deadline_datetime".into(), dt_json(&self.deadline_datetime));
        m.insert("deadline_policy".into(), json!(self.deadline_policy));
        m.insert("effective_num_cycles".into(), json!(self.effective_num_cycles().unwrap_or(self.num_cycles)));
        m.insert("measurement_keys".into(), json!([self.cycles_key()]));
        Value::Object(m)
    }
}

/// `validate_home_appliance_load_definition`.
pub fn validate_load_definition(
    profile: &Option<Vec<f64>>,
    interval: Option<i64>,
    consumption_wh: Option<i64>,
    duration_h: Option<i64>,
) -> Result<(), String> {
    let partial = consumption_wh.is_some() || duration_h.is_some();
    let full = consumption_wh.is_some() && duration_h.is_some();
    if profile.is_some() && partial {
        return Err("Conflicting home appliance load definition: provide either load_profile_power_w or consumption_wh together with duration_h, not both.".into());
    }
    let Some(p) = profile else {
        if !full {
            return Err(
                "Incomplete home appliance load definition: provide a full load_profile_power_w or both consumption_wh and duration_h."
                    .into(),
            );
        }
        return Ok(());
    };
    if let Some(i) = interval {
        if i <= 0 {
            return Err("load_profile_interval_seconds must be greater than zero.".into());
        }
    }
    if p.is_empty() {
        return Err("load_profile_power_w must not be empty.".into());
    }
    for x in p {
        if !x.is_finite() {
            return Err("load_profile_power_w must contain only finite values (no NaN or infinity).".into());
        }
        if *x < 0.0 {
            return Err("load_profile_power_w must not contain negative values.".into());
        }
    }
    Ok(())
}

/// `DevicesCommonSettings`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Devices {
    pub batteries: Option<Vec<BatteryCfg>>,
    pub max_batteries: Option<i64>,
    pub electric_vehicles: Option<Vec<BatteryCfg>>,
    pub max_electric_vehicles: Option<i64>,
    pub inverters: Option<Vec<InverterCfg>>,
    pub max_inverters: Option<i64>,
    pub home_appliances: Vec<ApplianceCfg>,
    pub max_home_appliances: Option<i64>,
}

impl Devices {
    /// Alle Messwert-Schlüssel der Geräte (`measurement_keys`).
    pub fn measurement_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for b in self.batteries.iter().flatten().chain(self.electric_vehicles.iter().flatten()) {
            keys.extend(b.measurement_keys());
        }
        for i in self.inverters.iter().flatten() {
            keys.extend(i.measurement_keys());
        }
        for a in &self.home_appliances {
            keys.push(a.cycles_key());
        }
        keys
    }
}

/// Gerätekarte prüfen (`validate_device_ids`: device_id = Schlüssel, Standard = Schlüssel).
fn device_map<T>(
    v: Option<&Value>,
    section: &str,
    optional: bool,
    build: impl Fn(&str, &Value) -> Result<T, String>,
    id_of: impl Fn(&T) -> &str,
) -> Result<Option<Vec<T>>, String> {
    let v = match v {
        None => return Ok(if optional { None } else { Some(Vec::new()) }),
        Some(Value::Null) if optional => return Ok(None),
        Some(v) => v,
    };
    let obj = v
        .as_object()
        .ok_or_else(|| format!("1 validation error for DevicesCommonSettings\n{section}\n  Input should be a valid dictionary"))?;
    let mut out = Vec::with_capacity(obj.len());
    for (key, dev) in obj {
        let mut d = dev.clone();
        if let Value::Object(m) = &mut d {
            m.entry("device_id").or_insert_with(|| Value::String(key.clone()));
        }
        let built = build(key, &d)?;
        if id_of(&built) != key {
            return Err(format!(
                "1 validation error for DevicesCommonSettings\n{section}\n  Value error, device_id '{}' must match map key '{key}'",
                id_of(&built)
            ));
        }
        out.push(built);
    }
    Ok(Some(out))
}

// ---------------------------------------------------------------------------------------------
// Gesamtkonfiguration
// ---------------------------------------------------------------------------------------------

/// Die ausgewertete Konfiguration.
#[derive(Debug, Clone)]
pub struct EosConfig {
    /// Explizit gesetzte Werte (Pfadbaum, wie EOS' Laufzeit-Einstellungen).
    tree: Map<String, Value>,
    /// Zeitzone für zeitzonenlose Angaben (= Lauf-Zeitzone).
    pub local_tz: Tz,
    pub timezone_override: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub algorithm: String,
    pub self_consumption_interpolator: String,
    pub genetic: GeneticSettings,
    pub devices: Devices,
    pub prediction_hours: Option<i64>,
    pub prediction_historic_hours: Option<i64>,
    pub measurement_historic_hours: Option<i64>,
    /// Messwert-Schlüssel aus `measurement.*_keys`.
    pub measurement_cfg_keys: Vec<String>,
    pub pvforecast_provider: Option<String>,
    pub load_provider: Option<String>,
    pub elecprice_provider: Option<String>,
    pub feedintariff_provider: Option<String>,
    pub direct_marketing_enabled: bool,
    pub ems_mode: String,
    pub ems_interval: f64,
    pub ems_startup_delay: f64,
    pub ems_notify_url: Option<String>,
    /// Gesetzte Import-Quellen (`*/…import/import_json|import_file_path`), die EOS beim
    /// Prognose-Update einlesen würde (nicht unterstützt).
    pub import_sources: Vec<String>,
}

impl EosConfig {
    /// Frische EOS-Konfiguration (alle Standardwerte).
    pub fn new(local_tz: Tz) -> EosConfig {
        match Self::evaluate(Map::new(), local_tz) {
            Ok(c) => c,
            Err(e) => panic!("EOS-Standardkonfiguration ungültig: {e}"),
        }
    }

    /// `PUT /v1/config/<path>`: Wert setzen und prüfen. Bei Fehler bleibt alles beim Alten;
    /// die Meldung entspricht EOS' `detail` sinngemäß.
    pub fn apply(&mut self, path: &str, value: &Value) -> Result<(), String> {
        let parts: Vec<&str> = path.trim_matches('/').split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Err("empty configuration path".into());
        }
        check_known_path(&parts)?;
        let mut value = value.clone();
        if parts == ["optimization"] {
            value = normalize_genetic_settings(value);
        }
        let mut tree = self.tree.clone();
        set_path(&mut tree, &parts, value)?;
        let next = Self::evaluate(tree, self.local_tz).map_err(|e| format!("Error updating model: {e}"))?;
        *self = next;
        Ok(())
    }

    fn evaluate(tree: Map<String, Value>, local_tz: Tz) -> Result<EosConfig, String> {
        let empty = Map::new();
        let section = |name: &str| -> Result<&Map<String, Value>, String> {
            match tree.get(name) {
                None | Some(Value::Null) => Ok(&empty),
                Some(Value::Object(m)) => Ok(m),
                Some(_) => Err(format!("{name}: Input should be a valid dictionary")),
            }
        };
        // general
        let g = Fields { obj: section("general")?, model: "GeneralSettings" };
        let timezone_override = match g.get("timezone_override") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let name = py_str(v).map_err(|e| g.err("timezone_override", e))?;
                if name.parse::<Tz>().is_err() {
                    return Err(g.err("timezone_override", format!("Value error, Unknown timezone '{name}'.")));
                }
                Some(canonical_tz(&name))
            }
        };
        let latitude = g.opt_float("latitude", Some(52.52))?;
        let longitude = g.opt_float("longitude", Some(13.405))?;
        if let Some(x) = latitude {
            g.bound(check_ge("latitude", x, -90.0))?;
            g.bound(check_le("latitude", x, 90.0))?;
        }
        if let Some(x) = longitude {
            g.bound(check_ge("longitude", x, -180.0))?;
            g.bound(check_le("longitude", x, 180.0))?;
        }

        // optimization
        let o = section("optimization")?;
        let of = Fields { obj: o, model: "OptimizationCommonSettings" };
        let algorithm = match o.get("algorithm") {
            None => "GENETIC".into(),
            Some(v) => py_str_enum(v, &["GENETIC", "GENETIC0"]).map_err(|e| of.err("algorithm", e))?,
        };
        let self_consumption_interpolator = match o.get("self_consumption_interpolator") {
            None => "scipy".into(),
            Some(v) => py_str_enum(v, &["scipy", "numpy"]).map_err(|e| of.err("self_consumption_interpolator", e))?,
        };
        let genetic = match o.get("genetic") {
            None | Some(Value::Null) => genetic_settings(&Map::new())?,
            Some(Value::Object(m)) => genetic_settings(m)?,
            Some(_) => return Err(of.err("genetic", "Input should be a valid dictionary or instance of GeneticCommonSettings".into())),
        };

        // devices
        let d = section("devices")?;
        let df = Fields { obj: d, model: "DevicesCommonSettings" };
        let max = |k: &str| -> Result<Option<i64>, String> {
            let x = df.opt_int(k, None)?;
            if let Some(x) = x {
                df.bound(check_ge(k, x as f64, 0.0))?;
            }
            Ok(x)
        };
        let devices = Devices {
            batteries: device_map(d.get("batteries"), "batteries", true, |k, v| BatteryCfg::from_value(k, v, local_tz), |b| &b.device_id)?,
            max_batteries: max("max_batteries")?,
            electric_vehicles: device_map(
                d.get("electric_vehicles"),
                "electric_vehicles",
                true,
                |k, v| BatteryCfg::from_value(k, v, local_tz),
                |b| &b.device_id,
            )?,
            max_electric_vehicles: max("max_electric_vehicles")?,
            inverters: device_map(d.get("inverters"), "inverters", true, InverterCfg::from_value, |b| &b.device_id)?,
            max_inverters: max("max_inverters")?,
            home_appliances: device_map(
                d.get("home_appliances"),
                "home_appliances",
                false,
                |k, v| ApplianceCfg::from_value(k, v, local_tz),
                |b| &b.device_id,
            )?
            .unwrap_or_default(),
            max_home_appliances: max("max_home_appliances")?,
        };

        // prediction
        let p = Fields { obj: section("prediction")?, model: "PredictionCommonSettings" };
        let prediction_hours = p.opt_int("hours", Some(48))?;
        let prediction_historic_hours = p.opt_int("historic_hours", Some(48))?;
        for (n, x) in [("hours", prediction_hours), ("historic_hours", prediction_historic_hours)] {
            if let Some(x) = x {
                p.bound(check_ge(n, x as f64, 0.0))?;
            }
        }

        // measurement
        let m = section("measurement")?;
        let mf = Fields { obj: m, model: "MeasurementCommonSettings" };
        let measurement_historic_hours = mf.opt_int("historic_hours", Some(2 * 365 * 24))?;
        let mut measurement_cfg_keys = Vec::new();
        for name in ["load_emr_keys", "grid_export_emr_keys", "grid_import_emr_keys", "pv_production_emr_keys"] {
            match m.get(name) {
                None | Some(Value::Null) => {}
                Some(Value::Array(items)) => {
                    for it in items {
                        measurement_cfg_keys.push(py_str(it).map_err(|e| mf.err(name, e))?);
                    }
                }
                Some(_) => return Err(mf.err(name, "Input should be a valid list".into())),
            }
        }
        if let Some(Value::Object(ch)) = m.get("channels") {
            measurement_cfg_keys.extend(ch.keys().cloned());
        }

        // Prognose-Provider
        let provider = |sec: &str, allowed: &[&str], kind: &str| -> Result<Option<String>, String> {
            let s = section(sec)?;
            match s.get("provider") {
                None | Some(Value::Null) => Ok(None),
                Some(v) => {
                    let name = py_str(v).map_err(|e| format!("{sec}.provider: {e}"))?;
                    if allowed.contains(&name.as_str()) {
                        Ok(Some(name))
                    } else {
                        Err(format!(
                            "{sec}.provider: Value error, Provider '{name}' is not a valid {kind} provider: {}.",
                            py_list_repr(&allowed.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                        ))
                    }
                }
            }
        };
        let pvforecast_provider = provider("pvforecast", PV_PROVIDERS, "PV forecast")?;
        let load_provider = provider("load", LOAD_PROVIDERS, "load")?;
        let elecprice_provider = provider("elecprice", ELECPRICE_PROVIDERS, "electricity price")?;
        let feedintariff_provider = provider("feedintariff", FEEDIN_PROVIDERS, "feed in tariff")?;
        let ff = Fields { obj: section("feedintariff")?, model: "FeedInTariffCommonSettings" };
        let direct_marketing_enabled = ff.bool("direct_marketing_enabled", false)?;
        let mut import_sources = Vec::new();
        for (sec, sub) in [
            ("pvforecast", "pvforecastimport"),
            ("load", "loadimport"),
            ("elecprice", "elecpriceimport"),
            ("feedintariff", "feedintariffimport"),
        ] {
            if let Some(Value::Object(s)) = section(sec)?.get(sub) {
                for k in ["import_file_path", "import_json"] {
                    if matches!(s.get(k), Some(v) if !v.is_null()) {
                        import_sources.push(format!("{sec}/{sub}/{k}"));
                    }
                }
            }
        }

        // ems
        let e = Fields { obj: section("ems")?, model: "EnergyManagementCommonSettings" };
        let ems_startup_delay = e.float("startup_delay", 5.0)?;
        e.bound(check_ge("startup_delay", ems_startup_delay, 1.0))?;
        let ems_interval = e.float("interval", 300.0)?;
        e.bound(check_ge("interval", ems_interval, 60.0))?;
        let ems_mode = match e.get("mode") {
            None => "DISABLED".into(),
            Some(v) => py_str_enum(v, &["OPTIMIZATION", "PREDICTION", "DISABLED"]).map_err(|x| e.err("mode", x))?,
        };
        let ems_notify_url = match e.opt_str("notify_url", None)? {
            None => None,
            Some(u) if u.trim().is_empty() => None,
            Some(u) => {
                let u = u.trim().to_string();
                if !(u.starts_with("http://") || u.starts_with("https://")) {
                    return Err(e.err("notify_url", "Value error, notify_url must be an http:// or https:// URL".into()));
                }
                Some(u)
            }
        };

        Ok(EosConfig {
            tree,
            local_tz,
            timezone_override,
            latitude,
            longitude,
            algorithm,
            self_consumption_interpolator,
            genetic,
            devices,
            prediction_hours,
            prediction_historic_hours,
            measurement_historic_hours,
            measurement_cfg_keys,
            pvforecast_provider,
            load_provider,
            elecprice_provider,
            feedintariff_provider,
            direct_marketing_enabled,
            ems_mode,
            ems_interval,
            ems_startup_delay,
            ems_notify_url,
            import_sources,
        })
    }

    /// `general.timezone`: `timezone_override`, sonst aus Breite/Länge. Die Nachschlage-Tabelle
    /// (timezonefinder) gibt es hier nicht – nur EOS' Standardort (Berlin) wird erkannt.
    pub fn timezone_name(&self) -> Result<Option<String>, String> {
        if let Some(tz) = &self.timezone_override {
            return Ok(Some(tz.clone()));
        }
        match (self.latitude, self.longitude) {
            (Some(lat), Some(lon)) if lat != 0.0 && lon != 0.0 => {
                if lat == 52.52 && lon == 13.405 {
                    Ok(Some("Europe/Berlin".into()))
                } else {
                    Err("timezone lookup from general.latitude/longitude is not supported; set general/timezone_override".into())
                }
            }
            _ => Ok(None),
        }
    }

    /// Lauf-Zeitzone.
    pub fn timezone(&self) -> Result<Tz, String> {
        match self.timezone_name()? {
            Some(name) => name.parse::<Tz>().map_err(|_| format!("Unknown timezone '{name}'.")),
            None => Err("general.timezone is not set (no timezone_override and no location)".into()),
        }
    }

    /// Alle in EOS gültigen Messwert-Schlüssel (`measurement.record_keys`, ohne `date_time`).
    pub fn measurement_keys(&self) -> Vec<String> {
        let mut keys = self.measurement_cfg_keys.clone();
        keys.extend(self.devices.measurement_keys());
        keys
    }

    /// Was `GET /v1/config` eines EOS 0.4 (Referenz db8aa0a7) für diese Einstellungen antwortet –
    /// die Abschnitte, die DVhub liest (`eos-capabilities.js`, `eos-remote-profile.js`) bzw.
    /// die den Lauf bestimmen. Andere Abschnitte (server, database, logging, …) fehlen.
    pub fn effective_json(&self) -> Value {
        let tz_name = self.timezone_name().ok().flatten();
        let general = json!({
            "latitude": self.latitude,
            "longitude": self.longitude,
            "timezone_override": self.timezone_override,
            "timezone": tz_name,
        });
        let mut genetic = serde_json::to_value(&self.genetic).unwrap_or(Value::Null);
        if let Value::Object(m) = &mut genetic {
            m.insert("horizon".into(), json!(self.genetic.horizon()));
        }
        let optimization = json!({
            "algorithm": self.algorithm,
            "genetic": genetic,
            "self_consumption_interpolator": self.self_consumption_interpolator,
            "algorithms": ["GENETIC", "GENETIC0"],
        });
        let map = |list: &Option<Vec<Value>>| -> Value {
            match list {
                None => Value::Null,
                Some(items) => {
                    let mut m = Map::new();
                    for it in items {
                        let id = it.get("device_id").and_then(Value::as_str).unwrap_or_default().to_string();
                        m.insert(id, it.clone());
                    }
                    Value::Object(m)
                }
            }
        };
        let d = &self.devices;
        let devices = json!({
            "batteries": map(&d.batteries.as_ref().map(|l| l.iter().map(BatteryCfg::to_json).collect())),
            "max_batteries": d.max_batteries,
            "electric_vehicles": map(&d.electric_vehicles.as_ref().map(|l| l.iter().map(BatteryCfg::to_json).collect())),
            "max_electric_vehicles": d.max_electric_vehicles,
            "inverters": map(&d.inverters.as_ref().map(|l| l.iter().map(InverterCfg::to_json).collect())),
            "max_inverters": d.max_inverters,
            "home_appliances": map(&Some(d.home_appliances.iter().map(ApplianceCfg::to_json).collect())),
            "max_home_appliances": d.max_home_appliances,
            "measurement_keys": d.measurement_keys(),
        });
        let ems = json!({
            "startup_delay": self.ems_startup_delay,
            "interval": self.ems_interval,
            "mode": self.ems_mode,
            "notify_url": self.ems_notify_url,
            "modes": ["DISABLED", "PREDICTION", "OPTIMIZATION"],
        });
        json!({
            "general": general,
            "optimization": optimization,
            "devices": devices,
            "ems": ems,
            "prediction": { "hours": self.prediction_hours, "historic_hours": self.prediction_historic_hours },
            "measurement": { "historic_hours": self.measurement_historic_hours },
            "pvforecast": { "provider": self.pvforecast_provider },
            "load": { "provider": self.load_provider },
            "elecprice": { "provider": self.elecprice_provider },
            "feedintariff": { "provider": self.feedintariff_provider, "direct_marketing_enabled": self.direct_marketing_enabled },
        })
    }
}

/// UTC-Aliasse wie `_canonicalize_tz_name`.
fn canonical_tz(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "utc" | "gmt" | "z" | "etc/utc" | "etc/gmt" | "etc/gmt+0" | "etc/gmt-0" | "etc/gmt0" | "etc/greenwich" | "etc/universal"
        | "etc/zulu" => "UTC".into(),
        _ => name.to_string(),
    }
}

/// `GeneticCommonSettings` aus einem Objekt (fehlende Felder: Standard), mit allen Schranken.
fn genetic_settings(g: &Map<String, Value>) -> Result<GeneticSettings, String> {
    let f = Fields { obj: g, model: "GeneticCommonSettings" };
    let d = GeneticSettings::default();
    let interval_sec = match g.get("interval_sec") {
        None => d.interval_sec,
        Some(v) => py_int_literal(v, &[900, 3600]).map_err(|e| f.err("interval_sec", e))?,
    };
    let s = GeneticSettings {
        interval_sec,
        horizon_hours: f.int("horizon_hours", d.horizon_hours)?,
        individuals: f.opt_int("individuals", d.individuals)?,
        generations: f.opt_int("generations", d.generations)?,
        seed: f.opt_int("seed", None)?,
        fitness_cache_max_entries: f.opt_int("fitness_cache_max_entries", None)?,
        workers: f.opt_int("workers", None)?,
        pin_workers: f.bool("pin_workers", true)?,
        measurement_max_age_seconds: f.int("measurement_max_age_seconds", d.measurement_max_age_seconds)?,
        tail_horizon_hours: f.int("tail_horizon_hours", d.tail_horizon_hours)?,
        terminal_value_mode: match g.get("terminal_value_mode") {
            None => TerminalValueMode::Auto,
            Some(v) => match py_str_enum(v, &["AUTO", "FIXED"]).map_err(|e| f.err("terminal_value_mode", e))?.as_str() {
                "FIXED" => TerminalValueMode::Fixed,
                _ => TerminalValueMode::Auto,
            },
        },
        terminal_value_euro_per_kwh: f.float("terminal_value_euro_per_kwh", 0.0)?,
        terminal_value_window_hours: f.int("terminal_value_window_hours", d.terminal_value_window_hours)?,
        penalties: match g.get("penalties") {
            None => d.penalties.clone(),
            Some(Value::Object(m)) => {
                // `_reject_bool_penalty` (vor der Wandlung, die einen Wahrheitswert sonst als 1.0 läse).
                if let Some(Value::Bool(b)) = m.get("grid_import_limit_excess") {
                    return Err(f.err(
                        "penalties",
                        format!("Value error, penalties.grid_import_limit_excess must be a number, got {}.", py_bool_repr(*b)),
                    ));
                }
                let mut out = Map::new();
                for (k, v) in m {
                    let val = match v {
                        Value::Number(_) | Value::String(_) => v.clone(),
                        Value::Bool(b) => json!(if *b { 1.0 } else { 0.0 }),
                        _ => return Err(f.err(&format!("penalties.{k}"), "Input should be a valid number".into())),
                    };
                    out.insert(k.clone(), val);
                }
                validate_grid_import_limit_penalty(&out).map_err(|e| f.err("penalties", format!("Value error, {e}")))?;
                out
            }
            Some(_) => return Err(f.err("penalties", "Input should be a valid dictionary".into())),
        },
    };
    f.bound(check_ge("horizon_hours", s.horizon_hours as f64, 0.0))?;
    for (n, x, lo) in [
        ("individuals", s.individuals, 10.0),
        ("generations", s.generations, 10.0),
        ("seed", s.seed, 0.0),
        ("fitness_cache_max_entries", s.fitness_cache_max_entries, 0.0),
        ("workers", s.workers, 1.0),
    ] {
        if let Some(x) = x {
            f.bound(check_ge(n, x as f64, lo))?;
        }
    }
    f.bound(check_gt("measurement_max_age_seconds", s.measurement_max_age_seconds as f64, 0.0))?;
    f.bound(check_ge("tail_horizon_hours", s.tail_horizon_hours as f64, 0.0))?;
    f.bound(check_ge("terminal_value_window_hours", s.terminal_value_window_hours as f64, 1.0))?;
    Ok(s)
}

/// `normalize_genetic_settings` (alte flache GENETIC-Schlüssel unter `optimization`).
pub fn normalize_genetic_settings(value: Value) -> Value {
    let Value::Object(mut result) = value else {
        return value;
    };
    const FEATURE: [&str; 5] = [
        "tail_horizon_hours",
        "terminal_value_mode",
        "terminal_value_euro_per_kwh",
        "terminal_value_window_hours",
        "measurement_max_age_seconds",
    ];
    let is_genetic = result.get("algorithm").and_then(Value::as_str) == Some("GENETIC") || FEATURE.iter().any(|k| result.contains_key(*k));
    let any = FEATURE.iter().chain(["interval", "horizon_hours"].iter()).any(|k| result.contains_key(*k));
    if !is_genetic || !any {
        return Value::Object(result);
    }
    let mut nested = match result.get("genetic") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for key in FEATURE.iter().chain(["interval", "horizon_hours"].iter()) {
        if let Some(v) = result.remove(*key) {
            let target = if *key == "interval" { "interval_sec" } else { key };
            nested.entry(target.to_string()).or_insert(v);
        }
    }
    result.insert("genetic".into(), Value::Object(nested));
    Value::Object(result)
}

/// `PUT /v1/config/<path>`: nur den Pfad gegen das EOS-Schema prüfen (Wert ungeprüft). Für die
/// Fassade, die einen Pfad, den EOS ablehnt, gar nicht erst speichert.
pub fn check_config_path(path: &str) -> Result<(), String> {
    let parts: Vec<&str> = path.trim_matches('/').split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err("empty configuration path".into());
    }
    check_known_path(&parts)
}

/// Pfad gegen das EOS-Schema prüfen, soweit es hier modelliert ist. Meldung wie rc3s
/// `_get_key_types` („Field '…' does not exist in model '…'.“, Referenzfälle `err_put_unknown_paths`,
/// `fullcharge_deep_path_rejected`); rc3 antwortet auf jeden abgelehnten PUT mit 400.
fn check_known_path(parts: &[&str]) -> Result<(), String> {
    let missing = |f: &str, model: &str| Err(format!("Field '{f}' does not exist in model '{model}'."));
    if !SECTIONS.contains(&parts[0]) {
        return missing(parts[0], "ConfigEOS");
    }
    match parts {
        ["general", k, ..] if !GENERAL_FIELDS.contains(k) => missing(k, "GeneralSettings"),
        ["optimization", k, rest @ ..] => match *k {
            "algorithm" | "self_consumption_interpolator" | "genetic0" => Ok(()),
            "genetic" => match rest.first() {
                Some(f) if !GENETIC_FIELDS.contains(f) => missing(f, "GeneticCommonSettings"),
                _ => Ok(()),
            },
            _ => missing(k, "OptimizationCommonSettings"),
        },
        ["devices", k, ..] if !DEVICES_FIELDS.contains(k) => missing(k, "DevicesCommonSettings"),
        ["devices", "batteries" | "electric_vehicles", _, f, ..] if !BATTERY_FIELDS.contains(f) => missing(f, "BatteriesCommonSettings"),
        ["devices", "inverters", _, f, ..] if !INVERTER_FIELDS.contains(f) => missing(f, "InverterCommonSettings"),
        ["devices", "home_appliances", _, f, ..] if !APPLIANCE_FIELDS.contains(f) => missing(f, "HomeApplianceCommonSettings"),
        // Unter einem Zahlenfeld (z. B. `devices/max_batteries/x`) gibt es keinen Schlüssel; der ganze
        // Abschnitt `devices` und alles unter den Gerätekarten ist erlaubt (Review 9f70eb5 [P2]).
        ["devices", k, sub, ..] if !matches!(*k, "batteries" | "electric_vehicles" | "inverters" | "home_appliances") => {
            Err(format!("Key '{sub}' not found in model."))
        }
        ["prediction", k, ..] if !matches!(*k, "hours" | "historic_hours") => missing(k, "PredictionCommonSettings"),
        ["ems", k, ..] if !matches!(*k, "startup_delay" | "interval" | "mode" | "notify_url") => {
            missing(k, "EnergyManagementCommonSettings")
        }
        _ => Ok(()),
    }
}

/// Wert unter `parts` im Baum ersetzen (Zwischenknoten werden angelegt).
fn set_path(tree: &mut Map<String, Value>, parts: &[&str], value: Value) -> Result<(), String> {
    let (first, rest) = parts.split_first().ok_or("empty path")?;
    if rest.is_empty() {
        tree.insert((*first).to_string(), value);
        return Ok(());
    }
    let entry = tree.entry((*first).to_string()).or_insert_with(|| Value::Object(Map::new()));
    match entry {
        Value::Object(m) => set_path(m, rest, value),
        Value::Null => {
            *entry = Value::Object(Map::new());
            match entry {
                Value::Object(m) => set_path(m, rest, value),
                _ => Err("unreachable".into()),
            }
        }
        Value::Array(items) => {
            let idx: usize = rest[0].parse().map_err(|_| format!("Invalid list index '{}'", rest[0]))?;
            if rest.len() == 1 {
                if idx < items.len() {
                    items[idx] = value;
                    return Ok(());
                }
                return Err(format!("list index {idx} out of range (extending lists is not supported)"));
            }
            match items.get_mut(idx) {
                Some(Value::Object(m)) => set_path(m, &rest[1..], value),
                _ => Err(format!("list index {idx} out of range")),
            }
        }
        _ => Err(format!("Cannot set '{}' below a scalar value", parts.join("/"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn berlin() -> Tz {
        "Europe/Berlin".parse().unwrap_or(Tz::UTC)
    }

    #[test]
    fn standardwerte() {
        let c = EosConfig::new(berlin());
        assert_eq!(c.genetic.interval_sec, 3600);
        assert_eq!(c.prediction_hours, Some(48));
        assert_eq!(c.timezone_name(), Ok(Some("Europe/Berlin".into())));
        assert_eq!(c.ems_mode, "DISABLED");
        assert!(c.devices.batteries.is_none());
    }

    #[test]
    fn abgelehnter_wert_bleibt_nicht_stehen() {
        let mut c = EosConfig::new(berlin());
        assert!(c.apply("optimization/genetic/interval_sec", &json!(1800)).is_err());
        assert!(c.apply("optimization/genetic/interval_sec", &json!("900")).is_err());
        assert_eq!(c.genetic.interval_sec, 3600);
        assert!(c.apply("optimization/genetic/interval_sec", &json!(900.0)).is_ok());
        assert_eq!(c.genetic.interval_sec, 900);
        assert!(c.apply("optimization/genetic/individuals", &json!(5)).is_err());
        assert!(c.apply("optimization/genetic/nonsense", &json!(5)).is_err());
        assert!(c.apply("nonsense/x", &json!(5)).is_err());
        assert!(c.apply("server/port", &json!(8503)).is_ok());
    }

    #[test]
    fn geraete_pruefung() {
        let mut c = EosConfig::new(berlin());
        let bad = json!({"battery1": {"capacity_wh": 1000, "min_soc_percentage": 50, "max_soc_percentage": 40}});
        assert!(c.apply("devices/batteries", &bad).is_err());
        let frac = json!({"battery1": {"capacity_wh": 1000.5}});
        assert!(c.apply("devices/batteries", &frac).is_err());
        let mismatch = json!({"battery1": {"device_id": "battery2"}});
        assert!(c.apply("devices/batteries", &mismatch).is_err());
        let ok = json!({"battery1": {"capacity_wh": 1000, "charge_rates": [1.0, 0.5, 0.5, 0.0]}});
        assert!(c.apply("devices/batteries", &ok).is_ok());
        let b = &c.devices.batteries.as_ref().map(|l| l[0].clone());
        assert_eq!(b.as_ref().map(|b| b.charge_rates.clone()), Some(vec![0.0, 0.5, 1.0]));
        let curve = json!({"inverter1": {"max_power_w": 1000, "dc_to_ac_efficiency_curve": [[0.5, 0.9], [0.4, 0.95]]}});
        assert!(c.apply("devices/inverters", &curve).is_err());
        let app = json!({"dw": {"consumption_wh": 1000, "duration_h": 2, "earliest_start_datetime": "2026-11-10T12:00:00+01:00", "deadline_datetime": "2026-11-10T11:00:00+01:00"}});
        assert!(c.apply("devices/home_appliances", &app).is_err());
        assert!(c.apply("devices/home_appliances", &Value::Null).is_err());
    }

    /// Python `repr()` für Meldungen (Review 27a9764 [P3]): nicht druckbare Zeichen als `\xNN`,
    /// `\uNNNN`, `\UNNNNNNNN` (Werte mit CPython 3.13 nachgesehen).
    #[test]
    fn python_repr_von_text_und_zahl() {
        assert_eq!(py_str_repr("abc"), "'abc'");
        assert_eq!(py_str_repr("it's"), "\"it's\"");
        assert_eq!(py_str_repr("a'\""), "'a\\'\"'");
        assert_eq!(py_str_repr("a\u{1}"), "'a\\x01'");
        assert_eq!(py_str_repr("\u{7f}\u{a0}\u{ad}"), "'\\x7f\\xa0\\xad'");
        assert_eq!(py_str_repr("\u{200b}\u{2028}\u{feff}"), "'\\u200b\\u2028\\ufeff'");
        assert_eq!(py_str_repr("\u{e000}\u{f0000}"), "'\\ue000\\U000f0000'");
        assert_eq!(py_str_repr("ä€ \t\\"), "'ä€ \\t\\\\'");
        assert_eq!(py_float_repr(1e20), "1e+20");
        assert_eq!(py_float_repr(1.5e-5), "1.5e-05");
        assert_eq!(py_float_repr(1e15), "1000000000000000.0");
        assert_eq!(py_float_repr(0.0001), "0.0001");
        assert_eq!(py_float_text(" 1_000 "), Some(1000.0));
        assert_eq!(py_float_text("1__0"), None);
    }

    #[test]
    fn alte_flache_genetic_schluessel() {
        let v = normalize_genetic_settings(json!({"algorithm": "GENETIC", "interval": 900, "tail_horizon_hours": 12}));
        assert_eq!(v["genetic"]["interval_sec"], json!(900));
        assert_eq!(v["genetic"]["tail_horizon_hours"], json!(12));
        assert!(v.get("interval").is_none());
    }
}
