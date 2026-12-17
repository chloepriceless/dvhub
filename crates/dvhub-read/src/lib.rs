//! `dvhub-read` – Dienste über dvhub-io/dvhub-drivers: Poller-Takt, MQTT-Hub und -Broker, GX-Geräte, Alarme, Discovery, VRM-Site, Netzspannung, Eingabe-Push, Telemetrie-Takt (eigene Crate, weil dvhub-io/-drivers unter dvhub-core liegen: core → gate → drivers → io).
//!
//! **Besitz: `dvhub-read`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`poller_service`] | `polling.js (Dienst, Takt, Rückstau)` |
//! | [`transport`] | `transport-modbus.js, transport-mqtt.js (Initialisierung initTransport)` |
//! | [`mqtt_hub`] | `services/mqtt/index.js` |
//! | [`topic_observer`] | `services/mqtt/topic-observer.js` |
//! | [`mqtt_broker`] | `services/mqtt/index.js (eingebetteter Broker 127.0.0.1:1883, BAUPLAN A14)` |
//! | [`victron_gx_devices`] | `services/victron-gx/devices.js` |
//! | [`victron_alarms`] | `victron-alarms.js` |
//! | [`system_discovery`] | `system-discovery.js` |
//! | [`vrm_site`] | `vrm-site.js` |
//! | [`grid_voltage`] | `services/grid-voltage.js` |
//! | [`input_push`] | `services/input-push.js` |
//! | [`energy_balance_battery`] | `services/energy-balance-battery.js` |
//! | [`telemetry_runtime`] | `telemetry-runtime.js` |
//! | [`routes`] | `routes-api.js (/api/victron/*, /api/telemetry/*)` |
//! | [`crosscheck_client`] | `services/mqtt-crosscheck.js (MQTT-Client mit TLS; Vergleich in dvhub-watch, dvhub-watch)` |
//! | [`meter_scan`] | `routes-api.js (/api/meter/scan)` |
//! | [`register_read`] | `deps.read`/`scanTransport.mbRequest` (Port `RegisterRead`), `transport.dropConnections` |

pub mod crosscheck_client;
pub mod energy_balance_battery;
pub mod grid_voltage;
pub mod input_push;
pub mod meter_scan;
pub mod mqtt_broker;
pub mod mqtt_hub;
pub mod poller_service;
pub mod register_read;
pub mod routes;
pub mod system_discovery;
pub mod telemetry_runtime;
pub mod topic_observer;
pub mod transport;
pub mod victron_alarms;
pub mod victron_gx_devices;
pub mod vrm_site;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P05";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("poller_service", "polling.js (Dienst, Takt, Rückstau)"),
    ("transport", "transport-modbus.js, transport-mqtt.js (Initialisierung initTransport)"),
    ("mqtt_hub", "services/mqtt/index.js"),
    ("topic_observer", "services/mqtt/topic-observer.js"),
    ("mqtt_broker", "services/mqtt/index.js (eingebetteter Broker 127.0.0.1:1883, BAUPLAN A14)"),
    ("victron_gx_devices", "services/victron-gx/devices.js"),
    ("victron_alarms", "victron-alarms.js"),
    ("system_discovery", "system-discovery.js"),
    ("vrm_site", "vrm-site.js"),
    ("grid_voltage", "services/grid-voltage.js"),
    ("input_push", "services/input-push.js"),
    ("energy_balance_battery", "services/energy-balance-battery.js"),
    ("telemetry_runtime", "telemetry-runtime.js"),
    ("routes", "routes-api.js (/api/victron/*, /api/telemetry/*)"),
    ("crosscheck_client", "services/mqtt-crosscheck.js (MQTT-Client mit TLS; Vergleich in dvhub-watch, P03)"),
];

/// HTTP-Routen dieses Pakets.
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    let mut r = routes::routes(ctx);
    r.extend(meter_scan::routes(ctx));
    r
}

/// Dienste dieses Pakets: MQTT-Hub (eingebetteter Broker, Topic-Beobachter), der Poll-Dienst (Port `Telemetry`, MQTT-Transport, Scheiben `meter`/`victron`/`identityProbe`/
/// `gridVoltage`), der GX-Geräte-Dienst (teilt den Modbus-Lese-Griff des Poll-Dienstes) und der MQTT-Client der
/// Kreuzprobe (`mqttCrossCheck`; Anschluss an `dvhub-watch` über den Kern-Port `crosscheck_wire`).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let shared = victron_gx_devices::SharedReader::default();
    let mqtt = Arc::new(transport::MqttShared::default());
    vec![
        Arc::new(transport::MqttHubService::new(mqtt.clone())),
        Arc::new(poller_service::PollerService::with_mqtt(shared.clone(), mqtt)),
        Arc::new(victron_gx_devices::GxService::new(shared)),
        Arc::new(crosscheck_client::MqttCrossCheckService::from_port(ctx)),
    ]
}
