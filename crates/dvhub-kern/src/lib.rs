//! `dvhub-kern` – Schale um dvhub-control: Regeltakt, Befehle, Not-Halt-Verdrahtung, control_state.json (eigene Crate, weil dvhub-control rein bleibt: kein tokio, keine I/O).
//!
//! **Besitz: `dvhub-kern`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
//! Moduldatei steht für eine Node-Datei @84694cce, damit kein Paket `lib.rs` oder `Cargo.toml` eines anderen
//! anfassen muss. Neue externe Abhängigkeiten nur in Absprache mit `dvhub`.
//!
//! Andocken an das Gerüst (`dvhub serve`, Crate `dvhub`):
//! * [`routes`] – die HTTP-Routen dieses Pakets (Pfad/Methode/Auth wie `schema/routes.json`). Routen
//!   aus `schema/routes.json`, die noch kein Paket liefert, beantwortet das Gerüst mit 501 `not_yet_ported`.
//! * [`services`] – die Dienste dieses Pakets (Start-Phase und Stopp-Stufe siehe `dvhub_core::service`).
//! * Ports, die dieses Paket anbietet, setzt es in [`services`] bzw. im eigenen Dienst-Start in `ctx.ports` ein.
//!
//! | Modul | Node-Vorlage |
//! |---|---|
//! | [`regeltakt`] | `schedule-runtime.js + schedule-eval.js (createScheduleEvaluator: Takt, Keepalive 2716, applyControlTarget-Kette)` |
//! | [`commands`] | `runtime-commands.js, services/control-commands.js` |
//! | [`control_snapshot`] | `services/control-snapshot.js` |
//! | [`curtailment_test`] | `services/curtailment-test.js` |
//! | [`control_state_io`] | `control-state-io.js` |
//! | [`read_only_guard`] | `read-only-guard.js` |
//! | [`emergency_stop`] | `services/emergency-stop/policy.js (Verdrahtung; Regeln in dvhub-control::not_halt)` |
//! | [`routes`] | `routes-api.js (/api/schedule/*, /api/control/*, /api/battery/* außer grid-share, /api/curtailment/*)` |
//! | [`rule_store`] | `services/optimizer/rule-store.js (schedule-rules.json)` |
//! | [`service`] | `schedule-eval.js start()/stop() (Takt, 1-s-Ticks), Bus-Befehle` |

pub mod commands;
pub mod control_snapshot;
pub mod control_state_io;
pub mod curtailment_test;
pub mod dv_flag;
pub mod dv_luox;
pub mod emergency_stop;
mod halt_grid_setpoint;
mod halt_inverter;
pub mod halt_retry;
pub mod read_only_guard;
pub mod regeltakt;
pub mod register_io;
pub mod routes;
pub mod rule_store;
pub mod service;
pub mod write_verify;
pub mod zero_feed_in;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P02";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("regeltakt", "schedule-runtime.js + schedule-eval.js (createScheduleEvaluator: Takt, Keepalive 2716, applyControlTarget-Kette)"),
    ("commands", "runtime-commands.js, services/control-commands.js"),
    ("control_snapshot", "services/control-snapshot.js"),
    ("curtailment_test", "services/curtailment-test.js"),
    ("control_state_io", "control-state-io.js"),
    ("read_only_guard", "read-only-guard.js"),
    ("emergency_stop", "services/emergency-stop/policy.js (Verdrahtung; Regeln in dvhub-control::not_halt)"),
    ("routes", "routes-api.js (/api/schedule/*, /api/control/*, /api/battery/* außer grid-share, /api/curtailment/*)"),
];

/// HTTP-Routen dieses Pakets (Zustandsänderungen gehen über den Bus an [`service::Scheduler`]).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    routes::all()
}

/// Dienste dieses Pakets: Vorlauf (`schedulerState`, muss als allererster Dienst starten) und Regeltakt (`scheduler`).
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let s = Arc::new(service::Scheduler::default());
    vec![Arc::new(service::SchedulerState(s.clone())), s]
}
