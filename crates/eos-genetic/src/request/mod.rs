//! Auftrag der EOS-Fassade → Optimierer-Parameter (Vorbild `optimization/genetic/configrequest.py`
//! und die EOS-Datenhaltung für Konfiguration, Prognosen und Messwerte).
//!
//! * [`resolve`]: ganzer Weg wie ein frisches EOS nach den PUTs des Auftrags bis zu
//!   `POST /v1/optimize` → (`GeneticOptimizationParameters`, `RunConfig`).
//! * [`effective_config`]: was `GET /v1/config` eines EOS 0.4 dazu antwortet.
//! * [`EosConfig`]: die Konfiguration selbst; `apply()` prüft einen einzelnen PUT wie EOS.

pub mod coerce;
pub mod config;
pub mod forecast;
pub mod job;
pub mod resolve;
pub mod store;
pub mod zeit;

pub use config::EosConfig;
pub use job::{Job, Measurement, PredictionFrame};
pub use resolve::{LastSolution, ResolveError, ResolveOptions, build_config, effective_config, resolve};
