//! `dvhub-devices` – Wallboxen, OCPP, Geräte, Fahrzeuge.
//!
//! **Besitz: `dvhub-devices`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`wallbox_abl`] | `services/wallbox/abl.js` |
//! | [`wallbox_adapter_cache`] | `services/wallbox/adapter-cache.js` |
//! | [`wallbox_adapters`] | `services/wallbox/adapters.js` |
//! | [`wallbox_bender`] | `services/wallbox/bender.js` |
//! | [`wallbox_charger_status`] | `services/wallbox/charger-status.js` |
//! | [`wallbox_charx`] | `services/wallbox/charx.js` |
//! | [`wallbox_eebus_wallbox`] | `services/wallbox/eebus-wallbox.js` |
//! | [`wallbox_em2go`] | `services/wallbox/em2go.js` |
//! | [`wallbox_ev_charging`] | `services/wallbox/ev-charging.js` |
//! | [`wallbox_heidelberg`] | `services/wallbox/heidelberg.js` |
//! | [`wallbox_keba`] | `services/wallbox/keba.js` |
//! | [`wallbox_main_wallbox`] | `services/wallbox/main-wallbox.js` |
//! | [`wallbox_nexblue`] | `services/wallbox/nexblue.js` |
//! | [`wallbox_nrgkick`] | `services/wallbox/nrgkick.js` |
//! | [`ocpp_server`] | `services/wallbox/ocpp-server.js` |
//! | [`ocpp`] | `services/wallbox/ocpp.js` |
//! | [`wallbox_openwb`] | `services/wallbox/openwb.js` |
//! | [`wallbox_peblar`] | `services/wallbox/peblar.js` |
//! | [`wallbox_phoenix`] | `services/wallbox/phoenix.js` |
//! | [`wallbox_salia`] | `services/wallbox/salia.js` |
//! | [`wallbox_schneider`] | `services/wallbox/schneider.js` |
//! | [`wallbox_smartevse`] | `services/wallbox/smartevse.js` |
//! | [`wallbox_smartwb`] | `services/wallbox/smartwb.js` |
//! | [`wallbox_steps`] | `services/wallbox/steps.js` |
//! | [`wallbox_types`] | `services/wallbox/types.js` |
//! | [`wallbox_victron_host`] | `services/wallbox/victron-host.js` |
//! | [`wallbox_warp`] | `services/wallbox/warp.js` |
//! | [`wallbox_wattpilot`] | `services/wallbox/wattpilot.js` |
//! | [`bridge_io_port`] | `services/optimizer/eos-device-bridge.js` (I/O-Anteil als Port `device_bridge_io`) |
//! | [`device_actuator`] | `services/devices/actuator.js` |
//! | [`device_heater_load_reservation`] | `services/devices/heater-load-reservation.js` |
//! | [`devices`] | `services/devices/index.js` |
//! | [`device_modulating_heater`] | `services/devices/modulating-heater.js` |
//! | [`device_mypv_regulator`] | `services/devices/mypv-regulator.js` |
//! | [`device_mypv`] | `services/devices/mypv.js` |
//! | [`device_schedulable`] | `services/devices/schedulable.js` |
//! | [`managed_load`] | `managed-load.js` |
//! | [`vehicle_evcc`] | `services/vehicle-evcc/index.js` |
//! | [`vehicle_pull`] | `services/vehicle-pull/index.js` |
//! | [`teslamate`] | `services/mqtt/teslamate.js` |
//! | [`vehicle_mqtt`] | `services/mqtt/vehicle-mqtt.js` |
//! | [`evcc_integration`] | `evcc-integration.js` |
//! | [`routes`] | `routes-api.js (/api/devices/*, /api/vehicle-evcc/*, /api/ocpp/*)` |

pub mod bridge_io_port;
pub mod device_actuator;
pub mod device_heater_load_reservation;
pub mod device_modulating_heater;
pub mod device_mypv;
pub mod device_mypv_regulator;
pub mod device_schedulable;
pub mod devices;
pub mod devices_hub;
pub mod evcc_integration;
pub mod gate_raw;
pub mod managed_load;
pub mod ocpp;
pub mod ocpp_server;
pub mod routes;
pub mod spine;
pub mod teslamate;
pub mod vehicle_evcc;
pub mod vehicle_mqtt;
pub mod vehicle_pull;
pub mod wallbox_abl;
pub mod wallbox_adapter_cache;
pub mod wallbox_adapters;
pub mod wallbox_bender;
pub mod wallbox_bridge;
pub mod wallbox_charger_status;
pub mod wallbox_charx;
pub mod wallbox_ctx;
pub mod wallbox_eebus_wallbox;
pub mod wallbox_em2go;
pub mod wallbox_ev_charging;
pub mod wallbox_heidelberg;
pub mod wallbox_hub;
pub mod wallbox_io;
pub mod wallbox_keba;
pub mod wallbox_main_wallbox;
pub mod wallbox_mb;
pub mod wallbox_nexblue;
pub mod wallbox_nrgkick;
pub mod wallbox_openwb;
pub mod wallbox_peblar;
pub mod wallbox_phoenix;
pub mod wallbox_port;
pub mod wallbox_salia;
pub mod wallbox_schneider;
pub mod wallbox_smartevse;
pub mod wallbox_smartwb;
pub mod wallbox_steps;
pub mod wallbox_types;
pub mod wallbox_victron_host;
pub mod wallbox_warp;
pub mod wallbox_wattpilot;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P08";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("wallbox_abl", "services/wallbox/abl.js"),
    ("wallbox_adapter_cache", "services/wallbox/adapter-cache.js"),
    ("wallbox_adapters", "services/wallbox/adapters.js"),
    ("wallbox_bender", "services/wallbox/bender.js"),
    ("wallbox_charger_status", "services/wallbox/charger-status.js"),
    ("wallbox_charx", "services/wallbox/charx.js"),
    ("wallbox_eebus_wallbox", "services/wallbox/eebus-wallbox.js"),
    ("wallbox_em2go", "services/wallbox/em2go.js"),
    ("wallbox_ev_charging", "services/wallbox/ev-charging.js"),
    ("wallbox_heidelberg", "services/wallbox/heidelberg.js"),
    ("wallbox_keba", "services/wallbox/keba.js"),
    ("wallbox_main_wallbox", "services/wallbox/main-wallbox.js"),
    ("wallbox_nexblue", "services/wallbox/nexblue.js"),
    ("wallbox_nrgkick", "services/wallbox/nrgkick.js"),
    ("ocpp_server", "services/wallbox/ocpp-server.js"),
    ("ocpp", "services/wallbox/ocpp.js"),
    ("wallbox_openwb", "services/wallbox/openwb.js"),
    ("wallbox_peblar", "services/wallbox/peblar.js"),
    ("wallbox_phoenix", "services/wallbox/phoenix.js"),
    ("wallbox_salia", "services/wallbox/salia.js"),
    ("wallbox_schneider", "services/wallbox/schneider.js"),
    ("wallbox_smartevse", "services/wallbox/smartevse.js"),
    ("wallbox_smartwb", "services/wallbox/smartwb.js"),
    ("wallbox_steps", "services/wallbox/steps.js"),
    ("wallbox_types", "services/wallbox/types.js"),
    ("wallbox_victron_host", "services/wallbox/victron-host.js"),
    ("wallbox_warp", "services/wallbox/warp.js"),
    ("wallbox_wattpilot", "services/wallbox/wattpilot.js"),
    ("bridge_io_port", "services/optimizer/eos-device-bridge.js"),
    ("device_actuator", "services/devices/actuator.js"),
    ("device_heater_load_reservation", "services/devices/heater-load-reservation.js"),
    ("devices", "services/devices/index.js"),
    ("device_modulating_heater", "services/devices/modulating-heater.js"),
    ("device_mypv_regulator", "services/devices/mypv-regulator.js"),
    ("device_mypv", "services/devices/mypv.js"),
    ("device_schedulable", "services/devices/schedulable.js"),
    ("managed_load", "managed-load.js"),
    ("vehicle_evcc", "services/vehicle-evcc/index.js"),
    ("vehicle_pull", "services/vehicle-pull/index.js"),
    ("teslamate", "services/mqtt/teslamate.js"),
    ("vehicle_mqtt", "services/mqtt/vehicle-mqtt.js"),
    ("evcc_integration", "evcc-integration.js"),
    ("routes", "routes-api.js (/api/devices/*, /api/vehicle-evcc/*, /api/ocpp/*)"),
];

/// HTTP-Routen dieses Pakets ([`routes::routes`]).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes()
}

/// Dienste dieses Pakets: [`wallbox_hub::WallboxService`] (Wallbox, OCPP-Zentrale, evcc, `ctx.ports.wallbox`),
/// [`devices_hub::DevicesService`] (Geräte, my-PV-Regler, Fahrzeug-Quellen, TeslaMate; liest die Hauptwallbox)
/// und die [`bridge_io_port::DevicesBridgeIo`]-Umsetzung des Port-Slots `device_bridge_io` (I/O-Anteil der
/// EOS-Geräte-Brücke; `dvhub-optimizer` `eos_device_bridge` ohne Abhängigkeit an `dvhub-devices`).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let wallbox = Arc::new(wallbox_hub::WallboxService::default());
    let devices = Arc::new(devices_hub::DevicesService::new(Arc::clone(&wallbox)));
    // I/O-Port der EOS-Geräte-Brücke: der Aktor wird genau so erzeugt wie in `eos_device_bridge.rs`
    // (`CtxActuatorIo::new(ctx.clone(), None)`, Tor-Identität Loop::DeviceBridge; [DevicesBridgeIo::new]).
    ctx.ports
        .device_bridge_io
        .install(Arc::new(bridge_io_port::DevicesBridgeIo::new(ctx.clone())) as Arc<dyn dvhub_core::ports::DeviceBridgeIo>);
    vec![wallbox, devices]
}
