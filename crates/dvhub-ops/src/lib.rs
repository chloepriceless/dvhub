//! `dvhub-ops` – Lizenz, Update, Support, Portal, VPN, Meldungen, Datenspende, Ortsnetz.
//!
//! **Besitz: `dvhub-ops`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`license`] | `services/license/index.js` |
//! | [`keygen_verify`] | `services/license/keygen-verify.js` |
//! | [`kwp_tier`] | `services/license/kwp-tier.js` |
//! | [`support_tunnel`] | `services/support-tunnel.js` |
//! | [`support_tunnel_codes`] | `services/support-tunnel-codes.js` |
//! | [`support_tunnel_policy`] | `services/support-tunnel-policy.js` |
//! | [`support_web_listener`] | `services/support-web-listener.js` |
//! | [`relay_sidecar`] | `services/relay-sidecar.js` |
//! | [`installer_portal`] | `services/installer-portal.js` |
//! | [`installer_client`] | `services/installer-portal-client.js` (Kopplungsdatei, `claim`, `disconnect`, `status`, vorgemerkte Abmeldung) |
//! | [`installer_delegate`] | `routes-api.js` (`delegateToInternal` 3060–3100, `INSTALLER_DELEGATE`-Ziele 2994–3001) |
//! | [`installer_portal_client`] | `services/installer-portal-client.js` |
//! | [`installer_rate`] | `routes-api.js` (`checkRateLimit` 1947, Aufruf in `handleInstallerRequest` 3123) |
//! | [`installer_store`] | `services/installer-portal.js` (Speicher, Sitzungen) |
//! | [`installer_poller`] | `services/installer-portal-client.js` (`startPolling`, `doPoll`, `execLoopback`) |
//! | [`vpn_manager`] | `vpn-manager.js` |
//! | [`notifications`] | `services/notifications/index.js` |
//! | [`notification_direct_relay`] | `services/notifications/direct-relay.js` |
//! | [`notification_routes`] | `routes/notification-routes.js` |
//! | [`datenspende_client`] | `services/datenspende/client.js` |
//! | [`datenspende_history`] | `services/datenspende/history.js` |
//! | [`datenspende`] | `services/datenspende/index.js` |
//! | [`ortsnetz`] | `services/ortsnetz/index.js` |
//! | [`clock_check`] | `services/clock-check.js` |
//! | [`support_bundle`] | `services/support-bundle.js` |
//! | [`support_provision`] | `docker/relay-sidecar.mjs (support-provision)`, `docker/docker-entrypoint.sh` @84694cce Schritt 4b |
//! | [`memory_watch`] | `services/memory-watch.js` |
//! | [`release_info`] | `release-info.js` |
//! | [`app_version`] | `app-version.js` |
//! | [`update_profile_check`] | `services/update-profile-check.js` |
//! | [`routes`] | `routes-api.js (/api/license/*, /api/support/*, /api/installer*, /api/vpn/*, /api/datenspende/*, /api/ortsnetz/*), routes/notification-routes.js` |

pub mod app_version;
pub mod clock_check;
pub mod datenspende;
pub mod datenspende_client;
pub mod datenspende_history;
pub mod exec;
pub mod installer_client;
pub mod installer_delegate;
pub mod installer_poller;
pub mod installer_portal;
pub mod installer_portal_client;
pub mod installer_rate;
pub mod installer_report;
pub mod installer_store;
pub mod jsdate;
pub mod keygen_verify;
pub mod kwp_tier;
pub mod license;
pub mod license_env;
pub mod memory_watch;
pub mod monitoring;
pub mod notification_direct_relay;
pub mod notification_routes;
pub mod notifications;
pub mod ops_control;
pub mod ortsnetz;
pub mod pv_peak;
pub mod relay_sidecar;
pub mod release_info;
pub mod routes;
pub mod support_bundle;
pub mod support_provision;
pub mod support_tunnel;
pub mod support_tunnel_codes;
pub mod support_tunnel_policy;
pub mod support_web_listener;
pub mod update_profile_check;
pub mod vpn_manager;
pub mod web;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P16";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("license", "services/license/index.js"),
    ("keygen_verify", "services/license/keygen-verify.js"),
    ("kwp_tier", "services/license/kwp-tier.js"),
    ("support_tunnel", "services/support-tunnel.js"),
    ("support_tunnel_codes", "services/support-tunnel-codes.js"),
    ("support_tunnel_policy", "services/support-tunnel-policy.js"),
    ("support_web_listener", "services/support-web-listener.js"),
    ("relay_sidecar", "services/relay-sidecar.js"),
    ("installer_portal", "services/installer-portal.js"),
    ("installer_report", "services/installer-portal-client.js (buildRuntimeInfo, buildSupportInfo, buildDayReport, takeDayReport)"),
    ("installer_client", "services/installer-portal-client.js (Sidecar, claim, disconnect, status, retryPendingRelease)"),
    ("installer_delegate", "routes-api.js (delegateToInternal 3060–3100, INSTALLER_DELEGATE 2994–3001)"),
    ("installer_portal_client", "services/installer-portal-client.js"),
    ("installer_rate", "routes-api.js (checkRateLimit 1947, handleInstallerRequest 3123)"),
    ("installer_poller", "services/installer-portal-client.js (startPolling, doPoll, execLoopback)"),
    ("vpn_manager", "vpn-manager.js"),
    ("notifications", "services/notifications/index.js"),
    ("notification_direct_relay", "services/notifications/direct-relay.js"),
    ("notification_routes", "routes/notification-routes.js"),
    ("datenspende_client", "services/datenspende/client.js"),
    ("datenspende_history", "services/datenspende/history.js"),
    ("datenspende", "services/datenspende/index.js"),
    ("ortsnetz", "services/ortsnetz/index.js"),
    ("clock_check", "services/clock-check.js"),
    ("support_bundle", "services/support-bundle.js"),
    ("support_provision", "docker/relay-sidecar.mjs (support-provision), docker/docker-entrypoint.sh Schritt 4b"),
    ("memory_watch", "services/memory-watch.js"),
    ("release_info", "release-info.js"),
    ("app_version", "app-version.js"),
    ("update_profile_check", "services/update-profile-check.js"),
    (
        "routes",
        "routes-api.js (/api/license/*, /api/support/*, /api/installer*, /api/vpn/*, /api/datenspende/*, /api/ortsnetz/*), routes/notification-routes.js",
    ),
];

/// HTTP-Routen dieses Pakets.
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    let mut r = notification_routes::routes(ctx);
    r.extend(monitoring::routes(ctx));
    r.extend(routes::license_routes(ctx));
    r.extend(ortsnetz::routes(ctx));
    r.extend(datenspende::routes(ctx));
    r.extend(vpn_manager::routes(ctx));
    r.extend(support_bundle::routes(ctx));
    r.extend(support_tunnel::routes(ctx));
    r.extend(installer_portal::routes(ctx));
    r
}

/// Dienste dieses Pakets.
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![
        Arc::new(license::LicenseDienst::default()),
        Arc::new(ops_control::OpsDienst::default()),
        Arc::new(ortsnetz::OrtsnetzDienst::default()),
        Arc::new(datenspende::DatenspendeDienst::default()),
        Arc::new(vpn_manager::VpnDienst::default()),
        Arc::new(monitoring::HeartbeatDienst::default()),
        Arc::new(support_tunnel::SupportTunnelDienst),
        Arc::new(installer_poller::InstallerPollerDienst),
    ]
}
