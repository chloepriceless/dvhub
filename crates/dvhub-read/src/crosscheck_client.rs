//! MQTT-Client der Kreuzprobe: `services/mqtt-crosscheck.js` @84694cce verbindet sich mit
//! `mqtt.connect(broker, { username, password, rejectUnauthorized, clean: true, connectTimeout: 8000,
//! reconnectPeriod: 5000 })` – im Normalfall `mqtts://<victron.host>:8883` (Venus, selbstsigniertes Zertifikat
//! CN=venus.local). Dieser Client bildet das Verhalten von mqtt.js 5.16.1 nach, soweit die Kreuzprobe es sieht:
//!
//! * Ereignisse `connect`, `message(topic, payload, retain)`, `error(text)` mit den Node-Texten (`connect
//!   ECONNREFUSED h:p`, `connack timeout`, `Keepalive timeout`, `Connection refused: Not authorized`,
//!   `self-signed certificate`, `unable to verify the first certificate`, …).
//! * `connectTimeout` deckt TCP, TLS und CONNACK ab (mqtt.js stellt den Zeitgeber direkt nach dem Anlegen des Streams).
//! * Neuaufbau alle `reconnectPeriod` – außer nach einer CONNACK-Ablehnung (mqtt.js `reconnectSuppressed`, ohne
//!   `reconnectOnConnackError`).
//! * Keepalive 60 s wie mqtt.js: Takt 30 s, PINGREQ beim zweiten, `Keepalive timeout` beim dritten Takt ohne
//!   PINGRESP/Bestätigung dazwischen; Senden verschiebt den Takt nicht (`reschedulePings` greift nur beim Empfang).
//! * TLS über rustls/ring (schon im Baum): `rejectUnauthorized: false` nimmt jedes Zertifikat (Kanal bleibt
//!   verschlüsselt, Handshake-Signaturen werden geprüft), `true` prüft gegen die Mozilla-Wurzeln (`webpki-roots`, wie
//!   Node ohne `ca`) und den Hostnamen bzw. die IP.
//!
//! Rein lesend: veröffentlicht werden nur `R/…`-Topics (Venus-Leseanforderung/Keepalive), alles andere lehnt der
//! Client ab – die Kreuzprobe schreibt nie. Nur QoS 0 (die Kreuzprobe nutzt nichts anderes).
//!
//! [`MqttCrossCheckService`] verdrahtet den Client mit dem Anschluss der Kreuzprobe (`dvhub-watch` `poll_takt::crosscheck()`)
//! über das Trait [`CrossCheckWire`]. Fach-Crates hängen nicht aneinander (CI-Regel); der Anschluss kommt über den
//! Kern-Port `ctx.ports.crosscheck_wire` ([`MqttCrossCheckService::from_port`]) – ohne ihn
//! verbindet der Dienst nicht (`dvhub-watch` meldet dann `mqtt_crosscheck_unwired`).

use bytes::BytesMut;
use dvhub_core::Ctx;
use dvhub_core::service::{Phase, Service, StopStage};
use rumqttc::mqttbytes::v4::{Connect, Packet, Publish, Subscribe, SubscribeFilter};
use rumqttc::mqttbytes::{Error as CodecError, QoS};
use rustls::pki_types::ServerName;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const MAX_PACKET: usize = 1 << 20;

/// Optionen wie der `mqtt.connect`-Aufruf der Kreuzprobe.
#[derive(Debug, Clone)]
pub struct LiteOptions {
    pub broker: String,
    /// `username || undefined`: leer = aus der URL.
    pub username: String,
    pub password: String,
    pub reject_unauthorized: bool,
    pub connect_timeout: Duration,
    pub reconnect_period: Duration,
    /// Sekunden (mqtt.js `keepalive`, Standard 60).
    pub keepalive_s: u16,
}

impl LiteOptions {
    /// Werte der Kreuzprobe (`connectTimeout: 8000, reconnectPeriod: 5000`, mqtt.js-Keepalive 60 s).
    pub fn crosscheck(broker: &str, username: &str, password: &str, reject_unauthorized: bool) -> Self {
        Self {
            broker: broker.to_string(),
            username: username.to_string(),
            password: password.into(),
            reject_unauthorized,
            connect_timeout: Duration::from_millis(8000),
            reconnect_period: Duration::from_millis(5000),
            keepalive_s: 60,
        }
    }
}

/// Ereignis des Clients (mqtt.js `connect`/`message`/`error`/`close`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteEvent {
    Connect,
    Message { topic: String, payload: Vec<u8>, retain: bool },
    Error(String),
    Close,
}

pub type LiteHandler = Arc<dyn Fn(LiteEvent) + Send + Sync>;

/// Ziel aus der Broker-URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

/// Broker-URL wie mqtt.js: `mqtt:`/`tcp:` → TCP (1883), `mqtts:`/`ssl:`/`tls:` → TLS (8883). Andere Schemata
/// (`ws:`, `wss:`) kann der Client nicht → `Err` mit dem mqtt.js-Text.
pub fn target_of(broker: &str) -> Result<Target, String> {
    let u = dvhub_io::mqtt::parse_broker_url(broker).ok_or_else(|| format!("Invalid URL: {broker}"))?;
    let tls = match u.protocol.as_str() {
        "mqtt:" | "tcp:" => false,
        "mqtts:" | "ssl:" | "tls:" => true,
        _ => return Err("Unknown protocol".into()),
    };
    let host = u.hostname.trim_start_matches('[').trim_end_matches(']').to_string();
    let host = if host.is_empty() { "localhost".to_string() } else { host };
    Ok(Target { tls, host, port: u.port.unwrap_or(if tls { 8883 } else { 1883 }), username: u.username, password: u.password })
}

/// mqtt.js-Standard-ID `mqttjs_` + 8 Hex.
fn client_id() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let a = std::ptr::addr_of!(n) as usize as u32;
    format!("mqttjs_{:08x}", n.rotate_left(7) ^ a.wrapping_mul(0x9e37_79b9))
}

pub use dvhub_io::mqtt_tls::{is_self_issued, node_cert_text};
use dvhub_io::mqtt_tls::{stream_text, tls_config, tls_error_text};

// --- Client ----------------------------------------------------------------------------------------------------

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

enum Out {
    Packet(Packet),
}

#[derive(Default)]
struct Inner {
    connected: AtomicBool,
    stopping: AtomicBool,
    tx: Mutex<Option<mpsc::UnboundedSender<Out>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

/// Der Client (mqtt.js `MqttClient` im Umfang der Kreuzprobe).
#[derive(Clone)]
pub struct LiteClient {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Wie eine Sitzung endete.
enum End {
    /// Neuaufbau nach `reconnectPeriod`.
    Retry,
    /// Kein Neuaufbau (CONNACK-Ablehnung, Stopp).
    Stop,
}

impl LiteClient {
    /// Verbindet im Hintergrund (mqtt.js `connect()`); Ereignisse über `on_event`.
    pub fn start(opts: LiteOptions, on_event: LiteHandler) -> Self {
        let c = Self::idle();
        c.spawn(opts, on_event);
        c
    }

    /// Noch ohne Verbindung (der Griff kann vor dem ersten Ereignis weitergereicht werden).
    pub fn idle() -> Self {
        Self { inner: Arc::new(Inner::default()) }
    }

    /// Verbindungs-Schleife starten (einmal je Client).
    pub fn spawn(&self, opts: LiteOptions, on_event: LiteHandler) {
        let target = match target_of(&opts.broker) {
            Ok(t) => t,
            Err(e) => {
                on_event(LiteEvent::Error(e));
                return;
            }
        };
        let inner = self.inner.clone();
        let task = tokio::spawn(async move {
            loop {
                let end = run_session(&inner, &opts, &target, &on_event).await;
                inner.connected.store(false, Ordering::SeqCst);
                *lock(&inner.tx) = None;
                if inner.stopping.load(Ordering::SeqCst) {
                    break;
                }
                on_event(LiteEvent::Close);
                if matches!(end, End::Stop) {
                    break;
                }
                tokio::time::sleep(opts.reconnect_period).await;
                if inner.stopping.load(Ordering::SeqCst) {
                    break;
                }
            }
        });
        *lock(&self.inner.task) = Some(task);
    }

    pub fn connected(&self) -> bool {
        self.inner.connected.load(Ordering::SeqCst)
    }

    fn send(&self, p: Packet) -> bool {
        lock(&self.inner.tx).as_ref().is_some_and(|tx| tx.send(Out::Packet(p)).is_ok())
    }

    /// QoS 0 abonnieren (nur verbunden; mqtt.js reiht sonst ein – die Kreuzprobe abonniert nur in `connect`).
    pub fn subscribe(&self, topics: &[String]) -> bool {
        if topics.is_empty() {
            return false;
        }
        let mut s = Subscribe::new_many(topics.iter().map(|t| SubscribeFilter::new(t.clone(), QoS::AtMostOnce)));
        s.pkid = 1;
        self.send(Packet::Subscribe(s))
    }

    /// QoS 0 veröffentlichen – nur Venus-Leseanforderungen `R/…` (rein lesend).
    pub fn publish(&self, topic: &str, payload: &[u8]) -> bool {
        if !topic.starts_with("R/") {
            tracing::warn!(topic, "Kreuzprobe: nur R/-Topics erlaubt, Veröffentlichung verworfen");
            return false;
        }
        self.send(Packet::Publish(Publish::new(topic, QoS::AtMostOnce, payload.to_vec())))
    }

    /// mqtt.js `end(true)`: sofort zu, kein Neuaufbau, keine Ereignisse mehr.
    pub fn end(&self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        self.inner.connected.store(false, Ordering::SeqCst);
        *lock(&self.inner.tx) = None;
        if let Some(t) = lock(&self.inner.task).take() {
            t.abort();
        }
    }
}

async fn read_packet<R: AsyncRead + Unpin>(rd: &mut R, buf: &mut BytesMut) -> Result<Packet, std::io::Error> {
    loop {
        match Packet::read(buf, MAX_PACKET) {
            Ok(p) => return Ok(p),
            Err(CodecError::InsufficientBytes(_)) => {}
            Err(e) => return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())),
        }
        if rd.read_buf(buf).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    }
}

/// Fehler beim Aufbau: Text und ob mqtt.js ihn doppelt meldet (`connect/tls.js` `handleTLSerrors` gibt Fehler des
/// TLS-Sockets vor `secureConnect` bei `rejectUnauthorized` zusätzlich selbst als `error` weiter – auch TCP-Fehler).
struct SetupError {
    text: String,
    twice: bool,
}

async fn open(target: &Target, reject_unauthorized: bool) -> Result<Box<dyn Io>, SetupError> {
    let twice = target.tls && reject_unauthorized;
    let tcp = tokio::net::TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|e| SetupError { text: dvhub_io::modbus::node_connect_error(&e, &target.host, target.port), twice })?;
    let _ = tcp.set_nodelay(true);
    if !target.tls {
        return Ok(Box::new(tcp));
    }
    let cfg = tls_config(reject_unauthorized).map_err(|text| SetupError { text, twice: false })?;
    let name = ServerName::try_from(target.host.clone()).map_err(|e| SetupError { text: e.to_string(), twice: false })?;
    let tls = tokio_rustls::TlsConnector::from(cfg).connect(name, tcp).await.map_err(|e| SetupError { text: tls_error_text(&e), twice })?;
    Ok(Box::new(tls))
}

async fn run_session(inner: &Inner, opts: &LiteOptions, target: &Target, on_event: &LiteHandler) -> End {
    let deadline = tokio::time::Instant::now() + opts.connect_timeout;
    // TCP, TLS, CONNECT/CONNACK unter einer Frist (mqtt.js `connackTimer`).
    let setup = async {
        let mut io = open(target, opts.reject_unauthorized).await?;
        let mut c = Connect::new(client_id());
        c.keep_alive = opts.keepalive_s;
        c.clean_session = true;
        let user = if opts.username.is_empty() { target.username.clone().unwrap_or_default() } else { opts.username.clone() };
        let pass = if opts.password.is_empty() { target.password.clone().unwrap_or_default() } else { opts.password.clone() };
        if !user.is_empty() {
            c.set_login(user, pass);
        }
        let mut out = BytesMut::new();
        let plain = |text: String| SetupError { text, twice: false };
        Packet::Connect(c).write(&mut out, MAX_PACKET).map_err(|e| plain(e.to_string()))?;
        io.write_all(&out).await.map_err(|e| plain(tls_error_text(&e)))?;
        let mut buf = BytesMut::with_capacity(4096);
        loop {
            match read_packet(&mut io, &mut buf).await {
                Ok(Packet::ConnAck(a)) => return Ok((io, buf, a.code)),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(plain(String::new())),
                Err(e) => return Err(plain(tls_error_text(&e))),
            }
        }
    };
    let (io, buf, code) = match tokio::time::timeout_at(deadline, setup).await {
        Err(_) => {
            on_event(LiteEvent::Error("connack timeout".into()));
            return End::Retry;
        }
        Ok(Err(e)) => {
            // Leerer Text: Gegenstelle hat ohne Fehler geschlossen (mqtt.js: nur `close`).
            if !e.text.is_empty() {
                if e.twice {
                    on_event(LiteEvent::Error(e.text.clone()));
                }
                on_event(LiteEvent::Error(e.text));
            }
            return End::Retry;
        }
        Ok(Ok(x)) => x,
    };
    if code != rumqttc::mqttbytes::v4::ConnectReturnCode::Success {
        on_event(LiteEvent::Error(dvhub_io::mqtt::refused_text(code)));
        return End::Stop;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    *lock(&inner.tx) = Some(tx);
    inner.connected.store(true, Ordering::SeqCst);
    on_event(LiteEvent::Connect);
    connected_loop(io, buf, rx, opts, on_event).await
}

async fn connected_loop(
    io: Box<dyn Io>,
    mut buf: BytesMut,
    mut rx: mpsc::UnboundedReceiver<Out>,
    opts: &LiteOptions,
    on_event: &LiteHandler,
) -> End {
    let (mut rd, mut wr) = tokio::io::split(io);
    // mqtt.js KeepaliveManager: Takt keepalive/2; 2. Takt → PINGREQ, 3. → Zeitüberschreitung; Empfang von
    // PINGRESP/SUBACK setzt zurück.
    let every = Duration::from_millis((u64::from(opts.keepalive_s) * 1000).div_ceil(2));
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    let mut counter = 0u32;
    let mut out = BytesMut::new();
    loop {
        tokio::select! {
            r = read_packet(&mut rd, &mut buf) => match r {
                Ok(Packet::Publish(p)) => on_event(LiteEvent::Message { topic: p.topic.clone(), payload: p.payload.to_vec(), retain: p.retain }),
                Ok(Packet::PingResp | Packet::SubAck(_) | Packet::UnsubAck(_) | Packet::PubAck(_) | Packet::PubComp(_) | Packet::PubRec(_)) => {
                    counter = 0;
                    tick.reset();
                }
                Ok(Packet::Disconnect) => return End::Retry,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return End::Retry,
                Err(e) => {
                    on_event(LiteEvent::Error(tls_error_text(&e)));
                    return End::Retry;
                }
            },
            m = rx.recv() => {
                let Some(Out::Packet(p)) = m else { return End::Stop };
                out.clear();
                if p.write(&mut out, MAX_PACKET).is_err() {
                    continue;
                }
                if let Err(e) = wr.write_all(&out).await {
                    on_event(LiteEvent::Error(stream_text(&e)));
                    return End::Retry;
                }
            }
            _ = tick.tick(), if opts.keepalive_s > 0 => {
                counter += 1;
                if counter == 2 {
                    out.clear();
                    if Packet::PingReq.write(&mut out, MAX_PACKET).is_ok() && wr.write_all(&out).await.is_err() {
                        return End::Retry;
                    }
                } else if counter > 2 {
                    on_event(LiteEvent::Error("Keepalive timeout".into()));
                    return End::Retry;
                }
            }
        }
    }
}

// --- Dienst ----------------------------------------------------------------------------------------------------

/// Anschluss-Traits liegen im Kern; Pfade hier bleiben.
pub use dvhub_core::ports::crosscheck::{CrossCheckConn, CrossCheckPeer, CrossCheckWire};

impl CrossCheckPeer for LiteClient {
    fn connected(&self) -> bool {
        LiteClient::connected(self)
    }
    fn subscribe(&self, topics: &[String]) {
        LiteClient::subscribe(self, topics);
    }
    fn publish(&self, topic: &str, payload: &[u8]) {
        LiteClient::publish(self, topic, payload);
    }
}

/// Sucht den Anschluss (`dvhub-watch` trägt ihn im Sicherheits-Dienst ein, evtl. erst nach diesem Dienst).
pub type WireFinder = Arc<dyn Fn() -> Option<Arc<dyn CrossCheckWire>> + Send + Sync>;

/// Dienst `mqttCrossCheck` (Node `server.js:3242` `mqttCrossCheck.start()` / `:3646` `stop()`): einmal beim Start
/// gemäß Config verbinden, Ereignisse an den Anschluss, Keepalive alle `keepaliveMs` nach der ersten Verbindung.
/// Aus/ohne Portal oder Broker: nichts (die Meldung `mqtt_crosscheck_unconfigured` gibt `dvhub-watch`).
#[derive(Default)]
pub struct MqttCrossCheckService {
    finder: Option<WireFinder>,
    state: Mutex<Option<(LiteClient, JoinHandle<()>)>>,
    starter: Mutex<Option<JoinHandle<()>>>,
}

impl MqttCrossCheckService {
    /// Ohne Anschluss (bis zum Kern-Port): startet, verbindet nicht.
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_wire(finder: WireFinder) -> Self {
        Self { finder: Some(finder), ..Self::default() }
    }
    /// Anschluss aus dem Kern-Port `ctx.ports.crosscheck_wire`: sobald der Wächter ihn
    /// eingetragen hat (`available()`), verbindet der Dienst gemäß Config.
    pub fn from_port(ctx: &Ctx) -> Self {
        let slot = ctx.ports.crosscheck_wire.clone();
        Self::with_wire(Arc::new(move || {
            let w = slot.get();
            w.available().then_some(w)
        }))
    }
    /// Läuft ein Client (für Tests/Status).
    pub fn client(&self) -> Option<LiteClient> {
        lock(&self.state).as_ref().map(|(c, _)| c.clone())
    }
}

/// Verbinden, wenn die Kreuzprobe eingeschaltet und vollständig eingestellt ist.
pub fn connect_crosscheck(ctx: &Ctx, wire: Arc<dyn CrossCheckWire>) -> Option<(LiteClient, JoinHandle<()>)> {
    let o = wire.conn(&ctx.config.effective())?;
    let opts = LiteOptions::crosscheck(&o.broker, &o.username, &o.password, o.reject_unauthorized);
    let client = LiteClient::idle();
    let first = Arc::new(tokio::sync::Notify::new());
    let (w, c2, f2) = (wire.clone(), client.clone(), first.clone());
    let on_event: LiteHandler = Arc::new(move |e| match e {
        LiteEvent::Connect => {
            w.on_connect(Arc::new(c2.clone()));
            f2.notify_one();
        }
        LiteEvent::Message { topic, payload, retain } => w.on_message(&topic, &payload, retain),
        LiteEvent::Error(t) => w.on_error(&t),
        LiteEvent::Close => {}
    });
    client.spawn(opts, on_event);
    let ka_ms = o.keepalive_ms.max(5000.0) as u64;
    let ka = tokio::spawn(async move {
        first.notified().await;
        let mut t = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_millis(ka_ms), Duration::from_millis(ka_ms));
        loop {
            t.tick().await;
            wire.keepalive();
        }
    });
    Some((client, ka))
}

#[async_trait::async_trait]
impl Service for MqttCrossCheckService {
    fn name(&self) -> &'static str {
        "mqttCrossCheck"
    }
    fn phase(&self) -> Phase {
        Phase::Services
    }
    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let Some(finder) = self.finder.clone() else { return Ok(()) };
        let me = self.clone();
        // Den Anschluss trägt `dvhub-watch` im Sicherheits-Dienst ein; ohne ihn (noch) nicht da: kurz warten, nicht blockieren.
        let t = tokio::spawn(async move {
            for _ in 0..600 {
                if let Some(w) = finder() {
                    if let Some(s) = connect_crosscheck(&ctx, w) {
                        *lock(&me.state) = Some(s);
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        *lock(&self.starter) = Some(t);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(t) = lock(&self.starter).take() {
            t.abort();
        }
        if let Some((c, ka)) = lock(&self.state).take() {
            ka.abort();
            c.end();
        }
    }
}
