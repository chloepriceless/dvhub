//! `GET /api/feed-in-cap/status` (Node `routes-api.js:5754` @84694cce): Zustand der festen Einspeisegrenze, nur lesen.
//! Auth `LanOrToken`, LAN-Gruppe `integrations` (`schema/routes.json`). Ohne laufenden Dienst 503
//! `feed_in_cap_unavailable` wie Node ohne `ctx.feedInCap`.

use crate::betrieb;
use crate::feed_in_cap::FeedInCap;
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler, json};
use http::{Method, StatusCode};
use serde_json::{Value as J, json as j};

/// Antwort für einen (fehlenden) Dienst.
pub fn status_response(cap: Option<&FeedInCap>) -> (StatusCode, J) {
    match cap {
        None => (StatusCode::SERVICE_UNAVAILABLE, j!({ "ok": false, "error": "feed_in_cap_unavailable" })),
        Some(c) => {
            let mut m = serde_json::Map::new();
            m.insert("ok".into(), J::Bool(true));
            if let J::Object(s) = c.status() {
                m.extend(s);
            }
            (StatusCode::OK, J::Object(m))
        }
    }
}

async fn status(_req: Request, _ctx: Ctx) -> Response {
    let cap = betrieb::feed_in_cap();
    let (code, body) = status_response(cap.as_deref());
    json(code, &body)
}

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new(crate::PACKAGE, Method::GET, PathMatch::Exact("/api/feed-in-cap/status"), AuthClass::LanOrToken, handler(status))
            .lan_group("integrations"),
    ]
}
