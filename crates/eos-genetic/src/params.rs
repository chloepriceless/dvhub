//! Eingangsmodell des Optimierers: `GeneticOptimizationParameters` und die Geräteparameter.
//!
//! Spiegel von `optimization/genetic/geneticparams.py`, `devices/genetic/battery.py`
//! (`SolarPanelBatteryParameters`, `ElectricVehicleParameters`), `devices/genetic/inverter.py`
//! (`InverterParameters`) und `devices/genetic/homeappliance.py` (`HomeApplianceParameters`).
//! Feldnamen und Standardwerte wie in Python (`model_dump(mode="json")`), alte deutsche
//! Feldnamen als Alias. Unbekannte Felder werden in `extra` gesammelt; `validate()` lehnt sie ab
//! wie Pythons `extra="forbid"` (z. B. `full_charge_*` am Hausakku: rc3 kennt #1486 nicht).
//! Stand Referenz P4: EOS v0.4.0rc3 + unsere Änderungen (E `soc_value_steps` am E-Auto).

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Ein Zeitpunkt aus der Eingabe: mit Offset (absolut) oder ohne (Ortszeit der Lauf-Zeitzone,
/// wie EOS' `to_datetime()` ohne Zeitzone).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputDateTime {
    Aware(DateTime<FixedOffset>),
    Naive(NaiveDateTime),
}

impl InputDateTime {
    /// Absoluter Zeitpunkt in der Lauf-Zeitzone.
    pub fn resolve(&self, tz: Tz) -> DateTime<Tz> {
        match self {
            InputDateTime::Aware(dt) => dt.with_timezone(&tz),
            // pendulum: bei doppelter Ortszeit die spätere, bei einer Lücke der Versatz davor
            // (gleiche Regel wie in der Auftragsauflösung).
            InputDateTime::Naive(n) => crate::request::zeit::local(tz, *n),
        }
    }

    /// Unix-Zeit in Sekunden (f64, wie `DateTime.timestamp()`).
    pub fn timestamp_f64(&self, tz: Tz) -> f64 {
        let dt = self.resolve(tz);
        dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let t = text.trim();
        if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
            return Ok(InputDateTime::Aware(dt));
        }
        // ISO mit Offset, aber ohne Sekunden o. Ä.
        for fmt in ["%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M:%S%:z", "%Y-%m-%dT%H:%M:%S%.f%:z"] {
            if let Ok(dt) = DateTime::parse_from_str(t, fmt) {
                return Ok(InputDateTime::Aware(dt));
            }
        }
        if let Some(stripped) = t.strip_suffix('Z') {
            for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
                if let Ok(n) = NaiveDateTime::parse_from_str(stripped, fmt) {
                    return Ok(InputDateTime::Aware(chrono::Utc.from_utc_datetime(&n).fixed_offset()));
                }
            }
        }
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
            if let Ok(n) = NaiveDateTime::parse_from_str(t, fmt) {
                return Ok(InputDateTime::Naive(n));
            }
        }
        Err(format!("invalid datetime: {t}"))
    }
}

impl<'de> Deserialize<'de> for InputDateTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        InputDateTime::parse(&s).map_err(serde::de::Error::custom)
    }
}

impl Serialize for InputDateTime {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            InputDateTime::Aware(dt) => s.serialize_str(&dt.to_rfc3339()),
            InputDateTime::Naive(n) => s.serialize_str(&n.format("%Y-%m-%dT%H:%M:%S").to_string()),
        }
    }
}

/// Pydantic `int` im Lax-Modus: ganze Zahl oder Gleitkommazahl ohne Nachkommaanteil.
pub fn de_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let v = Value::deserialize(d)?;
    value_to_int(&v).map_err(serde::de::Error::custom)
}

pub fn de_opt_int<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => value_to_int(&v).map(Some).map_err(serde::de::Error::custom),
    }
}

fn value_to_int(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.is_finite() { Ok(f as i64) } else { Err(format!("expected an integer, got {f}")) }
            } else {
                Err("expected an integer".into())
            }
        }
        Value::String(s) => s.trim().parse::<i64>().map_err(|e| e.to_string()),
        Value::Bool(b) => Ok(i64::from(*b)),
        _ => Err("expected an integer".into()),
    }
}

fn default_charging_efficiency() -> f64 {
    0.88
}
fn default_bat_discharging_efficiency() -> f64 {
    0.88
}
fn default_ev_discharging_efficiency() -> f64 {
    1.0
}
fn default_max_charge_power_w() -> Option<f64> {
    Some(5000.0)
}
fn default_max_soc() -> i64 {
    100
}
fn default_one() -> f64 {
    1.0
}
fn default_reference_load_fraction() -> f64 {
    0.06
}
fn default_num_cycles() -> i64 {
    1
}

/// `SolarPanelBatteryParameters` (Hausakku).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SolarPanelBatteryParameters {
    pub device_id: String,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub hours: Option<i64>,
    #[serde(deserialize_with = "de_int")]
    pub capacity_wh: i64,
    #[serde(default = "default_charging_efficiency")]
    pub charging_efficiency: f64,
    #[serde(default = "default_bat_discharging_efficiency")]
    pub discharging_efficiency: f64,
    #[serde(default = "default_max_charge_power_w")]
    pub max_charge_power_w: Option<f64>,
    #[serde(default, deserialize_with = "de_int")]
    pub initial_soc_percentage: i64,
    #[serde(default, deserialize_with = "de_int")]
    pub min_soc_percentage: i64,
    #[serde(default = "default_max_soc", deserialize_with = "de_int")]
    pub max_soc_percentage: i64,
    #[serde(default)]
    pub charge_rates: Option<Vec<f64>>,
    #[serde(default)]
    pub grid_export_rates: Option<Vec<f64>>,
    #[serde(default)]
    pub levelized_cost_of_storage_kwh: f64,
    // rc3 kennt keine periodische Vollladung (#1486 ist main): `full_charge_*` landen in `extra`
    // und werden wie von Pythons `extra="forbid"` abgelehnt.
    #[serde(flatten, skip_serializing)]
    pub extra: Map<String, Value>,
}

/// `ElectricVehicleParameters` (E-Auto).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ElectricVehicleParameters {
    pub device_id: String,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub hours: Option<i64>,
    #[serde(deserialize_with = "de_int")]
    pub capacity_wh: i64,
    #[serde(default = "default_charging_efficiency")]
    pub charging_efficiency: f64,
    #[serde(default = "default_ev_discharging_efficiency")]
    pub discharging_efficiency: f64,
    #[serde(default = "default_max_charge_power_w")]
    pub max_charge_power_w: Option<f64>,
    #[serde(default, deserialize_with = "de_int")]
    pub initial_soc_percentage: i64,
    #[serde(default, deserialize_with = "de_int")]
    pub min_soc_percentage: i64,
    #[serde(default = "default_max_soc", deserialize_with = "de_int")]
    pub max_soc_percentage: i64,
    #[serde(default)]
    pub charge_rates: Option<Vec<f64>>,
    #[serde(default)]
    pub grid_export_rates: Option<Vec<f64>>,
    #[serde(default)]
    pub min_soc_deadline_datetime: Option<InputDateTime>,
    #[serde(default)]
    pub min_soc_max_duration_h: Option<f64>,
    #[serde(default)]
    pub charge_start_datetime: Option<InputDateTime>,
    /// E (#1532): Wert der Energie über dem Ziel-SoC als `(soc_percentage, Betrag je kWh)`.
    /// Eine leere Liste ist wie in Python `None` (`validate_soc_value_steps`).
    #[serde(default, deserialize_with = "de_soc_value_steps")]
    pub soc_value_steps: Option<Vec<(f64, f64)>>,
    #[serde(flatten, skip_serializing)]
    pub extra: Map<String, Value>,
}

/// `soc_value_steps`: `null` und `[]` → `None` (Pythons `validate_soc_value_steps` gibt für eine
/// leere Liste `None` zurück).
fn de_soc_value_steps<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<(f64, f64)>>, D::Error> {
    let v = Option::<Vec<(f64, f64)>>::deserialize(d)?;
    Ok(v.filter(|s| !s.is_empty()))
}

/// `devicesabc.validate_soc_value_steps`: SoC endlich in ]0, 100] und streng steigend, Beträge
/// endlich, ≥ 0 und nicht steigend. Meldungen wie Python (Zahlen als `repr(float)`).
pub fn validate_soc_value_steps(steps: &[(f64, f64)]) -> Result<(), String> {
    use crate::request::config::py_float_repr as r;
    let mut previous: Option<(f64, f64)> = None;
    for &(soc, amount) in steps {
        if !soc.is_finite() || !(0.0 < soc && soc <= 100.0) {
            return Err(format!("SoC value step state of charge {} is outside of ]0, 100].", r(soc)));
        }
        if !amount.is_finite() || amount < 0.0 {
            return Err(format!("SoC value step amount {} is negative or not finite.", r(amount)));
        }
        if let Some((previous_soc, previous_amount)) = previous {
            if soc <= previous_soc {
                return Err(format!(
                    "SoC value step states of charge must be strictly increasing (sorted, no duplicates); got {} after {}.",
                    r(soc),
                    r(previous_soc)
                ));
            }
            if amount > previous_amount {
                return Err(format!(
                    "SoC value step amounts must not rise with the state of charge; got {} after {}.",
                    r(amount),
                    r(previous_amount)
                ));
            }
        }
        previous = Some((soc, amount));
    }
    Ok(())
}

/// `devicesabc.soc_value_credit_is_finite`: die Gutschrift eines vollen E-Autos bleibt endlich
/// (der erste Schritt begrenzt den Betrag je kWh). Ohne Stufen wahr.
pub fn soc_value_credit_is_finite(steps: Option<&[(f64, f64)]>, capacity_wh: f64) -> bool {
    match steps {
        Some(s) if !s.is_empty() => (capacity_wh / 1000.0 * s[0].1).is_finite(),
        _ => true,
    }
}

/// `devicesabc.positive_zero` nach dem Lesen: eine (negative) Null wird `0.0`.
fn de_positive_zero<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    let v = Option::<f64>::deserialize(d)?;
    Ok(v.map(|x| if x == 0.0 { 0.0 } else { x }))
}

/// `InverterParameters`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InverterParameters {
    pub device_id: String,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub hours: Option<i64>,
    pub max_power_wh: f64,
    #[serde(default)]
    pub battery_id: Option<String>,
    #[serde(default = "default_one")]
    pub ac_to_dc_efficiency: f64,
    #[serde(default = "default_one")]
    pub dc_to_ac_efficiency: f64,
    /// Punkte (Lastanteil, Wirkungsgrad), streng steigend im Lastanteil.
    #[serde(default)]
    pub dc_to_ac_efficiency_curve: Option<Vec<(f64, f64)>>,
    #[serde(default = "default_reference_load_fraction")]
    pub dc_to_ac_efficiency_reference_load_fraction: f64,
    #[serde(default)]
    pub max_ac_charge_power_w: Option<f64>,
    #[serde(default)]
    pub ac_charge_limits_total_charge: bool,
    /// Netzbezugsgrenze [W]. Wie Python (`reject_bool_power_w`, `positive_zero`): `true`/`false`
    /// werden abgelehnt (serde liest keinen Wahrheitswert als Zahl), −0 wird +0.
    #[serde(default, deserialize_with = "de_positive_zero")]
    pub max_grid_import_power_w: Option<f64>,
    #[serde(flatten, skip_serializing)]
    pub extra: Map<String, Value>,
}

/// `HomeApplianceParameters` (planbare Haushaltsgeräte).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HomeApplianceParameters {
    pub device_id: String,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub hours: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub consumption_wh: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub duration_h: Option<i64>,
    #[serde(default = "default_num_cycles", deserialize_with = "de_int")]
    pub num_cycles: i64,
    #[serde(default, deserialize_with = "de_int")]
    pub completed_cycles: i64,
    #[serde(default, deserialize_with = "de_int")]
    pub min_cycle_gap_h: i64,
    /// Zeitfenster je Zyklus (`CycleTimeWindowSequence`). Nur `None` wird unterstützt.
    #[serde(default)]
    pub time_windows: Option<Value>,
    /// Gemeinsame Zeitfenster (`TimeWindowSequence`). Nur `None` wird unterstützt.
    #[serde(default)]
    pub shared_time_windows: Option<Value>,
    #[serde(default)]
    pub load_profile_power_w: Option<Vec<f64>>,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub load_profile_interval_seconds: Option<i64>,
    #[serde(default = "default_schedule_mode")]
    pub schedule_mode: String,
    #[serde(default)]
    pub earliest_start_datetime: Option<InputDateTime>,
    #[serde(default)]
    pub deadline_datetime: Option<InputDateTime>,
    #[serde(default = "default_deadline_policy")]
    pub deadline_policy: String,
    #[serde(flatten, skip_serializing)]
    pub extra: Map<String, Value>,
}

fn default_schedule_mode() -> String {
    "ONCE".into()
}
fn default_deadline_policy() -> String {
    "BEST_EFFORT".into()
}

/// `feed_in_tariff_per_wh`: Reihe oder fester Wert.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum FeedInTariff {
    /// `null` wird NaN wie in den übrigen Reihen (Python: NaN im Tarif kürzt den Tail).
    Series(#[serde(deserialize_with = "de_float_list")] Vec<f64>),
    Scalar(f64),
}

/// `GeneticEnergyManagementParameters`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnergyManagementParameters {
    #[serde(alias = "pv_prognose_wh", deserialize_with = "de_float_list")]
    pub pv_forecast_wh: Vec<f64>,
    #[serde(alias = "strompreis_euro_pro_wh", deserialize_with = "de_float_list")]
    pub electricity_price_per_wh: Vec<f64>,
    #[serde(alias = "einspeiseverguetung_euro_pro_wh")]
    pub feed_in_tariff_per_wh: FeedInTariff,
    #[serde(alias = "preis_euro_pro_wh_akku")]
    pub price_per_wh_battery: f64,
    #[serde(alias = "gesamtlast", deserialize_with = "de_float_list")]
    pub total_load: Vec<f64>,
}

/// Liste von Zahlen; `null` wird NaN (wie `np.asarray([... None ...], float)`).
pub fn de_float_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<f64>, D::Error> {
    let v = Vec::<Option<f64>>::deserialize(d)?;
    Ok(v.into_iter().map(|x| x.unwrap_or(f64::NAN)).collect())
}

/// `GeneticOptimizationParameters`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeneticOptimizationParameters {
    pub ems: EnergyManagementParameters,
    #[serde(default, alias = "pv_akku")]
    pub pv_battery: Option<SolarPanelBatteryParameters>,
    #[serde(default)]
    pub inverter: Option<InverterParameters>,
    #[serde(default, alias = "eauto")]
    pub ev: Option<ElectricVehicleParameters>,
    #[serde(default)]
    pub dishwasher: Option<HomeApplianceParameters>,
    #[serde(default)]
    pub temperature_forecast: Option<Vec<Option<f64>>>,
    #[serde(default)]
    pub start_solution: Option<Vec<f64>>,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub forecast_interval_seconds: Option<i64>,
    #[serde(default)]
    pub home_appliances: Option<Vec<HomeApplianceParameters>>,
    #[serde(default)]
    pub start_solution_datetime: Option<InputDateTime>,
}

impl GeneticOptimizationParameters {
    /// `resolved_home_appliances()`.
    pub fn resolved_home_appliances(&self) -> Vec<HomeApplianceParameters> {
        if let Some(list) = &self.home_appliances {
            return list.clone();
        }
        self.dishwasher.iter().cloned().collect()
    }

    /// Die Pydantic-Prüfungen, soweit sie für den Lauf zählen.
    pub fn validate(&self) -> Result<(), String> {
        if self.pv_battery.is_some() && self.inverter.is_none() {
            // Python lässt einen solchen Akku aus der Simulation (`GeneticSimulation.prepare`),
            // baut aber seine Endwertkurve – nicht nachgebildet, deshalb klare Ablehnung (Weg B e55c054).
            return Err("a battery without an inverter is not supported natively".into());
        }
        let e = &self.ems;
        if e.pv_forecast_wh.is_empty() || e.electricity_price_per_wh.is_empty() || e.total_load.is_empty() {
            return Err("Forecast arrays must not be empty.".into());
        }
        if let FeedInTariff::Series(s) = &e.feed_in_tariff_per_wh {
            if s.is_empty() {
                return Err("Forecast arrays must not be empty.".into());
            }
        }
        if let Some(fi) = self.forecast_interval_seconds {
            if fi != 900 && fi != 3600 {
                return Err("forecast_interval_seconds must be 900 or 3600".into());
            }
        }
        if let Some(t) = &self.temperature_forecast {
            if t.len() != e.pv_forecast_wh.len() {
                return Err("Input lists have different lengths".into());
            }
        }
        if let Some(s) = &self.start_solution {
            if s.len() < 2 {
                return Err("Requires at least two values.".into());
            }
        }
        if self.dishwasher.is_some() && self.home_appliances.is_some() {
            return Err("Provide either 'home_appliances' or the deprecated 'dishwasher', not both.".into());
        }
        let ids: Vec<&str> = self.home_appliances.iter().flatten().map(|a| a.device_id.as_str()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() != ids.len() {
            return Err("home_appliances device_id values must be unique.".into());
        }
        if let Some(b) = &self.pv_battery {
            if b.capacity_wh <= 0 {
                return Err("capacity_wh must be > 0".into());
            }
        }
        if let Some(ev) = &self.ev {
            // `ElectricVehicleParameters`: Feldprüfung, dann die endliche Gutschrift (Modellprüfung).
            if let Some(steps) = &ev.soc_value_steps {
                validate_soc_value_steps(steps)?;
            }
            if !soc_value_credit_is_finite(ev.soc_value_steps.as_deref(), ev.capacity_wh as f64) {
                return Err("soc_value_steps amounts are too large for the vehicle capacity.".into());
            }
        }
        if let Some(inv) = &self.inverter {
            if let Some(curve) = &inv.dc_to_ac_efficiency_curve {
                validate_efficiency_curve(curve)?;
            }
        }
        for (name, extra) in [
            ("pv_battery", self.pv_battery.as_ref().map(|b| &b.extra)),
            ("ev", self.ev.as_ref().map(|b| &b.extra)),
            ("inverter", self.inverter.as_ref().map(|b| &b.extra)),
        ] {
            if let Some(x) = extra {
                if let Some(k) = x.keys().next() {
                    return Err(format!("{name}: unsupported field '{k}'"));
                }
            }
        }
        for a in self.resolved_home_appliances() {
            if let Some(k) = a.extra.keys().next() {
                return Err(format!("home appliance {}: unsupported field '{k}'", a.device_id));
            }
            if a.completed_cycles > a.num_cycles {
                return Err("completed_cycles must not exceed num_cycles.".into());
            }
        }
        Ok(())
    }
}

/// `devicesabc.validate_efficiency_curve` (Prüfung, keine Umformung).
pub fn validate_efficiency_curve(curve: &[(f64, f64)]) -> Result<(), String> {
    if curve.len() < 2 {
        return Err("An efficiency curve needs at least two points.".into());
    }
    let mut last = f64::NEG_INFINITY;
    for &(x, e) in curve {
        if !(x.is_finite() && e.is_finite()) || !(0.0..=1.0).contains(&x) || !(e > 0.0 && e <= 1.0) {
            return Err("dc_to_ac_efficiency_curve: load fractions in [0, 1], efficiencies in (0, 1]".into());
        }
        if x <= last {
            return Err("dc_to_ac_efficiency_curve: load fractions must be strictly increasing".into());
        }
        last = x;
    }
    Ok(())
}

impl GeneticOptimizationParameters {
    /// Aus JSON lesen, auch aus Pythons `model_dump()`, das die veralteten Felder
    /// (`pv_akku`, `eauto`, `pv_prognose_wh` …) als berechnete Felder zusätzlich enthält.
    pub fn from_json_value(mut v: Value) -> Result<Self, String> {
        fn drop_alias(m: &mut Map<String, Value>, canonical: &str, alias: &str) {
            if m.contains_key(canonical) {
                m.remove(alias);
            }
        }
        if let Value::Object(m) = &mut v {
            drop_alias(m, "pv_battery", "pv_akku");
            drop_alias(m, "ev", "eauto");
            if let Some(Value::Object(e)) = m.get_mut("ems") {
                drop_alias(e, "pv_forecast_wh", "pv_prognose_wh");
                drop_alias(e, "electricity_price_per_wh", "strompreis_euro_pro_wh");
                drop_alias(e, "feed_in_tariff_per_wh", "einspeiseverguetung_euro_pro_wh");
                drop_alias(e, "price_per_wh_battery", "preis_euro_pro_wh_akku");
                drop_alias(e, "total_load", "gesamtlast");
            }
        }
        serde_json::from_value(v).map_err(|e| e.to_string())
    }
}
