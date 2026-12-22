//! `dvhub-iface` – DV-Server, LUOX-DV, Marktautomatik, EEBUS.
//!
//! **Besitz: `dvhub-iface`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`modbus_server`] | `modbus-server.js` |
//! | [`dv_interface_luox`] | `dv-interface-luox.js` |
//! | [`dv_profile_check`] | `dv-profile-check.js` |
//! | [`small_market_automation`] | `small-market-automation.js` |
//! | [`market_automation_builder`] | `market-automation-builder.js` |
//! | [`market_service`] | `server.js` (Börsenautomatik verdrahten), `routes-api.js` 9172–9260, `services/mobile-link/automation-view.js` |
//! | [`milp`] | `milp-optimizer.js` |
//! | [`sun_times`] | `sun-times-compute.js`, `sun-times-cache.js`, `server.js` `getSunTimesCacheForPlanning` |
//! | [`is_day`] | `server.js` `ctx.getIsDay` (Tag/Nacht-Scheibe `isDay`) |
//! | [`eebus`] | `services/eebus/index.js` |
//! | [`eebus_limit_state`] | `services/eebus/limit-state.js` |
//! | [`eebus_prozess`] | `services/eebus/index.js` (Prozess, Zeitgeber, `--gen-cert`) |
//! | [`eebus_protocol`] | `eebus/go/PROTOKOLL.md` |
//! | [`routes`] | `routes-api.js (/api/eebus/*, /dv/control-value)` |

pub mod dv_dienst;
pub mod dv_interface_luox;
pub mod dv_profile_check;
pub mod eebus;
pub mod eebus_anschluss;
pub mod eebus_limit_state;
pub mod eebus_protocol;
pub mod eebus_prozess;
pub mod eebus_routes;
pub mod is_day;
pub mod market_automation_builder;
pub mod market_service;
pub mod milp;
pub mod modbus_server;
pub mod mqtt_tunnel_port;
pub mod routes;
pub mod small_market_automation;
pub mod sun_times;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P18";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("modbus_server", "modbus-server.js"),
    ("dv_interface_luox", "dv-interface-luox.js"),
    ("dv_profile_check", "dv-profile-check.js"),
    ("small_market_automation", "small-market-automation.js"),
    ("market_automation_builder", "market-automation-builder.js"),
    ("milp", "milp-optimizer.js"),
    ("sun_times", "sun-times-compute.js"),
    ("is_day", "server.js (getIsDay)"),
    ("eebus", "services/eebus/index.js"),
    ("eebus_limit_state", "services/eebus/limit-state.js"),
    ("eebus_protocol", "eebus/go/PROTOKOLL.md"),
    ("routes", "routes-api.js (/api/eebus/*, /dv/control-value)"),
];

/// HTTP-Routen dieses Pakets: `/api/eebus/*` und `/dv/control-value` (`eebus_routes`).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    eebus_routes::routes()
}

/// Dienste dieses Pakets: kleine Börsenautomatik (setzt `ctx.ports.market_automation`, Postfach `sma`), EEBUS
/// (setzt `ctx.ports.eebus`, Postfach `eebus`), Tag/Nacht-Scheibe `isDay` und der DV-Modbus-Server. Außerdem setzt
/// dieses Paket den MQTT-Tunnel-Port (`ctx.ports.mqtt_tunnel`, [`mqtt_tunnel_port::IoMqttTunnel`]) ein – Nutzer `dvhub-forecast`
/// (`mqtt_weather`).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    ctx.ports.mqtt_tunnel.install(Arc::new(mqtt_tunnel_port::IoMqttTunnel));
    vec![
        Arc::new(market_service::SmaService::default()),
        Arc::new(eebus_anschluss::EebusDienst::default()),
        Arc::new(is_day::IsDayDienst::default()),
        Arc::new(dv_dienst::DvDienst::default()),
    ]
}
