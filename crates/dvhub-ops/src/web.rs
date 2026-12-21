//! Gemeinsame Helfer der `dvhub-ops`-Routen: Körper lesen (Node `parseBody`), Antworten, Akteur (`actorContext`), Ziel-
//! Prüfungen (`classifyHost`, `isAllowedOutboundUrl`, `sameOrigin`), Raten-Bremse der Test-Sendungen
//! (`checkProviderRateLimit`) und der Weg zum Speichern der Konfig (`ctx.saveAndApplyConfig`).
//!
//! Die Gegenstücke in `dvhub-api` darf dieses Fach-Crate nicht benutzen (CI-Regel „Fach-Crates nur über
//! Ports“); doppelte kleine Helfer sind gemeldet.

use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::http::{Request, Response};
use http::StatusCode;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Node `MAX_BODY_BYTES` (256 KB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// Fehler beim Lesen des Körpers (Node: `statusCode` 413 bzw. 400 am Fehler).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyError {
    TooLarge,
    InvalidJson,
}

/// Node `parseBody(req)`: leer → `{}`, sonst `JSON.parse` (ungültiges UTF-8 wird U+FFFD wie `Buffer#toString`).
pub async fn parse_body(req: Request) -> Result<(http::request::Parts, Value), BodyError> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES).await.map_err(|_| BodyError::TooLarge)?;
    if bytes.is_empty() {
        return Ok((parts, Value::Object(Map::new())));
    }
    let text = String::from_utf8_lossy(&bytes);
    let v = dvhub_config::load::parse_json_text(&text).map_err(|_| BodyError::InvalidJson)?;
    // Feldnamen fürs Fern-Support-Protokoll (Node `readJsonBody` → `req.dvhubBodyKeys`).
    dvhub_core::support_audit::record_body_keys(&v);
    Ok((parts, v))
}

/// `json(res, status, body)` (mit `charset`; Build-Kennung setzt die Hülle).
pub fn json_res(status: u16, body: &Value) -> Response {
    dvhub_core::http::json(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), body)
}

/// Node `actorContext(req)` – `{ actor_ip, actor_ua, actor_session }`; über den Fern-Support-Tunnel
/// `actor_ua = "Support-Tunnel | <UA>"` (wie `dvhub_core::http::actor_context`, hier auf den Teilen der Anfrage).
pub fn actor_context(parts: &http::request::Parts) -> Value {
    let h = |k: &str| parts.headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let ip = parts
        .extensions
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|c| match c.0.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string()),
            IpAddr::V4(v4) => v4.to_string(),
        })
        .unwrap_or_default();
    let session: String = h("x-session-id").chars().take(64).collect();
    json!({
        "actor_ip": ip,
        "actor_ua": if is_support_tunnel(&parts.extensions) { format!("Support-Tunnel | {}", h("user-agent")) } else { h("user-agent") }
            .chars().take(256).collect::<String>(),
        "actor_session": if session.is_empty() { Value::Null } else { Value::String(session) },
    })
}

/// Ereignis mit Akteur (Node `pushLog(event, details, actorContext(req))`).
pub fn push_log_by(ctx: &Ctx, event: &str, details: Value, actor: &Value) {
    let s = |k: &str| actor.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    let a = dvhub_core::Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") };
    ctx.events.push_by(event, details, infer_severity(event), a);
}

/// Eine Zeile wie Node `state.log` (Gegenstück `dvhub_api::log_routes::log_row`): `{ ts, event, level, ...details }`.
pub fn log_row(e: &dvhub_core::LogEntry) -> Value {
    let level = match e.severity {
        dvhub_core::Severity::Debug => "debug",
        dvhub_core::Severity::Info => "info",
        dvhub_core::Severity::Warn => "warn",
        dvhub_core::Severity::Error => "error",
        dvhub_core::Severity::Critical => "critical",
    };
    let mut m = Map::new();
    m.insert("ts".into(), crate::jsdate::iso(e.ts_ms).into());
    m.insert("event".into(), e.event.clone().into());
    m.insert("level".into(), level.into());
    if let Value::Object(d) = &e.details {
        for (k, v) in d {
            m.insert(k.clone(), v.clone());
        }
    }
    if !truthy(m.get("level")) {
        m.insert("level".into(), "info".into());
    }
    Value::Object(m)
}

/// Ereignis ohne Akteur.
pub fn push_log(ctx: &Ctx, event: &str, details: Value) {
    ctx.events.push(event, details, infer_severity(event));
}

/// Node `inferSeverity(event)` (wie `dvhub_api::auth::infer_severity`).
pub fn infer_severity(event: &str) -> dvhub_core::Severity {
    if event.ends_with("_error") {
        dvhub_core::Severity::Error
    } else if event.ends_with("_rejected") || event.ends_with("_stale") {
        dvhub_core::Severity::Warn
    } else {
        dvhub_core::Severity::Info
    }
}

/// Node `String(v == null ? '' : v).slice(0, n)` (UTF-16-Einheiten).
pub fn clip(v: Option<&Value>, n: usize) -> String {
    let s = match v {
        None | Some(Value::Null) => String::new(),
        other => dvhub_config::js::to_js_string(other),
    };
    dvhub_config::js::utf16_prefix(&s, n)
}

/// JavaScript-Wahrheit.
pub fn truthy(v: Option<&Value>) -> bool {
    dvhub_config::js::truthy(v)
}

/// Node `String(v)` für Werte, die als Text in Anfragen landen (`${x}`).
pub fn js_str(v: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(v)
}

/// Node `classifyHost(host)` auf einer schon von `new URL` normalisierten Adresse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Loopback,
    Unspecified,
    LinkLocal,
    Private,
    Public,
    Name,
    Invalid,
}

fn classify_v4(o: [u8; 4]) -> HostKind {
    match o {
        [127, ..] => HostKind::Loopback,
        [0, ..] => HostKind::Unspecified,
        [169, 254, ..] => HostKind::LinkLocal,
        [10, ..] | [192, 168, ..] => HostKind::Private,
        [172, b, ..] if (16..=31).contains(&b) => HostKind::Private,
        _ => HostKind::Public,
    }
}

/// Wie Node `classifyHost` für den Host einer `URL` (WHATWG hat Zahlformen schon zu `a.b.c.d` normalisiert).
pub fn classify_url_host(u: &reqwest::Url) -> HostKind {
    let Some(h) = u.host_str() else { return HostKind::Invalid };
    if let Some(inner) = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        let Ok(v6) = inner.parse::<std::net::Ipv6Addr>() else { return HostKind::Invalid };
        let x = v6.segments();
        return if x.iter().all(|v| *v == 0) {
            HostKind::Unspecified
        } else if x[..7].iter().all(|v| *v == 0) && x[7] == 1 {
            HostKind::Loopback
        } else if x[..5].iter().all(|v| *v == 0) && x[5] == 0xffff {
            classify_v4([(x[6] >> 8) as u8, (x[6] & 0xff) as u8, (x[7] >> 8) as u8, (x[7] & 0xff) as u8])
        } else if x[0] & 0xffc0 == 0xfe80 {
            HostKind::LinkLocal
        } else if x[0] & 0xfe00 == 0xfc00 {
            HostKind::Private
        } else {
            HostKind::Public
        };
    }
    if let Ok(v4) = h.parse::<std::net::Ipv4Addr>() {
        return classify_v4(v4.octets());
    }
    let h = h.trim().to_lowercase();
    let h = h.strip_suffix('.').unwrap_or(&h);
    if h.is_empty() {
        HostKind::Invalid
    } else if h == "localhost" || h.ends_with(".localhost") {
        HostKind::Loopback
    } else {
        HostKind::Name
    }
}

/// Node `isAllowedOutboundUrl(raw)`: http/https, Heimnetz/Internet/Name; nicht die Box, link-local, 0-Adresse.
pub fn is_allowed_outbound_url(raw: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(raw) else { return false };
    if u.scheme() != "http" && u.scheme() != "https" {
        return false;
    }
    matches!(classify_url_host(&u), HostKind::Private | HostKind::Public | HostKind::Name)
}

/// Node `sameOrigin(a, b)` (`new URL(a).origin === new URL(b).origin`; undurchsichtige Ursprünge sind nie gleich).
pub fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(x), Ok(y)) => {
            let (ox, oy) = (x.origin(), y.origin());
            ox.is_tuple() && ox == oy
        }
        _ => false,
    }
}

/// Node `checkProviderRateLimit` (5 Sendungen je Minute je Anbieter + Token-Hash, höchstens 1000 Schlüssel).
pub struct ProviderRateLimit {
    buckets: Mutex<(Vec<String>, HashMap<String, (i64, u32)>)>,
}

pub const PROVIDER_RATE_WINDOW_MS: i64 = 60_000;
pub const PROVIDER_RATE_MAX_CALLS: u32 = 5;
pub const PROVIDER_RATE_MAX_KEYS: usize = 1_000;

impl Default for ProviderRateLimit {
    fn default() -> Self {
        Self { buckets: Mutex::new((Vec::new(), HashMap::new())) }
    }
}

impl ProviderRateLimit {
    /// `Ok(())` oder `Err(retry_after_s)`.
    pub fn check(&self, provider: &str, token_for_hash: &str, now: i64) -> Result<(), i64> {
        let hash = hex::encode(Sha256::digest(token_for_hash.as_bytes()));
        let key = format!("{provider}:{}", &hash[..16]);
        let mut g = self.buckets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (order, map) = &mut *g;
        if !map.contains_key(&key) {
            if map.len() >= PROVIDER_RATE_MAX_KEYS && !order.is_empty() {
                let first = order.remove(0);
                map.remove(&first);
            }
            order.push(key.clone());
            map.insert(key.clone(), (now, 0));
        }
        let b = map.get_mut(&key).expect("eben eingefügt");
        if now - b.0 > PROVIDER_RATE_WINDOW_MS {
            *b = (now, 0);
        }
        b.1 += 1;
        if b.1 > PROVIDER_RATE_MAX_CALLS {
            let ms = b.0 + PROVIDER_RATE_WINDOW_MS - now;
            return Err((ms as f64 / 1000.0).ceil() as i64);
        }
        Ok(())
    }
}

/// Eine Bremse für alle Anbieter-Tests des Prozesses (Node: eine Map in `createApiRoutes`).
pub fn provider_rate_limit() -> &'static ProviderRateLimit {
    static R: OnceLock<ProviderRateLimit> = OnceLock::new();
    R.get_or_init(ProviderRateLimit::default)
}

/// Node `ctx.saveAndApplyConfig(nextRaw)` – Speichern + Übernehmen der rohen Konfig. Die Umsetzung (Redaktion,
/// Platzhalter, Folgen über `ctx.ports.config_saved`) hat `dvhub-api` in `dvhub-api`; `serve` setzt sie hier ein
/// (als Port nach `dvhub-core`).
#[async_trait]
pub trait ConfigWriter: Send + Sync {
    /// `Ok` mit Node-Ergebnis `{ ok, changedPaths, restartRequired, restartRequiredPaths }`, `Err` = Fehlertext.
    async fn save_and_apply(&self, ctx: &Ctx, next_raw: Value) -> Result<Value, String>;
}

/// Rückfall ohne `dvhub-api`: speichert über `dvhub-config` und veröffentlicht den neuen Stand (ohne Folgen-Ports).
pub struct DirectConfigWriter;

#[async_trait]
impl ConfigWriter for DirectConfigWriter {
    async fn save_and_apply(&self, ctx: &Ctx, next_raw: Value) -> Result<Value, String> {
        ctx.config.with_edit_lock(self.save_locked(ctx, next_raw)).await
    }
}

impl DirectConfigWriter {
    async fn save_locked(&self, ctx: &Ctx, next_raw: Value) -> Result<Value, String> {
        let prev = ctx.config.current();
        let mut next = next_raw;
        dvhub_config::pv_plants::keep_last_plant_size(&mut next, &prev.raw_config);
        let path = prev.path.clone();
        let now = ctx.clock.now_ms();
        let loaded = tokio::task::spawn_blocking(move || {
            dvhub_config::save_config_file_with(&path, &next, now, dvhub_config::SaveOptions { overwrite_broken: false })
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        let eff = loaded.effective_config.clone();
        ctx.config.publish(loaded);
        for s in ctx.ports.config_saved.all() {
            s.after_save(&[], &eff);
        }
        Ok(json!({ "ok": true, "changedPaths": [], "restartRequired": false, "restartRequiredPaths": [] }))
    }
}

fn writer_slot() -> &'static RwLock<Arc<dyn ConfigWriter>> {
    static W: OnceLock<RwLock<Arc<dyn ConfigWriter>>> = OnceLock::new();
    W.get_or_init(|| RwLock::new(Arc::new(PortConfigWriter)))
}

/// Setzt den Speicherweg (in `serve` mit dem `dvhub-api`-Weg).
pub fn set_config_writer(w: Arc<dyn ConfigWriter>) {
    *writer_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = w;
}

/// Der gesetzte Speicherweg: ein hier gesetzter (Tests), sonst der Kern-Port `ctx.ports.config_writer` (`dvhub-api`-Weg,
/// setzt `serve`), sonst [`DirectConfigWriter`].
pub fn config_writer() -> Arc<dyn ConfigWriter> {
    writer_slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

const NOT_WIRED: &str = "config writer not wired (P15)";

/// Kern-Port als Speicherweg; ist er nicht angeschlossen (Vorgabe `NoConfigWriter`), speichert
/// [`DirectConfigWriter`].
pub struct PortConfigWriter;

#[async_trait]
impl ConfigWriter for PortConfigWriter {
    async fn save_and_apply(&self, ctx: &Ctx, next_raw: Value) -> Result<Value, String> {
        let port = ctx.ports.config_writer.get();
        match port.save_and_apply(ctx, next_raw.clone()).await {
            // Vorgabe `NoConfigWriter` (Text aus `dvhub_core::ports::config`): nichts gespeichert → selbst speichern.
            Err(e) if e == NOT_WIRED => DirectConfigWriter.save_and_apply(ctx, next_raw).await,
            r => r,
        }
    }
}

/// Rohe Konfig als tiefe Kopie (Node `JSON.parse(JSON.stringify(ctx.getRawCfg() || {}))`).
pub fn raw_config(ctx: &Ctx) -> Value {
    let r = ctx.config.current().raw_config.clone();
    if r.is_object() { r } else { Value::Object(Map::new()) }
}

/// `next[a] = (next[a] && typeof next[a] === 'object') ? next[a] : {}` – liefert das Objekt unter `key`. Ein Array
/// (in Node auch `object`, Eigenschaften darauf gingen beim Speichern verloren) wird hier durch `{}` ersetzt (A-P16-3).
pub fn ensure_obj<'a>(m: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !m.get(key).is_some_and(Value::is_object) {
        m.insert(key.into(), Value::Object(Map::new()));
    }
    m.get_mut(key).and_then(Value::as_object_mut).expect("eben gesetzt")
}

// ── Fern-Support und Installateur-Bearer (Node `routes-api.js` `isSupportTunnelRequest`, `denySupportConsent`,
// `installerHasValidBearer`). Die Markierung der Tunnel-Anfragen ist `dvhub_core::http::SupportTunnel` (setzt `dvhub-api` am
// Support-Listener). `dvhub-ops` prüft sie **direkt** – ohne Anmeldung, ohne Haken: eine Tunnel-Anfrage kann nie als „nicht
// Tunnel“ durchrutschen (Koordinator 08.12., sicherheitsrelevant; vorher hing es an `set_support_detector`).

/// Node `isSupportTunnelRequest(req)`: Markierung `dvhub_core::http::SupportTunnel`.
pub fn is_support_tunnel(ext: &http::Extensions) -> bool {
    ext.get::<dvhub_core::http::SupportTunnel>().is_some()
}

/// Einwilligungen, die nur der Kunde erteilt (wie `dvhub_api::support_audit::CONSENT_ACTIONS`).
pub const CONSENT_ACTIONS: &[&str] = &[
    "datenspende_link",
    "datenspende_settings",
    "datenspende_backfill",
    "ortsnetz_settings",
    "support_tunnel_open",
    "installer_portal_grant",
];

/// Node `denySupportConsent(req, res, action)`: `Some(403)` = abgelehnt.
pub fn deny_support_consent(ctx: &Ctx, parts: &http::request::Parts, action: &str) -> Option<Response> {
    if !is_support_tunnel(&parts.extensions) || !CONSENT_ACTIONS.contains(&action) {
        return None;
    }
    push_log_by(ctx, "support_tunnel_consent_denied", json!({ "action": action }), &actor_context(parts));
    Some(json_res(
        403,
        &json!({ "ok": false, "error": "support_tunnel_consent_denied", "detail": "Diese Einwilligung erteilt der Kunde selbst, nicht über den Fern-Support. Ausschalten geht." }),
    ))
}

/// Zeitkonstanter Vergleich.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Node `installerHasValidBearer(req)` (`/^Bearer\s+(.+)$/i` gegen `apiToken`).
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
    ct_eq(got.as_bytes(), want.as_bytes())
}

/// `application/x-www-form-urlencoded`-Teil dekodieren (`+` → Leerzeichen, `%xx`, ungültiges UTF-8 → U+FFFD).
pub fn decode_form(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(b[i + 1]) * 16 + hex(b[i + 2]));
                i += 3;
                continue;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `URLSearchParams.get(key)` (erster Treffer).
pub fn query_get(query: &str, key: &str) -> Option<String> {
    query.split('&').filter(|s| !s.is_empty()).find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode_form(k) == key).then(|| decode_form(v))
    })
}

/// Node `readJsonBody(req, res)`: 413 `body_too_large`, sonst 400 `invalid_json_body`.
pub fn body_error(e: &BodyError) -> Response {
    match e {
        BodyError::TooLarge => json_res(413, &json!({ "ok": false, "error": "body_too_large" })),
        BodyError::InvalidJson => json_res(400, &json!({ "ok": false, "error": "invalid_json_body" })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ziele_wie_node() {
        assert!(is_allowed_outbound_url("https://ntfy.sh/x"));
        assert!(is_allowed_outbound_url("http://192.168.1.5:8080/t"));
        assert!(is_allowed_outbound_url("http://[fd00::1]/t"));
        for bad in [
            "http://127.0.0.1/",
            "http://localhost/",
            "http://a.localhost./",
            "http://169.254.169.254/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fe80::1]/",
            "ftp://ntfy.sh/",
            "http://0x7f.1/",
            "nix",
        ] {
            assert!(!is_allowed_outbound_url(bad), "{bad}");
        }
        assert!(same_origin("https://ntfy.sh/a", "https://ntfy.sh:443/b"));
        assert!(!same_origin("https://ntfy.sh/a", "http://ntfy.sh/a"));
        assert!(!same_origin("x", "x"));
    }

    #[test]
    fn bremse_fuenf_je_minute() {
        let r = ProviderRateLimit::default();
        for _ in 0..5 {
            assert!(r.check("ntfy", "t", 1_000).is_ok());
        }
        assert_eq!(r.check("ntfy", "t", 1_500), Err(60));
        assert!(r.check("ntfy", "anders", 1_500).is_ok());
        assert!(r.check("ntfy", "t", 61_001).is_ok());
    }

    #[test]
    fn abschneiden() {
        assert_eq!(clip(None, 3), "");
        assert_eq!(clip(Some(&json!("abcdef")), 3), "abc");
        assert_eq!(clip(Some(&json!(12345)), 2), "12");
        assert_eq!(clip(Some(&json!(true)), 10), "true");
    }
}
