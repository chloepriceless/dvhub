//! `routes-api.js` `delegateToInternal` (@84694cce, 3060–3100) + Delegations-Tabelle (2994–3001) +
//! `INSTALLER_SUPPORT_ROUTES` (3017–3023) – die gemeinsame Basis der `/api/installer/*`-Delegierungen
//! (Ledger A-P16-30…35). Die Gates liegen in [`crate::installer_portal`] (Portal aus @3107, Sitzung
//! @3113, Lizenz @3326–3331); hier bleibt nur die Loopback-Delegierung selbst:
//!
//! * 3067–3069: Header `authorization: 'Bearer ' + apiToken` und `x-dvhub-installer: '1'`;
//! * Timeout 20 s; Scheitern des Aufrufs → 502 `installer_delegate_failed` (@3090);
//! * ~3034–3036: `host: req.headers.host || \`127.0.0.1:${port}\`` – der Host-Header der
//!   Eingangsanfrage wird gespiegelt (Host-Allowlist des Servers), sonst Fallback auf den Loopback;
//! * ~3055: `'content-type': up.headers['content-type'] || 'application/json'` – fehlt der Header
//!   der Upstream-Antwort, wird sie mit `application/json` weitergereicht;
//! * 3079–3085: Status + Body des Upstreams gehen unverändert durch (auch `pro_required` 403);
//! * 3344–3346: `const search = (method === 'GET') ? (url.search || '') : '';` – Query nur bei GET;
//! * 3343–3348: POST: `body = await readJsonBody` und JSON-Weitergabe mit `content-type:
//!   application/json` (`content-length` setzt der HTTP-Client, Node-Zeile 3347).
//!
//! Delegations-Ziel ist dieselbe Box: `http://127.0.0.1:<httpPort>`; der Port steht in der
//! effektiven Konfig unter `httpPort` (Vorgabe 8080 – derselbe Port, auf dem `serve` lauscht).
//!
//! Zitat-Quelle: die routes-api.js-Zeilennummern stammen aus dem Ledger; die Nachbesserung hat die
//! Stellen zusätzlich an der Arbeitskopie `~/Projects/DVhub/dvhub/routes-api.js` verifiziert (Zeilen
//! dort: `delegateToInternal` ~3032–3072, `installerSessionGate` ~3077–3091, Delegations-Zweig mit
//! Body-Normalisierung ~3311–3326).

use crate::web::{clip, push_log};
use dvhub_core::Ctx;
use dvhub_core::http::Response;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;

/// Node-Timeout der Delegierung (routes-api.js 3060–3100): 20 s.
pub const TIMEOUT: Duration = Duration::from_secs(20);
/// Node (routes-api.js ~3092): „Update einspielen“ läuft synchron (git, npm, Migrationen) – 10 min statt 20 s.
pub const UPDATE_APPLY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Node `x-dvhub-installer: '1'` (routes-api.js 3067–3069).
pub const INSTALLER_MARKER: &str = "1";
/// Vorgabe-Port für das Ziel derselben Box (`httpPort`, wie `serve`: „Port aus `httpPort` (Vorgabe 8080)“).
const DEFAULT_HTTP_PORT: u16 = 8080;

/// Ein Delegations-Eintrag der `INSTALLER_DELEGATE`-Tabelle (routes-api.js 2994–3001).
/// Kein `Copy`: das Feld `method` hat den Typ `http::Method`, der nicht `Copy` ist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegate {
    /// Internes Ziel (Wert der Tabelle), z. B. `/api/status`.
    pub path: &'static str,
    /// Methode des Delegations-Eintrags (bei POST keine Query, 3344–3346).
    pub method: Method,
    /// `INSTALLER_SUPPORT_ROUTES` (routes-api.js 3017–3023): `true` → Lizenz-Gate
    /// `isSupportEligible` (3326–3331), `false` → `isProActive`.
    pub support_route: bool,
    /// Ohne Lizenzprüfung erlaubt (Node: `target === '/api/license/activate'`, Lizenz einspielen geht ohne Pro).
    pub license_free: bool,
}

/// Die `INSTALLER_DELEGATE`-Tabelle samt `INSTALLER_SUPPORT_ROUTES`-Mitgliedschaft
/// (routes-api.js 2994–3001, 3017–3023). Verdrahtet: [`crate::installer_portal`] meldet jeden
/// Eintrag als eigene `/api/installer/*`-Route (AuthClass::Installer wie die übrigen Portalrouten).
pub const DELEGATES: &[(&str, Delegate)] = &[
    ("/api/installer/status", Delegate { path: "/api/status", method: Method::GET, support_route: false, license_free: false }),
    (
        "/api/installer/history/summary",
        Delegate { path: "/api/history/summary", method: Method::GET, support_route: false, license_free: false },
    ),
    ("/api/installer/history/raw", Delegate { path: "/api/history/raw", method: Method::GET, support_route: false, license_free: false }),
    (
        "/api/installer/updates/check",
        Delegate { path: "/api/admin/update/check", method: Method::GET, support_route: true, license_free: false },
    ),
    (
        "/api/installer/support-tunnel/status",
        Delegate { path: "/api/support/tunnel/status", method: Method::GET, support_route: true, license_free: false },
    ),
    (
        "/api/installer/updates/apply",
        Delegate { path: "/api/admin/update/apply", method: Method::POST, support_route: true, license_free: false },
    ),
    (
        "/api/installer/support-tunnel/open",
        Delegate { path: "/api/support/tunnel/open", method: Method::POST, support_route: true, license_free: false },
    ),
    (
        "/api/installer/support-tunnel/close",
        Delegate { path: "/api/support/tunnel/close", method: Method::POST, support_route: true, license_free: false },
    ),
    (
        "/api/installer/license/activate",
        Delegate { path: "/api/license/activate", method: Method::POST, support_route: false, license_free: true },
    ),
];

/// Node `installer_delegate_failed` (Arbeitskopie ~3060–3063, Ledger @3090): Protokolleintrag
/// `pushLog('installer_delegate_failed', { path: targetPath, error: String(e.message || e).slice(0, 200) })`
/// plus 502 `{ ok: false, error: 'installer_delegate_failed' }`.
fn delegate_failed(ctx: &Ctx, target: &str, error: &str) -> Response {
    push_log(ctx, "installer_delegate_failed", json!({ "path": target, "error": clip(Some(&json!(error)), 200) }));
    crate::web::json_res(502, &json!({ "ok": false, "error": "installer_delegate_failed" }))
}

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// Ein wiederverwendeter Client (Nachbesserung 2 – nicht je Aufruf neu bauen): `.no_proxy()` hält den
/// `authorization: Bearer`-Token (~3040) von Umgebungs-Proxies fern; `redirect(Policy::none())`, weil
/// Node `http.request` (~3047) keinen Redirects folgt – ein 3xx soll nicht als Antwort durchkommen und
/// der Token nicht an ein Redirect-Ziel gehen.
fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().expect("reqwest-Client baut ohne Fehler")
    })
}

/// Der Port, auf dem DVhub tatsächlich lauscht: der gebundene aus dem Kontext, nur ohne den
/// (Tests, vor dem Start) der konfigurierte. Wichtig bei `--listen` mit anderem Port, damit weder Befehle noch der
/// API-Token bei einem fremden lokalen Dienst landen.
pub(crate) fn local_port(ctx: &Ctx) -> u16 {
    ctx.ports.serve_info.http_port().filter(|p| *p != 0).unwrap_or_else(|| delegate_port(&ctx.config.effective()))
}

/// Port des eigenen HTTP-Servers aus der effektiven Konfig (`httpPort`, sonst 8080).
fn delegate_port(cfg: &Value) -> u16 {
    cfg.get("httpPort")
        .and_then(Value::as_f64)
        .filter(|p| p.is_finite() && *p >= 1.0 && *p <= 65535.0)
        .map_or(DEFAULT_HTTP_PORT, |p| p as u16)
}

/// Node ~3034–3036: `host: req.headers.host || \`127.0.0.1:${port}\`` – der Host-Header der
/// Eingangsanfrage wird gespiegelt, damit die Host-Allowlist-Prüfung des Servers nicht scheitert
/// (`dvhub-api` `auth.rs` prüft `allowedHosts` vor dem Token-Gate); ohne eigenen Host-Header gilt
/// der Loopback-Fallback auf das Delegations-Ziel. Verdrahtet: `installer_portal::delegate_route`
/// füllt [`delegate_to_internal`] damit.
pub fn host_of(headers: &HeaderMap, ctx: &Ctx) -> String {
    headers.get(header::HOST).and_then(|v| v.to_str().ok()).map(str::to_string).unwrap_or_else(|| format!("127.0.0.1:{}", local_port(ctx)))
}

/// Node `delegateToInternal` (routes-api.js 3060–3100): Loopback-Aufruf der eigenen `/api/...`-Route
/// mit `authorization: 'Bearer ' + apiToken` und `x-dvhub-installer: 1` (3067–3069), Timeout 20 s;
/// Fehler → 502 `installer_delegate_failed` (3090), sonst Status + Body unverändert durchgereicht
/// (3079–3085). `search` ist die `url.search` inkl. führendem `?` (nur bei GET, 3344–3346);
/// `body` der JSON-Körper für POST (3343–3348).
pub async fn delegate_to_internal(ctx: &Ctx, method: &Method, host: &str, target: &str, search: &str, body: Option<&Value>) -> Response {
    let cfg = ctx.config.effective();
    let token = cfg.get("apiToken").and_then(Value::as_str).unwrap_or("");
    let url = format!("http://127.0.0.1:{}{target}{search}", local_port(ctx));
    let reqwest_method = match *method {
        Method::POST => reqwest::Method::POST,
        _ => reqwest::Method::GET,
    };
    let mut rb = client()
        .request(reqwest_method, &url)
        .timeout(if target == "/api/admin/update/apply" { UPDATE_APPLY_TIMEOUT } else { TIMEOUT })
        .header(header::HOST, host)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(HeaderName::from_static("x-dvhub-installer"), INSTALLER_MARKER);
    // Node ~3317: `const out = { ...(parsed && typeof parsed === 'object' ? parsed : {}) };` – ein Körper,
    // der kein JSON-Objekt ist (Array, String, Zahl, `null`), geht wie bei Node als `{}` weiter
    // (Nachbesserung 3); leere bodies kommen bereits als `{}` aus `parse_body`.
    let body_out = body.map(|b| if b.is_object() { b.clone() } else { json!({}) });
    if let Some(b) = &body_out {
        rb = rb.header(header::CONTENT_TYPE, "application/json").body(dvhub_core::http::json_text(b));
    }
    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => return delegate_failed(ctx, target, &dvhub_core::outbound::error_text(&e)),
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    // Node ~3055: `'content-type': up.headers['content-type'] || 'application/json'` – ohne Header
    // der Upstream-Antwort gilt `application/json` als Default.
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| "application/json".to_string());
    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => return delegate_failed(ctx, target, &dvhub_core::outbound::error_text(&e)),
    };
    // Echter `dvhub_core::http::Response`-Aufbau (axum-Body), gebaut wie `dvhub_core::http::build`
    // (`Response::new` + `status_mut`) – nicht `Response::builder()`.
    let mut out = Response::new(axum::body::Body::from(bytes.to_vec()));
    *out.status_mut() = status;
    if let Ok(v) = HeaderValue::from_str(&content_type) {
        out.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    out
}
