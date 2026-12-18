//! Wärmepumpen-Leistungskennfelder (Port von `akkudoktoreos/devices/heatpump.py`, OHMRAKEL-Release fab6332f).
//!
//! Reine Rechnung ohne Gerätezugriff: COP-, Maximal- und Mindestleistungskennfeld, gepaarte Betriebspunkte,
//! Wärmekurve (Wasser), Taupunkt/Frostheuristik und die Umkehr von elektrischer zu thermischer Leistung. Die
//! Gleitkomma-Rechenfolge folgt Python; Fehler tragen denselben Text (sie landen als Warnung `thermal_not_planned`).
//! Nicht portiert: der Katalog der Voreinstellungen (`preset`) – eine Konfiguration damit ist [`CfgError::Unsupported`].

use serde_json::{Map, Value};

/// Fehler beim Einlesen einer Wärmepumpen-Konfiguration.
#[derive(Debug, Clone, PartialEq)]
pub enum CfgError {
    /// Python scheitert schon bei der Konfigurationsprüfung (pydantic) – der ganze Lauf ist ungültig.
    Invalid(String),
    /// Außerhalb des portierten Umfangs.
    Unsupported(String),
}

fn invalid<T>(msg: impl Into<String>) -> Result<T, CfgError> {
    Err(CfgError::Invalid(msg.into()))
}

/// Wetterwerte eines Zeitpunkts (`WeatherDataRecord`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Weather {
    pub temp_air: Option<f64>,
    pub relative_humidity: Option<f64>,
    pub dew_point: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct CopPoint {
    pub outdoor: f64,
    pub delivery: f64,
    pub cop: f64,
}

#[derive(Debug, Clone)]
pub struct CapacityPoint {
    pub outdoor: f64,
    pub delivery: f64,
    pub thermal_power_w: f64,
}

#[derive(Debug, Clone)]
pub struct OperatingPoint {
    pub outdoor: f64,
    pub delivery: f64,
    pub thermal_power_w: f64,
    pub electric_power_w: f64,
    pub point_id: String,
    pub source: String,
    pub quality_flags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub profile_id: String,
    pub heat_pump_type: String,
    pub cop_points: Vec<CopPoint>,
    pub thermal_max_points: Vec<CapacityPoint>,
    pub thermal_min_points: Vec<CapacityPoint>,
    pub cop_includes_defrost: Option<bool>,
    pub quality: String,
    pub electric_power_basis: String,
    pub source: String,
    pub operating_points: Vec<OperatingPoint>,
    pub linear_common_heat: bool,
    pub min_operating_outdoor_c: Option<f64>,
    pub max_operating_outdoor_c: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Electrical {
    pub standby_power_w: Option<f64>,
    pub running_auxiliary_power_w: Option<f64>,
    pub startup_energy_wh: Option<f64>,
    pub startup_warmup_seconds: Option<f64>,
    pub extras_are_outside_cop: bool,
}

impl Electrical {
    /// `startup_modelled`.
    pub fn startup_modelled(&self) -> bool {
        self.startup_energy_wh.unwrap_or(0.0) > 0.0 || self.startup_warmup_seconds.unwrap_or(0.0) > 0.0
    }
}

/// `HeatPumpDefrostSettings` (heatpump.py:189-261 von 0974b4cc).
#[derive(Debug, Clone)]
pub struct Defrost {
    /// `mode == "html_heuristic"`.
    pub html_heuristic: bool,
    /// `mode == "frost_physics"`.
    pub frost_physics: bool,
    pub allow_unknown_cop_basis: bool,
    /// `frost_rate_per_run_hour`: lambda0, Abtauungen je Laufstunde in der Frostzone bei gesättigter Luft (Standard 0.58).
    pub frost_rate_per_run_hour: f64,
    /// `frost_zone_full_below_c` [°C]: darunter ist die Frostzone vollständig (Standard 1.0).
    pub frost_zone_full_below_c: f64,
    /// `frost_zone_end_c` [°C]: ab hier bildet sich kein Frost mehr (Standard 5.0).
    pub frost_zone_end_c: f64,
    /// `frost_humidity_gate_start_percent` [%]: darunter kein Frost (Standard 80.0).
    pub frost_humidity_gate_start_percent: f64,
    /// `frost_humidity_gate_full_percent` [%]: ab hier gilt die volle Rate (Standard 100.0).
    pub frost_humidity_gate_full_percent: f64,
    /// `frost_energy_per_defrost_kwh` [kWh] je Abtauung; `None` → 0.08 kWh je kW der größten Wärme.
    pub frost_energy_per_defrost_kwh: Option<f64>,
}

impl Default for Defrost {
    fn default() -> Self {
        Defrost {
            html_heuristic: false,
            frost_physics: false,
            allow_unknown_cop_basis: false,
            frost_rate_per_run_hour: 0.58,
            frost_zone_full_below_c: 1.0,
            frost_zone_end_c: 5.0,
            frost_humidity_gate_start_percent: 80.0,
            frost_humidity_gate_full_percent: 100.0,
            frost_energy_per_defrost_kwh: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HeatingCurve {
    pub design_outdoor_c: f64,
    pub heating_limit_outdoor_c: f64,
    pub min_flow_c: f64,
    pub max_flow_c: f64,
    pub reference_room_c: f64,
    pub room_target_correction_gain: f64,
}

/// Bewertete Leistung (`HeatPumpPerformance`, nur die genutzten Felder).
#[derive(Debug, Clone)]
pub struct Performance {
    pub cop: f64,
    pub min_thermal_power_w: Option<f64>,
    pub max_thermal_power_w: f64,
    pub supported: bool,
    pub quality_flags: Vec<String>,
    /// COP-Abzinsung der Abtau-Zusatz Elektrizität (`defrost_multiplier`); 1.0 ohne Korrektur.
    pub defrost_multiplier: f64,
    /// Erwartete Abtauungen je Laufstunde (`defrost_rate_per_hour`); `None` ohne `frost_physics`-Korrektur.
    pub defrost_rate_per_hour: Option<f64>,
}

// ── Einlesen ────────────────────────────────────────────────────────────────────────────────────

fn only(o: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), CfgError> {
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return invalid(format!("{what}: Extra inputs are not permitted ({k})"));
    }
    Ok(())
}

fn finite(v: Option<&Value>, what: &str) -> Result<f64, CfgError> {
    match v {
        Some(Value::Number(n)) => match n.as_f64() {
            Some(x) if x.is_finite() => Ok(x),
            _ => invalid(format!("{what}: Input should be a finite number")),
        },
        _ => invalid(format!("{what}: Input should be a valid number")),
    }
}

fn opt_finite(v: Option<&Value>, what: &str) -> Result<Option<f64>, CfgError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        some => finite(some, what).map(Some),
    }
}

fn text(v: Option<&Value>, what: &str) -> Result<String, CfgError> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => invalid(format!("{what}: Input should be a non-empty string")),
    }
}

fn list<'a>(v: Option<&'a Value>, what: &str, max: usize) -> Result<&'a [Value], CfgError> {
    match v {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) if a.len() <= max => Ok(a),
        Some(Value::Array(_)) => invalid(format!("{what}: too long")),
        _ => invalid(format!("{what}: Input should be a valid list")),
    }
}

fn object<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, CfgError> {
    v.as_object().ok_or_else(|| CfgError::Invalid(format!("{what}: Input should be an object")))
}

/// `operating_points` des Profils: Form, Leistungen > 0, Kennung und Quelle nicht leer, Qualitätsmarken.
fn operating_points_from(o: &Map<String, Value>) -> Result<Vec<OperatingPoint>, CfgError> {
    let mut operating_points = Vec::new();
    for p in list(o.get("operating_points"), "operating_points", 2048)? {
        let m = object(p, "operating_points")?;
        only(
            m,
            &[
                "outdoor_temperature_c",
                "delivery_temperature_c",
                "thermal_power_w",
                "electric_power_w",
                "point_id",
                "source",
                "quality_flags",
            ],
            "operating_points",
        )?;
        let (thermal, electric) =
            (finite(m.get("thermal_power_w"), "thermal_power_w")?, finite(m.get("electric_power_w"), "electric_power_w")?);
        if thermal <= 0.0 || electric <= 0.0 {
            return invalid("operating point power: Input should be greater than 0");
        }
        let point_id = text(m.get("point_id"), "point_id")?;
        let psource = text(m.get("source"), "source")?;
        if point_id.trim().is_empty() || psource.trim().is_empty() {
            return invalid("Operating-point ID and source must not be blank");
        }
        let quality_flags = match m.get("quality_flags") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => return invalid("quality_flags: Input should be a valid tuple"),
        };
        operating_points.push(OperatingPoint {
            outdoor: finite(m.get("outdoor_temperature_c"), "outdoor_temperature_c")?,
            delivery: finite(m.get("delivery_temperature_c"), "delivery_temperature_c")?,
            thermal_power_w: thermal,
            electric_power_w: electric,
            point_id,
            source: psource,
            quality_flags,
        });
    }
    Ok(operating_points)
}

impl Profile {
    /// `HeatPumpProfile.model_validate`: Formen, Bereiche und `validate_maps`.
    pub fn from_json(v: &Value) -> Result<Profile, CfgError> {
        let o = object(v, "custom_profile")?;
        only(
            o,
            &[
                "profile_id",
                "heat_pump_type",
                "cop_points",
                "thermal_max_points",
                "thermal_min_points",
                "cop_includes_defrost",
                "provenance",
                "operating_points",
                "operating_point_interpolation",
                "minimum_operating_outdoor_temperature_c",
                "maximum_operating_outdoor_temperature_c",
            ],
            "custom_profile",
        )?;
        let profile_id = text(o.get("profile_id"), "profile_id")?;
        let heat_pump_type = match o.get("heat_pump_type").and_then(Value::as_str) {
            Some(t @ ("air_to_water" | "air_to_air" | "brine_to_water" | "water_to_water" | "brine_to_air" | "water_to_air")) => {
                t.to_string()
            }
            _ => return invalid("heat_pump_type: Input should be a valid heat pump type"),
        };
        let mut cop_points = Vec::new();
        for p in list(o.get("cop_points"), "cop_points", 2048)? {
            let m = object(p, "cop_points")?;
            only(m, &["outdoor_temperature_c", "delivery_temperature_c", "cop"], "cop_points")?;
            let cop = finite(m.get("cop"), "cop")?;
            if cop <= 0.0 {
                return invalid("cop: Input should be greater than 0");
            }
            cop_points.push(CopPoint {
                outdoor: finite(m.get("outdoor_temperature_c"), "outdoor_temperature_c")?,
                delivery: finite(m.get("delivery_temperature_c"), "delivery_temperature_c")?,
                cop,
            });
        }
        let capacity = |key: &str, min_length: usize| -> Result<Vec<CapacityPoint>, CfgError> {
            let items = list(o.get(key), key, 2048)?;
            if items.len() < min_length {
                return invalid(format!("{key}: List should have at least {min_length} item"));
            }
            let mut out = Vec::new();
            for p in items {
                let m = object(p, key)?;
                only(m, &["outdoor_temperature_c", "delivery_temperature_c", "thermal_power_w"], key)?;
                let w = finite(m.get("thermal_power_w"), "thermal_power_w")?;
                if w < 0.0 {
                    return invalid("thermal_power_w: Input should be greater than or equal to 0");
                }
                out.push(CapacityPoint {
                    outdoor: finite(m.get("outdoor_temperature_c"), "outdoor_temperature_c")?,
                    delivery: finite(m.get("delivery_temperature_c"), "delivery_temperature_c")?,
                    thermal_power_w: w,
                });
            }
            Ok(out)
        };
        let thermal_max_points = capacity("thermal_max_points", 1)?;
        let thermal_min_points = capacity("thermal_min_points", 0)?;
        let cop_includes_defrost = match o.get("cop_includes_defrost") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            _ => return invalid("cop_includes_defrost: Input should be a valid boolean"),
        };
        let prov = object(o.get("provenance").unwrap_or(&Value::Null), "provenance")?;
        only(prov, &["source", "quality", "source_sha256", "electric_power_basis", "assumptions"], "provenance")?;
        let source = text(prov.get("source"), "provenance.source")?;
        let quality = match prov.get("quality").and_then(Value::as_str) {
            Some(q @ ("unverified_html" | "user_supplied" | "manufacturer_documented" | "measured")) => q.to_string(),
            _ => return invalid("provenance.quality: Input should be a valid quality"),
        };
        let electric_power_basis = match prov.get("electric_power_basis") {
            None | Some(Value::Null) => "unspecified".to_string(),
            Some(Value::String(b)) if ["total_system", "compressor_only", "unspecified"].contains(&b.as_str()) => b.clone(),
            _ => return invalid("provenance.electric_power_basis: Input should be a valid basis"),
        };
        let operating_points = operating_points_from(o)?;
        let linear_common_heat = match o.get("operating_point_interpolation") {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) if s == "exact" => false,
            Some(Value::String(s)) if s == "linear_common_heat" => true,
            _ => return invalid("operating_point_interpolation: Input should be 'exact' or 'linear_common_heat'"),
        };
        let profile = Profile {
            profile_id,
            heat_pump_type,
            cop_points,
            thermal_max_points,
            thermal_min_points,
            cop_includes_defrost,
            quality,
            electric_power_basis,
            source,
            operating_points,
            linear_common_heat,
            min_operating_outdoor_c: opt_finite(
                o.get("minimum_operating_outdoor_temperature_c"),
                "minimum_operating_outdoor_temperature_c",
            )?,
            max_operating_outdoor_c: opt_finite(
                o.get("maximum_operating_outdoor_temperature_c"),
                "maximum_operating_outdoor_temperature_c",
            )?,
        };
        profile.validate_maps()?;
        Ok(profile)
    }

    /// `HeatPumpProfile.validate_maps`.
    fn validate_maps(&self) -> Result<(), CfgError> {
        if self.profile_id.trim().is_empty() || self.source.trim().is_empty() {
            return invalid("Profile identifiers and sources must not be blank");
        }
        if self.cop_points.is_empty() && self.operating_points.is_empty() {
            return invalid("Heat pump profile requires cop_points or operating_points");
        }
        let dup = |coords: Vec<(f64, f64)>| -> bool { (0..coords.len()).any(|i| (0..i).any(|j| coords[i] == coords[j])) };
        if dup(self.cop_points.iter().map(|p| (p.delivery, p.outdoor)).collect())
            || dup(self.thermal_min_points.iter().map(|p| (p.delivery, p.outdoor)).collect())
            || dup(self.thermal_max_points.iter().map(|p| (p.delivery, p.outdoor)).collect())
        {
            return invalid("Performance maps must not contain duplicate coordinates");
        }
        for point in &self.thermal_min_points {
            // Das letzte Maximum gleicher Koordinate gewinnt (Python-dict).
            let maximum = self.thermal_max_points.iter().rfind(|m| m.delivery == point.delivery && m.outdoor == point.outdoor);
            if let Some(m) = maximum
                && point.thermal_power_w > m.thermal_power_w
            {
                return invalid("Minimum thermal power must not exceed maximum thermal power");
            }
        }
        let coords: Vec<(f64, f64, f64)> = self.operating_points.iter().map(|p| (p.delivery, p.outdoor, p.thermal_power_w)).collect();
        if (0..coords.len()).any(|i| (0..i).any(|j| coords[i] == coords[j])) {
            return invalid("Operating maps must not contain duplicate heat-load coordinates");
        }
        let mut slices: Vec<((f64, f64), Vec<&OperatingPoint>)> = Vec::new();
        for p in &self.operating_points {
            match slices.iter_mut().find(|(k, _)| *k == (p.delivery, p.outdoor)) {
                Some((_, v)) => v.push(p),
                None => slices.push(((p.delivery, p.outdoor), vec![p])),
            }
        }
        for (_, mut slice) in slices {
            slice.sort_by(|a, b| a.thermal_power_w.total_cmp(&b.thermal_power_w));
            if slice.windows(2).any(|w| w[0].electric_power_w > w[1].electric_power_w) {
                return invalid("Electrical power must be nondecreasing along an operating slice");
            }
        }
        if let (Some(lo), Some(hi)) = (self.min_operating_outdoor_c, self.max_operating_outdoor_c)
            && lo > hi
        {
            return invalid("Minimum operating outdoor temperature must not exceed maximum");
        }
        Ok(())
    }
}

impl Electrical {
    /// `HeatPumpElectricalSettings.model_validate` (inkl. der Grenzprüfung `extras_are_outside_cop`).
    pub fn from_json(v: Option<&Value>) -> Result<Electrical, CfgError> {
        let Some(v) = v.filter(|v| !v.is_null()) else {
            return Ok(Electrical::default());
        };
        let o = object(v, "electrical")?;
        only(
            o,
            &["standby_power_w", "running_auxiliary_power_w", "startup_energy_wh", "startup_warmup_seconds", "extras_are_outside_cop"],
            "electrical",
        )?;
        let nonneg = |key: &str| -> Result<Option<f64>, CfgError> {
            let x = opt_finite(o.get(key), key)?;
            if x.is_some_and(|x| x < 0.0) {
                return invalid(format!("{key}: Input should be greater than or equal to 0"));
            }
            Ok(x)
        };
        let e = Electrical {
            standby_power_w: nonneg("standby_power_w")?,
            running_auxiliary_power_w: nonneg("running_auxiliary_power_w")?,
            startup_energy_wh: nonneg("startup_energy_wh")?,
            startup_warmup_seconds: nonneg("startup_warmup_seconds")?,
            extras_are_outside_cop: match o.get("extras_are_outside_cop") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                _ => return invalid("extras_are_outside_cop: Input should be a valid boolean"),
            },
        };
        if e.startup_warmup_seconds.is_some_and(|w| w > 900.0) {
            return invalid("startup_warmup_seconds: Input should be less than or equal to 900");
        }
        if !e.extras_are_outside_cop
            && [e.standby_power_w, e.running_auxiliary_power_w, e.startup_energy_wh, e.startup_warmup_seconds]
                .iter()
                .any(|x| x.is_some_and(|x| x > 0.0))
        {
            return invalid("Additional electricity must be explicitly outside the COP boundary");
        }
        Ok(e)
    }
}

impl Defrost {
    pub fn from_json(v: Option<&Value>) -> Result<Defrost, CfgError> {
        let Some(v) = v.filter(|v| !v.is_null()) else {
            return Ok(Defrost::default());
        };
        let o = object(v, "defrost")?;
        only(
            o,
            &[
                "mode",
                "allow_unknown_cop_basis",
                "frost_rate_per_run_hour",
                "frost_zone_full_below_c",
                "frost_zone_end_c",
                "frost_humidity_gate_start_percent",
                "frost_humidity_gate_full_percent",
                "frost_energy_per_defrost_kwh",
            ],
            "defrost",
        )?;
        let (html_heuristic, frost_physics) = match o.get("mode").and_then(Value::as_str) {
            None | Some("off") => (false, false),
            Some("html_heuristic") => (true, false),
            Some("frost_physics") => (false, true),
            _ => return invalid("mode: Input should be 'off', 'html_heuristic' or 'frost_physics'"),
        };
        let allow_unknown_cop_basis = match o.get("allow_unknown_cop_basis") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => return invalid("allow_unknown_cop_basis: Input should be a valid boolean"),
        };
        // Feldreihenfolge und Grenzen wie `HeatPumpDefrostSettings` (FiniteNumber = float, endlich, strikt).
        let num = |key: &str, default: f64| -> Result<f64, CfgError> {
            match o.get(key) {
                None | Some(Value::Null) => Ok(default),
                Some(some) => finite(Some(some), key),
            }
        };
        let frost_rate_per_run_hour = num("frost_rate_per_run_hour", 0.58)?;
        if frost_rate_per_run_hour < 0.0 {
            return invalid("frost_rate_per_run_hour: Input should be greater than or equal to 0");
        }
        let frost_zone_full_below_c = num("frost_zone_full_below_c", 1.0)?;
        let frost_zone_end_c = num("frost_zone_end_c", 5.0)?;
        let gate = |key: &str, default: f64| -> Result<f64, CfgError> {
            let x = num(key, default)?;
            if x < 0.0 {
                return invalid(format!("{key}: Input should be greater than or equal to 0"));
            }
            if x > 100.0 {
                return invalid(format!("{key}: Input should be less than or equal to 100"));
            }
            Ok(x)
        };
        let frost_humidity_gate_start_percent = gate("frost_humidity_gate_start_percent", 80.0)?;
        let frost_humidity_gate_full_percent = gate("frost_humidity_gate_full_percent", 100.0)?;
        let frost_energy_per_defrost_kwh = opt_finite(o.get("frost_energy_per_defrost_kwh"), "frost_energy_per_defrost_kwh")?;
        if frost_energy_per_defrost_kwh.is_some_and(|e| e <= 0.0) {
            return invalid("frost_energy_per_defrost_kwh: Input should be greater than 0");
        }
        if frost_zone_end_c <= frost_zone_full_below_c {
            return invalid("frost_zone_end_c must exceed frost_zone_full_below_c");
        }
        if frost_humidity_gate_full_percent <= frost_humidity_gate_start_percent {
            return invalid("frost_humidity_gate_full_percent must exceed frost_humidity_gate_start_percent");
        }
        Ok(Defrost {
            html_heuristic,
            frost_physics,
            allow_unknown_cop_basis,
            frost_rate_per_run_hour,
            frost_zone_full_below_c,
            frost_zone_end_c,
            frost_humidity_gate_start_percent,
            frost_humidity_gate_full_percent,
            frost_energy_per_defrost_kwh,
        })
    }
}

impl HeatingCurve {
    pub fn from_json(v: &Value) -> Result<HeatingCurve, CfgError> {
        let o = object(v, "heating_curve")?;
        only(
            o,
            &[
                "design_outdoor_temperature_c",
                "heating_limit_outdoor_temperature_c",
                "min_flow_temperature_c",
                "max_flow_temperature_c",
                "reference_room_temperature_c",
                "room_target_correction_gain",
            ],
            "heating_curve",
        )?;
        let c = HeatingCurve {
            design_outdoor_c: finite(o.get("design_outdoor_temperature_c"), "design_outdoor_temperature_c")?,
            heating_limit_outdoor_c: finite(o.get("heating_limit_outdoor_temperature_c"), "heating_limit_outdoor_temperature_c")?,
            min_flow_c: finite(o.get("min_flow_temperature_c"), "min_flow_temperature_c")?,
            max_flow_c: finite(o.get("max_flow_temperature_c"), "max_flow_temperature_c")?,
            reference_room_c: finite(o.get("reference_room_temperature_c"), "reference_room_temperature_c")?,
            room_target_correction_gain: finite(o.get("room_target_correction_gain"), "room_target_correction_gain")?,
        };
        if c.room_target_correction_gain < 0.0 {
            return invalid("room_target_correction_gain: Input should be greater than or equal to 0");
        }
        if c.design_outdoor_c >= c.heating_limit_outdoor_c {
            return invalid("Design outdoor temperature must be below the heating limit");
        }
        if c.min_flow_c > c.max_flow_c {
            return invalid("Minimum flow temperature must not exceed maximum");
        }
        Ok(c)
    }
}

// ── Rechnung ────────────────────────────────────────────────────────────────────────────────────

fn finite_arg(value: f64, name: &str) -> Result<f64, String> {
    if !value.is_finite() {
        return Err(format!("{name} must be finite"));
    }
    Ok(value)
}

/// `evaluate_water_heating_curve`: (Vorlauftemperatur, unbegrenzt, Heizung angefordert).
pub fn evaluate_water_heating_curve(curve: &HeatingCurve, weather: &Weather, room_target_c: f64) -> Result<f64, String> {
    let Some(t) = weather.temp_air else {
        return Err("Water heating curve requires outdoor air temperature".into());
    };
    let outdoor = finite_arg(t, "Outdoor temperature")?;
    let target = finite_arg(room_target_c, "Room target")?;
    let slope = (curve.max_flow_c - curve.min_flow_c) / (curve.heating_limit_outdoor_c - curve.design_outdoor_c);
    let unbounded = curve.min_flow_c
        + slope * (curve.heating_limit_outdoor_c - outdoor)
        + curve.room_target_correction_gain * (target - curve.reference_room_c);
    Ok(curve.max_flow_c.min(curve.min_flow_c.max(unbounded)))
}

/// `calculate_dew_point` (Magnus).
pub fn calculate_dew_point(temperature_c: f64, relative_humidity: f64) -> Result<f64, String> {
    let t = finite_arg(temperature_c, "Temperature")?;
    let rh = finite_arg(relative_humidity, "Relative humidity")?;
    if !(0.0 < rh && rh <= 100.0) || t <= -243.12 {
        return Err("Magnus approximation requires RH in (0,100] and temperature > -243.12".into());
    }
    let alpha = (rh / 100.0).ln() + 17.62 * t / (243.12 + t);
    if alpha >= 17.62 {
        return Err("Conditions are outside the finite Magnus approximation".into());
    }
    Ok(243.12 * alpha / (17.62 - alpha))
}

/// `frost_defrost_rate_per_hour` (heatpump.py:513-556 von 0974b4cc): erwartete Abtauungen je Laufstunde,
/// `lambda = lambda0 * zone(T) * gate(RH)`.
pub fn frost_defrost_rate_per_hour(outdoor_c: f64, relative_humidity: f64, settings: &Defrost) -> Result<f64, String> {
    let outdoor = finite_arg(outdoor_c, "Outdoor temperature")?;
    let humidity = finite_arg(relative_humidity, "Relative humidity")?;
    if !(0.0..=100.0).contains(&humidity) {
        return Err("Relative humidity must be in [0,100]".into());
    }
    let (full, end) = (settings.frost_zone_full_below_c, settings.frost_zone_end_c);
    let zone = ((end - outdoor) / (end - full)).clamp(0.0, 1.0);
    let (start, top) = (settings.frost_humidity_gate_start_percent, settings.frost_humidity_gate_full_percent);
    let gate = ((humidity - start) / (top - start)).clamp(0.0, 1.0);
    Ok(settings.frost_rate_per_run_hour * zone * gate)
}

/// `frost_energy_per_defrost_kwh` (heatpump.py:559-570 von 0974b4cc): E [kWh] je Abtauung – der eingestellte
/// Wert oder 0,08 kWh je kW der größten Wärme des Profils.
pub fn frost_energy_per_defrost_kwh(profile: &Profile, settings: &Defrost) -> f64 {
    if let Some(e) = settings.frost_energy_per_defrost_kwh {
        return e;
    }
    let largest = profile
        .thermal_max_points
        .iter()
        .map(|p| p.thermal_power_w)
        .chain(profile.operating_points.iter().map(|p| p.thermal_power_w))
        .fold(f64::NEG_INFINITY, f64::max);
    0.08 * largest / 1000.0
}

/// `frost_physics_skip_flag` (heatpump.py:573-588 von 0974b4cc): warum `frost_physics` nichts addiert,
/// oder `None`, wo es gilt.
pub fn frost_physics_skip_flag(profile: &Profile, settings: &Defrost, humidity_available: bool) -> Option<&'static str> {
    if profile.cop_includes_defrost == Some(true) {
        return Some("defrost_correction_skipped_already_in_cop");
    }
    if profile.cop_includes_defrost.is_none() && !settings.allow_unknown_cop_basis {
        return Some("defrost_correction_skipped_unknown_cop_basis");
    }
    if !humidity_available {
        return Some("defrost_correction_skipped_missing_humidity");
    }
    None
}

/// `_linear`: Stützstellen (x, y), sortiert; (Wert, innerhalb der Stützweite).
fn linear(samples: &[(f64, f64)], value: f64) -> (f64, bool) {
    let mut s: Vec<(f64, f64)> = samples.to_vec();
    s.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let xs: Vec<f64> = s.iter().map(|p| p.0).collect();
    if value <= xs[0] {
        return (s[0].1, value == xs[0]);
    }
    if value >= xs[xs.len() - 1] {
        return (s[s.len() - 1].1, value == xs[xs.len() - 1]);
    }
    let right = xs.partition_point(|x| *x < value);
    if xs[right] == value {
        return (s[right].1, true);
    }
    let (x0, y0) = s[right - 1];
    let (x1, y1) = s[right];
    (y0 + (y1 - y0) * (value - x0) / (x1 - x0), true)
}

/// `_map_value` über Punkte (Lieferschicht, Außentemperatur, Wert).
fn map_value(points: &[(f64, f64, f64)], outdoor: f64, delivery: f64) -> (f64, bool) {
    let mut slices: Vec<(f64, Vec<(f64, f64)>)> = Vec::new();
    for &(d, o, v) in points {
        match slices.iter_mut().find(|(k, _)| *k == d) {
            Some((_, s)) => s.push((o, v)),
            None => slices.push((d, vec![(o, v)])),
        }
    }
    slices.sort_by(|a, b| a.0.total_cmp(&b.0));
    let levels: Vec<f64> = slices.iter().map(|s| s.0).collect();
    let slice = |level: f64| -> &Vec<(f64, f64)> { &slices[levels.partition_point(|l| *l < level)].1 };
    let right = levels.partition_point(|l| *l < delivery);
    if right < levels.len() && levels[right] == delivery {
        return linear(slice(delivery), outdoor);
    }
    if right == 0 || right == levels.len() {
        let level = if right == 0 { levels[0] } else { levels[levels.len() - 1] };
        let (value, _) = linear(slice(level), outdoor);
        return (value, false);
    }
    let (low, high) = (levels[right - 1], levels[right]);
    let (v0, s0) = linear(slice(low), outdoor);
    let (v1, s1) = linear(slice(high), outdoor);
    (v0 + (v1 - v0) * (delivery - low) / (high - low), s0 && s1)
}

fn source_temperature(profile: &Profile, weather: &Weather, value: Option<f64>) -> Result<f64, String> {
    let mut value = value;
    if value.is_none() {
        if !profile.heat_pump_type.starts_with("air_to_") {
            return Err("Non-air heat pumps require explicit source inlet temperature".into());
        }
        value = weather.temp_air;
    }
    let Some(v) = value else {
        return Err("Heat-pump evaluation requires source temperature".into());
    };
    finite_arg(v, "Source temperature")
}

/// `evaluate_heat_pump`.
pub fn evaluate_heat_pump(
    profile: &Profile,
    weather: &Weather,
    delivery_temperature_c: f64,
    thermal_load_w: Option<f64>,
    defrost: Option<&Defrost>,
    source_temperature_c: Option<f64>,
) -> Result<Performance, String> {
    if profile.cop_points.is_empty() {
        return Err("This heat pump profile uses operating points. Use get_heat_pump_operating_points().".into());
    }
    let outdoor = source_temperature(profile, weather, source_temperature_c)?;
    if !profile.heat_pump_type.starts_with("air_to_") && defrost.is_some_and(|d| d.html_heuristic || d.frost_physics) {
        return Err("Air frost correction cannot be applied to water or brine sources".into());
    }
    let delivery = finite_arg(delivery_temperature_c, "Delivery temperature")?;
    let mut load = thermal_load_w;
    if let Some(l) = load {
        let l = finite_arg(l, "Thermal load")?;
        if l < 0.0 {
            return Err("Thermal load must be nonnegative".into());
        }
        load = Some(l);
    }
    let cop_pts: Vec<(f64, f64, f64)> = profile.cop_points.iter().map(|p| (p.delivery, p.outdoor, p.cop)).collect();
    let max_pts: Vec<(f64, f64, f64)> = profile.thermal_max_points.iter().map(|p| (p.delivery, p.outdoor, p.thermal_power_w)).collect();
    let (cop, cop_supported) = map_value(&cop_pts, outdoor, delivery);
    let (maximum, maximum_supported) = map_value(&max_pts, outdoor, delivery);
    let (mut minimum, mut minimum_supported) = (None, true);
    let mut flags = vec!["constant_cop_across_modulation".to_string(), format!("provenance:{}", profile.quality)];
    flags.push(format!("electric_power_basis:{}", profile.electric_power_basis));
    if !cop_supported {
        flags.push("cop_outside_support_clamped".into());
    }
    if !maximum_supported {
        flags.push("maximum_capacity_outside_support_clamped".into());
    }
    if !profile.thermal_min_points.is_empty() {
        let min_pts: Vec<(f64, f64, f64)> = profile.thermal_min_points.iter().map(|p| (p.delivery, p.outdoor, p.thermal_power_w)).collect();
        let (m, s) = map_value(&min_pts, outdoor, delivery);
        minimum = Some(m);
        minimum_supported = s;
        if !s {
            flags.push("minimum_capacity_outside_support_clamped".into());
        }
        if m > maximum {
            return Err("Interpolated minimum thermal power exceeds maximum".into());
        }
    } else {
        flags.push("minimum_modulation_unknown".into());
    }
    if profile.cop_includes_defrost.is_none() {
        flags.push("cop_defrost_basis_unknown".into());
    }
    let mut operating_supported = true;
    if !profile.operating_points.is_empty() {
        operating_supported = false;
        flags.push("load_axis_requires_segment_planning".into());
    }
    if profile.min_operating_outdoor_c.is_some_and(|lo| outdoor < lo) || profile.max_operating_outdoor_c.is_some_and(|hi| outdoor > hi) {
        operating_supported = false;
        flags.push("outside_declared_operating_temperature_range".into());
    }
    let air_source = profile.heat_pump_type.starts_with("air_to_");
    let mut dew_point = if air_source { weather.dew_point } else { None };
    let mut humidity = if air_source { weather.relative_humidity } else { None };
    if let Some(d) = dew_point {
        let d = finite_arg(d, "Dew point")?;
        dew_point = Some(d);
        if d > outdoor + 0.5 {
            return Err("Dew point must not exceed outdoor temperature by more than 0.5 K".into());
        }
    } else if let Some(h) = humidity {
        let h = finite_arg(h, "Relative humidity")?;
        humidity = Some(h);
        if h == 0.0 {
            flags.push("finite_dew_point_unavailable_at_zero_humidity".into());
        } else {
            dew_point = Some(calculate_dew_point(outdoor, h)?);
            flags.push("dew_point_magnus_derived".into());
        }
    }
    if let Some(h) = humidity {
        let h = finite_arg(h, "Relative humidity")?;
        if !(0.0..=100.0).contains(&h) {
            return Err("Relative humidity must be in [0,100]".into());
        }
    }
    let mut multiplier = 1.0;
    let mut defrost_rate: Option<f64> = None;
    let html = defrost.is_some_and(|d| d.html_heuristic);
    if html {
        flags.push("defrost_static_html_heuristic_not_event_prediction".into());
        let allow_unknown = defrost.is_some_and(|d| d.allow_unknown_cop_basis);
        if profile.cop_includes_defrost == Some(true) {
            flags.push("defrost_correction_skipped_already_in_cop".into());
        } else if profile.cop_includes_defrost.is_none() && !allow_unknown {
            flags.push("defrost_correction_skipped_unknown_cop_basis".into());
        } else if let (Some(min), Some(load), Some(h), Some(dp)) = (minimum, load, humidity, dew_point) {
            if maximum > 0.0 {
                let load_factor = 1.0f64.min(load / maximum);
                let evaporator = outdoor - (0.5 + 3.0 * load_factor);
                if load > min * 1.2 && evaporator < -0.5 && evaporator < dp && h > 88.0 && (-4.0..=3.0).contains(&outdoor) {
                    multiplier = 1.0 - 0.15 * load_factor;
                    flags.push("defrost_heuristic_cop_penalty_applied".into());
                }
            }
        } else {
            flags.push("defrost_correction_skipped_missing_inputs".into());
        }
    } else if let Some(d) = defrost.filter(|d| d.frost_physics) {
        // `frost_physics` (heatpump.py:744-758 von 0974b4cc): erwartete Abtau-Zahl, keine Ereignisprognose.
        flags.push("defrost_frost_physics_expected_count_not_event_prediction".into());
        if let Some(skip) = frost_physics_skip_flag(profile, d, humidity.is_some()) {
            flags.push(skip.to_string());
        } else if let (Some(load), Some(h)) = (load, humidity) {
            if maximum > 0.0 && load > 0.0 {
                let rate = frost_defrost_rate_per_hour(outdoor, h, d)?;
                let electric = load / cop;
                let extra = rate * frost_energy_per_defrost_kwh(profile, d) * 1000.0;
                multiplier = electric / (electric + extra);
                if rate > 0.0 {
                    flags.push("defrost_frost_physics_electricity_added".into());
                }
                defrost_rate = Some(rate);
            }
        } else {
            flags.push("defrost_correction_skipped_missing_inputs".into());
        }
    }
    let effective_cop = cop * multiplier;
    Ok(Performance {
        cop: effective_cop,
        min_thermal_power_w: minimum,
        max_thermal_power_w: maximum,
        supported: cop_supported && maximum_supported && minimum_supported && operating_supported,
        quality_flags: flags,
        defrost_multiplier: multiplier,
        defrost_rate_per_hour: defrost_rate,
    })
}

/// `get_heat_pump_operating_points`: gepaarte Punkte der (Quelle, Lieferung)-Schicht, nach Wärme sortiert.
pub fn get_heat_pump_operating_points(
    profile: &Profile,
    weather: &Weather,
    delivery_temperature_c: f64,
    source_temperature_c: Option<f64>,
) -> Result<Vec<OperatingPoint>, String> {
    let outdoor = source_temperature(profile, weather, source_temperature_c)?;
    let delivery = finite_arg(delivery_temperature_c, "Delivery temperature")?;
    if profile.min_operating_outdoor_c.is_some_and(|lo| outdoor < lo) || profile.max_operating_outdoor_c.is_some_and(|hi| outdoor > hi) {
        return Ok(Vec::new());
    }
    let mut exact: Vec<OperatingPoint> =
        profile.operating_points.iter().filter(|p| p.outdoor == outdoor && p.delivery == delivery).cloned().collect();
    exact.sort_by(|a, b| a.thermal_power_w.total_cmp(&b.thermal_power_w));
    if !exact.is_empty() || !profile.linear_common_heat {
        return Ok(exact);
    }
    // bracket(values, value): [] außerhalb, [(value, 1.0)] bei Treffer, sonst zwei Ecken.
    let bracket = |values: Vec<f64>, value: f64| -> Vec<(f64, f64)> {
        let mut levels = values;
        levels.sort_by(f64::total_cmp);
        levels.dedup();
        if levels.is_empty() || value < levels[0] || value > levels[levels.len() - 1] {
            return Vec::new();
        }
        let i = levels.partition_point(|l| *l < value);
        if levels[i] == value {
            return vec![(value, 1.0)];
        }
        let (low, high) = (levels[i - 1], levels[i]);
        let weight = (value - low) / (high - low);
        vec![(low, 1.0 - weight), (high, weight)]
    };
    let mut corners: Vec<(f64, Vec<&OperatingPoint>)> = Vec::new();
    for (sink, sink_weight) in bracket(profile.operating_points.iter().map(|p| p.delivery).collect(), delivery) {
        let sink_points: Vec<&OperatingPoint> = profile.operating_points.iter().filter(|p| p.delivery == sink).collect();
        let sources = bracket(sink_points.iter().map(|p| p.outdoor).collect(), outdoor);
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        for (source, source_weight) in sources {
            let mut points: Vec<&OperatingPoint> = sink_points.iter().copied().filter(|p| p.outdoor == source).collect();
            points.sort_by(|a, b| a.thermal_power_w.total_cmp(&b.thermal_power_w));
            corners.push((sink_weight * source_weight, points));
        }
    }
    if corners.is_empty() {
        return Ok(Vec::new());
    }
    let mut lower = f64::NEG_INFINITY;
    let mut upper = f64::INFINITY;
    for (_, pts) in &corners {
        lower = lower.max(pts[0].thermal_power_w);
        upper = upper.min(pts[pts.len() - 1].thermal_power_w);
    }
    if lower > upper {
        return Ok(Vec::new());
    }
    let mut loads: Vec<f64> = vec![lower, upper];
    for (_, pts) in &corners {
        for p in pts {
            if lower <= p.thermal_power_w && p.thermal_power_w <= upper {
                loads.push(p.thermal_power_w);
            }
        }
    }
    loads.sort_by(f64::total_cmp);
    loads.dedup();
    let mut flags: Vec<String> = vec!["source_delivery_interpolation_at_common_thermal_load".into()];
    for (_, pts) in &corners {
        for p in pts {
            flags.extend(p.quality_flags.iter().cloned());
        }
    }
    flags.sort();
    flags.dedup();
    Ok(loads
        .iter()
        .enumerate()
        .map(|(index, &heat)| {
            // `sum(...)` beginnt bei 0 (int) und addiert die Ecken der Reihe nach.
            let mut electric = 0.0f64;
            for (weight, pts) in &corners {
                let samples: Vec<(f64, f64)> = pts.iter().map(|p| (p.thermal_power_w, p.electric_power_w)).collect();
                electric += weight * linear(&samples, heat).0;
            }
            OperatingPoint {
                outdoor,
                delivery,
                thermal_power_w: heat,
                electric_power_w: electric,
                point_id: format!("interpolated-{index}"),
                source: profile.source.clone(),
                quality_flags: flags.clone(),
            }
        })
        .collect())
}

/// `infer_thermal_power_from_electric`: nur die Wärme (W) des Ergebnisses.
pub fn infer_thermal_power_from_electric(
    profile: &Profile,
    weather: &Weather,
    delivery_temperature_c: f64,
    electric_power_w: f64,
    electrical: &Electrical,
    source_temperature_c: Option<f64>,
) -> Result<f64, String> {
    let electric = finite_arg(electric_power_w, "Electrical power")?;
    let delivery = finite_arg(delivery_temperature_c, "Delivery temperature")?;
    if electric < 0.0 {
        return Err("Electrical input must be nonnegative; declare idle noise upstream".into());
    }
    source_temperature(profile, weather, source_temperature_c)?;
    if electrical.startup_modelled() {
        return Err("Positive startup energy cannot be separated from an electrical snapshot".into());
    }
    let tolerance_w = 1e-8;
    if electrical.extras_are_outside_cop
        && let Some(standby) = electrical.standby_power_w
        && electric <= standby + tolerance_w
    {
        return Ok(0.0);
    }
    let mut base = electric - electrical.standby_power_w.unwrap_or(0.0) - electrical.running_auxiliary_power_w.unwrap_or(0.0);
    if base < -tolerance_w {
        return Err("Electrical input is below declared running auxiliary consumption".into());
    }
    if base < 0.0 {
        base = 0.0;
    }
    if base == 0.0 {
        return Err("Zero active input requires an explicitly declared OFF/standby band".into());
    }
    if profile.operating_points.is_empty() {
        let performance = evaluate_heat_pump(profile, weather, delivery, None, None, source_temperature_c)?;
        if !performance.supported {
            return Err("Thermal inference requires supported heat-pump map conditions".into());
        }
        let thermal = base * performance.cop;
        if thermal > performance.max_thermal_power_w + 1e-5 || performance.min_thermal_power_w.is_some_and(|m| thermal < m - 1e-5) {
            return Err("Electrical snapshot is outside the supported modulation range".into());
        }
        return Ok(thermal);
    }
    let points = get_heat_pump_operating_points(profile, weather, delivery, source_temperature_c)?;
    if points.is_empty() {
        return Err("No exact operating-point weather/delivery slice for thermal inference".into());
    }
    if base < points[0].electric_power_w - tolerance_w || base > points[points.len() - 1].electric_power_w + tolerance_w {
        return Err("Electrical snapshot is outside the paired operating-point support".into());
    }
    let bounded = points[points.len() - 1].electric_power_w.min(points[0].electric_power_w.max(base));
    base = bounded;
    let mut candidates: Vec<f64> = Vec::new();
    for p in &points {
        if (base - p.electric_power_w).abs() <= tolerance_w {
            candidates.push(p.thermal_power_w);
        }
    }
    for w in points.windows(2) {
        let (lower, upper) = (&w[0], &w[1]);
        if lower.electric_power_w <= base && base <= upper.electric_power_w {
            if upper.electric_power_w - lower.electric_power_w <= tolerance_w {
                return Err("Ambiguous electrical plateau has different possible heat outputs".into());
            }
            let fraction = (base - lower.electric_power_w) / (upper.electric_power_w - lower.electric_power_w);
            candidates.push(lower.thermal_power_w + fraction * (upper.thermal_power_w - lower.thermal_power_w));
        }
    }
    let (mx, mn) = (candidates.iter().copied().fold(f64::NEG_INFINITY, f64::max), candidates.iter().copied().fold(f64::INFINITY, f64::min));
    if candidates.is_empty() || mx - mn > 1e-5 {
        return Err("Electrical snapshot has no unique supported thermal inverse".into());
    }
    Ok(candidates[0])
}
