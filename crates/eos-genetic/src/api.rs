//! Oberste Schnittstelle: ein Auftrag rein, `optimize`/`plan`/`solution` raus (EOS-0.4-Form).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::request::Job;

/// Ergebnis eines Laufs, wie es die EOS-Fassade ausliefert.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOutput {
    /// Antwort von `POST /v1/optimize`.
    pub optimize: Value,
    /// `GET /v1/energy-management/plan`.
    pub plan: Value,
    /// `GET /v1/energy-management/optimization/solution`.
    pub solution: Value,
    /// Laufzeit des Optimierers [ms].
    #[serde(rename = "runMs")]
    pub run_ms: u64,
    /// Diagnose (Seeds, Generationen, Zeiten, Rechenprofil).
    pub diagnostics: Value,
}

/// Einstellungen des Aufrufers, die nicht im Auftrag stehen.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// „Jetzt“ für den Lauf (Unix-Millisekunden); `None` = Systemuhr.
    pub now_ms: Option<i64>,
    /// Letzte Lösung dieses Dienstes (für den Warmstart ohne Zeitstempel).
    pub last_start_solution: Option<(Vec<f64>, String)>,
    /// Rechen-Threads (0 = automatisch: ein Kern bleibt frei, höchstens 2).
    pub threads: usize,
}

/// Fehler eines Laufs, mit einem kurzen Code wie im Rechendienst.
#[derive(Debug, Clone)]
pub struct RunError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RunError {}

/// Rechen-Threads automatisch wie EOS (`auto_evaluation_workers`): ein Kern bleibt frei,
/// höchstens zwei.
pub fn auto_threads() -> usize {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    cores.saturating_sub(1).clamp(1, 2)
}

/// „Server-Zeitzone“, in der Python-EOS die Zeilenschlüssel der Lösung und die Gerätezeitpunkte
/// der Parameter schreibt (`pendulum.local_timezone()` des Prozesses). Im DVhub-EOS-Container ist
/// das UTC; dieselbe Wahl hier macht die Ausgabe gleich. Abweichend nur über
/// `EOS_GENETIC_SERVER_TZ` (z. B. `Europe/Berlin`). Die Zeitpunkte selbst ändern sich nicht, nur
/// ihre Schreibweise.
pub fn server_timezone() -> chrono_tz::Tz {
    std::env::var("EOS_GENETIC_SERVER_TZ").ok().and_then(|s| s.trim().parse::<chrono_tz::Tz>().ok()).unwrap_or(chrono_tz::UTC)
}

/// Einen Auftrag rechnen: auflösen wie EOS, GENETIC rechnen, Lösung und Plan bauen.
pub fn run_job(job: &Job, opts: &RunOptions) -> Result<RunOutput, RunError> {
    let now_ms = opts.now_ms.unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let mut ro = crate::request::ResolveOptions::at(now_ms);
    ro.last_solution = opts
        .last_start_solution
        .as_ref()
        .map(|(genes, dt)| crate::request::LastSolution { start_solution: Some(genes.clone()), start_solution_datetime: Some(dt.clone()) });
    let (params, mut cfg) =
        crate::request::resolve(job, &ro).map_err(|e| RunError { code: e.code().to_string(), message: e.to_string() })?;
    cfg.threads = if opts.threads == 0 { auto_threads() } else { opts.threads };
    let numeric = crate::numpy::NumericProfile::detect();
    let t0 = std::time::Instant::now();
    let core = crate::genetic::optimize_ems(&params, &cfg, None, None, numeric)
        .map_err(|e| RunError { code: "no_solution".into(), message: e })?;
    let run_ms = t0.elapsed().as_millis() as u64;
    let sol = crate::convert::genetic_solution(&core, cfg.timezone);
    let generated_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms).unwrap_or_else(chrono::Utc::now);
    let mut ctx = crate::solution::SolutionContext::new(cfg.timezone, server_timezone(), chrono::Utc::now().max(generated_at), 0);
    ctx.instruction_ids = crate::solution::InstructionIds::from_entropy();
    ctx.ems_start_datetime = Some(cfg.start_datetime.fixed_offset());
    ctx.config_ev_device_id = params.ev.as_ref().map(|e| e.device_id.clone());
    let optimize = crate::solution::optimize_response(&sol, &ctx);
    let solution = crate::solution::optimization_solution(&sol, &ctx)
        .map_err(|e| RunError { code: "solution_failed".into(), message: e.to_string() })?;
    let plan =
        crate::solution::energy_management_plan(&sol, &ctx).map_err(|e| RunError { code: "plan_failed".into(), message: e.to_string() })?;
    let h = &core.fitness_history;
    let diagnostics = serde_json::json!({
        "engine": "eos-genetic",
        "version": env!("CARGO_PKG_VERSION"),
        "seed": cfg.genetic.seed,
        "individuals": cfg.genetic.individuals,
        "generations": cfg.genetic.generations,
        "interval_sec": cfg.genetic.interval_sec,
        "horizon_hours": cfg.genetic.horizon_hours,
        "threads": cfg.threads,
        "numeric_profile": {"dot": numeric.dot.name(), "interp_fma": numeric.interp_fma},
        "evaluations": core.evaluations,
        "eval_seconds": core.eval_seconds,
        "best_fitness": h.local_final_fitness,
        "start_datetime": cfg.start_datetime.to_rfc3339(),
        "terminal_value_mode": core.terminal_value.mode,
    });
    Ok(RunOutput { optimize, plan, solution, run_ms, diagnostics })
}
