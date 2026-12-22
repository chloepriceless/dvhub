//! VRM-Anlage auflösen: `vrm-site.js` @ 84694cce. Im Feld steht eine numerische Site-ID (direkt genommen) oder die
//! Portal-ID des GX; die wird über `users/me` → `users/{id}/installations` in die Site-ID übersetzt und 6 h gemerkt
//! (bis 32 Einträge; vorübergehende Fehler behalten einen alten Treffer). Die HTTP-Seite steckt hinter [`VrmFetch`]
//! (im Dienst `ctx.http.internet`, in Tests ein Fake – nie Netz in Tests).

use async_trait::async_trait;
use dvhub_config::js::{to_js_string, trim, utf16_prefix};
use serde_json::Value;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use tokio::sync::Mutex;

pub const VRM_API_BASE: &str = "https://vrmapi.victronenergy.com";
pub const RESOLVE_TIMEOUT_MS: u64 = 20_000;
const CACHE_MAX_ENTRIES: usize = 32;
pub const CACHE_TTL_MS: i64 = 6 * 3600 * 1000;

/// Fehler mit Node-Kennung (`missing | invalid | network | auth | http | unexpected | not_in_account | ambiguous`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct VrmSiteResolveError {
    pub message: String,
    pub code: &'static str,
    pub status: u16,
}

fn err(message: String, code: &'static str, status: u16) -> VrmSiteResolveError {
    VrmSiteResolveError { message, code, status }
}

/// Art der Eingabe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Site,
    Portal,
    Empty,
    Invalid,
}

impl RefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RefKind::Site => "site",
            RefKind::Portal => "portal",
            RefKind::Empty => "empty",
            RefKind::Invalid => "invalid",
        }
    }
}

/// `classifyVrmInstallationRef(raw)` → (Art, getrimmter Wert).
pub fn classify_vrm_installation_ref(raw: Option<&Value>) -> (RefKind, String) {
    let value = match raw {
        None | Some(Value::Null) => String::new(),
        v => trim(&to_js_string(v)).to_string(),
    };
    let kind = if value.is_empty() {
        RefKind::Empty
    } else if (1..=10).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_digit()) {
        RefKind::Site
    } else if (4..=64).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_alphanumeric()) {
        RefKind::Portal
    } else {
        RefKind::Invalid
    };
    (kind, value)
}

/// `isTransientVrmError(e)`: Netzfehler, 429, 5xx.
pub fn is_transient_vrm_error(e: &VrmSiteResolveError) -> bool {
    e.code == "network" || e.status == 429 || e.status >= 500
}

/// Antwort einer GET-Anfrage: Status und JSON (`None` = kein gültiges JSON).
#[derive(Debug, Clone)]
pub struct FetchReply {
    pub status: u16,
    pub body: Option<Value>,
}

/// GET mit Kopfzeilen `accept: application/json` und `x-authorization: Token <token>`. Fehler = Netzgrund
/// (`ECONNREFUSED`, `ETIMEDOUT`, …) wie Node `networkReason`; ein Abbruch beim Lesen des Körpers ebenfalls.
#[async_trait]
pub trait VrmFetch: Send + Sync {
    async fn get(&self, url: &str, token: &str) -> Result<FetchReply, String>;
}

async fn vrm_get(f: &dyn VrmFetch, path: &str, token: &str, what: &str) -> Result<Value, VrmSiteResolveError> {
    let res = f
        .get(&format!("{VRM_API_BASE}{path}"), token)
        .await
        .map_err(|r| err(format!("VRM nicht erreichbar ({what}): {r}"), "network", 0))?;
    if res.status == 401 || res.status == 403 {
        return Err(err(
            format!(
                "VRM-Token ungültig oder ohne Leserechte ({what}: HTTP {}). Token im VRM-Portal unter Präferenzen → Integrationen → Access-Tokens neu erzeugen.",
                res.status
            ),
            "auth",
            res.status,
        ));
    }
    if !(200..300).contains(&res.status) {
        return Err(err(format!("VRM-Abfrage fehlgeschlagen ({what}: HTTP {})", res.status), "http", res.status));
    }
    match res.body {
        Some(b @ (Value::Object(_) | Value::Array(_))) => Ok(b),
        _ => Err(err(format!("VRM lieferte keine lesbare Antwort ({what})"), "unexpected", 0)),
    }
}

async fn lookup_site_id(f: &dyn VrmFetch, portal_id: &str, token: &str) -> Result<String, VrmSiteResolveError> {
    let me = vrm_get(f, "/v2/users/me", token, "users/me").await?;
    let uid = me.get("user").and_then(|u| u.get("id"));
    let uid_s = to_js_string(uid);
    if matches!(uid, None | Some(Value::Null)) || uid_s.is_empty() || !uid_s.bytes().all(|c| c.is_ascii_digit()) {
        return Err(err("VRM lieferte keine Nutzer-ID (users/me)".into(), "unexpected", 0));
    }
    let list = vrm_get(f, &format!("/v2/users/{uid_s}/installations"), token, "installations").await?;
    let records: Vec<Value> = list.get("records").and_then(Value::as_array).cloned().unwrap_or_default();
    let wanted = portal_id.to_lowercase();
    let mut site_ids: Vec<String> = Vec::new();
    for r in &records {
        if !dvhub_config::js::truthy(Some(r)) {
            continue;
        }
        let ident = match r.get("identifier") {
            None | Some(Value::Null) => String::new(),
            v => to_js_string(v),
        };
        if trim(&ident).to_lowercase() != wanted {
            continue;
        }
        let id = match r.get("idSite") {
            None | Some(Value::Null) => String::new(),
            v => trim(&to_js_string(v)).to_string(),
        };
        if (1..=10).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()) && !site_ids.contains(&id) {
            site_ids.push(id);
        }
    }
    match site_ids.len() {
        1 => Ok(site_ids.remove(0)),
        0 => Err(err(
            format!(
                "VRM-Portal-ID „{portal_id}“ ist in diesem VRM-Konto nicht zu finden ({} Anlagen im Konto). Portal-ID prüfen oder die numerische Site-ID eintragen.",
                records.len()
            ),
            "not_in_account",
            0,
        )),
        _ => Err(err(
            format!(
                "VRM-Portal-ID „{portal_id}“ gehört in diesem Konto zu mehreren Anlagen (Site-IDs {}). Bitte die gewünschte Site-ID direkt eintragen.",
                site_ids.join(", ")
            ),
            "ambiguous",
            0,
        )),
    }
}

#[derive(Debug, Clone)]
struct Entry {
    key: String,
    site_id: String,
    at: i64,
}

/// Zwischenspeicher (`defaultCache`). Gleichzeitige Auflösungen laufen nacheinander (Node teilt das Versprechen).
#[derive(Default)]
pub struct VrmSiteCache {
    entries: Mutex<VecDeque<Entry>>,
    inflight: Mutex<()>,
}

/// Schlüssel: Portal-ID klein + Fingerabdruck des Tokens (Node: sha256, hier SipHash – nur im Speicher, nie sichtbar).
fn cache_key(portal_id: &str, token: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut h);
    format!("{}|{:016x}", portal_id.to_lowercase(), h.finish())
}

/// `resolveVrmSiteId({ ref, token, fetchImpl, cache, now, ttlMs })`.
pub async fn resolve_vrm_site_id(
    raw: Option<&Value>,
    token: &str,
    f: &dyn VrmFetch,
    cache: &VrmSiteCache,
    now: &(dyn Fn() -> i64 + Send + Sync),
    ttl_ms: i64,
) -> Result<String, VrmSiteResolveError> {
    let (kind, value) = classify_vrm_installation_ref(raw);
    match kind {
        RefKind::Empty => return Err(err("VRM-Portal-ID oder Site-ID fehlt (Integrationen → VRM Cloud)".into(), "missing", 0)),
        RefKind::Invalid => {
            return Err(err(
                format!("„{}“ ist weder eine VRM-Site-ID (Zahl) noch eine VRM-Portal-ID", utf16_prefix(&value, 64)),
                "invalid",
                0,
            ));
        }
        RefKind::Site => return Ok(value),
        RefKind::Portal => {}
    }
    if token.is_empty() {
        return Err(err("VRM-Token fehlt (Integrationen → VRM Cloud)".into(), "missing", 0));
    }
    let key = cache_key(&value, token);
    let _guard = cache.inflight.lock().await;
    let hit = cache.entries.lock().await.iter().find(|e| e.key == key).cloned();
    if let Some(h) = &hit
        && now() - h.at < ttl_ms
    {
        return Ok(h.site_id.clone());
    }
    match lookup_site_id(f, &value, token).await {
        Ok(site_id) => {
            let mut e = cache.entries.lock().await;
            e.retain(|x| x.key != key);
            e.push_back(Entry { key, site_id: site_id.clone(), at: now() });
            while e.len() > CACHE_MAX_ENTRIES {
                e.pop_front();
            }
            Ok(site_id)
        }
        Err(x) => {
            if let Some(h) = hit.filter(|_| is_transient_vrm_error(&x)) {
                return Ok(h.site_id);
            }
            cache.entries.lock().await.retain(|e| e.key != key);
            Err(x)
        }
    }
}

/// [`VrmFetch`] über `ctx.http.internet` (gefiltert, Frist 20 s).
pub struct HttpVrmFetch(pub dvhub_core::outbound::OutboundHttp);

#[async_trait]
impl VrmFetch for HttpVrmFetch {
    async fn get(&self, url: &str, token: &str) -> Result<FetchReply, String> {
        let rb = self.0.internet(reqwest::Method::GET, url).map_err(|e| e.to_string())?;
        let res = rb
            .header("accept", "application/json")
            .header("x-authorization", format!("Token {token}"))
            .timeout(std::time::Duration::from_millis(RESOLVE_TIMEOUT_MS))
            .send()
            .await
            .map_err(|e| if e.is_timeout() { "ETIMEDOUT".to_string() } else { dvhub_core::outbound::error_text(&e) })?;
        let status = res.status().as_u16();
        let bytes = res.bytes().await.map_err(|e| dvhub_core::outbound::error_text(&e))?;
        Ok(FetchReply { status, body: serde_json::from_slice(&bytes).ok() })
    }
}

/// Port [`dvhub_core::ports::VrmSiteResolver`]: [`resolve_vrm_site_id`] mit einem gemeinsamen
/// Zwischenspeicher je Dienst (Node `defaultCache`, 6 h), Wanduhr, HTTP über `ctx.http.internet`.
pub struct VrmSitePort {
    fetch: std::sync::Arc<dyn VrmFetch>,
    cache: VrmSiteCache,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl VrmSitePort {
    pub fn new(fetch: std::sync::Arc<dyn VrmFetch>) -> Self {
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        Self { fetch, cache: VrmSiteCache::default(), now: Box::new(now) }
    }
}

#[async_trait]
impl dvhub_core::ports::VrmSiteResolver for VrmSitePort {
    async fn resolve(&self, reference: &Value, token: &str) -> Result<String, dvhub_core::ports::VrmSiteError> {
        resolve_vrm_site_id(Some(reference), token, self.fetch.as_ref(), &self.cache, self.now.as_ref(), CACHE_TTL_MS)
            .await
            .map_err(|e| dvhub_core::ports::VrmSiteError { message: e.message, code: e.code.to_string(), status: e.status })
    }
}
