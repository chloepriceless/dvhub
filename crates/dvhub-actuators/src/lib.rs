//! `dvhub-actuators` – ein Kern, 13 Hersteller-Aktoren, Host, Abregelung.
//!
//! **Besitz: `dvhub-actuators`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`alphaess_smile`] | `services/inverter/actuators/alphaess-smile.js` |
//! | [`battery_core`] | `services/inverter/actuators/battery-core.js` |
//! | [`battery_words`] | `services/inverter/actuators/battery-words.js` |
//! | [`deye_hp3`] | `services/inverter/actuators/deye-hp3.js` |
//! | [`deye_lp1`] | `services/inverter/actuators/deye-lp1.js` |
//! | [`deye_lv`] | `services/inverter/actuators/deye-lv.js` |
//! | [`foxess_h1`] | nur Rust (FoxESS Remote-Control, keine Node-Vorlage) |
//! | [`goodwe_et`] | `services/inverter/actuators/goodwe-et.js` |
//! | [`growatt_sph`] | `services/inverter/actuators/growatt-sph.js` |
//! | [`huawei_sun2000`] | `services/inverter/actuators/huawei-sun2000.js` |
//! | [`lg_ess_http`] | neu in 1.1 (kein Node-Vorbild): LG ESS Home über HTTPS (Backup-SoC), Treibervertrag A |
//! | [`registry_actuators`] | `services/inverter/actuators/index.js` |
//! | [`kostal_plenticore`] | `services/inverter/actuators/kostal-plenticore.js` |
//! | [`sma_speedwire`] | – (1.1-eigen, SMA-Modbuslisten SBS/STP-SE, 21.12.2026) |
//! | [`sofar`] | `services/inverter/actuators/sofar.js` |
//! | [`solaredge_storedge`] | `services/inverter/actuators/solaredge-storedge.js` |
//! | [`solax_g4`] | `services/inverter/actuators/solax-g4.js` |
//! | [`solis`] | `services/inverter/actuators/solis.js` |
//! | [`host`] | `services/inverter/battery-actuator-host.js` |
//! | [`battery_actuators`] | `services/inverter/battery-actuators.js` |
//! | [`curtailment_calibration`] | `services/curtailment/calibration.js` |
//! | [`curtailment`] | `services/curtailment/index.js` (reine Teile) |
//! | [`curtailment_service`] | `services/curtailment/index.js` (Dienst, Datenbank) |
//! | [`curtailment_routes`] | `routes-api.js:8508/8536` (`/api/curtailment/*`) |
//! | [`curtailment_solar_position`] | `services/curtailment/solar-position.js` |

pub mod a_util;
pub mod alphaess_smile;
pub mod battery_actuators;
pub mod battery_core;
pub mod battery_words;
pub mod curtailment;
pub mod curtailment_calibration;
pub mod curtailment_routes;
pub mod curtailment_service;
pub mod curtailment_solar_position;
pub mod deye_hp3;
pub mod deye_lp1;
pub mod deye_lv;
pub mod ems;
pub mod foxess_h1;
pub mod goodwe_et;
pub mod growatt_sph;
pub mod host;
pub mod huawei_sun2000;
pub mod identify;
pub mod js;
pub mod kostal_plenticore;
pub mod lg_ess_http;
pub mod p_util;
pub mod registry_actuators;
pub mod sma_speedwire;
pub mod sofar;
pub mod solaredge_storedge;
pub mod solax_g4;
pub mod solis;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P06";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("alphaess_smile", "services/inverter/actuators/alphaess-smile.js"),
    ("battery_core", "services/inverter/actuators/battery-core.js"),
    ("battery_words", "services/inverter/actuators/battery-words.js"),
    ("deye_hp3", "services/inverter/actuators/deye-hp3.js"),
    ("deye_lp1", "services/inverter/actuators/deye-lp1.js"),
    ("deye_lv", "services/inverter/actuators/deye-lv.js"),
    ("goodwe_et", "services/inverter/actuators/goodwe-et.js"),
    ("growatt_sph", "services/inverter/actuators/growatt-sph.js"),
    ("huawei_sun2000", "services/inverter/actuators/huawei-sun2000.js"),
    ("registry_actuators", "services/inverter/actuators/index.js"),
    ("kostal_plenticore", "services/inverter/actuators/kostal-plenticore.js"),
    ("sofar", "services/inverter/actuators/sofar.js"),
    ("solaredge_storedge", "services/inverter/actuators/solaredge-storedge.js"),
    ("solax_g4", "services/inverter/actuators/solax-g4.js"),
    ("solis", "services/inverter/actuators/solis.js"),
    ("host", "services/inverter/battery-actuator-host.js"),
    ("battery_actuators", "services/inverter/battery-actuators.js"),
    ("curtailment_calibration", "services/curtailment/calibration.js"),
    ("curtailment", "services/curtailment/index.js"),
    ("curtailment_service", "services/curtailment/index.js"),
    ("curtailment_routes", "routes-api.js"),
    ("curtailment_solar_position", "services/curtailment/solar-position.js"),
];

/// HTTP-Routen dieses Pakets: `/api/curtailment/{preview,recalibrate}` (Koordinator 08.12., Schema seit 0936dea;
/// ohne Dienst 503 wie Node, siehe `curtailment_routes`).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    curtailment_routes::routes()
}

/// Dienste dieses Pakets: der Rahmen der Akku-Aktuatoren (setzt `ctx.ports.battery`) und die Abregelungs-Kalibrierung
/// (Bus-Ziel `curtailment`).
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![Arc::new(host::BatteryActuatorService::default()), Arc::new(curtailment_service::CurtailmentServiceRunner::default())]
}
