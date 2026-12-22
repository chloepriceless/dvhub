//! HTTP-Routen von `dvhub-grid` (`routes-api.js` @84694cce: `/api/battery/grid-share*`, `/api/p14a/*`; `/api/meter/scan` ging an `dvhub-read`).
//! Pfad, Methode, Auth und LAN-Gruppe wie `schema/routes.json`. Noch nicht portierte Routen liefert
//! dieser Crate nicht; das Gerüst antwortet dann 501 `not_yet_ported`.

use crate::PACKAGE;
use crate::grid_share::{self, GridShareView};
use dvhub_core::http::{Request, handler};
use dvhub_core::{AuthClass, Ctx, PathMatch, RouteDef};
use http::Method;
use std::sync::Arc;

/// Routen, die `dvhub-grid` schon liefert.
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    // Die Sicht des Netz-Dienstes (zählend im schreibenden Prozess); ohne Dienst eine eigene Lese-Sicht.
    let fallback = Arc::new(GridShareView::new(ctx.paths.data_dir.clone()));
    let pick =
        move |ctx: &Ctx, fb: &Arc<GridShareView>| crate::netz::lookup(ctx).map_or_else(|| Arc::clone(fb), |n| Arc::clone(&n.grid_share));
    let (v1, v2, v3) = (Arc::clone(&fallback), Arc::clone(&fallback), fallback);
    vec![
        RouteDef::new(
            PACKAGE,
            Method::GET,
            PathMatch::Exact("/api/battery/grid-share"),
            AuthClass::LanOrToken,
            handler(move |req: Request, ctx: Ctx| {
                let v = pick(&ctx, &v1);
                async move { grid_share::get(&v, &ctx, req.uri().query()) }
            }),
        )
        .lan_group("history"),
        RouteDef::new(
            PACKAGE,
            Method::GET,
            PathMatch::Exact("/api/battery/grid-share/protocol.csv"),
            AuthClass::LanOrToken,
            handler(move |_req: Request, ctx: Ctx| {
                let v = pick(&ctx, &v2);
                async move { grid_share::csv(&v) }
            }),
        )
        .lan_group("history"),
        RouteDef::new(
            PACKAGE,
            Method::GET,
            PathMatch::Exact("/api/p14a/status"),
            AuthClass::LanOrToken,
            handler(|_req: Request, ctx: Ctx| async move {
                let n = crate::netz::lookup(&ctx);
                crate::p14a_dienst::status(n.as_ref().map(|n| n.p14a.as_ref()), &ctx)
            }),
        ),
        RouteDef::new(
            PACKAGE,
            Method::PUT,
            PathMatch::Exact("/api/p14a/devices"),
            AuthClass::LanOrToken,
            handler(|req: Request, ctx: Ctx| async move {
                let n = crate::netz::lookup(&ctx);
                crate::p14a_dienst::put_devices(n.as_ref().map(|n| n.p14a.as_ref()), &ctx, req).await
            }),
        ),
        RouteDef::new(
            PACKAGE,
            Method::PUT,
            PathMatch::Exact("/api/p14a/wallbox-pair"),
            AuthClass::LanOrToken,
            handler(|req: Request, ctx: Ctx| async move {
                let n = crate::netz::lookup(&ctx);
                crate::p14a_dienst::put_wallbox_pair(n.as_ref().map(|n| n.p14a.as_ref()), &ctx, req).await
            }),
        ),
        RouteDef::new(
            PACKAGE,
            Method::POST,
            PathMatch::Exact("/api/battery/grid-share/reset"),
            AuthClass::LanOrToken,
            handler(move |req: Request, ctx: Ctx| {
                let v = pick(&ctx, &v3);
                async move { grid_share::reset(&v, &ctx, req).await }
            }),
        ),
    ]
}
