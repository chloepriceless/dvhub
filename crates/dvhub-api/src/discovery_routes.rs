//! `GET /api/discovery/systems` (Node `routes-api.js` → `ctx.buildSystemDiscoveryPayload({ query })`) – Rahmen `dvhub-api`,
//! die Suche selbst liefert `dvhub-read` über den Hook `system_discovery`.

use crate::hooks::services;
use crate::server_utils::{json, query_object};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/discovery/systems"), AuthClass::LanOrToken, handler(systems))
            .lan_group("status"),
    ]
}

/// `json(res, payload.ok ? 200 : 400, payload)`; wirft die Suche, antwortet Node 500 über den allgemeinen Fehlerweg.
async fn systems(req: Request, ctx: Ctx) -> Response {
    let query = query_object(&req);
    let path = req.uri().to_string();
    match services().system_discovery(&query).await {
        Ok(p) => {
            let st = if p.get("ok") == Some(&serde_json::Value::Bool(true)) { StatusCode::OK } else { StatusCode::BAD_REQUEST };
            json(st, &p)
        }
        Err(e) => crate::server_utils::dispatch_error(&ctx, "GET", &path, &e),
    }
}
