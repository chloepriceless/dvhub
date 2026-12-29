//! HTTP-Routen-Vertrag (A10): jedes Fachpaket liefert seine Routen selbst (`routes(&Ctx) -> Vec<RouteDef>` im
//! eigenen Crate), `dvhub` hängt sie ein ([`RouteTable::into_router`]), `dvhub-api` liefert die Auth-Kette ([`Authorizer`]).
//!
//! Abgleich mit Node: Node prüft `url.pathname === '/api/x' && req.method === 'GET'` (genau), `startsWith`
//! (Präfix) oder Muster mit Platzhaltern. [`PathMatch`] bildet das ab; die Reihenfolge beim Suchen ist **genau vor
//! Muster vor Präfix (längstes zuerst)**. Methode genau (kein automatisches HEAD, wie Node). Findet sich keine
//! Route, geht die Anfrage an den Rückfall (statische Dateien aus `public/`, wie Node `serveStatic`).
//!
//! Antworten in Node-Form: [`json`], [`text`], [`error_json`], [`download`] setzen die Sicherheits-Kopfzeilen
//! ([`SECURITY_HEADERS`], Node `routes-api.js` `SECURITY_HEADERS`).

use crate::Ctx;
use async_trait::async_trait;
use axum::body::Body;
use http::{HeaderValue, Method, StatusCode, header};
use std::future::Future;
use std::sync::Arc;

pub type Request = axum::extract::Request;
pub type Response = axum::response::Response;

/// Sicherheits-Kopfzeilen jeder Antwort (Node `SECURITY_HEADERS` @84694cce, wortgleich).
pub const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("X-Content-Type-Options", "nosniff"),
    ("X-Frame-Options", "DENY"),
    ("Referrer-Policy", "no-referrer"),
    ("Strict-Transport-Security", "max-age=31536000; includeSubDomains"),
    ("Permissions-Policy", "accelerometer=(), camera=(), geolocation=(), gyroscope=(), magnetometer=(), microphone=(), payment=(), usb=()"),
    ("Cross-Origin-Opener-Policy", "same-origin"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
    (
        "Content-Security-Policy",
        "default-src 'self'; script-src 'self' https://unpkg.com/swagger-ui-dist@5.11.0/; style-src 'self' https://unpkg.com/swagger-ui-dist@5.11.0/ https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com data:; img-src 'self' data: blob: https://dvhub.de https://*.tile.openstreetmap.org; connect-src 'self' https://dvhub.online; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; object-src 'none'",
    ),
];

/// Pfad-Abgleich.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathMatch {
    /// `pathname === p`.
    Exact(&'static str),
    /// `pathname.startsWith(p)`.
    Prefix(&'static str),
    /// Segmente, `:name` passt auf genau ein nicht leeres Segment (z. B. `/api/devices/:id/control`).
    Pattern(&'static str),
}

impl PathMatch {
    /// Passt der Pfad? Bei Mustern mit den Platzhalter-Werten.
    pub fn matches(&self, path: &str) -> Option<RouteParams> {
        match self {
            Self::Exact(p) => (path == *p).then(RouteParams::default),
            Self::Prefix(p) => path.starts_with(p).then(RouteParams::default),
            Self::Pattern(p) => {
                let a: Vec<&str> = p.split('/').collect();
                let b: Vec<&str> = path.split('/').collect();
                if a.len() != b.len() {
                    return None;
                }
                let mut out = RouteParams::default();
                for (x, y) in a.iter().zip(&b) {
                    if let Some(name) = x.strip_prefix(':') {
                        if y.is_empty() {
                            return None;
                        }
                        out.0.push((name.to_string(), (*y).to_string()));
                    } else if x != y {
                        return None;
                    }
                }
                Some(out)
            }
        }
    }

    fn rank(&self) -> (u8, usize) {
        match self {
            Self::Exact(_) => (0, 0),
            Self::Pattern(p) => (1, usize::MAX - p.len()),
            Self::Prefix(p) => (2, usize::MAX - p.len()),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Exact(p) | Self::Prefix(p) | Self::Pattern(p) => p,
        }
    }
}

/// Platzhalter-Werte eines Musters (als Request-Erweiterung im Handler: `req.extensions().get::<RouteParams>()`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteParams(pub Vec<(String, String)>);

impl RouteParams {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// Auth-Klasse einer Route (Node-Auth-Kette, API-INVENTAR §2.3/2.4). `dvhub-api` setzt sie im [`Authorizer`] um.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthClass {
    /// Ohne Prüfung, vor dem globalen Gate (`/healthz`, `/health`, `/`).
    Public,
    /// Globales Gate `checkAuth`: Loopback immer; LAN je `security.lanTrust` (`open`: jede Route, `restricted`: nur
    /// GET in `LAN_SAFE_ENDPOINTS` mit freigegebener Gruppe → [`RouteDef::lan_group`]); sonst Bearer.
    LanOrToken,
    /// Nur Bearer, auch im LAN und auf der Box selbst, unabhängig von `security.lanTrust`: gibt Geheimnisse heraus,
    /// ersetzt Daten oder spielt Zugangsdaten ein.
    TokenOnly,
    /// Prüft selbst: Einmal-Schein in der Adresse (`/api/db/backup/file`), den nur bekommt, wer das Token hat. Für
    /// Downloads, die der Browser direkt auf die Platte schreibt und denen er keinen `Authorization`-Kopf mitgeben kann.
    Ticket,
    /// Nur von der Box selbst (Socket und Host-Header Loopback), z. B. `/api/eos/solution-ready`.
    Loopback,
    /// Wie `LanOrToken`, zusätzlich Dienst-Aktionen erlaubt (`serviceActions`) und im Container gesperrt
    /// (`CONTAINER_REFUSED_ENDPOINTS` → 409 `container_runtime`).
    ServiceAction,
    /// Wie `LanOrToken`, zusätzlich `uiToken` im Body (Schutz gegen fremde Seiten).
    UiToken,
    /// Installateurs-Portal: prüft selbst (Portal-Sitzung `X-Installer-Session` oder Kunden-`checkAuth`).
    Installer,
    /// Messwert-Eingang: Push-Schlüssel im Header oder Bearer, **kein** LAN-Freibrief (`/api/input/push`).
    PushKey,
    /// Einrichtungsfenster: nur LAN/Loopback unter Heimnetz-Namen, nur solange `needsSetup`
    /// (`/api/setup/state`, `/api/setup/complete`).
    Bootstrap,
}

/// Was der Authorizer über eine Route weiß.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteMeta {
    pub method: Method,
    pub path: PathMatch,
    pub auth: AuthClass,
    /// Gruppe in `LAN_SAFE_ENDPOINTS` (`status`, `dashboard`, `history`, `forecast`, `integrations`), nur GET.
    pub lan_group: Option<&'static str>,
    /// Pro-Merkmal (`requirePro(req, res, FEAT)` in Node) → 403 `{error:'pro_required', feature}` ohne Lizenz.
    /// Abweichung vom Entwurf (`pro: bool`): die Kennung gehört in die Fehlerantwort.
    pub pro: Option<&'static str>,
    /// Besitzendes Paket (`dvhub-api` …) – gegen `schema/routes.json` geprüft.
    pub package: &'static str,
}

/// Ein Handler.
#[async_trait]
pub trait Handler: Send + Sync {
    async fn call(&self, req: Request, ctx: Ctx) -> Response;
}

struct FnHandler<F>(F);

#[async_trait]
impl<F, Fut> Handler for FnHandler<F>
where
    F: Fn(Request, Ctx) -> Fut + Send + Sync,
    Fut: Future<Output = Response> + Send,
{
    async fn call(&self, req: Request, ctx: Ctx) -> Response {
        (self.0)(req, ctx).await
    }
}

/// Handler aus einer async-Funktion.
pub fn handler<F, Fut>(f: F) -> Arc<dyn Handler>
where
    F: Fn(Request, Ctx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    Arc::new(FnHandler(f))
}

/// Eine Route.
#[derive(Clone)]
pub struct RouteDef {
    pub meta: RouteMeta,
    pub handler: Arc<dyn Handler>,
}

impl RouteDef {
    pub fn new(package: &'static str, method: Method, path: PathMatch, auth: AuthClass, handler: Arc<dyn Handler>) -> Self {
        Self { meta: RouteMeta { method, path, auth, lan_group: None, pro: None, package }, handler }
    }
    pub fn lan_group(mut self, g: &'static str) -> Self {
        self.meta.lan_group = Some(g);
        self
    }
    pub fn pro(mut self, feature: &'static str) -> Self {
        self.meta.pro = Some(feature);
        self
    }
}

/// Wer Routen liefert (alternativ zur freien Funktion `routes(&Ctx)` je Crate).
pub trait RouteProvider: Send + Sync {
    fn routes(&self, ctx: &Ctx) -> Vec<RouteDef>;
}

/// Auth-Kette (`dvhub-api`), Node `handleRequestInner` vor dem Routen-Teil. Ergebnis `Err(antwort)` = abgewiesen, die Antwort
/// geht unverändert raus. `&mut`, weil `Request` nicht `Sync` ist und der Authorizer Erweiterungen (Akteur, Sitzung)
/// anhängen darf.
///
/// `meta = None`: keine Route passt. Node prüft auch dann (`checkAuth` für jedes `/api/*` und `/dv/*`, Host-Prüfung
/// für alles), bevor die Anfrage bei den statischen Dateien landet – ein Unbefugter bekommt 401, nicht 404.
#[async_trait]
pub trait Authorizer: Send + Sync {
    async fn check(&self, meta: Option<&RouteMeta>, req: &mut Request, ctx: &Ctx) -> Result<(), Response>;
}

/// Platzhalter bis `dvhub-api`: `Public` immer; jede andere Route sowie jedes `/api/*`, `/dv/*` ohne Route nur von Loopback
/// (Socket). Statische Dateien frei. 401 wie Node `checkAuth`.
pub struct LoopbackOnly;

#[async_trait]
impl Authorizer for LoopbackOnly {
    async fn check(&self, meta: Option<&RouteMeta>, req: &mut Request, _ctx: &Ctx) -> Result<(), Response> {
        let path = req.uri().path();
        let needs = match meta {
            Some(m) => m.auth != AuthClass::Public,
            None => path.starts_with("/api/") || path.starts_with("/dv/"),
        };
        if !needs {
            return Ok(());
        }
        let peer = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip());
        if peer.is_some_and(|ip| ip.is_loopback()) {
            Ok(())
        } else {
            Err(json(StatusCode::UNAUTHORIZED, &serde_json::json!({ "error": "unauthorized" })))
        }
    }
}

/// Doppelte Route (gleiche Methode, gleicher Abgleich).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Route doppelt: {method} {path} ({a} und {b})")]
pub struct DuplicateRoute {
    pub method: String,
    pub path: String,
    pub a: &'static str,
    pub b: &'static str,
}

/// Alle Routen, sortiert zum Suchen.
#[derive(Clone, Default)]
pub struct RouteTable {
    routes: Vec<RouteDef>,
}

impl RouteTable {
    pub fn new(mut defs: Vec<RouteDef>) -> Result<Self, DuplicateRoute> {
        defs.sort_by_key(|d| d.meta.path.rank());
        for (i, a) in defs.iter().enumerate() {
            if let Some(b) = defs[i + 1..].iter().find(|b| b.meta.method == a.meta.method && b.meta.path == a.meta.path) {
                return Err(DuplicateRoute {
                    method: a.meta.method.to_string(),
                    path: a.meta.path.as_str().into(),
                    a: a.meta.package,
                    b: b.meta.package,
                });
            }
        }
        Ok(Self { routes: defs })
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    pub fn metas(&self) -> impl Iterator<Item = &RouteMeta> {
        self.routes.iter().map(|r| &r.meta)
    }

    /// Passende Route (siehe Modul-Doku zur Reihenfolge).
    pub fn find(&self, method: &Method, path: &str) -> Option<(&RouteDef, RouteParams)> {
        self.routes.iter().filter(|r| r.meta.method == *method).find_map(|r| r.meta.path.matches(path).map(|p| (r, p)))
    }

    /// Als axum-Router: passende Route → Auth → Handler; sonst `fallback` (statische Dateien).
    pub fn into_router(self, auth: Arc<dyn Authorizer>, ctx: Ctx, fallback: axum::Router) -> axum::Router {
        let table = Arc::new(self);
        axum::Router::new().fallback(move |mut req: Request| {
            let table = Arc::clone(&table);
            let auth = Arc::clone(&auth);
            let ctx = ctx.clone();
            let fallback = fallback.clone();
            async move {
                let path = req.uri().path().to_string();
                let method = req.method().clone();
                let found = table.find(&method, &path);
                if let Err(resp) = auth.check(found.as_ref().map(|(d, _)| &d.meta), &mut req, &ctx).await {
                    return resp;
                }
                if let Some((def, params)) = found {
                    // Node `requirePro`: Körper mit Grund vom Lizenzdienst; ein Browser auf einer Seite bekommt Klartext (#60).
                    if let Some(feature) = def.meta.pro
                        && let Some(body) = ctx.license.pro_denied_body(feature)
                    {
                        if crate::pro_page::wants_page(&path, req.headers()) {
                            return crate::pro_page::denied(&body);
                        }
                        return json(StatusCode::FORBIDDEN, &body);
                    }
                    req.extensions_mut().insert(params);
                    let h = Arc::clone(&def.handler);
                    // Speicher-Beobachtung: läuft, bis der Handler geantwortet hat.
                    let _tracked = ctx.ports.request_tracker.get().track(method.as_str(), &path, ctx.clock.now_ms());
                    return h.call(req, ctx).await;
                }
                use tower::ServiceExt;
                match fallback.oneshot(req).await {
                    Ok(r) => r,
                    Err(never) => match never {},
                }
            }
        })
    }
}

fn with_security(mut r: Response) -> Response {
    for (k, v) in SECURITY_HEADERS {
        if let (Ok(name), Ok(val)) = (header::HeaderName::try_from(*k), HeaderValue::from_str(v)) {
            r.headers_mut().insert(name, val);
        }
    }
    r
}

fn build(status: StatusCode, content_type: &str, body: Body) -> Response {
    let mut r = Response::new(body);
    *r.status_mut() = status;
    let r = with_security(r);
    let mut r = r;
    if let Ok(v) = HeaderValue::from_str(content_type) {
        r.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    r
}

/// HTML-Seite mit Sicherheits-Kopfzeilen, nie aus dem Zwischenspeicher (der Grund kann morgen wegfallen).
pub(crate) fn page(status: StatusCode, html: String) -> Response {
    let mut r = build(status, "text/html; charset=utf-8", Body::from(html));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// `URLSearchParams.get(key)` (eine Quelle für `dvhub-read` und `dvhub-optimizer`): erster Treffer, `+` = Leerzeichen, %-Folgen dekodiert (ungültige bleiben stehen),
/// kaputtes UTF-8 wird ersetzt.
pub fn search_get(query: &str, key: &str) -> Option<String> {
    fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'+' => out.push(b' '),
                b'%' if i + 2 < b.len() => match (char::from(b[i + 1]).to_digit(16), char::from(b[i + 2]).to_digit(16)) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b'%'),
                },
                c => out.push(c),
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    query.split('&').filter(|p| !p.is_empty()).find_map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (decode(k) == key).then(|| decode(v))
    })
}

/// JSON-Antwort wie Node `json(res, code, payload)`.
pub fn json(status: StatusCode, v: &serde_json::Value) -> Response {
    build(status, "application/json; charset=utf-8", Body::from(json_text(v)))
}

/// JSON-Text wie Node `JSON.stringify(v)`: Zahlen wie V8 `Number::toString` – `101` statt `101.0`,
/// `-0` → `0`, ab 1e21 und unter 1e-6 Exponentform `1e+21`/`1e-7`, sonst ausgeschrieben
/// (`123456789012345680000`). Ganzzahlen (`i64`/`u64`) und Text unverändert.
pub fn json_text(v: &serde_json::Value) -> String {
    use serde::Serialize;
    let mut out = Vec::with_capacity(128);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, JsFormatter);
    match v.serialize(&mut ser) {
        Ok(()) => String::from_utf8(out).unwrap_or_else(|_| v.to_string()),
        Err(_) => v.to_string(),
    }
}

/// `serde_json`-Formatter mit Zahlen wie `JSON.stringify`.
pub struct JsFormatter;

impl serde_json::ser::Formatter for JsFormatter {
    fn write_f64<W: ?Sized + std::io::Write>(&mut self, w: &mut W, value: f64) -> std::io::Result<()> {
        w.write_all(js_number(value).as_bytes())
    }
    fn write_f32<W: ?Sized + std::io::Write>(&mut self, w: &mut W, value: f32) -> std::io::Result<()> {
        w.write_all(js_number(f64::from(value)).as_bytes())
    }
}

/// `JSON.stringify` einer Zahl: ECMAScript `Number::toString` aus der einen Quelle
/// [`dvhub_types::js::number_to_string`], `NaN`/`±Infinity` → `null`.
pub fn js_number(x: f64) -> String {
    if !x.is_finite() {
        return "null".into();
    }
    dvhub_types::js::number_to_string(x)
}

/// Text-Antwort wie Node `text(res, code, payload)`.
pub fn text(status: StatusCode, s: impl Into<String>) -> Response {
    build(status, "text/plain; charset=utf-8", Body::from(s.into()))
}

/// Zeitkonstanter Vergleich (wie `crypto.timingSafeEqual` nach Längenprüfung).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Trägt die Anfrage das gültige API-Token (`Authorization: Bearer`)? Ohne eingerichtetes Token immer nein.
pub fn has_valid_bearer(h: &http::HeaderMap, cfg: &serde_json::Value) -> bool {
    let Some(token) = cfg.get("apiToken").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()) else { return false };
    let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    let given = auth.strip_prefix("Bearer ").map(dvhub_config::js::trim).unwrap_or("");
    !given.is_empty() && ct_eq(given.as_bytes(), token.as_bytes())
}

/// Fehler in der häufigsten Node-Form `{ ok: false, error }` (+ optionale Zusatzfelder).
pub fn error_json(status: StatusCode, error: &str, extra: Option<serde_json::Value>) -> Response {
    let mut o = serde_json::Map::new();
    o.insert("ok".into(), false.into());
    o.insert("error".into(), error.into());
    if let Some(serde_json::Value::Object(m)) = extra {
        o.extend(m);
    }
    json(status, &serde_json::Value::Object(o))
}

/// Datei zum Herunterladen (`content-disposition: attachment`), z. B. CSV/Parquet-Export.
pub fn download(filename: &str, content_type: &str, body: Body) -> Response {
    let mut r = build(StatusCode::OK, content_type, body);
    let safe: String = filename.chars().filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\').collect();
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}\"")) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    r
}

/// Platzhalter-Antwort für noch nicht portierte Routen: 501 `{ok:false, error:'not_yet_ported', route}`.
pub fn not_yet(route: &str) -> Response {
    error_json(StatusCode::NOT_IMPLEMENTED, "not_yet_ported", Some(serde_json::json!({ "route": route })))
}

/// Markiert Anfragen über den Support-Tunnel (eigener Listener 127.0.0.1:47822, Node `req.dvhubSupportTunnel`).
/// Solche Anfragen sind **nicht** „die Box selbst“: kein Loopback-Freibrief. Setzt `dvhub_api::server`; liegt
/// hier, damit jedes Paket den Akteur wie Node protokolliert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupportTunnel;

/// Node `actorContext(req)` als JSON (`actor_ip`, `actor_ua`, `actor_session`); über den Support-Tunnel
/// `actor_ua = "Support-Tunnel | <UA>"`.
pub fn actor_context(req: &Request) -> serde_json::Value {
    let header = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    let ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| match c.0.ip() {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string()),
            std::net::IpAddr::V4(v4) => v4.to_string(),
        })
        .unwrap_or_default();
    let ua = header("user-agent");
    let ua = if req.extensions().get::<SupportTunnel>().is_some() { format!("Support-Tunnel | {ua}") } else { ua.to_string() };
    let session: String = header("x-session-id").chars().take(64).collect();
    serde_json::json!({
        "actor_ip": ip,
        "actor_ua": ua.chars().take(256).collect::<String>(),
        "actor_session": if session.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(session) },
    })
}

// ── Anfrage-Hilfen: wortgleich aus `dvhub_api::{server_utils, auth}`, damit Fach-Routen sie nutzen ──

/// `MAX_BODY_BYTES` (256 KB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// `parseBody` + `readJsonBody`: leerer Körper → `{}`, kaputtes JSON → 400 `invalid_json_body`, über 256 KB →
/// 413 `body_too_large`. `Err` ist die fertige Antwort. Die Schlüssel des Körpers gehen ins Support-Protokoll.
pub async fn read_json_body(req: Request) -> Result<(http::request::Parts, serde_json::Value), Response> {
    read_json_body_limit(req, MAX_BODY_BYTES).await
}

/// Grenze für den Import einer Sicherung (Befund 14-api P1): eine Sicherung mit 150 KiB Schlüsseldateien wird
/// beim Export doppelt Base64-kodiert und liegt dann über 256 KiB; der Export prüft gegen dieselbe Grenze.
pub const MAX_IMPORT_BODY_BYTES: usize = 1024 * 1024;

/// Wie [`read_json_body`] mit eigener Grenze.
pub async fn read_json_body_limit(req: Request, limit: usize) -> Result<(http::request::Parts, serde_json::Value), Response> {
    use http_body_util::BodyExt;
    let (parts, body) = req.into_parts();
    let limited = http_body_util::Limited::new(body, limit);
    let bytes = match limited.collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return Err(json(StatusCode::PAYLOAD_TOO_LARGE, &serde_json::json!({ "ok": false, "error": "body_too_large" }))),
    };
    if bytes.is_empty() {
        return Ok((parts, serde_json::Value::Object(serde_json::Map::new())));
    }
    // Node: Buffer → utf8 (ungültige Folgen werden U+FFFD), dann JSON.parse.
    let text = String::from_utf8_lossy(&bytes);
    match dvhub_config::load::parse_json_text(&text) {
        Ok(v) => {
            crate::support_audit::record_body_keys(&v);
            Ok((parts, v))
        }
        Err(_) => Err(json(StatusCode::BAD_REQUEST, &serde_json::json!({ "ok": false, "error": "invalid_json_body" }))),
    }
}

/// `deriveClientIp(req, cfg)`: hinter einem vertrauten Proxy (`trustProxy`, `trustedProxyIps`) der letzte nicht
/// vertraute Eintrag aus `x-forwarded-for`, sonst die Socket-Adresse `raw`.
pub fn derive_client_ip(raw: &str, h: &http::HeaderMap, cfg: &serde_json::Value) -> String {
    use serde_json::Value;
    if cfg.get("trustProxy") != Some(&Value::Bool(true)) {
        return raw.to_string();
    }
    let js_string = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => dvhub_config::js::to_js_string(Some(other)),
    };
    let trusted: Vec<String> =
        cfg.get("trustedProxyIps").and_then(Value::as_array).map(|a| a.iter().map(js_string).collect()).unwrap_or_default();
    if trusted.is_empty() || !trusted.iter().any(|t| t == raw) {
        return raw.to_string();
    }
    let xff = h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    if xff.is_empty() {
        return raw.to_string();
    }
    let hops: Vec<String> = xff.split(',').map(|x| x.trim().trim_start_matches("::ffff:").to_string()).filter(|x| !x.is_empty()).collect();
    for hop in hops.iter().rev() {
        if !trusted.contains(hop) {
            return hop.clone();
        }
    }
    hops.first().cloned().unwrap_or_else(|| raw.to_string())
}

/// `inferLogLevel(event)` (server-utils.js): Wortteile `error/failed/failure/crash/fatal` → error,
/// `warn/warning/stale/rejected/skipped/rollback` → warn, sonst info.
pub fn infer_severity(event: &str) -> crate::Severity {
    let e = event.to_lowercase();
    let has = |words: &[&str]| e.split('_').any(|t| words.contains(&t));
    if has(&["error", "failed", "failure", "crash", "fatal"]) {
        crate::Severity::Error
    } else if has(&["warn", "warning", "stale", "rejected", "skipped", "rollback"]) {
        crate::Severity::Warn
    } else {
        crate::Severity::Info
    }
}

/// `actorContext(req)`-JSON → [`crate::Actor`] (leer → `None`).
pub fn actor_from_json(v: &serde_json::Value) -> Option<crate::Actor> {
    let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    let a = crate::Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") };
    (a.ip.is_some() || a.ua.is_some() || a.session.is_some()).then_some(a)
}

/// Node `pushLog(event, details, { ...actorContext(req), severity })`: Absender in eigene Spalten (nicht in die
/// Details), Schwere ausdrücklich oder aus dem Ereignisnamen. Den Protokoll-Zähler (`metrics::audit_log_entry`) führt
/// `dvhub_api::server_utils::push_log` zusätzlich (`dvhub-api`).
pub fn push_log(ctx: &Ctx, event: &str, details: serde_json::Value, actor: Option<&serde_json::Value>, severity: Option<crate::Severity>) {
    let sev = severity.unwrap_or_else(|| infer_severity(event));
    match actor.and_then(actor_from_json) {
        Some(a) => ctx.events.push_by(event, details, sev, a),
        None => ctx.events.push(event, details, sev),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// Anfrage-Hilfen wie `dvhub-api` (Node `readJsonBody`, `deriveClientIp`, `inferLogLevel`).
    #[tokio::test]
    async fn anfrage_hilfen_wie_node() {
        let req = |b: Vec<u8>| axum::extract::Request::builder().uri("/x").body(Body::from(b)).unwrap_or_default();
        assert_eq!(read_json_body(req(vec![])).await.map(|(_, v)| v).ok(), Some(serde_json::json!({})));
        assert_eq!(read_json_body(req(b"{\"a\":1}".to_vec())).await.map(|(_, v)| v).ok(), Some(serde_json::json!({"a": 1})));
        assert_eq!(read_json_body(req(b"{".to_vec())).await.err().map(|r| r.status()), Some(StatusCode::BAD_REQUEST));
        let gross = read_json_body(req(vec![b' '; MAX_BODY_BYTES + 1])).await;
        assert_eq!(gross.err().map(|r| r.status()), Some(StatusCode::PAYLOAD_TOO_LARGE));

        let mut h = http::HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4, ::ffff:10.0.0.9"));
        let cfg = serde_json::json!({ "trustProxy": true, "trustedProxyIps": ["10.0.0.1", "10.0.0.9"] });
        assert_eq!(derive_client_ip("10.0.0.1", &h, &cfg), "1.2.3.4");
        assert_eq!(derive_client_ip("10.0.0.2", &h, &cfg), "10.0.0.2");
        assert_eq!(derive_client_ip("10.0.0.1", &h, &serde_json::json!({ "trustProxy": "true" })), "10.0.0.1");

        assert_eq!(infer_severity("export_failed"), crate::Severity::Error);
        assert_eq!(infer_severity("Import_Skipped"), crate::Severity::Warn);
        assert_eq!(infer_severity("failedimport"), crate::Severity::Info);
        assert!(actor_from_json(&serde_json::json!({ "actor_ip": "", "actor_session": null })).is_none());
        assert_eq!(actor_from_json(&serde_json::json!({ "actor_ua": "x" })).and_then(|a| a.ua).as_deref(), Some("x"));
    }

    fn ok_handler(tag: &'static str) -> Arc<dyn Handler> {
        handler(move |req: Request, _ctx: Ctx| async move {
            let id = req.extensions().get::<RouteParams>().and_then(|p| p.get("id")).unwrap_or("").to_string();
            json(StatusCode::OK, &serde_json::json!({ "route": tag, "id": id }))
        })
    }

    fn ctx() -> Ctx {
        Ctx::for_tests(crate::empty_config("/x/config.json"), Arc::new(crate::FakeClock::new(0)), crate::Paths::for_tests("/x"))
    }

    #[test]
    fn abgleich_und_reihenfolge() {
        let t = RouteTable::new(vec![
            RouteDef::new("P08", Method::GET, PathMatch::Prefix("/api/devices/"), AuthClass::LanOrToken, ok_handler("prefix")),
            RouteDef::new("P08", Method::GET, PathMatch::Pattern("/api/devices/:id"), AuthClass::LanOrToken, ok_handler("pattern")),
            RouteDef::new("P08", Method::GET, PathMatch::Exact("/api/devices/scan"), AuthClass::LanOrToken, ok_handler("exact")),
        ])
        .expect("eindeutig");
        let tag = |p: &str| t.find(&Method::GET, p).map(|(d, _)| d.meta.path.clone());
        assert_eq!(tag("/api/devices/scan"), Some(PathMatch::Exact("/api/devices/scan")));
        assert_eq!(tag("/api/devices/wb1"), Some(PathMatch::Pattern("/api/devices/:id")));
        assert_eq!(tag("/api/devices/wb1/x"), Some(PathMatch::Prefix("/api/devices/")));
        assert!(t.find(&Method::POST, "/api/devices/scan").is_none(), "Methode genau");
        assert!(t.find(&Method::GET, "/api/devices/").is_some_and(|(d, _)| d.meta.path == PathMatch::Prefix("/api/devices/")));
        let dup = RouteTable::new(vec![
            RouteDef::new("P02", Method::GET, PathMatch::Exact("/api/x"), AuthClass::LanOrToken, ok_handler("a")),
            RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/x"), AuthClass::LanOrToken, ok_handler("b")),
        ]);
        assert!(dup.is_err());
    }

    #[tokio::test]
    async fn router_auth_pro_und_rueckfall() {
        let t = RouteTable::new(vec![
            RouteDef::new("P15", Method::GET, PathMatch::Exact("/healthz"), AuthClass::Public, ok_handler("health")),
            RouteDef::new("P08", Method::GET, PathMatch::Pattern("/api/devices/:id"), AuthClass::LanOrToken, ok_handler("dev")),
            RouteDef::new("P17", Method::GET, PathMatch::Exact("/api/family/status"), AuthClass::LanOrToken, ok_handler("fam"))
                .pro("family-dashboard"),
        ])
        .expect("eindeutig");
        let fallback = axum::Router::new().fallback(|| async { text(StatusCode::NOT_FOUND, "not found") });
        let app = t.into_router(Arc::new(LoopbackOnly), ctx(), fallback);
        let call = |uri: &str, peer: Option<&str>| {
            let mut req = http::Request::builder().uri(uri).body(Body::empty()).expect("req");
            if let Some(p) = peer {
                req.extensions_mut().insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(p.parse().expect("addr")));
            }
            app.clone().oneshot(req)
        };
        let r = call("/healthz", None).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get("x-frame-options").map(|v| v.as_bytes()), Some(&b"DENY"[..]));
        let r = call("/api/devices/wb7", Some("192.168.1.9:5000")).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "Platzhalter-Auth: nur Loopback");
        let r = call("/api/devices/wb7", Some("127.0.0.1:5000")).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::OK);
        let body = r.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).ok(), Some(serde_json::json!({"route": "dev", "id": "wb7"})));
        let r = call("/api/family/status", Some("127.0.0.1:5000")).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "ohne Lizenz pro_required");
        let r = call("/index.html", None).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "Rückfall statisch");
        let r = call("/api/gibtsnicht", Some("192.168.1.9:5000")).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "ohne Route: erst Auth, dann 404");
    }

    /// Pro-403 mit Grund vom Lizenzdienst, und die Anfrage läuft, solange der Handler
    /// arbeitet.
    #[tokio::test]
    async fn pro_grund_und_anfrage_merker() {
        use std::sync::Mutex;
        struct Lic;
        impl crate::ports::LicenseView for Lic {
            fn status(&self) -> crate::ports::LicenseStatus {
                crate::ports::LicenseStatus::default()
            }
            fn pro_denied_body(&self, _f: &str) -> Option<serde_json::Value> {
                Some(serde_json::json!({ "error": "pro_required", "feature": "unknown", "reason": "capacity_exceeded" }))
            }
        }
        #[derive(Default)]
        struct Merker(Arc<Mutex<Vec<String>>>);
        struct Guard(Arc<Mutex<Vec<String>>>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.lock().expect("m").push("ende".into());
            }
        }
        impl crate::ports::RequestTracker for Merker {
            fn track(&self, m: &str, p: &str, _now: i64) -> Option<Box<dyn std::any::Any + Send>> {
                self.0.lock().expect("m").push(format!("{m} {p}"));
                Some(Box::new(Guard(Arc::clone(&self.0))))
            }
        }
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut c = ctx();
        c.license = Arc::new(Lic);
        c.ports.request_tracker.install(Arc::new(Merker(Arc::clone(&log))));
        let seen = Arc::clone(&log);
        let h = handler(move |_r: Request, _c: Ctx| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().expect("m").push("handler".into());
                text(StatusCode::OK, "ok")
            }
        });
        let t = RouteTable::new(vec![
            RouteDef::new("P15", Method::GET, PathMatch::Exact("/a"), AuthClass::Public, h),
            RouteDef::new("P17", Method::GET, PathMatch::Exact("/p"), AuthClass::Public, ok_handler("p")).pro("family-dashboard"),
        ])
        .expect("eindeutig");
        let app = t.into_router(Arc::new(LoopbackOnly), c, axum::Router::new());
        let req = |u: &str| http::Request::builder().uri(u).body(Body::empty()).expect("req");
        let r = app.clone().oneshot(req("/p")).await.expect("antwort");
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let body = r.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).ok(),
            Some(serde_json::json!({ "error": "pro_required", "feature": "unknown", "reason": "capacity_exceeded" }))
        );
        assert!(log.lock().expect("m").is_empty(), "abgelehnte Pro-Anfrage nicht gemerkt");
        assert_eq!(app.oneshot(req("/a")).await.expect("antwort").status(), StatusCode::OK);
        assert_eq!(*log.lock().expect("m"), vec!["GET /a".to_string(), "handler".into(), "ende".into()]);
    }

    /// Issue #60: eine gesperrte SEITE gibt dem Browser eine Seite (weiter 403), APIs bleiben JSON.
    #[tokio::test]
    async fn pro_sperre_als_seite_nur_fuer_den_browser() {
        struct Lic(Option<&'static str>);
        impl crate::ports::LicenseView for Lic {
            fn status(&self) -> crate::ports::LicenseStatus {
                crate::ports::LicenseStatus::default()
            }
            fn pro_denied_body(&self, f: &str) -> Option<serde_json::Value> {
                let mut b = serde_json::json!({ "error": "pro_required", "feature": f });
                if let Some(r) = self.0 {
                    b["reason"] = r.into();
                    b["maxKwp"] = serde_json::json!(29.5);
                }
                Some(b)
            }
        }
        async fn call(reason: Option<&'static str>, uri: &str, accept: Option<&str>) -> (StatusCode, String, String) {
            let mut c = ctx();
            c.license = Arc::new(Lic(reason));
            let t = RouteTable::new(
                ["/family", "/family.html", "/api/family/status"]
                    .into_iter()
                    .map(|p| {
                        RouteDef::new("P17", Method::GET, PathMatch::Exact(p), AuthClass::Public, ok_handler("GEHEIM"))
                            .pro("family-dashboard")
                    })
                    .collect(),
            )
            .expect("eindeutig");
            let app = t.into_router(Arc::new(LoopbackOnly), c, axum::Router::new());
            let mut req = http::Request::builder().uri(uri);
            if let Some(a) = accept {
                req = req.header(header::ACCEPT, a);
            }
            let r = app.oneshot(req.body(Body::empty()).expect("req")).await.expect("antwort");
            let status = r.status();
            let typ = r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            assert!(r.headers().contains_key("content-security-policy"));
            let body = r.into_body().collect().await.expect("body").to_bytes();
            (status, typ, String::from_utf8_lossy(&body).into_owned())
        }
        const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
        for uri in ["/family", "/family.html"] {
            let (status, typ, body) = call(None, uri, Some(BROWSER)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(typ.starts_with("text/html"), "{typ}: {body}");
            assert!(body.contains("Das Familiendashboard braucht DVhub Pro."), "{body}");
            assert!(body.contains("href=\"/settings.html#license\"") && body.contains("Lizenz aktivieren"));
            assert!(body.contains("href=\"/\""), "Weg zurück zum Leitstand");
            assert!(!body.contains("GEHEIM") && !body.contains("style="), "Sperre hält, CSP ohne Inline-Stil");
        }
        for (reason, erwartet) in [
            ("license_unverified_offline", "nicht online prüfen"),
            ("bound_to_other_box", "nicht an diese Box gebunden"),
            ("machine_slot_taken", "nicht an diese Box gebunden"),
            ("adopted_from_other_box", "nicht an diese Box gebunden"),
            ("capacity_exceeded", "größer, als deine Lizenz erlaubt (bis 29,5 kWp)"),
            ("plant_exceeds_license", "Gemessen wurde mehr PV-Leistung, als deine Lizenz erlaubt (bis 29,5 kWp)"),
            ("<neu>", "mit deiner Lizenz gerade nicht verfügbar"),
        ] {
            let (_, _, body) = call(Some(reason), "/family", Some(BROWSER)).await;
            assert!(body.contains(erwartet) && body.contains("Zur Lizenz"), "{reason}: {body}");
            assert!(!body.contains("braucht DVhub Pro") && !body.contains("<neu>"), "{reason}: {body}");
        }
        for (uri, accept) in [
            ("/family", None),
            ("/family", Some("*/*")),
            ("/family", Some("application/json")),
            ("/family.html", Some("application/json, text/html")),
            ("/api/family/status", Some(BROWSER)),
        ] {
            let (status, typ, body) = call(None, uri, accept).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(typ.starts_with("application/json"), "{uri} {accept:?}: {typ}");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&body).ok(),
                Some(serde_json::json!({ "error": "pro_required", "feature": "family-dashboard" }))
            );
        }
    }

    #[test]
    fn antworten_in_node_form() {
        let r = error_json(StatusCode::BAD_REQUEST, "bad_input", Some(serde_json::json!({"field": "x"})));
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(r.headers().get(header::CONTENT_TYPE).map(|v| v.as_bytes()), Some(&b"application/json; charset=utf-8"[..]));
        let d = download("export \"x\".csv", "text/csv; charset=utf-8", Body::empty());
        assert_eq!(d.headers().get(header::CONTENT_DISPOSITION).map(|v| v.as_bytes()), Some(&b"attachment; filename=\"exportx.csv\""[..]));
    }
}

#[cfg(test)]
mod search_get_tests {
    use super::search_get;

    #[test]
    fn query_randwerte() {
        assert_eq!(search_get("", "a"), None);
        assert_eq!(search_get("a", "a").as_deref(), Some(""));
        assert_eq!(search_get("a=", "a").as_deref(), Some(""));
        assert_eq!(search_get("&&a=1", "a").as_deref(), Some("1"));
        assert_eq!(search_get("a=1&a=2", "a").as_deref(), Some("1"));
        assert_eq!(search_get("a=1=2", "a").as_deref(), Some("1=2"));
        assert_eq!(search_get("a=%41", "a").as_deref(), Some("A"));
        assert_eq!(search_get("a=%4", "a").as_deref(), Some("%4"));
        assert_eq!(search_get("a=%zz", "a").as_deref(), Some("%zz"));
        assert_eq!(search_get("a=%", "a").as_deref(), Some("%"));
        assert_eq!(search_get("a=1+2", "a").as_deref(), Some("1 2"));
        assert_eq!(search_get("%61=x", "a").as_deref(), Some("x"));
        assert_eq!(search_get("a=%ff", "a").as_deref(), Some("\u{fffd}"));
        assert_eq!(search_get("a=%C3%A4", "a").as_deref(), Some("ä"));
        assert_eq!(search_get("b=1", "a"), None);
    }
}
