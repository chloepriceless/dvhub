//! HTTP-Routen von `dvhub-sungrow` (`routes-api.js` @84694cce: `/api/sungrow/*`). Pfad, Methode und Auth wie
//! `schema/routes.json`.
//!
//! `POST /api/sungrow/release` (Node `routes-api.js:4357`): „Sungrow freigeben“ (H-7, Option A) – nimmt den
//! Forced/External-Betrieb am Master (und Slave) unabhängig vom Besitz-Merker zurück. Erfordert `confirm: true`.
//! Den Aktuator stellt der Sungrow-Dienst in [`active`] ein; fehlt er, antwortet die Route wie Node ohne
//! `ctx.sungrowEms` mit 409 `sungrow_not_active`.

use crate::PACKAGE;
use crate::sungrow::ems::SungrowEms;
use dvhub_core::http::{Request, Response, handler, json};
use dvhub_core::{Actor, AuthClass, Ctx, PathMatch, RouteDef, Severity};
use http::{Method, StatusCode, header};
use serde_json::{Map, Value};
use std::sync::{Arc, OnceLock, RwLock};

/// Größte Anfrage (Node `MAX_BODY_BYTES`).
const MAX_BODY_BYTES: usize = 256 * 1024;

/// Platz für den laufenden Sungrow-Aktuator (Master; der Slave hängt an ihm).
pub type SungrowSlot = Arc<RwLock<Option<Arc<SungrowEms>>>>;

/// Der prozessweite Platz, den der Sungrow-Dienst füllt und die Route liest.
pub fn active() -> &'static SungrowSlot {
    static SLOT: OnceLock<SungrowSlot> = OnceLock::new();
    SLOT.get_or_init(|| Arc::new(RwLock::new(None)))
}

/// Routen dieses Pakets am prozessweiten Platz.
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    routes_with(Arc::clone(active()))
}

/// Routen mit eigenem Platz (Tests).
pub fn routes_with(slot: SungrowSlot) -> Vec<RouteDef> {
    vec![RouteDef::new(
        PACKAGE,
        Method::POST,
        PathMatch::Exact("/api/sungrow/release"),
        AuthClass::LanOrToken,
        handler(move |req: Request, ctx: Ctx| {
            let slot = Arc::clone(&slot);
            async move { release(&slot, &ctx, req).await }
        }),
    )]
}

/// Node `actorContext(req)` für das Protokoll.
fn actor(req: &Request) -> Actor {
    let ip = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_canonical().to_string());
    let hv = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    let ua: String = hv(header::USER_AGENT.as_str()).chars().take(256).collect();
    let session: String = hv("x-session-id").chars().take(64).collect();
    Actor { ip, ua: Some(ua), session: (!session.is_empty()).then_some(session) }
}

fn field(v: &Value, k: &str) -> Value {
    match v.get(k) {
        None | Some(Value::Null) => Value::Null,
        Some(x) => x.clone(),
    }
}

/// `POST /api/sungrow/release`.
pub async fn release(slot: &SungrowSlot, ctx: &Ctx, req: Request) -> Response {
    let who = actor(&req);
    // Node `parseBody`: leer → {}, kaputt oder zu groß → 400 `invalid_json`.
    let body: Value = match axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await {
        Ok(b) if b.is_empty() => Value::Object(Map::new()),
        Ok(b) => match serde_json::from_slice(&b) {
            Ok(v) => v,
            Err(_) => return json(StatusCode::BAD_REQUEST, &serde_json::json!({ "ok": false, "error": "invalid_json" })),
        },
        Err(_) => return json(StatusCode::BAD_REQUEST, &serde_json::json!({ "ok": false, "error": "invalid_json" })),
    };
    if body.get("confirm") != Some(&Value::Bool(true)) {
        return json(StatusCode::BAD_REQUEST, &serde_json::json!({ "ok": false, "error": "confirm_required" }));
    }
    let ems = slot.read().ok().and_then(|g| g.clone());
    let Some(ems) = ems else {
        return json(StatusCode::CONFLICT, &serde_json::json!({ "ok": false, "error": "sungrow_not_active" }));
    };
    let result = ems.force_release("manual_release", None).await;
    let not_sent = result.get("sent") == Some(&Value::Bool(false));
    let ok = result.get("ok") == Some(&Value::Bool(true));
    let pending = result.get("pending") == Some(&Value::Bool(true));
    let device = match result.get("device") {
        Some(Value::Null) | None => Value::Null,
        Some(Value::Bool(false)) => Value::Null,
        Some(x) => x.clone(),
    };
    let error = match result.get("error") {
        Some(Value::String(s)) if s.is_empty() => Value::Null,
        Some(Value::Bool(false)) | None => Value::Null,
        Some(x) => x.clone(),
    };
    let mut log = serde_json::json!({ "ok": ok, "pending": pending });
    if not_sent {
        log["sent"] = Value::Bool(false);
        log["error"] = error.clone();
    }
    log["device"] = device.clone();
    ctx.events.push_by("sungrow_manual_release", log, Severity::Info, who);
    let mut out = serde_json::json!({
        "ok": ok, "pending": pending, "retryAt": field(&result, "retryAt"), "device": device, "error": error,
        "requestedAt": field(&result, "requestedAt"),
    });
    if not_sent {
        out["ok"] = Value::Bool(false);
        out["sent"] = Value::Bool(false);
        return json(StatusCode::CONFLICT, &out);
    }
    json(StatusCode::OK, &out)
}
