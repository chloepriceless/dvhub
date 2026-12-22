//! HTTP-Routen von `dvhub-mobile` – `routes-api.js` @84694cce: `/api/mobile-link/*` (5505–5575), `GET /api/mobile-link/integrations`
//! (4692), WebSocket `/api/mobile-link/ws` (`server.js` 3086); Familie in [`crate::family_routes`].
//!
//! Status lesbar wie die anderen Kacheln. Was einen Zugang schafft oder erweitert (einschalten, Relay ändern, koppeln,
//! freigeben, Rechte erhöhen), braucht den UI-Nonce aus `GET /status` oder einen Bearer. Ausschalten, abbrechen und
//! entkoppeln gehen immer.

use crate::link_agent::{DEFAULT_RELAY_URL, MobileLink, normalize_relay_url};
use axum::extract::FromRequestParts;
use axum::extract::ws::WebSocketUpgrade;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler, json};
use dvhub_core::{Actor, Ctx};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// `readJsonBody(req, res)`: leer → `{}`, kaputt → 400 `invalid_json_body`, zu groß → 413 `body_too_large`.
pub async fn read_json_body(req: Request) -> Result<(http::request::Parts, Value), Response> {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return Err(json(StatusCode::PAYLOAD_TOO_LARGE, &json!({ "ok": false, "error": "body_too_large" })));
    };
    if bytes.is_empty() {
        return Ok((parts, Value::Object(Map::new())));
    }
    match dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&bytes)) {
        Ok(v) => Ok((parts, v)),
        Err(_) => Err(json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_json_body" }))),
    }
}

/// `installerHasValidBearer(req)` (wie `dvhub_api::server_utils::installer_has_valid_bearer`).
pub fn has_valid_bearer(h: &http::HeaderMap, cfg: &Value) -> bool {
    let Some(want) = cfg.get("apiToken").and_then(Value::as_str).filter(|s| !s.is_empty()) else { return false };
    let a = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    if a.len() < 7 || !a.is_char_boundary(6) || !a[..6].eq_ignore_ascii_case("bearer") {
        return false;
    }
    let rest = &a[6..];
    let got = rest.trim_start_matches(char::is_whitespace);
    if got.len() == rest.len() || got.is_empty() {
        return false;
    }
    got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn actor_of(v: &Value) -> Option<Actor> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    let a = Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") };
    (a.ip.is_some() || a.ua.is_some() || a.session.is_some()).then_some(a)
}

/// `pushLog(event, details, actorContext(req))`.
pub fn push_log(ctx: &Ctx, event: &str, details: Value, actor: &Value) {
    let sev = crate::link_agent::infer_severity(event);
    match actor_of(actor) {
        Some(a) => ctx.events.push_by(event, details, sev, a),
        None => ctx.events.push(event, details, sev),
    }
}

fn fail(e: &str) -> Response {
    let code = e.split(':').next().unwrap_or("internal_error");
    let status = match code {
        "mobile_link_disabled" | "too_many_devices" | "no_pairing_to_approve" | "mobile_link_store_unreadable" => StatusCode::CONFLICT,
        "device_not_found" => StatusCode::NOT_FOUND,
        "approve_token_invalid" => StatusCode::FORBIDDEN,
        _ => StatusCode::BAD_REQUEST,
    };
    json(status, &json!({ "ok": false, "error": code }))
}

fn ok_with(status: Value) -> Value {
    let mut o = Map::new();
    o.insert("ok".into(), Value::Bool(true));
    if let Value::Object(m) = status {
        o.extend(m);
    }
    Value::Object(o)
}

fn js_string_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(x) => dvhub_config::js::to_js_string(Some(x)),
    }
}

/// `String(body.id || '')`.
fn id_of(body: &Value) -> String {
    body.get("id").filter(|v| dvhub_config::js::truthy(Some(v))).map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_default()
}

struct Prepared {
    ml: Arc<MobileLink>,
    body: Value,
    nonce_ok: bool,
    actor: Value,
}

async fn prepare(req: Request, ctx: &Ctx) -> Result<Prepared, Response> {
    let actor = dvhub_core::http::actor_context(&req);
    let headers = req.headers().clone();
    let (_, body) = read_json_body(req).await?;
    let nonce_ok =
        has_valid_bearer(&headers, &ctx.config.effective()) || ctx.ports.ui_nonce.check(body.get("uiToken").and_then(Value::as_str));
    Ok(Prepared { ml: crate::shared_link(ctx), body, nonce_ok, actor })
}

macro_rules! prep {
    ($req:expr, $ctx:expr) => {
        match prepare($req, &$ctx).await {
            Ok(p) => p,
            Err(r) => return r,
        }
    };
}

fn ui_token_required() -> Response {
    json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "ui_token_required" }))
}

async fn status(_req: Request, ctx: Ctx) -> Response {
    let ml = crate::shared_link(&ctx);
    let mut v = ok_with(ml.status());
    if let Some(o) = v.as_object_mut() {
        o.insert("uiToken".into(), json!(ctx.ports.ui_nonce.issue()));
    }
    json(StatusCode::OK, &v)
}

async fn settings(req: Request, ctx: Ctx) -> Response {
    let p = prep!(req, ctx);
    let b = &p.body;
    let mut patch = Map::new();
    if let Some(v) = b.get("enabled") {
        let Some(x) = v.as_bool() else {
            return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "enabled_must_be_boolean" }));
        };
        patch.insert("enabled".into(), json!(x));
    }
    if let Some(v) = b.get("useRelay") {
        let Some(x) = v.as_bool() else {
            return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "useRelay_must_be_boolean" }));
        };
        patch.insert("useRelay".into(), json!(x));
    }
    if let Some(v) = b.get("relayUrl") {
        let raw = js_string_or_empty(Some(v));
        let raw = dvhub_config::js::trim(&raw);
        let norm = if raw.is_empty() { Some(DEFAULT_RELAY_URL.to_string()) } else { normalize_relay_url(raw) };
        let Some(norm) = norm else { return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "relay_url_invalid" })) };
        patch.insert("relayUrl".into(), json!(norm));
    }
    if let Some(v) = b.get("name") {
        let raw = js_string_or_empty(Some(v));
        let name = crate::crypto::js_slice(dvhub_config::js::trim(&raw), 40);
        patch.insert("name".into(), json!(if name.is_empty() { "DVhub".to_string() } else { name }));
    }
    let only_narrowing = !patch.is_empty() && patch.iter().all(|(k, v)| (k == "enabled" || k == "useRelay") && *v == Value::Bool(false));
    if !only_narrowing && !p.nonce_ok {
        return ui_token_required();
    }
    // Stand lesen, ändern und speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    let saved = ctx
        .config
        .with_edit_lock(async {
            let mut next = ctx.config.current().raw_config.clone();
            if !next.is_object() {
                next = json!({});
            }
            if let Some(o) = next.as_object_mut() {
                let mut ml_cfg = o.get("mobileLink").and_then(Value::as_object).cloned().unwrap_or_default();
                for (k, v) in &patch {
                    ml_cfg.insert(k.clone(), v.clone());
                }
                o.insert("mobileLink".into(), Value::Object(ml_cfg));
            }
            ctx.ports.config_writer.get().save_and_apply(&ctx, next).await
        })
        .await;
    if let Err(e) = saved {
        // Node wirft hier (allgemeiner Fehlerweg 500).
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }));
    }
    push_log(&ctx, "mobile_link_setting_changed", Value::Object(patch), &p.actor);
    if let Err(e) = p.ml.reconcile() {
        ctx.events.push("mobile_link_reconcile_error", json!({ "error": e }), dvhub_core::Severity::Error);
    }
    json(StatusCode::OK, &ok_with(p.ml.status()))
}

async fn pair_start(req: Request, ctx: Ctx) -> Response {
    let p = prep!(req, ctx);
    if !p.nonce_ok {
        return ui_token_required();
    }
    let lan_host = p.body.get("lanHost").filter(|v| !v.is_null()).map(|v| dvhub_config::js::to_js_string(Some(v)));
    match p.ml.start_pairing(lan_host.as_deref()) {
        Ok(pairing) => json(StatusCode::OK, &json!({ "ok": true, "pairing": pairing })),
        Err(e) => fail(&e),
    }
}

async fn pair_approve(req: Request, ctx: Ctx) -> Response {
    let p = prep!(req, ctx);
    if !p.nonce_ok {
        return ui_token_required();
    }
    match p.ml.approve_pairing(p.body.get("perms"), p.body.get("name"), p.body.get("approveToken")) {
        Ok(r) => json(StatusCode::OK, &r),
        Err(e) => fail(&e),
    }
}

async fn pair_cancel(req: Request, ctx: Ctx) -> Response {
    let p = prep!(req, ctx);
    json(StatusCode::OK, &p.ml.cancel_pairing())
}

async fn devices_remove(req: Request, ctx: Ctx) -> Response {
    let p = prep!(req, ctx);
    match p.ml.remove_device(&id_of(&p.body)) {
        Ok(r) => json(StatusCode::OK, &r),
        Err(e) => fail(&e),
    }
}

async fn devices_update(req: Request, ctx: Ctx) -> Response {
    let p = prep!(req, ctx);
    if !p.nonce_ok {
        return ui_token_required();
    }
    match p.ml.update_device(&id_of(&p.body), p.body.get("name"), p.body.get("perms")) {
        Ok(r) => json(StatusCode::OK, &r),
        Err(e) => fail(&e),
    }
}

/// `GET /api/mobile-link/integrations`: die Übersicht von `/api/integrations/status` (`dvhub-api`) per Loopback holen und
/// per Positivliste neu aufbauen (A-P17-7: Node rechnet sie im selben Block).
async fn integrations(_req: Request, ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let port = cfg.get("httpPort").and_then(Value::as_f64).filter(|p| *p > 0.0).map_or(80, |p| p as u16);
    let fetched = async {
        let rb =
            ctx.http.lan(reqwest::Method::GET, &format!("http://127.0.0.1:{port}/api/integrations/status")).map_err(|e| e.to_string())?;
        let mut rb = rb.timeout(std::time::Duration::from_secs(10)).header("accept", "application/json");
        if let Some(h) =
            cfg.get("allowedHosts").and_then(Value::as_array).and_then(|a| a.iter().find(|x| dvhub_config::js::truthy(Some(x))))
        {
            rb = rb.header("host", dvhub_config::js::to_js_string(Some(h)));
        }
        let res = rb.send().await.map_err(|e| dvhub_core::outbound::error_text(&e))?;
        if !res.status().is_success() {
            return Err(format!("status_{}", res.status().as_u16()));
        }
        res.json::<Value>().await.map_err(|e| dvhub_core::outbound::error_text(&e))
    };
    match fetched.await {
        Ok(v) => json(StatusCode::OK, &crate::integrations_view::mobile_integrations_view(&v)),
        Err(e) => json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": "integrations_unavailable", "detail": e })),
    }
}

/// `GET /api/mobile-link/ws` – Upgrade nur bei eingeschalteter Kopplung (Node: sonst `socket.destroy()`).
async fn ws_upgrade(req: Request, ctx: Ctx) -> Response {
    let ml = crate::shared_link(&ctx);
    let remote = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| match c.0.ip() {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string()),
        std::net::IpAddr::V4(v4) => v4.to_string(),
    });
    let Some(relay) = ml.lan_relay() else {
        // A-P17-9: statt Verbindungsabbruch eine leere 404 mit `connection: close`.
        let mut r = Response::new(axum::body::Body::empty());
        *r.status_mut() = StatusCode::NOT_FOUND;
        r.headers_mut().insert(http::header::CONNECTION, http::HeaderValue::from_static("close"));
        return r;
    };
    let (mut parts, _) = req.into_parts();
    match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(up) => crate::ws::accept(up, relay, remote),
        Err(rej) => axum::response::IntoResponse::into_response(rej),
    }
}

/// Routen der Handy-Kopplung.
pub fn mobile_routes() -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h);
    vec![
        r(Method::GET, "/api/mobile-link/status", AuthClass::LanOrToken, handler(status)).lan_group("integrations"),
        r(Method::POST, "/api/mobile-link/settings", AuthClass::UiToken, handler(settings)),
        r(Method::POST, "/api/mobile-link/pair/start", AuthClass::UiToken, handler(pair_start)),
        r(Method::POST, "/api/mobile-link/pair/approve", AuthClass::UiToken, handler(pair_approve)),
        r(Method::POST, "/api/mobile-link/pair/cancel", AuthClass::LanOrToken, handler(pair_cancel)),
        r(Method::POST, "/api/mobile-link/devices/remove", AuthClass::LanOrToken, handler(devices_remove)),
        r(Method::POST, "/api/mobile-link/devices/update", AuthClass::UiToken, handler(devices_update)),
        r(Method::GET, "/api/mobile-link/integrations", AuthClass::LanOrToken, handler(integrations)),
        // Vor der Auth-Kette wie Node (server.js 3079–3094); Prüfung im Relay per Kryptografie.
        r(Method::GET, "/api/mobile-link/ws", AuthClass::Public, handler(ws_upgrade)),
    ]
    .into_iter()
    .chain(
        // Node `routes-api.js:5521`: alles unter `/api/mobile-link/` außer `GET /status` ist nur per POST erlaubt, sonst 405.
        [Method::GET, Method::PUT, Method::DELETE, Method::PATCH]
            .into_iter()
            .map(|m| RouteDef::new(crate::PACKAGE, m, PathMatch::Prefix("/api/mobile-link/"), AuthClass::LanOrToken, handler(nur_post))),
    )
    .collect()
}

async fn nur_post(_req: Request, _ctx: Ctx) -> Response {
    json(StatusCode::METHOD_NOT_ALLOWED, &json!({ "ok": false, "error": "method_not_allowed" }))
}
