//! `dvhub-mobile` – Handy-App-Kopplung, Familie, MQTT-Ausgabe.
//!
//! **Besitz: `dvhub-mobile`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`link_agent`] | `services/mobile-link/agent.js` |
//! | [`automation_view`] | `services/mobile-link/automation-view.js` |
//! | [`link_client`] | `services/mobile-link/client.js` |
//! | [`crypto`] | `services/mobile-link/crypto.js` |
//! | [`integrations_view`] | `services/mobile-link/integrations-view.js` |
//! | [`permissions`] | `services/mobile-link/permissions.js` |
//! | [`qr`] | `services/mobile-link/qr.js` |
//! | [`relay_core`] | `services/mobile-link/relay-core.js` |
//! | [`ws`] | `server.js (WebSocket /api/mobile-link/ws)` |
//! | [`family`] | `services/family/index.js` |
//! | [`family_tile_meta`] | `services/family/tile-meta.js` |
//! | [`mqtt_publisher`] | `services/mqtt/publisher.js` |
//! | [`ha_discovery`] | `services/mqtt/ha-discovery.js` |
//! | [`command_subscriber`] | `services/mqtt/command-subscriber.js` |
//! | [`family_tiles`] | `services/mqtt/family-tiles.js` |
//! | [`mqtt_output`] | `server.js` (Start von Publisher, Befehls-Abo, Kacheln, HA-Discovery) |
//! | [`pickup_mirror`] | `services/control-snapshot.js` + `services/gate/pickup.js` (Kopie aus `dvhub-kern`) |
//! | [`app_services`] | Fassade zu fremden Diensten |
//! | [`routes`] | `routes-api.js (/api/mobile-link/*, /api/family/*, /family, /family.html)` |

pub mod app_services;
pub mod automation_view;
pub mod command_subscriber;
pub mod compact_status;
pub mod crypto;
pub mod family;
pub mod family_routes;
pub mod family_tile_meta;
pub mod family_tiles;
pub mod ha_discovery;
pub mod integrations_view;
pub mod jsdate;
pub mod link_agent;
pub mod link_client;
pub mod mqtt_output;
pub mod mqtt_publisher;
pub mod permissions;
pub mod pickup_mirror;
pub mod qr;
pub mod relay_core;
pub mod routes;
pub mod ws;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::{Arc, Mutex, Weak};

/// Besitzendes Paket.
pub const PACKAGE: &str = "P17";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("link_agent", "services/mobile-link/agent.js"),
    ("automation_view", "services/mobile-link/automation-view.js"),
    ("link_client", "services/mobile-link/client.js"),
    ("crypto", "services/mobile-link/crypto.js"),
    ("integrations_view", "services/mobile-link/integrations-view.js"),
    ("permissions", "services/mobile-link/permissions.js"),
    ("qr", "services/mobile-link/qr.js"),
    ("relay_core", "services/mobile-link/relay-core.js"),
    ("ws", "server.js (WebSocket /api/mobile-link/ws)"),
    ("family", "services/family/index.js"),
    ("family_tile_meta", "services/family/tile-meta.js"),
    ("mqtt_publisher", "services/mqtt/publisher.js"),
    ("ha_discovery", "services/mqtt/ha-discovery.js"),
    ("command_subscriber", "services/mqtt/command-subscriber.js"),
    ("family_tiles", "services/mqtt/family-tiles.js"),
    ("routes", "routes-api.js (/api/mobile-link/*), server.js (Upgrade)"),
    ("family_routes", "routes-api.js (/api/family/*, /family, /family.html)"),
    ("compact_status", "services/installer-portal-client.js (buildCompactStatus, buildControlsSummary)"),
    ("jsdate", "Date.parse/toISOString"),
    ("app_services", "ctx.deviceService/mainWallbox/evccIntegration/eosEvccBridge/teslamateService/… (Fassade)"),
    ("pickup_mirror", "services/control-snapshot.js, services/gate/pickup.js (handOut, publishMirror)"),
    ("mqtt_output", "server.js (mqttHub.start().then: Publisher, Befehle, Kacheln, HA-Discovery)"),
];

/// HTTP-Routen dieses Pakets.
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let mut v = routes::mobile_routes();
    v.extend(family_routes::family_routes());
    v
}

/// Dienste dieses Pakets: Handy-Kopplung, Familien-Kennzahlen, MQTT-Ausgabe.
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![Arc::new(MobileLinkService), Arc::new(mqtt_output::FamilyServiceRunner), Arc::new(mqtt_output::MqttOutputService)]
}

/// Eine Handy-Kopplung je Datenordner (Routen und Dienst teilen sie; zwei Agenten auf einer `mobile-link.json`
/// würden sich gegenseitig die Kopplungen überschreiben).
pub fn shared_link(ctx: &Ctx) -> Arc<link_agent::MobileLink> {
    static AGENTS: Mutex<Vec<(std::path::PathBuf, Weak<link_agent::MobileLink>)>> = Mutex::new(Vec::new());
    let mut all = AGENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(_, w)| w.strong_count() > 0);
    if let Some(ml) = all.iter().find(|(p, _)| *p == ctx.paths.data_dir).and_then(|(_, w)| w.upgrade()) {
        return ml;
    }
    let ml = link_agent::MobileLink::new(ctx.clone(), link_agent::Deps::from_ctx(ctx));
    all.push((ctx.paths.data_dir.clone(), Arc::downgrade(&ml)));
    ml
}

/// Dienst `mobileLink` (Node `ctx.mobileLink.start()`/`stop()`); Konfig-Änderungen gleichen sofort ab.
pub struct MobileLinkService;

struct ReconcileOnSave(Weak<link_agent::MobileLink>);

impl dvhub_core::ports::ConfigSaved for ReconcileOnSave {
    fn after_save(&self, _changed: &[String], _effective: &serde_json::Value) {
        if let Some(ml) = self.0.upgrade() {
            let _ = ml.reconcile();
        }
    }
}

/// Kompakt-Status als Port für `dvhub-ops` (Node `buildCompactStatus(ctx, now)`; `version` = `getAppVersion().versionLabel`).
struct PortalStatus(Ctx);

impl dvhub_core::ports::PortalCompactStatus for PortalStatus {
    fn compact_status(&self) -> Option<serde_json::Value> {
        Some(compact_status::from_ctx(&self.0, &compact_status::Extras::from_ctx(&self.0)))
    }
}

#[async_trait::async_trait]
impl Service for MobileLinkService {
    fn name(&self) -> &'static str {
        "mobileLink"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        // Kompakt-Status fürs Installateur-Portal (Node: dieselbe `buildCompactStatus` im Portal-Client) über den Port.
        ctx.ports.portal_compact_status.install(Arc::new(PortalStatus(ctx.clone())));
        let ml = shared_link(&ctx);
        ctx.ports.config_saved.add("P17-mobile-link", Arc::new(ReconcileOnSave(Arc::downgrade(&ml))));
        ml.start();
        HOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(ml);
        Ok(())
    }
    async fn stop(&self) {
        let held: Vec<_> = HOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..).collect();
        for ml in held {
            ml.stop();
        }
    }
}

/// Gestartete Agenten (der Dienst hält sie am Leben).
static HOLD: Mutex<Vec<Arc<link_agent::MobileLink>>> = Mutex::new(Vec::new());
