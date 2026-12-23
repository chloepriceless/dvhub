//! OHMRAKEL42-Kern im Prozess (BAUPLAN §8: OHMRAKEL ist Standard, kein Python).
//!
//! Der Kern ist der bitgleiche Rust-Port `eos-ohmrakel` (Zweig `feat/eos-ohmrakel-release`, Stand Release 5ac39467 mit
//! Reserve), als **Pfad-Abhängigkeit im Workspace** eingebunden (`crates/eos-ohmrakel`, kein Vendoring): eine Quelle,
//! die Paritätstests bleiben beim Crate, Nachziehen per Merge des Port-Zweigs.
//!
//! Hier nur der Einstieg mit demselben Vertrag wie die Python-Brücke `ohmrakel-solve` (Schema 1: `problem`,
//! `objective_settings`, `search_settings`, `search_space`, `start`, `affected`, `threads`). Das Übersetzen der
//! EOS-Dokumente (Konfig, Messwerte, Prognosen) in ein `PlanningProblem` macht das `EosEngine` (F1).

use eos_ohmrakel::io::{
    Obj, device_ref, list, objective_settings, option, planning_problem, read_plan, search_settings, search_space, size,
};
use eos_ohmrakel::kernel::problem::{Plan, PlanningProblem};
use eos_ohmrakel::objective::{Objective, ObjectiveSettings};
use eos_ohmrakel::search::search::{DeviceRef, DeviceSearch, SearchResult};
use eos_ohmrakel::search::settings::{SearchSettings, SearchSpace};
use serde_json::Value;

/// Warum der Kern nicht rechnet.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KernelFailure {
    /// Nicht im Rust-Kern (Aufgaben, die `check_supported` ablehnt): in 1.1 kein Rückfall auf Python, der Lauf liefert keinen Plan.
    #[error("nicht unterstützt: {0}")]
    Unsupported(String),
    /// Lese- oder Rechenfehler.
    #[error("{0}")]
    Invalid(String),
}

/// Eine Suchaufgabe (Inhalt wie `ohmrakel-solve`-Eingabe).
#[derive(Clone)]
pub struct KernelRequest {
    pub problem: PlanningProblem,
    pub objective_settings: ObjectiveSettings,
    pub search_settings: SearchSettings,
    pub search_space: SearchSpace,
    pub start: Option<Plan>,
    pub affected: Vec<DeviceRef>,
    /// Höchstzahl Such-Threads; `None` = einer je Startplan, ohne Zeitbudget höchstens so viele wie Kerne.
    pub threads: Option<usize>,
}

/// Suchaufgabe aus JSON (Schema 1 der Brücke), mit Wärmegeräten.
pub fn read_request(value: &Value) -> Result<KernelRequest, KernelFailure> {
    let read = || {
        let o = Obj::new(value, "$")?;
        let schema = o.get("schema", size)?;
        if schema != 1 {
            return Err(format!("Schema {schema} wird nicht unterstützt"));
        }
        let req = KernelRequest {
            problem: o.get("problem", planning_problem)?,
            objective_settings: o.get("objective_settings", objective_settings)?,
            search_settings: o.get("search_settings", search_settings)?,
            search_space: o.get("search_space", search_space)?,
            start: o.get("start", option(read_plan))?,
            affected: o.get("affected", list(device_ref))?,
            threads: o.get("threads", option(size))?.filter(|n| *n > 0),
        };
        o.finish()?;
        Ok(req)
    };
    read().map_err(KernelFailure::Invalid)
}

/// Suche rechnen (wie `ohmrakel-solve`, ohne Prozess und ohne JSON-Umweg).
pub fn solve(req: &KernelRequest) -> Result<SearchResult, KernelFailure> {
    req.problem.check_supported().map_err(KernelFailure::Unsupported)?;
    let objective = Objective::new(&req.problem, Some(req.objective_settings.clone())).map_err(KernelFailure::Invalid)?;
    let mut search = DeviceSearch::new(&req.problem, &objective, Some(req.search_space.clone()), Some(req.search_settings.clone()))
        .map_err(KernelFailure::Invalid)?;
    search.threads = req.threads;
    search.solve(req.start.as_ref(), &req.affected).map_err(KernelFailure::Invalid)
}
