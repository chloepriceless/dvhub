//! Auth-Kette in Node-Reihenfolge (`routes-api.js` `handleRequestInner` vor dem Routen-Teil, `checkAuth`,
//! `checkWriteOrigin`, `checkRateLimit`, `isHostAllowed`, `isTrustedBoxHost`, `LAN_SAFE_ENDPOINTS`,
//! `CONTAINER_REFUSED_ENDPOINTS`) @84694cce.
//!
//! Die Kette richtet sich wie Node nach dem **Pfad**, nicht nach der Route: `schema/routes.json` kennt die
//! Auth-Klasse jeder Route, maßgeblich bleibt aber, was Node für den Pfad tut (auch für Pfade ohne Route).
//!
//! Reihenfolge (`schema/routes.json` `authKette`):
//! 1. `GET /healthz` – frei, vor allem anderen.
//! 2. Host-Allowlist (`allowedHosts`; Ausnahme Box-intern: `/api/eos/restart-request|solution-ready` von Loopback
//!    mit Loopback-Host) → 400 `host_not_allowed`.
//! 3. Herkunft schreibender `/api/*`-Aufrufe (`checkWriteOrigin`) → 403 `cors_origin_not_allowed` bzw. 401.
//! 4. `GET /`, `GET /health` – frei.
//! 5. `/api/setup/state|complete` (jede Methode): Rate-Limit, nur Loopback/Heimnetz unter Heimnetz-Namen → 403
//!    `setup_window_lan_only`; falsche Methode → 404 `not_found`.
//! 6. `/api/input/push` (GET/POST) und `/api/installer*` prüfen selbst; die Kundenpfade unter `/api/installer`
//!    (list, confirm, revoke, settings, client/*) laufen durch `checkAuth`.
//! 7. `/api/*`, `/dv/*`: Rate-Limit + `checkAuth` (`security.lanTrust` open/restricted/strict, Loopback immer,
//!    `BEARER_REQUIRED_ENDPOINTS` ohne LAN-Freibrief, `?token=` verboten außer `/api/config/export`).
//! 8. Container (`DVHUB_RUNTIME=container`) → 409 `container_runtime` für Dienst-/Update-Aktionen.
//! 9. `/api-docs*`, `/openapi.json` → `checkAuth`.
//!
//! Pro-Merkmale prüft danach der Router (`RouteMeta::pro`), wie Node im Handler (`requirePro`).

use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, Authorizer, Request, Response, RouteMeta};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Support-Tunnel-Markierung und `actorContext` liegen in `dvhub-core`.
pub use dvhub_core::http::{SupportTunnel, actor_context};

/// `LAN_SAFE_ENDPOINTS` @84694cce, ohne `/api/db/backup` (SI-7: der Download der ganzen Datenbank braucht das Token).
pub const LAN_SAFE_ENDPOINTS: &[&str] = &[
    "/api/keepalive/modbus",
    "/api/keepalive/pulse",
    "/api/config",
    "/api/config/export",
    "/api/discovery/systems",
    "/api/status",
    "/api/costs",
    "/api/integration/home-assistant",
    "/api/integration/loxone",
    "/api/integration/eos",
    "/api/integration/emhass",
    "/api/integration/evcc",
    "/api/integration/evcc/eos",
    "/api/optimizer/status",
    "/api/ev",
    "/api/log/dv-signals",
    "/api/telemetry/series",
    "/api/forecast",
    "/api/price/outlook",
    "/api/family/status",
    "/api/family/presence",
    "/api/family/tile-history",
    "/api/family/tesla-history",
    "/api/epex/zones",
    "/api/epex/gaps",
    "/api/schedule",
    "/api/history/import/status",
    "/api/history/summary",
    "/api/history/tariff-scatter",
    "/api/history/mispel",
    "/api/battery/grid-share",
    "/api/battery/grid-share/protocol.csv",
    "/api/eeg/extension",
    "/api/schedule/automation/config",
    "/api/meter/scan",
    "/api/metrics",
    "/api/vpn/status",
    "/api/vpn/history",
    "/dv/control-value",
    "/api/devices",
    "/api/integrations/health",
    "/api/integrations/mqtt/topics",
    "/api/integrations/mqtt/status",
    "/api/history/raw",
    "/api/history/raw/export.csv",
    "/api/history/raw/export.parquet",
    "/api/db/backup/status",
    "/api/db/timescale/status",
    "/api/forecast/inspector/pv-providers",
    "/api/forecast/inspector/load",
    "/api/forecast/inspector/eos",
    "/api/forecast/inspector/optimizer-cold",
    "/api/eos/plan",
    "/api/forecast/nowcast-track",
    "/api/forecast/ghi-coverage",
    "/api/curtailment/preview",
    "/api/datenspende/status",
    "/api/mobile-link/status",
    "/api/input/status",
    "/api/integrations/dataflow",
    "/api/ortsnetz/status",
    "/api/victron/devices",
    "/api/feed-in-cap/status",
    "/api/eos/status",
    "/api/inverter-efficiency/curve",
    "/api/storage/status",
];

/// `ENDPOINT_GROUP` @84694cce (Pfad → Gruppe für `security.lanSafeGroups`).
const ENDPOINT_GROUP: &[(&str, &str)] = &[
    ("/api/keepalive/modbus", "status"),
    ("/api/keepalive/pulse", "status"),
    ("/api/status", "status"),
    ("/api/costs", "status"),
    ("/api/metrics", "status"),
    ("/dv/control-value", "status"),
    ("/api/config", "status"),
    ("/api/config/export", "status"),
    ("/api/discovery/systems", "status"),
    ("/api/optimizer/status", "status"),
    ("/api/ev", "status"),
    ("/api/eos/status", "status"),
    ("/api/inverter-efficiency/curve", "status"),
    ("/api/storage/status", "status"),
    ("/api/family/status", "dashboard"),
    ("/api/family/presence", "dashboard"),
    ("/api/family/tile-history", "dashboard"),
    ("/api/family/tesla-history", "dashboard"),
    ("/api/history/import/status", "history"),
    ("/api/history/summary", "history"),
    ("/api/history/tariff-scatter", "history"),
    ("/api/history/mispel", "history"),
    ("/api/battery/grid-share", "history"),
    ("/api/battery/grid-share/protocol.csv", "history"),
    ("/api/eeg/extension", "history"),
    ("/api/telemetry/series", "history"),
    ("/api/history/raw", "history"),
    ("/api/history/raw/export.csv", "history"),
    ("/api/history/raw/export.parquet", "history"),
    ("/api/db/backup/status", "history"),
    ("/api/db/timescale/status", "history"),
    ("/api/curtailment/preview", "history"),
    ("/api/forecast", "forecast"),
    ("/api/price/outlook", "forecast"),
    ("/api/forecast/inspector/pv-providers", "forecast"),
    ("/api/forecast/inspector/load", "forecast"),
    ("/api/forecast/inspector/eos", "forecast"),
    ("/api/forecast/inspector/optimizer-cold", "forecast"),
    ("/api/forecast/nowcast-track", "forecast"),
    ("/api/forecast/ghi-coverage", "forecast"),
    ("/api/integration/home-assistant", "integrations"),
    ("/api/integration/loxone", "integrations"),
    ("/api/integration/eos", "integrations"),
    ("/api/integration/emhass", "integrations"),
    ("/api/integration/evcc", "integrations"),
    ("/api/integration/evcc/eos", "integrations"),
    ("/api/integrations/health", "integrations"),
    ("/api/datenspende/status", "integrations"),
    ("/api/mobile-link/status", "integrations"),
    ("/api/input/status", "integrations"),
    ("/api/integrations/dataflow", "integrations"),
    ("/api/ortsnetz/status", "integrations"),
    ("/api/victron/devices", "integrations"),
    ("/api/victron/devices/scan", "integrations"),
    ("/api/feed-in-cap/status", "integrations"),
    ("/api/ocpp/status", "integrations"),
    ("/api/vehicle-evcc", "integrations"),
    ("/api/vehicle-evcc/settings", "integrations"),
    ("/api/vehicle-evcc/refresh", "integrations"),
    ("/api/tariff-provider", "integrations"),
    ("/api/tariff-provider/test", "integrations"),
    ("/api/tariff-provider/refresh", "integrations"),
    ("/api/tariff-provider/stats", "integrations"),
    ("/api/luox", "integrations"),
    ("/api/luox/contracts", "integrations"),
    ("/api/luox/test", "integrations"),
    ("/api/luox/refresh", "integrations"),
    ("/api/luox/settlement", "integrations"),
    ("/api/integrations/mqtt/topics", "integrations"),
    ("/api/integrations/mqtt/status", "integrations"),
    ("/api/integrations/mqtt/action", "integrations"),
    ("/api/schedule", "integrations"),
    ("/api/schedule/automation/config", "integrations"),
    ("/api/meter/scan", "integrations"),
    ("/api/vpn/status", "integrations"),
    ("/api/vpn/history", "integrations"),
    ("/api/devices", "integrations"),
    ("/api/log/dv-signals", "integrations"),
    ("/api/epex/zones", "integrations"),
    ("/api/epex/gaps", "integrations"),
];

/// `BEARER_REQUIRED_ENDPOINTS` @84694cce.
pub const BEARER_REQUIRED_ENDPOINTS: &[&str] = &["/api/pv-strings/mppt-export.csv"];

/// `CONTAINER_REFUSED_ENDPOINTS` @84694cce.
pub const CONTAINER_REFUSED_ENDPOINTS: &[&str] = &[
    "/api/admin/service/restart",
    "/api/admin/system/updates/check",
    "/api/admin/system/updates/apply",
    "/api/admin/system/reboot",
    "/api/admin/update/check",
    "/api/admin/update/apply",
    "/api/admin/update/channel",
    "/api/db/timescale/upgrade",
];

/// Text der 409-Antwort im Container (wortgleich).
pub const CONTAINER_REFUSED_ERROR: &str = "Im Container nicht möglich — aktualisiert wird mit dem Installer (holt Images, compose.yml und die passenden EOS-/Datenbank-Versionen): curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash -s -- --dir <installationsordner>";

/// Kombi-Container (EnergyLink, `DVHUB_UPDATE_VIA=image`): dort gibt es keinen Installer, die Plattform tauscht den Container.
pub const CONTAINER_SWAP_ERROR: &str = "Im Container nicht möglich — neue Versionen kommen über die Geräteplattform: Der Container wird getauscht, alle Daten bleiben erhalten.";

/// Text der 409-Antwort je Auslieferung.
pub fn container_refused_error(update_via: Option<&str>) -> &'static str {
    if update_via == Some("image") { CONTAINER_SWAP_ERROR } else { CONTAINER_REFUSED_ERROR }
}

/// `LOCAL_HOST_SUFFIXES`.
const LOCAL_HOST_SUFFIXES: &[&str] =
    &["localhost", "test", "local", "home.arpa", "internal", "home", "corp", "lan", "localdomain", "fritz.box", "speedport.ip"];

pub const RATE_LIMIT_WINDOW: Duration = Duration::from_millis(60_000);
pub const RATE_LIMIT_MAX_REQUESTS: u32 = 120;
pub const LAN_RATE_LIMIT_MAX_REQUESTS: u32 = 600;
pub const RATE_LIMIT_MAX_KEYS: usize = 5000;
const HOST_REFUSAL_LOG: Duration = Duration::from_millis(10 * 60_000);
const HOST_REFUSAL_LOG_MAX: usize = 256;

// ---------------------------------------------------------------------------------------------------------------
// Reine Helfer (exportiert in Node, eigene Tests)

/// `endpointGroupFor(pathname)`.
pub fn endpoint_group_for(path: &str) -> &'static str {
    if let Some((_, g)) = ENDPOINT_GROUP.iter().find(|(p, _)| *p == path) {
        return g;
    }
    if path.starts_with("/api/devices/") {
        return "integrations";
    }
    if path.starts_with("/api/history/viz/") {
        return "history";
    }
    "status"
}

/// `LAN_SAFE_ENDPOINTS.has(p) || p.startsWith('/api/devices/') || p.startsWith('/api/history/viz/')`.
pub fn is_lan_safe_path(path: &str) -> bool {
    LAN_SAFE_ENDPOINTS.contains(&path) || path.starts_with("/api/devices/") || path.starts_with("/api/history/viz/")
}

fn cfg_str_list(cfg: &Value, key: &str) -> Option<Vec<String>> {
    cfg.get(key).and_then(Value::as_array).map(|a| a.iter().map(js_string).collect())
}

/// `String(v)` für Listeneinträge.
use dvhub_config::js::js_string;

/// `isHostAllowed(hostVal, cfg)`: leere `allowedHosts` = alles erlaubt.
pub fn is_host_allowed(host: &str, cfg: &Value) -> bool {
    let list = cfg_str_list(cfg, "allowedHosts").unwrap_or_default();
    if list.is_empty() {
        return true;
    }
    let h = host.to_lowercase();
    list.iter().any(|x| x.to_lowercase() == h)
}

fn header_str<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// `getRequestHost(req, cfg)`.
pub fn request_host(h: &HeaderMap, cfg: &Value) -> String {
    let trust = cfg.get("trustProxy") == Some(&Value::Bool(true));
    let fwd = header_str(h, "x-forwarded-host");
    let raw = if trust && !fwd.is_empty() { fwd } else { header_str(h, "host") };
    raw.to_lowercase()
}

/// `requestHostNames(req, cfg)`.
pub fn request_host_names(h: &HeaderMap, cfg: &Value) -> Vec<String> {
    let mut out = vec![header_str(h, "host").trim().to_lowercase()];
    let fwd = header_str(h, "x-forwarded-host");
    if cfg.get("trustProxy") == Some(&Value::Bool(true)) && !fwd.is_empty() {
        out.extend(fwd.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()));
    }
    out
}

struct SplitHost {
    name: String,
    ok: bool,
    v6: bool,
}

fn all_digits_1_5(s: &str) -> bool {
    (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// `splitHostHeader(hostport)`.
fn split_host_header(hostport: &str) -> SplitHost {
    let h = hostport.trim().to_lowercase();
    let bad = SplitHost { name: String::new(), ok: false, v6: false };
    if let Some(rest0) = h.strip_prefix('[') {
        let Some(end) = rest0.find(']') else { return bad };
        let rest = &rest0[end + 1..];
        if !rest.is_empty() && !rest.strip_prefix(':').is_some_and(all_digits_1_5) {
            return bad;
        }
        return SplitHost { name: rest0[..end].to_string(), ok: true, v6: true };
    }
    let colons = h.matches(':').count();
    if colons == 1 {
        let (name, port) = h.split_once(':').unwrap_or((&h, ""));
        if !all_digits_1_5(port) {
            return bad;
        }
        return SplitHost { name: name.to_string(), ok: true, v6: false };
    }
    if colons > 1 {
        return SplitHost { name: h, ok: true, v6: true };
    }
    SplitHost { name: h, ok: true, v6: false }
}

/// `net.isIP(s)`: 4, 6 oder 0.
fn is_ip(s: &str) -> u8 {
    if is_ipv4_strict(s) {
        4
    } else if s.parse::<Ipv6Addr>().is_ok() {
        6
    } else {
        0
    }
}

/// IPv4 in Punktschreibweise ohne führende Nullen (wie `net.isIPv4`).
fn is_ipv4_strict(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
                && p.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

/// Eigener Rechnername (Node `os.hostname()`); Linux aus `/proc`, sonst `/etc/hostname`, sonst `HOSTNAME`.
pub fn os_hostname() -> String {
    for p in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    std::env::var("HOSTNAME").unwrap_or_default()
}

/// `isTrustedBoxHost(hostport, cfg, { hostname })`: Heimnetz-Name, den kein Angreifer über öffentliches DNS
/// steuern kann (IP, Name ohne Punkt, lokale Endungen, eigener Rechnername, `allowedHosts`).
pub fn is_trusted_box_host(hostport: &str, cfg: &Value, own_hostname: &str) -> bool {
    let raw = hostport.trim().to_lowercase();
    if raw.is_empty() {
        return true;
    }
    let SplitHost { name: parsed, ok, v6 } = split_host_header(&raw);
    if !ok || parsed.is_empty() {
        return false;
    }
    let allowed: Vec<String> = cfg_str_list(cfg, "allowedHosts").unwrap_or_default().iter().map(|x| x.trim().to_lowercase()).collect();
    if allowed.contains(&raw) || allowed.contains(&parsed) {
        return true;
    }
    if v6 {
        return is_ip(parsed.split('%').next().unwrap_or("")) == 6;
    }
    let name = parsed.strip_suffix('.').unwrap_or(&parsed);
    if name.is_empty() || name.contains("..") {
        return false;
    }
    if is_ip(name) != 0 || !name.contains('.') {
        return true;
    }
    if LOCAL_HOST_SUFFIXES.iter().any(|s| name == *s || name.ends_with(&format!(".{s}"))) {
        return true;
    }
    let own = own_hostname.trim().to_lowercase();
    let own = own.strip_suffix('.').unwrap_or(&own);
    !own.is_empty() && name == own
}

/// Host eines Origin-Kopfs (`new URL(origin).host`, kleingeschrieben); `None` = ungültig.
pub fn origin_host(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    if scheme.is_empty() || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
        return None;
    }
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h).to_lowercase();
    // `new URL` lässt Standard-Ports weg.
    let host = match scheme.to_lowercase().as_str() {
        "http" | "ws" => host.strip_suffix(":80").map(str::to_string).unwrap_or(host),
        "https" | "wss" => host.strip_suffix(":443").map(str::to_string).unwrap_or(host),
        _ => host,
    };
    (!host.is_empty()).then_some(host)
}

/// `isOwnOrigin(originHeader, req)`.
pub fn is_own_origin(origin: &str, h: &HeaderMap) -> bool {
    let Some(oh) = origin_host(origin) else { return false };
    let first = |v: &str| v.split(',').next().unwrap_or("").trim().to_lowercase();
    let bare = |x: &str| x.strip_suffix(":80").or_else(|| x.strip_suffix(":443")).unwrap_or(x).to_string();
    [first(header_str(h, "host")), first(header_str(h, "x-forwarded-host"))]
        .iter()
        .filter(|x| !x.is_empty())
        .any(|x| *x == oh || bare(x) == bare(&oh))
}

/// `resolveCorsAllowedOrigin(originHeader, cfg)`.
pub fn resolve_cors_allowed_origin(origin: &str, cfg: &Value) -> Option<String> {
    if origin.is_empty() {
        return None;
    }
    let list = cfg.get("corsAllowedOrigins").and_then(Value::as_array)?;
    list.iter().any(|v| v.as_str() == Some(origin)).then(|| origin.to_string())
}

/// Socket-Adresse wie Node `remoteAddress` ohne `::ffff:`-Vorsatz.
pub fn socket_ip(req: &Request) -> String {
    req.extensions().get::<axum::extract::ConnectInfo<SocketAddr>>().map(|c| ip_text(c.0.ip())).unwrap_or_default()
}

fn ip_text(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string()),
        IpAddr::V4(v4) => v4.to_string(),
    }
}

/// `deriveClientIp(req, cfg)`, `inferLogLevel(event)` – liegt in `dvhub_core::http`.
pub use dvhub_core::http::{derive_client_ip, infer_severity};

// Adress-Prüfung des Zugriffsschutzes (`ipMatchesCidr`, `isDefaultPrivateAddr`, …): eine Quelle in `dvhub_config::ip_access`
// (vorher Kopien hier und in `dvhub-ops/src/installer_rate.rs`).
pub use dvhub_config::ip_access::{
    ip_matches_cidr, ipv6_prefix_equal, ipv6_to_hextets, is_default_private_addr, own_ipv6_prefixes, rate_limit_key,
};

/// Node-Fehlerantworten der Kette: `writeHead(code, {...SECURITY_HEADERS, 'content-type': 'application/json'})`
/// (ohne `charset`, ohne Build-Kennung) – anders als `json()`.
pub fn raw_json(status: StatusCode, body: &Value, extra: &[(&'static str, &'static str)]) -> Response {
    let mut r = dvhub_core::http::json(status, body);
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (k, v) in extra {
        r.headers_mut().insert(*k, HeaderValue::from_static(v));
    }
    r
}

/// Hinweis für Aufrufe mit Tokenpflicht.
pub const TOKEN_REQUIRED_HINT: &str = "Dafür ist das API-Token dieser DVhub-Box nötig, auch im Heimnetz. Es steht unter „apiToken“ in der Konfigurationsdatei der Box (/etc/dvhub/config.json, auch bei Docker; Debian-Paket /var/lib/dvhub/config/config.json, Kombi-Container /data/config/config.json).";
/// Hinweis, wenn die Box noch kein Token hat.
pub const TOKEN_MISSING_HINT: &str = "Diese DVhub-Box hat noch kein API-Token. Bitte zuerst im Heimnetz unter „Werkzeuge“ ein neues API-Token erzeugen, dann erneut versuchen.";

/// Wie [`TOKEN_MISSING_HINT`], wenn der Zugriffsschutz auch das Erzeugen aus dem Heimnetz sperrt (`restricted`, `strict`).
pub const TOKEN_MISSING_HINT_LOCKED: &str = "Diese DVhub-Box hat noch kein API-Token, und bei diesem Zugriffsschutz lässt sich aus dem Heimnetz keines erzeugen. Bitte auf der Box selbst eines erzeugen (Kommandozeile: „dvhub token new“, danach DVhub neu starten; oder POST http://127.0.0.1:<Port>/api/admin/token/rotate).";

/// 401 für Aufrufe mit Tokenpflicht: verständliche Aufforderung statt nur `unauthorized`.
pub fn token_required(reason: &str) -> Response {
    let detail = if reason == "bearer_invalid" {
        format!("Das eingegebene API-Token stimmt nicht. {TOKEN_REQUIRED_HINT}")
    } else {
        TOKEN_REQUIRED_HINT.to_string()
    };
    node_json(StatusCode::UNAUTHORIZED, &json!({ "ok": false, "error": "token_required", "reason": reason, "detail": detail }))
}

/// Antwort über `json()` (mit `charset`); die Build-Kennung setzt die Hülle ([`crate::server::wrap`]).
pub fn node_json(status: StatusCode, body: &Value) -> Response {
    dvhub_core::http::json(status, body)
}

pub use dvhub_core::http::ct_eq;

fn query_param<'a>(query: &'a str, key: &str) -> Option<std::borrow::Cow<'a, str>> {
    query.split('&').filter(|s| !s.is_empty()).find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode_form(k) == key).then(|| decode_form(v))
    })
}

pub fn decode_form(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains(['%', '+']) {
        return std::borrow::Cow::Borrowed(s);
    }
    let spaced = s.replace('+', " ");
    let b = spaced.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    std::borrow::Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// Schlüssel in `URLSearchParams` vorhanden?
pub fn query_has(query: &str, key: &str) -> bool {
    query_param(query, key).is_some()
}

/// Wert aus `URLSearchParams.get(key)` (erster Treffer).
pub fn query_get(query: &str, key: &str) -> Option<String> {
    query_param(query, key).map(|c| c.into_owned())
}

// ---------------------------------------------------------------------------------------------------------------
// Die Kette

#[derive(Debug, Clone, Copy)]
struct Bucket {
    window_start: Instant,
    count: u32,
    prev_count: u32,
}

/// Rate-Limit je Client (gleitendes Fenster wie Node; IPv6 auf /64 zusammengefasst).
#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<VecDeque<(String, Bucket)>>,
}

impl RateLimiter {
    /// `getRateLimitKey(req)`.
    pub fn key_for(ip: &str) -> String {
        rate_limit_key(ip)
    }

    /// `true` = durch, `false` = 429.
    pub fn check(&self, key: &str, is_lan: bool, now: Instant) -> bool {
        let limit = if is_lan { LAN_RATE_LIMIT_MAX_REQUESTS } else { RATE_LIMIT_MAX_REQUESTS };
        let mut b = self.buckets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Alte Einträge wie Node alle 5 min: hier bei jedem Aufruf billig vorne abräumen.
        let cutoff = RATE_LIMIT_WINDOW * 2;
        // Alle ruhenden Absender, nicht nur den ältesten: ein dauernd aktiver Absender vorne hielte sonst die Reihe an.
        b.retain(|(_, x)| now.saturating_duration_since(x.window_start) <= cutoff);
        let idx = b.iter().position(|(k, _)| k == key);
        let i = match idx {
            Some(i) => i,
            None => {
                if b.len() >= RATE_LIMIT_MAX_KEYS {
                    b.pop_front();
                }
                b.push_back((key.to_string(), Bucket { window_start: now, count: 0, prev_count: 0 }));
                b.len() - 1
            }
        };
        let bucket = &mut b[i].1;
        if now.saturating_duration_since(bucket.window_start) > RATE_LIMIT_WINDOW {
            bucket.prev_count = bucket.count;
            bucket.window_start = now;
            bucket.count = 0;
        }
        bucket.count += 1;
        let elapsed = now.saturating_duration_since(bucket.window_start).as_secs_f64();
        let prev_weight = 1.0 - elapsed / RATE_LIMIT_WINDOW.as_secs_f64();
        let approx = f64::from(bucket.count) + (f64::from(bucket.prev_count) * prev_weight).floor();
        approx <= f64::from(limit)
    }
}

/// Die Auth-Kette von DVhub 1.1 (ersetzt `LoopbackOnly` des Gerüsts).
pub struct ApiAuthorizer {
    rate: RateLimiter,
    host_refusals: Mutex<VecDeque<(String, Instant)>>,
    hostname: Box<dyn Fn() -> String + Send + Sync>,
    own_v6: Box<dyn Fn() -> Vec<([u16; 8], u32)> + Send + Sync>,
    vpn: Box<VpnCheck>,
    container: bool,
}

/// Kommt die Adresse (mit Schnittstelle bei `fe80::`) über ein VPN?
type VpnCheck = dyn Fn(&str, u32) -> bool + Send + Sync;

impl Default for ApiAuthorizer {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn is_loopback_ip(s: &str) -> bool {
    s == "127.0.0.1" || s == "::1"
}

/// Alle Adressen aus `x-forwarded-for` und `x-real-ip`; Unlesbares („unknown“) zählt nicht.
fn forwarded_ips(h: &HeaderMap) -> Vec<String> {
    ["x-forwarded-for", "x-real-ip"]
        .iter()
        .flat_map(|k| h.get_all(*k))
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|x| x.trim().parse::<IpAddr>().ok())
        .map(ip_text)
        .collect()
}

/// Was die Kette über eine Anfrage weiß.
struct Seen {
    path: String,
    query: String,
    method: http::Method,
    client_ip: String,
    /// Adresse der Verbindung selbst (hinter einem Proxy eine andere als `client_ip`) und ihre Schnittstelle bei `fe80::`.
    socket_ip: String,
    scope: u32,
    support: bool,
    /// Absender laut Weiterleitungs-Kopf, wenn `client_ip` ihn nicht schon berücksichtigt. Nimmt nur Rechte weg.
    forwarded: Vec<String>,
}

impl ApiAuthorizer {
    pub fn new() -> Self {
        Self {
            rate: RateLimiter::default(),
            host_refusals: Mutex::new(VecDeque::new()),
            hostname: Box::new(os_hostname),
            own_v6: Box::new(own_ipv6_prefixes),
            vpn: Box::new(dvhub_config::vpn_iface::is_vpn_peer_text),
            container: std::env::var("DVHUB_RUNTIME").is_ok_and(|v| v == "container"),
        }
    }

    /// Für Tests: fester Rechnername, eigene IPv6-Präfixe, Container-Betrieb.
    pub fn with_env(hostname: &str, own_v6: Vec<([u16; 8], u32)>, container: bool) -> Self {
        let h = hostname.to_string();
        Self { hostname: Box::new(move || h.clone()), own_v6: Box::new(move || own_v6.clone()), container, ..Self::new() }
    }

    /// Für Tests: feste Auskunft, welche Adressen über ein VPN kommen.
    pub fn with_vpn_check(mut self, f: impl Fn(&str, u32) -> bool + Send + Sync + 'static) -> Self {
        self.vpn = Box::new(f);
        self
    }

    fn seen(req: &Request, cfg: &Value) -> Seen {
        let raw = socket_ip(req);
        let support = req.extensions().get::<SupportTunnel>().is_some();
        let client_ip = derive_client_ip(&raw, req.headers(), cfg);
        let forwarded = if client_ip == raw { forwarded_ips(req.headers()) } else { Vec::new() };
        Seen {
            path: req.uri().path().to_string(),
            query: req.uri().query().unwrap_or("").to_string(),
            method: req.method().clone(),
            client_ip,
            forwarded,
            socket_ip: raw,
            scope: match req.extensions().get::<axum::extract::ConnectInfo<SocketAddr>>().map(|c| c.0) {
                Some(SocketAddr::V6(a)) => a.scope_id(),
                _ => 0,
            },
            support,
        }
    }

    /// `isLoopbackRequest(req)`.
    fn is_loopback(s: &Seen) -> bool {
        !s.support && is_loopback_ip(&s.client_ip) && s.forwarded.iter().all(|a| is_loopback_ip(a))
    }

    /// `isLocalNetworkRequest(req)`; abweichend von Node nie für Absender hinter einer VPN-Schnittstelle (SI-3), auch nicht
    /// über `security.lanCidrs`: die Gegenstellen eines Tunnels haben private Adressen, sind aber nicht im Heimnetz.
    fn is_local_network(&self, s: &Seen, cfg: &Value) -> bool {
        let addr = s.client_ip.as_str();
        let sec = cfg.get("security");
        let list = |k: &str| -> Vec<String> {
            sec.and_then(|x| x.get(k))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter(|v| dvhub_config::js::truthy(Some(v))).map(js_string).collect())
                .unwrap_or_default()
        };
        let cidrs = list("lanCidrs");
        let own_v6 = (self.own_v6)();
        let in_range =
            |a: &str| if cidrs.is_empty() { is_default_private_addr(a, &own_v6) } else { cidrs.iter().any(|c| ip_matches_cidr(a, c)) };
        // Ein Zwischenserver im Heimnetz macht einen Aufrufer aus dem Internet nicht zum Heimnetz.
        if !s.forwarded.iter().all(|a| is_loopback_ip(a) || in_range(a)) {
            return false;
        }
        if is_loopback_ip(addr) && !s.support {
            return true;
        }
        if !in_range(addr) {
            return false;
        }
        let trusted = list("trustedClientIps");
        if !trusted.is_empty() {
            let norm = addr.strip_prefix("::ffff:").unwrap_or(addr);
            if !trusted.iter().any(|t| t.strip_prefix("::ffff:").unwrap_or(t) == norm) {
                return false;
            }
        }
        !(self.vpn)(&s.socket_ip, s.scope) && (s.client_ip == s.socket_ip || !(self.vpn)(addr, 0))
    }

    /// `isTrustedHostRequest(req)`.
    fn is_trusted_host_request(&self, req: &Request, cfg: &Value) -> bool {
        let own = (self.hostname)();
        request_host_names(req.headers(), cfg).iter().all(|h| is_trusted_box_host(h, cfg, &own))
    }

    fn push(ctx: &Ctx, event: &str, details: Value) {
        crate::server_utils::push_log(ctx, event, details, None, None);
    }

    /// `pushLog(event, details, actorContext(req))` – Absender in eigene Spalten.
    fn push_by(ctx: &Ctx, event: &str, details: Value, req: &Request) {
        crate::server_utils::push_log(ctx, event, details, Some(&actor_context(req)), None);
    }

    /// `logHostRefusal(req, reason)` – gedrosselt je Host (10 min, höchstens 256 Schlüssel).
    fn log_host_refusal(&self, req: &Request, cfg: &Value, ctx: &Ctx, reason: &str) {
        let own = (self.hostname)();
        let names = request_host_names(req.headers(), cfg);
        let host = names.iter().find(|h| !is_trusted_box_host(h, cfg, &own)).or(names.first()).cloned().unwrap_or_default();
        let key = format!("{reason}|{host}");
        let now = Instant::now();
        {
            let mut m = self.host_refusals.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = m.iter().position(|(k, _)| *k == key) {
                if now.saturating_duration_since(m[pos].1) < HOST_REFUSAL_LOG {
                    return;
                }
                m.remove(pos);
            }
            if m.len() >= HOST_REFUSAL_LOG_MAX {
                m.pop_front();
            }
            m.push_back((key, now));
        }
        let d = json!({
            "host": host.chars().take(200).collect::<String>(),
            "path": req.uri().path().chars().take(200).collect::<String>(),
            "method": req.method().as_str(),
            "hint": "Host ist kein Heimnetz-Name: mit API-Token anmelden. allowedHosts nur nutzen, wenn dort alle genutzten Namen samt Port stehen — sonst sperrt die Liste IP, .local und Kiosk aus.",
        });
        Self::push_by(ctx, reason, d, req);
    }

    /// `hasValidBearer(req)`.
    fn has_valid_bearer(req: &Request, cfg: &Value) -> bool {
        let Some(Value::String(tok)) = cfg.get("apiToken") else { return false };
        if tok.is_empty() {
            return false;
        }
        let auth = header_str(req.headers(), "authorization");
        auth.strip_prefix("Bearer ").is_some_and(|t| ct_eq(t.as_bytes(), tok.as_bytes()))
    }

    /// `checkWriteOrigin(req, res, pathname)`.
    fn check_write_origin(&self, req: &Request, s: &Seen, cfg: &Value, ctx: &Ctx) -> Result<(), Response> {
        if matches!(s.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
            return Ok(());
        }
        let origin = header_str(req.headers(), "origin").to_string();
        if origin.is_empty() || resolve_cors_allowed_origin(&origin, cfg).is_some() {
            return Ok(());
        }
        if !is_own_origin(&origin, req.headers()) {
            Self::push(ctx, "cors_origin_rejected", json!({ "origin": origin, "path": s.path, "method": s.method.as_str() }));
            return Err(node_json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "cors_origin_not_allowed" })));
        }
        let oh = origin_host(&origin).unwrap_or_default();
        if is_trusted_box_host(&oh, cfg, &(self.hostname)()) && self.is_trusted_host_request(req, cfg) {
            return Ok(());
        }
        if Self::has_valid_bearer(req, cfg) {
            return Ok(());
        }
        self.log_host_refusal(req, cfg, ctx, "same_origin_refused_host");
        Err(node_json(StatusCode::UNAUTHORIZED, &json!({ "ok": false, "error": "unauthorized", "reason": "host_not_trusted" })))
    }

    /// `checkRateLimit(req, res)`.
    fn check_rate_limit(&self, s: &Seen, cfg: &Value) -> Result<(), Response> {
        let is_lan = self.is_local_network(s, cfg);
        let mut key = RateLimiter::key_for(&s.client_ip);
        // Not-Halt: eigenes Kontingent, damit gewöhnliche Abfragen desselben Absenders ihn nie aussperren.
        if s.method == http::Method::POST && s.path == "/api/control/stop" {
            key.insert_str(0, "stop|");
        }
        if self.rate.check(&key, is_lan, Instant::now()) {
            Ok(())
        } else {
            Err(raw_json(StatusCode::TOO_MANY_REQUESTS, &json!({ "error": "Too many requests" }), &[("retry-after", "60")]))
        }
    }

    /// `checkAuth(req, res)`.
    fn check_auth(&self, meta: Option<&RouteMeta>, req: &Request, s: &Seen, cfg: &Value, ctx: &Ctx) -> Result<(), Response> {
        let has_token = matches!(cfg.get("apiToken"), Some(Value::String(t)) if !t.is_empty());
        let token_only = meta.is_some_and(|m| m.auth == AuthClass::TokenOnly);
        // Eine Box ohne Token bekommt ihr erstes wie bisher aus dem Heimnetz, sonst wäre sie von allem mit Tokenpflicht
        // ausgesperrt.
        let first_token = !has_token && s.path == "/api/admin/token/rotate";
        let bearer_only = (token_only && !first_token) || BEARER_REQUIRED_ENDPOINTS.contains(&s.path.as_str());
        let query_token_ok = s.path == "/api/config/export" && !token_only;
        let mut bypass = false;
        // T9-4: `lanTrust` und Token stehen in der beschädigten Datei. Die Werksvorgabe `open` darf sie nicht ersetzen.
        let broken = ctx.config.current().broken;
        if !bearer_only {
            let lan_trust = match cfg.get("security").and_then(|x| x.get("lanTrust")) {
                None | Some(Value::Null) => "open".to_string(),
                Some(v) => js_string(v),
            };
            let lan_trust = if broken { "restricted".to_string() } else { lan_trust };
            if Self::is_loopback(s) {
                bypass = true;
            } else if lan_trust == "open" {
                bypass = self.is_local_network(s, cfg);
            } else if lan_trust == "restricted" {
                let groups: Vec<String> = cfg
                    .get("security")
                    .and_then(|x| x.get("lanSafeGroups"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let lan_safe =
                    s.method == http::Method::GET && is_lan_safe_path(&s.path) && groups.iter().any(|g| g == endpoint_group_for(&s.path));
                let repair = broken && s.method == http::Method::POST && BROKEN_CONFIG_OPEN_POSTS.contains(&s.path.as_str());
                bypass = self.is_local_network(s, cfg) && (lan_safe || repair);
            }
        }
        let refused_for_host = bypass && !self.is_trusted_host_request(req, cfg);
        if bypass && !refused_for_host {
            return Ok(());
        }
        if query_has(&s.query, "token") && !query_token_ok {
            Self::push_by(ctx, "token_in_url_rejected", json!({ "path": s.path, "method": s.method.as_str() }), req);
            return Err(raw_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "token_in_url_forbidden", "hint": "Use Authorization: Bearer <token>" }),
                &[],
            ));
        }
        let token = match cfg.get("apiToken") {
            Some(Value::String(t)) if !t.is_empty() => t.clone(),
            _ => {
                Self::push_by(
                    ctx,
                    "auth_failed",
                    json!({ "path": s.path, "method": s.method.as_str(), "reason": "token_not_configured", "statusCode": 503 }),
                    req,
                );
                if refused_for_host {
                    self.log_host_refusal(req, cfg, ctx, "lan_bypass_refused_host");
                }
                if broken && self.is_local_network(s, cfg) {
                    let detail = "Die config.json ist beschädigt. Bis sie repariert oder ersetzt ist, lässt DVhub aus dem Heimnetz nur Ansehen, Not-Halt und die Einrichtung zu.";
                    return Err(raw_json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "error": "config_broken", "detail": detail }), &[]));
                }
                if token_only {
                    let open = matches!(cfg.pointer("/security/lanTrust").and_then(Value::as_str), None | Some("open"));
                    let detail = if open { TOKEN_MISSING_HINT } else { TOKEN_MISSING_HINT_LOCKED };
                    return Err(node_json(
                        StatusCode::SERVICE_UNAVAILABLE,
                        &json!({ "ok": false, "error": "api_token_not_configured", "detail": detail }),
                    ));
                }
                return Err(raw_json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "error": "api_token_not_configured" }), &[]));
            }
        };
        let auth = header_str(req.headers(), "authorization");
        if auth.strip_prefix("Bearer ").is_some_and(|t| ct_eq(t.as_bytes(), token.as_bytes())) {
            return Ok(());
        }
        if query_token_ok
            && let Some(t) = query_get(&s.query, "token")
            && !t.is_empty()
            && ct_eq(t.as_bytes(), token.as_bytes())
        {
            return Ok(());
        }
        let reason = if auth.is_empty() { "bearer_missing" } else { "bearer_invalid" };
        Self::push_by(ctx, "auth_failed", json!({ "path": s.path, "method": s.method.as_str(), "reason": reason, "statusCode": 401 }), req);
        if refused_for_host {
            self.log_host_refusal(req, cfg, ctx, "lan_bypass_refused_host");
        }
        if token_only {
            // Ein Link im Browser (Datenbank-Download): lesbarer Satz statt JSON.
            if s.method == http::Method::GET && header_str(req.headers(), "accept").contains("text/html") {
                return Err(dvhub_core::http::text(StatusCode::UNAUTHORIZED, TOKEN_REQUIRED_HINT));
            }
            return Err(token_required(reason));
        }
        let body = if refused_for_host {
            json!({ "error": "unauthorized", "reason": "host_not_trusted" })
        } else {
            json!({ "error": "unauthorized" })
        };
        Err(raw_json(StatusCode::UNAUTHORIZED, &body, &[]))
    }

    /// Die ganze Kette für eine Anfrage (`meta = None`: keine Route passt).
    pub fn run(&self, meta: Option<&RouteMeta>, req: &Request, ctx: &Ctx) -> Result<(), Response> {
        // Ausfall der VPN-Erkennung bei einer früheren Anfrage: einmal je Start melden.
        if let Some(e) = dvhub_config::vpn_iface::take_failure() {
            tracing::warn!("VPN-Absender nicht erkennbar, private Adressen gelten als Heimnetz: {e}");
            Self::push(ctx, "vpn_sender_detection_unavailable", json!({ "error": e, "effect": "private_addresses_count_as_lan" }));
        }
        let cfg = ctx.config.effective();
        let s = Self::seen(req, &cfg);
        let get = s.method == http::Method::GET;
        // 1. Lebenszeichen vor allem anderen.
        if s.path == "/healthz" && get {
            return Ok(());
        }
        // 1b. WebSocket der Handy-App (Schema `Public`): Node nimmt das Upgrade vor der ganzen Kette an
        // (`server.js:3084` `web.on('upgrade')`, ohne Host-Prüfung und ohne Token) – wer etwas bekommt, entscheidet
        // allein die Relay-Kryptografie im Dienst (`dvhub-mobile`). Der Handler nimmt nur Upgrades an.
        if s.path == "/api/mobile-link/ws" && get {
            return Ok(());
        }
        // 2. Host-Allowlist (Box-intern ausgenommen).
        let host = header_str(req.headers(), "host");
        let box_internal = (s.path == "/api/eos/restart-request" || s.path == "/api/eos/solution-ready")
            && Self::is_loopback(&s)
            && is_loopback_host_header(host);
        let host_val = request_host(req.headers(), &cfg);
        if !box_internal && !is_host_allowed(&host_val, &cfg) {
            Self::push(
                ctx,
                "host_header_rejected",
                json!({
                    "host": host_val,
                    "forwarded": req.headers().contains_key("x-forwarded-host"),
                    "trustProxy": cfg.get("trustProxy") == Some(&Value::Bool(true)),
                    "path": s.path,
                }),
            );
            return Err(node_json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "host_not_allowed" })));
        }
        // 3. Herkunft schreibender Aufrufe.
        if s.path.starts_with("/api/") {
            self.check_write_origin(req, &s, &cfg, ctx)?;
        }
        // 4. Öffentlich.
        if get && (s.path == "/" || s.path == "/health") {
            return Ok(());
        }
        // 5. Einrichtungsfenster.
        if s.path == "/api/setup/state" || s.path == "/api/setup/complete" {
            self.check_rate_limit(&s, &cfg)?;
            if (!Self::is_loopback(&s) && !self.is_local_network(&s, &cfg)) || !self.is_trusted_host_request(req, &cfg) {
                Self::push_by(ctx, "setup_window_denied_non_lan", json!({ "path": s.path }), req);
                return Err(node_json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "setup_window_lan_only" })));
            }
            if meta.is_none() {
                return Err(node_json(StatusCode::NOT_FOUND, &json!({ "ok": false, "error": "not_found" })));
            }
            return Ok(());
        }
        // 6. Prüfen selbst.
        if s.path == "/api/input/push" && (get || s.method == http::Method::POST) {
            // `handleInputPush` beginnt mit `checkRateLimit` (Schlüssel prüft der Handler).
            self.check_rate_limit(&s, &cfg)?;
            return Ok(());
        }
        if s.path == "/api/installer" || s.path.starts_with("/api/installer/") {
            // Node `handleInstallerRequest` (routes-api.js:3120 @84694cce): Registrierung, Anmeldung, Info und die
            // Delegierungen prüfen selbst (Portal-Sitzung). Die Kundenrouten laufen durch `checkAuth` – für jede
            // Methode, entscheidend ist der Pfad. Der Versuchszähler der Installateur-Routen sitzt im Handler.
            if INSTALLER_CUSTOMER_PATHS.contains(&s.path.as_str()) {
                self.check_auth(meta, req, &s, &cfg, ctx)?;
            }
            return Ok(());
        }
        if meta.is_some_and(|m| m.auth == AuthClass::Ticket) {
            // Den Einmal-Schein prüft der Handler (`dvhub-store`, `/api/db/backup/file`).
            self.check_rate_limit(&s, &cfg)?;
            return Ok(());
        }
        // 7. Globales Tor.
        if s.path.starts_with("/api/") || s.path.starts_with("/dv/") {
            self.check_rate_limit(&s, &cfg)?;
            self.check_auth(meta, req, &s, &cfg, ctx)?;
        }
        // 8. Container.
        if self.container && CONTAINER_REFUSED_ENDPOINTS.contains(&s.path.as_str()) {
            return Err(node_json(
                StatusCode::CONFLICT,
                &json!({ "ok": false, "code": "container_runtime", "error": container_refused_error(std::env::var("DVHUB_UPDATE_VIA").ok().as_deref()) }),
            ));
        }
        // 9. API-Doku.
        if matches!(s.path.as_str(), "/api-docs.html" | "/api-docs" | "/openapi.json" | "/api-docs-init.js") {
            self.check_auth(meta, req, &s, &cfg, ctx)?;
        }
        // 10. Nur von der Box selbst (`/api/eos/restart-request`, `/api/eos/solution-ready`): Node prüft
        //     `isLoopbackRequest(req)` im Handler → 403 `loopback_only`; hier einmal für alle Routen der Klasse.
        if meta.is_some_and(|m| m.auth == AuthClass::Loopback) && !Self::is_loopback(&s) {
            return Err(crate::server_utils::json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "loopback_only" })));
        }
        Ok(())
    }
}

/// Was bei beschädigter `config.json` aus dem Heimnetz ohne Token offen bleibt, zusätzlich zum lesenden Umfang von
/// `restricted` und zum Einrichtungsfenster: Not-Halt und das Ersetzen der Config (nur mit ausdrücklicher Bestätigung, sonst 409).
const BROKEN_CONFIG_OPEN_POSTS: [&str; 3] = ["/api/control/stop", "/api/config", "/api/config/import"];

/// Kundenseitige Installateur-Pfade, die in Node durch `checkAuth` gehen (routes-api.js:3159–3163).
const INSTALLER_CUSTOMER_PATHS: [&str; 7] = [
    "/api/installer/list",
    "/api/installer/confirm",
    "/api/installer/revoke",
    "/api/installer/settings",
    "/api/installer/client/pair",
    "/api/installer/client/status",
    "/api/installer/client/disconnect",
];

/// `/^(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$/i`.
fn is_loopback_host_header(h: &str) -> bool {
    let l = h.to_lowercase();
    let rest = ["127.0.0.1", "localhost", "[::1]"].iter().find_map(|p| l.strip_prefix(p));
    match rest {
        Some("") => true,
        Some(r) => r.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

#[async_trait::async_trait]
impl Authorizer for ApiAuthorizer {
    async fn check(&self, meta: Option<&RouteMeta>, req: &mut Request, ctx: &Ctx) -> Result<(), Response> {
        self.run(meta, req, ctx)
    }
}
