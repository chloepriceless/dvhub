//! HTTP-Rahmen aus `server.js` @84694cce: Hülle um den Router (CORS-Vorabanfrage, `Access-Control-Allow-Origin`,
//! Build-Kennung an JSON-Antworten, Fehler 500 statt Abbruch), die Listener (HTTP, HTTPS, Support-Listener
//! 127.0.0.1:47822) und die Frist für Clients, die nicht lesen (`staticIdleTimeoutMs`, 30 s).
//!
//! * **Hülle** [`wrap`]: läuft vor dem Router (Node `http.createServer`-Rumpf vor `routes.handleRequest`).
//! * **Listener** [`DvListener`]: liefert je Verbindung [`PeerInfo`] (Adresse, Support-Tunnel, TLS). Der Support-
//!   Listener markiert jede Anfrage mit [`crate::auth::SupportTunnel`] und entfernt Weiterleitungs-Kopfzeilen
//!   (`support-web-listener.js`). HTTPS mit rustls: TLS ≥ 1.2, nur AEAD-Suiten (Node `TLS_ALLOWED_CIPHERS`).
//! * **Langsame Leser** [`SlowReaderGuard`]: Node trennt bei statischen Dateien, wenn 30 s lang kein Block abfließt.
//!   Hier gilt das für jede Verbindung, aber nur, solange ein Schreiben hängt (der Client liest nicht) – ruhende
//!   Keep-Alive- oder WebSocket-Verbindungen sind nicht betroffen.

use crate::auth::{self, SupportTunnel};
use axum::extract::ConnectInfo;
use axum::serve::{IncomingStream, Listener};
use dvhub_core::Ctx;
use dvhub_core::http::{Request, Response, SECURITY_HEADERS};
use http::{HeaderValue, Method, StatusCode, header};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// Node `staticIdleTimeoutMs` (Vorgabe 30 s).
pub const SLOW_READER_TIMEOUT: Duration = Duration::from_secs(30);
/// `SUPPORT_WEB_PORT_DEFAULT` (`services/support-tunnel.js`).
pub const SUPPORT_WEB_PORT_DEFAULT: u16 = 47822;
/// `SUPPORT_WEB_HOST`.
pub const SUPPORT_WEB_HOST: [u8; 4] = [127, 0, 0, 1];

/// `supportWebPort(env)`: `DVHUB_SUPPORT_WEB_PORT` (1–65535) oder 47822.
pub fn support_web_port() -> u16 {
    std::env::var("DVHUB_SUPPORT_WEB_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or(SUPPORT_WEB_PORT_DEFAULT)
}

/// Was eine Verbindung über ihren Gegenüber weiß.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerInfo {
    pub addr: SocketAddr,
    /// Über den Support-Listener gekommen.
    pub support: bool,
    pub tls: bool,
}

/// Schreib-Frist: hängt ein Schreiben länger als `limit`, endet die Verbindung mit `TimedOut`.
pub struct SlowReaderGuard<T> {
    inner: T,
    limit: Duration,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<T> SlowReaderGuard<T> {
    pub fn new(inner: T, limit: Duration) -> Self {
        Self { inner, limit, deadline: None }
    }

    fn pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let limit = self.limit;
        let d = self.deadline.get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match d.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "client liest nicht (30 s)"))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for SlowReaderGuard<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for SlowReaderGuard<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(r) => {
                self.deadline = None;
                Poll::Ready(r)
            }
            Poll::Pending => match self.pending(cx) {
                Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
                _ => Poll::Pending,
            },
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(r) => {
                self.deadline = None;
                Poll::Ready(r)
            }
            Poll::Pending => match self.pending(cx) {
                Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
                _ => Poll::Pending,
            },
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Verbindung eines [`DvListener`]: TCP oder TLS über TCP.
pub enum DvIo {
    Plain(SlowReaderGuard<TcpStream>),
    Tls(Box<SlowReaderGuard<tokio_rustls::server::TlsStream<TcpStream>>>),
}

impl AsyncRead for DvIo {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            DvIo::Plain(s) => Pin::new(s).poll_read(cx, buf),
            DvIo::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for DvIo {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            DvIo::Plain(s) => Pin::new(s).poll_write(cx, buf),
            DvIo::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            DvIo::Plain(s) => Pin::new(s).poll_flush(cx),
            DvIo::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            DvIo::Plain(s) => Pin::new(s).poll_shutdown(cx),
            DvIo::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Listener für `axum::serve` mit [`PeerInfo`] je Verbindung.
pub struct DvListener {
    kind: Kind,
    local: SocketAddr,
    support: bool,
}

enum Kind {
    Plain(TcpListener),
    /// TLS: ein Hintergrund-Task nimmt an und macht den Handschlag je Verbindung nebenläufig (ein langsamer
    /// Handschlag hält keine anderen Verbindungen auf).
    Tls(tokio::sync::mpsc::Receiver<(DvIo, SocketAddr)>),
}

impl DvListener {
    /// Klartext-HTTP (Haupt-Listener).
    pub fn plain(l: TcpListener) -> io::Result<Self> {
        let local = l.local_addr()?;
        Ok(Self { kind: Kind::Plain(l), local, support: false })
    }

    /// Support-Listener (nur 127.0.0.1): jede Anfrage gilt als „über den Support-Tunnel“.
    pub fn support(l: TcpListener) -> io::Result<Self> {
        let local = l.local_addr()?;
        Ok(Self { kind: Kind::Plain(l), local, support: true })
    }

    /// HTTPS.
    pub fn tls(l: TcpListener, config: Arc<rustls::ServerConfig>) -> io::Result<Self> {
        let local = l.local_addr()?;
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        tokio::spawn(async move {
            loop {
                let (s, addr) = match l.accept().await {
                    Ok(x) => x,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                if tx.is_closed() {
                    break;
                }
                let acc = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(t)) = tokio::time::timeout(Duration::from_secs(10), acc.accept(s)).await {
                        let _ = tx.send((DvIo::Tls(Box::new(SlowReaderGuard::new(t, SLOW_READER_TIMEOUT))), addr)).await;
                    }
                });
            }
        });
        Ok(Self { kind: Kind::Tls(rx), local, support: false })
    }
}

impl Listener for DvListener {
    type Io = DvIo;
    type Addr = PeerInfo;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let support = self.support;
        match &mut self.kind {
            Kind::Plain(l) => loop {
                match TcpListener::accept(&*l).await {
                    Ok((s, addr)) => {
                        let _ = s.set_nodelay(true);
                        return (DvIo::Plain(SlowReaderGuard::new(s, SLOW_READER_TIMEOUT)), PeerInfo { addr, support, tls: false });
                    }
                    // Wie axum: kurz warten (z. B. EMFILE) und weiter.
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            },
            Kind::Tls(rx) => match rx.recv().await {
                Some((io, addr)) => (io, PeerInfo { addr, support, tls: true }),
                // Annahme-Task beendet: nie wieder eine Verbindung.
                None => std::future::pending().await,
            },
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(PeerInfo { addr: self.local, support: self.support, tls: matches!(self.kind, Kind::Tls(_)) })
    }
}

impl axum::extract::connect_info::Connected<IncomingStream<'_, DvListener>> for PeerInfo {
    fn connect_info(stream: IncomingStream<'_, DvListener>) -> Self {
        *stream.remote_addr()
    }
}

/// rustls-Server-Konfiguration aus PEM-Dateien (`tlsCertPath`/`tlsKeyPath`, Vorgabe `<config-dir>/tls/{cert,key}.pem`).
/// rustls kennt nur TLS 1.2/1.3 mit AEAD-Suiten – das deckt Node `TLS_MIN_VERSION`/`TLS_ALLOWED_CIPHERS` ab.
pub fn tls_config(cert: &std::path::Path, key: &std::path::Path) -> Result<Arc<rustls::ServerConfig>, String> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("{}: {e}", cert.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if certs.is_empty() {
        return Err(format!("{}: kein Zertifikat", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    // ring ohne Post-Quanten-Schlüsseltausch (aws-lc nicht im Baum, Cross-Build); deshalb die veraltete Funktion.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(cfg))
}

/// Pfade für HTTPS laut Konfig (`httpsPort`, `tlsCertPath`, `tlsKeyPath`); `None` = kein HTTPS.
pub fn https_settings(ctx: &Ctx) -> Option<(u16, std::path::PathBuf, std::path::PathBuf)> {
    let cfg = ctx.config.effective();
    let port = cfg.get("httpsPort").and_then(serde_json::Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0)?;
    let dir = ctx.config.current().path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let pick = |k: &str, d: &str| match cfg.get(k) {
        Some(serde_json::Value::String(s)) if !s.is_empty() => std::path::PathBuf::from(s),
        _ => dir.join("tls").join(d),
    };
    Some((port, pick("tlsCertPath", "cert.pem"), pick("tlsKeyPath", "key.pem")))
}

/// Hülle um den Router (Node `http.createServer`-Rumpf vor `routes.handleRequest`).
pub fn wrap(router: axum::Router, ctx: Ctx, build_id: Option<String>) -> axum::Router {
    let build = build_id.and_then(|b| HeaderValue::from_str(&b).ok());
    let embed = std::env::var("DVHUB_EMBED_SAME_HOST").is_ok_and(|v| v == "1");
    axum::Router::new().fallback(move |req: Request| {
        let router = router.clone();
        let ctx = ctx.clone();
        let build = build.clone();
        let host = embed.then(|| embed_host(req.headers())).flatten();
        async move {
            let mut res = handle(router, ctx, build, req).await;
            if let Some(h) = host {
                allow_embedding(&h, res.headers_mut());
            }
            res
        }
    })
}

/// Rechnername der Anfrage ohne Port, nur Name oder IPv4 (geht wörtlich in die CSP).
fn embed_host(h: &http::HeaderMap) -> Option<String> {
    let host = h.get(header::HOST)?.to_str().ok()?.split(':').next()?;
    (!host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')).then(|| host.to_string())
}

/// `DVHUB_EMBED_SAME_HOST=1` (App im SmartHub der eHive): die Oberfläche desselben Rechners (Port 80/443) darf DVhub in
/// ihrem Fenster zeigen, alle anderen weiterhin nicht.
fn allow_embedding(host: &str, h: &mut http::HeaderMap) {
    let Some(csp) = h.get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()) else { return };
    let new = csp.replace("frame-ancestors 'none'", &format!("frame-ancestors http://{host} https://{host}"));
    if let Ok(v) = HeaderValue::from_str(&new) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
        h.remove(header::X_FRAME_OPTIONS);
    }
}

async fn handle(router: axum::Router, ctx: Ctx, build: Option<HeaderValue>, mut req: Request) -> Response {
    use tower::ServiceExt;
    // Verbindungs-Info in die Form, die die Kette liest.
    if let Some(ConnectInfo(p)) = req.extensions().get::<ConnectInfo<PeerInfo>>().copied() {
        req.extensions_mut().insert(ConnectInfo(p.addr));
        if p.support {
            req.extensions_mut().insert(SupportTunnel);
            // Kein Proxy davor: Weiterleitungs-Kopfzeilen kämen vom Support selbst.
            for h in ["x-forwarded-for", "forwarded", "x-real-ip", "x-forwarded-host", "x-forwarded-proto"] {
                req.headers_mut().remove(h);
            }
        }
    }
    let path = req.uri().path().to_string();
    let cfg = ctx.config.effective();
    let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let allowed = if origin.is_empty() { None } else { auth::resolve_cors_allowed_origin(&origin, &cfg) };
    if req.method() == Method::OPTIONS && path.starts_with("/api/") {
        if !origin.is_empty() && allowed.is_none() {
            return auth::raw_json(StatusCode::FORBIDDEN, &serde_json::json!({ "error": "cors_origin_not_allowed" }), &[]);
        }
        let mut r = Response::new(axum::body::Body::empty());
        *r.status_mut() = StatusCode::NO_CONTENT;
        for (k, v) in SECURITY_HEADERS {
            if let (Ok(n), Ok(v)) = (header::HeaderName::try_from(*k), HeaderValue::from_str(v)) {
                r.headers_mut().insert(n, v);
            }
        }
        if let Some(a) = allowed.as_deref().and_then(|a| HeaderValue::from_str(a).ok()) {
            let h = r.headers_mut();
            h.insert("access-control-allow-origin", a);
            h.insert(header::VARY, HeaderValue::from_static("Origin"));
            h.insert("access-control-allow-methods", HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS"));
            h.insert("access-control-allow-headers", HeaderValue::from_static("Content-Type, Authorization, X-Session-Id"));
            h.insert("access-control-max-age", HeaderValue::from_static("600"));
        }
        return r;
    }
    let method = req.method().clone();
    let started = std::time::Instant::now();
    // Fern-Support-Protokoll (Node trackSupportTunnelWrite): schreibende Tunnel-Anfragen mit eigenem Speicher.
    let tracked =
        req.extensions().get::<SupportTunnel>().is_some() && crate::support_audit::is_support_tunnel_write(method.as_str(), &path);
    let audit = tracked.then(|| {
        let keys: Vec<String> = req
            .uri()
            .query()
            .unwrap_or("")
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|kv| auth::decode_form(kv.split_once('=').map_or(kv, |x| x.0)).into_owned())
            .collect();
        (auth::actor_context(&req), keys, std::sync::Arc::new(std::sync::Mutex::new(crate::support_audit::AuditStore::default())))
    });
    let fut = router.oneshot(req);
    let res = match &audit {
        Some((_, _, store)) => crate::support_audit::scope(store.clone(), fut).await,
        None => fut.await,
    };
    let mut r = match res {
        Ok(r) => r,
        Err(never) => match never {},
    };
    if let Some((actor, keys, store)) = audit {
        let st = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let (entry, ok, kind) = crate::support_audit::build_entry(method.as_str(), &path, &keys, r.status().as_u16(), &st);
        let sev = if kind.is_some() { dvhub_core::Severity::Warn } else { dvhub_core::Severity::Info };
        crate::server_utils::push_log(&ctx, "support_tunnel_action", entry.clone(), Some(&actor), Some(sev));
        if ok {
            crate::hooks::services().support_tunnel_record_action(&entry);
        }
    }
    if path != "/healthz" {
        crate::metrics::observe_http(
            method.as_str(),
            &crate::metrics::match_route_label(&path),
            r.status().as_u16(),
            started.elapsed().as_secs_f64(),
        );
    }
    if let Some(a) = allowed.as_deref().and_then(|a| HeaderValue::from_str(a).ok())
        && path.starts_with("/api/")
    {
        r.headers_mut().insert("access-control-allow-origin", a);
        r.headers_mut().insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    // Build-Kennung nur an Antworten aus `json()` (Typ mit charset, kein Download).
    if let Some(b) = build
        && r.headers().get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes() == b"application/json; charset=utf-8")
        && !r.headers().contains_key(header::CONTENT_DISPOSITION)
        && !r.headers().contains_key("x-dvhub-build")
    {
        r.headers_mut().insert("x-dvhub-build", b);
    }
    // Ins Protokoll nur, was zählt (Node: Änderungen, Fehler, langsame Anfragen; alles mit DVHUB_LOG_REQUESTS=1).
    let ms = started.elapsed().as_millis();
    if method != Method::GET || r.status().as_u16() >= 400 || ms >= 2000 || std::env::var("DVHUB_LOG_REQUESTS").is_ok_and(|v| v == "1") {
        tracing::info!("{} {} {} {}ms", method, path, r.status().as_u16(), ms);
    }
    r
}

/// Laufende Listener; [`Listeners::shutdown`] beendet alle geordnet (Node `web.close()`).
pub struct Listeners {
    pub http: SocketAddr,
    pub support: Option<SocketAddr>,
    pub https: Option<SocketAddr>,
    stop: tokio::sync::watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Listeners {
    /// Alle Listener schließen und auf ihr Ende warten (je höchstens `limit`).
    pub async fn shutdown(self, limit: Duration) -> bool {
        let _ = self.stop.send(true);
        let mut ok = true;
        for t in self.tasks {
            ok &= tokio::time::timeout(limit, t).await.is_ok();
        }
        ok
    }
}

fn spawn_serve(l: DvListener, router: axum::Router, mut stop: tokio::sync::watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let svc = router.into_make_service_with_connect_info::<PeerInfo>();
        let _ = axum::serve(l, svc)
            .with_graceful_shutdown(async move {
                let _ = stop.wait_for(|v| *v).await;
            })
            .await;
    })
}

/// Startet HTTP (schon gebunden), den Support-Listener (127.0.0.1, außer er fiele auf den HTTP-Port) und HTTPS
/// (wenn `httpsPort` gesetzt und Zertifikat lesbar; sonst Warnung und weiter ohne, wie Node). `router` ist schon
/// mit [`wrap`] umhüllt.
///
/// HTTPS bindet an denselben Host wie der HTTP-Listener (`--listen`/`DVHUB_LISTEN_HOST`, `dvhub`-Vorgabe); der
/// Support-Listener bleibt wie in Node auf 127.0.0.1.
pub async fn start(ctx: &Ctx, http: TcpListener, router: axum::Router, support_port: Option<u16>) -> io::Result<Listeners> {
    let (stop, rx) = tokio::sync::watch::channel(false);
    let http_addr = http.local_addr()?;
    let mut tasks = vec![spawn_serve(DvListener::plain(http)?, router.clone(), rx.clone())];
    let mut support = None;
    if let Some(port) = support_port {
        if port != http_addr.port() {
            match TcpListener::bind(SocketAddr::from((SUPPORT_WEB_HOST, port))).await {
                Ok(l) => {
                    support = l.local_addr().ok();
                    tasks.push(spawn_serve(DvListener::support(l)?, router.clone(), rx.clone()));
                }
                Err(e) => ctx.events.push(
                    "support_web_listener_error",
                    serde_json::json!({ "port": port, "error": e.to_string() }),
                    dvhub_core::Severity::Error,
                ),
            }
        } else {
            ctx.events.push(
                "support_web_listener_error",
                serde_json::json!({ "port": port, "error": "gleicher Port wie httpPort — Support-Listener aus" }),
                dvhub_core::Severity::Error,
            );
        }
    }
    let mut https = None;
    if let Some((port, cert, key)) = https_settings(ctx) {
        match tls_config(&cert, &key) {
            Ok(tls) => match TcpListener::bind(SocketAddr::new(http_addr.ip(), port)).await {
                Ok(l) => {
                    https = l.local_addr().ok();
                    tasks.push(spawn_serve(DvListener::tls(l, tls)?, router.clone(), rx.clone()));
                }
                Err(e) => tracing::error!("HTTPS server error: {e}"),
            },
            Err(e) => tracing::warn!("HTTPS disabled: {e}"),
        }
    }
    Ok(Listeners { http: http_addr, support, https, stop, tasks })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn einbetten_nur_vom_selben_rechner() {
        let host = |v: &str| {
            let mut h = http::HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_str(v).expect("host"));
            embed_host(&h)
        };
        assert_eq!(host("192.168.1.61:8080").as_deref(), Some("192.168.1.61"));
        assert_eq!(host("ehive.local").as_deref(), Some("ehive.local"));
        assert_eq!(host("a;script-src *"), None);
        assert_eq!(host("[::1]:8080"), None);
        let mut h = http::HeaderMap::new();
        for (k, v) in SECURITY_HEADERS {
            h.insert(header::HeaderName::try_from(*k).expect("name"), HeaderValue::from_str(v).expect("wert"));
        }
        allow_embedding("ehive.local", &mut h);
        let csp = h[header::CONTENT_SECURITY_POLICY].to_str().expect("text");
        assert!(csp.contains("frame-ancestors http://ehive.local https://ehive.local;") && !csp.contains("'none'; base"));
        assert!(h.get(header::X_FRAME_OPTIONS).is_none());
    }

    // Echte Uhr mit kurzer Frist (50 ms) und großem Abstand zur äußeren Frist: robust auch unter Last.
    #[tokio::test]
    async fn langsamer_leser_wird_getrennt() {
        let (a, _b) = tokio::io::duplex(8);
        let mut g = SlowReaderGuard::new(a, Duration::from_millis(50));
        // 8 Byte passen, dann hängt das Schreiben, weil niemand liest.
        g.write_all(b"12345678").await.expect("passt");
        let r = tokio::time::timeout(Duration::from_secs(10), g.write_all(b"x")).await.expect("Frist greift vor 10 s");
        assert_eq!(r.map_err(|e| e.kind()), Err(io::ErrorKind::TimedOut));
    }

    #[tokio::test]
    async fn ruhende_verbindung_bleibt() {
        let (a, mut b) = tokio::io::duplex(8);
        let mut g = SlowReaderGuard::new(a, Duration::from_millis(50));
        tokio::time::sleep(Duration::from_millis(200)).await;
        g.write_all(b"1234").await.expect("nach Ruhe frei");
        let mut buf = [0u8; 4];
        tokio::io::AsyncReadExt::read_exact(&mut b, &mut buf).await.expect("lesen");
        assert_eq!(&buf, b"1234");
    }
}
