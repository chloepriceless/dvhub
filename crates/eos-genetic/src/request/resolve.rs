//! Auftrag → `GeneticOptimizationParameters` + `RunConfig`, Schritt für Schritt wie EOS:
//! Konfigurations-PUTs, Prognose-Importe, Messwerte, dann `POST /v1/optimize`
//! (`EnergyManagement.run` bis `ConfigOptimizationRequest.resolve()`).

use std::fmt;

use chrono::DateTime;
use chrono_tz::Tz;
use serde_json::{Map, Value};

use super::coerce::*;
use super::config::{
    ApplianceCfg, BatteryCfg, ELECPRICE_PROVIDERS, EosConfig, FEEDIN_PROVIDERS, InverterCfg, LOAD_PROVIDERS, PV_PROVIDERS,
};
use super::forecast::bounded_forecast_array;
use super::job::Job;
use super::store::{self, ImportOutcome, Sequence};
use super::zeit;
use crate::params::{
    ElectricVehicleParameters, EnergyManagementParameters, FeedInTariff, GeneticOptimizationParameters, HomeApplianceParameters,
    InputDateTime, InverterParameters, SolarPanelBatteryParameters, soc_value_credit_is_finite,
};
use crate::settings::RunConfig;

/// Letzte Lösung dieses Dienstes (`ems.genetic_solution()`), für den Warmstart.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LastSolution {
    pub start_solution: Option<Vec<f64>>,
    /// ISO-8601 (mit Versatz), wie `GeneticSolution.start_solution_datetime`.
    pub start_solution_datetime: Option<String>,
}

/// Einstellungen des Aufrufers.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolveOptions {
    /// Zeitpunkt von `POST /v1/optimize` [Unix-ms].
    pub now_ms: i64,
    /// Letzte Lösung dieses Dienstes (Warmstart ohne `start_solution` im Rumpf).
    pub last_solution: Option<LastSolution>,
    /// `true` (Standard) wie der Rechendienst: ein von EOS abgelehnter PUT bricht den Auftrag
    /// ab. `false` wie ein dauerhaft laufendes EOS: der abgelehnte Aufruf bleibt wirkungslos.
    pub strict: bool,
}

impl ResolveOptions {
    pub fn at(now_ms: i64) -> ResolveOptions {
        ResolveOptions { now_ms, last_solution: None, strict: true }
    }
}

/// Fehler, mit der Stelle, an der EOS ablehnt.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolveError {
    /// `PUT /v1/config/<path>` → HTTP 400 (rc3 antwortet auf jede Ablehnung mit 400).
    Config { path: String, message: String },
    /// `PUT /v1/prediction/import/<provider>` → HTTP 404/400/500.
    Prediction { provider: String, status: u16, message: String },
    /// `PUT /v1/measurement/value` → HTTP 404/400.
    Measurement { key: String, status: u16, message: String },
    /// Rumpf von `POST /v1/optimize` ungültig → HTTP 422.
    Request(String),
    /// `resolve()` scheitert: EOS loggt die Meldung und antwortet 503 („No new solution was
    /// produced. Check configured devices and forecast coverage.“).
    Resolve(String),
    /// Gültig in EOS, aber nativ nicht nachgebildet (z. B. Prognose aus dem Netz).
    Unsupported(String),
}

impl ResolveError {
    /// Kurzer Code wie im Rechendienst.
    pub fn code(&self) -> &'static str {
        match self {
            ResolveError::Config { .. } => "eos_rejected_config",
            ResolveError::Prediction { .. } => "eos_rejected_prediction",
            ResolveError::Measurement { .. } => "eos_rejected_measurement",
            ResolveError::Request(_) => "invalid_payload",
            ResolveError::Resolve(_) => "no_solution",
            ResolveError::Unsupported(_) => "unsupported",
        }
    }

    /// HTTP-Status, mit dem EOS antworten würde.
    pub fn http_status(&self) -> u16 {
        match self {
            ResolveError::Config { .. } => 400,
            ResolveError::Prediction { status, .. } | ResolveError::Measurement { status, .. } => *status,
            ResolveError::Request(_) => 422,
            ResolveError::Resolve(_) => 503,
            ResolveError::Unsupported(_) => 501,
        }
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::Config { path, message } => write!(f, "PUT /v1/config/{path}: {message}"),
            ResolveError::Prediction { provider, message, .. } => write!(f, "PUT /v1/prediction/import/{provider}: {message}"),
            ResolveError::Measurement { key, message, .. } => write!(f, "PUT /v1/measurement/value ({key}): {message}"),
            ResolveError::Request(m) | ResolveError::Resolve(m) | ResolveError::Unsupported(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ResolveError {}

fn resolve_err(m: impl Into<String>) -> ResolveError {
    ResolveError::Resolve(m.into())
}

// ---------------------------------------------------------------------------------------------
// Konfiguration
// ---------------------------------------------------------------------------------------------

/// Lauf-Zeitzone aus den Konfigurationspfaden (letzter `timezone_override`), sonst EOS'
/// Standardort (Berlin).
fn tentative_tz(job: &Job) -> Tz {
    let mut tz: Option<Tz> = None;
    for (path, value) in &job.config {
        let p = path.trim_matches('/');
        let v = match p {
            "general/timezone_override" => Some(value),
            "general" => value.get("timezone_override"),
            _ => None,
        };
        if let Some(v) = v {
            match v {
                Value::String(s) => {
                    if let Ok(t) = s.parse::<Tz>() {
                        tz = Some(t);
                    }
                }
                Value::Null => tz = None,
                _ => {}
            }
        }
    }
    tz.unwrap_or(chrono_tz::Europe::Berlin)
}

fn apply_all(job: &Job, tz: Tz, strict: bool) -> Result<EosConfig, ResolveError> {
    let mut cfg = EosConfig::new(tz);
    for (path, value) in &job.config {
        if let Err(message) = cfg.apply(path, value) {
            if strict {
                return Err(ResolveError::Config { path: path.clone(), message });
            }
        }
    }
    Ok(cfg)
}

/// Konfiguration nach allen PUTs des Auftrags (`strict`: erster abgelehnter PUT = Fehler).
pub fn build_config(job: &Job, strict: bool) -> Result<EosConfig, ResolveError> {
    let tz = tentative_tz(job);
    let cfg = apply_all(job, tz, strict)?;
    // Wurde der timezone_override abgelehnt, gilt eine andere Zeitzone: neu auswerten.
    if let Ok(real) = cfg.timezone() {
        if real != tz {
            return apply_all(job, real, strict);
        }
    }
    Ok(cfg)
}

/// Was `GET /v1/config` eines EOS 0.4 nach den PUTs dieses Auftrags antwortet (abgelehnte
/// PUTs bleiben wie in EOS ohne Wirkung). Nur die Abschnitte, die DVhub liest bzw. die den
/// Lauf bestimmen (siehe [`EosConfig::effective_json`]).
pub fn effective_config(job: &Job) -> Value {
    match build_config(job, false) {
        Ok(cfg) => cfg.effective_json(),
        Err(_) => EosConfig::new(chrono_tz::Europe::Berlin).effective_json(),
    }
}

// ---------------------------------------------------------------------------------------------
// Rumpf von POST /v1/optimize (`ConfigOptimizationRequest`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct RuntimeForecasts {
    pv_forecast_wh: Option<Vec<f64>>,
    total_load: Option<Vec<f64>>,
    electricity_price_per_wh: Option<Vec<f64>>,
    feed_in_tariff_per_wh: Option<Vec<f64>>,
    temperature_forecast: Option<Vec<Option<f64>>>,
}

#[derive(Debug, Clone, Default)]
struct OptimizeRequest {
    soc: Vec<(String, i64)>,
    forecasts: RuntimeForecasts,
    start_solution: Option<Vec<f64>>,
    start_solution_datetime: Option<DateTime<Tz>>,
}

fn req_err(loc: &str, msg: impl fmt::Display) -> ResolveError {
    ResolveError::Request(format!("{loc}: {msg}"))
}

/// `GeneticOptimizationParameters.transform_start_solution_datetime`: ISO mit Versatz behält
/// seinen Versatz, sonst `to_datetime()` (Ortszeit).
fn start_solution_datetime(v: &Value, tz: Tz) -> Result<Option<DateTime<Tz>>, String> {
    if v.is_null() {
        return Ok(None);
    }
    zeit::parse_value(v, tz).map(Some)
}

fn parse_request(body: &Value, tz: Tz) -> Result<OptimizeRequest, ResolveError> {
    let mut req = OptimizeRequest::default();
    let obj = match body {
        Value::Null => return Ok(req),
        Value::Object(m) => m,
        _ => return Err(req_err("body", "Input should be a valid dictionary or object to extract fields from")),
    };
    for (k, v) in obj {
        match k.as_str() {
            "soc" => match v {
                Value::Object(m) => {
                    for (id, s) in m {
                        let pct = py_int(s).map_err(|e| req_err(&format!("body.soc.{id}"), e))?;
                        if !(0..=100).contains(&pct) {
                            let msg = if pct < 0 {
                                "Input should be greater than or equal to 0"
                            } else {
                                "Input should be less than or equal to 100"
                            };
                            return Err(req_err(&format!("body.soc.{id}"), msg));
                        }
                        req.soc.push((id.clone(), pct));
                    }
                }
                _ => return Err(req_err("body.soc", "Input should be a valid dictionary")),
            },
            "forecasts" => {
                let Value::Object(m) = v else {
                    return Err(req_err("body.forecasts", "Input should be a valid dictionary or instance of RuntimeForecasts"));
                };
                let list = |key: &str, x: &Value| -> Result<Option<Vec<f64>>, ResolveError> {
                    if x.is_null() {
                        return Ok(None);
                    }
                    py_float_list(x).map(Some).map_err(|e| req_err(&format!("body.forecasts.{key}"), e))
                };
                let mut f = RuntimeForecasts::default();
                // AliasChoices: der erste vorhandene Name gewinnt.
                let pick = |names: [&'static str; 2]| names.iter().find_map(|n| m.get(*n).map(|x| (*n, x)));
                for (n, _) in m {
                    let known = [
                        "pv_forecast_wh",
                        "pv_prognose_wh",
                        "total_load",
                        "gesamtlast",
                        "electricity_price_per_wh",
                        "strompreis_euro_pro_wh",
                        "feed_in_tariff_per_wh",
                        "einspeiseverguetung_euro_pro_wh",
                        "temperature_forecast",
                    ];
                    if !known.contains(&n.as_str()) {
                        return Err(req_err(&format!("body.forecasts.{n}"), "Extra inputs are not permitted"));
                    }
                }
                if let Some((n, x)) = pick(["pv_forecast_wh", "pv_prognose_wh"]) {
                    f.pv_forecast_wh = list(n, x)?;
                }
                if let Some((n, x)) = pick(["total_load", "gesamtlast"]) {
                    f.total_load = list(n, x)?;
                }
                if let Some((n, x)) = pick(["electricity_price_per_wh", "strompreis_euro_pro_wh"]) {
                    f.electricity_price_per_wh = list(n, x)?;
                }
                if let Some((n, x)) = pick(["feed_in_tariff_per_wh", "einspeiseverguetung_euro_pro_wh"]) {
                    f.feed_in_tariff_per_wh = list(n, x)?;
                }
                if let Some(x) = m.get("temperature_forecast") {
                    f.temperature_forecast = match x {
                        Value::Null => None,
                        Value::Array(items) => Some(
                            items
                                .iter()
                                .enumerate()
                                .map(|(i, t)| py_opt_float(t).map_err(|e| req_err(&format!("body.forecasts.temperature_forecast.{i}"), e)))
                                .collect::<Result<_, _>>()?,
                        ),
                        _ => return Err(req_err("body.forecasts.temperature_forecast", "Input should be a valid list")),
                    };
                }
                req.forecasts = f;
            }
            "start_solution" => {
                req.start_solution =
                    if v.is_null() { None } else { Some(py_float_list(v).map_err(|e| req_err("body.start_solution", e))?) };
            }
            "start_solution_datetime" => {
                req.start_solution_datetime =
                    start_solution_datetime(v, tz).map_err(|e| req_err("body.start_solution_datetime", format!("Value error, {e}")))?;
            }
            other => return Err(req_err(&format!("body.{other}"), "Extra inputs are not permitted")),
        }
    }
    Ok(req)
}

// ---------------------------------------------------------------------------------------------
// Prognosen und Messwerte
// ---------------------------------------------------------------------------------------------

/// Datenhaltung eines frischen EOS nach den Importen und Messwerten des Auftrags.
#[derive(Debug, Clone, Default)]
pub struct Stores {
    pub predictions: Vec<(String, Sequence)>,
    pub measurements: Sequence,
}

impl Stores {
    fn provider_mut(&mut self, provider: &str) -> &mut Sequence {
        if let Some(i) = self.predictions.iter().position(|(p, _)| p == provider) {
            return &mut self.predictions[i].1;
        }
        self.predictions.push((provider.to_string(), Sequence::default()));
        let last = self.predictions.len() - 1;
        &mut self.predictions[last].1
    }

    fn provider(&self, provider: &str) -> Option<&Sequence> {
        self.predictions.iter().find(|(p, _)| p == provider).map(|(_, s)| s)
    }
}

fn all_providers() -> impl Iterator<Item = &'static str> {
    PV_PROVIDERS.iter().chain(LOAD_PROVIDERS).chain(ELECPRICE_PROVIDERS).chain(FEEDIN_PROVIDERS).copied().chain([
        "WeatherBrightSky",
        "WeatherClearOutside",
        "WeatherImport",
        "WeatherOpenMeteo",
        "ElecFeeFixed",
        "ElecFeeImport",
    ])
}

fn load_stores(job: &Job, cfg: &EosConfig, strict: bool) -> Result<Stores, ResolveError> {
    let mut st = Stores::default();
    let tz = cfg.local_tz;
    for (provider, frame) in &job.predictions {
        let fail = |status: u16, message: String| ResolveError::Prediction { provider: provider.clone(), status, message };
        let result = if !all_providers().any(|p| p == provider) {
            Err(fail(404, format!("Provider '{provider}' not found.")))
        } else if store::is_ignored_import_provider(provider) {
            Ok(())
        } else if store::writable_keys(provider).is_none() {
            Err(fail(400, format!("Provider '{provider}' does not support data imports.")))
        } else {
            match store::import_frame(st.provider_mut(provider), provider, frame, tz) {
                Ok(ImportOutcome::Imported | ImportOutcome::Ignored) => Ok(()),
                Err(e) => Err(fail(500, e)),
            }
        };
        if let Err(e) = result {
            if strict {
                return Err(e);
            }
        }
    }
    let keys = cfg.measurement_keys();
    for m in &job.measurements {
        let fail = |status: u16, message: String| ResolveError::Measurement { key: m.key.clone(), status, message };
        let result = if m.key != "date_time" && !keys.contains(&m.key) {
            Err(fail(404, format!("Key '{}' not found in measurements", m.key)))
        } else {
            match zeit::parse_str(&m.datetime, tz) {
                Ok(dt) => {
                    st.measurements.update_value(&dt, &m.key, m.value);
                    Ok(())
                }
                Err(_) => Err(fail(400, format!("Invalid datetime '{}'", m.datetime))),
            }
        };
        if let Err(e) = result {
            if strict {
                return Err(e);
            }
        }
    }
    Ok(st)
}

/// `prediction.update_data()` für die aktiven Import-Provider: alte Datensätze vor
/// `keep_datetime` (= Start − `prediction.historic_hours`) entfernen.
fn trim_enabled(st: &mut Stores, cfg: &EosConfig, start: &DateTime<Tz>) {
    let historic = match cfg.prediction_historic_hours {
        Some(h) if h > 0 => h,
        _ => 0,
    };
    // pendulum: `start - Duration(hours=h)`; ab einem Tag als Kalendertage (Wanduhr).
    let keep = if historic >= 24 {
        zeit::local(start.timezone(), start.naive_local() - chrono::Duration::hours(historic))
    } else {
        *start - chrono::Duration::hours(historic)
    };
    for p in [&cfg.pvforecast_provider, &cfg.load_provider, &cfg.elecprice_provider, &cfg.feedintariff_provider].into_iter().flatten() {
        if let Some(i) = st.predictions.iter().position(|(n, _)| n == p) {
            st.predictions[i].1.delete_before(&keep);
        }
    }
}

/// `EnergyManagement.set_start_datetime`: auf den Slot abrunden (verstrichene Zeit ab
/// Mitternacht, damit doppelte Stunden ihren Versatz behalten).
pub fn slot_start(now: &DateTime<Tz>, interval_sec: i64) -> DateTime<Tz> {
    let midnight = zeit::int_ts(&zeit::start_of_day(now));
    let elapsed = zeit::int_ts(now) - midnight;
    zeit::from_ts(midnight + elapsed.div_euclid(interval_sec) * interval_sec, now.timezone())
}

// ---------------------------------------------------------------------------------------------
// resolve()
// ---------------------------------------------------------------------------------------------

fn aware(dt: &Option<DateTime<Tz>>) -> Option<InputDateTime> {
    dt.as_ref().map(|d| InputDateTime::Aware(zeit::to_fixed(d)))
}

fn validation(model: &str, field: &str, msg: String) -> ResolveError {
    resolve_err(format!("1 validation error for {model}\n{field}\n  {msg}"))
}

fn pv_bat_param(b: &BatteryCfg) -> Result<SolarPanelBatteryParameters, ResolveError> {
    if b.levelized_cost_of_storage_amt_kwh < 0.0 {
        return Err(validation(
            "SolarPanelBatteryParameters",
            "levelized_cost_of_storage_kwh",
            "Input should be greater than or equal to 0".into(),
        ));
    }
    Ok(SolarPanelBatteryParameters {
        device_id: b.device_id.clone(),
        hours: None,
        capacity_wh: b.capacity_wh,
        charging_efficiency: b.charging_efficiency,
        discharging_efficiency: b.discharging_efficiency,
        max_charge_power_w: b.max_charge_power_w,
        initial_soc_percentage: 0,
        min_soc_percentage: b.min_soc_percentage,
        max_soc_percentage: b.max_soc_percentage,
        charge_rates: Some(b.charge_rates.clone()),
        grid_export_rates: Some(b.grid_export_rates.clone()),
        levelized_cost_of_storage_kwh: b.levelized_cost_of_storage_amt_kwh,
        extra: Map::new(),
    })
}

/// `to_genetic_ev_bat_param`: E-Auto-Parameter aus der Gerätekonfiguration. Die Vorbereitung
/// scheitert nie an `soc_value_steps`: ist die Gutschrift der ganzen Kapazität nicht endlich (jeder
/// Betrag allein ist es), gilt `None` und Python loggt einen Fehler; die Einstellungen behalten die
/// Stufen (`GET /v1/config`).
fn ev_param(b: &BatteryCfg) -> ElectricVehicleParameters {
    let mut soc_value_steps = b.soc_value_steps.clone();
    if !soc_value_credit_is_finite(soc_value_steps.as_deref(), b.capacity_wh as f64) {
        let steps: Vec<String> = soc_value_steps
            .iter()
            .flatten()
            .map(|(s, a)| format!("({}, {})", super::config::py_float_repr(*s), super::config::py_float_repr(*a)))
            .collect();
        eprintln!(
            "ERROR Electric vehicle '{}': soc_value_steps [{}] give an infinite credit for capacity_wh {}; using None (no value above the target SoC) instead.",
            b.device_id,
            steps.join(", "),
            b.capacity_wh
        );
        soc_value_steps = None;
    }
    ElectricVehicleParameters {
        device_id: b.device_id.clone(),
        hours: None,
        capacity_wh: b.capacity_wh,
        charging_efficiency: b.charging_efficiency,
        discharging_efficiency: b.discharging_efficiency,
        max_charge_power_w: b.max_charge_power_w,
        initial_soc_percentage: 0,
        min_soc_percentage: b.min_soc_percentage,
        max_soc_percentage: b.max_soc_percentage,
        charge_rates: Some(b.charge_rates.clone()),
        // `to_genetic_ev_bat_param` reicht die Export-Stufen nicht weiter.
        grid_export_rates: None,
        min_soc_deadline_datetime: aware(&b.min_soc_deadline_datetime),
        min_soc_max_duration_h: b.min_soc_max_duration_h,
        charge_start_datetime: aware(&b.charge_start_datetime),
        soc_value_steps,
        extra: Map::new(),
    }
}

fn inverter_param(i: &InverterCfg) -> Result<InverterParameters, ResolveError> {
    let Some(max_power) = i.max_power_w else {
        return Err(resolve_err("Inverter max_power_w is required for optimization"));
    };
    Ok(InverterParameters {
        device_id: i.device_id.clone(),
        hours: None,
        max_power_wh: max_power,
        battery_id: i.battery_id.clone(),
        ac_to_dc_efficiency: i.ac_to_dc_efficiency,
        dc_to_ac_efficiency: i.dc_to_ac_efficiency,
        dc_to_ac_efficiency_curve: i.dc_to_ac_efficiency_curve.clone(),
        dc_to_ac_efficiency_reference_load_fraction: i.dc_to_ac_efficiency_reference_load_fraction,
        max_ac_charge_power_w: i.max_ac_charge_power_w,
        ac_charge_limits_total_charge: i.ac_charge_limits_total_charge,
        max_grid_import_power_w: i.max_grid_import_power_w,
        extra: Map::new(),
    })
}

fn appliance_param(a: &ApplianceCfg) -> Result<HomeApplianceParameters, ResolveError> {
    if a.cycle_time_windows.is_some() || a.time_windows.is_some() {
        return Err(ResolveError::Unsupported(format!(
            "home appliance {}: cycle_time_windows/time_windows are not supported by the native optimizer",
            a.device_id
        )));
    }
    Ok(HomeApplianceParameters {
        device_id: a.device_id.clone(),
        hours: None,
        consumption_wh: a.consumption_wh,
        duration_h: a.duration_h,
        num_cycles: a.effective_num_cycles().map_err(ResolveError::Unsupported)?,
        completed_cycles: 0,
        min_cycle_gap_h: a.min_cycle_gap_h,
        time_windows: None,
        shared_time_windows: None,
        load_profile_power_w: a.load_profile_power_w.clone(),
        load_profile_interval_seconds: a.load_profile_interval_seconds,
        schedule_mode: a.schedule_mode.clone(),
        earliest_start_datetime: aware(&a.earliest_start_datetime),
        deadline_datetime: aware(&a.deadline_datetime),
        deadline_policy: a.deadline_policy.clone(),
        extra: Map::new(),
    })
}

/// Anfangs-SoC eines Speichers: Rumpf, sonst frischer Messwert, sonst 0 %. rc3 (ohne main #1447):
/// der jüngste Datensatz im Fenster zählt, auch wenn er keinen SoC trägt (dann 0 %).
fn initial_soc(device: &BatteryCfg, req: &OptimizeRequest, st: &Stores, obs: &DateTime<Tz>, max_age: i64) -> i64 {
    if let Some((_, s)) = req.soc.iter().find(|(id, _)| *id == device.device_id) {
        return *s;
    }
    let key = device.measurement_key_soc_factor();
    let start = zeit::add_secs(obs, -max_age);
    let end = zeit::add_secs(obs, 1);
    let obs_ts = zeit::ts(obs);
    let samples: Vec<(f64, Option<f64>)> = st
        .measurements
        .key_to_lists(&key, Some(&start), Some(&end))
        .into_iter()
        .map(|(us, v)| (us as f64 / 1e6, v))
        .filter(|(t, _)| *t <= obs_ts)
        .collect();
    // max() liefert bei Gleichstand den ersten.
    let Some(&(t, v)) = samples.iter().fold(None::<&(f64, Option<f64>)>, |best, s| match best {
        Some(b) if b.0 >= s.0 => Some(b),
        _ => Some(s),
    }) else {
        return 0;
    };
    let Some(v) = v else {
        return 0;
    };
    if obs_ts - t > max_age as f64 || !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return 0;
    }
    (v * 100.0) as i64
}

/// Der Auftrag wie EOS ihn rechnen würde: Parameter für den GA und die Laufkonfiguration.
pub fn resolve(job: &Job, opts: &ResolveOptions) -> Result<(GeneticOptimizationParameters, RunConfig), ResolveError> {
    let cfg = build_config(job, opts.strict)?;
    let mut st = load_stores(job, &cfg, opts.strict)?;
    let tz = cfg.timezone().map_err(ResolveError::Unsupported)?;
    let req = parse_request(&job.optimize, tz)?;
    if let Some(src) = cfg.import_sources.first() {
        return Err(ResolveError::Unsupported(format!(
            "{src}: imports from configuration are not supported; use PUT /v1/prediction/import"
        )));
    }
    let settings = cfg.genetic.clone();
    let interval = settings.interval_sec;

    // EnergyManagement.run: Start (auf den Slot gerundet) und Beobachtungszeitpunkt.
    let observation = zeit::from_ms(opts.now_ms, tz);
    let start = slot_start(&observation, interval);
    trim_enabled(&mut st, &cfg, &start);

    // --- ConfigOptimizationRequest.resolve() ---
    let devices = &cfg.devices;
    let batteries = devices.batteries.clone().unwrap_or_default();
    let evs = devices.electric_vehicles.clone().unwrap_or_default();
    let inverters = devices.inverters.clone().unwrap_or_default();
    for (name, len, max) in [
        ("batteries", batteries.len(), devices.max_batteries),
        ("electric_vehicles", evs.len(), devices.max_electric_vehicles),
        ("inverters", inverters.len(), devices.max_inverters),
        ("home_appliances", devices.home_appliances.len(), devices.max_home_appliances),
    ] {
        if let Some(m) = max {
            if len as i64 > m {
                return Err(resolve_err(format!("devices.{name} exceeds configured maximum {m}.")));
            }
        }
        if name != "home_appliances" && len > 1 {
            return Err(resolve_err(format!("GENETIC supports at most one device in devices.{name}.")));
        }
    }
    let mut ids: Vec<&str> = batteries.iter().chain(&evs).map(|b| b.device_id.as_str()).collect();
    ids.extend(inverters.iter().map(|i| i.device_id.as_str()));
    ids.extend(devices.home_appliances.iter().map(|a| a.device_id.as_str()));
    let mut uniq = ids.clone();
    uniq.sort_unstable();
    uniq.dedup();
    if uniq.len() != ids.len() {
        return Err(resolve_err("Configured device IDs must be unique across device groups."));
    }
    let storage: Vec<&str> = batteries.iter().chain(&evs).map(|b| b.device_id.as_str()).collect();
    let mut unknown: Vec<String> = req.soc.iter().map(|(id, _)| id.clone()).filter(|id| !storage.contains(&id.as_str())).collect();
    unknown.sort();
    unknown.dedup();
    if !unknown.is_empty() {
        return Err(resolve_err(format!("SoC supplied for unconfigured devices: {}.", py_list_repr(&unknown))));
    }

    let max_age = settings.measurement_max_age_seconds;
    let mut battery = None;
    if let Some(device) = batteries.first() {
        let mut b = pv_bat_param(device)?;
        b.initial_soc_percentage = initial_soc(device, &req, &st, &observation, max_age);
        // rc3: keine periodische Vollladung (#1486 ist main) – kein Anheben von max_soc, keine Frist.
        battery = Some(b);
    }
    let mut ev = None;
    if let Some(device) = evs.first() {
        let mut e = ev_param(device);
        e.initial_soc_percentage = initial_soc(device, &req, &st, &observation, max_age);
        ev = Some(e);
    }
    let mut inverter = None;
    if let Some(device) = inverters.first() {
        if device.battery_id.as_deref() != battery.as_ref().map(|b: &SolarPanelBatteryParameters| b.device_id.as_str()) {
            return Err(resolve_err("Inverter battery_id must match the configured battery."));
        }
        inverter = Some(inverter_param(device)?);
    }
    let Some(inverter) = inverter else {
        return Err(resolve_err("Configure an inverter to model PV and grid energy flows."));
    };
    let mut appliances: Vec<HomeApplianceParameters> = devices.home_appliances.iter().map(appliance_param).collect::<Result<_, _>>()?;
    let day_start = zeit::start_of_day(&observation);
    let obs_ts = zeit::ts(&observation);
    for (device, appliance) in devices.home_appliances.iter().zip(appliances.iter_mut()) {
        let samples: Vec<(i64, f64)> = st
            .measurements
            .key_to_lists(&device.cycles_key(), Some(&day_start), Some(&zeit::add_secs(&observation, 1)))
            .into_iter()
            .filter_map(|(us, v)| v.map(|v| (us, v)))
            .filter(|(us, _)| *us as f64 / 1e6 <= obs_ts)
            .collect();
        let Some(&(_, count)) = samples.iter().fold(None::<&(i64, f64)>, |best, s| match best {
            Some(b) if b.0 >= s.0 => Some(b),
            _ => Some(s),
        }) else {
            continue;
        };
        if !count.is_finite() || count.trunc() != count || count < 0.0 || count > appliance.num_cycles as f64 {
            return Err(resolve_err(format!("Invalid completed cycle count for {}.", device.device_id)));
        }
        appliance.completed_cycles = count as i64;
    }

    let origin = zeit::start_of_day(&start);
    let hours = match cfg.prediction_hours {
        Some(h) if h > 0 => h,
        _ => return Err(resolve_err("Configure a positive prediction horizon.")),
    };
    let end = start + chrono::Duration::hours(hours);
    let supplied = &req.forecasts;
    let energy_factor = interval as f64 / 3600.0;
    let forecast = |supplied: &Option<Vec<f64>>, key: &str, energy: bool| -> Result<Vec<f64>, ResolveError> {
        if let Some(v) = supplied {
            return Ok(v.clone());
        }
        let (provider, import) = match key {
            "pvforecast_ac_power" => (&cfg.pvforecast_provider, "PVForecastImport"),
            "loadforecast_power_w" => (&cfg.load_provider, "LoadImport"),
            "elecprice_marketprice_wh" => (&cfg.elecprice_provider, "ElecPriceImport"),
            _ => (&cfg.feedintariff_provider, "FeedInTariffImport"),
        };
        let series = match provider.as_deref() {
            None => None,
            Some(p) if p == import => st.provider(p).map(|s| s.raw_series(key)),
            Some(p) => {
                return Err(ResolveError::Unsupported(format!(
                    "prediction provider '{p}' fetches its data itself; the native optimizer supports only {import}"
                )));
            }
        };
        // Ein Provider ohne einen einzigen Datensatz liefert eine leere Reihe.
        let mut values = bounded_forecast_array(series.as_deref(), zeit::ts(&origin), zeit::ts(&end), interval).map_err(resolve_err)?;
        if energy {
            for v in &mut values {
                *v *= energy_factor;
            }
        }
        Ok(values)
    };
    let pv = forecast(&supplied.pv_forecast_wh, "pvforecast_ac_power", true)?;
    let load = forecast(&supplied.total_load, "loadforecast_power_w", true)?;
    let prices = forecast(&supplied.electricity_price_per_wh, "elecprice_marketprice_wh", false)?;
    let tariffs = forecast(&supplied.feed_in_tariff_per_wh, "feed_in_tariff_wh", false)?;
    let length = pv.len().min(load.len()).min(prices.len()).min(tariffs.len());
    if length == 0 {
        return Err(resolve_err("Forecast series must be nonempty."));
    }
    let cut = |v: Vec<f64>| -> Vec<f64> { v.into_iter().take(length).collect() };
    let (pv, load, prices, tariffs) = (cut(pv), cut(load), cut(prices), cut(tariffs));
    let first = ((zeit::ts(&start) - zeit::ts(&origin)) / interval as f64) as i64;
    let horizon = settings.horizon();
    let last = first + horizon;
    if horizon <= 0 || (pv.len() as i64) < last {
        return Err(resolve_err("Forecast does not cover the positive GENETIC control horizon."));
    }
    let (first_u, last_u) = (first.max(0) as usize, last.max(0) as usize);
    // rc3-Wortlaut (die Angabe des ersten ungültigen Intervalls ist main).
    for (name, values) in [("PV", &pv), ("load", &load), ("prices", &prices), ("feed-in tariff", &tariffs)] {
        if !(first_u..last_u).all(|i| values.get(i).is_some_and(|x| x.is_finite())) {
            return Err(resolve_err(format!("Missing or invalid {name} within the control horizon.")));
        }
    }
    if pv[first_u..last_u].iter().chain(&load[first_u..last_u]).any(|v| *v < 0.0) {
        return Err(resolve_err("PV and load energy must be nonnegative."));
    }

    // Warmstart: Rumpf, sonst die letzte Lösung dieses Dienstes.
    let mut warm_start = req.start_solution.clone();
    let mut warm_start_time = aware(&req.start_solution_datetime);
    if warm_start.is_none() {
        if let Some(prev) = &opts.last_solution {
            warm_start = prev.start_solution.clone();
            warm_start_time = match &prev.start_solution_datetime {
                None => None,
                Some(s) => Some(InputDateTime::Aware(zeit::to_fixed(
                    &zeit::parse_str(s, tz).map_err(|e| resolve_err(format!("last solution: {e}")))?,
                ))),
            };
        }
    }
    if let Some(s) = &warm_start {
        if s.len() < 2 {
            return Err(validation("GeneticOptimizationParameters", "start_solution", "Value error, Requires at least two values.".into()));
        }
    }
    let temperature_forecast = supplied.temperature_forecast.as_ref().map(|t| {
        let mut out: Vec<Option<f64>> = t.iter().take(length).copied().collect();
        out.resize(length, None);
        out
    });

    let params = GeneticOptimizationParameters {
        ems: EnergyManagementParameters {
            pv_forecast_wh: pv,
            electricity_price_per_wh: prices,
            feed_in_tariff_per_wh: FeedInTariff::Series(tariffs),
            price_per_wh_battery: settings.terminal_value_euro_per_kwh / 1000.0,
            total_load: load,
        },
        pv_battery: battery,
        inverter: Some(inverter),
        ev,
        dishwasher: None,
        temperature_forecast,
        start_solution: warm_start,
        forecast_interval_seconds: Some(interval),
        home_appliances: Some(appliances),
        start_solution_datetime: warm_start_time,
    };

    let last_solution = opts.last_solution.as_ref().and_then(|l| {
        let genome = l.start_solution.clone()?;
        let dt = zeit::parse_str(l.start_solution_datetime.as_deref()?, tz).ok()?;
        Some((genome, dt))
    });
    let run = RunConfig {
        genetic: settings,
        prediction_hours: hours,
        direct_marketing_enabled: cfg.direct_marketing_enabled,
        timezone: tz,
        start_datetime: start,
        observation_datetime: observation,
        fallback_battery_charge_rates: batteries.first().map(|b| b.charge_rates.clone()),
        fallback_battery_grid_export_rates: batteries.first().map(|b| b.grid_export_rates.clone()),
        fallback_ev_charge_rates: evs.first().map(|b| b.charge_rates.clone()),
        last_solution,
        dot_kernel: crate::numpy::DotKernel::detect(),
        threads: 1,
    };
    Ok((params, run))
}
