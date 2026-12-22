//! Laufkonfiguration: `GeneticCommonSettings` (optimization.genetic) und die übrigen
//! Konfigurationswerte, die der Optimierer liest (`prediction.hours`,
//! `feedintariff.direct_marketing_enabled`, Zeitzone, Geräte-Rückfallwerte), sowie
//! Start- und Beobachtungszeitpunkt des Laufs (EMS).
//!
//! Spiegel von `optimization/genetic/geneticsettings.py`. Die Schnappschuss-Semantik von
//! `optimize_ems()` (Konfiguration für den Lauf eingefroren) ergibt sich in Rust von selbst:
//! der Lauf bekommt eine eigene Kopie.

use chrono::DateTime;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Standard von `penalties["grid_import_limit_excess"]` [EUR/kWh].
pub const GRID_IMPORT_LIMIT_EXCESS_PENALTY_EURO_PER_KWH: f64 = 10.0;

/// `TerminalValueMode`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum TerminalValueMode {
    #[default]
    #[serde(rename = "AUTO")]
    Auto,
    #[serde(rename = "FIXED")]
    Fixed,
}

fn default_interval_sec() -> i64 {
    3600
}
fn default_horizon_hours() -> i64 {
    24
}
fn default_individuals() -> Option<i64> {
    Some(300)
}
fn default_generations() -> Option<i64> {
    Some(400)
}
fn default_true() -> bool {
    true
}
fn default_measurement_max_age() -> i64 {
    300
}
fn default_tail_horizon_hours() -> i64 {
    48
}
fn default_terminal_window() -> i64 {
    24
}

/// Strafwerte wie in Python: Zahl oder (selten) Zeichenkette.
pub fn default_penalties() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("ev_soc_miss".into(), Value::from(10));
    m.insert("ac_charge_break_even".into(), Value::from(1.0));
    // rc3: kein `battery_full_charge_miss` (#1486 periodische Vollladung ist main).
    m.insert("grid_import_limit_excess".into(), Value::from(GRID_IMPORT_LIMIT_EXCESS_PENALTY_EURO_PER_KWH));
    m
}

/// `GeneticCommonSettings`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeneticSettings {
    #[serde(default = "default_interval_sec", deserialize_with = "crate::params::de_int")]
    pub interval_sec: i64,
    #[serde(default = "default_horizon_hours", deserialize_with = "crate::params::de_int")]
    pub horizon_hours: i64,
    #[serde(default = "default_individuals", deserialize_with = "crate::params::de_opt_int")]
    pub individuals: Option<i64>,
    #[serde(default = "default_generations", deserialize_with = "crate::params::de_opt_int")]
    pub generations: Option<i64>,
    #[serde(default, deserialize_with = "crate::params::de_opt_int")]
    pub seed: Option<i64>,
    #[serde(default, deserialize_with = "crate::params::de_opt_int")]
    pub fitness_cache_max_entries: Option<i64>,
    #[serde(default, deserialize_with = "crate::params::de_opt_int")]
    pub workers: Option<i64>,
    #[serde(default = "default_true")]
    pub pin_workers: bool,
    #[serde(default = "default_measurement_max_age", deserialize_with = "crate::params::de_int")]
    pub measurement_max_age_seconds: i64,
    #[serde(default = "default_tail_horizon_hours", deserialize_with = "crate::params::de_int")]
    pub tail_horizon_hours: i64,
    #[serde(default)]
    pub terminal_value_mode: TerminalValueMode,
    #[serde(default)]
    pub terminal_value_euro_per_kwh: f64,
    #[serde(default = "default_terminal_window", deserialize_with = "crate::params::de_int")]
    pub terminal_value_window_hours: i64,
    #[serde(default = "default_penalties")]
    pub penalties: Map<String, Value>,
}

impl Default for GeneticSettings {
    fn default() -> Self {
        serde_json::from_value(Value::Object(Map::new())).expect("defaults")
    }
}

impl GeneticSettings {
    /// `horizon` (computed field): Zahl der Steuer-Slots.
    pub fn horizon(&self) -> i64 {
        if self.interval_sec == 0 {
            return 0;
        }
        ((self.horizon_hours * 3600) as f64 / self.interval_sec as f64) as i64
    }

    /// `float(penalties[key])`, `None` wenn der Schlüssel fehlt oder sich nicht wandeln lässt
    /// (Python fällt dann über `except` auf den Standard zurück).
    pub fn penalty_float(&self, key: &str) -> Option<f64> {
        match self.penalties.get(key)? {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    /// `_grid_import_limit_penalty_euro_per_wh` (#1531 C): Strafe je Wh über der Netzbezugsgrenze.
    /// Ohne Schlüssel der Standard; ein Wahrheitswert, ein nicht wandelbarer, nicht endlicher oder
    /// negativer Wert wird zur Laufzeit durch den Standard ersetzt (Python meldet ihn einmal).
    pub fn grid_import_limit_penalty_euro_per_wh(&self) -> f64 {
        let penalty = match self.penalties.get("grid_import_limit_excess") {
            None => GRID_IMPORT_LIMIT_EXCESS_PENALTY_EURO_PER_KWH,
            Some(Value::Bool(_)) => f64::NAN,
            Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
            Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
            Some(_) => f64::NAN,
        };
        let penalty = if !penalty.is_finite() || penalty < 0.0 { GRID_IMPORT_LIMIT_EXCESS_PENALTY_EURO_PER_KWH } else { penalty };
        penalty / 1000.0
    }
}

/// Alles, was ein Lauf außer den Parametern braucht.
#[derive(Debug, Clone)]
pub struct RunConfig {
    pub genetic: GeneticSettings,
    /// `config.prediction.hours`.
    pub prediction_hours: i64,
    /// `config.feedintariff.direct_marketing_enabled`.
    pub direct_marketing_enabled: bool,
    /// `config.general.timezone` (DVhub: `general/timezone_override`).
    pub timezone: Tz,
    /// `ems.start_datetime`: Beginn von Slot 0 (Ortszeit, Lauf-Zeitzone).
    pub start_datetime: DateTime<Tz>,
    /// `ems.observation_datetime`: Zeitpunkt der Beobachtung („jetzt“).
    pub observation_datetime: DateTime<Tz>,
    /// Rückfallwerte aus `config.devices`, wenn die Parameter keine Laderaten tragen
    /// (`optimize_ems`: erstes Gerät der Liste).
    pub fallback_battery_charge_rates: Option<Vec<f64>>,
    pub fallback_battery_grid_export_rates: Option<Vec<f64>>,
    pub fallback_ev_charge_rates: Option<Vec<f64>>,
    /// Ergebnis der letzten Lösung dieses Dienstes, für `_resolve_start_solution_datetime`
    /// (gleiches Genom → deren Startzeit).
    pub last_solution: Option<(Vec<f64>, DateTime<Tz>)>,
    /// Reihenfolge des Skalarprodukts in der Eigenverbrauchstabelle (siehe `numpy::DotKernel`).
    pub dot_kernel: crate::numpy::DotKernel,
    /// Rechen-Threads für die Fitness (1 = seriell). Ergebnis ist unabhängig davon.
    pub threads: usize,
}
