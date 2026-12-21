//! # eos-genetic – nativer EOS-GENETIC-Optimierer
//!
//! Port des GENETIC-Optimierers von Akkudoktor-EOS (Python) nach Rust, ohne Python-Laufzeit.
//! Ziel: Läufe mit festem Seed bitgleich zum Python-Original (Referenzstand siehe NOTICE).
//!
//! Aufbau (Python-Vorbild in Klammern):
//! * [`pyrandom`] – CPython `random` (MT19937), [`numpy`] – NumPy-Rechenwege,
//! * [`params`] (`geneticparams.py`, Geräteparameter), [`settings`] (`geneticsettings.py`),
//! * `devices` (`devices/genetic/*`), `selfconsumption` (`prediction/interpolator.py`),
//! * `simulation` (`GeneticSimulation`), `genetic` (`GeneticOptimization`, GA-Schleife),
//!   `tailvalue`, `terminalvalue`, `deap`,
//! * [`solution`] (`geneticsolution.py`, `core/emplan.py`: Lösung und Plan),
//! * [`request`] (EOS-Fassade: Konfiguration + Prognosen + Messwerte → Parameter).

pub mod api;
pub mod convert;
pub mod curves;
pub mod devices;
pub mod facade;
pub mod genetic;
pub mod numpy;
pub mod params;
pub mod parity;
pub mod pyrandom;
pub mod request;
pub mod selfconsumption;
pub mod settings;
pub mod simulation;
pub mod solution;
