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
//! Zu große Nachrichten (T3-2): `rumqttc` trennt die Verbindung, sobald ein Paket über seiner Grenze ankommt. Der Tunnel
//! verwirft deshalb jedes PUBLISH vom Broker über [`MAX_PACKET`] beim Durchreichen, ohne es zu puffern, und schickt dem
//! Client stattdessen eine kleine Meldung unter [`OVERSIZE_TOPIC`] (gleiche QoS und Paketnummer, damit die Quittung stimmt).
//! Der Hub nutzt den Tunnel dafür auch bei `mqtt:` ([`Wire::Tcp`]), weil er mit `#` beliebige fremde Nachrichten bekommt.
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

/// Größtes MQTT-Paket der eigenen Clients je Richtung (wie der eingebettete Broker). Die Vorgabe von `rumqttc` (10 240
/// Byte) reicht nicht einmal für einen Tagesplan (T3-1). Puffer wachsen nur bis zur wirklich empfangenen Größe.
pub const MAX_PACKET: usize = 1 << 20;

/// Thema der Ersatzmeldung für eine verworfene Nachricht; Nutzlast `{"topic":…,"bytes":…}`.
pub const OVERSIZE_TOPIC: &str = "$dvhub/zu-gross";

/// Größe eines PUBLISH auf der Leitung (wie `rumqttc` `Publish::size`), zum Prüfen vor dem Senden.
pub fn publish_size(topic: &str, payload: usize, qos: u8) -> usize {
    let len = 2 + topic.len() + if qos > 0 { 2 } else { 0 } + payload;
    let len_len = match len {
        0..=127 => 1,
        128..=16_383 => 2,
        16_384..=2_097_151 => 3,
        _ => 4,
    };
    1 + len_len + len
}

/// Eine verworfene Nachricht aus der Ersatzmeldung lesen: (Thema, Bytes).
pub fn oversize_report(topic: &str, payload: &[u8]) -> Option<(String, u64)> {
    if topic != OVERSIZE_TOPIC {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(payload).ok()?;
    Some((v.get("topic")?.as_str()?.to_string(), v.get("bytes")?.as_u64()?))
}

/// Art des echten Wegs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// Klartext, nur für den Größenfilter.
    Tcp,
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

    /// Weg durch den Tunnel, auch für Klartext (Größenfilter, siehe Moduldoku).
    pub fn into_upstream(self) -> Upstream {
        match self {
            Endpoint::Tcp { host, port } => Upstream { wire: Wire::Tcp, host, port, path: "/".into(), reject_unauthorized: true },
            Endpoint::Tunnel(u) => u,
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
                        let Ok((local, _)) = acc else {
                            // Dateigrenze erreicht: nicht im Kreis drehen.
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            continue;
                        };
                        let _ = local.set_nodelay(true);
                        // Ein Client, eine Verbindung: ein noch hängender Aufbau zum Broker gehört zu einer aufgegebenen.
                        conns.abort_all();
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
    let stream: Box<dyn Io> = if matches!(up.wire, Wire::Ws | Wire::Tcp) {
        Box::new(tcp)
    } else {
        let cfg = tls_config(up.reject_unauthorized).map_err(|t| Fail { text: Some(t), twice: false })?;
        let name =
            rustls::pki_types::ServerName::try_from(up.host.clone()).map_err(|e| Fail { text: Some(e.to_string()), twice: false })?;
        let tls =
            tokio_rustls::TlsConnector::from(cfg).connect(name, tcp).await.map_err(|e| Fail { text: Some(tls_error_text(&e)), twice })?;
        Box::new(tls)
    };
    if matches!(up.wire, Wire::Tls | Wire::Tcp) {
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

/// Größenfilter für die Bytes vom Broker: folgt den MQTT-Paketgrenzen über beliebig zerteilte Stücke hinweg und ersetzt
/// zu große PUBLISH-Pakete (siehe Moduldoku). Alles andere geht unverändert durch, auch ein ungültiges Längenfeld (das
/// beanstandet dann `rumqttc` selbst).
struct Filter {
    max: usize,
    state: FilterState,
}

enum FilterState {
    /// Fester Kopf: Art-Byte und bis zu 4 Längenbytes.
    Head(Vec<u8>),
    Pass(usize),
    /// Zu großes PUBLISH: Themenlänge, Thema und Paketnummer sammeln.
    Topic {
        first: u8,
        size: usize,
        left: usize,
        head: Vec<u8>,
    },
    Skip(usize),
    /// Strom nicht mehr lesbar: nur noch durchreichen.
    Raw,
}

impl Filter {
    fn new(max: usize) -> Self {
        Self { max, state: FilterState::Head(Vec::with_capacity(5)) }
    }

    fn feed(&mut self, mut data: &[u8], out: &mut Vec<u8>) {
        while !data.is_empty() {
            let state = std::mem::replace(&mut self.state, FilterState::Raw);
            self.state = match state {
                FilterState::Raw => {
                    out.extend_from_slice(data);
                    return;
                }
                FilterState::Head(mut h) => {
                    h.push(data[0]);
                    data = &data[1..];
                    if h.len() == 1 || (data_continues(&h) && h.len() < 5) {
                        FilterState::Head(h)
                    } else if data_continues(&h) {
                        out.extend_from_slice(&h);
                        FilterState::Raw
                    } else {
                        let left = h[1..].iter().rev().fold(0usize, |n, b| (n << 7) | usize::from(b & 0x7f));
                        if h[0] >> 4 == 3 && left > self.max {
                            FilterState::Topic { first: h[0], size: h.len() + left, left, head: Vec::new() }
                        } else {
                            out.extend_from_slice(&h);
                            next_state(left, FilterState::Pass)
                        }
                    }
                }
                FilterState::Pass(left) => {
                    let n = left.min(data.len());
                    out.extend_from_slice(&data[..n]);
                    data = &data[n..];
                    next_state(left - n, FilterState::Pass)
                }
                FilterState::Skip(left) => {
                    let n = left.min(data.len());
                    data = &data[n..];
                    next_state(left - n, FilterState::Skip)
                }
                FilterState::Topic { first, size, left, mut head } => {
                    let pkid = if first & 0x06 == 0 { 0 } else { 2 };
                    let topic_len = head.first_chunk::<2>().map(|l| usize::from(u16::from_be_bytes(*l)));
                    let want = topic_len.map_or(2, |t| 2 + t + pkid);
                    // `left` > `max` ≥ jedem möglichen `want`: das Paket endet nie vor dem Thema.
                    let n = (want - head.len()).min(data.len());
                    head.extend_from_slice(&data[..n]);
                    data = &data[n..];
                    match topic_len {
                        Some(t) if head.len() == want => {
                            replacement(first, size, &head[2..2 + t], &head[2 + t..], out);
                            next_state(left - head.len(), FilterState::Skip)
                        }
                        _ => FilterState::Topic { first, size, left, head },
                    }
                }
            };
        }
    }
}

fn data_continues(h: &[u8]) -> bool {
    h.last().is_some_and(|b| b & 0x80 != 0)
}

fn next_state(left: usize, f: fn(usize) -> FilterState) -> FilterState {
    if left == 0 { FilterState::Head(Vec::with_capacity(5)) } else { f(left) }
}

/// Kleines PUBLISH unter [`OVERSIZE_TOPIC`] mit den Kopfbits und der Paketnummer des verworfenen.
fn replacement(first: u8, size: usize, topic: &[u8], pkid: &[u8], out: &mut Vec<u8>) {
    let name: String = String::from_utf8_lossy(topic).chars().take(200).collect();
    let body = serde_json::json!({ "topic": name, "bytes": size }).to_string();
    let len = 2 + OVERSIZE_TOPIC.len() + pkid.len() + body.len();
    out.push(first);
    let mut l = len;
    while l > 127 {
        out.push((l & 0x7f) as u8 | 0x80);
        l >>= 7;
    }
    out.push(l as u8);
    out.extend_from_slice(&(OVERSIZE_TOPIC.len() as u16).to_be_bytes());
    out.extend_from_slice(OVERSIZE_TOPIC.as_bytes());
    out.extend_from_slice(pkid);
    out.extend_from_slice(body.as_bytes());
}

/// Bytes in beide Richtungen; Ergebnis: Meldung, wenn die Gegenstelle das Ende auslöste.
async fn pump_raw(local: &mut TcpStream, mut remote: Box<dyn Io>) -> Option<Fail> {
    let mut a = vec![0u8; 16 * 1024];
    let mut b = vec![0u8; 16 * 1024];
    let mut filter = Filter::new(MAX_PACKET);
    let mut out = Vec::with_capacity(16 * 1024);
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
                out.clear();
                filter.feed(&b[..n], &mut out);
                if local.write_all(&out).await.is_err() {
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
    let mut filter = Filter::new(MAX_PACKET);
    let mut out = Vec::new();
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
                out.clear();
                filter.feed(&data, &mut out);
                if local.write_all(&out).await.is_err() {
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use rumqttc::mqttbytes::QoS;
    use rumqttc::mqttbytes::v4::{Packet, PingResp, Publish};

    fn publish(topic: &str, len: usize, qos: QoS, pkid: u16) -> Vec<u8> {
        let mut p = Publish::new(topic, qos, vec![b'x'; len]);
        p.pkid = pkid;
        let mut b = Default::default();
        p.write(&mut b).unwrap();
        b.to_vec()
    }

    /// Kleine Pakete gehen Byte für Byte durch, große werden ersetzt – bei jeder Stückelung gleich.
    #[test]
    fn filter_ersetzt_nur_zu_grosse_nachrichten() {
        let mut stream = publish("a/b", 10, QoS::AtMostOnce, 0);
        stream.extend(publish("zigbee2mqtt/bridge/devices", 70_001, QoS::AtLeastOnce, 77));
        let mut ping = Default::default();
        PingResp.write(&mut ping).unwrap();
        stream.extend_from_slice(&ping);
        stream.extend(publish("c", 70_000 - 3, QoS::AtMostOnce, 0));
        stream.extend(publish("d", 80_000, QoS::AtMostOnce, 0));
        stream.extend(publish("e", 1, QoS::AtMostOnce, 0));
        for piece in [1, 2, 3, 7, 4096, stream.len()] {
            let mut f = Filter::new(70_000);
            let mut out = Vec::new();
            for c in stream.chunks(piece) {
                f.feed(c, &mut out);
            }
            let mut b = ping.clone();
            b.clear();
            b.extend_from_slice(&out);
            let mut got = Vec::new();
            while !b.is_empty() {
                got.push(match Packet::read(&mut b, 70_000).unwrap() {
                    Packet::Publish(p) => match oversize_report(&p.topic, &p.payload) {
                        Some((t, n)) => format!("weg {t} {n} qos{} #{}", p.qos as u8, p.pkid),
                        None => format!("{} {}", p.topic, p.payload.len()),
                    },
                    Packet::PingResp => "ping".into(),
                    other => format!("{other:?}"),
                });
            }
            assert_eq!(
                got,
                ["a/b 10", "weg zigbee2mqtt/bridge/devices 70035 qos1 #77", "ping", "c 69997", "weg d 80007 qos0 #0", "e 1"],
                "Stücke zu {piece}"
            );
        }
    }

    #[test]
    fn groesse_wie_rumqttc() {
        for (n, q) in [(0, 0), (120, 1), (125, 0), (16_380, 0), (16_381, 1), (2_097_149, 0)] {
            let qos = if q == 0 { QoS::AtMostOnce } else { QoS::AtLeastOnce };
            let mut p = Publish::new("t", qos, vec![0; n]);
            p.pkid = q.into();
            assert_eq!(publish_size("t", n, q), p.size(), "{n}/{q}");
        }
    }
}
