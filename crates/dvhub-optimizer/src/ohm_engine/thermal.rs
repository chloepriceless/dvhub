//! Wärmegeräte der Planungsaufgabe (Port von `optimization/request/thermal.py`, `thermal/planninginput.py`,
//! `thermal/thermaldistribution.py`, `thermal/thermallearning.py`, `thermal/thermalcomfort.py` und der Einstellungsmodelle
//! `devices/settings/heatsourcesettings.py`, `thermal/thermalsettings.py`; OHMRAKEL-Release fab6332f).
//!
//! Je aktivierter Wärmepumpen-Quelle mit Zone entsteht ein Wärmegerät (`ThermalParams` als Kern-JSON). Was fehlt oder nicht
//! zusammenpasst, lässt die Quelle mit der Warnung `thermal_not_planned` (Text wie Python) aus der Planung, die Geräte
//! Akku/Auto/Haushaltsgerät bleiben erhalten. Was dieser Port nicht kann, ist [`Resolve::Unsupported`] – nie ein stiller Ersatz.
//!
//! Nicht portiert (Unsupported): Katalog-Voreinstellungen der Wärmepumpe (`heat_pump.preset`), der Anbieter
//! `PresenceHistory` selbst (der Motor reicht ihn über [`ThermalWorld::presence`] herein), gemeldete Abwesenheiten
//! (`PlanningRequest.absences`). Wasser-/Pufferverteilung gibt es auch in Python nicht (`thermal_not_planned`).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::heatpump::{self, CfgError, Defrost, Electrical, HeatingCurve, Profile, Weather};
use super::linalg;
use super::resolve::{Resolve, TimeGrid, at, fl};

/// Schutzmindesttemperatur bei gemeldeter Abwesenheit ohne eigene Vorgabe [°C].
const DEFAULT_ABSENCE_MINIMUM_C: f64 = 14.0;
/// Höchster Raumsollwert des Nutzers, der das Komfortband verschiebt [°C].
const MAX_ROOM_TARGET_C: f64 = 24.0;
/// Boden der „läuft“-Schwelle der Quelle [W].
const RUNNING_THRESHOLD_FLOOR_W: f64 = 50.0;
/// Plätze der Betriebspunkttabelle je Slot.
const MAX_OPERATING_POINTS: usize = 16;
/// Code der Warnung für eine Quelle, die nicht geplant wird.
pub const THERMAL_NOT_PLANNED: &str = "thermal_not_planned";

// ── Eingabe von außen ───────────────────────────────────────────────────────────────────────────

/// Eine Schätzung der Anwesenheit für ein Viertelstunden-Intervall (`PresenceEstimate`, genutzte Felder).
#[derive(Debug, Clone)]
pub struct PresenceEstimate {
    pub probability: Option<f64>,
    pub history_is_provisional: bool,
    /// `unknown`, `history`, `sensor_present`, `sensor_absent`, `manual_comfort`, `manual_away`, `reported_absence`, `reported_return`.
    pub source: String,
}

/// Anwesenheitsanbieter: (Fläche, Beobachtungszeit, Intervallanfänge in Unix-Sekunden) -> Schätzungen.
pub type PresenceFn<'a> = dyn Fn(&str, f64, &[f64]) -> Result<Vec<PresenceEstimate>, String> + 'a;

/// Messwerte, Anwesenheit und Sperren der Wärmeplanung (alles, was Python aus Messspeicher und Vorhersage holt).
pub struct ThermalWorld<'a> {
    /// Alle Meldungen eines Messkanals: (Unix-Sekunden, Wert). `None` = der Kanal ist nicht definiert.
    pub samples: &'a dyn Fn(&str) -> Option<Vec<(f64, f64)>>,
    /// Anwesenheit je Viertelstunde einer Fläche: (Fläche, Beobachtungszeit, Intervallanfänge in Unix-Sekunden).
    /// `None` = der Motor hat keinen Anbieter `PresenceHistory`: braucht eine Zone ihn, ist das [`Resolve::Unsupported`]
    /// (kein stiller Ersatz durch „immer anwesend“).
    pub presence: Option<&'a PresenceFn<'a>>,
    /// Sperrzeiträume je Quelle: (Anfang, Ende) in Unix-Sekunden.
    pub blocks: &'a BTreeMap<String, Vec<(f64, f64)>>,
}

/// Ergebnis: Geräte (in Reihenfolge der Quellen) und Warnungen.
pub struct ThermalOutcome {
    pub devices: Vec<ThermalDevice>,
    pub warnings: Vec<Value>,
}

/// Ein Wärmegerät der Aufgabe (`ThermalDeviceInfo`, `request/thermal.py::_device`).
#[derive(Clone, Debug)]
pub struct ThermalDevice {
    pub source_id: String,
    pub zone_id: String,
    /// `ThermalParams` als Kern-JSON (`problem.thermal[i]`).
    pub params: Value,
    pub comfort_eur_per_kh: f64,
    pub protection_eur_per_kh: f64,
    /// `task.thermal[i].bands`: Betriebsband je Slot (die Wärmepläne lesen es, `solution.py::thermal_plans_of`).
    pub bands: Vec<Band>,
    /// `task.thermal[i].presence_probability`: Prognosewahrscheinlichkeit je Slot; `None` ohne Anwesenheitsprognose.
    pub presence_probability: Option<Vec<Option<f64>>>,
    /// `task.thermal[i].presence_comfort_weight`: wirksames Gewicht je Slot; `None` ohne Anwesenheitsprognose.
    pub presence_comfort_weight: Option<Vec<f64>>,
}

// ── Fehler ──────────────────────────────────────────────────────────────────────────────────────

/// Laufzeitfehler einer Quelle: Python-`ValueError` (→ Warnung) oder außerhalb des Ports (→ Abbruch).
enum Fail {
    Py(String),
    Unsupported(String),
}

impl From<String> for Fail {
    fn from(m: String) -> Fail {
        Fail::Py(m)
    }
}
impl From<&str> for Fail {
    fn from(m: &str) -> Fail {
        Fail::Py(m.to_string())
    }
}

type TR<T> = Result<T, Fail>;

fn invalid<T>(msg: impl Into<String>) -> Result<T, Resolve> {
    Err(Resolve::Invalid(msg.into()))
}

impl From<CfgError> for Resolve {
    fn from(e: CfgError) -> Resolve {
        match e {
            CfgError::Invalid(m) => Resolve::Invalid(m),
            CfgError::Unsupported(m) => Resolve::Unsupported(m),
        }
    }
}

// ── Einstellungen ───────────────────────────────────────────────────────────────────────────────

/// `ThermalComfortBand`: min ≤ Ziel ≤ max.
#[derive(Debug, Clone, Copy)]
pub struct Band {
    pub min: f64,
    pub target: f64,
    pub max: f64,
}

impl Band {
    /// `ThermalComfortBand`: min ≤ Ziel ≤ max.
    fn new(min: f64, target: f64, max: f64) -> Result<Band, String> {
        if !(min <= target && target <= max) {
            return Err("Temperatures must satisfy minimum <= target <= maximum".into());
        }
        Ok(Band { min, target, max })
    }
}

#[derive(Debug, Clone)]
struct Building {
    room_loss_per_hour: f64,
    room_mass_exchange_per_hour: f64,
    mass_capacity_ratio: f64,
    heat_gain_kelvin_per_kwh: f64,
}

#[derive(Debug, Clone)]
struct FanLevel {
    level_id: String,
    conductance_w_per_k: f64,
    electric_power_w: Option<f64>,
    electricity_included_in_cop: Option<bool>,
}

#[derive(Debug, Clone)]
struct Air {
    air_capacity_j_per_k: f64,
    fan_levels: Vec<FanLevel>,
    default_fan_level_id: String,
    circulation_fixed: bool,
}

#[derive(Debug, Clone)]
enum Distribution {
    Direct,
    Air(Air),
    /// Wasser/Puffer: gültig als Konfiguration, in der Planung (auch in Python) nicht verfügbar.
    Water,
}

#[derive(Debug, Clone)]
struct Zone {
    zone_id: String,
    enabled: bool,
    room_temperature_measurement_key: Option<String>,
    presence_area_id: Option<String>,
    /// `ThermalBuildingRC2Parameters`; `None` = nicht gesetzt oder nur das elektrische RC2-Modell.
    model: Option<Building>,
    outdoor_temperature_measurement_key: Option<String>,
    state_history_hours: i64,
    minimum_state_history_hours: i64,
    state_room_observation_window_seconds: Option<i64>,
    comfort: Option<Band>,
    target_measurement_key: Option<String>,
    target_max_age_seconds: i64,
    unoccupied_comfort: Option<Band>,
    absence_minimum_temperature_c: Option<f64>,
    allow_warm_coasting: bool,
    air_temperature_measurement_key: Option<String>,
    distribution: Option<Distribution>,
}

struct HeatPumpCfg {
    /// Aufgelöstes Kennfeld; `None` bei Voreinstellung (`preset`).
    profile: Option<Profile>,
    delivery_temperature_c: Option<f64>,
    source_temperature_c: Option<f64>,
    source_temperature_measurement_key: Option<String>,
    defrost: Defrost,
    electrical: Electrical,
    heating_curve: Option<HeatingCurve>,
}

struct Source {
    id: String,
    kind_heat_pump: bool,
    heat_pump: Option<HeatPumpCfg>,
    enabled: bool,
    max_electric_power_w: f64,
    min_electric_power_w: f64,
    electric_power_measurement_key: Option<String>,
    thermal_power_measurement_key: Option<String>,
    thermal_power_idle_electric_threshold_w: Option<f64>,
    idle_power_tolerance_w: f64,
    zone_ids: Vec<String>,
    comfort_penalty_eur_per_kh: f64,
    shortfall_first: f64,
    shortfall_second: f64,
    protection_penalty_eur_per_kh: f64,
}

fn cfg_only(o: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), Resolve> {
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return invalid(format!("{what}: Extra inputs are not permitted ({k})"));
    }
    Ok(())
}

fn cfg_num(v: Option<&Value>, what: &str) -> Result<Option<f64>, Resolve> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(x) if x.is_finite() => Ok(Some(x)),
            _ => invalid(format!("{what}: Input should be a finite number")),
        },
        _ => invalid(format!("{what}: Input should be a valid number")),
    }
}

fn cfg_text(v: Option<&Value>, what: &str) -> Result<Option<String>, Resolve> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => invalid(format!("{what}: Input should be a valid string")),
    }
}

fn cfg_bool(v: Option<&Value>, default: bool, what: &str) -> Result<bool, Resolve> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => invalid(format!("{what}: Input should be a valid boolean")),
    }
}

fn cfg_int(v: Option<&Value>, what: &str) -> Result<Option<i64>, Resolve> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)) {
            Some(i) => Ok(Some(i)),
            None => invalid(format!("{what}: Input should be a valid integer")),
        },
        _ => invalid(format!("{what}: Input should be a valid integer")),
    }
}

fn nonblank(v: Option<String>, what: &str) -> Result<Option<String>, Resolve> {
    if v.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return invalid(format!("{what}: must not be blank"));
    }
    Ok(v)
}

fn parse_band(v: Option<&Value>, what: &str) -> Result<Option<Band>, Resolve> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(o) = v.as_object() else {
        return invalid(format!("{what}: Input should be an object"));
    };
    cfg_only(o, &["min_temperature_c", "target_temperature_c", "max_temperature_c"], what)?;
    let get = |k: &str| -> Result<f64, Resolve> {
        cfg_num(o.get(k), &format!("{what}.{k}"))?.ok_or_else(|| Resolve::Invalid(format!("{what}.{k}: Field required")))
    };
    Band::new(get("min_temperature_c")?, get("target_temperature_c")?, get("max_temperature_c")?).map(Some).map_err(Resolve::Invalid)
}

fn parse_building(v: &Map<String, Value>, what: &str) -> Result<Option<Building>, Resolve> {
    let pos = |k: &str| -> Result<f64, Resolve> {
        match cfg_num(v.get(k), &format!("{what}.{k}"))? {
            Some(x) if x > 0.0 => Ok(x),
            Some(_) => invalid(format!("{what}.{k}: Input should be greater than 0")),
            None => invalid(format!("{what}.{k}: Field required")),
        }
    };
    if v.contains_key("heat_gain_kelvin_per_kwh") {
        cfg_only(v, &["room_loss_per_hour", "room_mass_exchange_per_hour", "mass_capacity_ratio", "heat_gain_kelvin_per_kwh"], what)?;
        return Ok(Some(Building {
            room_loss_per_hour: pos("room_loss_per_hour")?,
            room_mass_exchange_per_hour: pos("room_mass_exchange_per_hour")?,
            mass_capacity_ratio: pos("mass_capacity_ratio")?,
            heat_gain_kelvin_per_kwh: pos("heat_gain_kelvin_per_kwh")?,
        }));
    }
    if v.contains_key("electric_gain_kelvin_per_kwh") {
        cfg_only(v, &["room_loss_per_hour", "room_mass_exchange_per_hour", "mass_capacity_ratio", "electric_gain_kelvin_per_kwh"], what)?;
        // Gültig, aber kein Gebäudemodell (die Planung verlangt `ThermalBuildingRC2Parameters`).
        for k in ["room_loss_per_hour", "room_mass_exchange_per_hour", "mass_capacity_ratio", "electric_gain_kelvin_per_kwh"] {
            pos(k)?;
        }
        return Ok(None);
    }
    invalid(format!("{what}: Input should be a valid thermal model"))
}

fn parse_distribution(v: Option<&Value>, what: &str) -> Result<Option<Distribution>, Resolve> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(o) = v.as_object() else {
        return invalid(format!("{what}: Input should be an object"));
    };
    match o.get("kind").and_then(Value::as_str) {
        Some("direct") => {
            cfg_only(o, &["kind"], what)?;
            Ok(Some(Distribution::Direct))
        }
        Some("water") => Ok(Some(Distribution::Water)),
        Some("air") => {
            cfg_only(
                o,
                &["kind", "air_capacity_j_per_k", "air_temperature_bounds", "fan_levels", "default_fan_level_id", "circulation_operation"],
                what,
            )?;
            let cap = match cfg_num(o.get("air_capacity_j_per_k"), "air_capacity_j_per_k")? {
                Some(x) if x > 0.0 => x,
                _ => return invalid("air_capacity_j_per_k: Input should be greater than 0"),
            };
            let Some(b) = o.get("air_temperature_bounds").and_then(Value::as_object) else {
                return invalid("air_temperature_bounds: Field required");
            };
            cfg_only(b, &["min_temperature_c", "max_temperature_c"], "air_temperature_bounds")?;
            let (lo, hi) =
                (cfg_num(b.get("min_temperature_c"), "min_temperature_c")?, cfg_num(b.get("max_temperature_c"), "max_temperature_c")?);
            match (lo, hi) {
                (Some(lo), Some(hi)) if lo <= hi => {}
                (Some(_), Some(_)) => return invalid("Distribution temperature minimum must not exceed maximum"),
                _ => return invalid("air_temperature_bounds: Field required"),
            }
            let Some(levels) = o.get("fan_levels").and_then(Value::as_array).filter(|a| !a.is_empty() && a.len() <= 32) else {
                return invalid("fan_levels: List should have between 1 and 32 items");
            };
            let mut fan_levels = Vec::new();
            for l in levels {
                let Some(m) = l.as_object() else {
                    return invalid("fan_levels: Input should be an object");
                };
                cfg_only(m, &["level_id", "conductance_w_per_k", "electric_power_w", "electricity_included_in_cop"], "fan_levels")?;
                let level_id = nonblank(cfg_text(m.get("level_id"), "level_id")?, "level_id")?.filter(|s| !s.is_empty());
                let Some(level_id) = level_id else {
                    return invalid("level_id: String should have at least 1 character");
                };
                let conductance = match cfg_num(m.get("conductance_w_per_k"), "conductance_w_per_k")? {
                    Some(x) if x > 0.0 => x,
                    _ => return invalid("conductance_w_per_k: Input should be greater than 0"),
                };
                let power = cfg_num(m.get("electric_power_w"), "electric_power_w")?;
                if power.is_some_and(|p| p < 0.0) {
                    return invalid("electric_power_w: Input should be greater than or equal to 0");
                }
                let included = match m.get("electricity_included_in_cop") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(b)) => Some(*b),
                    _ => return invalid("electricity_included_in_cop: Input should be a valid boolean"),
                };
                fan_levels.push(FanLevel {
                    level_id,
                    conductance_w_per_k: conductance,
                    electric_power_w: power,
                    electricity_included_in_cop: included,
                });
            }
            let default_fan_level_id = match cfg_text(o.get("default_fan_level_id"), "default_fan_level_id")? {
                Some(s) if !s.is_empty() => s,
                _ => return invalid("default_fan_level_id: String should have at least 1 character"),
            };
            for (i, l) in fan_levels.iter().enumerate() {
                if fan_levels[..i].iter().any(|p| p.level_id == l.level_id) {
                    return invalid("Air fan level IDs must be unique");
                }
            }
            if !fan_levels.iter().any(|l| l.level_id == default_fan_level_id) {
                return invalid("Default fan level must reference a declared level");
            }
            let circulation_fixed = match o.get("circulation_operation") {
                None | Some(Value::Null) => false,
                Some(Value::String(s)) if s == "fixed_entire_horizon" => true,
                _ => return invalid("circulation_operation: Input should be 'fixed_entire_horizon'"),
            };
            Ok(Some(Distribution::Air(Air { air_capacity_j_per_k: cap, fan_levels, default_fan_level_id, circulation_fixed })))
        }
        _ => invalid(format!("{what}: Input tag does not match any distribution")),
    }
}

fn parse_zone(key: &str, v: &Value) -> Result<Zone, Resolve> {
    let Some(o) = v.as_object() else {
        return invalid(format!("thermal.zones.{key}: Input should be an object"));
    };
    cfg_only(
        o,
        &[
            "zone_id",
            "enabled",
            "room_temperature_measurement_key",
            "presence_measurement_key",
            "presence_area_id",
            "model_reference",
            "model_parameters",
            "outdoor_temperature_measurement_key",
            "state_history_hours",
            "minimum_state_history_hours",
            "state_room_observation_window_seconds",
            "recovery_max_heating_rate_kelvin_per_hour",
            "comfort",
            "target_measurement_key",
            "target_max_age_seconds",
            "unoccupied_comfort",
            "absence_minimum_temperature_c",
            "allow_warm_coasting",
            "distribution_measurements",
            "distribution_observer",
            "distribution",
        ],
        &format!("thermal.zones.{key}"),
    )?;
    let zone_id = cfg_text(o.get("zone_id"), "zone_id")?.unwrap_or_else(|| key.to_string());
    if zone_id.is_empty() || zone_id.trim().is_empty() {
        return invalid("Thermal identifiers must not be blank");
    }
    if zone_id != key {
        return invalid(format!("zone_id {zone_id:?} must match map key {key:?}"));
    }
    let enabled = cfg_bool(o.get("enabled"), false, "enabled")?;
    let room_key = nonblank(
        cfg_text(o.get("room_temperature_measurement_key"), "room_temperature_measurement_key")?,
        "room_temperature_measurement_key",
    )?;
    let presence_area_id = nonblank(cfg_text(o.get("presence_area_id"), "presence_area_id")?, "presence_area_id")?;
    let model_reference = nonblank(cfg_text(o.get("model_reference"), "model_reference")?, "model_reference")?;
    let model = match o.get("model_parameters") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => parse_building(m, "model_parameters")?,
        Some(_) => return invalid("model_parameters: Input should be an object"),
    };
    let has_model_parameters = o.get("model_parameters").is_some_and(|v| !v.is_null());
    let outdoor_key = nonblank(
        cfg_text(o.get("outdoor_temperature_measurement_key"), "outdoor_temperature_measurement_key")?,
        "outdoor_temperature_measurement_key",
    )?;
    let ranged = |k: &str, default: i64, lo: i64, hi: i64| -> Result<i64, Resolve> {
        match cfg_int(o.get(k), k)? {
            None => Ok(default),
            Some(x) if (lo..=hi).contains(&x) => Ok(x),
            Some(_) => invalid(format!("{k}: Input should be between {lo} and {hi}")),
        }
    };
    let state_history_hours = ranged("state_history_hours", 48, 1, 168)?;
    let minimum_state_history_hours = ranged("minimum_state_history_hours", 12, 1, 168)?;
    let window = match cfg_int(o.get("state_room_observation_window_seconds"), "state_room_observation_window_seconds")? {
        None => None,
        Some(x) if (300..=3600).contains(&x) => Some(x),
        Some(_) => return invalid("state_room_observation_window_seconds: Input should be between 300 and 3600"),
    };
    let comfort = parse_band(o.get("comfort"), "comfort")?;
    let target_key = cfg_text(o.get("target_measurement_key"), "target_measurement_key")?;
    let target_max_age_seconds = ranged("target_max_age_seconds", 14400, 300, 86400)?;
    let unoccupied = parse_band(o.get("unoccupied_comfort"), "unoccupied_comfort")?;
    let absence_min = cfg_num(o.get("absence_minimum_temperature_c"), "absence_minimum_temperature_c")?;
    if absence_min.is_some_and(|x| !(5.0..=25.0).contains(&x)) {
        return invalid("absence_minimum_temperature_c: Input should be between 5 and 25");
    }
    let allow_warm_coasting = cfg_bool(o.get("allow_warm_coasting"), false, "allow_warm_coasting")?;
    let mut air_key = None;
    if let Some(dm) = o.get("distribution_measurements").filter(|v| !v.is_null()) {
        let Some(m) = dm.as_object() else {
            return invalid("distribution_measurements: Input should be an object");
        };
        cfg_only(
            m,
            &[
                "air_temperature_measurement_key",
                "water_temperature_measurement_key",
                "emitter_temperature_measurement_key",
                "buffer_temperature_measurement_key",
            ],
            "distribution_measurements",
        )?;
        air_key = nonblank(
            cfg_text(m.get("air_temperature_measurement_key"), "air_temperature_measurement_key")?,
            "air_temperature_measurement_key",
        )?;
    }
    let distribution = parse_distribution(o.get("distribution"), "distribution")?;
    if enabled && (room_key.is_none() || comfort.is_none() || model_reference.is_none()) {
        return invalid("Enabled thermal zones require room_temperature_measurement_key, comfort and model_reference");
    }
    let kind_direct = matches!(distribution, None | Some(Distribution::Direct));
    if window.is_some() && !kind_direct {
        return invalid("A room observation window is only available without a distribution state model");
    }
    if matches!(distribution, Some(Distribution::Air(_))) && has_model_parameters && model.is_none() {
        return invalid("Air/water distribution requires a source-independent thermal building model");
    }
    Ok(Zone {
        zone_id,
        enabled,
        room_temperature_measurement_key: room_key,
        presence_area_id,
        model,
        outdoor_temperature_measurement_key: outdoor_key,
        state_history_hours,
        minimum_state_history_hours,
        state_room_observation_window_seconds: window,
        comfort,
        target_measurement_key: target_key,
        target_max_age_seconds,
        unoccupied_comfort: unoccupied,
        absence_minimum_temperature_c: absence_min,
        allow_warm_coasting,
        air_temperature_measurement_key: air_key,
        distribution,
    })
}

fn parse_source(entry: &Value) -> Result<Source, Resolve> {
    let Some(src) = entry.as_object() else {
        return invalid("devices.heat_sources: Input should be an object");
    };
    // Die entfernten Felder des alten gestuften Modells werden verworfen (`drop_retired_fields`).
    let mut o = src.clone();
    for k in ["stages", "min_run_seconds", "min_pause_seconds"] {
        o.remove(k);
    }
    let id = cfg_text(o.get("device_id"), "device_id")?.unwrap_or_default();
    cfg_only(
        &o,
        &[
            "device_id",
            "kind",
            "heat_pump",
            "enabled",
            "max_electric_power_w",
            "min_electric_power_w",
            "electric_power_measurement_key",
            "thermal_power_measurement_key",
            "thermal_power_is_estimated",
            "thermal_power_idle_electric_threshold_w",
            "idle_power_tolerance_w",
            "zone_ids",
            "comfort_penalty_eur_per_kh",
            "shortfall_price_first_eur_per_kh",
            "shortfall_price_second_eur_per_kh",
            "protection_penalty_eur_per_kh",
        ],
        &format!("devices.heat_sources.{id}"),
    )?;
    if id.trim().is_empty() {
        return invalid("Heat source identifiers must not be blank");
    }
    let kind_heat_pump = match o.get("kind") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s == "electric_room" => false,
        Some(Value::String(s)) if s == "heat_pump" => true,
        _ => return invalid("kind: Input should be 'electric_room' or 'heat_pump'"),
    };
    let enabled = cfg_bool(o.get("enabled"), false, "enabled")?;
    let max_electric_power_w = match cfg_num(o.get("max_electric_power_w"), "max_electric_power_w")? {
        Some(x) if x > 0.0 => x,
        Some(_) => return invalid("max_electric_power_w: Input should be greater than 0"),
        None => return invalid("max_electric_power_w: Field required"),
    };
    let min_electric_power_w = cfg_num(o.get("min_electric_power_w"), "min_electric_power_w")?.unwrap_or(0.0);
    if min_electric_power_w < 0.0 {
        return invalid("min_electric_power_w: Input should be greater than or equal to 0");
    }
    let nonneg = |k: &str, default: f64| -> Result<f64, Resolve> {
        match cfg_num(o.get(k), k)? {
            None => Ok(default),
            Some(x) if x >= 0.0 => Ok(x),
            Some(_) => invalid(format!("{k}: Input should be greater than or equal to 0")),
        }
    };
    let electric_key =
        nonblank(cfg_text(o.get("electric_power_measurement_key"), "electric_power_measurement_key")?, "electric_power_measurement_key")?;
    let thermal_key =
        nonblank(cfg_text(o.get("thermal_power_measurement_key"), "thermal_power_measurement_key")?, "thermal_power_measurement_key")?;
    let estimated = cfg_bool(o.get("thermal_power_is_estimated"), false, "thermal_power_is_estimated")?;
    let idle_threshold = cfg_num(o.get("thermal_power_idle_electric_threshold_w"), "thermal_power_idle_electric_threshold_w")?;
    if idle_threshold.is_some_and(|x| x < 0.0) {
        return invalid("thermal_power_idle_electric_threshold_w: Input should be greater than or equal to 0");
    }
    let zone_ids: Vec<String> = match o.get("zone_ids") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for z in a {
                match z.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => return invalid("zone_ids: Input should be a valid string"),
                }
            }
            out
        }
        _ => return invalid("zone_ids: Input should be a valid list"),
    };
    if zone_ids.iter().any(|z| z.trim().is_empty()) {
        return invalid("Heat source zone IDs must not be blank");
    }
    if (0..zone_ids.len()).any(|i| zone_ids[..i].contains(&zone_ids[i])) {
        return invalid("Heat source zone IDs must be unique");
    }
    if idle_threshold.is_some() && (thermal_key.as_deref().is_none_or(str::is_empty) || !estimated) {
        return invalid("Electrical idle gating requires an explicitly estimated thermal channel");
    }
    if min_electric_power_w > max_electric_power_w {
        return invalid("Minimum electric power must not exceed maximum electric power");
    }
    if enabled && zone_ids.is_empty() {
        return invalid("Enabled heat sources require at least one zone ID");
    }
    let heat_pump = match o.get("heat_pump") {
        None | Some(Value::Null) => None,
        Some(Value::Object(h)) => Some(parse_heat_pump(h)?),
        Some(_) => return invalid("heat_pump: Input should be an object"),
    };
    if kind_heat_pump != heat_pump.is_some() {
        return invalid("Heat-pump sources require a heat_pump map configuration");
    }
    Ok(Source {
        id,
        kind_heat_pump,
        heat_pump,
        enabled,
        max_electric_power_w,
        min_electric_power_w,
        electric_power_measurement_key: electric_key,
        thermal_power_measurement_key: thermal_key,
        thermal_power_idle_electric_threshold_w: idle_threshold,
        idle_power_tolerance_w: nonneg("idle_power_tolerance_w", 0.0)?,
        zone_ids,
        comfort_penalty_eur_per_kh: nonneg("comfort_penalty_eur_per_kh", 100.0)?,
        shortfall_first: nonneg("shortfall_price_first_eur_per_kh", 0.5)?,
        shortfall_second: nonneg("shortfall_price_second_eur_per_kh", 2.0)?,
        protection_penalty_eur_per_kh: nonneg("protection_penalty_eur_per_kh", 1000.0)?,
    })
}

fn parse_heat_pump(h: &Map<String, Value>) -> Result<HeatPumpCfg, Resolve> {
    cfg_only(
        h,
        &[
            "preset",
            "custom_profile",
            "delivery_temperature_c",
            "delivery_temperature_measurement_key",
            "source_temperature_c",
            "source_temperature_measurement_key",
            "defrost",
            "electrical",
            "heating_curve",
        ],
        "heat_pump",
    )?;
    let preset = h.get("preset").is_some_and(|v| !v.is_null());
    let custom = h.get("custom_profile").is_some_and(|v| !v.is_null());
    if preset == custom {
        return invalid("Select exactly one heat-pump preset or custom profile");
    }
    let profile = match h.get("custom_profile") {
        Some(v) if !v.is_null() => Some(Profile::from_json(v)?),
        _ => None,
    };
    nonblank(
        cfg_text(h.get("delivery_temperature_measurement_key"), "delivery_temperature_measurement_key")?,
        "Delivery-temperature measurement key",
    )?;
    let heating_curve = match h.get("heating_curve") {
        Some(v) if !v.is_null() => Some(HeatingCurve::from_json(v)?),
        _ => None,
    };
    Ok(HeatPumpCfg {
        profile,
        delivery_temperature_c: cfg_num(h.get("delivery_temperature_c"), "delivery_temperature_c")?,
        source_temperature_c: cfg_num(h.get("source_temperature_c"), "source_temperature_c")?,
        source_temperature_measurement_key: cfg_text(h.get("source_temperature_measurement_key"), "source_temperature_measurement_key")?,
        defrost: Defrost::from_json(h.get("defrost"))?,
        electrical: Electrical::from_json(h.get("electrical"))?,
        heating_curve,
    })
}

// ── Messreihen (`measurement/quality.py`, `thermal/thermallearning.py`) ─────────────────────────

/// Eine Messung eines Kanals. `value == None`: ungültig (fehlend, nicht endlich).
#[derive(Debug, Clone, Copy)]
struct Sample {
    t: f64,
    value: Option<f64>,
}

/// `measured_samples`: nur Meldungen bis `now`, je Zeitstempel die letzte, aufsteigend.
fn measured_samples(samples: &[Sample], now: f64) -> Vec<Sample> {
    let mut latest: Vec<Sample> = Vec::new();
    for s in samples.iter().filter(|s| s.t <= now) {
        match latest.iter_mut().find(|l| l.t == s.t) {
            Some(l) => *l = *s,
            None => latest.push(*s),
        }
    }
    latest.sort_by(|a, b| a.t.total_cmp(&b.t));
    latest
}

/// `latest_measurement`: die jüngste Meldung muss ein frischer, echter Wert sein.
fn latest_measurement(key: &str, samples: &[Sample], now: f64, max_age: f64) -> Result<Sample, String> {
    let rows = measured_samples(samples, now);
    let Some(sample) = rows.last().copied() else {
        return Err("No measured source samples".into());
    };
    if sample.value.is_none_or(|v| !v.is_finite()) || now - sample.t > max_age {
        return Err(format!("Missing, invalid or stale measurement: {key}"));
    }
    Ok(sample)
}

/// `_sample_at_indexed`: der gehaltene Wert zum Zeitpunkt `at` (`stamps` aufsteigend).
fn sample_at_indexed(samples: &[Sample], stamps: &[f64], at: f64, max_age: f64) -> Result<Option<f64>, String> {
    if max_age <= 0.0 {
        return Err("Sample hold lease must be positive".into());
    }
    let i = stamps.partition_point(|s| *s <= at);
    if i == 0 {
        return Ok(None);
    }
    let row = samples[i - 1];
    match row.value {
        Some(v) if v.is_finite() && at - stamps[i - 1] <= max_age => Ok(Some(v)),
        _ => Ok(None),
    }
}

/// `sample_values`.
fn sample_values(samples: &[Sample], times: &[f64], max_age: f64) -> Result<Vec<Option<f64>>, String> {
    if times.is_empty() {
        return Ok(Vec::new());
    }
    let newest = times.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let rows = measured_samples(samples, newest);
    let stamps: Vec<f64> = rows.iter().map(|r| r.t).collect();
    times.iter().map(|at| sample_at_indexed(&rows, &stamps, *at, max_age)).collect()
}

/// `rc2_transition`: exakte Raum-/Masse-Übergangsmatrix (4×4, Zeilenspeicher).
fn rc2_transition(model: &Building, seconds: f64) -> Result<Vec<f64>, String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err("Transition duration must be finite and nonnegative".into());
    }
    let gain = model.heat_gain_kelvin_per_kwh;
    let (loss, exchange, ratio) = (model.room_loss_per_hour, model.room_mass_exchange_per_hour, model.mass_capacity_ratio);
    let mut a = [0.0f64; 16];
    a[0] = -loss - exchange;
    a[1] = exchange;
    a[4] = exchange / ratio;
    a[5] = -exchange / ratio;
    a[2] = gain / 1000.0;
    a[3] = loss;
    let scaled: Vec<f64> = a.iter().map(|x| x * seconds / 3600.0).collect();
    linalg::expm(&scaled, 4)
}

/// Ergebnis der Zustandsschätzung: Raum- und Massetemperatur.
struct State {
    room_c: f64,
    mass_c: f64,
}

struct EstimateArgs<'a> {
    model: &'a Building,
    room: &'a [Sample],
    outdoor: &'a [Sample],
    power: &'a [Sample],
    keys: (&'a str, &'a str, &'a str),
    now: f64,
    start: f64,
    max_age: f64,
    minimum_history_hours: i64,
    negative_idle_tolerance_w: f64,
    model_input_power_w: Option<f64>,
    model_input_history: Option<&'a [Sample]>,
    room_observation_window_seconds: Option<i64>,
    min_model_input_w: f64,
}

/// Prüft Beginn und Grenzen der Zustandsschätzung (`estimate_thermal_state`), bevor Messwerte gelesen werden.
fn check_estimate_args(a: &EstimateArgs) -> Result<(), String> {
    let (now, start) = (a.now, a.start);
    if !(0.0 <= start - now && start - now <= 900.0) {
        return Err("State projection requires a prospective start within fifteen minutes".into());
    }
    if !a.negative_idle_tolerance_w.is_finite() || a.negative_idle_tolerance_w < 0.0 {
        return Err("Positive finite input gain and nonnegative idle tolerance required".into());
    }
    if !a.min_model_input_w.is_finite() || a.min_model_input_w > 0.0 {
        return Err("The lowest plausible model input must be finite and not positive".into());
    }
    if a.model_input_power_w.is_some_and(|w| !w.is_finite()) {
        return Err("Model input override must be finite".into());
    }
    if let Some(w) = a.model_input_power_w
        && w < a.min_model_input_w
    {
        return Err(format!("Model input override {w:.0} W is below the plausible minimum {:.0} W (sensor error)", a.min_model_input_w));
    }
    Ok(())
}

/// Raummittel über das Beobachtungsfenster (`room_observation_window_seconds`) und dessen Mitte; ohne Fenster oder mit zu
/// wenigen Werten `(None, source_t)`.
fn smoothed_room_window(
    a: &EstimateArgs,
    room: &[Sample],
    room_stamps: &[f64],
    source_t: f64,
    max_age: f64,
) -> Result<(Option<f64>, f64), String> {
    let mut smoothed_room: Option<f64> = None;
    let mut center = source_t;
    if let Some(window_s) = a.room_observation_window_seconds {
        let window = window_s as f64;
        if window <= 0.0 {
            return Err("Room observation window must be positive".into());
        }
        let t_end = source_t;
        let in_window = room.iter().filter(|r| t_end - window < r.t && r.t <= t_end && r.value.is_some_and(f64::is_finite)).count();
        if in_window >= 3 {
            let n = (window / 60.0).floor() as usize;
            let grid: Vec<f64> = (0..n).map(|i| t_end - window + 60.0 * (i as f64 + 1.0)).collect();
            let mut held_values = Vec::new();
            for at in &grid {
                if let Some(v) = sample_at_indexed(room, room_stamps, *at, max_age)? {
                    held_values.push(v);
                }
            }
            if held_values.len() >= 3.max((0.8 * grid.len() as f64) as usize) {
                let mut sum = 0.0;
                for v in &held_values {
                    sum += v;
                }
                smoothed_room = Some(sum / held_values.len() as f64);
                center = t_end - window / 2.0;
            }
        }
    }
    Ok((smoothed_room, center))
}

/// `estimate_thermal_state`: Raumzustand aus der Messhistorie, auf den Planbeginn fortgeschrieben.
fn estimate_thermal_state(a: &EstimateArgs) -> Result<State, String> {
    let (now, start, max_age) = (a.now, a.start, a.max_age);
    check_estimate_args(a)?;
    let power_to_model_input = 1.0f64;
    let model = a.model;
    let room = measured_samples(a.room, now);
    let source = latest_measurement(a.keys.0, &room, now, max_age)?;
    let outside = latest_measurement(a.keys.1, a.outdoor, now, max_age)?;
    let electric = latest_measurement(a.keys.2, a.power, now, max_age)?;
    if electric.value.is_some_and(|v| v < -a.negative_idle_tolerance_w) {
        return Err("Negative source power exceeds the declared idle-noise tolerance".into());
    }
    let Some(first) = room.iter().find(|r| r.value.is_some()).copied() else {
        return Err("Insufficient room history for latent mass initialization".into());
    };
    let first_value = first.value.unwrap_or(f64::NAN);
    let mut mass = first_value;
    let mut segment_start = first.t;
    let step = (-model.room_mass_exchange_per_hour / model.mass_capacity_ratio / 60.0).exp();
    let (mut covered, mut count, mut last_good) = (0i64, 0i64, first.t);
    let mut long_gap_open = false;
    let mut cursor = (first.t / 60.0).ceil() * 60.0;
    let room_stamps: Vec<f64> = room.iter().map(|r| r.t).collect();
    let (mut smoothed_room, mut center) = smoothed_room_window(a, &room, &room_stamps, source.t, max_age)?;
    let mut mass_at_center: Option<f64> = None;
    while cursor < source.t {
        if smoothed_room.is_some() && mass_at_center.is_none() && cursor >= center {
            mass_at_center = Some(mass);
        }
        let value = sample_at_indexed(&room, &room_stamps, cursor, max_age)?;
        if let Some(value) = value {
            if long_gap_open {
                mass = value;
                segment_start = cursor;
                covered = 0;
                count = 0;
                long_gap_open = false;
            } else {
                mass = step * mass + (1.0 - step) * value;
            }
            count += 1;
            covered += 1;
            last_good = cursor;
        } else if cursor - last_good > 1800.0 {
            long_gap_open = true;
        } else {
            count += 1;
        }
        cursor += 60.0;
    }
    if long_gap_open || source.t - segment_start < (a.minimum_history_hours * 3600) as f64 {
        return Err("Insufficient contiguous room history after last long gap".into());
    }
    if count == 0 || (covered as f64 / count as f64) < 0.9 {
        return Err("Room-history coverage below ninety percent".into());
    }
    let (Some(source_value), Some(_), Some(_)) = (source.value, outside.value, electric.value) else {
        return Err("Missing state inputs".into());
    };
    let power_rows = measured_samples(a.power, now);
    let outdoor_rows = measured_samples(a.outdoor, now);
    let power_stamps: Vec<f64> = power_rows.iter().map(|r| r.t).collect();
    let outdoor_stamps: Vec<f64> = outdoor_rows.iter().map(|r| r.t).collect();
    if smoothed_room.is_some() {
        let mut probe = center;
        while probe < source.t {
            let at = probe.min(now);
            if sample_at_indexed(&power_rows, &power_stamps, at, max_age)?.is_none()
                || sample_at_indexed(&outdoor_rows, &outdoor_stamps, at, max_age)?.is_none()
            {
                smoothed_room = None;
                center = source.t;
                break;
            }
            probe += 60.0;
        }
    }
    let mut state = match smoothed_room {
        Some(s) => [s, mass_at_center.unwrap_or(mass)],
        None => [source_value, mass],
    };
    let heat_rows = a.model_input_history.map(|h| measured_samples(h, now));
    let heat_stamps: Vec<f64> = heat_rows.as_ref().map(|r| r.iter().map(|s| s.t).collect()).unwrap_or_default();
    let mut cursor = center;
    while cursor < start {
        let next_cursor = (cursor + 60.0).min(start);
        let at = cursor.min(now);
        let watts = sample_at_indexed(&power_rows, &power_stamps, at, max_age)?;
        let outside_c = sample_at_indexed(&outdoor_rows, &outdoor_stamps, at, max_age)?;
        let (Some(watts), Some(outside_c)) = (watts, outside_c) else {
            return Err("Projection input history is stale".into());
        };
        if watts < -a.negative_idle_tolerance_w {
            return Err("Negative source power exceeds the declared idle-noise tolerance".into());
        }
        let transition = rc2_transition(model, next_cursor - cursor)?;
        let mut model_watts = match a.model_input_power_w {
            None => watts.max(0.0) * power_to_model_input,
            Some(w) => w,
        };
        if let Some(rows) = &heat_rows {
            let heat = sample_at_indexed(rows, &heat_stamps, at, max_age)?;
            let Some(heat) = heat.filter(|h| h.is_finite()) else {
                return Err("Projection thermal input history is stale or not finite".into());
            };
            if heat < a.min_model_input_w {
                return Err(format!(
                    "Projection thermal input history has {heat:.0} W, below the plausible minimum {:.0} W (sensor error)",
                    a.min_model_input_w
                ));
            }
            model_watts = heat;
        }
        // `transition[:2,:2] @ state + transition[:2,2]*w + transition[:2,3]*outside`
        let mut next = [0.0f64; 2];
        for (i, nx) in next.iter_mut().enumerate() {
            let matvec = (transition[i * 4 + 1] * state[1]).mul_add(1.0, 0.0);
            let _ = matvec;
            let dot = transition[i * 4 + 1].mul_add(state[1], transition[i * 4] * state[0]);
            *nx = dot + transition[i * 4 + 2] * model_watts + transition[i * 4 + 3] * outside_c;
        }
        state = next;
        cursor = next_cursor;
    }
    Ok(State { room_c: state[0], mass_c: state[1] })
}

// ── Verteilung (`thermal/thermaldistribution.py`) ───────────────────────────────────────────────

/// `_fan`: Lüfterstufe (Vorgabe, wenn `None`).
fn fan_of<'a>(d: &'a Air, selector: Option<&str>) -> Result<&'a FanLevel, String> {
    let wanted = selector.unwrap_or(&d.default_fan_level_id);
    d.fan_levels.iter().find(|l| l.level_id == wanted).ok_or_else(|| "Unknown air fan level ID".to_string())
}

/// `distribution_capacities_j_per_k`.
fn distribution_capacities_j_per_k(b: &Building, d: &Distribution) -> Result<Vec<f64>, String> {
    let room = 3_600_000.0 / b.heat_gain_kelvin_per_kwh;
    let mut values = vec![room, room * b.mass_capacity_ratio];
    if let Distribution::Air(air) = d {
        values.push(air.air_capacity_j_per_k);
    }
    if values.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return Err("Absolute thermal capacities lie outside numerical support".into());
    }
    Ok(values)
}

/// `distribution_electric_power_w`: (Umwälzleistung ohne COP oder `None` = unbekannt).
fn distribution_electric_power_w(d: &Distribution) -> Result<Option<f64>, String> {
    match d {
        Distribution::Direct => Ok(Some(0.0)),
        Distribution::Air(air) => {
            let level = fan_of(air, None)?;
            if !air.circulation_fixed {
                return Ok(None);
            }
            if level.electricity_included_in_cop == Some(true) {
                return Ok(Some(0.0));
            }
            if level.electric_power_w.is_none() || level.electricity_included_in_cop.is_none() {
                return Ok(None);
            }
            Ok(level.electric_power_w)
        }
        Distribution::Water => Err("Only direct and air distributions are supported (2 or 3 states)".into()),
    }
}

/// `build_distribution_dynamics`: exaktes Halteglied A/B/E für `seconds`.
fn build_distribution_dynamics(b: &Building, d: &Distribution, seconds: f64) -> Result<(Vec<f64>, Vec<f64>, Vec<f64>), String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(if seconds < 0.0 {
            "Step duration must be nonnegative".into()
        } else {
            "Step duration must be finite and numeric".into()
        });
    }
    let capacities = distribution_capacities_j_per_k(b, d)?;
    let n = capacities.len();
    let mut a = vec![0.0f64; n * n];
    let mut bv = vec![0.0f64; n];
    let mut e = vec![0.0f64; n];
    let loss = b.room_loss_per_hour * capacities[0] / 3600.0;
    let exchange = b.room_mass_exchange_per_hour * capacities[0] / 3600.0;
    let connect = |a: &mut Vec<f64>, i: usize, j: usize, conductance: f64| {
        a[i * n + i] -= conductance / capacities[i];
        a[i * n + j] += conductance / capacities[i];
        a[j * n + j] -= conductance / capacities[j];
        a[j * n + i] += conductance / capacities[j];
    };
    connect(&mut a, 0, 1, exchange);
    a[0] -= loss / capacities[0];
    e[0] = loss / capacities[0];
    let mut source = 0;
    if let Distribution::Air(air) = d {
        connect(&mut a, 0, 2, fan_of(air, None)?.conductance_w_per_k);
        source = 2;
    }
    bv[source] = 1.0 / capacities[source];
    if ![&a, &bv, &e].iter().all(|v| v.iter().all(|x| x.is_finite())) || !loss.is_finite() {
        return Err("Distribution coefficients lie outside numerical support".into());
    }
    let m = n + 2;
    let mut aug = vec![0.0f64; m * m];
    for i in 0..n {
        for j in 0..n {
            aug[i * m + j] = a[i * n + j];
        }
        aug[i * m + n] = bv[i];
        aug[i * m + n + 1] = e[i];
    }
    let scaled: Vec<f64> = aug.iter().map(|x| x * seconds).collect();
    let t = linalg::expm(&scaled, m)?;
    if !t.iter().all(|x| x.is_finite()) {
        return Err("Distribution transition is nonfinite".into());
    }
    let (mut ta, mut tb, mut te) = (vec![0.0; n * n], vec![0.0; n], vec![0.0; n]);
    for i in 0..n {
        for j in 0..n {
            ta[i * n + j] = t[i * m + j];
        }
        tb[i] = t[i * m + n];
        te[i] = t[i * m + n + 1];
    }
    Ok((ta, tb, te))
}

// ── Gerät (`thermal/planninginput.py`) ──────────────────────────────────────────────────────────

/// `steady_reference`: Beharrungszustand, der die Raumtemperatur hält, und die dafür nötige Wärme.
fn steady_reference(a: &[f64], b: &[f64], e: &[f64], outdoor_c: f64, room_c: f64) -> Result<(Vec<f64>, f64), String> {
    let states = b.len();
    let m = states + 1;
    let mut system = vec![0.0f64; m * m];
    for i in 0..states {
        for j in 0..states {
            system[i * m + j] = (if i == j { 1.0 } else { 0.0 }) - a[i * states + j];
        }
        system[i * m + states] = -b[i];
    }
    system[states * m] = 1.0;
    let mut rhs = vec![0.0f64; m];
    for i in 0..states {
        rhs[i] = e[i] * outdoor_c;
    }
    rhs[states] = room_c;
    let solution = linalg::solve(&system, &rhs, m)?;
    Ok((solution[..states].to_vec(), solution[states]))
}

/// `_within_electric_limit`: Betriebstabelle an der Verdichter-Leistungsgrenze kappen.
fn within_electric_limit(heat: Vec<f64>, power: Vec<f64>, limit_w: f64) -> (Vec<f64>, Vec<f64>) {
    for (index, &value) in power.iter().enumerate() {
        if value <= limit_w + 1e-9 {
            continue;
        }
        if index == 0 {
            return (Vec::new(), Vec::new());
        }
        let weight = (limit_w - power[index - 1]) / (value - power[index - 1]);
        let cut = heat[index - 1] + weight * (heat[index] - heat[index - 1]);
        let mut kept_heat = heat[..index].to_vec();
        let mut kept_power = power[..index].to_vec();
        if cut > kept_heat[kept_heat.len() - 1] + 1e-6 {
            kept_heat.push(cut);
            kept_power.push(limit_w);
        }
        return (kept_heat, kept_power);
    }
    (heat, power)
}

/// `np.interp(x, xp, fp)`: lineare Interpolation, an den Rändern festgehalten; `xp` aufsteigend.
fn np_interp(x: f64, xp: &[f64], fp: &[f64]) -> f64 {
    if x <= xp[0] {
        return fp[0];
    }
    if x >= xp[xp.len() - 1] {
        return fp[fp.len() - 1];
    }
    let i = xp.partition_point(|v| *v < x) - 1;
    let slope = (fp[i + 1] - fp[i]) / (xp[i + 1] - xp[i]);
    slope * (x - xp[i]) + fp[i]
}

struct DeviceArgs<'a> {
    building: &'a Building,
    distribution: &'a Distribution,
    profile: &'a Profile,
    outdoor_c: &'a [f64],
    bands: &'a [Band],
    comfort_shortfall_c: Option<f64>,
    initial_temperature_c: &'a [f64],
    delivery_c: &'a [f64],
    slot_seconds: f64,
    first_slot_fraction: f64,
    electrical: &'a Electrical,
    initial_running: bool,
    blocked: Option<&'a [bool]>,
    source_temperature_c: Option<&'a [f64]>,
    relative_humidity: Option<&'a [f64]>,
    defrost: &'a Defrost,
    protection_min_c: &'a [f64],
    reference_room_c: Option<f64>,
    max_electric_power_w: f64,
    under_weight: Option<&'a [[f64; 3]]>,
    name: &'a str,
}

/// Matrix `(a, b)` als `{shape, data}` bzw. Liste (wie `enc` der Aufnahme).
fn enc_array(shape: &[usize], data: &[f64]) -> Value {
    let flat: Vec<Value> = data.iter().map(|x| fl(*x)).collect();
    if shape.len() == 1 { Value::Array(flat) } else { json!({"shape": shape, "data": flat}) }
}

struct OperatingTable {
    points: Vec<f64>,
    electric: Vec<f64>,
    count: Vec<i64>,
    rates: Option<Vec<f64>>,
    extras: Option<Vec<f64>>,
}

/// Frost-Physik des Geräts: ob sie verlangt ist, ob sie wirkt (sonst Skip-Marke in `defrost_flags`) und die Energie je Abtauung.
#[derive(Clone, Copy)]
struct FrostSetup {
    requested: bool,
    active: bool,
    energy_kwh: f64,
}

/// `frost_physics` (planninginput.py:232-250 von 0974b4cc): Luftquellen-Prüfung, Marken in `defrost_flags`, Skip-Flag.
fn frost_setup_of(a: &DeviceArgs, defrost_flags: &mut Vec<String>) -> Result<FrostSetup, String> {
    let frost = a.defrost.frost_physics;
    let mut frost_active = false;
    let mut frost_energy_kwh = 0.0f64;
    if frost {
        if !a.profile.heat_pump_type.starts_with("air_to_") {
            return Err("Air frost correction cannot be applied to water or brine sources".into());
        }
        defrost_flags.push("defrost_frost_physics_expected_count_not_event_prediction".into());
        let humidity_ok = a.relative_humidity.is_some_and(|h| h.iter().all(|x| x.is_finite()));
        if let Some(skip) = heatpump::frost_physics_skip_flag(a.profile, a.defrost, humidity_ok) {
            defrost_flags.push(skip.to_string());
        } else {
            frost_active = true;
            frost_energy_kwh = heatpump::frost_energy_per_defrost_kwh(a.profile, a.defrost);
        }
    }
    Ok(FrostSetup { requested: frost, active: frost_active, energy_kwh: frost_energy_kwh })
}

/// Betriebstabelle je Slot (Wärme- und Strompunkte, Anzahl, bei `frost_physics` Abtaurate und Zusatzstrom).
fn operating_table(
    a: &DeviceArgs,
    slots: usize,
    fixed: &[f64],
    frost_setup: FrostSetup,
    defrost_flags: &mut Vec<String>,
) -> Result<OperatingTable, String> {
    let FrostSetup { requested: frost, active: frost_active, energy_kwh: frost_energy_kwh } = frost_setup;
    let mut points = vec![0.0f64; slots * MAX_OPERATING_POINTS];
    let mut electric = vec![0.0f64; slots * MAX_OPERATING_POINTS];
    let mut count = vec![0i64; slots];
    // `frost_physics`: Abtauate je Laufstunde und Zusatzstrom je Slot (:276-278, :342-348), sonst leer.
    let mut rates: Option<Vec<f64>> = frost_active.then(|| vec![0.0; slots * MAX_OPERATING_POINTS]);
    let mut extras: Option<Vec<f64>> = frost_active.then(|| vec![0.0; slots * MAX_OPERATING_POINTS]);
    for slot in 0..slots {
        let record =
            Weather { temp_air: Some(a.outdoor_c[slot]), relative_humidity: a.relative_humidity.map(|h| h[slot]), dew_point: None };
        let source = a.source_temperature_c.map(|s| s[slot]);
        let (mut heat, mut power): (Vec<f64>, Vec<f64>);
        // Abtauate je Laufstunde und Zusatzstrom (W) je Betriebspunkt des Slots (:281-326).
        let mut rate: Vec<f64> = Vec::new();
        let mut extra: Vec<f64> = Vec::new();
        if !a.profile.operating_points.is_empty() {
            let table = heatpump::get_heat_pump_operating_points(a.profile, &record, a.delivery_c[slot], source)?;
            if table.len() > MAX_OPERATING_POINTS {
                return Err(format!("At most {MAX_OPERATING_POINTS} operating points per slot."));
            }
            heat = table.iter().map(|p| p.thermal_power_w).collect();
            power = table.iter().map(|p| p.electric_power_w).collect();
            if frost_active && let Some(h) = a.relative_humidity {
                // Die Rate hängt nur vom Wetter des Slots ab, nicht von der Last eines Punkts.
                let lam = heatpump::frost_defrost_rate_per_hour(a.outdoor_c[slot], h[slot], a.defrost)?;
                rate = vec![lam; heat.len()];
                extra = vec![lam * frost_energy_kwh * 1000.0; heat.len()];
                power = power.iter().zip(&extra).map(|(v, add)| v + add).collect();
            }
        } else {
            let rating = heatpump::evaluate_heat_pump(a.profile, &record, a.delivery_c[slot], None, None, source)?;
            if !rating.supported {
                return Err(format!(
                    "The rating of slot {slot} is outside of the support of the performance map ({}).",
                    rating.quality_flags.join(", ")
                ));
            }
            let performance = heatpump::evaluate_heat_pump(
                a.profile,
                &record,
                a.delivery_c[slot],
                Some(rating.max_thermal_power_w * 1.0),
                Some(a.defrost),
                source,
            )?;
            let low = performance.min_thermal_power_w.unwrap_or(0.0);
            let high = performance.max_thermal_power_w;
            heat = if high > low { vec![low, high] } else { vec![high] };
            power = heat.iter().map(|h| h / performance.cop).collect();
            // `frost_physics` legt lambda * E in den COP der angenommenen Last (P / (P + lambda E));
            // der Zusatz eines Punkts ist, was das zu seiner Leistung hinzurechnet.
            let raw_cop = performance.cop / performance.defrost_multiplier;
            rate = vec![performance.defrost_rate_per_hour.unwrap_or(0.0); heat.len()];
            extra = heat.iter().zip(&power).map(|(h, v)| v - h / raw_cop).collect();
            if frost {
                for flag in &performance.quality_flags {
                    if flag.starts_with("defrost_") && !defrost_flags.contains(flag) {
                        defrost_flags.push(flag.clone());
                    }
                }
            }
        }
        if a.max_electric_power_w.is_finite() {
            let compressor_w = a.max_electric_power_w - fixed[slot] - a.electrical.running_auxiliary_power_w.unwrap_or(0.0);
            let uncut_heat = heat.clone();
            (heat, power) = within_electric_limit(heat, power, compressor_w);
            if frost_active && !heat.is_empty() {
                rate = heat.iter().map(|x| np_interp(*x, &uncut_heat, &rate)).collect();
                extra = heat.iter().map(|x| np_interp(*x, &uncut_heat, &extra)).collect();
            }
        }
        count[slot] = heat.len() as i64;
        if !heat.is_empty() {
            let row = slot * MAX_OPERATING_POINTS;
            for k in 0..MAX_OPERATING_POINTS {
                points[row + k] = heat[k.min(heat.len() - 1)];
                electric[row + k] = power[k.min(power.len() - 1)];
            }
            if let (Some(rs), Some(xs)) = (rates.as_mut(), extras.as_mut()) {
                for k in 0..MAX_OPERATING_POINTS {
                    rs[row + k] = rate[k.min(rate.len() - 1)];
                    xs[row + k] = extra[k.min(extra.len() - 1)];
                }
            }
        }
    }
    Ok(OperatingTable { points, electric, count, rates, extras })
}

/// `build_thermal_device` samt `ThermalParams.__post_init__`; Ergebnis als Kern-JSON.
fn build_thermal_device(a: &DeviceArgs) -> Result<Value, String> {
    match a.distribution {
        Distribution::Air(_) => {
            if !a.profile.heat_pump_type.ends_with("_to_air") {
                return Err("An air distribution needs a heat pump that heats air.".into());
            }
        }
        Distribution::Direct => {}
        Distribution::Water => {
            return Err(
                "Only direct and air distributions are supported (2 or 3 states); water and buffer distributions (4-5 states) are not available yet."
                    .into(),
            );
        }
    }
    let slots = a.outdoor_c.len();
    if slots == 0 || a.bands.len() != slots {
        return Err("outdoor_c and comfort_bands need one value per slot.".into());
    }
    if a.delivery_c.len() != slots {
        return Err(format!("delivery_temperature_c needs {slots} values, got ({},).", a.delivery_c.len()));
    }
    if !(0.0 < a.first_slot_fraction && a.first_slot_fraction <= 1.0) {
        return Err("first_slot_fraction must be in (0, 1].".into());
    }
    let mut defrost_flags: Vec<String> = Vec::new();
    let frost_setup = frost_setup_of(a, &mut defrost_flags)?;
    let mut seconds = vec![a.slot_seconds; slots];
    seconds[0] *= a.first_slot_fraction;
    let hours: Vec<f64> = seconds.iter().map(|s| s / 3600.0).collect();
    let states = if matches!(a.distribution, Distribution::Air(_)) { 3 } else { 2 };
    if a.initial_temperature_c.len() != states {
        return Err(format!("initial_temperature_c needs {states} values."));
    }
    let mut dyn_a = vec![0.0f64; slots * states * states];
    let mut dyn_b = vec![0.0f64; slots * states];
    let mut dyn_e = vec![0.0f64; slots * states];
    let mut fixed = vec![0.0f64; slots];
    let standby = a.electrical.standby_power_w.unwrap_or(0.0);
    let mut cache: Vec<(f64, (Vec<f64>, Vec<f64>, Vec<f64>))> = Vec::new();
    for slot in 0..slots {
        let key = seconds[slot];
        let idx = match cache.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                cache.push((key, build_distribution_dynamics(a.building, a.distribution, key)?));
                cache.len() - 1
            }
        };
        let (ma, mb, me) = &cache[idx].1;
        dyn_a[slot * states * states..(slot + 1) * states * states].copy_from_slice(ma);
        dyn_b[slot * states..(slot + 1) * states].copy_from_slice(mb);
        dyn_e[slot * states..(slot + 1) * states].copy_from_slice(me);
        let circulation = distribution_electric_power_w(a.distribution)?;
        fixed[slot] = standby + circulation.unwrap_or(0.0);
    }
    let OperatingTable { points, electric, count, rates, extras } = operating_table(a, slots, &fixed, frost_setup, &mut defrost_flags)?;
    let lower: Vec<f64> = a.bands.iter().map(|b| b.min).collect();
    let upper: Vec<f64> = a.bands.iter().map(|b| b.max).collect();
    let shortfall: Vec<f64> = match a.comfort_shortfall_c {
        None => lower.clone(),
        Some(c) => vec![c; slots],
    };
    let protection: Vec<f64> = a.protection_min_c.iter().zip(&lower).map(|(p, l)| p.min(*l)).collect();
    let last = slots.saturating_sub((86400.0f64 / a.slot_seconds).round() as usize);
    let mean_outdoor = linalg::np_mean(&a.outdoor_c[last..]);
    let reference_room = a.reference_room_c.unwrap_or(a.bands[slots - 1].target);
    let (reference_state, reference_heat) = steady_reference(
        &dyn_a[(slots - 1) * states * states..],
        &dyn_b[(slots - 1) * states..],
        &dyn_e[(slots - 1) * states..],
        mean_outdoor,
        reference_room,
    )?;
    // `ThermalParams.__post_init__`
    let capacities: Vec<f64> = distribution_capacities_j_per_k(a.building, a.distribution)?.iter().map(|c| c / 3600.0).collect();
    let blocked: Vec<bool> = (0..slots).map(|s| a.blocked.is_some_and(|b| b[s]) || count[s] == 0).collect();
    for slot in 0..slots {
        let heat = &points[slot * MAX_OPERATING_POINTS..slot * MAX_OPERATING_POINTS + count[slot] as usize];
        if heat.windows(2).any(|w| w[1] - w[0] < 0.0) || heat.iter().any(|h| *h < 0.0) {
            return Err("Operating points must ascend in heat and be nonnegative.".into());
        }
    }
    if capacities.iter().any(|c| *c <= 0.0) {
        return Err("capacity_wh_per_k must be positive.".into());
    }
    if a.max_electric_power_w.is_nan() || a.max_electric_power_w < 0.0 {
        return Err("max_electric_power_w must not be negative (inf = no limit).".into());
    }
    if hours.iter().any(|h| *h <= 0.0) {
        return Err("slot_hours must be positive.".into());
    }
    let under: Vec<f64> = match a.under_weight {
        Some(w) => w.iter().flat_map(|r| r.iter().copied()).collect(),
        None => vec![1.0; slots * 3],
    };
    Ok(json!({
        "initial_temperature_c": enc_array(&[states], a.initial_temperature_c),
        "dynamics_a": enc_array(&[slots, states, states], &dyn_a),
        "dynamics_b": enc_array(&[slots, states], &dyn_b),
        "dynamics_e": enc_array(&[slots, states], &dyn_e),
        "outdoor_c": enc_array(&[slots], a.outdoor_c),
        "slot_hours": enc_array(&[slots], &hours),
        "comfort_min_c": enc_array(&[slots], &shortfall),
        "comfort_max_c": enc_array(&[slots], &upper),
        "operating_heat_w": enc_array(&[slots, MAX_OPERATING_POINTS], &points),
        "operating_electric_w": enc_array(&[slots, MAX_OPERATING_POINTS], &electric),
        "operating_count": count,
        "capacity_wh_per_k": enc_array(&[states], &capacities),
        "reference_temperature_c": enc_array(&[states], &reference_state),
        "protection_min_c": enc_array(&[slots], &protection),
        "blocked": blocked,
        "fixed_power_w": enc_array(&[slots], &fixed),
        "initial_running": a.initial_running,
        "running_auxiliary_power_w": fl(a.electrical.running_auxiliary_power_w.unwrap_or(0.0)),
        "startup_energy_wh": fl(a.electrical.startup_energy_wh.unwrap_or(0.0)),
        "startup_warmup_s": fl(a.electrical.startup_warmup_seconds.unwrap_or(0.0)),
        "max_electric_power_w": fl(a.max_electric_power_w),
        "reference_heat_w": fl(reference_heat),
        "under_weight": enc_array(&[slots, 3], &under),
        "name": a.name,
        // `ThermalParams`-Felder des OHM-Nachzugs (`devices/models/thermal.py`:117-151 von 0974b4cc,
        // `planninginput.py`:342-348): bei `frost_physics` die Abtauate je Laufstunde und der
        // Zusatzstrom je Betriebspunkt; ohne `frost_physics` bleiben sie null bzw. leer.
        "defrost_rate_per_hour": match &rates {
            Some(r) => enc_array(&[slots, MAX_OPERATING_POINTS], r),
            None => Value::Null,
        },
        "defrost_electric_w": match &extras {
            Some(x) => enc_array(&[slots, MAX_OPERATING_POINTS], x),
            None => Value::Null,
        },
        "defrost_flags": defrost_flags,
    }))
}

// ── Auflösung (`optimization/request/thermal.py`) ───────────────────────────────────────────────

struct Resolver<'a> {
    cfg: &'a Value,
    grid: &'a TimeGrid,
    series: &'a dyn Fn(&str) -> Option<Vec<(f64, f64)>>,
    world: &'a ThermalWorld<'a>,
    zones: BTreeMap<String, Zone>,
    max_age: f64,
    presence_provider_history: bool,
    allow_provisional: bool,
    presence_cache: BTreeMap<String, (Vec<PresenceEstimate>, usize)>,
}

fn py_repr(s: &str) -> String {
    format!("'{s}'")
}

impl Resolver<'_> {
    fn observation(&self) -> f64 {
        self.grid.observation_ms as f64 / 1000.0
    }

    /// `_blocked`.
    fn blocked(&self, source_id: &str) -> Option<Vec<bool>> {
        let periods = self.world.blocks.get(source_id).filter(|p| !p.is_empty())?;
        let g = self.grid;
        Some(
            (0..g.control)
                .map(|slot| {
                    let begin = g.slot_start_s(slot as i64) as f64;
                    let end = begin + g.interval as f64;
                    periods.iter().any(|(s, e)| *s < end && *e > begin)
                })
                .collect(),
        )
    }

    /// `get_samples(key, start, end)` des Messspeichers: Meldungen mit `start <= t < end`; `None` = unbekannter Kanal.
    fn get_samples(&self, key: &str, start: f64, end: f64) -> Option<Vec<Sample>> {
        let all = (self.world.samples)(key)?;
        Some(
            all.into_iter()
                .filter(|(t, _)| start <= *t && *t < end)
                .map(|(t, v)| Sample { t, value: Some(v).filter(|x| x.is_finite()) })
                .collect(),
        )
    }

    /// `_history`.
    fn history(&self, key: Option<&str>, what: &str, hours: i64, until: f64) -> TR<Vec<Sample>> {
        let Some(key) = key else {
            return Err(Fail::Py(format!("A measurement key for {what} is required.")));
        };
        self.get_samples(key, until - (hours * 3600) as f64, until + 1.0).ok_or_else(|| {
            Fail::Py(format!("Measurement {what} ({}): No measurement channel definition for {}.", py_repr(key), py_repr(key)))
        })
    }

    /// `_latest`.
    fn latest(&self, key: &str, samples: &[Sample], now: f64, what: &str) -> TR<Sample> {
        latest_measurement(key, samples, now, self.max_age).map_err(|e| Fail::Py(format!("The measurement of {what} is unusable: {e}.")))
    }

    fn read_series(&self, key: &str) -> TR<Vec<f64>> {
        let g = self.grid;
        let end = (g.start_s + g.prediction_hours * 3600) as f64;
        let s = (self.series)(key);
        eos_genetic::request::forecast::bounded_forecast_array(s.as_deref(), g.origin_s as f64, end, g.interval).map_err(Fail::Py)
    }

    /// `_occupied_band`: das Komfortband folgt dem Raumsollwert des Nutzers, wenn ein frischer vorliegt.
    fn occupied_band(&self, zone: &Zone, configured: Band) -> Band {
        let Some(key) = zone.target_measurement_key.as_deref() else {
            return configured;
        };
        let obs = self.observation();
        let age = zone.target_max_age_seconds as f64;
        let Some(samples) = self.get_samples(key, obs - age, obs + 1.0) else {
            return configured;
        };
        let Ok(target) = latest_measurement(key, &samples, obs, age) else {
            return configured;
        };
        let floor = zone.absence_minimum_temperature_c.filter(|f| *f != 0.0).unwrap_or(DEFAULT_ABSENCE_MINIMUM_C);
        let Some(target) = target.value else {
            return configured;
        };
        if !(floor <= target && target <= MAX_ROOM_TARGET_C) {
            return configured;
        }
        let shift = target - configured.target;
        Band { min: floor.max(configured.min + shift), target, max: configured.max.max(target) }
    }

    /// `_zone`.
    fn zone(&self, source: &Source) -> TR<&Zone> {
        if !source.kind_heat_pump || source.heat_pump.is_none() {
            return Err(Fail::Py(format!(
                "Heat source {} is of kind {}; only heat pump sources with a performance map are planned as thermal devices.",
                source.id,
                py_repr(if source.kind_heat_pump { "heat_pump" } else { "electric_room" })
            )));
        }
        if source.zone_ids.len() != 1 {
            return Err(Fail::Py(format!("Heat source {} needs exactly one zone in zone_ids, has {}.", source.id, source.zone_ids.len())));
        }
        let zone_id = &source.zone_ids[0];
        match self.zones.get(zone_id) {
            Some(z) if z.enabled => Ok(z),
            _ => Err(Fail::Py(format!(
                "Thermal zone {} of heat source {} is not configured or not enabled (thermal.zones).",
                py_repr(zone_id),
                source.id
            ))),
        }
    }

    /// `_delivery`: Nenntemperatur je Slot (Heizkurve oder fester Wert).
    fn delivery(&self, hp: &HeatPumpCfg, outdoor: &[f64], target_c: f64) -> TR<Vec<f64>> {
        if let Some(curve) = &hp.heating_curve {
            return outdoor
                .iter()
                .map(|t| {
                    heatpump::evaluate_water_heating_curve(curve, &Weather { temp_air: Some(*t), ..Weather::default() }, target_c)
                        .map_err(Fail::Py)
                })
                .collect();
        }
        if let Some(d) = hp.delivery_temperature_c {
            return Ok(vec![d; outdoor.len()]);
        }
        Err(Fail::Py("Configure a delivery rating temperature or a water heating curve of the heat pump.".into()))
    }

    /// `_source_temperature`: Quellentemperatur je Slot bei Wasser/Sole, `None` bei Luft.
    fn source_temperature(&self, hp: &HeatPumpCfg, heat_pump_type: &str, slots: usize) -> TR<Option<Vec<f64>>> {
        if heat_pump_type.starts_with("air_to_") {
            return Ok(None);
        }
        let mut value = hp.source_temperature_c;
        if value.is_none()
            && let Some(key) = hp.source_temperature_measurement_key.as_deref()
        {
            let samples = self.history(Some(key), "source temperature of the heat pump", 1, self.observation())?;
            value = latest_measurement(key, &samples, self.observation(), self.max_age).map_err(Fail::Py)?.value;
        }
        let Some(v) = value else {
            return Err(Fail::Py(
                "Water and brine heat pumps need a source temperature: set heat_pump.source_temperature_c or a measurement key for it."
                    .into(),
            ));
        };
        Ok(Some(vec![v; slots]))
    }

    /// `_operating_state`: lief die Quelle vor Slot 0?
    fn operating_state(&self, source: &Source, hp: &HeatPumpCfg, power: &[Sample]) -> TR<bool> {
        let threshold = hp.electrical.standby_power_w.unwrap_or(0.0) + (0.5 * source.min_electric_power_w).max(RUNNING_THRESHOLD_FLOOR_W);
        let rows: Vec<bool> = power.iter().filter_map(|r| r.value.filter(|v| v.is_finite()).map(|v| v >= threshold)).collect();
        match rows.last() {
            Some(b) => Ok(*b),
            None => Err(Fail::Py(format!("No electric power measurement of heat source {} to tell whether it was running.", source.id))),
        }
    }

    /// `_initial_state`.
    #[allow(clippy::too_many_arguments)]
    fn initial_state(
        &self,
        source: &Source,
        zone: &Zone,
        hp: &HeatPumpCfg,
        profile: &Profile,
        model: &Building,
        distribution: &Distribution,
        room: &[Sample],
        outside: &[Sample],
        power: &[Sample],
        delivery: &[f64],
        source_temperature: Option<&[f64]>,
    ) -> TR<Vec<f64>> {
        let now = self.observation();
        let age = self.max_age;
        let size_w = max_heat_w(profile);
        let electric_key = source.electric_power_measurement_key.as_deref().unwrap_or("");
        let current_power = self.latest(electric_key, power, now, &format!("the electric power of {}", source.id))?;
        let outdoor_key = zone.outdoor_temperature_measurement_key.as_deref().unwrap_or("");
        let current_outside = self.latest(outdoor_key, outside, now, &format!("the outdoor temperature of {}", zone.zone_id))?;
        let mut heat_history: Option<Vec<Sample>> = None;
        let input_override;
        if let Some(key) = source.thermal_power_measurement_key.as_deref() {
            let mut hh = measured_samples(
                &self.history(Some(key), &format!("delivered heat of heat source {}", source.id), zone.state_history_hours, now)?,
                now,
            );
            if let Some(threshold) = source.thermal_power_idle_electric_threshold_w {
                let stamps: Vec<f64> = hh.iter().map(|r| r.t).collect();
                let electric = sample_values(power, &stamps, age)?;
                hh = hh
                    .iter()
                    .zip(&electric)
                    .map(|(row, value)| Sample {
                        t: row.t,
                        value: value.as_ref().map(|v| if *v <= threshold { 0.0 } else { row.value.unwrap_or(f64::NAN) }),
                    })
                    .collect();
            }
            let heat = self.latest(key, &hh, now, &format!("the delivered heat of {}", source.id))?.value;
            let Some(heat) = heat.filter(|h| h.is_finite()) else {
                return Err(Fail::Py("Delivered heat input must be fresh and finite.".into()));
            };
            if heat < -size_w {
                return Err(Fail::Py(format!(
                    "Delivered heat input {heat:.0} W is below the plausible minimum {:.0} W (the size of the heat pump, sensor error).",
                    -size_w
                )));
            }
            input_override = heat;
            heat_history = Some(hh);
        } else {
            let record = Weather { temp_air: current_outside.value, ..Weather::default() };
            let current_source = source_temperature.map(|s| s[0]);
            let estimate = heatpump::infer_thermal_power_from_electric(
                profile,
                &record,
                delivery[0],
                0.0f64.max(current_power.value.unwrap_or(0.0)),
                &hp.electrical,
                current_source,
            )
            .map_err(|e| {
                Fail::Py(format!(
                    "The delivered heat of {} cannot be inferred from its electric power ({e}); bind a delivered heat measurement in devices.heat_sources.<source>.thermal_power_measurement_key.",
                    source.id
                ))
            })?;
            input_override = estimate;
        }
        let air = matches!(distribution, Distribution::Air(_));
        let room_key = zone.room_temperature_measurement_key.as_deref().unwrap_or("");
        let room_now = self.latest(room_key, room, now, &format!("the room temperature of {}", zone.zone_id))?;
        let anchor = if air { room_now.t } else { now };
        let state = estimate_thermal_state(&EstimateArgs {
            model,
            room,
            outdoor: outside,
            power,
            keys: (room_key, outdoor_key, electric_key),
            now: anchor,
            start: anchor,
            max_age: age,
            minimum_history_hours: zone.minimum_state_history_hours,
            negative_idle_tolerance_w: source.idle_power_tolerance_w,
            model_input_power_w: Some(input_override),
            model_input_history: heat_history.as_deref(),
            room_observation_window_seconds: zone.state_room_observation_window_seconds,
            min_model_input_w: -size_w,
        })
        .map_err(|e| Fail::Py(format!("The thermal state of zone {} cannot be estimated: {e}", py_repr(&zone.zone_id))))?;
        let mut values = vec![state.room_c, state.mass_c];
        if air {
            let Some(key) = zone.air_temperature_measurement_key.as_deref() else {
                return Err(Fail::Py(format!(
                    "Thermal zone {} has an air distribution and needs distribution_measurements.air_temperature_measurement_key.",
                    py_repr(&zone.zone_id)
                )));
            };
            let samples = self.history(Some(key), &format!("air temperature of zone {}", zone.zone_id), zone.state_history_hours, now)?;
            let air_sample = self.latest(key, &samples, anchor, &format!("the air temperature of {}", zone.zone_id))?;
            let Some(v) = air_sample.value else {
                return Err(Fail::Py(format!("The air temperature measurement {} has no value.", py_repr(key))));
            };
            values.push(v);
        }
        Ok(values)
    }

    /// `_presence`: Schätzungen je Viertelstunde und Index der ersten auf dem Raster; `None` ohne Anwesenheitsprognose.
    fn presence(&mut self, zone: &Zone) -> TR<Option<(Vec<PresenceEstimate>, usize)>> {
        let g = self.grid;
        let Some(area) = zone.presence_area_id.as_deref() else {
            return Ok(None);
        };
        if !self.presence_provider_history {
            return Ok(None);
        }
        if let Some(c) = self.presence_cache.get(&zone.zone_id) {
            return Ok(Some(c.clone()));
        }
        let obs = self.observation();
        let first_quarter = (obs / 900.0).floor() * 900.0;
        let start_index = (((first_quarter - g.start_s as f64) / 900.0).floor() as i64).max(0);
        let total = g.control as i64 * (g.interval / 900);
        if total - start_index > 288 {
            return Err(Fail::Py("The presence forecast covers at most 288 quarter hours (72 h); shorten the control horizon.".into()));
        }
        let mut starts: Vec<f64> = (start_index..total).map(|i| g.start_s as f64 + (i * 900) as f64).collect();
        if starts.is_empty() {
            return Err(Fail::Py("The presence observation is outside the thermal control horizon.".into()));
        }
        starts[0] = obs;
        let Some(provider) = self.world.presence else {
            return Err(Fail::Unsupported("Anwesenheitsprognose PresenceHistory: der Motor hat keinen Anbieter dafür".into()));
        };
        let estimates = provider(area, obs, &starts).map_err(Fail::Py)?;
        let out = (estimates, start_index as usize);
        self.presence_cache.insert(zone.zone_id.clone(), out.clone());
        Ok(Some(out))
    }

    /// `_slot_presence`: Prognosewahrscheinlichkeit, wirksames Gewicht und gemeldete Abwesenheits-Viertel je Slot.
    fn slot_presence(&self, estimates: &[PresenceEstimate], start_index: usize) -> (Vec<Option<f64>>, Vec<f64>, Vec<i64>) {
        let g = self.grid;
        let per_slot = (g.interval / 900) as usize;
        let count = estimates.len() as i64;
        let comfort_probability = |e: &PresenceEstimate| -> f64 {
            if e.source == "reported_absence" || e.source == "manual_away" {
                return 0.0;
            }
            if ["reported_return", "manual_comfort", "unknown"].contains(&e.source.as_str())
                || e.probability.is_none()
                || (e.history_is_provisional && !self.allow_provisional)
            {
                return 1.0;
            }
            e.probability.unwrap_or(1.0)
        };
        let (mut raw, mut effective, mut away) = (Vec::new(), Vec::new(), Vec::new());
        for slot in 0..g.control {
            let rows: Vec<&PresenceEstimate> = (slot * per_slot..(slot + 1) * per_slot)
                .map(|q| &estimates[(q as i64 - start_index as i64).max(0).min(count - 1) as usize])
                .collect();
            let values: Vec<f64> = rows.iter().filter_map(|r| r.probability).collect();
            raw.push(if values.len() == rows.len() { Some(values.iter().copied().fold(f64::NEG_INFINITY, f64::max)) } else { None });
            effective.push(rows.iter().map(|r| comfort_probability(r)).fold(f64::NEG_INFINITY, f64::max));
            away.push(rows.iter().filter(|r| r.source == "reported_absence").count() as i64);
        }
        (raw, effective, away)
    }

    /// Komfortbänder, Schutzminima und Gewichte je Slot aus der Anwesenheitsprognose; ohne Prognose gilt durchgehend das
    /// belegte Band.
    fn presence_shape(
        &self,
        source: &Source,
        zone: &Zone,
        occupied: Band,
        forecast: Option<(Vec<PresenceEstimate>, usize)>,
        protection_floor: f64,
    ) -> TR<PresenceShape> {
        let grid = self.grid;
        let slots = grid.control;
        let mut bands: Vec<Band> = vec![occupied; slots];
        let mut raw_probability: Option<Vec<Option<f64>>> = None;
        let mut comfort_weight: Option<Vec<f64>> = None;
        let mut protection: Vec<f64> = vec![protection_floor; slots];
        let mut comfort_shortfall_c: Option<f64> = None;
        let mut weight: Option<Vec<[f64; 3]>> = None;
        let mut reference_room: Option<f64> = None;
        if let Some((estimates, start_index)) = forecast {
            let (raw, probability, away_quarters) = self.slot_presence(&estimates, start_index);
            raw_probability = Some(raw);
            let price = source.comfort_penalty_eur_per_kh.max(1e-12);
            let prices = [source.shortfall_first, source.shortfall_second, source.comfort_penalty_eur_per_kh];
            let ratios: Vec<f64> = prices.iter().map(|p| (p / price).min(1.0)).collect();
            weight = Some(probability.iter().map(|p| [p * ratios[0], p * ratios[1], p * ratios[2]]).collect());
            let absence =
                reported_absence_band(&occupied, zone.unoccupied_comfort.as_ref(), zone.absence_minimum_temperature_c).map_err(Fail::Py)?;
            let away_target = occupied.target.min(absence.target);
            reference_room = Some(away_target + probability[slots - 1] * (occupied.target - away_target));
            let floor = protection_floor.min(occupied.min);
            let occupied_max = occupied.max;
            let mut away_max = zone.unoccupied_comfort.map_or(occupied_max, |b| b.max);
            if zone.allow_warm_coasting {
                away_max = away_max.max(occupied_max);
            }
            let ceilings: Vec<f64> = probability.iter().map(|p| away_max + p * (occupied_max - away_max)).collect();
            let per_slot = grid.interval / 900;
            let reported_away: Vec<bool> = away_quarters.iter().map(|q| *q == per_slot).collect();
            protection = vec![floor; slots];
            for (s, q) in away_quarters.iter().enumerate() {
                if *q > 0 {
                    protection[s] = floor.max(absence.min);
                }
            }
            for (s, r) in reported_away.iter().enumerate() {
                if *r {
                    protection[s] = absence.min;
                }
            }
            bands = Vec::with_capacity(slots);
            for s in 0..slots {
                if reported_away[s] {
                    bands.push(absence);
                } else {
                    let lower = protection[s];
                    let upper = ceilings[s].max(protection[s]);
                    bands.push(Band::new(lower, occupied.target.max(lower).min(upper), upper).map_err(Fail::Py)?);
                }
            }
            comfort_shortfall_c = Some(occupied.min);
            comfort_weight = Some(probability.clone());
        }
        Ok(PresenceShape { bands, raw_probability, comfort_weight, protection, comfort_shortfall_c, weight, reference_room })
    }

    /// `_device`: das Wärmegerät einer Quelle.
    fn device(&mut self, source: &Source) -> TR<ThermalDevice> {
        let grid = self.grid;
        let zone = self.zone(source)?.clone();
        let Some(hp) = source.heat_pump.as_ref() else {
            return Err(Fail::Py(format!("Heat source {} has no heat pump configuration.", source.id)));
        };
        let Some(profile) = hp.profile.as_ref() else {
            return Err(Fail::Unsupported("Wärmepumpen-Voreinstellung (heat_pump.preset): Katalog nicht portiert".into()));
        };
        let Some(model) = zone.model.clone() else {
            return Err(Fail::Py(format!(
                "Thermal zone {} needs calibrated building parameters in thermal.zones.<zone>.model_parameters (room_loss_per_hour, room_mass_exchange_per_hour, mass_capacity_ratio, heat_gain_kelvin_per_kwh); learned parameters are not stored in the configuration.",
                py_repr(&zone.zone_id)
            )));
        };
        let Some(occupied) = zone.comfort else {
            return Err(Fail::Py(format!("Thermal zone {} needs a comfort band (thermal.zones).", py_repr(&zone.zone_id))));
        };
        let occupied = self.occupied_band(&zone, occupied);
        let distribution = zone.distribution.clone().unwrap_or(Distribution::Direct);
        let slots = grid.control;
        let observation = self.observation();
        let history_hours = zone.state_history_hours;

        let outdoor_all = self.read_series("weather_temp_air")?;
        let outdoor: Vec<f64> = outdoor_all.iter().skip(grid.first).take(slots).copied().collect();
        if outdoor.len() < slots || !outdoor.iter().all(|x| x.is_finite()) {
            return Err(Fail::Py(
                "The weather forecast lacks the outdoor temperature (weather_temp_air) for the control horizon; configure a weather provider that covers it.".into(),
            ));
        }
        // Ohne Feuchte-Reihe (Python: der Anbieter kennt den Schlüssel nicht, Lücke = NaN) bleibt die Feuchte aus.
        let humidity: Option<Vec<f64>> = if (self.series)("weather_relative_humidity").is_none() {
            None
        } else {
            let hum_all = self.read_series("weather_relative_humidity")?;
            let hum: Vec<f64> = hum_all.iter().skip(grid.first).take(slots).copied().collect();
            if hum.len() == slots && hum.iter().all(|x| x.is_finite()) { Some(hum) } else { None }
        };

        let delivery = self.delivery(hp, &outdoor, occupied.target)?;
        let source_temperature = self.source_temperature(hp, &profile.heat_pump_type, slots)?;

        let room_key = zone.room_temperature_measurement_key.as_deref();
        let room = measured_samples(
            &self.history(room_key, &format!("room temperature of zone {}", zone.zone_id), history_hours, observation)?,
            observation,
        );
        let outside_key = zone.outdoor_temperature_measurement_key.as_deref();
        let outside = measured_samples(
            &self.history(outside_key, &format!("outdoor temperature of zone {}", zone.zone_id), history_hours, observation)?,
            observation,
        );
        let power_key = source.electric_power_measurement_key.as_deref();
        let power = measured_samples(
            &self.history(power_key, &format!("electric power of heat source {}", source.id), history_hours, observation)?,
            observation,
        );
        let initial = self.initial_state(
            source,
            &zone,
            hp,
            profile,
            &model,
            &distribution,
            &room,
            &outside,
            &power,
            &delivery,
            source_temperature.as_deref(),
        )?;
        let running = self.operating_state(source, hp, &power)?;
        let forecast = self.presence(&zone)?;
        let protection_floor = zone.absence_minimum_temperature_c.unwrap_or(DEFAULT_ABSENCE_MINIMUM_C);
        let PresenceShape { bands, raw_probability, comfort_weight, protection, comfort_shortfall_c, weight, reference_room } =
            self.presence_shape(source, &zone, occupied, forecast, protection_floor)?;
        let blocked = self.blocked(&source.id);
        let params = build_thermal_device(&DeviceArgs {
            building: &model,
            distribution: &distribution,
            profile,
            outdoor_c: &outdoor,
            bands: &bands,
            comfort_shortfall_c,
            initial_temperature_c: &initial,
            delivery_c: &delivery,
            slot_seconds: grid.interval as f64,
            first_slot_fraction: grid.first_slot_fraction(),
            electrical: &hp.electrical,
            initial_running: running,
            blocked: blocked.as_deref(),
            source_temperature_c: source_temperature.as_deref(),
            relative_humidity: humidity.as_deref(),
            defrost: &hp.defrost,
            protection_min_c: &protection,
            reference_room_c: reference_room,
            max_electric_power_w: source.max_electric_power_w,
            under_weight: weight.as_deref(),
            name: &source.id,
        })
        .map_err(Fail::Py)?;
        Ok(ThermalDevice {
            source_id: source.id.clone(),
            zone_id: zone.zone_id.clone(),
            params,
            comfort_eur_per_kh: source.comfort_penalty_eur_per_kh,
            protection_eur_per_kh: source.protection_penalty_eur_per_kh,
            bands,
            presence_probability: raw_probability,
            presence_comfort_weight: comfort_weight,
        })
    }
}

/// Ergebnis von `ThermalResolver::presence_shape`.
struct PresenceShape {
    bands: Vec<Band>,
    raw_probability: Option<Vec<Option<f64>>>,
    comfort_weight: Option<Vec<f64>>,
    protection: Vec<f64>,
    comfort_shortfall_c: Option<f64>,
    weight: Option<Vec<[f64; 3]>>,
    reference_room: Option<f64>,
}

/// `reported_absence_band`: Band bei gemeldeter Abwesenheit; sein Minimum gilt immer.
fn reported_absence_band(occupied: &Band, unoccupied: Option<&Band>, minimum_temperature_c: Option<f64>) -> Result<Band, String> {
    if let Some(u) = unoccupied
        && minimum_temperature_c.is_none()
    {
        return Ok(*u);
    }
    let minimum = occupied.min.min(minimum_temperature_c.unwrap_or(DEFAULT_ABSENCE_MINIMUM_C));
    if let Some(u) = unoccupied {
        return Band::new(minimum, minimum.max(u.target), minimum.max(u.max));
    }
    Band::new(minimum, minimum + 0.3, (minimum + 0.3).max(occupied.target))
}

/// `max_heat_w`: Größe der Wärmepumpe = größte Wärme im Kennfeld [W].
fn max_heat_w(profile: &Profile) -> f64 {
    profile
        .thermal_max_points
        .iter()
        .map(|p| p.thermal_power_w)
        .chain(profile.operating_points.iter().map(|p| p.thermal_power_w))
        .fold(f64::NEG_INFINITY, f64::max)
}

/// Alle Wärmegeräte der Aufgabe (`ThermalResolver.resolve_available`).
///
/// `world == None` (der Motor hat weder Messspeicher noch Anwesenheit für die Wärmeplanung): sobald eine Quelle
/// konfiguriert ist, [`Resolve::Unsupported`].
pub fn resolve_available(
    cfg: &Value,
    heat_sources: &[Value],
    grid: &TimeGrid,
    series: &dyn Fn(&str) -> Option<Vec<(f64, f64)>>,
    world: Option<&ThermalWorld>,
) -> Result<ThermalOutcome, Resolve> {
    if world.is_none() && !heat_sources.is_empty() {
        return Err(Resolve::Unsupported("Wärmequellen: der Motor hat keine Messwert- und Anwesenheitsquelle für die Wärmeplanung".into()));
    }
    let mut sources = Vec::new();
    for entry in heat_sources {
        sources.push(parse_source(entry)?);
    }
    // Geräte-ID-Eindeutigkeit über Gruppen hinweg prüft der Aufrufer (`resolve`).
    let mut zones = BTreeMap::new();
    if let Some(z) = at(cfg, &["thermal", "zones"]).and_then(Value::as_object) {
        for (k, v) in z {
            zones.insert(k.clone(), parse_zone(k, v)?);
        }
    }
    let provider = at(cfg, &["presence", "provider"]).and_then(Value::as_str);
    // `SettingsEOSDefaults.validate_thermal_references`: unbekannte Zonen, zwei Quellen je Zone, Anwesenheitsflächen.
    let mut planned_zones: BTreeMap<&str, &str> = BTreeMap::new();
    for s in &sources {
        if let Some(unknown) = s.zone_ids.iter().find(|z| !zones.contains_key(*z)) {
            let mut all: Vec<&String> = s.zone_ids.iter().filter(|z| !zones.contains_key(*z)).collect();
            all.sort();
            let _ = unknown;
            return invalid(format!("Heat source {:?} references unknown thermal zones: {all:?}", s.id));
        }
        if s.enabled && s.kind_heat_pump {
            for z in &s.zone_ids {
                let first = *planned_zones.entry(z).or_insert(&s.id);
                if first != s.id {
                    return invalid(format!("Thermal zone {z:?} is heated by two heat sources, {first:?} and {:?}", s.id));
                }
            }
        }
    }
    let presence_zones = at(cfg, &["presence", "zones"]).and_then(Value::as_object);
    for z in zones.values() {
        if let Some(area) = &z.presence_area_id
            && !presence_zones.is_some_and(|p| p.contains_key(area))
        {
            return invalid(format!("Thermal zone {:?} references an unknown presence area", z.zone_id));
        }
    }
    if provider.is_some() {
        for b in presence_zones.into_iter().flat_map(|p| p.values()) {
            let key = b.get("measurement_key").and_then(Value::as_str).unwrap_or_default();
            let quantity = at(cfg, &["measurement", "channels", key, "quantity"]).and_then(Value::as_str);
            if quantity != Some("presence") {
                return invalid("Presence providers require a typed EOS presence measurement channel");
            }
        }
    }
    let enabled: Vec<&Source> = sources.iter().filter(|s| s.enabled).collect();
    if enabled.is_empty() {
        return Ok(ThermalOutcome { devices: Vec::new(), warnings: Vec::new() });
    }
    let Some(world) = world else {
        return Ok(ThermalOutcome { devices: Vec::new(), warnings: Vec::new() });
    };
    // EOS d461b80d `ThermalResolver.__init__`: eine Sperre muss nach ihrem Beginn enden.
    for (source_id, periods) in world.blocks {
        if let Some((start, end)) = periods.iter().find(|(start, end)| end <= start) {
            let at = |t: f64| super::resolve::local_iso((t * 1000.0).round() as i64, &grid.tz).replacen('T', " ", 1);
            return invalid(format!("A block of heat source {source_id} must end after its start: {} to {}.", at(*start), at(*end)));
        }
    }
    let unknown: Vec<&String> = world.blocks.keys().filter(|k| !enabled.iter().any(|s| &s.id == *k)).collect();
    if !unknown.is_empty() {
        return invalid(format!("Blocks supplied for unknown or disabled heat sources: {unknown:?}."));
    }
    let max_age = at(cfg, &["thermal", "measurement_max_age_seconds"]).and_then(Value::as_f64).unwrap_or(180.0);
    let mut resolver = Resolver {
        cfg,
        grid,
        series,
        world,
        zones,
        max_age,
        presence_provider_history: provider == Some("PresenceHistory"),
        allow_provisional: at(cfg, &["presence", "allow_provisional_setback"]).and_then(Value::as_bool).unwrap_or(false),
        presence_cache: BTreeMap::new(),
    };
    let _ = resolver.cfg;
    let (mut devices, mut warnings) = (Vec::new(), Vec::new());
    for source in enabled {
        match resolver.device(source) {
            Ok(d) => devices.push(d),
            Err(Fail::Unsupported(m)) => return Err(Resolve::Unsupported(m)),
            Err(Fail::Py(message)) => {
                let message = if message.is_empty() { "ValueError".to_string() } else { message };
                warnings.push(json!({"code": THERMAL_NOT_PLANNED, "message": message, "devices": [source.id]}));
            }
        }
    }
    Ok(ThermalOutcome { devices: at_shared_comfort_price(devices), warnings })
}

/// `at_shared_comfort_price` (EOS d461b80d `request/thermal.py`): Das Ziel multipliziert die Stufengewichte aller
/// Wärmequellen mit dem höchsten Komfortpreis. Die Preise der ersten beiden Unterschreitungsstufen gehören ihrer Quelle
/// und dürfen mit ihm nicht steigen; die dritte Stufe ist der Komfortpreis selbst.
fn at_shared_comfort_price(mut devices: Vec<ThermalDevice>) -> Vec<ThermalDevice> {
    let shared = devices.iter().map(|d| d.comfort_eur_per_kh).fold(0.0, f64::max);
    for device in &mut devices {
        // Nur mit Anwesenheitsprognose gibt es Stufen (ohne sie ist das Gewicht überall 1).
        if device.presence_comfort_weight.is_none() || device.comfort_eur_per_kh.partial_cmp(&shared) != Some(std::cmp::Ordering::Less) {
            continue;
        }
        let ratio = device.comfort_eur_per_kh / shared;
        let Some(data) = device.params.get_mut("under_weight").and_then(|w| w.get_mut("data")).and_then(Value::as_array_mut) else {
            continue;
        };
        for (index, value) in data.iter_mut().enumerate() {
            if index % 3 == 2 {
                continue;
            }
            if let Some(x) = value.as_str().and_then(|t| t.parse::<f64>().ok()) {
                *value = fl(x * ratio);
            }
        }
    }
    devices
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn device(id: &str, comfort: f64, presence: bool) -> ThermalDevice {
        ThermalDevice {
            source_id: id.into(),
            zone_id: id.into(),
            params: json!({"under_weight": {"shape": [2, 3], "data": ["1.0", "0.5", "1.0", "0.25", "1.0", "1.0"]}}),
            comfort_eur_per_kh: comfort,
            protection_eur_per_kh: 1000.0,
            bands: Vec::new(),
            presence_probability: None,
            presence_comfort_weight: presence.then(|| vec![1.0, 1.0]),
        }
    }

    fn weights(d: &ThermalDevice) -> Vec<f64> {
        d.params["under_weight"]["data"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().parse().unwrap()).collect()
    }

    #[test]
    fn stufen_zum_gemeinsamen_komfortpreis() {
        // EOS d461b80d `at_shared_comfort_price`: das Ziel nimmt den höchsten Komfortpreis (100); die ersten beiden
        // Stufen der billigeren Quelle (25) werden auf ihren eigenen Preis zurückgerechnet, die dritte bleibt.
        let out = at_shared_comfort_price(vec![device("hp1", 100.0, true), device("hp2", 25.0, true), device("hp3", 25.0, false)]);
        assert_eq!(weights(&out[0]), vec![1.0, 0.5, 1.0, 0.25, 1.0, 1.0]);
        assert_eq!(weights(&out[1]), vec![0.25, 0.125, 1.0, 0.0625, 0.25, 1.0]);
        // Ohne Anwesenheitsprognose gibt es keine Stufen.
        assert_eq!(weights(&out[2]), vec![1.0, 0.5, 1.0, 0.25, 1.0, 1.0]);
    }
}
