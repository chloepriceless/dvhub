//! `services/datenspende/client.js` @84694cce – Protokoll-Client für die COMSYS-Datenspende (RWTH Aachen).
//!
//! Pfade, Statuscodes, Fehlerklassen und das Spalten-Format wie die Node-Vorlage (dort 1:1 nach der
//! Home-Assistant-Integration „powercollect“). Der Sendeweg ist austauschbar ([`DsTransport`]); im Betrieb
//! [`HttpTransport`] über `ctx.http` (Internet geprüft, keine Umleitungen – Node `redirect: 'error'`).

// Fehler sind selten und gehen über Netzwege; ein großer Fehlertyp kostet hier nichts.
#![allow(clippy::result_large_err)]

use async_trait::async_trait;
use dvhub_config::js::{to_js_string, to_number};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::sync::Arc;

pub const DATENSPENDE_BASE_URL: &str = "https://datenspende.comsys.rwth-aachen.de";
pub const MEASUREMENT_FIELDS: [&str; 4] = ["power", "energy", "voltage", "current"];
pub const CLIENT_TYPES: [&str; 5] = ["victron", "home_assistant", "openhab", "shelly", "unknown"];
pub const DEFAULT_CLIENT_TYPE: &str = "victron";
const GZIP_MIN_BYTES: usize = 1024;
const TIMEOUT_MS: u64 = 5_000;
const BATCH_TIMEOUT_MS: u64 = 30_000;

/// Node `normalizeClientType(v)`: bekannter Typ (nach `trim`) oder `victron`.
pub fn normalize_client_type(v: Option<&Value>) -> String {
    let s = match v {
        None | Some(Value::Null) => String::new(),
        Some(x) => to_js_string(Some(x)),
    };
    let t = dvhub_config::js::trim(&s);
    if CLIENT_TYPES.contains(&t) { t.to_string() } else { DEFAULT_CLIENT_TYPE.to_string() }
}

/// Fehlerklasse (Node: Klassen-Hierarchie; `Server` ist auch eine `Conn`-Klasse).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DsKind {
    Conn,
    Server,
    Request,
    Auth,
    Duplicate,
    /// Sonstiger Fehler (Node `Error`).
    Other,
}

/// Node `DatenspendeError` mit den angehefteten Feldern.
#[derive(Debug, Clone, PartialEq)]
pub struct DsError {
    pub kind: DsKind,
    pub code: String,
    pub status: u16,
    pub message: String,
    pub server_message: Option<String>,
    pub step: Option<String>,
    pub reason: Option<String>,
    pub response_keys: Option<Vec<String>>,
}

impl DsError {
    pub fn new(kind: DsKind, message: impl Into<String>, code: &str, status: u16) -> Self {
        Self {
            kind,
            code: code.into(),
            status,
            message: message.into(),
            server_message: None,
            step: None,
            reason: None,
            response_keys: None,
        }
    }
    pub fn request(message: impl Into<String>, code: &str) -> Self {
        Self::new(DsKind::Request, message, code, 0)
    }
    pub fn auth(message: impl Into<String>, code: &str) -> Self {
        Self::new(DsKind::Auth, message, code, 0)
    }
    /// Node `err.name`.
    pub fn name(&self) -> &'static str {
        match self.kind {
            DsKind::Conn => "DatenspendeConnError",
            DsKind::Server => "DatenspendeServerError",
            DsKind::Request => "DatenspendeRequestError",
            DsKind::Auth => "DatenspendeAuthError",
            DsKind::Duplicate => "DatenspendeDuplicateError",
            DsKind::Other => "Error",
        }
    }
    /// `instanceof DatenspendeConnError` (auch `ServerError`).
    pub fn is_conn(&self) -> bool {
        matches!(self.kind, DsKind::Conn | DsKind::Server)
    }
    fn with_step(mut self, step: Option<&str>) -> Self {
        if let Some(s) = step {
            self.step = Some(s.into());
        }
        self
    }
}

impl std::fmt::Display for DsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

const AUTH_CODES: [&str; 13] = [
    "password_too_short",
    "password_too_long",
    "username_too_short",
    "username_too_long",
    "invalid_username",
    "invalid_secret",
    "authentication_error",
    "invalid_credentials",
    "unauthorized",
    "taken_username",
    "taken_email",
    "validation_email",
    "invalid_email",
];
const REQUEST_CODES: [&str; 5] = ["bad_request", "unexpected_resource_id", "missing_fields", "not_found", "method_not_allowed"];

/// `x || fallback` für JSON-Werte (falsy: fehlt, null, false, 0, NaN, "").
fn or_str(v: Option<&Value>, fallback: &str) -> String {
    if dvhub_config::js::truthy(v) { to_js_string(v) } else { fallback.to_string() }
}

/// Node `classifyError(status, body)`.
pub fn classify_error(status: u16, body: &Value) -> DsError {
    let data = body.as_object();
    let code = or_str(data.and_then(|d| d.get("error")), "unknown_error");
    let message = or_str(data.and_then(|d| d.get("message")), "Unknown error");
    let text = format!("{status} {code}: {message}");
    let kind = if code == "duplicate_entry" {
        DsKind::Duplicate
    } else if AUTH_CODES.contains(&code.as_str()) && matches!(status, 400 | 401 | 409) {
        DsKind::Auth
    } else if REQUEST_CODES.contains(&code.as_str()) && (400..500).contains(&status) {
        DsKind::Request
    } else if status == 500 && code == "internal_server_error" {
        DsKind::Server
    } else if status == 401 || status == 403 {
        DsKind::Auth
    } else if status == 429 {
        DsKind::Conn
    } else if status >= 500 {
        DsKind::Server
    } else {
        DsKind::Request
    };
    let mut e = DsError::new(kind, text, &code, status);
    e.server_message = Some(message);
    e
}

/// Node `usableId(v)`: nicht-leerer String oder endliche Zahl > 0, sonst `None`.
pub fn usable_id(v: Option<&Value>) -> Option<Value> {
    match v {
        Some(Value::String(s)) if !dvhub_config::js::trim(s).is_empty() => Some(Value::String(s.clone())),
        Some(Value::Number(n)) if n.as_f64().is_some_and(|x| x.is_finite() && x > 0.0) => Some(Value::Number(n.clone())),
        _ => None,
    }
}

fn pick_id(data: &Value, wrapper: &str, field: &str) -> Option<Value> {
    if !(data.is_object() || data.is_array()) {
        return None;
    }
    usable_id(data.get(field)).or_else(|| usable_id(data.get(wrapper).and_then(|w| w.get(field))))
}

fn response_keys(data: &Value) -> Vec<String> {
    data.as_object().map(|m| m.keys().take(20).cloned().collect()).unwrap_or_default()
}

fn missing_id(step: &str, what: &str, data: &Value) -> DsError {
    let keys = response_keys(data);
    let mut e = DsError::request(
        format!("Antwort ohne {what} (Schlüssel der Antwort: {})", if keys.is_empty() { "keine".into() } else { keys.join(", ") }),
        "bad_response",
    );
    e.step = Some(step.into());
    e.response_keys = Some(keys);
    e
}

/// Web-Sitzung nach Anmeldung (Node `{ token, userId }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub token: Value,
    pub user_id: Value,
}

impl Session {
    pub fn token_str(&self) -> String {
        to_js_string(Some(&self.token))
    }
}

fn session_from(data: &Value, step: &str) -> Result<Session, DsError> {
    let token = usable_id(data.get("token"));
    let user = usable_id(data.get("user").and_then(|u| u.get("id")));
    match (token, user) {
        (Some(token), Some(user_id)) => Ok(Session { token, user_id }),
        _ => Err(missing_id(step, "Token/Nutzer-ID", data)),
    }
}

/// Node `columnarPayload(readings)`: je Zähler `dt` (Sekunden ab dem frühesten Zeitstempel) und Spalten je Messgröße.
/// `readings`: `{ meter_id, timestamp, power?, energy?, voltage?, current? }`.
pub fn columnar_payload(readings: &[Value]) -> Value {
    let ts = |r: &Value| r.get("timestamp").and_then(Value::as_str).unwrap_or("").to_string();
    let parse = |s: &str| crate::jsdate::date_parse(s).map_or(f64::NAN, |x| x as f64);
    let mut first = readings.first().map(ts).unwrap_or_default();
    for r in readings {
        let t = ts(r);
        if parse(&t) < parse(&first) {
            first = t;
        }
    }
    let base = parse(&first);
    // Map über die Zähler-ID in Einfügereihenfolge (JS `Map` mit Werten als Schlüssel).
    let mut meters: Vec<(Value, Map<String, Value>)> = Vec::new();
    for r in readings {
        let id = r.get("meter_id").cloned().unwrap_or(Value::Null);
        let pos = match meters.iter().position(|(k, _)| *k == id) {
            Some(p) => p,
            None => {
                let mut m = Map::new();
                m.insert("id".into(), id.clone());
                m.insert("dt".into(), json!([]));
                meters.push((id, m));
                meters.len() - 1
            }
        };
        let m = &mut meters[pos].1;
        let index = m["dt"].as_array().map_or(0, Vec::len);
        let dt = dvhub_types::js::math_round((parse(&ts(r)) - base) / 1000.0);
        if let Some(a) = m.get_mut("dt").and_then(Value::as_array_mut) {
            a.push(dvhub_config::js::num(dt));
        }
        for field in MEASUREMENT_FIELDS {
            let v = match r.get(field) {
                None | Some(Value::Null) => continue,
                Some(v) => v.clone(),
            };
            let col = m.entry(field).or_insert_with(|| json!([]));
            if let Some(c) = col.as_array_mut() {
                while c.len() < index {
                    c.push(Value::Null);
                }
                c.push(v);
            }
        }
    }
    let mut out = Vec::new();
    for (_, mut m) in meters {
        let n = m["dt"].as_array().map_or(0, Vec::len);
        for field in MEASUREMENT_FIELDS {
            if let Some(c) = m.get_mut(field).and_then(Value::as_array_mut) {
                while c.len() < n {
                    c.push(Value::Null);
                }
            }
        }
        out.push(Value::Object(m));
    }
    json!({ "t0": first, "meters": out })
}

/// Node `encodeURIComponent`.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Eine Anfrage an den Projekt-Server.
#[derive(Debug, Clone, PartialEq)]
pub struct DsRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
}

/// Sendeweg: `(Status, Körper)` oder Verbindungsgrund (Node `connectionReason(e)`: `ENOTFOUND`, `ECONNREFUSED`,
/// `ETIMEDOUT` …).
#[async_trait]
pub trait DsTransport: Send + Sync {
    async fn send(&self, r: DsRequest) -> Result<(u16, String), String>;
}

/// Echter Weg über `ctx.http`. `lan = true` nur für eine per `DV_DATENSPENDE_URL` gesetzte Test-/Diagnose-Adresse
/// (Node prüft dort nichts); der Projekt-Server geht über den geprüften Internet-Weg.
pub struct HttpTransport {
    pub http: dvhub_core::OutboundHttp,
    pub lan: bool,
}

/// Node `connectionReason` für reqwest-Fehler.
pub fn reqwest_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "ETIMEDOUT".into();
    }
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(e);
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return "ECONNREFUSED".into(),
                std::io::ErrorKind::ConnectionReset => return "ECONNRESET".into(),
                std::io::ErrorKind::TimedOut => return "ETIMEDOUT".into(),
                _ => {}
            }
        }
        let t = s.to_string();
        if t.contains("dns error") || t.contains("failed to lookup") {
            return "ENOTFOUND".into();
        }
        src = s.source();
    }
    dvhub_core::outbound::error_text(e).chars().take(120).collect()
}

#[async_trait]
impl DsTransport for HttpTransport {
    async fn send(&self, r: DsRequest) -> Result<(u16, String), String> {
        let method = if r.method == "GET" { reqwest::Method::GET } else { reqwest::Method::POST };
        let rb = if self.lan { self.http.lan(method, &r.url) } else { self.http.internet(method, &r.url) };
        let mut rb = rb.map_err(|e| e.to_string().chars().take(120).collect::<String>())?;
        rb = rb.timeout(std::time::Duration::from_millis(r.timeout_ms));
        for (k, v) in &r.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some(b) = r.body {
            rb = rb.body(b);
        }
        let res = rb.send().await.map_err(|e| reqwest_reason(&e))?;
        let status = res.status().as_u16();
        // Node `redirect: 'error'`: eine Umleitung ist ein Verbindungsfehler (`fetch failed`).
        if (300..400).contains(&status) {
            return Err("fetch failed".into());
        }
        Ok((status, res.text().await.unwrap_or_default()))
    }
}

/// Node `createDatenspendeClient({ baseUrl, fetchImpl })`.
#[derive(Clone)]
pub struct DsClient {
    api: String,
    t: Arc<dyn DsTransport>,
}

struct Call<'a> {
    method: &'static str,
    path: String,
    headers: Vec<(String, String)>,
    json: Option<Value>,
    body: Option<Vec<u8>>,
    timeout_ms: u64,
    ok: &'a [u16],
    step: Option<&'a str>,
}

fn key_headers(api_key: &str) -> Result<Vec<(String, String)>, DsError> {
    if api_key.is_empty() {
        return Err(DsError::auth("API-Key fehlt", "missing_api_key"));
    }
    Ok(vec![("x-api-key".into(), api_key.into())])
}

fn bearer(token: &str) -> Vec<(String, String)> {
    vec![("authorization".into(), format!("Bearer {token}"))]
}

impl DsClient {
    pub fn new(base_url: &str, t: Arc<dyn DsTransport>) -> Self {
        Self { api: format!("{}/api/v1", base_url.trim_end_matches('/')), t }
    }

    async fn call(&self, c: Call<'_>) -> Result<(u16, Value), DsError> {
        let mut headers = Vec::new();
        if c.json.is_some() {
            headers.push(("content-type".to_string(), "application/json".to_string()));
        }
        for (k, v) in c.headers {
            if let Some(p) = headers.iter().position(|(hk, _)| *hk == k) {
                headers[p].1 = v;
            } else {
                headers.push((k, v));
            }
        }
        let body = match c.json {
            Some(j) => Some(serde_json::to_vec(&j).unwrap_or_default()),
            None => c.body,
        };
        let req = DsRequest { method: c.method, url: format!("{}{}", self.api, c.path), headers, body, timeout_ms: c.timeout_ms };
        let (status, text) = match self.t.send(req).await {
            Ok(x) => x,
            Err(reason) => {
                let mut e = DsError::new(DsKind::Conn, format!("Verbindungsfehler: {reason}"), "connection_error", 0);
                e.reason = Some(reason);
                return Err(e.with_step(c.step));
            }
        };
        let data = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::Null) };
        if c.ok.contains(&status) {
            return Ok((status, data));
        }
        Err(classify_error(status, &data).with_step(c.step))
    }

    fn post(path: &str, headers: Vec<(String, String)>, json: Value, ok: &'static [u16], step: Option<&'static str>) -> Call<'static> {
        Call { method: "POST", path: path.into(), headers, json: Some(json), body: None, timeout_ms: TIMEOUT_MS, ok, step }
    }

    pub async fn sign_up(
        &self,
        username: &str,
        password: &str,
        email: Option<&str>,
        secret: Option<&str>,
        consent: bool,
    ) -> Result<Session, DsError> {
        if !consent {
            return Err(DsError::auth("Ohne Einwilligung keine Teilnahme", "consent_required"));
        }
        let mut j = Map::new();
        j.insert("username".into(), json!(username));
        j.insert("password".into(), json!(password));
        j.insert("consent".into(), json!(true));
        if let Some(e) = email.filter(|s| !s.is_empty()) {
            j.insert("email".into(), json!(e));
        }
        if let Some(s) = secret.filter(|s| !s.is_empty()) {
            j.insert("secret".into(), json!(s));
        }
        let (_, d) = self.call(Self::post("/web/auth/sign-up/username", vec![], Value::Object(j), &[201], Some("sign-up"))).await?;
        session_from(&d, "sign-up")
    }

    pub async fn sign_in(&self, username: &str, pw: &str) -> Result<Session, DsError> {
        let j = json!({ "username": username, "password": pw });
        let (_, d) = self.call(Self::post("/web/auth/sign-in/username", vec![], j, &[200], Some("sign-in"))).await?;
        session_from(&d, "sign-in")
    }

    pub async fn sign_out(&self, token: &str) -> Result<(), DsError> {
        let c = Call {
            method: "POST",
            path: "/web/auth/sign-out".into(),
            headers: bearer(token),
            json: None,
            body: None,
            timeout_ms: TIMEOUT_MS,
            ok: &[200],
            step: Some("sign-out"),
        };
        self.call(c).await.map(|_| ())
    }

    /// `household`: `{ userId, name?, numberInhabitants?, zip?, country? }` (schon gefiltert wie Node).
    pub async fn create_household(&self, token: &str, household: Value) -> Result<Value, DsError> {
        let (_, d) = self.call(Self::post("/web/households", bearer(token), household, &[201], Some("households"))).await?;
        pick_id(&d, "household", "id").ok_or_else(|| missing_id("households", "Haushalt-ID", &d))
    }

    pub async fn create_client(&self, token: &str, household_id: &Value, name: &str, kind: &str) -> Result<Value, DsError> {
        let j = json!({ "householdId": household_id, "type": kind, "name": name });
        let (_, d) = self.call(Self::post("/web/clients", bearer(token), j, &[201], Some("clients"))).await?;
        pick_id(&d, "client", "id").ok_or_else(|| missing_id("clients", "Client-ID", &d))
    }

    pub async fn create_api_key(&self, token: &str, client_id: &Value, name: &str) -> Result<String, DsError> {
        let j = json!({ "clientId": client_id, "name": name });
        let (_, d) = self.call(Self::post("/web/auth/api-key/create", bearer(token), j, &[201], Some("api-key"))).await?;
        pick_id(&d, "apiKey", "key").map(|k| to_js_string(Some(&k))).ok_or_else(|| missing_id("api-key", "API-Key", &d))
    }

    pub async fn get_client_id(&self, api_key: &str) -> Result<Value, DsError> {
        let c = Call {
            method: "GET",
            path: "/clients".into(),
            headers: key_headers(api_key)?,
            json: None,
            body: None,
            timeout_ms: TIMEOUT_MS,
            ok: &[201, 200],
            step: Some("api-key-check"),
        };
        let (_, d) = self.call(c).await?;
        usable_id(d.get("clientId")).ok_or_else(|| missing_id("api-key-check", "Client-ID", &d))
    }

    /// Gibt `r.data?.meterId` zurück (`Null`, wenn sie fehlt).
    pub async fn register_meter(&self, api_key: &str, client_id: &Value, meta: &Value) -> Result<Value, DsError> {
        let path = format!("/clients/{}/meters", encode_uri_component(&to_js_string(Some(client_id))));
        let j = json!({ "name": meta.get("name"), "vendor": meta.get("vendor"), "model": meta.get("model") });
        let (_, d) = self.call(Self::post(&path, key_headers(api_key)?, j, &[201], None)).await?;
        Ok(d.get("meterId").cloned().unwrap_or(Value::Null))
    }

    /// `{ accepted, unknownMeters }`.
    pub async fn submit_batch(&self, api_key: &str, client_id: &Value, readings: &[Value]) -> Result<(f64, Vec<Value>), DsError> {
        if readings.is_empty() {
            return Ok((0.0, Vec::new()));
        }
        let mut body = serde_json::to_vec(&columnar_payload(readings)).unwrap_or_default();
        let mut headers = key_headers(api_key)?;
        headers.push(("content-type".into(), "application/json".into()));
        if body.len() >= GZIP_MIN_BYTES {
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
            if enc.write_all(&body).is_ok()
                && let Ok(z) = enc.finish()
            {
                body = z;
                headers.push(("content-encoding".into(), "gzip".into()));
            }
        }
        let c = Call {
            method: "POST",
            path: format!("/clients/{}/meters/batch", encode_uri_component(&to_js_string(Some(client_id)))),
            headers,
            json: None,
            body: Some(body),
            timeout_ms: BATCH_TIMEOUT_MS,
            ok: &[201],
            step: None,
        };
        let (_, d) = self.call(c).await?;
        let acc = to_number(d.get("accepted"));
        let unknown = d.get("unknownMeters").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok((if acc.is_finite() { acc } else { 0.0 }, unknown))
    }
}
