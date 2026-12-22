//! `dvhub-api` – HTTP-Rahmen, Auth-Kette, Status, Konfig, Admin, Setup, Metriken.
//!
//! **Besitz: `dvhub-api`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`server`] | `server.js` |
//! | [`auth`] | `routes-api.js (checkAuth, LAN_SAFE_ENDPOINTS, Rate-Limit, Host-/Origin-Prüfung)` |
//! | [`static_files`] | `routes-api.js (serveStatic, servePage)` |
//! | [`status`] | `runtime-state.js + routes-api.js (/api/status)` |
//! | [`config_routes`] | `routes/config-routes.js` |
//! | [`admin_routes`] | `routes/admin-routes.js` |
//! | [`setup`] | `routes-api.js (/api/setup/*)` |
//! | [`metrics`] | `routes-api.js (/api/metrics)` |
//! | [`log_routes`] | `routes-api.js (/api/log*)` |
//! | [`keepalive_routes`] | `routes-api.js (/api/keepalive/*)` |
//! | [`integrations_routes`] | `routes-api.js (/api/integrations/*, /api/integration/*)` |
//! | [`input_routes`] | `services/input-push.js (Routen /api/input/*)` |
//! | [`discovery_routes`] | `routes-api.js (/api/discovery/*)` |
//! | [`runtime_info`] | `runtime-info.js` |
//! | [`runtime_performance`] | `runtime-performance.js` |
//! | [`ui_build`] | `ui-build.js` |
//! | [`app_version`] | `app-version.js` + `release-info.js` |
//! | [`hooks`] | – (Zugriffe auf fremde Dienste) |
//! | [`support_audit`] | `routes-api.js` (`trackSupportTunnelWrite`) + `services/support-tunnel-policy.js` |
//! | [`config_model`] | `config-model.js` |
//! | [`config_redaction`] | `config-redaction.js` |
//! | [`config_secrets_crypto`] | `services/config-secrets-crypto.js` |
//! | [`config_protected_keys`] | `services/config-protected-keys.js` |
//! | [`config_base_merge`] | `services/config-base-merge.js` |
//! | [`dataflow`] | `services/dataflow.js` |
//! | [`integrations_health`] | `services/integrations-health-tracker.js` |
//! | [`host_address`] | `services/host-address.js` |
//! | [`system_timezone`] | `services/system-timezone.js` |
//! | [`beta_features`] | `beta-features.js` |
//! | [`server_utils`] | `server-utils.js` |

pub mod admin_routes;
pub mod app_version;
pub mod auth;
pub mod beta_features;
pub mod config_base_merge;
pub mod config_model;
pub mod config_protected_keys;
pub mod config_redaction;
pub mod config_routes;
pub mod config_secrets_crypto;
pub mod config_violations;
pub mod dataflow;
pub mod discovery_routes;
pub mod hooks;
pub mod host_address;
pub mod input_routes;
pub mod integrations_health;
pub mod integrations_routes;
pub mod keepalive_routes;
pub mod log_routes;
pub mod metrics;
pub mod runtime_info;
pub mod runtime_performance;
pub mod server;
pub mod server_utils;
pub mod setup;
pub mod static_files;
pub mod status;
pub mod support_audit;
pub use dvhub_config::system_timezone;
pub mod ui_build;
pub mod wurl;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P15";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("server", "server.js"),
    ("auth", "routes-api.js (checkAuth, LAN_SAFE_ENDPOINTS, Rate-Limit, Host-/Origin-Prüfung)"),
    ("static_files", "routes-api.js (serveStatic, servePage)"),
    ("status", "runtime-state.js + routes-api.js (/api/status)"),
    ("config_routes", "routes/config-routes.js"),
    ("admin_routes", "routes/admin-routes.js"),
    ("setup", "routes-api.js (/api/setup/*)"),
    ("metrics", "routes-api.js (/api/metrics)"),
    ("log_routes", "routes-api.js (/api/log*)"),
    ("keepalive_routes", "routes-api.js (/api/keepalive/*)"),
    ("integrations_routes", "routes-api.js (/api/integrations/*, /api/integration/*)"),
    ("input_routes", "services/input-push.js (Routen /api/input/*)"),
    ("discovery_routes", "routes-api.js (/api/discovery/*)"),
    ("runtime_info", "runtime-info.js"),
    ("runtime_performance", "runtime-performance.js"),
    ("ui_build", "ui-build.js"),
    ("app_version", "app-version.js + release-info.js"),
    ("hooks", "– (Zugriffe auf fremde Dienste, WUNSCH-P15-3)"),
    ("support_audit", "routes-api.js (trackSupportTunnelWrite) + services/support-tunnel-policy.js"),
    ("config_model", "config-model.js"),
    ("config_redaction", "config-redaction.js"),
    ("config_secrets_crypto", "services/config-secrets-crypto.js"),
    ("config_protected_keys", "services/config-protected-keys.js"),
    ("config_base_merge", "services/config-base-merge.js"),
    ("dataflow", "services/dataflow.js"),
    ("integrations_health", "services/integrations-health-tracker.js"),
    ("host_address", "services/host-address.js"),
    ("system_timezone", "services/system-timezone.js"),
    ("beta_features", "beta-features.js"),
    ("server_utils", "server-utils.js"),
];

/// HTTP-Routen dieses Pakets (`/`, `/healthz`, `/api/status`, `/api/config*`, `/api/setup/*`).
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    let mut v = status::routes(ctx);
    v.extend(static_files::routes(ctx));
    v.extend(config_routes::routes(ctx));
    v.extend(setup::routes(ctx));
    v.extend(keepalive_routes::routes(ctx));
    v.extend(log_routes::routes(ctx));
    v.extend(metrics::routes(ctx));
    v.extend(admin_routes::routes(ctx));
    v.extend(integrations_routes::routes(ctx));
    v.extend(input_routes::routes(ctx));
    v.extend(discovery_routes::routes(ctx));
    v
}

/// Die Auth-Kette für `RouteTable::into_router` (ersetzt `LoopbackOnly` des Gerüsts).
pub fn authorizer() -> Arc<dyn dvhub_core::Authorizer> {
    Arc::new(auth::ApiAuthorizer::new())
}

/// Dienste dieses Pakets (noch keine).
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    Vec::new()
}
