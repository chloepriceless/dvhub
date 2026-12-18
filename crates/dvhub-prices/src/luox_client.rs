//! LUOX-Kundenportal (Lumenaza), inoffizielle Portal-Schnittstelle (Node `services/tariff-provider/luox-client.js`
//! @84694cce).
//!
//! Anmeldung `GET /login` (CSRF + Cookies) → `POST /api/login/`; Refresh `POST /api/refresh_token/` rotiert **beide**
//! Werte; Daten `GET /api/<pfad>` mit Bearer-JWT, abgelehnt = 302 auf /login. Nur lesen: Freigabeliste der GET-Pfade
//! ([`assert_read_only_path`]). Erneuerungen je Token-Datei nacheinander (Rotation). Meldungen nie mit Zugangsdaten.

use crate::common::{REQUEST_TIMEOUT_MS, TariffProviderError, TpResult};
use crate::fetch::{Fetch, FetchError, Request, Response};
use crate::js::{self, truthy};
use crate::token_cache::{binding_for, load_bound_cache, write_cache};
use regex_lite::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

pub const PORTAL_BASE: &str = "https://portal.luox-energy.de";
pub const LOGIN_PAGE_URL: &str = "https://portal.luox-energy.de/login";
pub const LOGIN_URL: &str = "https://portal.luox-energy.de/api/login/";
pub const REFRESH_URL: &str = "https://portal.luox-energy.de/api/refresh_token/";
const API_BASE: &str = "https://portal.luox-energy.de/api/";
const USER_AGENT: &str = "DVhub (https://dvhub.online)";
const REFRESH_BEFORE_MS: i64 = 10 * 60_000;
const FALLBACK_TOKEN_LIFETIME_MS: i64 = 6 * 24 * 60 * 60_000;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

fn read_only_paths() -> &'static [Regex] {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        let id = "[A-Za-z0-9][A-Za-z0-9-]{0,40}";
        let date = "[0-9]{4}-[0-9]{2}-[0-9]{2}";
        [
            "^config$".to_string(),
            "^contracts$".to_string(),
            "^epex_price_today/$".to_string(),
            format!("^products/{id}/{date}/{date}$"),
            format!("^energy_data/{id}/(?:prod|slp)/(?:LGS|other_then_LGS)/(?:day|month|year)/{date}/{date}/$"),
            format!("^epex_price/{id}/{date}/{date}/(?:producer|consumer)/$"),
            format!("^get_plant_details/{id}$"),
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

/// `assertReadOnlyPath(p)`: wirft (`forbidden_path`), wenn der Pfad kein freigegebener lesender Portal-Pfad ist.
pub fn assert_read_only_path(p: &str) -> TpResult<String> {
    if read_only_paths().iter().any(|r| r.is_match(p)) {
        return Ok(p.to_string());
    }
    let short: String =
        p.encode_utf16().take(80).collect::<Vec<u16>>().iter().map(|u| char::from_u32(u32::from(*u)).unwrap_or('\u{fffd}')).collect();
    Err(TariffProviderError::new("forbidden_path", format!("LUOX-Portalpfad nicht freigegeben (nur lesende Abrufe): {short}")))
}

fn input_tags(html: &str) -> Vec<&str> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)<input\b[^>]*>").ok())
        .as_ref()
        .map(|r| r.find_iter(html).map(|m| m.as_str()).collect())
        .unwrap_or_default()
}

fn attr_is(tag: &str, name: &str, want: &str) -> bool {
    let p = format!(r#"(?i)\b{name}\s*=\s*["']{want}["']"#);
    Regex::new(&p).is_ok_and(|r| r.is_match(tag))
}

/// `value=(["'])([^"']+)\1` ohne Rückbezug: gleiches Anführungszeichen vorn und hinten.
fn value_attr(tag: &str) -> Option<String> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r#"(?i)\bvalue\s*=\s*(["'])([^"']+)(["'])"#).ok()).as_ref()?;
    // JS sucht die erste Stelle, an der das ganze Muster mit gleichem Anführungszeichen passt.
    let mut start = 0;
    while let Some(c) = r.captures_at(tag, start) {
        let (a, b) = (c.get(1)?.as_str(), c.get(3)?.as_str());
        if a == b {
            return Some(c.get(2)?.as_str().to_string());
        }
        start = c.get(0)?.start() + 1;
    }
    None
}

/// `extractCsrf(html)`: `input#csrf`, sonst Djangos `csrfmiddlewaretoken`.
pub fn extract_csrf(html: &str) -> Option<String> {
    let tags = input_tags(html);
    for (name, want) in [("id", "csrf"), ("name", "csrfmiddlewaretoken")] {
        for tag in &tags {
            if !attr_is(tag, name, want) {
                continue;
            }
            if let Some(v) = value_attr(tag) {
                return Some(v);
            }
        }
    }
    None
}

/// `parseSetCookies(headers)`: Name → Wert (Einfügereihenfolge). `list` = einzelne Kopfzeilen (getSetCookie), sonst
/// `joined` = zusammengefügte Kopfzeile (an Kommas getrennt, die einen neuen Cookie beginnen).
pub fn parse_set_cookies(list: &[String], joined: Option<&str>) -> Vec<(String, String)> {
    let lines: Vec<String> = if !list.is_empty() {
        list.to_vec()
    } else if let Some(j) = joined.filter(|j| !j.is_empty()) {
        split_joined_cookies(j)
    } else {
        Vec::new()
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for line in lines {
        let first = line.split(';').next().unwrap_or("").trim();
        if let Some(eq) = first.find('=').filter(|e| *e > 0) {
            let (k, v) = (first[..eq].trim().to_string(), first[eq + 1..].trim().to_string());
            match out.iter_mut().find(|(n, _)| *n == k) {
                Some(e) => e.1 = v,
                None => out.push((k, v)),
            }
        }
    }
    out
}

/// `split(/,(?=\s*[A-Za-z0-9_.-]+=)/)`.
fn split_joined_cookies(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut parts = Vec::new();
    let mut last = 0;
    for i in 0..b.len() {
        if b[i] != b',' {
            continue;
        }
        let mut j = i + 1;
        while j < b.len() && (b[j] as char).is_ascii_whitespace() {
            j += 1;
        }
        let name_start = j;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b"_.-".contains(&b[j])) {
            j += 1;
        }
        if j > name_start && j < b.len() && b[j] == b'=' {
            parts.push(s[last..i].to_string());
            last = i + 1;
        }
    }
    parts.push(s[last..].to_string());
    parts
}

/// Base64/Base64url wie Node `Buffer.from(s, 'base64url')`: beide Alphabete, Füllzeichen beendet, Fremdes übersprungen.
pub fn base64_lenient(s: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    out
}

/// `jwtExp(token)`: `exp`-Claim (Sekunden) ohne Signaturprüfung.
pub fn jwt_exp(token: &str) -> Option<f64> {
    let part = token.split('.').nth(1).filter(|p| !p.is_empty())?;
    let data: Value = serde_json::from_str(&String::from_utf8_lossy(&base64_lenient(part))).ok()?;
    data.get("exp").and_then(Value::as_f64)
}

fn network_error(e: &FetchError) -> TariffProviderError {
    let kind = match e {
        FetchError::Timeout => "Zeitüberschreitung".to_string(),
        FetchError::Network(c) if c.is_empty() => "Fehler".to_string(),
        FetchError::Network(c) => c.clone(),
    };
    TariffProviderError::new("network", format!("LUOX-Portal nicht erreichbar ({kind})."))
}

fn read_text(res: &Response) -> String {
    if res.body.len() > MAX_BODY_BYTES { String::new() } else { res.text() }
}

/// `readJson`: `None` = leer (null), `Some(None)` = kein JSON (undefined).
fn read_json(res: &Response) -> Option<Option<Value>> {
    let t = read_text(res);
    if t.is_empty() {
        return None;
    }
    Some(serde_json::from_str(&t).ok())
}

fn json_of(res: &Response) -> Value {
    read_json(res).flatten().unwrap_or(Value::Null)
}

fn is_redirect(s: u16) -> bool {
    (300..400).contains(&s)
}

/// Je Token-Datei nur eine Erneuerung gleichzeitig (prozessweit, wie Node `renewLocks`).
fn renew_lock(key: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static L: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut m = L.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(m.entry(key.to_path_buf()).or_default())
}

/// Antwort von `getJson`/`getBinary`.
pub enum Body {
    Json(Value),
    Binary(Vec<u8>),
}

/// `createLuoxPortalClient({email, password, cacheFile, now, timeoutMs})`.
pub struct LuoxPortalClient {
    email: String,
    password: String,
    cache_file: Option<PathBuf>,
    fetch: Arc<dyn Fetch>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    timeout_ms: u64,
    memory: Mutex<Option<Value>>,
    memory_lock: Arc<tokio::sync::Mutex<()>>,
}

impl LuoxPortalClient {
    pub fn new(
        email: &str,
        password: &str,
        cache_file: Option<PathBuf>,
        fetch: Arc<dyn Fetch>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        timeout_ms: Option<u64>,
    ) -> Self {
        Self {
            email: email.into(),
            password: password.into(),
            cache_file,
            fetch,
            now,
            timeout_ms: timeout_ms.unwrap_or(REQUEST_TIMEOUT_MS),
            memory: Mutex::new(None),
            memory_lock: Arc::default(),
        }
    }

    fn base(&self, req: Request) -> Request {
        req.header("User-Agent", USER_AGENT).header("Accept", "application/json, */*")
    }

    async fn request(&self, req: Request) -> TpResult<Response> {
        self.fetch.fetch(req).await.map_err(|e| network_error(&e))
    }

    async fn load_entry(&self) -> Option<Value> {
        match &self.cache_file {
            None => self.memory.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            Some(f) => load_bound_cache(f, &self.email, &self.password).await,
        }
    }

    async fn save_entry(&self, cached: Option<&Value>, data: &Value) -> TpResult<Value> {
        let mut e = match binding_for(&self.email, &self.password, cached).await {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        e.insert("token".into(), data.get("token").cloned().unwrap_or(Value::Null));
        e.insert("refreshToken".into(), data.get("refresh_token").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null));
        let uid = data
            .get("user_id")
            .filter(|x| !x.is_null())
            .or_else(|| cached.and_then(|c| c.get("userId")).filter(|x| !x.is_null()))
            .cloned()
            .unwrap_or(Value::Null);
        e.insert("userId".into(), uid);
        e.insert("obtainedAt".into(), json!((self.now)()));
        let entry = Value::Object(e);
        if let Some(f) = &self.cache_file {
            write_cache(f, &entry).map_err(|e| TariffProviderError::new("api", format!("LUOX-Token nicht speicherbar ({})", e.kind())))?;
        }
        *self.memory.lock().unwrap_or_else(PoisonError::into_inner) = Some(entry.clone());
        Ok(entry)
    }

    fn fresh(&self, entry: Option<&Value>) -> bool {
        let Some(e) = entry else { return false };
        let Some(tok) = e.get("token").filter(|t| truthy(Some(t))) else { return false };
        let exp = jwt_exp(&js::to_js_string(Some(tok))).filter(|x| *x != 0.0);
        let expires_at = match exp {
            Some(x) => x * 1000.0,
            None => {
                let o = e.get("obtainedAt").filter(|x| truthy(Some(x)));
                (if o.is_some() { js::number(o) } else { 0.0 }) + FALLBACK_TOKEN_LIFETIME_MS as f64
            }
        };
        expires_at - (self.now)() as f64 > REFRESH_BEFORE_MS as f64
    }

    async fn login(&self) -> TpResult<Value> {
        let page = self
            .request(Request::get(LOGIN_PAGE_URL, self.timeout_ms).header("User-Agent", USER_AGENT).header("Accept", "text/html").follow())
            .await?;
        if page.status >= 400 {
            return Err(TariffProviderError::new("api", format!("LUOX-Anmeldeseite antwortet mit HTTP {}.", page.status)));
        }
        let csrf = extract_csrf(&read_text(&page))
            .ok_or_else(|| TariffProviderError::new("format", "LUOX-Anmeldeseite ohne CSRF-Feld (Portal geändert?)."))?;
        let list: Vec<String> = page.header_all("set-cookie").iter().map(|s| s.to_string()).collect();
        let cookie = parse_set_cookies(&list, None).iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        let body = js::stringify(&json!({ "username": self.email, "password": self.password }));
        let mut req = self
            .base(Request::post(LOGIN_URL, body, self.timeout_ms))
            .header("Content-Type", "application/json")
            .header("X-CSRFToken", csrf)
            .header("Referer", LOGIN_PAGE_URL);
        if !cookie.is_empty() {
            req = req.header("Cookie", cookie);
        }
        let res = self.request(req).await?;
        let json = json_of(&res);
        if res.status == 200 && truthy(json.get("token")) {
            return Ok(json);
        }
        Err(match res.status {
            400 | 401 => {
                TariffProviderError::new("auth", format!("LUOX-Anmeldung abgelehnt (HTTP {}) — E-Mail/Passwort prüfen.", res.status))
            }
            403 => TariffProviderError::new("api", "LUOX-Anmeldung abgelehnt (HTTP 403, CSRF-Prüfung) — Portal geändert?"),
            200 => TariffProviderError::new("format", "LUOX-Anmeldung ohne Token in der Antwort."),
            s => TariffProviderError::new("api", format!("LUOX-Anmeldung fehlgeschlagen (HTTP {s}).")),
        })
    }

    async fn refresh(&self, entry: &Value) -> TpResult<Option<Value>> {
        let body = js::stringify(&json!({ "token": entry.get("token"), "refresh_token": entry.get("refreshToken") }));
        let res =
            self.request(self.base(Request::post(REFRESH_URL, body, self.timeout_ms)).header("Content-Type", "application/json")).await?;
        let json = json_of(&res);
        if res.status == 200 && truthy(json.get("token")) {
            let mut m = match json {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            let rt = m
                .get("refresh_token")
                .filter(|x| truthy(Some(x)))
                .cloned()
                .or_else(|| entry.get("refreshToken").cloned())
                .unwrap_or(Value::Null);
            m.insert("refresh_token".into(), rt);
            let uid = m.get("user_id").filter(|x| !x.is_null()).cloned().or_else(|| entry.get("userId").cloned()).unwrap_or(Value::Null);
            m.insert("user_id".into(), uid);
            return Ok(Some(Value::Object(m)));
        }
        Ok(None)
    }

    /// Gültiges Token: Speicher → Refresh (rotiert) → Anmeldung mit Passwort.
    async fn token(&self, force: bool, rejected: Option<&str>) -> TpResult<String> {
        if self.email.is_empty() || self.password.is_empty() {
            return Err(TariffProviderError::new("auth", "E-Mail und Passwort des LUOX-Kundenportals fehlen."));
        }
        if !force {
            let current = self.load_entry().await;
            if self.fresh(current.as_ref()) {
                return Ok(current.and_then(|c| c.get("token").map(|t| js::to_js_string(Some(t)))).unwrap_or_default());
            }
        }
        let lock = match &self.cache_file {
            Some(f) => renew_lock(f),
            None => Arc::clone(&self.memory_lock),
        };
        let _g = lock.lock().await;
        let cached = self.load_entry().await;
        if let Some(c) = &cached
            && let Some(t) = c.get("token").filter(|t| truthy(Some(t))).map(|t| js::to_js_string(Some(t)))
            && Some(t.as_str()) != rejected
            && (force || self.fresh(Some(c)))
        {
            return Ok(t);
        }
        let mut data = None;
        if let Some(c) = cached.as_ref().filter(|c| truthy(c.get("refreshToken"))) {
            match self.refresh(c).await {
                Ok(d) => data = d,
                Err(e) if e.code == "network" => return Err(e),
                Err(_) => {}
            }
        }
        let data = match data {
            Some(d) => d,
            None => self.login().await?,
        };
        let e = self.save_entry(cached.as_ref(), &data).await?;
        Ok(e.get("token").map(|t| js::to_js_string(Some(t))).unwrap_or_default())
    }

    async fn get(&self, p: &str, binary: bool) -> TpResult<Body> {
        let path = assert_read_only_path(p)?;
        let url = format!("{API_BASE}{path}");
        let mut tok = self.token(false, None).await?;
        for attempt in 0..2 {
            let res = self
                .request(self.base(Request::get(url.clone(), self.timeout_ms)).header("Authorization", format!("Bearer {tok}")))
                .await?;
            if is_redirect(res.status) || res.status == 401 || res.status == 403 {
                if attempt == 0 {
                    let rej = tok.clone();
                    tok = self.token(true, Some(&rej)).await?;
                    continue;
                }
                return Err(TariffProviderError::new("auth", "LUOX-Portal lehnt den Zugriff ab (Token ungültig)."));
            }
            if res.status != 200 {
                let detail = if res.status < 500 { json_of(&res) } else { Value::Null };
                let hint = detail
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(|d| format!(": {}", d.chars().take(120).collect::<String>()))
                    .unwrap_or_default();
                return Err(TariffProviderError::new("api", format!("LUOX-Portal antwortet mit HTTP {}{hint}.", res.status)));
            }
            if binary {
                if res.body.len() > MAX_BODY_BYTES {
                    return Err(TariffProviderError::new("format", "LUOX-Antwort zu groß."));
                }
                return Ok(Body::Binary(res.body));
            }
            return match read_json(&res).flatten() {
                Some(v) if !v.is_null() => Ok(Body::Json(v)),
                _ => Err(TariffProviderError::new("format", "LUOX-Portal liefert kein JSON (Portal geändert?).")),
            };
        }
        Err(TariffProviderError::new("auth", "LUOX-Portal lehnt den Zugriff ab."))
    }

    /// JSON eines freigegebenen lesenden Pfads unter /api/.
    pub async fn get_json(&self, p: &str) -> TpResult<Value> {
        match self.get(p, false).await? {
            Body::Json(v) => Ok(v),
            Body::Binary(_) => Err(TariffProviderError::new("format", "LUOX-Portal liefert kein JSON (Portal geändert?).")),
        }
    }

    /// Binärantwort (Abrechnungs-XLSX).
    pub async fn get_binary(&self, p: &str) -> TpResult<Vec<u8>> {
        match self.get(p, true).await? {
            Body::Binary(b) => Ok(b),
            Body::Json(_) => Err(TariffProviderError::new("format", "LUOX-Antwort zu groß.")),
        }
    }

    /// Nur Anmeldung/Token prüfen.
    pub async fn ensure_token(&self) -> TpResult<bool> {
        self.token(false, None).await.map(|_| true)
    }
}
