//! TLS- und WebSocket-Weg für die `rumqttc`-Clients (Transport, Hub) wie mqtt.js 5.16.1 (`connect/tls.js`,
//! `connect/ws.js`): `rumqttc` ist im Workspace ohne TLS/WebSocket gebaut (`default-features = false`), deshalb
//! verbindet es sich mit einem lokalen Tunnel auf 127.0.0.1 (Port vom System), und der Tunnel öffnet je Verbindung den
//! echten Weg zum Broker:
//!
//! * `mqtts:`/`ssl:`/`tls:` → TCP + TLS (rustls, Prüfung wie Node, siehe [`crate::mqtt_tls`]), Vorgabeport 8883.
//! * `ws:`/`wss:` → WebSocket (tokio-tungstenite) mit Unterprotokoll `mqtt`, Pfad aus der URL (mqtt.js-Vorgabe `/`),
//!   MQTT-Bytes als Binär-Frames; `wss:` über dieselbe TLS-Prüfung. Vorgabeports 80/443.
//!
//! Was der echte Weg meldet, legt der Tunnel als [`Fail`] ab, bevor er die lokale Seite schließt; der Client nimmt
//! diesen Text statt seines eigenen (der nur „Verbindung zum Tunnel zu“ sähe):
//!
//! * Node-Texte: `connect ECONNREFUSED h:p`, `self-signed certificate`, `unable to verify the first certificate`,
//!   `read ECONNRESET`, ….
//! * `twice`: mqtt.js meldet Fehler des TLS-Sockets vor `secureConnect` bei `rejectUnauthorized` zweimal
//!   (`handleTLSerrors` gibt sie zusätzlich selbst als `error` weiter) – nur bei `mqtts:`/`ssl:`/`tls:`, nicht bei `wss:`.
//! * `text: None` = mqtt.js meldet nichts (nur `close`): saubere Trennung durch den Broker, und Fehler ohne `code`
//!   (z. B. der `ws`-Fehler „Unexpected server response: 404“ – mqtt.js `streamErrorHandler` schluckt sie).
//!
//! Der Tunnel lauscht nur auf 127.0.0.1 und trägt keine Zugangsdaten (die schickt `rumqttc` im CONNECT selbst).
//! Mit dem Fallenlassen des [`Tunnel`] enden Lauscher und alle Verbindungen.

use crate::mqtt::BrokerUrl;
use crate::mqtt_tls::{stream_text, tls_config, tls_error_text};
use futures_util::{SinkExt, StreamExt};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// Art des echten Wegs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    Tls,
    Ws,
    Wss,
}

/// Echter Weg zum Broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub wire: Wire,
    pub host: String,
    pub port: u16,
    /// Pfad samt Abfrage für WebSocket (`url.parse(...).path`, sonst `/`).
    pub path: String,
    pub reject_unauthorized: bool,
}

/// Ziel einer Broker-URL wie mqtt.js `connect()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `mqtt:`/`tcp:` – und jedes unbekannte Schema: mqtt.js fällt dann auf das erste verfügbare Protokoll (`mqtt`)
    /// zurück.
    Tcp {
        host: String,
        port: u16,
    },
    Tunnel(Upstream),
}

impl Endpoint {
    /// `reject_unauthorized`: was der Aufrufer mitgibt (`None` = nicht gesetzt → mqtt.js/`ws`-Vorgabe `true`).
    pub fn of(u: &BrokerUrl, reject_unauthorized: Option<bool>) -> Self {
        let host = u.hostname.trim_start_matches('[').trim_end_matches(']').to_string();
        let host = if host.is_empty() { "localhost".to_string() } else { host };
        let reject = reject_unauthorized != Some(false);
        let path = if u.path.is_empty() { "/".to_string() } else { u.path.clone() };
        let up = |wire, default| Upstream {
            wire,
            host: host.clone(),
            port: u.port.unwrap_or(default),
            path: path.clone(),
            reject_unauthorized: reject,
        };
        match u.protocol.as_str() {
            "mqtts:" | "ssl:" | "tls:" => Endpoint::Tunnel(up(Wire::Tls, 8883)),
            "ws:" => Endpoint::Tunnel(up(Wire::Ws, 80)),
            "wss:" => Endpoint::Tunnel(up(Wire::Wss, 443)),
            _ => Endpoint::Tcp { host, port: u.port.unwrap_or(1883) },
        }
    }

    pub fn host(&self) -> &str {
        match self {
            Endpoint::Tcp { host, .. } => host,
            Endpoint::Tunnel(u) => &u.host,
        }
    }

    pub fn port(&self) -> u16 {
        match self {
            Endpoint::Tcp { port, .. } => *port,
            Endpoint::Tunnel(u) => u.port,
        }
    }
}

/// Was der echte Weg gemeldet hat (siehe Moduldoku).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    /// `None`: mqtt.js meldet keinen Fehler, nur `close`.
    pub text: Option<String>,
    /// mqtt.js meldet den Fehler zweimal.
    pub twice: bool,
}

/// Lokaler Tunnel (siehe Moduldoku).
pub struct Tunnel {
    port: u16,
    fail: Arc<Mutex<Option<Fail>>>,
    task: JoinHandle<()>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

enum Remote {
    Raw(Box<dyn Io>),
    Ws(Box<tokio_tungstenite::WebSocketStream<Box<dyn Io>>>),
}

impl Tunnel {
    /// Lauscher auf 127.0.0.1 (Port vom System) anlegen; braucht eine laufende tokio-Laufzeit.
    pub fn start(up: Upstream) -> std::io::Result<Self> {
        let std_l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        std_l.set_nonblocking(true)?;
        let port = std_l.local_addr()?.port();
        let listener = tokio::net::TcpListener::from_std(std_l)?;
        let fail: Arc<Mutex<Option<Fail>>> = Arc::default();
        let f2 = fail.clone();
        let up = Arc::new(up);
        let task = tokio::spawn(async move {
            // Verbindungen hängen am Lauscher-Task: Abbruch beendet alle.
            let mut conns = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    acc = listener.accept() => {
                        let Ok((local, _)) = acc else { continue };
                        let _ = local.set_nodelay(true);
                        conns.spawn(serve(local, up.clone(), f2.clone()));
                    }
                    Some(_) = conns.join_next(), if !conns.is_empty() => {}
                }
            }
        });
        Ok(Self { port, fail, task })
    }

    /// Lokaler Port, mit dem sich `rumqttc` verbindet.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Meldung des echten Wegs abholen (einmalig).
    pub fn take_fail(&self) -> Option<Fail> {
        self.fail.lock().ok().and_then(|mut g| g.take())
    }
}

fn set_fail(slot: &Mutex<Option<Fail>>, f: Fail) {
    if let Ok(mut g) = slot.lock() {
        *g = Some(f);
    }
}

async fn serve(mut local: TcpStream, up: Arc<Upstream>, slot: Arc<Mutex<Option<Fail>>>) {
    let remote = match open(&up).await {
        Ok(r) => r,
        Err(f) => {
            // Erst ablegen, dann die lokale Seite schließen: der Client sieht den Text, sobald er den Abbruch merkt.
            set_fail(&slot, f);
            let _ = local.shutdown().await;
            return;
        }
    };
    let end = match remote {
        Remote::Raw(r) => pump_raw(&mut local, r).await,
        Remote::Ws(ws) => pump_ws(&mut local, *ws).await,
    };
    // `None` = die lokale Seite (rumqttc) hat beendet: nichts zu melden.
    if let Some(f) = end {
        set_fail(&slot, f);
    }
    let _ = local.shutdown().await;
}

async fn open(up: &Upstream) -> Result<Remote, Fail> {
    // mqtt.js `handleTLSerrors`: bei `rejectUnauthorized` gehen Fehler vor `secureConnect` zweimal hinaus (auch TCP).
    let twice = up.wire == Wire::Tls && up.reject_unauthorized;
    let tcp = TcpStream::connect((up.host.as_str(), up.port))
        .await
        .map_err(|e| Fail { text: Some(crate::modbus::node_connect_error(&e, &up.host, up.port)), twice })?;
    let _ = tcp.set_nodelay(true);
    let stream: Box<dyn Io> = if up.wire == Wire::Ws {
        Box::new(tcp)
    } else {
        let cfg = tls_config(up.reject_unauthorized).map_err(|t| Fail { text: Some(t), twice: false })?;
        let name =
            rustls::pki_types::ServerName::try_from(up.host.clone()).map_err(|e| Fail { text: Some(e.to_string()), twice: false })?;
        let tls =
            tokio_rustls::TlsConnector::from(cfg).connect(name, tcp).await.map_err(|e| Fail { text: Some(tls_error_text(&e)), twice })?;
        Box::new(tls)
    };
    if up.wire == Wire::Tls {
        return Ok(Remote::Raw(stream));
    }
    let scheme = if up.wire == Wire::Wss { "wss" } else { "ws" };
    let host = if up.host.contains(':') { format!("[{}]", up.host) } else { up.host.clone() };
    let url = format!("{scheme}://{host}:{}{}", up.port, up.path);
    let mut req = url.as_str().into_client_request().map_err(|e| Fail { text: Some(e.to_string()), twice: false })?;
    req.headers_mut().insert("Sec-WebSocket-Protocol", http_value("mqtt"));
    match tokio_tungstenite::client_async(req, stream).await {
        Ok((ws, _)) => Ok(Remote::Ws(Box::new(ws))),
        // Socket-Fehler tragen in Node einen `code` → mqtt.js meldet sie; Handshake-Fehler des `ws`-Moduls
        // („Unexpected server response“, Unterprotokoll) nicht.
        Err(tokio_tungstenite::tungstenite::Error::Io(e)) => Err(Fail { text: Some(stream_text(&e)), twice: false }),
        Err(_) => Err(Fail { text: None, twice: false }),
    }
}

fn http_value(v: &'static str) -> tokio_tungstenite::tungstenite::http::HeaderValue {
    tokio_tungstenite::tungstenite::http::HeaderValue::from_static(v)
}

/// Bytes in beide Richtungen; Ergebnis: Meldung, wenn die Gegenstelle das Ende auslöste.
async fn pump_raw(local: &mut TcpStream, mut remote: Box<dyn Io>) -> Option<Fail> {
    let mut a = vec![0u8; 16 * 1024];
    let mut b = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            r = local.read(&mut a) => {
                let n = match r { Ok(0) | Err(_) => { let _ = remote.shutdown().await; return None; } Ok(n) => n };
                if let Err(e) = remote.write_all(&a[..n]).await {
                    return Some(Fail { text: Some(stream_text(&e)), twice: false });
                }
                let _ = remote.flush().await;
            }
            r = remote.read(&mut b) => {
                let n = match r {
                    Ok(0) => return Some(Fail { text: None, twice: false }),
                    Ok(n) => n,
                    Err(e) => return Some(Fail { text: Some(tls_error_text(&e)), twice: false }),
                };
                if local.write_all(&b[..n]).await.is_err() {
                    return None;
                }
            }
        }
    }
}

async fn pump_ws(local: &mut TcpStream, mut ws: tokio_tungstenite::WebSocketStream<Box<dyn Io>>) -> Option<Fail> {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let ws_fail = |e: WsError| match e {
        WsError::ConnectionClosed | WsError::AlreadyClosed => Fail { text: None, twice: false },
        WsError::Io(e) => Fail { text: Some(stream_text(&e)), twice: false },
        other => Fail { text: Some(other.to_string()), twice: false },
    };
    let mut a = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            r = local.read(&mut a) => {
                let n = match r { Ok(0) | Err(_) => { let _ = ws.close(None).await; return None; } Ok(n) => n };
                if let Err(e) = ws.send(Message::binary(a[..n].to_vec())).await {
                    return Some(ws_fail(e));
                }
            }
            m = ws.next() => {
                let data = match m {
                    None => return Some(Fail { text: None, twice: false }),
                    Some(Err(e)) => return Some(ws_fail(e)),
                    Some(Ok(Message::Binary(d))) => d.to_vec(),
                    Some(Ok(Message::Text(t))) => t.as_bytes().to_vec(),
                    Some(Ok(Message::Close(_))) => return Some(Fail { text: None, twice: false }),
                    // Ping: Pong liegt in der Warteschlange von tungstenite, gleich hinaus damit.
                    Some(Ok(_)) => { let _ = ws.flush().await; continue; }
                };
                if local.write_all(&data).await.is_err() {
                    return None;
                }
            }
        }
    }
}
