//! Ladestand des E-Autos per Abruf: beliebiger HTTP-Endpunkt (JSON + Pfad) oder Home Assistant (REST, Langzeit-Token)
//! (Node `services/vehicle-pull/index.js` @84694cce). Nur lesend.
//!
//! SSRF: http nur im eigenen Netz (RFC 1918, Loopback, `*.local`), ins Internet nur https; nie Link-Local, 0.0.0.0,
//! Multicast, Zugangsdaten in der URL. Keine Weiterleitungen, Zeitlimit, Antwort höchstens 256 KB.
//!
//! Abweichung (A-P08-20): Abruf über [`PullFetch`]; am `Ctx` geht eine Adresse im eigenen Netz über `ctx.http.lan`,
//! alles andere über `ctx.http.internet` (Prüfresolver). Fehlertexte des Transports („nicht erreichbar: …“) tragen
//! den reqwest-Grund statt Nodes `cause.code`.

use crate::vehicle_mqtt::{parse_plugged, parse_soc_pct};
use async_trait::async_trait;
use dvhub_config::js::{num, to_js_string, to_number, trim};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const VEHICLE_PULL_KINDS: [&str; 2] = ["http", "homeassistant"];
pub const TICK_MS: u64 = 15_000;
pub const MAX_BODY: usize = 256 * 1024;
const DEFAULT_INTERVAL_SEC: f64 = 60.0;
const DEFAULT_TIMEOUT_MS: f64 = 5000.0;
const UNKNOWN_GRACE_MS: f64 = 5.0 * 60_000.0;
const FORBIDDEN_KEYS: [&str; 3] = ["__proto__", "prototype", "constructor"];

fn ipv4(host: &str) -> Option<[u32; 4]> {
    let p: Vec<&str> = host.split('.').collect();
    if p.len() != 4 || !p.iter().all(|x| (1..=3).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let n: Vec<u32> = p.iter().filter_map(|x| x.parse().ok()).collect();
    (n.len() == 4 && n.iter().all(|x| *x <= 255)).then(|| [n[0], n[1], n[2], n[3]])
}

/// Liegt der (schon geprüfte) Host im eigenen Netz? (Node-Begriff `local` in `isAllowedVehicleUrl`.)
fn host_is_local(host: &str) -> Option<bool> {
    if let Some(v4) = ipv4(host) {
        if v4[0] == 0 || v4[0] >= 224 || (v4[0] == 169 && v4[1] == 254) {
            return None;
        }
        return Some(v4[0] == 127 || v4[0] == 10 || (v4[0] == 172 && (16..=31).contains(&v4[1])) || (v4[0] == 192 && v4[1] == 168));
    }
    if host.contains(':') {
        let fe = host.len() >= 3 && host.starts_with("fe") && matches!(host.as_bytes()[2], b'8' | b'9' | b'a' | b'b');
        if host == "::" || fe || host.starts_with("ff") {
            return None;
        }
        return Some(host == "::1" || host.starts_with("fc") || host.starts_with("fd"));
    }
    Some(host == "localhost" || host.ends_with(".local"))
}

/// `(erlaubt, im eigenen Netz)`.
fn classify_url(raw: &str) -> Option<bool> {
    let u = dvhub_core::wurl::parse(trim(raw))?;
    if u.scheme != "http" && u.scheme != "https" {
        return None;
    }
    if !u.username.is_empty() || !u.password.is_empty() {
        return None;
    }
    let host = u.hostname.to_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return None;
    }
    let local = host_is_local(host)?;
    if u.scheme == "http" && !local {
        return None;
    }
    Some(local)
}

/// Node `isAllowedVehicleUrl(raw)`.
pub fn is_allowed_vehicle_url(raw: &str) -> bool {
    classify_url(raw).is_some()
}

/// Liegt eine erlaubte Adresse im eigenen Netz (→ `ctx.http.lan`)?
pub fn is_local_vehicle_url(raw: &str) -> bool {
    classify_url(raw) == Some(true)
}

/// Node `readJsonPath(doc, path)` → `(found, value)`.
pub fn read_json_path(doc: &Value, path: &str) -> (bool, Value) {
    let p = trim(path);
    if p.is_empty() {
        return (true, doc.clone());
    }
    let mut norm = String::new();
    let mut rest = p;
    while let Some(i) = rest.find('[') {
        let after = &rest[i + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after.as_bytes().get(digits) == Some(&b']') {
            norm.push_str(&rest[..i]);
            norm.push('.');
            norm.push_str(&after[..digits]);
            rest = &after[digits + 1..];
        } else {
            norm.push_str(&rest[..=i]);
            rest = after;
        }
    }
    norm.push_str(rest);
    let mut cur = doc.clone();
    for key in norm.split('.').filter(|k| !k.is_empty()) {
        if FORBIDDEN_KEYS.contains(&key) {
            return (false, Value::Null);
        }
        let next = match &cur {
            Value::Object(m) => m.get(key).cloned(),
            Value::Array(a) if key == "length" => Some(json!(a.len())),
            Value::Array(a) => dvhub_config::js::array_index(key).and_then(|i| a.get(i as usize).cloned()),
            _ => None,
        };
        match next {
            Some(v) => cur = v,
            None => return (false, Value::Null),
        }
    }
    (true, cur)
}

/// Node `parseTime(v)`: Sekunden oder Millisekunden als Zahl, sonst `Date.parse`.
pub fn parse_time(v: &Value) -> Option<f64> {
    let js_round = crate::device_heater_load_reservation::js_round;
    match v {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::Number(_) => {
            let n = to_number(Some(v));
            Some(if n < 1e12 { js_round(n * 1000.0) } else { js_round(n) })
        }
        _ => {
            let s = to_js_string(Some(v));
            let numeric = {
                let (a, b) = s.split_once('.').unwrap_or((&s, "0"));
                !a.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit())
            };
            if numeric {
                let n = dvhub_config::js::string_to_number(&s);
                return Some(if n < 1e12 { js_round(n * 1000.0) } else { js_round(n) });
            }
            dvhub_types::jsdate::date_parse(&s).map(|x| x as f64)
        }
    }
}

/// Node `parseSocPct` (streng): nur Zahlen oder nicht leere Zahl-Texte.
fn strict_soc(v: &Value) -> Option<f64> {
    match v {
        Value::Number(_) => parse_soc_pct(v),
        Value::String(s) if !trim(s).is_empty() => parse_soc_pct(v),
        _ => None,
    }
}

/// Fehler des Abrufs (vor dem Lesen der Antwort).
#[derive(Debug, Clone, PartialEq)]
pub enum FetchError {
    /// Zeitlimit (Node `ac.signal.aborted`).
    Timeout,
    /// Nicht erreichbar (Grund).
    Unreachable(String),
    /// Antwort über [`MAX_BODY`].
    TooLarge,
}

/// Ein GET mit `Accept: application/json` (+ Bearer), ohne Weiterleitungen. Rumpf nur bei 2xx (sonst leer).
#[async_trait]
pub trait PullFetch: Send + Sync {
    async fn get(&self, url: &str, token: Option<&str>, timeout_ms: u64) -> Result<(u16, String), FetchError>;
}

/// Der echte Abruf am `Ctx` (Heimnetz → `lan`, sonst `internet`).
pub struct CtxFetch(pub dvhub_core::Ctx);

#[async_trait]
impl PullFetch for CtxFetch {
    async fn get(&self, url: &str, token: Option<&str>, timeout_ms: u64) -> Result<(u16, String), FetchError> {
        let rb = if is_local_vehicle_url(url) {
            self.0.http.lan(reqwest::Method::GET, url)
        } else {
            self.0.http.internet(reqwest::Method::GET, url)
        };
        let mut rb = rb.map_err(|e| FetchError::Unreachable(e.to_string()))?.header("Accept", "application/json");
        if let Some(t) = token {
            rb = rb.header("Authorization", format!("Bearer {t}"));
        }
        let fut = async {
            let mut res = rb.send().await.map_err(|e| FetchError::Unreachable(reqwest_reason(&e)))?;
            let status = res.status().as_u16();
            if !(200..300).contains(&status) {
                return Ok((status, String::new()));
            }
            if res.content_length().is_some_and(|l| l > MAX_BODY as u64) {
                return Err(FetchError::TooLarge);
            }
            let mut body = Vec::new();
            while let Some(chunk) = res.chunk().await.map_err(|e| FetchError::Unreachable(reqwest_reason(&e)))? {
                body.extend_from_slice(&chunk);
                if body.len() > MAX_BODY {
                    return Err(FetchError::TooLarge);
                }
            }
            Ok((status, String::from_utf8_lossy(&body).into_owned()))
        };
        tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), fut).await.unwrap_or(Err(FetchError::Timeout))
    }
}

fn reqwest_reason(e: &reqwest::Error) -> String {
    if e.is_connect() {
        let s = format!("{e:?}");
        if s.contains("Connection refused") || s.contains("ConnectionRefused") {
            return "ECONNREFUSED".into();
        }
    }
    dvhub_core::outbound::error_text(e)
}

#[derive(Clone, Debug, PartialEq)]
struct St {
    soc_pct: Option<f64>,
    soc_at: Option<f64>,
    plugged: Option<bool>,
    plugged_at: Option<f64>,
    error: Option<String>,
    warning: Option<String>,
    last_attempt_at: Option<f64>,
    last_ok_at: Option<f64>,
    running: bool,
    soc_unknown_since: Option<f64>,
    plug_unknown_since: Option<f64>,
}

fn blank() -> St {
    St {
        soc_pct: None,
        soc_at: None,
        plugged: None,
        plugged_at: None,
        error: None,
        warning: None,
        last_attempt_at: None,
        last_ok_at: None,
        running: false,
        soc_unknown_since: None,
        plug_unknown_since: None,
    }
}

struct Settings {
    configured: bool,
    url: String,
    token: String,
    soc_path: Option<String>,
    plugged_path: Option<String>,
    time_path: Option<String>,
    soc_entity: Option<String>,
    plugged_entity: Option<String>,
    interval_ms: f64,
    timeout_ms: f64,
    max_age_ms: f64,
}

impl Settings {
    fn sig(&self) -> Value {
        json!([self.url, self.token, self.soc_path, self.plugged_path, self.time_path, self.soc_entity, self.plugged_entity])
    }
}

fn settings(cfg: &Value, kind: &str) -> Settings {
    let o = cfg.get("optimizer");
    let raw = |k: &str| o.and_then(|o| o.get(k));
    let s = |k: &str| {
        let v = raw(k);
        if dvhub_config::js::truthy(v) { to_js_string(v) } else { String::new() }
    };
    let max_h = to_number(raw("evMqttMaxAgeH"));
    let max_age_ms = if max_h > 0.0 { max_h } else { 24.0 } * 3_600_000.0;
    let or = |x: f64, d: f64| if x.is_nan() || x == 0.0 { d } else { x };
    if kind == "http" {
        let url = trim(&s("evHttpUrl")).to_string();
        return Settings {
            configured: !url.is_empty(),
            url,
            token: s("evHttpToken"),
            soc_path: Some(s("evHttpSocPath")),
            plugged_path: Some(s("evHttpPluggedPath")),
            time_path: Some(s("evHttpTimePath")),
            soc_entity: None,
            plugged_entity: None,
            interval_ms: or(to_number(raw("evHttpIntervalSec")), DEFAULT_INTERVAL_SEC).max(15.0) * 1000.0,
            timeout_ms: or(to_number(raw("evHttpTimeoutMs")), DEFAULT_TIMEOUT_MS).clamp(500.0, 30_000.0),
            max_age_ms,
        };
    }
    let url = trim(&s("evHaUrl")).trim_end_matches('/').to_string();
    let soc_entity = trim(&s("evHaSocEntity")).to_string();
    Settings {
        configured: !url.is_empty() && !soc_entity.is_empty(),
        url,
        token: s("evHaToken"),
        soc_path: None,
        plugged_path: None,
        time_path: None,
        soc_entity: Some(soc_entity),
        plugged_entity: Some(trim(&s("evHaPluggedEntity")).to_string()),
        interval_ms: or(to_number(raw("evHaIntervalSec")), DEFAULT_INTERVAL_SEC).max(15.0) * 1000.0,
        timeout_ms: DEFAULT_TIMEOUT_MS,
        max_age_ms,
    }
}

/// Fehler einer Abfrage: Text und „Gegenstelle hat geantwortet“ (Node `e.answered`).
struct PullErr {
    msg: String,
    answered: bool,
}

impl PullErr {
    fn new(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), answered: false }
    }
}

fn is_entity(e: &str) -> bool {
    let Some((a, b)) = e.split_once('.') else { return false };
    !a.is_empty()
        && a.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        && !b.is_empty()
        && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

type Log = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Node `createVehiclePull(ctx, deps)`.
pub struct VehiclePull {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    fetch: Arc<dyn PullFetch>,
    now: Arc<dyn Fn() -> f64 + Send + Sync>,
    log: Log,
    st: Mutex<[(St, Option<Value>); 2]>,
}

fn idx(kind: &str) -> usize {
    usize::from(kind != "http")
}

impl VehiclePull {
    pub fn new(
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        fetch: Arc<dyn PullFetch>,
        now: Arc<dyn Fn() -> f64 + Send + Sync>,
        log: Log,
    ) -> Self {
        Self { cfg, fetch, now, log, st: Mutex::new([(blank(), None), (blank(), None)]) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, [(St, Option<Value>); 2]> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn get_json(&self, url: &str, token: &str, timeout_ms: f64) -> Result<Value, PullErr> {
        if !is_allowed_vehicle_url(url) {
            return Err(PullErr::new("Adresse nicht erlaubt (http nur im eigenen Netz, sonst https; keine Zugangsdaten in der URL)"));
        }
        let tms = timeout_ms as u64;
        let token = (!token.is_empty()).then_some(token);
        let (status, text) = match self.fetch.get(url, token, tms).await {
            Ok(r) => r,
            Err(FetchError::Timeout) => return Err(PullErr::new(format!("Zeitüberschreitung nach {tms} ms"))),
            Err(FetchError::Unreachable(c)) => return Err(PullErr::new(format!("nicht erreichbar: {c}"))),
            Err(FetchError::TooLarge) => return Err(PullErr::new("Antwort zu groß (über 256 KB)")),
        };
        if (300..400).contains(&status) {
            return Err(PullErr::new(format!("Weiterleitung (HTTP {status}) wird nicht verfolgt")));
        }
        if !(200..300).contains(&status) {
            return Err(PullErr {
                msg: format!("HTTP {status}"),
                answered: (400..500).contains(&status) && ![408, 425, 429].contains(&status),
            });
        }
        let mut v: Value = serde_json::from_str(&text).map_err(|_| PullErr::new("Antwort ist kein JSON"))?;
        dvhub_config::js::normalize_numbers(&mut v);
        Ok(v)
    }

    fn unknown_soc(&self, out: &mut St) {
        let now = (self.now)();
        let since = *out.soc_unknown_since.get_or_insert(now);
        if now - since >= UNKNOWN_GRACE_MS {
            out.soc_pct = None;
            out.soc_at = None;
        }
    }

    fn unknown_plug(&self, out: &mut St) {
        let now = (self.now)();
        let since = *out.plug_unknown_since.get_or_insert(now);
        if now - since >= UNKNOWN_GRACE_MS {
            out.plugged = None;
            out.plugged_at = None;
        }
    }

    async fn refresh_http(&self, s: &Settings, out: &mut St) -> Result<(), PullErr> {
        let doc = self.get_json(&s.url, &s.token, s.timeout_ms).await?;
        let at = (self.now)();
        let soc_path = s.soc_path.clone().unwrap_or_default();
        let (found, value) = read_json_path(&doc, &soc_path);
        if !found {
            out.soc_pct = None;
            out.soc_at = None;
            out.error = Some(format!("Pfad „{soc_path}“ nicht in der Antwort gefunden"));
        } else if let Some(pct) = strict_soc(&value) {
            let mut soc_at = at;
            out.warning = None;
            let tp = s.time_path.clone().unwrap_or_default();
            if !tp.is_empty() {
                let (f, tv) = read_json_path(&doc, &tp);
                match f.then(|| parse_time(&tv)).flatten() {
                    None => out.warning = Some(format!("Zeit-Pfad „{tp}“ nicht lesbar — Abrufzeit verwendet")),
                    Some(ms) => soc_at = ms,
                }
            }
            out.soc_pct = Some(pct);
            out.soc_at = Some(soc_at);
            out.error = None;
            out.last_ok_at = Some(at);
            out.soc_unknown_since = None;
        } else {
            out.soc_pct = None;
            out.soc_at = None;
            let shown = if soc_path.is_empty() { "(ganze Antwort)".to_string() } else { soc_path.clone() };
            out.error = Some(format!("Wert unter „{shown}“ ist kein Ladestand 0–100 %"));
        }
        let pp = s.plugged_path.clone().unwrap_or_default();
        if pp.is_empty() {
            out.plugged = None;
            out.plugged_at = None;
        } else {
            let (f, pv) = read_json_path(&doc, &pp);
            let plugged = if f { parse_plugged(&pv) } else { None };
            out.plugged = plugged;
            out.plugged_at = plugged.map(|_| at);
            out.plug_unknown_since = None;
            if plugged.is_none() && out.error.is_none() {
                out.warning = Some(format!("Pfad „{pp}“ (angesteckt) nicht lesbar"));
            }
        }
        Ok(())
    }

    async fn ha_entity(&self, s: &Settings, entity: &str) -> Result<(Value, f64), PullErr> {
        if !is_entity(entity) {
            return Err(PullErr { msg: format!("Entität „{entity}“ ungültig (Form: sensor.name)"), answered: true });
        }
        let doc = self.get_json(&format!("{}/api/states/{entity}", s.url), &s.token, s.timeout_ms).await?;
        let state = doc.get("state").cloned().unwrap_or(Value::Null);
        if state.is_null() || state == json!("unavailable") || state == json!("unknown") {
            let shown = if state.is_null() { "leer".to_string() } else { to_js_string(Some(&state)) };
            return Err(PullErr { msg: format!("Entität „{entity}“ ist „{shown}“"), answered: true });
        }
        let at = doc
            .get("last_reported")
            .and_then(parse_time)
            .or_else(|| doc.get("last_updated").and_then(parse_time))
            .unwrap_or_else(|| (self.now)());
        Ok((state, at))
    }

    async fn refresh_ha(&self, s: &Settings, out: &mut St) {
        let soc_entity = s.soc_entity.clone().unwrap_or_default();
        match self.ha_entity(s, &soc_entity).await {
            Ok((state, at)) => match strict_soc(&state) {
                None => {
                    out.soc_pct = None;
                    out.soc_at = None;
                    out.error = Some(format!("Entität „{soc_entity}“ meldet „{}“ — kein Ladestand 0–100 %", to_js_string(Some(&state))));
                }
                Some(pct) => {
                    out.soc_pct = Some(pct);
                    out.soc_at = Some(at);
                    out.error = None;
                    out.last_ok_at = Some((self.now)());
                    out.soc_unknown_since = None;
                }
            },
            Err(e) => {
                out.error = Some(e.msg);
                if e.answered {
                    self.unknown_soc(out);
                }
            }
        }
        let pe = s.plugged_entity.clone().unwrap_or_default();
        if pe.is_empty() {
            out.plugged = None;
            out.plugged_at = None;
        } else {
            match self.ha_entity(s, &pe).await {
                Ok((state, at)) => {
                    let plugged = parse_plugged(&state);
                    out.plugged = plugged;
                    out.plugged_at = plugged.map(|_| at);
                    out.plug_unknown_since = None;
                }
                Err(e) => {
                    out.warning = Some(e.msg);
                    if e.answered {
                        self.unknown_plug(out);
                    }
                }
            }
        }
    }

    /// Node `refresh(kind)`: eine Quelle jetzt abfragen; Fehler landen im Zustand.
    pub async fn refresh(&self, kind: &str) {
        if !VEHICLE_PULL_KINDS.contains(&kind) {
            return;
        }
        let s = settings(&(self.cfg)(), kind);
        let i = idx(kind);
        let sig = s.sig();
        let mut out = {
            let mut g = self.lock();
            if !s.configured {
                g[i] = (blank(), None);
                return;
            }
            if g[i].1.as_ref() != Some(&sig) {
                g[i] = (blank(), Some(sig.clone()));
            }
            if g[i].0.running {
                return;
            }
            g[i].0.running = true;
            g[i].0.last_attempt_at = Some((self.now)());
            g[i].0.warning = None;
            g[i].0.clone()
        };
        if kind == "http" {
            if let Err(e) = self.refresh_http(&s, &mut out).await {
                out.error = Some(e.msg);
                if e.answered {
                    self.unknown_soc(&mut out);
                    self.unknown_plug(&mut out);
                }
            }
        } else {
            self.refresh_ha(&s, &mut out).await;
        }
        out.running = false;
        let err = out.error.clone();
        {
            let mut g = self.lock();
            if g[i].1.as_ref() == Some(&sig) {
                g[i].0 = out;
            }
        }
        if let Some(e) = err {
            (self.log)("vehicle_pull_error", json!({"kind": kind, "error": e}));
        }
    }

    /// Node `getState(kind)`.
    pub fn state(&self, kind: &str) -> Value {
        let s = settings(&(self.cfg)(), kind);
        let cur = {
            let g = self.lock();
            let e = &g[idx(kind)];
            if e.1.as_ref() == Some(&s.sig()) { e.0.clone() } else { blank() }
        };
        let t = (self.now)();
        let soc_stale = cur.soc_at.is_some_and(|a| t - a > s.max_age_ms);
        let plug_stale = cur.plugged_at.is_some_and(|a| t - a > s.max_age_ms);
        let o = |x: Option<f64>| x.map_or(Value::Null, num);
        json!({
            "configured": s.configured,
            "socPct": if s.configured && !soc_stale { o(cur.soc_pct) } else { Value::Null },
            "socAt": o(cur.soc_at),
            "socStale": soc_stale,
            "plugged": if s.configured && !plug_stale { json!(cur.plugged) } else { Value::Null },
            "pluggedAt": o(cur.plugged_at),
            "error": cur.error,
            "warning": cur.warning,
            "lastAttemptAt": o(cur.last_attempt_at),
            "lastOkAt": o(cur.last_ok_at),
        })
    }

    /// Node `tick()`: fällige Quellen abfragen (neue Einstellung sofort). Gibt die zu fragenden Arten zurück, die
    /// der Aufrufer nebenläufig startet (Node ruft `refresh` ohne `await`).
    pub fn due(&self) -> Vec<&'static str> {
        let cfg = (self.cfg)();
        let mut out = Vec::new();
        for kind in VEHICLE_PULL_KINDS {
            let s = settings(&cfg, kind);
            let mut g = self.lock();
            let e = &mut g[idx(kind)];
            if !s.configured {
                if e.0.last_attempt_at.is_some() {
                    e.0 = blank();
                }
                continue;
            }
            let last = e.0.last_attempt_at;
            if last.is_none() || e.1.as_ref() != Some(&s.sig()) || last.is_some_and(|l| (self.now)() - l >= s.interval_ms) {
                out.push(kind);
            }
        }
        out
    }

    /// Node `tick()` mit Warten auf die gestarteten Abfragen (für Takt und Tests).
    pub async fn tick(&self) {
        for kind in self.due() {
            self.refresh(kind).await;
        }
    }
}
