//! Ausgehende HTTP-Abrufe als austauschbarer Baustein (Node: `fetchImpl`/`outboundFetch`) – eine Quelle für `dvhub-prices`
//! und `dvhub-forecast` (vorher je eine Kopie in `fetch.rs` beider Crates).
//!
//! Die Node-Dienste bekommen ihr `fetch` per Abhängigkeit; die Tests hängen dort nachgebaute Antworten ein. Rust
//! macht es genauso: [`Fetch`] ist ein Trait, im Betrieb [`OutboundFetch`] über `ctx.http.internet` (Namensprüfung
//! beim Verbinden, je Abruf genau eine Antwort – `dvhub_core::outbound`), in Tests [`ScriptedFetch`] mit aufgezeichneten
//! Antworten (HTTP-Nachweis „H“, BAUPLAN §3.2).
//!
//! Umleitungen wie Node: Wo Node das eingebaute `fetch` nimmt (folgt bis zu 20 Umleitungen), setzt der Aufrufer
//! [`Request::follow`]; [`follow_redirects`] (in den Crates als `Redirecting` verpackt) folgt dann nach den Regeln von `fetch` (undici), jeder Schritt wieder über die
//! Namensprüfung. Wo Node `outboundFetch` (node:http, folgt nie) oder `redirect: 'manual'` nimmt, bleibt es bei einer
//! Antwort.

use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Eine Anfrage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub url: String,
    /// Kopfzeilen in Node-Schreibweise (Groß-/Kleinschreibung wie im Node-Code, Vergleich ohne).
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub timeout: Duration,
    /// Umleitungen folgen wie Node-`fetch` (`redirect: 'follow'`); sonst wie `outboundFetch`/`redirect: 'manual'`.
    pub follow: bool,
}

impl Request {
    pub fn get(url: impl Into<String>, timeout_ms: u64) -> Self {
        Self {
            method: "GET".into(),
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_millis(timeout_ms),
            follow: false,
        }
    }
    pub fn post(url: impl Into<String>, body: impl Into<String>, timeout_ms: u64) -> Self {
        Self {
            method: "POST".into(),
            url: url.into(),
            headers: Vec::new(),
            body: Some(body.into()),
            timeout: Duration::from_millis(timeout_ms),
            follow: false,
        }
    }
    /// Umleitungen folgen (Node: eingebautes `fetch` ohne `redirect: 'manual'`).
    pub fn follow(mut self) -> Self {
        self.follow = true;
        self
    }
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.to_string(), v.into()));
        self
    }
    /// Kopfzeile (ohne Rücksicht auf Groß-/Kleinschreibung).
    pub fn header_value(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }
}

/// Eine Antwort (Körper ganz gelesen).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self { status, headers: Vec::new(), body: body.into() }
    }
    pub fn json(status: u16, v: &serde_json::Value) -> Self {
        Self::new(status, v.to_string()).with_header("content-type", "application/json")
    }
    pub fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
    /// `res.ok`.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    /// `await res.text()`.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    /// Alle Werte einer Kopfzeile (z. B. mehrere `set-cookie`).
    pub fn header_all(&self, k: &str) -> Vec<&str> {
        self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).collect()
    }
}

/// Netzfehler vor einer Antwort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// Zeitlimit (Node `TimeoutError`/`AbortError`).
    Timeout,
    /// Sonstiger Netzfehler (Node `error.cause.code`, z. B. `ECONNREFUSED`, oder der Name).
    Network(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("TimeoutError"),
            Self::Network(c) => f.write_str(c),
        }
    }
}

/// Wer HTTP spricht.
#[async_trait]
pub trait Fetch: Send + Sync {
    async fn fetch(&self, req: Request) -> Result<Response, FetchError>;
}

/// `err.message` eines fehlgeschlagenen Node-`fetch` (undici): Zeitlimit oder „fetch failed“.
pub fn node_fetch_message(e: &FetchError) -> String {
    match e {
        FetchError::Timeout => "The operation was aborted due to timeout".into(),
        FetchError::Network(_) => "fetch failed".into(),
    }
}

/// Höchstgröße eines Antwortkörpers, den die Preis-Module annehmen (größer = abgeschnitten gelesen und verworfen).
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Node-Fehlercode (`error.code` bzw. `error.cause.code`) aus der Fehlerkette: Namensauflösung wie `getaddrinfo`
/// (`ENOTFOUND`, `EAI_AGAIN`), Socket-Fehler nach `io::ErrorKind`. `None` = nichts Erkennbares.
pub fn node_error_code(e: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        let text = err.to_string();
        if text.contains("Temporary failure in name resolution") {
            return Some("EAI_AGAIN");
        }
        if text.contains("failed to lookup address") || text.contains("Name or service not known") || text.contains("nodename nor servname")
        {
            return Some("ENOTFOUND");
        }
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind as K;
            let code = match io.kind() {
                K::ConnectionRefused => "ECONNREFUSED",
                K::ConnectionReset => "ECONNRESET",
                K::ConnectionAborted => "ECONNABORTED",
                K::TimedOut => "ETIMEDOUT",
                K::HostUnreachable => "EHOSTUNREACH",
                K::NetworkUnreachable => "ENETUNREACH",
                K::AddrNotAvailable => "EADDRNOTAVAIL",
                K::PermissionDenied => "EPERM",
                _ => "",
            };
            if !code.is_empty() {
                return Some(code);
            }
        }
        cur = err.source();
    }
    None
}

/// Betrieb: über `crate::OutboundHttp::internet` (Namensprüfung, keine Umleitungen, keine Box-Adressen).
pub struct OutboundFetch {
    http: crate::OutboundHttp,
    /// Heimnetz statt Internet (EOS-Probe auf `127.0.0.1`/Heimnetz-Adresse).
    lan: bool,
}

impl OutboundFetch {
    pub fn new(http: crate::OutboundHttp) -> Self {
        Self { http, lan: false }
    }
    /// Wie [`Self::new`], aber ohne Adressfilter: nur für die vom Betreiber eingetragene EOS-Adresse.
    pub fn new_lan(http: crate::OutboundHttp) -> Self {
        Self { http, lan: true }
    }
}

#[async_trait]
impl Fetch for OutboundFetch {
    async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|_| FetchError::Network("bad_method".into()))?;
        let mut b = if self.lan { self.http.lan(method, &req.url) } else { self.http.internet(method, &req.url) }
            .map_err(|e| FetchError::Network(e.to_string()))?;
        for (k, v) in &req.headers {
            b = b.header(k.as_str(), v.as_str());
        }
        if let Some(body) = req.body {
            b = b.body(body);
        }
        let res = b.timeout(req.timeout).send().await.map_err(|e| {
            if e.is_timeout() {
                FetchError::Timeout
            } else {
                FetchError::Network(node_error_code(&e).unwrap_or(if e.is_connect() { "ECONNREFUSED" } else { "TypeError" }).into())
            }
        })?;
        let status = res.status().as_u16();
        let headers: Vec<(String, String)> =
            res.headers().iter().filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_string(), s.to_string()))).collect();
        let mut body = Vec::new();
        let mut res = res;
        loop {
            match res.chunk().await {
                Ok(Some(c)) => {
                    if body.len() + c.len() > MAX_BODY_BYTES {
                        // Zu groß: wie ein leerer/kaputter Körper behandeln (die Aufrufer prüfen die Größe selbst).
                        body.clear();
                        body.extend_from_slice(b"\0too_large");
                        break;
                    }
                    body.extend_from_slice(&c);
                }
                Ok(None) => break,
                Err(e) => return Err(if e.is_timeout() { FetchError::Timeout } else { FetchError::Network("TypeError".into()) }),
            }
        }
        Ok(Response { status, headers, body })
    }
}

/// Höchstzahl Umleitungen (`fetch`: „redirect count exceeded“ ab der 21.).
pub const MAX_REDIRECTS: usize = 20;

fn origin(u: &reqwest::Url) -> (String, Option<String>, Option<u16>) {
    (u.scheme().to_string(), u.host_str().map(str::to_string), u.port_or_known_default())
}

/// Folgt Umleitungen für Anfragen mit [`Request::follow`] nach den Regeln von `fetch` (undici, Node 22):
/// 301/302/303/307/308 mit `Location`; 303 (außer GET/HEAD) und 301/302 bei POST werden zu GET ohne Körper; beim
/// Wechsel des Ursprungs fallen `Authorization`, `Cookie`, `Proxy-Authorization` und die Köpfe aus `strip_extra`
/// (kleingeschrieben) weg; nur http/https; die Frist gilt für die ganze Kette.
///
/// `strip_extra`: Prognose-Abrufe geben `&["x-authorization"]` an (abweichend von undici, das
/// VRM-Token reist sonst mit), Preis-Abrufe `&[]` – bewusst unterschiedlich, kein Versehen.
pub async fn follow_redirects<T: Fetch + ?Sized>(inner: &T, req: Request, strip_extra: &[&str]) -> Result<Response, FetchError> {
    if !req.follow {
        return inner.fetch(req).await;
    }
    let started = std::time::Instant::now();
    let total = req.timeout;
    let mut cur = Request { follow: false, ..req };
    for hop in 0..=MAX_REDIRECTS {
        let left = total.checked_sub(started.elapsed()).filter(|d| !d.is_zero()).ok_or(FetchError::Timeout)?;
        cur.timeout = left;
        let res = inner.fetch(cur.clone()).await?;
        let location = res.header_all("location").first().map(|s| s.to_string());
        let (true, Some(loc)) = (matches!(res.status, 301 | 302 | 303 | 307 | 308), location) else { return Ok(res) };
        if hop == MAX_REDIRECTS {
            return Err(FetchError::Network("redirect count exceeded".into()));
        }
        let from = reqwest::Url::parse(&cur.url).map_err(|_| FetchError::Network("invalid_url".into()))?;
        let to = from.join(&loc).map_err(|_| FetchError::Network("invalid_url".into()))?;
        if to.scheme() != "http" && to.scheme() != "https" {
            return Err(FetchError::Network("URL scheme must be a HTTP(S) scheme".into()));
        }
        let to_get =
            (res.status == 303 && cur.method != "GET" && cur.method != "HEAD") || (matches!(res.status, 301 | 302) && cur.method == "POST");
        if to_get {
            cur.method = "GET".into();
            cur.body = None;
            cur.headers.retain(|(k, _)| {
                !["content-type", "content-length", "content-encoding", "content-language", "content-location"]
                    .iter()
                    .any(|h| k.eq_ignore_ascii_case(h))
            });
        }
        if origin(&from) != origin(&to) {
            cur.headers.retain(|(k, _)| {
                !["authorization", "cookie", "proxy-authorization"].iter().chain(strip_extra).any(|h| k.eq_ignore_ascii_case(h))
            });
        }
        cur.url = to.to_string();
    }
    Err(FetchError::Network("redirect count exceeded".into()))
}

/// Eine aufgezeichnete Anfrage.
pub type Recorded = Arc<Mutex<Vec<Request>>>;

type Handler = dyn Fn(&Request, usize) -> Result<Response, FetchError> + Send + Sync;

/// Tests: Antworten aus einer Funktion (wie Node `recordingFetch(handler)`), alle Anfragen werden mitgeschrieben.
pub struct ScriptedFetch {
    handler: Box<Handler>,
    pub calls: Recorded,
}

impl ScriptedFetch {
    pub fn new(f: impl Fn(&Request, usize) -> Result<Response, FetchError> + Send + Sync + 'static) -> Self {
        Self { handler: Box::new(f), calls: Arc::new(Mutex::new(Vec::new())) }
    }
    /// Immer dieselbe Antwort.
    pub fn always(r: Response) -> Self {
        Self::new(move |_, _| Ok(r.clone()))
    }
    pub fn calls(&self) -> Vec<Request> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl Fetch for ScriptedFetch {
    async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
        let n = {
            let mut c = self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            c.push(req.clone());
            c.len()
        };
        (self.handler)(&req, n)
    }
}

#[async_trait]
impl<T: Fetch + ?Sized> Fetch for Arc<T> {
    async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
        (**self).fetch(req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Wrap(String, Option<std::io::Error>);
    impl std::fmt::Display for Wrap {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for Wrap {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_ref().map(|e| e as _)
        }
    }

    #[test]
    fn node_fehlercodes_aus_der_kette() {
        let io = |k| Wrap("client error (Connect)".into(), Some(std::io::Error::from(k)));
        assert_eq!(node_error_code(&io(std::io::ErrorKind::ConnectionRefused)), Some("ECONNREFUSED"));
        assert_eq!(node_error_code(&io(std::io::ErrorKind::ConnectionReset)), Some("ECONNRESET"));
        assert_eq!(node_error_code(&io(std::io::ErrorKind::TimedOut)), Some("ETIMEDOUT"));
        let dns = Wrap(
            "dns error".into(),
            Some(std::io::Error::other("failed to lookup address information: Temporary failure in name resolution")),
        );
        assert_eq!(node_error_code(&dns), Some("EAI_AGAIN"));
        let dns = Wrap("dns error".into(), Some(std::io::Error::other("failed to lookup address information: Name or service not known")));
        assert_eq!(node_error_code(&dns), Some("ENOTFOUND"));
        assert_eq!(node_error_code(&Wrap("x".into(), None)), None);
    }

    /// `strip_extra` entscheidet, ob `X-Authorization` beim Ursprungswechsel mitreist (Preise ja, Prognose nein).
    #[tokio::test]
    async fn umleitung_kopfzeilen_je_aufrufer() {
        for (extra, bleibt) in [(&[][..], true), (&["x-authorization"][..], false)] {
            let f = ScriptedFetch::new(|r, n| {
                if n == 1 {
                    Ok(Response::new(302, "").with_header("location", "https://b.example/x"))
                } else {
                    assert_eq!(r.url, "https://b.example/x");
                    Ok(Response::new(200, "ok"))
                }
            });
            let req = Request::get("https://a.example/", 1000)
                .follow()
                .header("Authorization", "a")
                .header("Cookie", "c")
                .header("X-Authorization", "t")
                .header("Accept", "x");
            let res = follow_redirects(&f, req, extra).await.expect("Antwort");
            assert_eq!(res.status, 200);
            let calls = f.calls();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[1].header_value("authorization"), None);
            assert_eq!(calls[1].header_value("cookie"), None);
            assert_eq!(calls[1].header_value("x-authorization").is_some(), bleibt);
            assert_eq!(calls[1].header_value("accept"), Some("x"));
        }
    }

    #[tokio::test]
    async fn ohne_folgen_eine_antwort() {
        let f = ScriptedFetch::always(Response::new(302, "").with_header("location", "https://b.example/"));
        let res = follow_redirects(&f, Request::get("https://a.example/", 1000), &[]).await.expect("Antwort");
        assert_eq!(res.status, 302);
        assert_eq!(f.calls().len(), 1);
    }
}
