//! `dvhub-watch` – Sollwert-Folge, Einfrieren, Einspeisedeckel, Begrenzer, MQTT-Kreuzprüfung.
//!
//! **Besitz: `dvhub-watch`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`setpoint_follow_watchdog`] | `services/setpoint-follow-watchdog.js` |
//! | [`telemetry_freeze_watchdog`] | `services/telemetry-freeze-watchdog.js` |
//! | [`feed_in_cap`] | `services/feed-in-cap/index.js` |
//! | [`feed_in_limit_arbiter`] | `services/feed-in-limit-arbiter.js` |
//! | [`mqtt_crosscheck`] | `services/mqtt-crosscheck.js` |
//! | [`routes`] | `routes-api.js (/api/feed-in-cap/*)` |
//! | [`betrieb`] | `server.js` (Begrenzer + feste Einspeisegrenze verdrahten) |
//! | [`poll_takt`] | `polling.js` 1777/1781, `mqtt-crosscheck.js` (Wächter im Poll-Takt) |

pub mod betrieb;
pub mod feed_in_cap;
pub mod feed_in_limit_arbiter;
pub mod js;
pub mod mqtt_crosscheck;
pub mod poll_takt;
pub mod routes;
pub mod setpoint_follow_watchdog;
pub mod telemetry_freeze_watchdog;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P03";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("setpoint_follow_watchdog", "services/setpoint-follow-watchdog.js"),
    ("telemetry_freeze_watchdog", "services/telemetry-freeze-watchdog.js"),
    ("feed_in_cap", "services/feed-in-cap/index.js"),
    ("feed_in_limit_arbiter", "services/feed-in-limit-arbiter.js"),
    ("mqtt_crosscheck", "services/mqtt-crosscheck.js"),
    ("routes", "routes-api.js (/api/feed-in-cap/*)"),
];

/// HTTP-Routen dieses Pakets: `GET /api/feed-in-cap/status`.
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes(ctx)
}

/// Dienste dieses Pakets: Begrenzer 2706 + feste Einspeisegrenze ([`betrieb`]); beim Start trägt er die Wächter in den
/// Poll-Takt ein ([`poll_takt`]) und setzt den Port `FeedInLimitHooks` ein.
pub fn services(_ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![Arc::new(betrieb::FeedInCapService)]
}
