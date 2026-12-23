//! `dvhub-optimizer` – PLAN-EOS – DVhub-Seite des Optimierers, interner Planer, Plan → Regeln.
//!
//! (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
//! Moduldatei steht für eine Node-Datei @84694cce, damit kein Paket `lib.rs` oder `Cargo.toml` eines anderen
//! anfassen muss. Neue externe Abhängigkeiten nur über einen Wunsch an das Gerüst (`.planning/pakete/WUNSCH-P09-<n>.md`).
//!
//! Andocken an das Gerüst (`dvhub serve`, Crate `dvhub`):
//! * [`routes`] – die HTTP-Routen dieses Pakets (Pfad/Methode/Auth wie `schema/routes.json`). Routen
//!   aus `schema/routes.json`, die noch kein Paket liefert, beantwortet das Gerüst mit 501 `not_yet_ported`.
//! * [`services`] – die Dienste dieses Pakets (Start-Phase und Stopp-Stufe siehe `dvhub_core::service`).
//! * Ports, die dieses Paket anbietet, setzt es in [`services`] bzw. im eigenen Dienst-Start in `ctx.ports` ein.
//!
//! | Modul | Node-Vorlage |
//! |---|---|
//! | [`battery_model`] | `services/optimizer/battery-model.js` |
//! | [`confidence_gate`] | `services/optimizer/confidence-gate.js` |
//! | [`cost_model`] | `services/optimizer/cost-model.js` |
//! | [`eos_adapter`] | `services/optimizer/eos-adapter.js` |
//! | [`eos_capabilities`] | `services/optimizer/eos-capabilities.js` |
//! | [`eos_config_sync`] | `services/optimizer/eos-config-sync.js` |
//! | [`eos_device_bridge`] | `services/optimizer/eos-device-bridge.js` |
//! | [`eos_devices`] | `services/optimizer/eos-devices.js` |
//! | [`eos_first_plan`] | `services/optimizer/eos-first-plan.js` |
//! | [`eos_forecast_bridge`] | `services/optimizer/eos-forecast-bridge.js` |
//! | [`eos_horizon_hint`] | `services/optimizer/eos-horizon-hint.js` |
//! | [`eos_monitor`] | `services/optimizer/eos-monitor.js` |
//! | [`eos_ohmrakel`] | `services/optimizer/eos-ohmrakel.js` |
//! | [`eos_remote_debug`] | `routes-api.js:7329–7345` (`GET /api/eos/remote/debug`, `ctx.eosRemote.fetchDebugBundle`) |
//! | [`eos_remote_profile`] | `services/optimizer/eos-remote-profile.js` |
//! | [`eos_restart`] | `services/optimizer/eos-restarter.js` (`POST /api/eos/restart`, prozess-intern) |
//! | [`eos_restart_request`] | `routes-api.js:7250–7254` (`GET /api/eos/restart-request`, `ctx.eosRestarter.helperPoll`) |
//! | [`eos_solution_ready`] | `routes-api.js:7259–7266` (`POST /api/eos/solution-ready`, `ctx.eosMonitor.notifySolutionReady`) |
//! | [`eos_replan_after_save`] | `services/optimizer/eos-replan-after-save.js` |
//! | [`eos_replan_triggers`] | `services/optimizer/eos-replan-triggers.js` |
//! | [`eos_reserve_status`] | `services/optimizer/eos-reserve-status.js` |
//! | [`eos_run_hint`] | `services/optimizer/eos-run-hint.js` |
//! | [`eos_run_trigger`] | `services/optimizer/eos-run-trigger.js` |
//! | [`forecast_normalizer`] | `services/optimizer/forecast-normalizer.js` |
//! | [`heuristic_optimizer`] | `services/optimizer/heuristic-optimizer.js` |
//! | [`internal_planner`] | `services/optimizer/index.js` (`runOptimization` Schritte 2–7, `estimateNetCost`, `applyDvForecastLogic`), `mispel-tracker.js` |
//! | [`optimizer`] | `services/optimizer/index.js` |
//! | [`milp_battery_optimizer`] | `services/optimizer/milp-battery-optimizer.js` |
//! | [`multi_day`] | `services/optimizer/multi-day.js` |
//! | [`plan_age`] | `services/optimizer/plan-age.js` |
//! | [`rule_store`] | `services/optimizer/rule-store.js` |
//! | [`schedule_builder`] | `services/optimizer/schedule-builder.js` |
//! | [`terminal_value`] | `services/optimizer/terminal-value.js` |
//! | [`eos_service`] | Dienst-Takt: `index.js` `runOptimization`/`startTimers`, server.js EOS-Start, Brücke `start`/`prepareRun`/`socForRun` |
//! | [`genetic_engine`] | Rust-GENETIC im Prozess (Fassade `dvhub-optimize` aus `eos-genetic`, Uhr des Dienstes) |
//! | [`ohm_kernel`] | OHMRAKEL42-Kern im Prozess (Crate `eos-ohmrakel`, statt Python-EOS) |
//! | [`jsv`] | JS-Semantik-Helfer |
//! | [`optimizer_plan`] | `services/optimizer-plan.js` |
//! | [`milp_optimizer`] | `milp-optimizer.js` |
//! | [`routes`] | `routes-api.js (/api/eos/*, /api/optimizer/*, /api/integration/eos*, /api/integrations/dveos)` |

// Die Fernrouten-Module (`eos_remote_debug`, `eos_restart`, `eos_restart_request`, `eos_solution_ready`) müssen
// bedingungslos — ohne `#[cfg(...)]` — deklariert bleiben: die Integrationstests (tests/eos_fern_routen.rs)
// importieren ihre Symbole (`EnginePort`, `EosRestart`, `set_restart_ctl`, `is_installed`, …) direkt aus dem
// Crate-Root; eine Bedingung ließe sie im Test-Build als E0432/E0433 „unresolved import“ erscheinen.
pub mod battery_model;
pub mod confidence_gate;
pub mod cost_model;
pub mod eos_adapter;
pub mod eos_capabilities;
pub mod eos_config_sync;
pub mod eos_device_bridge;
pub mod eos_devices;
pub mod eos_first_plan;
pub mod eos_forecast_bridge;
pub mod eos_horizon_hint;
pub mod eos_monitor;
pub mod eos_ohmrakel;
pub mod eos_push;
pub mod eos_remote_debug;
pub mod eos_remote_profile;
pub mod eos_replan_after_save;
pub mod eos_replan_triggers;
pub mod eos_reserve_status;
pub mod eos_restart;
pub mod eos_restart_request;
pub mod eos_run;
pub mod eos_run_hint;
pub mod eos_run_trigger;
pub mod eos_service;
pub mod eos_solution_ready;
pub mod forecast_normalizer;
pub mod genetic_engine;
pub mod heuristic_optimizer;
pub mod internal_planner;
pub mod jsdate;
pub mod jsv;
pub mod milp_battery_optimizer;
pub mod milp_optimizer;
pub mod multi_day;
pub mod ohm_engine;
pub mod ohm_kernel;
pub mod optimizer;
pub mod optimizer_plan;
pub mod plan_age;
pub mod plan_thread;
pub mod routes;
pub mod rule_store;
pub mod schedule_builder;
pub mod terminal_value;
pub mod tz;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket (Q10 device-plan-bruecke).
pub const PACKAGE: &str = "P09";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("battery_model", "services/optimizer/battery-model.js"),
    ("confidence_gate", "services/optimizer/confidence-gate.js"),
    ("cost_model", "services/optimizer/cost-model.js"),
    ("eos_adapter", "services/optimizer/eos-adapter.js"),
    ("eos_capabilities", "services/optimizer/eos-capabilities.js"),
    ("eos_config_sync", "services/optimizer/eos-config-sync.js"),
    ("eos_device_bridge", "services/optimizer/eos-device-bridge.js"),
    ("eos_devices", "services/optimizer/eos-devices.js"),
    ("eos_first_plan", "services/optimizer/eos-first-plan.js"),
    ("eos_forecast_bridge", "services/optimizer/eos-forecast-bridge.js"),
    ("eos_horizon_hint", "services/optimizer/eos-horizon-hint.js"),
    ("eos_monitor", "services/optimizer/eos-monitor.js"),
    ("eos_ohmrakel", "services/optimizer/eos-ohmrakel.js"),
    ("eos_remote_profile", "services/optimizer/eos-remote-profile.js"),
    ("eos_replan_after_save", "services/optimizer/eos-replan-after-save.js"),
    ("eos_replan_triggers", "services/optimizer/eos-replan-triggers.js"),
    ("eos_reserve_status", "services/optimizer/eos-reserve-status.js"),
    ("eos_restart", "services/optimizer/eos-restarter.js"),
    ("eos_run_hint", "services/optimizer/eos-run-hint.js"),
    ("eos_run_trigger", "services/optimizer/eos-run-trigger.js"),
    ("forecast_normalizer", "services/optimizer/forecast-normalizer.js"),
    ("heuristic_optimizer", "services/optimizer/heuristic-optimizer.js"),
    ("optimizer", "services/optimizer/index.js"),
    ("milp_battery_optimizer", "services/optimizer/milp-battery-optimizer.js"),
    ("multi_day", "services/optimizer/multi-day.js"),
    ("plan_age", "services/optimizer/plan-age.js"),
    ("rule_store", "services/optimizer/rule-store.js"),
    ("schedule_builder", "services/optimizer/schedule-builder.js"),
    ("terminal_value", "services/optimizer/terminal-value.js"),
    ("optimizer_plan", "services/optimizer-plan.js"),
    ("milp_optimizer", "milp-optimizer.js"),
    ("routes", "routes-api.js (/api/eos/*, /api/optimizer/*, /api/integration/eos*, /api/integrations/dveos)"),
];

/// HTTP-Routen dieses Pakets ([`routes::all`], 19 laut `schema/routes.json`).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    routes::all()
}

/// Dienste dieses Pakets: der Optimierer-Dienst (Bus-Ziel `optimizer`, Port `EosReplan`) und die EOS-Geräte-Brücke
/// (eigener 30-s-Takt, Port `device_bridge`, Node server.js `eos-device-bridge.js` `start`).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let svc = Arc::new(optimizer::OptimizerService::new());
    // Planbare Geräte (Fristen) und Heizstab-Reservierung für die Prognose-Brücke.
    ctx.ports.appliances.install(Arc::new(eos_devices::OptimizerAppliances { ctx: ctx.clone() }));
    // Die Routen finden den Dienst über den Datenordner (Node `ctx.optimizerService`).
    routes::register(ctx, svc.clone());
    // A-P09-5 / A-P09-35 (Nachbesserung 10.12.): 1.1 hat keinen Fernrechendienst (`eos-remote.js` fehlt) —
    // hier wird der Diagnosepaket-Port für `GET /api/eos/remote/debug` ausdrücklich abgemeldet (explizit
    // `None`), damit die Route auch nach einer vorherigen Port-Setzung wieder 404 `eos_remote_off` wie Node
    // routes-api.js:7331 (`if (!ctx.eosRemote?.fetchDebugBundle) …`) antwortet.
    eos_remote_debug::set_debug_bundle_port(ctx.paths.data_dir.clone(), None);
    // A-P09-6 (Node routes-api.js:6059–6075, eos-restarter.js): Neustart-Baustein für `POST /api/eos/restart`
    // gegen den prozess-internen Optimierer; ohne Dienst-Takt bleibt der 503-Zweig `eos_restart_unavailable`.
    eos_restart::install_default(ctx);
    // A-P09-8 (Node routes-api.js:7259–7266): Lösungs-Melde-Baustein für `POST /api/eos/solution-ready` (die
    // Lösungs-Prüfung des prozess-internen EOS); ohne Dienst-Takt bleibt der 503-Zweig `eos_monitor_unavailable`.
    eos_solution_ready::install_default(ctx);
    // Die Geräte-Brücke liest die Lösung aus dem Optimierer-Store (Node `server.js:2241`
    // `getSolution: () => ctx.eosMonitor.latestSolution()`); `services()` teilt den Store, so wie Node den
    // gemeinsamen Kontext zwischen Optimierer und Geräte-Brücke nutzt. Zusätzlich (Q10/H1, A-P09-26) den
    // Geräte-Plan-Store teilen: die Brücke schreibt je Takt hinein, `EosService::mirror` schreibt ihn als
    // `devicePlan` in die `optimizer`-Scheibe (liest der Mobile-Publisher), auch wenn der Optimierer die Scheibe hält.
    // Zusätzlich (M1, A-P09-26) den Zähler-Store teilen: `track_cycle` schreibt `applianceCyclesToday` hinein,
    // `EosService::push` legt ihn in den Push-Zustand, den `eos_push::push_once` liest — wie Node ein
    // einziges `state`-Objekt teilt. Zusätzlich (N1, A-P09-26) den Store der Tagesenergie je Heizstab:
    // `track_heater_energy` schreibt `heaterEnergyToday` hinein, `EosService::push` legt ihn in den Push-Zustand,
    // `eos_push.rs:409` liest ihn als `deliveredToday` der Heizstab-Reservierung.
    let bridge = eos_device_bridge::DeviceBridgeService::with_all_stores_and_heater_energy(
        svc.latest_solution.clone(),
        svc.device_plan.clone(),
        svc.appliance_cycles.clone(),
        svc.heater_energy.clone(),
    );
    vec![Arc::new(rule_store::PlanRulesRestore), Arc::new(optimizer::OptimizerHandle(svc)), Arc::new(bridge)]
}
