//! `routes-api.js` @84694cce, `dvhub-ops`-Teile ohne eigenes Modul: `/api/license/*` (routes-api.js:4569–4650).
//!
//! Die Routen holen den Dienst je Aufruf über [`crate::license::global`] (in `serve` gesetzt); fehlt er, antworten
//! sie 503 `license_service_unavailable` (Node hat den Dienst immer – A-P16-11).

use crate::license::{self, LicenseService};
use crate::web::{json_res, parse_body};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn license_routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), AuthClass::LanOrToken, h);
    vec![
        r(Method::POST, "/api/license/activate", handler(|q: Request, _c: Ctx| activate(q))),
        r(
            Method::GET,
            "/api/license/state",
            handler(|_q: Request, _c: Ctx| async move { with(|s| async move { json_res(200, &s.get_state()) }).await }),
        ),
        r(Method::POST, "/api/license/revalidate", handler(|_q: Request, _c: Ctx| revalidate())),
        r(
            Method::POST,
            "/api/license/remove",
            handler(|_q: Request, _c: Ctx| async move {
                with(|s| async move {
                    let r = s.remove_license();
                    json_res(code_for(&r, &["license_persist_failed"]), &r)
                })
                .await
            }),
        ),
        r(Method::POST, "/api/license/activate-node-lock", handler(|_q: Request, _c: Ctx| node_lock())),
    ]
}

async fn with<F, Fut>(f: F) -> Response
where
    F: FnOnce(Arc<LicenseService>) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    match license::global() {
        Some(s) => f(s).await,
        None => json_res(503, &json!({ "ok": false, "error": "license_service_unavailable" })),
    }
}

fn code_for(result: &Value, unavailable: &[&str]) -> u16 {
    if result["ok"] == true {
        200
    } else if result["error"].as_str().is_some_and(|e| unavailable.contains(&e)) {
        503
    } else {
        422
    }
}

async fn activate(req: Request) -> Response {
    let Ok((_parts, body)) = parse_body(req).await else {
        return json_res(400, &json!({ "ok": false, "error": "invalid_json" }));
    };
    let key = match body.get("key") {
        Some(Value::String(k)) => dvhub_config::js::trim(k).to_string(),
        _ => String::new(),
    };
    if key.is_empty() {
        return json_res(400, &json!({ "ok": false, "error": "empty_key" }));
    }
    with(|s| async move {
        let r = s.activate_license(&key).await;
        json_res(code_for(&r, &["server_error", "keygen_account_not_configured"]), &r)
    })
    .await
}

async fn revalidate() -> Response {
    with(|s| async move {
        let r = s.revalidate_license().await;
        json_res(code_for(&r, &["server_error", "keygen_account_not_configured", "no_license_active"]), &r)
    })
    .await
}

async fn node_lock() -> Response {
    with(|s| async move {
        let r = s.activate_node_lock(None).await;
        json_res(code_for(&r, &["server_error", "activation_proxy_not_configured"]), &r)
    })
    .await
}
