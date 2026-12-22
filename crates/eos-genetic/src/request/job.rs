//! Der gebündelte Auftrag: genau das, was DVhubs EOS-Fassade (`services/optimizer/eos-remote.js`,
//! `runRemote`) an den Rechendienst schickt, bzw. was die native Fassade aus den einzelnen
//! EOS-Aufrufen sammelt.
//!
//! ```json
//! { "config": { "devices/batteries": {...}, "optimization/genetic/interval_sec": 900, ... },
//!   "predictions": { "PVForecastImport": { "data": { "2026-11-10T00:00:00Z": { "pvforecast_ac_power": 0.0 } },
//!                                          "dtypes": {...}, "tz": "Europe/Berlin", "datetime_columns": [] } },
//!   "measurements": [ { "key": "dishwasher1.cycles_completed", "datetime": "...", "value": 0 } ],
//!   "optimize": { "soc": { "battery1": 55 }, "start_solution": [...], "start_solution_datetime": "..." } }
//! ```
//! `config` darf ein Objekt (Pfad → Wert, Reihenfolge des ersten Eintreffens) oder – wie im
//! Rechendienst – eine Liste von `[Pfad, Wert]`-Paaren sein.

use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Ein Prognose-Import (`PUT /v1/prediction/import/<Provider>`), als pandas-DataFrame-JSON.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PredictionFrame {
    /// Zeitstempel (ISO) → { Spalte → Wert }.
    #[serde(default)]
    pub data: Map<String, Value>,
    #[serde(default)]
    pub dtypes: Map<String, Value>,
    #[serde(default)]
    pub tz: Option<String>,
    #[serde(default)]
    pub datetime_columns: Vec<Value>,
}

/// Ein Messwert (`PUT /v1/measurement/value`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Measurement {
    pub key: String,
    pub datetime: String,
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct Job {
    /// Konfigurationspfade in Eingangsreihenfolge (`PUT /v1/config/<pfad>`).
    pub config: Vec<(String, Value)>,
    /// Provider → Prognose (`PUT /v1/prediction/import/<Provider>`).
    pub predictions: Map<String, Value>,
    pub measurements: Vec<Measurement>,
    /// Rumpf von `POST /v1/optimize`.
    pub optimize: Value,
}

impl Job {
    /// Wert eines Konfigurationspfads (der zuletzt gesetzte gewinnt).
    pub fn config_value(&self, path: &str) -> Option<&Value> {
        self.config.iter().rev().find(|(p, _)| p == path).map(|(_, v)| v)
    }

    /// Prognose eines Providers als Frame.
    pub fn prediction(&self, provider: &str) -> Option<PredictionFrame> {
        self.predictions.get(provider).and_then(|v| serde_json::from_value(v.clone()).ok())
    }
}

#[derive(Deserialize)]
struct RawJob {
    #[serde(default)]
    config: Value,
    #[serde(default)]
    predictions: Map<String, Value>,
    #[serde(default)]
    measurements: Vec<Measurement>,
    #[serde(default)]
    optimize: Value,
}

impl<'de> Deserialize<'de> for Job {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = RawJob::deserialize(d)?;
        let config = match raw.config {
            Value::Null => Vec::new(),
            Value::Object(m) => m.into_iter().collect(),
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    match it {
                        Value::Array(mut pair) if pair.len() == 2 => {
                            let v = pair.pop().unwrap_or(Value::Null);
                            let p = pair.pop().unwrap_or(Value::Null);
                            let p = p.as_str().ok_or_else(|| serde::de::Error::custom("config path must be a string"))?.to_string();
                            out.push((p, v));
                        }
                        _ => return Err(serde::de::Error::custom("config entries must be [path, value] pairs")),
                    }
                }
                out
            }
            _ => return Err(serde::de::Error::custom("config must be an object or a list of pairs")),
        };
        let optimize = if raw.optimize.is_null() { Value::Object(Map::new()) } else { raw.optimize };
        Ok(Job { config, predictions: raw.predictions, measurements: raw.measurements, optimize })
    }
}
