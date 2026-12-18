//! HTTP-Routen von `dvhub-prices` (`routes-api.js` @84694cce): `/api/epex/*` (4), `/api/price/outlook`, `/api/tariff-provider/*` (4),
//! `/api/luox/*` (5). Pfad, Methode, Auth und LAN-Gruppe wie `schema/routes.json`.

use crate::PACKAGE;
use crate::fetch::Request as FetchRequest;
use crate::js;
use crate::runtime::{PricesRuntime, runtime};
use dvhub_core::http::{Request, Response, actor_context, handler, json, push_log};
use dvhub_core::{AuthClass, Ctx, PathMatch, RouteDef, Severity};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;

const MAX_BODY_BYTES: usize = 256 * 1024;
const EPEX_MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const UPSTREAM_TIMEOUT_MS: u64 = 10_000;

/// `readJsonBody`: leer = `{}`; zu groß = 413 `body_too_large`; kein JSON = 400 `invalid_json_body`.
async fn read_json_body(req: Request) -> Result<Value, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| json(StatusCode::PAYLOAD_TOO_LARGE, &json!({ "ok": false, "error": "body_too_large" })))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_json_body" })))
}

/// `URLSearchParams.get(k)`.
fn query(req: &Request, k: &str) -> Option<String> {
    js::form_get(req.uri().query()?, k)
}

fn ok(v: &Value) -> Response {
    json(StatusCode::OK, v)
}

/// `body || {}` (Node: `null`/`false`/`0`/`""` werden `{}`).
fn or_empty(v: Value) -> Value {
    if js::truthy(Some(&v)) { v } else { json!({}) }
}

/// Antwort `{...a, state}`.
fn with_state(mut a: Value, state: Value) -> Value {
    if let Value::Object(m) = &mut a {
        m.insert("state".into(), state);
    }
    a
}

fn route<F, Fut>(m: Method, path: &'static str, f: F) -> RouteDef
where
    F: Fn(Request, Ctx, Arc<PricesRuntime>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    let f = Arc::new(f);
    RouteDef::new(
        PACKAGE,
        m,
        PathMatch::Exact(path),
        AuthClass::LanOrToken,
        handler(move |req: Request, ctx: Ctx| {
            let f = Arc::clone(&f);
            async move {
                let rt = runtime(&ctx);
                f(req, ctx, rt).await
            }
        }),
    )
}

/// Upstream bei dvhub.online (`priceFetch` + `readJsonCapped`): Fehler → `{ok:false,error}` mit 502.
async fn upstream(rt: &PricesRuntime, req: FetchRequest) -> Response {
    let host = reqwest::Url::parse(&req.url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    let res = match rt.fetch.fetch(req).await {
        Ok(r) => r,
        Err(crate::fetch::FetchError::Timeout) => {
            return json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": "The operation was aborted due to timeout" }));
        }
        Err(crate::fetch::FetchError::Network(m)) => {
            return json(
                StatusCode::BAD_GATEWAY,
                // node:http: Auflösungsfehler heißen `getaddrinfo <code> <host>`; sonst nur der Code (die Adresse fehlt)
                &json!({ "ok": false, "error": match m.as_str() {
                    "" => "fetch failed".to_string(),
                    "ENOTFOUND" | "EAI_AGAIN" => format!("getaddrinfo {m} {host}"),
                    _ => m,
                } }),
            );
        }
    };
    if !res.ok() {
        return json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": format!("HTTP {}", res.status) }));
    }
    if res.body.len() > EPEX_MAX_RESPONSE_BYTES {
        return json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": "upstream_response_too_large" }));
    }
    match serde_json::from_slice::<Value>(&res.body) {
        Ok(v) => ok(&v),
        Err(e) => json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": e.to_string() })),
    }
}

fn price_api_base(rt: &PricesRuntime) -> String {
    let cfg = (rt.get_cfg)();
    cfg.get("epex")
        .and_then(|e| e.get("priceApiUrl"))
        .filter(|v| js::truthy(Some(v)))
        .map_or_else(|| crate::epex_fetch::DEFAULT_PRICE_API.to_string(), |v| js::to_js_string(Some(v)))
}

fn bzn(rt: &PricesRuntime) -> String {
    let cfg = (rt.get_cfg)();
    cfg.get("epex")
        .and_then(|e| e.get("bzn"))
        .filter(|v| js::truthy(Some(v)))
        .map_or_else(|| "DE-LU".to_string(), |v| js::to_js_string(Some(v)))
}

/// `/^[A-Z]{2}(-[A-Z]{2,4})?$/`
fn zone_ok(z: &str) -> bool {
    let b = z.as_bytes();
    let up = |s: &[u8]| s.iter().all(u8::is_ascii_uppercase);
    match b.len() {
        2 => up(b),
        5..=7 => up(&b[..2]) && b[2] == b'-' && up(&b[3..]),
        _ => false,
    }
}

/// `/^\d{4}-\d{2}-\d{2}$/.test(start) && !isNaN(Date.parse(start))`
fn start_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && js::date_parse(s).is_some()
}

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        // ── Day-Ahead ──
        route(Method::POST, "/api/epex/refresh", |_req, _ctx, rt| async move {
            rt.epex.fetch_epex_day().await;
            let s = rt.epex.state();
            ok(&json!({ "ok": s.get("ok").cloned().unwrap_or(Value::Null), "error": s.get("error").cloned().unwrap_or(Value::Null) }))
        }),
        route(Method::GET, "/api/epex/zones", |_req, _ctx, rt| async move {
            upstream(&rt, FetchRequest::get(format!("{}/api/zones", price_api_base(&rt)), UPSTREAM_TIMEOUT_MS)).await
        })
        .lan_group("integrations"),
        route(Method::GET, "/api/epex/gaps", |req, _ctx, rt| async move {
            let zone = query(&req, "zone").filter(|z| !z.is_empty()).unwrap_or_else(|| bzn(&rt));
            upstream(
                &rt,
                FetchRequest::get(
                    format!("{}/api/prices/gaps?zone={}", price_api_base(&rt), js::encode_uri_component(&zone)),
                    UPSTREAM_TIMEOUT_MS,
                ),
            )
            .await
        })
        .lan_group("integrations"),
        route(Method::POST, "/api/epex/backfill", |req, _ctx, rt| async move {
            // Node: parseBody-Fehler landen im catch → 502 bzw. statusCode (413/400) mit {ok:false,error}.
            let body = match axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await {
                Err(_) => return json(StatusCode::PAYLOAD_TOO_LARGE, &json!({ "ok": false, "error": "body too large" })),
                Ok(b) if b.is_empty() => json!({}),
                Ok(b) => match serde_json::from_slice::<Value>(&b) {
                    Ok(v) => v,
                    Err(_) => return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid JSON body" })),
                },
            };
            let pick = |k: &str| body.get(k).filter(|v| js::truthy(Some(v))).map(|v| js::to_js_string(Some(v)));
            let zone = pick("zone").unwrap_or_else(|| bzn(&rt));
            let start = pick("start").unwrap_or_else(|| "2020-01-01".into());
            if !start_ok(&start) {
                return json(StatusCode::BAD_REQUEST, &json!({ "error": "Invalid start date, expected YYYY-MM-DD" }));
            }
            if !zone_ok(&zone) {
                return json(StatusCode::BAD_REQUEST, &json!({ "error": "Invalid zone format" }));
            }
            let r = FetchRequest::post(
                format!("{}/api/backfill", price_api_base(&rt)),
                js::stringify(&json!({ "zone": zone, "start": start })),
                UPSTREAM_TIMEOUT_MS,
            )
            .header("Content-Type", "application/json");
            upstream(&rt, r).await
        }),
        // ── Preisprognose ──
        route(Method::GET, "/api/price/outlook", |_req, ctx, rt| async move { ok(&rt.outlook_payload(&ctx)) }).lan_group("forecast"),
        // ── Anbieterpreis ──
        route(
            Method::GET,
            "/api/tariff-provider",
            |_req, _ctx, rt| async move { ok(&json!({ "ok": true, "state": rt.tariff.get_state() })) },
        ),
        route(Method::GET, "/api/tariff-provider/stats", |req, _ctx, rt| async move {
            let days = query(&req, "days").map(Value::from).unwrap_or(Value::Null);
            match rt.tariff.stats(Some(&days)).await {
                Ok(v) => ok(&v),
                Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "code": "error", "error": e.to_string() })),
            }
        }),
        // Node `routes-api.js:5690`: `pushLog('tariff_provider_test', …, actorContext(req))` – das Ereignis trägt den Auslöser.
        route(Method::POST, "/api/tariff-provider/test", |req, ctx, rt| async move {
            let actor = actor_context(&req);
            let body = match read_json_body(req).await {
                Ok(b) => or_empty(b),
                Err(r) => return r,
            };
            let result = rt.tariff.test(&body).await;
            let pick = |k: &str| result.get(k).cloned().unwrap_or(Value::Null);
            push_log(
                &ctx,
                "tariff_provider_test",
                json!({ "provider": pick("provider"), "ok": result["ok"], "code": pick("code") }),
                Some(&actor),
                Some(Severity::Info),
            );
            ok(&result)
        }),
        route(Method::POST, "/api/tariff-provider/refresh", |_req, _ctx, rt| async move {
            let r = rt.tariff.refresh("manual").await;
            ok(&with_state(r, rt.tariff.get_state()))
        }),
        // ── LUOX ──
        route(Method::GET, "/api/luox", |_req, _ctx, rt| async move { ok(&json!({ "ok": true, "state": rt.luox.get_state() })) }),
        route(Method::GET, "/api/luox/contracts", |req, _ctx, rt| async move {
            let kind = query(&req, "kind").filter(|k| k == "consumer" || k == "producer").unwrap_or_default();
            let fresh = query(&req, "fresh").as_deref() == Some("1");
            match rt.luox.list_contracts(&kind, fresh).await {
                Ok(v) => ok(&v),
                Err(e) => ok(&json!({
                    "ok": false, "code": if e.code.is_empty() { "error".to_string() } else { e.code }, "error": e.message,
                    "options": [{ "value": "", "label": "automatisch (erster liefernder)" }]
                })),
            }
        }),
        // Node `routes-api.js:5727`: `pushLog('luox_test', …, actorContext(req))` – das Ereignis trägt den Auslöser.
        route(Method::POST, "/api/luox/test", |req, ctx, rt| async move {
            let actor = actor_context(&req);
            let body = match read_json_body(req).await {
                Ok(b) => or_empty(b),
                Err(r) => return r,
            };
            let result = rt.luox.test(&body).await;
            push_log(
                &ctx,
                "luox_test",
                json!({ "ok": result["ok"], "code": result.get("code").cloned().unwrap_or(Value::Null) }),
                Some(&actor),
                Some(Severity::Info),
            );
            ok(&result)
        }),
        route(Method::POST, "/api/luox/refresh", |_req, _ctx, rt| async move {
            let r = rt.luox.refresh().await;
            ok(&with_state(r, rt.luox.get_state()))
        }),
        route(Method::GET, "/api/luox/settlement", |req, _ctx, rt| async move {
            let days = query(&req, "days").map(Value::from).unwrap_or(Value::Null);
            match rt.luox.settlement_report(Some(&days)).await {
                Ok(v) => ok(&v),
                Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "code": "error", "error": e.to_string() })),
            }
        }),
    ]
}
