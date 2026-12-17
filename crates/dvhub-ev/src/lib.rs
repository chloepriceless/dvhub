//! `dvhub-ev` – E-Auto-Planung.
//!
//! **Besitz: `dvhub-ev`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`cars`] | neu in 1.1: weitere Autos (`optimizer.evCars`) |
//! | [`ev_arrival`] | `services/optimizer/ev-arrival.js` |
//! | [`ev_departure`] | `services/optimizer/ev-departure.js` |
//! | [`ev_registration`] | `services/optimizer/ev-registration.js` |
//! | [`ev_soc`] | `services/optimizer/ev-soc.js` |
//! | [`ev_targets`] | `services/optimizer/ev-targets.js` |
//! | [`ev_watch`] | `services/optimizer/ev-watch.js` |
//! | [`eos_evcc_bridge`] | `services/optimizer/eos-evcc-bridge.js` |
//! | [`routes`] | `routes-api.js (/api/ev*)`, `services/control-commands.js#applyEvConfigPatch` |
//! | [`service`] | `server.js` (Wache, Merker, Max-Stopp-Ladestand, Brücken-Platz) |
//! | [`sources`] | Lesesicht auf den Node-`ctx` |
//! | [`jsx`] | JS-Helfer |

pub mod cars;
pub mod eos_evcc_bridge;
pub mod ev_arrival;
pub mod ev_departure;
pub mod ev_registration;
pub mod ev_soc;
pub mod ev_targets;
pub mod ev_watch;
pub mod jsx;
pub mod routes;
pub mod service;
pub mod sources;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P10";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("ev_arrival", "services/optimizer/ev-arrival.js"),
    ("ev_departure", "services/optimizer/ev-departure.js"),
    ("ev_registration", "services/optimizer/ev-registration.js"),
    ("ev_soc", "services/optimizer/ev-soc.js"),
    ("ev_targets", "services/optimizer/ev-targets.js"),
    ("ev_watch", "services/optimizer/ev-watch.js"),
    ("eos_evcc_bridge", "services/optimizer/eos-evcc-bridge.js"),
    ("routes", "routes-api.js (/api/ev*)"),
];

/// HTTP-Routen dieses Pakets: `/api/ev`, `/api/ev/preview`, `/api/ev/override` ([`routes::all`]).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    routes::all()
}

/// Dienste dieses Pakets: die E-Auto-Wache (60-s-Takt) und die EOS-evcc-Brücke (30 s). Meldet die gemeinsame Laufzeit an und setzt den Port
/// `ev_plan` (`EvPlanInput` für `dvhub-optimizer`).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let rt = service::runtime_for(ctx);
    service::register(ctx, Arc::clone(&rt));
    ctx.ports.ev_plan.install(Arc::new(service::EvPlan { ctx: ctx.clone(), rt: Arc::clone(&rt) }));
    // EOS-evcc-Brücke (Node `ctx.eosEvccBridge`): Routen über `rt.bridge`, Wallbox/Not-Halt über `ctx.ports.evcc_bridge`.
    let bridge = service::build_bridge(ctx, &rt);
    // Not-Halt-Stopp nur über `halt_release::run_once` (`service::CtxEvccBridge`).
    let extras = service::ExtraBridges::new(ctx.clone(), Arc::clone(&rt));
    *rt.extras.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&extras));
    rt.set_bridge(Some(Arc::new(service::FirstCarView { bridge: bridge.clone(), extras: Arc::clone(&extras) })));
    ctx.ports.evcc_bridge.install(Arc::new(service::CtxEvccBridge {
        ctx: ctx.clone(),
        bridge: bridge.clone(),
        extras: Arc::clone(&extras),
    }));
    *rt.evcc_bridge.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(bridge);
    // Weitere Autos samt gespeichertem Eigentum sofort, nicht erst im ersten Takt: ein Not-Halt gleich nach dem Start muss
    // auch deren Ladung beenden.
    extras.sync();
    vec![service::EvService::new(rt)]
}
