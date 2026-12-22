//! `dvhub-sungrow` – Schreib- und Regelseite, zweiter WR, Wächter.
//!
//! **Besitz: `dvhub-sungrow`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`sungrow`] | `services/inverter/sungrow.js` |
//! | [`sungrow_second`] | `services/inverter/sungrow-second.js` |
//! | [`forced_guard`] | `services/inverter/sungrow-forced-guard.js` |
//! | [`soc_guard`] | `services/inverter/sungrow-soc-guard.js` |
//! | [`modbus_health`] | `services/inverter/modbus-health.js` |
//! | [`forced_scripts`] | `scripts/sungrow-forced-release.mjs, scripts/sungrow-forced-watchdog.mjs` |
//! | [`routes`] | `routes-api.js (/api/sungrow/*)` |
//! | [`planning`] | `services/multi-gx/planning.js` (Sungrow-Zweig), `services/energy-balance-battery.js` |
//! | [`service`] | `schedule-eval.js` (Sungrow-EMS anlegen, Takt), `server.js` (Beenden), `control-commands.js` (Not-Halt) |
//! | [`victron_host`] | `services/wallbox/victron-host.js` (`victronWallboxBlocked`) |

// Wie JS: `!(x > 0)` ist auch für NaN wahr – die Node-Vorlage nutzt das durchgehend.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

pub mod forced_guard;
pub mod forced_scripts;
pub mod log;
pub mod modbus_health;
pub mod planning;
pub mod routes;
pub mod service;
pub mod soc_guard;
pub mod sungrow;
pub mod sungrow_second;
pub mod victron_host;
pub mod write_day_mirror;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P07";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("sungrow", "services/inverter/sungrow.js"),
    ("sungrow_second", "services/inverter/sungrow-second.js"),
    ("forced_guard", "services/inverter/sungrow-forced-guard.js"),
    ("soc_guard", "services/inverter/sungrow-soc-guard.js"),
    ("modbus_health", "services/inverter/modbus-health.js"),
    ("forced_scripts", "scripts/sungrow-forced-release.mjs, scripts/sungrow-forced-watchdog.mjs"),
    ("routes", "routes-api.js (/api/sungrow/*)"),
];

/// HTTP-Routen dieses Pakets (`POST /api/sungrow/release`).
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes(ctx)
}

/// Dienste dieses Pakets: der Sungrow-EMS-Aktuator (Master + Slave, eigener Takt, Not-Halt und Beenden über den
/// Port `ctx.ports.battery`, siehe [`service`]). Muss nach `dvhub_actuators::services` starten (gleiche Phase,
/// Anmelde-Reihenfolge in `serve.rs`), weil er dessen Port-Anbieter einhüllt.
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![Arc::new(service::SungrowService::default())]
}
