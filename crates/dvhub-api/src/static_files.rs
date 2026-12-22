//! `GET /` mit Einrichtungs-Weiche, `/integrations`, API-Doku (`/api-docs*`, `/openapi.json`) – Besitz `dvhub-api`.
//!
//! Node `servePage(res, ctx.needsSetup() ? 'onboarding.html' : 'index.html')`, `servePage(res, 'integrations.html')`;
//! die API-Doku-Pfade prüft Node mit `checkAuth` (auch im Heimnetz ohne LAN-Freibrief, Pfad nicht in
//! `LAN_SAFE_ENDPOINTS`) und liefert sie dann als statische Datei (`/api-docs` hat keine Datei → 404 `not found`).
//! `/integrations` liegt außerhalb von `/api/`, Node prüft dort nichts – die Kette ([`crate::auth`]) ebenso.
//! Alle übrigen Dateien liefert der Rückfall `dvhub_core::statik` (Node `serveStatic`).

use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::Method;

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let mut v = vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/"), AuthClass::Public, handler(root)),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/integrations"), AuthClass::Public, handler(integrations)),
    ];
    for p in ["/api-docs", "/api-docs.html", "/api-docs-init.js", "/openapi.json"] {
        v.push(RouteDef::new("P15", Method::GET, PathMatch::Exact(p), AuthClass::LanOrToken, handler(file)));
    }
    v
}

async fn root(_req: Request, ctx: Ctx) -> Response {
    let page = if ctx.config.current().needs_setup { "/onboarding.html" } else { "/index.html" };
    dvhub_core::statik::serve(&ctx.paths.public_dir, page).await
}

async fn integrations(_req: Request, ctx: Ctx) -> Response {
    dvhub_core::statik::serve(&ctx.paths.public_dir, "/integrations.html").await
}

async fn file(req: Request, ctx: Ctx) -> Response {
    dvhub_core::statik::serve(&ctx.paths.public_dir, req.uri().path()).await
}
