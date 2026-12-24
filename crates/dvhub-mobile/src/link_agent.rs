//! Handy-Kopplung auf der Box – `services/mobile-link/agent.js` @84694cce.
//!
//! Zwei Wege zu gekoppelten Handys: das eingebettete Relay ([`crate::relay_core`]) am eigenen Webserver
//! (`/api/mobile-link/ws`, Heimnetz) und eine ausgehende Verbindung zum eingestellten Relay (Standard
//! `wss://relay.dvhub.de/v1/ws`) – nur solange ein Gerät gekoppelt ist oder gerade gekoppelt wird. Inhalte sind Ende
//! zu Ende verschlüsselt ([`crate::crypto`]).
//!
//! Persistenz `${DATA_DIR}/mobile-link.json` (0600, gleiche Form wie Node – Rückweg 1.0.x liest sie). Anfragen der
//! App gehen nach [`crate::permissions`] als Loopback an die eigene HTTP-Schnittstelle.
//!
//! Nebenläufigkeit: ein Zustand unter einer Sperre ([`Inner`]); Sockets, Zeitgeber und Loopback-Anfragen sind eigene
//! Aufgaben, die die Sperre nur kurz nehmen. Uhrzeit aus `ctx.clock` (Zeitstempel, Fristen der Kopplung), Takte aus
//! `tokio::time`.

use crate::crypto::{
    BoxHandshake, CryptoError, PairBox, PairCandidate, Session, Sign, Signer, b64u, from_b64u, issue_ticket, js_json, js_slice, key_id,
    pair_relay_token, pair_token_hash, random_array, relay_auth_data, seal_mailbox,
};
use crate::permissions::{Check, check_request, normalize_perms};
use crate::qr::{PairPayload, build_pair_payload, qr_svg};
use crate::relay_core::{ChanSock, Limits, Relay, RelayOptions, SockEvent};
use dvhub_core::durable::Flush;
use dvhub_core::{Ctx, Severity};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared, WeakShared};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub const SIDECAR_NAME: &str = "mobile-link.json";
/// Merkdatei je entferntem, noch nicht gespeichertem Handy.
const REVOKE_MARK: &str = "mobile-link.entfernt-";
const STORE_REPLACED: &str = "mobile_link_store_replaced";
const STORE_UNREADABLE: &str = "mobile_link_store_unreadable";
pub const DEFAULT_RELAY_URL: &str = "wss://relay.dvhub.de/v1/ws";
pub const LAN_WS_PATH: &str = "/api/mobile-link/ws";
pub const PAIRING_TTL_MS: i64 = 5 * 60_000;
pub const TICKET_TTL_SEC: i64 = 365 * 86_400;
pub const MAX_DEVICES: usize = 10;
const HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
const LIVE_MIN_MS: f64 = 1000.0;
const LIVE_DEFAULT_MS: f64 = 2000.0;
const LIVE_MAX_MS: f64 = 60_000.0;
const MAILBOX_LATEST_MS: u64 = 60_000;
const RECONCILE_MS: u64 = 30_000;
const EVENT_CHECK_MS: u64 = 10_000;
pub const MAX_RESPONSE_CHARS: usize = 900 * 1024;
const MAX_FRAME_CHARS: usize = 1024 * 1024 - 1024;
const MAX_REQUEST_BODY_CHARS: usize = 64 * 1024;
const MAX_PARALLEL_REQUESTS: usize = 4;
const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(20);
/// Lange Abrufe der Historie ([`take_wait`]): längste Wartezeit und wie viele je Handy zugleich laufen.
const MAX_WAIT_S: u64 = 120;
const MAX_LONG: usize = 2;
/// `retryAfterS` nach abgelaufener Wartezeit.
const RETRY_AFTER_S: u64 = 2;
/// `retryAfterS`, wenn ein neuerer langer Abruf den Platz brauchte.
const RETRY_DISPLACED_S: u64 = 10;
/// So lange rechnet ein Abruf nach Ablauf der Wartezeit weiter und hebt sein Ergebnis auf, bis die App wieder fragt.
const LONG_HOLD: Duration = Duration::from_secs(15);
/// Grenze eines langen Abrufs an der lokalen API; vorher enden ihn [`wait_for`] und [`long_fetch`].
const LONG_TIMEOUT: Duration = Duration::from_secs(3600);
const REQ_PER_DEVICE_PER_MIN: usize = 60;
const REQ_TOTAL_PER_MIN: usize = 240;
const EVENT_REFS_KEPT: usize = 128;
const EVENT_RETRY_PER_DEVICE: usize = 8;

// ── Adressen ─────────────────────────────────────────────────────────────────────────────────────────────────────

/// `isPrivateHost(h)`.
pub fn is_private_host(h: &str) -> bool {
    let host = h.to_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host == "localhost" || host == "::1" || host.ends_with(".local") {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4 {
        let nums: Vec<Option<u32>> = parts.iter().map(|p| if p.is_empty() { Some(0) } else { p.parse::<u32>().ok() }).collect();
        if nums.iter().all(|n| n.is_some_and(|n| n <= 255)) {
            let n: Vec<u32> = nums.into_iter().map(Option::unwrap_or_default).collect();
            if n[0] == 127 || n[0] == 10 || (n[0] == 172 && (16..=31).contains(&n[1])) || (n[0] == 192 && n[1] == 168) {
                return true;
            }
        }
    }
    let b = host.as_bytes();
    (b.len() >= 5 && b[0] == b'f' && (b[1] == b'c' || b[1] == b'd') && b[2].is_ascii_hexdigit() && b[3].is_ascii_hexdigit() && b[4] == b':')
        || host.starts_with("fe80:")
}

/// `normalizeRelayUrl(raw)` – wss-URL mit Pfad `/v1/ws`; `ws://` nur ins eigene Netz; `None` = ungültig.
pub fn normalize_relay_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let has_scheme = s.find("://").is_some_and(|i| i > 0 && s[..i].bytes().all(|c| c.is_ascii_alphabetic()));
    let s = if has_scheme { s.to_string() } else { format!("wss://{s}") };
    let mut u = reqwest::Url::parse(&s).ok()?;
    if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return None;
    }
    let scheme = match u.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        _ => return None,
    };
    // Url::set_scheme lehnt Wechsel zwischen „speziellen“ Schemata nicht ab; über Text neu bauen.
    if u.scheme() != scheme {
        let rest = &s[s.find("://")? + 3..];
        u = reqwest::Url::parse(&format!("{scheme}://{rest}")).ok()?;
        if u.fragment().is_some() {
            return None;
        }
    }
    let host = u.host_str()?.to_string();
    if scheme == "ws" && !is_private_host(&host) {
        return None;
    }
    if u.path() == "/" || u.path().is_empty() {
        u.set_path("/v1/ws");
    }
    u.set_query(None);
    Some(u.to_string())
}

/// `sanitizeLanHost(raw)` – nur `host[:port]`.
pub fn sanitize_lan_host(raw: Option<&str>) -> Option<String> {
    let s = raw.unwrap_or("").trim();
    if s.is_empty() || s.len() > 255 || !s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b':' | b'[' | b']')) {
        return None;
    }
    let u = reqwest::Url::parse(&format!("http://{s}")).ok()?;
    let host = u.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    })
}

fn default_network_hosts() -> Vec<String> {
    // Eigene IPv4-Adressen im Heimnetz: ohne Zusatz-Crate über den Routing-Trick (UDP-„connect“ sendet nichts).
    let mut out = Vec::new();
    for probe in ["192.168.0.1:9", "10.0.0.1:9", "172.16.0.1:9"] {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(addr) = sock.local_addr()
        {
            let ip = addr.ip().to_string();
            if is_private_host(&ip) && !ip.starts_with("127.") && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

// ── Sockets der Wege ─────────────────────────────────────────────────────────────────────────────────────────────

/// Ausgehende Rahmen eines Wegs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Text(String),
    Close(u16, String),
}

/// So viel darf auf einem Weg unterwegs sein; wer nicht liest, wird getrennt (Node `MAX_BUFFERED_BYTES`).
pub const MAX_BUFFERED_BYTES: usize = 8 * 1024 * 1024;

/// Sendeseite eines Wegs mit begrenztem Ausgang.
#[derive(Clone)]
pub struct OutTx {
    tx: UnboundedSender<Out>,
    buffered: Arc<AtomicUsize>,
    overflow: Arc<tokio::sync::Notify>,
}

/// Empfangsseite von [`OutTx`].
pub struct OutRx {
    rx: UnboundedReceiver<Out>,
    buffered: Arc<AtomicUsize>,
    overflow: Arc<tokio::sync::Notify>,
}

pub fn out_channel() -> (OutTx, OutRx) {
    let (tx, rx) = unbounded_channel::<Out>();
    let (buffered, overflow) = (Arc::new(AtomicUsize::new(0)), Arc::new(tokio::sync::Notify::new()));
    (OutTx { tx, buffered: buffered.clone(), overflow: overflow.clone() }, OutRx { rx, buffered, overflow })
}

impl OutTx {
    /// Ist mehr als [`MAX_BUFFERED_BYTES`] unabgeholt, wird verworfen und die Verbindung beendet.
    pub fn send(&self, o: Out) {
        if let Out::Text(t) = &o {
            if self.buffered.load(Ordering::SeqCst) > MAX_BUFFERED_BYTES {
                self.overflow.notify_one();
                return;
            }
            self.buffered.fetch_add(t.len(), Ordering::SeqCst);
        }
        let _ = self.tx.send(o);
    }
}

impl OutRx {
    pub async fn recv(&mut self) -> Option<Out> {
        self.rx.recv().await
    }
    /// `bytes` sind beim Transport angekommen.
    fn sent(&self, bytes: usize) {
        self.buffered.fetch_sub(bytes, Ordering::SeqCst);
    }
}

/// Geöffneter Socket eines Wegs: Senden über `tx`, Empfangen über `rx` (endet mit [`SockEvent::Closed`]).
pub struct LinkSock {
    pub tx: OutTx,
    pub rx: UnboundedReceiver<SockEvent>,
}

/// Verbindungsaufbau zum Relay (Node `defaultConnect`).
pub type Connect = Arc<dyn Fn(String) -> BoxFuture<'static, Result<LinkSock, String>> + Send + Sync>;

/// Loopback-Anfrage `(Methode, Pfad+Query, Körper, Gerät)` → `(Status, Körper)`.
pub type Loopback = Arc<dyn Fn(String, String, Option<String>, String) -> LoopbackReply + Send + Sync>;
type LoopbackReply = BoxFuture<'static, Result<(u16, Value), String>>;

/// Ping-Takt und Sendefrist des Fernwegs.
const WS_PING: Duration = Duration::from_millis(25_000);

/// WebSocket-Client (`ws` mit `handshakeTimeout 10 s`, `maxPayload 2 MiB`, Ping alle 25 s).
pub fn ws_connect() -> Connect {
    Arc::new(|url: String| {
        Box::pin(async move {
            use futures_util::{SinkExt, StreamExt};
            use tokio_tungstenite::tungstenite::Message;
            let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(2 * 1024 * 1024));
            let (ws, _) =
                tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async_with_config(url.as_str(), Some(cfg), false))
                    .await
                    .map_err(|_| "Opening handshake has timed out".to_string())?
                    .map_err(|e| e.to_string())?;
            let (mut sink, mut stream) = ws.split();
            let (tx, mut out_rx) = out_channel();
            let (ev_tx, rx) = unbounded_channel::<SockEvent>();
            let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let alive2 = alive.clone();
            let ev2 = ev_tx.clone();
            let overflow = out_rx.overflow.clone();
            let writer = async move {
                let mut ping = tokio::time::interval(WS_PING);
                ping.tick().await;
                loop {
                    tokio::select! {
                        o = out_rx.recv() => match o {
                            Some(Out::Text(t)) => {
                                let n = t.len();
                                // Nimmt das Relay nichts ab, läuft hier auch kein Ping: dieselbe Frist wie ohne Pong.
                                if !matches!(tokio::time::timeout(WS_PING, sink.send(Message::text(t))).await, Ok(Ok(()))) { break; }
                                out_rx.sent(n);
                            }
                            Some(Out::Close(code, reason)) => {
                                let _ = sink.send(Message::Close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame { code: code.into(), reason: reason.into() }))).await;
                                break;
                            }
                            None => break,
                        },
                        _ = ping.tick() => {
                            if !alive2.swap(false, std::sync::atomic::Ordering::SeqCst) { break; }
                            if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
                        }
                    }
                }
            };
            let reader = tokio::spawn(async move {
                while let Some(m) = stream.next().await {
                    match m {
                        Ok(Message::Text(t)) => {
                            alive.store(true, std::sync::atomic::Ordering::SeqCst);
                            let _ = ev_tx.send(SockEvent::Text(t.to_string()));
                        }
                        Ok(Message::Pong(_) | Message::Ping(_) | Message::Binary(_) | Message::Frame(_)) => {
                            alive.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        Ok(Message::Close(f)) => {
                            let (code, reason) = f.map_or((1005, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                            let _ = ev_tx.send(SockEvent::Closed { code, reason });
                            return;
                        }
                        Err(_) => break,
                    }
                }
                let _ = ev_tx.send(SockEvent::Closed { code: 1006, reason: String::new() });
            });
            tokio::spawn(async move {
                tokio::select! {
                    () = writer => {}
                    () = overflow.notified() => {}
                }
                // Beide Hälften schließen (Node `terminate()`), sonst hielte der Leser die Verbindung offen.
                reader.abort();
                let _ = ev2.send(SockEvent::Closed { code: 1006, reason: String::new() });
            });
            Ok(LinkSock { tx, rx })
        })
    })
}

/// `wait=<Sekunden>` aus einer Historie-Abfrage nehmen: So lange wartet die App auf eine Rechnung, die auf kleinen Geräten
/// länger dauert als [`LOOPBACK_TIMEOUT`]. Die lokale API sieht den Parameter nicht, sonst hielte `dvhub_core::heavy` die gleiche
/// Anfrage mit anderer Wartezeit (oder aus dem Browser) für eine neue.
fn take_wait(method: &str, path: &str) -> (String, Option<Duration>) {
    let Some((base, query)) = path.split_once('?').filter(|(base, _)| method == "GET" && base.starts_with("/api/history/")) else {
        return (path.to_string(), None);
    };
    let (wait, rest): (Vec<&str>, Vec<&str>) = query.split('&').partition(|p| p.starts_with("wait="));
    let wait = wait.first().and_then(|p| p["wait=".len()..].parse::<u64>().ok());
    let path = if rest.is_empty() { base.to_string() } else { format!("{base}?{}", rest.join("&")) };
    (path, wait.map(|s| Duration::from_secs(s.clamp(1, MAX_WAIT_S))))
}

/// Antwort auf einen langen Abruf, dessen Rechnung noch läuft: Die App fragt nach `retry_after_s` Sekunden wieder.
fn computing(retry_after_s: u64) -> (u16, Value) {
    (202, json!({ "ok": false, "error": "computing", "retryAfterS": retry_after_s }))
}

/// Laufender langer Abruf eines Handys. Er hält die Verbindung zur lokalen API offen, solange ihm jemand zuhört; danach bricht
/// die Rechnung ab wie bei einem geschlossenen Browser.
struct LongFetch {
    path: String,
    reply: WeakShared<LoopbackReply>,
    /// Fällt der Sender weg, bekommen alle Zuhörer 202, und die Rechnung bricht ab.
    _displace: oneshot::Sender<()>,
}

/// Langer Abruf für `path` (ohne `wait`): Läuft er schon, hört diese Anfrage ihm zu. Sonst beginnt er mit `start`; laufen dann mehr
/// als [`MAX_LONG`], weicht der älteste. Die App zeigt fast immer den neuesten Zeitraum und kann eine Anfrage nicht zurückrufen.
fn long_fetch(running: &mut Vec<LongFetch>, path: &str, start: impl FnOnce() -> LoopbackReply) -> Shared<LoopbackReply> {
    running.retain(|l| l.reply.upgrade().is_some());
    if let Some(reply) = running.iter().find(|l| l.path == path).and_then(|l| l.reply.upgrade()) {
        return reply;
    }
    let (fetch, (displace, displaced)) = (start(), oneshot::channel());
    let reply = async move {
        tokio::select! {
            biased;
            r = fetch => r,
            _ = displaced => Ok(computing(RETRY_DISPLACED_S)),
        }
    }
    .boxed()
    .shared();
    if running.len() >= MAX_LONG {
        running.remove(0);
    }
    running.extend(reply.downgrade().map(|weak| LongFetch { path: path.into(), reply: weak, _displace: displace }));
    reply
}

/// Höchstens `wait` auf einen langen Abruf warten.
async fn wait_for(reply: Shared<LoopbackReply>, wait: Duration) -> Result<(u16, Value), String> {
    if let Ok(r) = tokio::time::timeout(wait, reply.clone()).await {
        return r;
    }
    tokio::spawn(async move {
        let hold = async {
            let _ = reply.clone().await;
            std::future::pending::<()>().await;
        };
        let _ = tokio::time::timeout(LONG_HOLD, hold).await;
    });
    Ok(computing(RETRY_AFTER_S))
}

/// Loopback über HTTP an `127.0.0.1:<httpPort>` (Node `defaultLoopback`).
pub fn http_loopback(ctx: Ctx) -> Loopback {
    http_loopback_with(ctx, LOOPBACK_TIMEOUT)
}

/// Wie [`http_loopback`]; `limit` gilt für Anfragen ohne `wait`.
pub fn http_loopback_with(ctx: Ctx, limit: Duration) -> Loopback {
    Arc::new(move |method: String, path: String, body: Option<String>, dev_id: String| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let (path, wait) = take_wait(&method, &path);
            let cfg = ctx.config.effective();
            let port = cfg.get("httpPort").and_then(Value::as_f64).filter(|p| *p > 0.0).map_or(80, |p| p as u16);
            let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
            let mut rb = ctx.http.lan(m, &format!("http://127.0.0.1:{port}{path}")).map_err(|e| e.to_string())?;
            rb = rb
                .timeout(if wait.is_some() { LONG_TIMEOUT } else { limit })
                .header("accept", "application/json")
                .header("x-dvhub-client", "mobile-link")
                .header("user-agent", "DVhub-Handy-App");
            if !dev_id.is_empty() {
                rb = rb.header("x-session-id", format!("mobile-link:{dev_id}"));
            }
            if let Some(h) =
                cfg.get("allowedHosts").and_then(Value::as_array).and_then(|a| a.iter().find(|x| dvhub_config::js::truthy(Some(x))))
            {
                rb = rb.header("host", dvhub_config::js::to_js_string(Some(h)));
            }
            if let Some(b) = body {
                rb = rb.header("content-type", "application/json").body(b);
            }
            let res = rb.send().await.map_err(|e| if e.is_timeout() { "loopback_timeout".to_string() } else { e.to_string() })?;
            let status = res.status().as_u16();
            let is_json = res.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("json"));
            let bytes = res.bytes().await.map_err(|e| e.to_string())?;
            if bytes.len() > MAX_RESPONSE_CHARS * 2 {
                return Err("response_too_large".into());
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let body = if is_json { serde_json::from_str(&text).unwrap_or(Value::String(text)) } else { Value::String(text) };
            Ok((status, body))
        })
    })
}

// ── Zustand ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// Abhängigkeiten (Node `deps`).
#[derive(Clone)]
pub struct Deps {
    pub data_dir: PathBuf,
    pub connect: Connect,
    pub loopback: Loopback,
    pub network_hosts: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub build_status: Arc<dyn Fn() -> Value + Send + Sync>,
    pub version: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

impl Deps {
    /// Standard aus dem Kontext (Datenordner, WebSocket-Client, HTTP-Loopback, kompakter Status).
    pub fn from_ctx(ctx: &Ctx) -> Self {
        let c2 = ctx.clone();
        Self {
            data_dir: ctx.paths.data_dir.clone(),
            connect: ws_connect(),
            loopback: http_loopback(ctx.clone()),
            network_hosts: Arc::new(default_network_hosts),
            build_status: Arc::new(move || crate::compact_status::from_ctx(&c2, &crate::compact_status::Extras::from_ctx(&c2))),
            version: {
                let c3 = ctx.clone();
                Arc::new(move || crate::compact_status::Extras::from_ctx(&c3).version)
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkKind {
    Lan,
    Remote,
}

impl LinkKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Remote => "remote",
        }
    }
}

struct LinkRec {
    lgen: u64,
    online: bool,
    state: &'static str,
    last_error: Option<String>,
    since: Option<String>,
    tx: Option<OutTx>,
    retry_q: Vec<(String, VecDeque<(u64, String)>)>,
    sent_refs: VecDeque<(String, (String, String, u64))>,
    next_ref: u64,
    next_seq: u64,
    peers: HashMap<String, u64>,
    task: Option<JoinHandle<()>>,
    backoff_reset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Hs1,
    Hs3,
    P1,
    P3,
    PairWait,
    Ready,
}

struct Peer {
    link: LinkKind,
    lgen: u64,
    cid: String,
    role: &'static str,
    dev_id: Option<String>,
    dev_hint: Option<String>,
    closed: bool,
    session: Option<Session>,
    hs: Option<BoxHandshake>,
    pair_box: Option<PairBox>,
    stage: Stage,
    live: Option<JoinHandle<()>>,
    timeout: Option<JoinHandle<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PairStatus {
    Waiting,
    Consumed,
    Scanned,
    Approved,
}

impl PairStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Consumed => "consumed",
            Self::Scanned => "scanned",
            Self::Approved => "approved",
        }
    }
}

struct Pairing {
    secret: Vec<u8>,
    token_hash: String,
    exp: i64,
    status: PairStatus,
    candidate: Option<PairCandidate>,
    peer: Option<u64>,
    approve_token: String,
}

enum DiskHash {
    Missing,
    Unreadable,
    Text(String),
}

struct Loaded {
    store: Option<Value>,
    signer: Option<Signer>,
    error: Option<String>,
    hash: DiskHash,
}

#[derive(Default)]
struct Inner {
    store: Option<Value>,
    signer: Option<Signer>,
    store_error: Option<String>,
    store_loaded: bool,
    disk_hash: Option<String>,
    pairing: Option<Pairing>,
    lan_relay: Option<Arc<Relay>>,
    links: HashMap<LinkKind, LinkRec>,
    remote_url: Option<String>,
    announced_relay: Option<Option<String>>,
    peers: HashMap<u64, Peer>,
    next_peer: u64,
    next_gen: u64,
    started: bool,
    timers: Vec<JoinHandle<()>>,
    save_pending: bool,
    inflight: HashMap<String, usize>,
    /// Lange Abrufe je Handy, ältester zuerst.
    long: HashMap<String, Vec<LongFetch>>,
    req_log: HashMap<String, Vec<i64>>,
    req_all: VecDeque<i64>,
    peer_error_at: i64,
    peer_errors_suppressed: u64,
    last_event_key: Option<String>,
    /// Entfernte Handys, deren Entfernen noch nicht gespeichert ist: überall wie nicht vorhanden (O2-2).
    revoked: BTreeSet<String>,
    /// Entzogene Rechte sind noch nicht gespeichert.
    dirty: bool,
    retry_running: bool,
}

/// Die Handy-Kopplung (`createMobileLink`).
pub struct MobileLink {
    ctx: Ctx,
    deps: Deps,
    inner: Mutex<Inner>,
    me: Weak<MobileLink>,
}

fn now_iso(ms: i64) -> String {
    crate::jsdate::iso(ms)
}

fn enc(obj: &Value) -> String {
    b64u(js_json(obj).as_bytes())
}

fn dec(d: &str) -> Result<Value, CryptoError> {
    let b = from_b64u(d, None)?;
    crate::crypto::parse_json(&b)
}

fn digest(text: &str) -> String {
    hex_lower(&crate::crypto::sha256(text.as_bytes()))
}

fn hex_lower(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn valid_device(d: &Value) -> bool {
    let (Some(id), Some(_)) = (d.get("id").and_then(Value::as_str), d.get("perms").and_then(Value::as_array)) else { return false };
    let Ok(pub_raw) = crate::crypto::from_b64u_val(d.get("pub"), Some(65)) else { return false };
    key_id(&pub_raw) == id && crate::crypto::from_b64u_val(d.get("mk"), Some(32)).is_ok()
}

/// Einstellungen (`settings()`).
#[derive(Debug, Clone)]
pub struct Settings {
    pub enabled: bool,
    pub use_relay: bool,
    pub relay_url: Option<String>,
    pub relay_url_raw: String,
    pub name: String,
}

/// Node-Fehler `e.message` (für Routen-Status).
pub type LinkError = String;

impl MobileLink {
    pub fn new(ctx: Ctx, deps: Deps) -> Arc<Self> {
        Arc::new_cyclic(|me| Self { ctx, deps, inner: Mutex::new(Inner { next_peer: 1, next_gen: 1, ..Inner::default() }), me: me.clone() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        dvhub_core::disk::lock(&self.inner)
    }

    fn now(&self) -> i64 {
        self.ctx.clock.now_ms()
    }

    fn log(&self, ev: &str, details: Value) {
        self.ctx.events.push(ev, details, infer_severity(ev));
    }

    fn sidecar_path(&self) -> PathBuf {
        self.deps.data_dir.join(SIDECAR_NAME)
    }

    // ── Sidecar ──────────────────────────────────────────────────────────────────────────────────────────────────

    fn load_store(&self) -> Loaded {
        let text = dvhub_core::durable::read(&self.sidecar_path())
            .and_then(|b| String::from_utf8(b).map_err(|_| std::io::ErrorKind::InvalidData.into()));
        let text = match text {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Loaded { store: None, signer: None, error: None, hash: DiskHash::Missing };
            }
            Err(e) => {
                let code = match e.kind() {
                    std::io::ErrorKind::PermissionDenied => "EACCES".to_string(),
                    std::io::ErrorKind::InvalidData => "EINVAL".to_string(),
                    _ => e.raw_os_error().map_or_else(|| e.to_string(), |c| format!("E{c}")),
                };
                return Loaded { store: None, signer: None, error: Some(format!("sidecar_unreadable:{code}")), hash: DiskHash::Unreadable };
            }
        };
        let hash = DiskHash::Text(digest(&text));
        if let Ok(o) = serde_json::from_str::<Value>(&text)
            && o.get("v").and_then(Value::as_f64) == Some(1.0)
            && let Some(pem) = o.get("boxKey").and_then(Value::as_str)
            && o.get("devices").and_then(Value::as_array).is_some_and(|d| d.iter().all(valid_device))
            && let Ok(signer) = Signer::from_pem(pem)
        {
            return Loaded { store: Some(o), signer: Some(signer), error: None, hash };
        }
        Loaded { store: None, signer: None, error: Some("sidecar_corrupt".into()), hash }
    }

    fn apply_loaded(&self, st: &mut Inner, r: Loaded) {
        st.store = r.store;
        st.signer = r.signer;
        st.store_error = r.error;
        st.disk_hash = match r.hash {
            DiskHash::Text(h) => Some(h),
            _ => None,
        };
        if let Some(e) = &st.store_error {
            self.log("mobile_link_store_error", json!({ "error": e, "path": self.sidecar_path().to_string_lossy() }));
        }
    }

    fn ensure_loaded(&self, st: &mut Inner) {
        if st.store_loaded {
            return;
        }
        st.store_loaded = true;
        let r = self.load_store();
        self.apply_loaded(st, r);
        // Vor dem Neustart entfernt, aber nicht gespeichert: weiter sperren und jetzt nachholen.
        st.revoked.extend(self.revoke_marks());
        if !st.revoked.is_empty() && st.store.is_some() && self.save_store(st).is_err() {
            self.retry_save(st);
        }
    }

    // ── Ausstehende Entfernungen ─────────────────────────────────────────────────────────────────────────────────
    // Lässt sich die Kopplungsdatei nicht schreiben (Datenträger voll), hält eine leere Merkdatei je Handy die Sperre über
    // einen Neustart: Sie braucht keinen freien Block, nur einen Verzeichniseintrag.

    fn revoke_mark(&self, id: &str) -> Option<PathBuf> {
        let ok = (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        ok.then(|| self.deps.data_dir.join(format!("{REVOKE_MARK}{id}")))
    }

    fn revoke_marks(&self) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(&self.deps.data_dir) else { return Vec::new() };
        dir.flatten().filter_map(|e| e.file_name().to_str()?.strip_prefix(REVOKE_MARK).map(str::to_string)).collect()
    }

    /// Speichern im Hintergrund wiederholen, bis nichts mehr aussteht.
    fn retry_save(&self, st: &mut Inner) {
        if st.retry_running {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        st.retry_running = true;
        let w = self.me.clone();
        rt.spawn(async move {
            let mut wait = 5;
            loop {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                wait = (wait * 2).min(300);
                let Some(ml) = w.upgrade() else { return };
                let mut st = ml.lock();
                if (st.revoked.is_empty() && !st.dirty) || ml.save_twice(&mut st).is_ok() {
                    st.retry_running = false;
                    return;
                }
            }
        });
    }

    /// Wurde die Datei inzwischen ersetzt, übernimmt `save_store` erst deren Stand; der zweite Versuch schreibt ihn ohne die
    /// entfernten Handys.
    fn save_twice(&self, st: &mut Inner) -> Result<(), LinkError> {
        match self.save_store(st) {
            Err(e) if e == STORE_REPLACED => self.save_store(st),
            r => r,
        }
    }

    fn close_device(&self, st: &mut Inner, id: &str, reason: &str) {
        let peers: Vec<u64> = st
            .peers
            .iter()
            .filter(|(_, p)| p.stage == Stage::Ready && !p.closed && p.dev_id.as_deref() == Some(id))
            .map(|(k, _)| *k)
            .collect();
        for p in peers {
            self.peer_close(st, p, reason);
        }
    }

    fn adopt_if_changed(&self, st: &mut Inner) -> bool {
        if !st.store_loaded {
            return false;
        }
        let r = self.load_store();
        match &r.hash {
            DiskHash::Missing => return false,
            DiskHash::Text(h) if Some(h) == st.disk_hash.as_ref() => return false,
            _ => {}
        }
        let before = st.signer.as_ref().map(|s| s.id.clone());
        self.apply_loaded(st, r);
        self.log("mobile_link_store_reloaded", json!({ "box": st.signer.as_ref().map(|s| s.id.clone()), "previous": before }));
        let ids: Vec<u64> = st.peers.iter().filter(|(_, p)| p.stage == Stage::Ready && !p.closed).map(|(k, _)| *k).collect();
        for id in ids {
            self.peer_close(st, id, "store_reloaded");
        }
        self.stop_link(st, LinkKind::Lan);
        if let Some(r) = st.lan_relay.take() {
            r.close();
        }
        self.stop_link(st, LinkKind::Remote);
        st.remote_url = None;
        st.pairing = None;
        true
    }

    fn save_store(&self, st: &mut Inner) -> Result<(), LinkError> {
        if self.adopt_if_changed(st) {
            return Err(STORE_REPLACED.into());
        }
        // Nichts Gültiges geladen: Die Datei bleibt, wie sie ist (beschädigt oder von einer neueren Version).
        if st.store.is_none() || st.store_error.is_some() {
            return Err(STORE_UNREADABLE.into());
        }
        let devs = self.devices(st);
        Self::set_devices(st, devs);
        let p = self.sidecar_path();
        let text = dvhub_config::js::stringify_pretty(st.store.as_ref().unwrap_or(&Value::Null));
        // Unter der Sperre, durch die auch der Not-Halt aus der App muss: höchstens kurz warten.
        dvhub_core::durable::replace(&p, text.clone().into_bytes(), true, Flush::File).map_err(|e| e.to_string())?;
        st.disk_hash = Some(digest(&text));
        st.dirty = false;
        for id in std::mem::take(&mut st.revoked) {
            if let Some(m) = self.revoke_mark(&id) {
                dvhub_core::durable::later(&m, None, true, Flush::File, |_| ());
            }
            self.log("mobile_link_device_removal_saved", json!({ "dev": id }));
        }
        Ok(())
    }

    fn ensure_identity(&self, st: &mut Inner) -> Result<Signer, LinkError> {
        self.ensure_loaded(st);
        if st.signer.is_none() {
            self.adopt_if_changed(st);
        }
        if st.store_error.is_some() {
            return Err(STORE_UNREADABLE.into());
        }
        if let Some(s) = &st.signer {
            return Ok(s.clone());
        }
        let s = Signer::generate();
        st.signer = Some(s.clone());
        st.store = Some(json!({ "v": 1, "boxKey": s.export_pem(), "devices": [] }));
        self.save_store(st)?;
        self.log("mobile_link_identity_created", json!({ "box": s.id }));
        Ok(s)
    }

    fn devices(&self, st: &mut Inner) -> Vec<Value> {
        self.ensure_loaded(st);
        let all = st.store.as_ref().and_then(|s| s.get("devices")).and_then(Value::as_array);
        let gone = |d: &Value| d.get("id").and_then(Value::as_str).is_some_and(|id| st.revoked.contains(id));
        all.map(|a| a.iter().filter(|d| !gone(d)).cloned().collect()).unwrap_or_default()
    }

    fn device_ids(&self, st: &mut Inner) -> Vec<String> {
        self.devices(st).iter().filter_map(|d| d.get("id").and_then(Value::as_str).map(str::to_string)).collect()
    }

    fn find_device(&self, st: &mut Inner, id: &str) -> Option<Value> {
        self.devices(st).into_iter().find(|d| d.get("id").and_then(Value::as_str) == Some(id))
    }

    fn device_mut<'a>(st: &'a mut Inner, id: &str) -> Option<&'a mut Map<String, Value>> {
        st.store
            .as_mut()?
            .get_mut("devices")?
            .as_array_mut()?
            .iter_mut()
            .find(|d| d.get("id").and_then(Value::as_str) == Some(id))?
            .as_object_mut()
    }

    fn set_devices(st: &mut Inner, devs: Vec<Value>) {
        if let Some(Value::Object(o)) = st.store.as_mut() {
            o.insert("devices".into(), Value::Array(devs));
        }
    }

    // ── Einstellungen ────────────────────────────────────────────────────────────────────────────────────────────

    pub fn settings(&self) -> Settings {
        let err = self.lock().store_error.is_some();
        self.settings_with(err)
    }

    fn settings_with(&self, store_error: bool) -> Settings {
        let cfg = self.ctx.config.effective();
        let c = cfg.get("mobileLink").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!({}));
        let relay_raw = match c.get("relayUrl") {
            None | Some(Value::Null) => DEFAULT_RELAY_URL.to_string(),
            Some(v) => dvhub_config::js::to_js_string(Some(v)),
        };
        let name = c
            .get("name")
            .filter(|v| dvhub_config::js::truthy(Some(v)))
            .map_or_else(|| "DVhub".to_string(), |v| dvhub_config::js::to_js_string(Some(v)));
        Settings {
            enabled: c.get("enabled") == Some(&Value::Bool(true)) && !store_error,
            use_relay: c.get("useRelay") != Some(&Value::Bool(false)),
            relay_url: normalize_relay_url(&relay_raw),
            relay_url_raw: relay_raw,
            name: js_slice(&name, 40),
        }
    }

    fn st_settings(&self, st: &Inner) -> Settings {
        self.settings_with(st.store_error.is_some())
    }

    pub fn is_enabled(&self) -> bool {
        self.settings().enabled
    }

    // ── Kopplung ─────────────────────────────────────────────────────────────────────────────────────────────────

    fn pairing_active(&self, st: &mut Inner) -> bool {
        let now = self.now();
        if st.pairing.as_ref().is_some_and(|p| p.exp <= now && p.status != PairStatus::Approved) {
            if let Some(peer) = st.pairing.as_ref().and_then(|p| p.peer) {
                self.peer_close(st, peer, "pairing_expired");
            }
            st.pairing = None;
            self.broadcast_pair_state(st);
        }
        st.pairing.as_ref().is_some_and(|p| matches!(p.status, PairStatus::Waiting | PairStatus::Consumed | PairStatus::Scanned))
    }

    /// `startPairing({ lanHost })` → Status + `qr`, `qrSvg`, `approveToken` (nur hier, nie im Status).
    pub fn start_pairing(&self, lan_host: Option<&str>) -> Result<Value, LinkError> {
        let mut st = self.lock();
        let s = self.st_settings(&st);
        if !s.enabled {
            return Err("mobile_link_disabled".into());
        }
        if self.devices(&mut st).len() >= MAX_DEVICES {
            return Err("too_many_devices".into());
        }
        let bx = self.ensure_identity(&mut st)?;
        if let Some(old) = st.pairing.as_ref().and_then(|p| p.peer) {
            self.peer_close(&mut st, old, "pairing_replaced");
        }
        let secret: [u8; 32] = random_array();
        let exp = self.now() + PAIRING_TTL_MS;
        let port = self.ctx.config.effective().get("httpPort").and_then(Value::as_f64).filter(|p| *p != 0.0).map_or(80, |p| p as i64);
        let mut hosts: Vec<String> = Vec::new();
        if let Some(h) = sanitize_lan_host(lan_host) {
            let l = h.to_lowercase();
            if !(l.starts_with("localhost") || l.starts_with("127.") || l.starts_with("[::1]")) {
                hosts.push(h);
            }
        }
        for ip in (self.deps.network_hosts)() {
            let h = if port == 80 { ip } else { format!("{ip}:{port}") };
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
        hosts.truncate(2);
        let relay = if s.use_relay { s.relay_url.clone() } else { None };
        let qr = build_pair_payload(&PairPayload {
            box_public_raw: bx.public_raw(),
            secret: &secret,
            name: &s.name,
            lan: &hosts,
            relay: relay.as_deref(),
            exp_sec: exp.div_euclid(1000),
        });
        let approve_token = b64u(&random_array::<18>());
        st.pairing = Some(Pairing {
            secret: secret.to_vec(),
            token_hash: pair_token_hash(&pair_relay_token(&secret)),
            exp,
            status: PairStatus::Waiting,
            candidate: None,
            peer: None,
            approve_token: approve_token.clone(),
        });
        self.log("mobile_link_pairing_started", json!({ "lan": hosts.len(), "relay": relay.is_some() }));
        self.reconcile_locked(&mut st)?;
        self.broadcast_pair_state(&mut st);
        let mut out = self.pairing_status(&mut st).unwrap_or(json!({}));
        if let Some(o) = out.as_object_mut() {
            o.insert("qr".into(), json!(qr));
            o.insert("qrSvg".into(), json!(qr_svg(&qr)));
            o.insert("approveToken".into(), json!(approve_token));
        }
        Ok(out)
    }

    fn pairing_status(&self, st: &mut Inner) -> Option<Value> {
        self.pairing_active(st);
        let p = st.pairing.as_ref()?;
        Some(json!({
            "status": p.status.as_str(),
            "expiresAt": now_iso(p.exp),
            "candidate": p.candidate.as_ref().map_or(Value::Null, |c| json!({ "id": c.dev_id, "name": c.name, "model": c.model, "code": c.code })),
        }))
    }

    /// `cancelPairing()`.
    pub fn cancel_pairing(&self) -> Value {
        let mut st = self.lock();
        let Some(p) = st.pairing.as_ref() else { return json!({ "ok": true }) };
        if let Some(peer) = p.peer {
            self.peer_send(&mut st, peer, &json!({ "t": "p_denied" }));
            self.peer_close(&mut st, peer, "pairing_cancelled");
        }
        st.pairing = None;
        self.broadcast_pair_state(&mut st);
        let _ = self.reconcile_locked(&mut st);
        json!({ "ok": true })
    }

    /// `approvePairing({ perms, name, approveToken })`.
    pub fn approve_pairing(&self, perms: Option<&Value>, name: Option<&Value>, approve_token: Option<&Value>) -> Result<Value, LinkError> {
        let mut st = self.lock();
        let active = self.pairing_active(&mut st);
        let ok =
            active && st.pairing.as_ref().is_some_and(|p| p.status == PairStatus::Scanned && p.candidate.is_some() && p.peer.is_some());
        if !ok {
            return Err("no_pairing_to_approve".into());
        }
        let given = match approve_token {
            None | Some(Value::Null) => String::new(),
            Some(v) => dvhub_config::js::to_js_string(Some(v)),
        };
        let want = st.pairing.as_ref().map(|p| p.approve_token.clone()).unwrap_or_default();
        if given.len() != want.len() || given.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
            return Err("approve_token_invalid".into());
        }
        if self.devices(&mut st).len() >= MAX_DEVICES {
            return Err("too_many_devices".into());
        }
        let (c, peer) = {
            let p = st.pairing.as_ref().expect("pairing");
            (p.candidate.clone().expect("candidate"), p.peer.expect("peer"))
        };
        let perms = normalize_perms(perms.or(Some(&json!(["read"]))));
        let mailbox_key: [u8; 32] = random_array();
        let nm = name
            .filter(|v| dvhub_config::js::truthy(Some(v)))
            .map(|v| dvhub_config::js::to_js_string(Some(v)))
            .or_else(|| (!c.name.is_empty()).then(|| c.name.clone()))
            .unwrap_or_else(|| "Handy".into());
        let dev = json!({
            "id": c.dev_id, "pub": b64u(&c.dev_pub), "name": js_slice(&nm, 64), "model": c.model, "perms": perms,
            "mk": b64u(&mailbox_key), "createdAt": now_iso(self.now()), "lastSeenAt": null,
        });
        // Gilt erst, wenn es gespeichert ist (QUER-07); eine noch ausstehende Entfernung desselben Handys ist damit überholt.
        let before = self.devices(&mut st);
        let was_revoked = st.revoked.remove(&c.dev_id);
        let mut devs: Vec<Value> =
            self.devices(&mut st).into_iter().filter(|d| d.get("id").and_then(Value::as_str) != Some(&c.dev_id)).collect();
        devs.push(dev.clone());
        Self::set_devices(&mut st, devs);
        if let Err(e) = self.save_store(&mut st) {
            if e != STORE_REPLACED {
                Self::set_devices(&mut st, before);
            }
            if was_revoked {
                st.revoked.insert(c.dev_id);
            }
            return Err(e);
        }
        if was_revoked && let Some(m) = self.revoke_mark(&c.dev_id) {
            dvhub_core::durable::later(&m, None, true, Flush::File, |_| ());
        }
        let s = self.st_settings(&st);
        let signer = st.signer.clone().ok_or("mobile_link_store_unreadable")?;
        let ticket = issue_ticket(&signer, &c.dev_id, self.now().div_euclid(1000) + TICKET_TTL_SEC);
        self.peer_send(
            &mut st,
            peer,
            &json!({
                "t": "p_ok", "dev": c.dev_id, "name": dev["name"], "perms": dev["perms"], "box": { "id": signer.id, "name": s.name },
                "ticket": ticket, "mailboxKey": dev["mk"], "relay": if s.use_relay { json!(s.relay_url) } else { Value::Null },
            }),
        );
        let w = self.me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some(ml) = w.upgrade() {
                let mut st = ml.lock();
                ml.peer_close(&mut st, peer, "paired");
            }
        });
        if let Some(p) = st.pairing.as_mut() {
            p.status = PairStatus::Approved;
        }
        self.log("mobile_link_paired", json!({ "dev": dev["id"], "name": dev["name"], "model": dev["model"], "perms": dev["perms"] }));
        st.pairing = None;
        self.broadcast_allow(&mut st);
        let _ = self.reconcile_locked(&mut st);
        let pd = self.public_device(&st, &dev);
        Ok(json!({ "ok": true, "device": pd }))
    }

    /// `removeDevice(id)`. Das Entfernen gilt sofort, auch wenn es sich nicht speichern lässt (O2-2): Die Sitzung endet, ein
    /// neuer Aufbau scheitert, das Speichern wird wiederholt. `saved: false` sagt der Oberfläche, dass es noch aussteht.
    pub fn remove_device(&self, id: &str) -> Result<Value, LinkError> {
        let mut st = self.lock();
        let dev = self.find_device(&mut st, id);
        if dev.is_none() && !st.revoked.contains(id) {
            return Err("device_not_found".into());
        }
        st.revoked.insert(id.to_string());
        self.close_device(&mut st, id, "device_removed");
        for kind in [LinkKind::Lan, LinkKind::Remote] {
            if let Some(l) = st.links.get_mut(&kind).filter(|l| l.online) {
                l.retry_q.retain(|(d, _)| d != id);
            }
            self.link_send(&st, kind, &json!({ "t": "mbox_clear", "dev": id }));
        }
        self.broadcast_allow(&mut st);
        if let Some(d) = &dev {
            self.log("mobile_link_device_removed", json!({ "dev": id, "name": d.get("name") }));
        }
        let saved = self.save_twice(&mut st);
        let mut out = json!({ "ok": true, "saved": saved.is_ok() });
        if let Err(e) = saved {
            let marked = self.revoke_mark(id).is_some_and(|m| dvhub_core::durable::replace(&m, Vec::new(), true, Flush::File).is_ok());
            self.log("mobile_link_device_removal_save_failed", json!({ "dev": id, "error": e, "survivesRestart": marked }));
            out["survivesRestart"] = json!(marked);
            out["detail"] = json!(if st.store_error.is_some() && marked {
                "Das Handy ist getrennt und gesperrt, auch nach einem Neustart. Die Datei mit den gekoppelten Handys (mobile-link.json) ist nicht lesbar; DVhub lässt sie unverändert. Bis sie wiederhergestellt ist, kann sich kein Handy verbinden."
            } else if marked {
                "Das Handy ist getrennt und gesperrt, auch nach einem Neustart. Gespeichert ist das noch nicht (Datenträger voll oder schreibgeschützt?); DVhub versucht es weiter."
            } else {
                "Das Handy ist getrennt und gesperrt, aber nur bis zum nächsten Neustart: DVhub kann nichts speichern (Datenträger voll oder schreibgeschützt?) und versucht es weiter. Bitte Speicherplatz prüfen."
            });
            self.retry_save(&mut st);
        }
        let _ = self.reconcile_locked(&mut st);
        Ok(out)
    }

    /// `updateDevice(id, { name, perms })`.
    pub fn update_device(&self, id: &str, name: Option<&Value>, perms: Option<&Value>) -> Result<Value, LinkError> {
        let mut st = self.lock();
        let Some(old) = self.find_device(&mut st, id) else { return Err("device_not_found".into()) };
        if let Some(d) = Self::device_mut(&mut st, id) {
            if let Some(n) = name.and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) {
                d.insert("name".into(), json!(js_slice(n, 64)));
            }
            if perms.is_some_and(Value::is_array) {
                d.insert("perms".into(), json!(normalize_perms(perms)));
            }
        }
        if let Err(e) = self.save_store(&mut st) {
            // Erteilte Rechte gelten erst nach dem Speichern, entzogene sofort (QUER-07).
            let had = normalize_perms(old.get("perms"));
            let want = if perms.is_some_and(Value::is_array) { normalize_perms(perms) } else { had.clone() };
            let keep: Vec<String> = had.iter().filter(|p| want.contains(p)).cloned().collect();
            let less = keep.len() < had.len();
            if let Some(d) = Self::device_mut(&mut st, id) {
                if e != STORE_REPLACED {
                    d.insert("name".into(), old.get("name").cloned().unwrap_or(Value::Null));
                    d.insert("perms".into(), json!(keep));
                } else if less {
                    let now: Vec<String> = normalize_perms(d.get("perms")).into_iter().filter(|p| want.contains(p)).collect();
                    d.insert("perms".into(), json!(now));
                }
            }
            if less {
                st.dirty = true;
                self.close_device(&mut st, id, "device_updated");
                self.retry_save(&mut st);
            }
            return Err(e);
        }
        self.close_device(&mut st, id, "device_updated");
        let dev = self.find_device(&mut st, id).unwrap_or(Value::Null);
        Ok(json!({ "ok": true, "device": self.public_device(&st, &dev) }))
    }

    fn public_device(&self, st: &Inner, d: &Value) -> Value {
        let id = d.get("id").and_then(Value::as_str);
        let online = st.peers.values().any(|p| p.stage == Stage::Ready && !p.closed && p.dev_id.as_deref() == id);
        let g = |k: &str| d.get(k).cloned().unwrap_or(Value::Null);
        json!({ "id": g("id"), "name": g("name"), "model": g("model"), "perms": g("perms"), "createdAt": g("createdAt"), "lastSeenAt": g("lastSeenAt"), "online": online })
    }

    // ── Wege ─────────────────────────────────────────────────────────────────────────────────────────────────────

    fn online_links(st: &Inner) -> Vec<LinkKind> {
        [LinkKind::Lan, LinkKind::Remote].into_iter().filter(|k| st.links.get(k).is_some_and(|l| l.online)).collect()
    }

    fn link_send(&self, st: &Inner, kind: LinkKind, obj: &Value) {
        if let Some(l) = st.links.get(&kind).filter(|l| l.online)
            && let Some(tx) = &l.tx
        {
            tx.send(Out::Text(js_json(obj)));
        }
    }

    fn broadcast_allow(&self, st: &mut Inner) {
        let ids = self.device_ids(st);
        for k in Self::online_links(st) {
            self.link_send(st, k, &json!({ "t": "allow", "devs": ids }));
        }
    }

    fn sync_pairing(&self, st: &mut Inner, kind: LinkKind) {
        if !st.links.get(&kind).is_some_and(|l| l.online) {
            return;
        }
        let open = self.pairing_active(st) && st.pairing.as_ref().is_some_and(|p| p.status == PairStatus::Waiting);
        let msg = match st.pairing.as_ref().filter(|_| open) {
            Some(p) => json!({ "t": "pair_open", "h": p.token_hash, "ttlMs": (p.exp - self.now()).max(1) }),
            None => json!({ "t": "pair_close" }),
        };
        self.link_send(st, kind, &msg);
    }

    fn broadcast_pair_state(&self, st: &mut Inner) {
        for k in Self::online_links(st) {
            self.sync_pairing(st, k);
        }
    }

    fn put_event(&self, st: &mut Inner, kind: LinkKind, dev: &str, d: String, seq: Option<u64>) {
        let Some(l) = st.links.get_mut(&kind) else { return };
        let seq = seq.unwrap_or_else(|| {
            let s = l.next_seq;
            l.next_seq += 1;
            s
        });
        if l.retry_q.iter().any(|(x, _)| x == dev) {
            Self::requeue_event(l, dev, d, seq);
            return;
        }
        let r = format!("e{}", l.next_ref);
        l.next_ref += 1;
        l.sent_refs.push_back((r.clone(), (dev.to_string(), d.clone(), seq)));
        if l.sent_refs.len() > EVENT_REFS_KEPT {
            l.sent_refs.pop_front();
        }
        self.link_send(st, kind, &json!({ "t": "mbox_put", "dev": dev, "d": d, "ref": r }));
    }

    fn requeue_event(l: &mut LinkRec, dev: &str, d: String, seq: u64) {
        let q = match l.retry_q.iter_mut().find(|(x, _)| x == dev) {
            Some((_, q)) => q,
            None => {
                l.retry_q.push((dev.to_string(), VecDeque::new()));
                &mut l.retry_q.last_mut().expect("q").1
            }
        };
        let mut i = q.len();
        while i > 0 && q[i - 1].0 > seq {
            i -= 1;
        }
        q.insert(i, (seq, d));
        if q.len() > EVENT_RETRY_PER_DEVICE {
            q.pop_front();
        }
    }

    fn stop_link(&self, st: &mut Inner, kind: LinkKind) {
        let Some(mut l) = st.links.remove(&kind) else { return };
        if let Some(t) = l.task.take() {
            t.abort();
        }
        let peers: Vec<u64> = l.peers.values().copied().collect();
        for p in peers {
            self.peer_drop(st, p);
        }
        if let Some(tx) = &l.tx {
            tx.send(Out::Close(1000, "stop".into()));
        }
    }

    fn create_link(&self, st: &mut Inner, kind: LinkKind, url: Option<String>) {
        let lgen = st.next_gen;
        st.next_gen += 1;
        st.links.insert(
            kind,
            LinkRec {
                lgen,
                online: false,
                state: "connecting",
                last_error: None,
                since: None,
                tx: None,
                retry_q: Vec::new(),
                sent_refs: VecDeque::new(),
                next_ref: 1,
                next_seq: 1,
                peers: HashMap::new(),
                task: None,
                backoff_reset: false,
            },
        );
        let w = self.me.clone();
        let relay = st.lan_relay.clone();
        let connect = self.deps.connect.clone();
        let task = tokio::spawn(async move {
            let mut backoff = 1000u64;
            loop {
                let opened: Result<LinkSock, String> = match (kind, &relay, &url) {
                    (LinkKind::Lan, Some(r), _) => Ok(lan_socket(r.clone())),
                    (LinkKind::Remote, _, Some(u)) => connect(u.clone()).await,
                    _ => Err("no_target".into()),
                };
                let Some(ml) = w.upgrade() else { return };
                match opened {
                    Err(e) => {
                        let mut st = ml.lock();
                        if let Some(l) = st.links.get_mut(&kind).filter(|l| l.lgen == lgen) {
                            l.last_error = Some(e);
                        } else {
                            return;
                        }
                    }
                    Ok(mut sock) => {
                        {
                            let mut st = ml.lock();
                            let Some(l) = st.links.get_mut(&kind).filter(|l| l.lgen == lgen) else {
                                sock.tx.send(Out::Close(1000, "stop".into()));
                                return;
                            };
                            l.state = "connecting";
                            l.tx = Some(sock.tx.clone());
                        }
                        drop(ml);
                        while let Some(ev) = sock.rx.recv().await {
                            let Some(ml) = w.upgrade() else { return };
                            match ev {
                                SockEvent::Text(t) => ml.on_link_message(kind, lgen, &t),
                                SockEvent::Closed { .. } => break,
                            }
                        }
                        let Some(ml) = w.upgrade() else { return };
                        let mut st = ml.lock();
                        let Some(l) = st.links.get_mut(&kind).filter(|l| l.lgen == lgen) else { return };
                        let was = l.online;
                        l.online = false;
                        l.tx = None;
                        l.state = "offline";
                        if l.backoff_reset {
                            backoff = 1000;
                            l.backoff_reset = false;
                        }
                        let peers: Vec<u64> = l.peers.drain().map(|(_, p)| p).collect();
                        for p in peers {
                            ml.peer_drop(&mut st, p);
                        }
                        if was {
                            ml.log("mobile_link_relay_offline", json!({ "kind": kind.as_str() }));
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(backoff)).await;
                backoff = (backoff * 2).min(60_000);
            }
        });
        if let Some(l) = st.links.get_mut(&kind) {
            l.task = Some(task);
        }
    }

    fn on_link_message(&self, kind: LinkKind, lgen: u64, text: &str) {
        let mut st = self.lock();
        if !st.links.get(&kind).is_some_and(|l| l.lgen == lgen) {
            return;
        }
        let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
        let Some(t) = msg.get("t").and_then(Value::as_str) else { return };
        let c = msg.get("c").and_then(Value::as_str).map(str::to_string);
        match t {
            "challenge" => {
                let signed = self.ensure_identity(&mut st).and_then(|b| {
                    let n = dvhub_config::js::to_js_string(msg.get("n"));
                    let data = relay_auth_data("box", &n).map_err(|e| e.0.to_string())?;
                    Ok((b.public_raw().to_vec(), b.sign(&data)))
                });
                match signed {
                    Ok((pub_raw, sig)) => {
                        if let Some(tx) = st.links.get(&kind).and_then(|l| l.tx.clone()) {
                            tx.send(Out::Text(js_json(&json!({ "t": "auth", "role": "box", "pub": b64u(&pub_raw), "sig": b64u(&sig) }))));
                        }
                    }
                    Err(e) => {
                        if let Some(l) = st.links.get_mut(&kind) {
                            l.last_error = Some(e);
                        }
                    }
                }
            }
            "ok" if msg.get("role").and_then(Value::as_str) == Some("box") => {
                let now = self.now();
                if let Some(l) = st.links.get_mut(&kind) {
                    l.online = true;
                    l.state = "online";
                    l.last_error = None;
                    l.since = Some(now_iso(now));
                    l.backoff_reset = true;
                }
                let ids = self.device_ids(&mut st);
                self.link_send(&st, kind, &json!({ "t": "allow", "devs": ids }));
                self.sync_pairing(&mut st, kind);
                if kind == LinkKind::Remote {
                    self.push_mailbox_latest_locked(&mut st);
                }
            }
            "open" => {
                let Some(c) = c else { return };
                if let Some(old) = st.links.get_mut(&kind).and_then(|l| l.peers.remove(&c)) {
                    self.peer_drop(&mut st, old);
                }
                let role = msg.get("role").and_then(Value::as_str);
                let hint = msg.get("dev").and_then(Value::as_str).map(str::to_string);
                match role {
                    Some(r @ ("device" | "pair")) => {
                        let uid = self.create_peer(&mut st, kind, lgen, &c, if r == "device" { "device" } else { "pair" }, hint);
                        if let Some(l) = st.links.get_mut(&kind) {
                            l.peers.insert(c, uid);
                        }
                    }
                    _ => self.link_send(&st, kind, &json!({ "t": "close", "c": c, "reason": "rejected" })),
                }
            }
            "data" => {
                let (Some(c), Some(d)) = (c, msg.get("d").and_then(Value::as_str)) else { return };
                if let Some(uid) = st.links.get(&kind).and_then(|l| l.peers.get(&c)).copied() {
                    self.peer_on_data(&mut st, uid, d);
                }
            }
            "close" => {
                let Some(c) = c else { return };
                if let Some(uid) = st.links.get_mut(&kind).and_then(|l| l.peers.remove(&c)) {
                    self.peer_drop(&mut st, uid);
                }
            }
            "error" => {
                let e = msg
                    .get("e")
                    .filter(|v| dvhub_config::js::truthy(Some(v)))
                    .map_or_else(|| "relay_error".to_string(), |v| dvhub_config::js::to_js_string(Some(v)));
                let Some(l) = st.links.get_mut(&kind) else { return };
                l.last_error = Some(e.clone());
                let retry = (e == "relay_busy" || e == "relay_full")
                    && msg.get("slot").and_then(Value::as_str) != Some("latest")
                    && msg.get("dev").is_some_and(Value::is_string);
                if retry
                    && let Some(r) = msg.get("ref").and_then(Value::as_str)
                    && let Some(i) = l.sent_refs.iter().position(|(x, _)| x == r)
                {
                    let (_, (dev, d, seq)) = l.sent_refs.remove(i).expect("ref");
                    Self::requeue_event(l, &dev, d, seq);
                }
            }
            _ => {}
        }
    }

    // ── Gegenstellen ─────────────────────────────────────────────────────────────────────────────────────────────

    fn create_peer(&self, st: &mut Inner, link: LinkKind, lgen: u64, cid: &str, role: &'static str, hint: Option<String>) -> u64 {
        let uid = st.next_peer;
        st.next_peer += 1;
        let w = self.me.clone();
        let timeout = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(HANDSHAKE_TIMEOUT_MS)).await;
            if let Some(ml) = w.upgrade() {
                let mut st = ml.lock();
                if st.peers.get(&uid).is_some_and(|p| p.session.is_none() || p.stage != Stage::Ready) {
                    ml.peer_close(&mut st, uid, "handshake_timeout");
                }
            }
        });
        st.peers.insert(
            uid,
            Peer {
                link,
                lgen,
                cid: cid.to_string(),
                role,
                dev_id: None,
                dev_hint: hint,
                closed: false,
                session: None,
                hs: None,
                pair_box: None,
                stage: if role == "device" { Stage::Hs1 } else { Stage::P1 },
                live: None,
                timeout: Some(timeout),
            },
        );
        uid
    }

    /// `peer.send(obj)` – `false` = zu groß für einen Relay-Rahmen (nicht gesendet, Zähler unverändert).
    fn peer_send(&self, st: &mut Inner, uid: u64, obj: &Value) -> bool {
        let Some(p) = st.peers.get_mut(&uid) else { return false };
        if p.closed || p.session.is_none() {
            return false;
        }
        let bytes = js_json(obj).len();
        if ((bytes + 16) * 4).div_ceil(3) + 64 + p.cid.len() > MAX_FRAME_CHARS {
            return false;
        }
        let d = p.session.as_mut().expect("session").seal(obj);
        let (kind, cid, lgen) = (p.link, p.cid.clone(), p.lgen);
        if st.links.get(&kind).is_some_and(|l| l.lgen == lgen) {
            self.link_send(st, kind, &json!({ "t": "data", "c": cid, "d": d }));
        }
        true
    }

    fn peer_close(&self, st: &mut Inner, uid: u64, reason: &str) {
        let Some(p) = st.peers.get(&uid) else { return };
        if p.closed {
            return;
        }
        let (kind, cid, lgen) = (p.link, p.cid.clone(), p.lgen);
        if st.links.get(&kind).is_some_and(|l| l.lgen == lgen) {
            self.link_send(st, kind, &json!({ "t": "close", "c": cid, "reason": reason }));
        }
        self.peer_drop(st, uid);
        if let Some(l) = st.links.get_mut(&kind).filter(|l| l.lgen == lgen) {
            l.peers.remove(&cid);
        }
    }

    fn peer_drop(&self, st: &mut Inner, uid: u64) {
        let Some(mut p) = st.peers.remove(&uid) else { return };
        if p.closed {
            return;
        }
        p.closed = true;
        if let Some(t) = p.timeout.take() {
            t.abort();
        }
        if let Some(t) = p.live.take() {
            t.abort();
        }
        if st.pairing.as_ref().is_some_and(|x| x.peer == Some(uid) && matches!(x.status, PairStatus::Consumed | PairStatus::Scanned)) {
            st.pairing = None;
            self.broadcast_pair_state(st);
        }
    }

    fn log_peer_error(&self, st: &mut Inner, role: &str, e: &str) {
        let now = self.now();
        if now - st.peer_error_at < 60_000 {
            st.peer_errors_suppressed += 1;
            return;
        }
        st.peer_error_at = now;
        self.log("mobile_link_peer_error", json!({ "role": role, "error": e, "suppressed": st.peer_errors_suppressed }));
        st.peer_errors_suppressed = 0;
    }

    fn peer_on_data(&self, st: &mut Inner, uid: u64, d: &str) {
        if st.peers.get(&uid).is_none_or(|p| p.closed) {
            return;
        }
        if let Err(e) = self.peer_handle(st, uid, d) {
            let role = st.peers.get(&uid).map_or("", |p| p.role);
            self.log_peer_error(st, role, &e);
            self.peer_close(st, uid, "protocol_error");
        }
    }

    fn peer_handle(&self, st: &mut Inner, uid: u64, d: &str) -> Result<(), String> {
        let stage = st.peers.get(&uid).map(|p| p.stage).ok_or("gone")?;
        let (kind, cid) = st.peers.get(&uid).map(|p| (p.link, p.cid.clone())).ok_or("gone")?;
        let signer = st.signer.clone().ok_or("no_identity")?;
        match stage {
            Stage::Hs1 => {
                let devs = self.devices(st);
                let hint = st.peers.get(&uid).and_then(|p| p.dev_hint.clone());
                let lookup = |id: &str| -> Option<Vec<u8>> {
                    let dev = devs.iter().find(|x| x.get("id").and_then(Value::as_str) == Some(id))?;
                    if hint.as_deref().is_some_and(|h| h != id) {
                        return None;
                    }
                    from_b64u(dev.get("pub")?.as_str()?, Some(65)).ok()
                };
                let mut hs = BoxHandshake::new(None, None);
                let hs2 = hs.on_hs1(&signer, &dec(d).map_err(|e| e.0.to_string())?, &lookup).map_err(|e| e.0.to_string())?;
                if let Some(p) = st.peers.get_mut(&uid) {
                    p.hs = Some(hs);
                    p.stage = Stage::Hs3;
                }
                self.link_send(st, kind, &json!({ "t": "data", "c": cid, "d": enc(&hs2) }));
            }
            Stage::Hs3 => {
                let p = st.peers.get_mut(&uid).ok_or("gone")?;
                let r =
                    p.hs.as_mut().ok_or("handshake_state")?.on_hs3(&dec(d).map_err(|e| e.0.to_string())?).map_err(|e| e.0.to_string())?;
                p.session = Some(r.session);
                p.dev_id = Some(r.dev_id.clone());
                p.stage = Stage::Ready;
                if let Some(t) = p.timeout.take() {
                    t.abort();
                }
                if self.find_device(st, &r.dev_id).is_none() {
                    self.peer_close(st, uid, "device_removed");
                    return Ok(());
                }
                let now = self.now();
                if let Some(dm) = Self::device_mut(st, &r.dev_id) {
                    dm.insert("lastSeenAt".into(), json!(now_iso(now)));
                }
                self.throttled_save(st);
                let s = self.st_settings(st);
                let dev = self.find_device(st, &r.dev_id).unwrap_or(Value::Null);
                let ticket = issue_ticket(&signer, &r.dev_id, now.div_euclid(1000) + TICKET_TTL_SEC);
                let welcome = json!({
                    "t": "welcome",
                    "box": { "id": signer.id, "name": s.name, "version": (self.deps.version)() },
                    "perms": dev.get("perms").cloned().unwrap_or(json!([])),
                    "ticket": ticket,
                    "relay": if s.use_relay { json!(s.relay_url) } else { Value::Null },
                    "via": kind.as_str(),
                });
                self.peer_send(st, uid, &welcome);
            }
            Stage::P1 => {
                let open =
                    self.pairing_active(st) && st.pairing.as_ref().is_some_and(|p| p.status == PairStatus::Waiting && p.peer.is_none());
                if !open {
                    self.peer_close(st, uid, "pairing_not_open");
                    return Ok(());
                }
                let secret = st.pairing.as_ref().map(|p| p.secret.clone()).unwrap_or_default();
                let mut pb = PairBox::new(&secret, None, None);
                let (p2, session) = pb.on_p1(&signer, &dec(d).map_err(|e| e.0.to_string())?).map_err(|e| e.0.to_string())?;
                if let Some(p) = st.peers.get_mut(&uid) {
                    p.session = Some(session);
                    p.pair_box = Some(pb);
                    p.stage = Stage::P3;
                }
                if let Some(p) = st.pairing.as_mut() {
                    p.peer = Some(uid);
                    p.status = PairStatus::Consumed;
                }
                self.broadcast_pair_state(st);
                self.link_send(st, kind, &json!({ "t": "data", "c": cid, "d": enc(&p2) }));
            }
            Stage::P3 => {
                let p = st.peers.get_mut(&uid).ok_or("gone")?;
                let opened = p.session.as_mut().ok_or("handshake_state")?.open(d).map_err(|e| e.0.to_string())?;
                let cand = p.pair_box.as_ref().ok_or("handshake_state")?.verify_p3(&opened).map_err(|e| e.0.to_string())?;
                if st.pairing.as_ref().and_then(|x| x.peer) != Some(uid) {
                    self.peer_close(st, uid, "pairing_not_open");
                    return Ok(());
                }
                if let Some(x) = st.pairing.as_mut() {
                    x.candidate = Some(cand.clone());
                    x.status = PairStatus::Scanned;
                }
                if let Some(p) = st.peers.get_mut(&uid) {
                    p.stage = Stage::PairWait;
                    if let Some(t) = p.timeout.take() {
                        t.abort();
                    }
                }
                let name = self.st_settings(st).name;
                self.peer_send(st, uid, &json!({ "t": "p_wait", "box": { "id": signer.id, "name": name } }));
                self.log("mobile_link_pairing_scanned", json!({ "dev": cand.dev_id, "name": cand.name, "model": cand.model }));
            }
            Stage::PairWait => {
                let p = st.peers.get_mut(&uid).ok_or("gone")?;
                p.session.as_mut().ok_or("handshake_state")?.open(d).map_err(|e| e.0.to_string())?;
            }
            Stage::Ready => {
                let p = st.peers.get_mut(&uid).ok_or("gone")?;
                let msg = p.session.as_mut().ok_or("handshake_state")?.open(d).map_err(|e| e.0.to_string())?;
                self.on_app(st, uid, &msg);
            }
        }
        Ok(())
    }

    fn take_request_slot(&self, st: &mut Inner, dev: &str) -> bool {
        let t = self.now();
        let cut = t - 60_000;
        while st.req_all.front().is_some_and(|x| *x <= cut) {
            st.req_all.pop_front();
        }
        let mut mine: Vec<i64> = st.req_log.get(dev).map(|v| v.iter().copied().filter(|x| *x > cut).collect()).unwrap_or_default();
        if mine.len() >= REQ_PER_DEVICE_PER_MIN || st.req_all.len() >= REQ_TOTAL_PER_MIN {
            st.req_log.insert(dev.into(), mine);
            return false;
        }
        mine.push(t);
        st.req_all.push_back(t);
        st.req_log.insert(dev.into(), mine);
        true
    }

    fn reply(&self, st: &mut Inner, uid: u64, id: Option<&Value>, s: u16, body: Value) {
        let mk = |s: u16, b: Value| {
            let mut m = Map::new();
            m.insert("t".into(), json!("res"));
            if let Some(id) = id {
                m.insert("id".into(), id.clone());
            }
            m.insert("s".into(), json!(s));
            m.insert("b".into(), b);
            Value::Object(m)
        };
        if !self.peer_send(st, uid, &mk(s, body)) {
            self.peer_send(st, uid, &mk(413, json!({ "error": "response_too_large" })));
        }
    }

    fn on_app(&self, st: &mut Inner, uid: u64, msg: &Value) {
        let Some(t) = msg.get("t").and_then(Value::as_str) else { return };
        let dev_id = st.peers.get(&uid).and_then(|p| p.dev_id.clone()).unwrap_or_default();
        let Some(dev) = self.find_device(st, &dev_id) else {
            self.peer_close(st, uid, "device_removed");
            return;
        };
        match t {
            "ping" => {
                self.peer_send(st, uid, &json!({ "t": "pong", "id": msg.get("id").cloned().unwrap_or(Value::Null) }));
            }
            "sub" => {
                if let Some(h) = st.peers.get_mut(&uid).and_then(|p| p.live.take()) {
                    h.abort();
                }
                if msg.get("live") == Some(&Value::Bool(true)) {
                    let want = dvhub_config::js::to_number(msg.get("intervalMs"));
                    let every = if want.is_finite() && want > 0.0 { want.clamp(LIVE_MIN_MS, LIVE_MAX_MS) } else { LIVE_DEFAULT_MS };
                    let w = self.me.clone();
                    let h = tokio::spawn(async move {
                        let mut iv = tokio::time::interval(Duration::from_millis(every as u64));
                        loop {
                            iv.tick().await;
                            let Some(ml) = w.upgrade() else { return };
                            let status = (ml.deps.build_status)();
                            let mut st = ml.lock();
                            if st.peers.get(&uid).is_none_or(|p| p.closed) {
                                return;
                            }
                            let ts = now_iso(ml.now());
                            ml.peer_send(&mut st, uid, &json!({ "t": "live", "ts": ts, "status": status }));
                        }
                    });
                    if let Some(p) = st.peers.get_mut(&uid) {
                        p.live = Some(h);
                    }
                }
            }
            "req" => {
                let id = msg.get("id").cloned();
                let inflight = st.inflight.get(&dev_id).copied().unwrap_or(0);
                let path = msg.get("p").and_then(Value::as_str);
                let m = match msg.get("m") {
                    None | Some(Value::Null) => String::new(),
                    Some(v) => dvhub_config::js::to_js_string(Some(v)),
                };
                // Lange Abrufe zählen nicht mit, sonst wiese DVhub so lange Status und Bedienung ab (eigene Grenze: [`MAX_LONG`]).
                let long = path.map(|p| take_wait(&m.to_uppercase(), p)).and_then(|(p, wait)| Some((p, wait?)));
                // Not-Halt: weder Anfragezahl noch hängende Anfragen halten ihn auf; Recht und Größe werden unten geprüft.
                let stop = path == Some("/api/control/stop");
                if !stop && ((long.is_none() && inflight >= MAX_PARALLEL_REQUESTS) || !self.take_request_slot(st, &dev_id)) {
                    return self.reply(st, uid, id.as_ref(), 429, json!({ "error": "too_many_requests" }));
                }
                let perms: Vec<String> = dev
                    .get("perms")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let check = match path {
                    Some(p) => check_request(&perms, &m, p),
                    None => Check::Denied { status: 400, error: "bad_path" },
                };
                let (path, search) = match check {
                    Check::Ok { path, search } => (path, search),
                    Check::Denied { status, error } => return self.reply(st, uid, id.as_ref(), status, json!({ "error": error })),
                };
                let method = m.to_uppercase();
                let mut body = (method == "POST").then(|| js_json(msg.get("b").filter(|b| !b.is_null()).unwrap_or(&json!({}))));
                // A-P17-8: Börsenautomatik nur über die schmale Sicht (Node: Route `dvhub-kern` mit `x-dvhub-client`).
                let automation = path == AUTOMATION_CONFIG_PATH;
                if automation && method == "POST" {
                    let plant = crate::automation_view::plant_max_discharge_w(&self.ctx.config.effective());
                    match crate::automation_view::parse_patch(msg.get("b").unwrap_or(&Value::Null), plant) {
                        Ok(patch) => body = Some(js_json(&Value::Object(patch))),
                        Err((status, error)) => return self.reply(st, uid, id.as_ref(), status, json!({ "ok": false, "error": error })),
                    }
                }
                if body.as_ref().is_some_and(|b| b.encode_utf16().count() > MAX_REQUEST_BODY_CHARS) {
                    return self.reply(st, uid, id.as_ref(), 413, json!({ "error": "body_too_large" }));
                }
                let short = long.is_none();
                let start = || (self.deps.loopback)(method.clone(), format!("{path}{search}"), body, dev_id.clone());
                let fut = match long {
                    Some((p, wait)) => wait_for(long_fetch(st.long.entry(dev_id.clone()).or_default(), &p, start), wait).boxed(),
                    None => {
                        *st.inflight.entry(dev_id.clone()).or_default() += 1;
                        start()
                    }
                };
                let w = self.me.clone();
                let name = dev.get("name").cloned().unwrap_or(Value::Null);
                tokio::spawn(async move {
                    let r = fut.await;
                    let Some(ml) = w.upgrade() else { return };
                    let mut st = ml.lock();
                    match r {
                        Ok((status, body)) => {
                            let body = if automation { narrow_automation(&ml.ctx.config.effective(), &method, status, body) } else { body };
                            if method != "GET" {
                                ml.log(
                                    "mobile_link_control",
                                    json!({ "dev": dev_id, "name": name, "method": method, "path": path, "status": status }),
                                );
                            }
                            let size = match &body {
                                Value::String(s) => s.encode_utf16().count(),
                                b => js_json(b).encode_utf16().count(),
                            };
                            if size > MAX_RESPONSE_CHARS {
                                ml.reply(&mut st, uid, id.as_ref(), 413, json!({ "error": "response_too_large" }));
                            } else {
                                ml.reply(&mut st, uid, id.as_ref(), status, body);
                            }
                        }
                        Err(e) => {
                            let e = if e.is_empty() { "loopback_failed".to_string() } else { e };
                            ml.reply(&mut st, uid, id.as_ref(), 502, json!({ "error": e }));
                        }
                    }
                    if !short {
                        return;
                    }
                    let n = st.inflight.get(&dev_id).copied().unwrap_or(1).saturating_sub(1);
                    if n > 0 {
                        st.inflight.insert(dev_id, n);
                    } else {
                        st.inflight.remove(&dev_id);
                    }
                });
            }
            _ => {}
        }
    }

    fn throttled_save(&self, st: &mut Inner) {
        if st.save_pending {
            return;
        }
        st.save_pending = true;
        let w = self.me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10_000)).await;
            if let Some(ml) = w.upgrade() {
                let mut st = ml.lock();
                st.save_pending = false;
                if st.store.is_some() {
                    let _ = ml.save_store(&mut st);
                }
            }
        });
    }

    // ── Briefkasten ──────────────────────────────────────────────────────────────────────────────────────────────

    /// `pushMailboxLatest()` (Minutentakt; auch nach Anmeldung am entfernten Relay).
    pub fn push_mailbox_latest(&self) {
        let status = (self.deps.build_status)();
        let mut st = self.lock();
        self.push_latest_with(&mut st, status);
    }

    fn push_mailbox_latest_locked(&self, st: &mut Inner) {
        let status = (self.deps.build_status)();
        self.push_latest_with(st, status);
    }

    fn push_latest_with(&self, st: &mut Inner, status: Value) {
        let links = Self::online_links(st);
        let devs = self.devices(st);
        if links.is_empty() || devs.is_empty() {
            return;
        }
        let ts = now_iso(self.now());
        for d in &devs {
            let (Some(id), Some(mk)) = (d.get("id").and_then(Value::as_str), d.get("mk").and_then(Value::as_str)) else { continue };
            let Ok(key) = from_b64u(mk, Some(32)) else { continue };
            let Ok(sealed) = seal_mailbox(&key, id, &json!({ "t": "latest", "ts": ts, "status": status }), None) else { continue };
            for k in &links {
                self.link_send(st, *k, &json!({ "t": "mbox_put", "dev": id, "slot": "latest", "d": sealed }));
            }
        }
        let known: Vec<String> = self.device_ids(st);
        for k in &links {
            let qs: Vec<(String, VecDeque<(u64, String)>)> =
                st.links.get_mut(k).map(|l| std::mem::take(&mut l.retry_q)).unwrap_or_default();
            for (dev, q) in qs {
                if known.contains(&dev) {
                    for (seq, d) in q {
                        self.put_event(st, *k, &dev, d, Some(seq));
                    }
                }
            }
        }
        self.check_events_with(st, &status);
    }

    /// `checkEvents()` (10-s-Takt): Alarme/Not-Halt als eigener Briefkasten-Eintrag.
    pub fn check_events(&self) {
        let status = (self.deps.build_status)();
        let mut st = self.lock();
        self.check_events_with(&mut st, &status);
    }

    fn check_events_with(&self, st: &mut Inner, s: &Value) {
        let links = Self::online_links(st);
        let devs = self.devices(st);
        if links.is_empty() || devs.is_empty() {
            return;
        }
        let ts = now_iso(self.now());
        let n = |k: &str| s.get(k).filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!(0));
        let stop = dvhub_config::js::truthy(s.get("emergencyStop"));
        let key = format!(
            "{}|{}|{}",
            dvhub_config::js::to_js_string(Some(&n("alarmsActive"))),
            dvhub_config::js::to_js_string(Some(&n("alarmsSeverity"))),
            u8::from(stop)
        );
        if st.last_event_key.as_ref().is_some_and(|k| *k != key) {
            for d in &devs {
                let (Some(id), Some(mk)) = (d.get("id").and_then(Value::as_str), d.get("mk").and_then(Value::as_str)) else { continue };
                let Ok(k) = from_b64u(mk, Some(32)) else { continue };
                let ev = json!({ "t": "event", "ts": ts, "kind": "state_change", "alarmsActive": n("alarmsActive"), "alarmsSeverity": n("alarmsSeverity"), "emergencyStop": stop });
                let Ok(sealed) = seal_mailbox(&k, id, &ev, None) else { continue };
                for l in &links {
                    self.put_event(st, *l, id, sealed.clone(), None);
                }
            }
        }
        st.last_event_key = Some(key);
    }

    // ── Steuerung ────────────────────────────────────────────────────────────────────────────────────────────────

    /// `reconcile()`.
    pub fn reconcile(&self) -> Result<(), LinkError> {
        let mut st = self.lock();
        self.reconcile_locked(&mut st)
    }

    fn reconcile_locked(&self, st: &mut Inner) -> Result<(), LinkError> {
        if !st.started {
            return Ok(());
        }
        self.adopt_if_changed(st);
        let s = self.st_settings(st);
        if !s.enabled {
            self.stop_link(st, LinkKind::Lan);
            if let Some(r) = st.lan_relay.take() {
                r.close();
            }
            self.stop_link(st, LinkKind::Remote);
            st.remote_url = None;
            return Ok(());
        }
        let bx = self.ensure_identity(st)?;
        if st.lan_relay.is_none() {
            let box_id = bx.id.clone();
            let limits = Limits { max_boxes: 1, max_device_conns_per_box: MAX_DEVICES * 2, max_connections: 64, ..Limits::default() };
            st.lan_relay = Some(Relay::new(RelayOptions {
                name: "dvhub-lan".into(),
                limits,
                clock: self.ctx.clock.clone(),
                allow_box: Arc::new(move |id| id == box_id),
                log: Arc::new(|_, _| {}),
            }));
            self.create_link(st, LinkKind::Lan, None);
        }
        let announced = if s.use_relay { s.relay_url.clone() } else { None };
        if st.announced_relay.as_ref().is_some_and(|a| *a != announced) {
            let ids: Vec<u64> = st.peers.iter().filter(|(_, p)| p.stage == Stage::Ready && !p.closed).map(|(k, _)| *k).collect();
            for id in ids {
                self.peer_send(st, id, &json!({ "t": "relay", "relay": announced }));
            }
        }
        st.announced_relay = Some(announced);
        let want_remote = s.use_relay && s.relay_url.is_some() && (!self.devices(st).is_empty() || self.pairing_active(st));
        if !want_remote || st.remote_url != s.relay_url {
            self.stop_link(st, LinkKind::Remote);
            st.remote_url = None;
        }
        if want_remote && !st.links.contains_key(&LinkKind::Remote) {
            st.remote_url = s.relay_url.clone();
            self.create_link(st, LinkKind::Remote, s.relay_url.clone());
        }
        Ok(())
    }

    /// `start()` – Zeitgeber: Abgleich 30 s, Briefkasten 60 s, Ereignisse 10 s.
    pub fn start(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.started {
            return;
        }
        st.started = true;
        self.ensure_loaded(&mut st);
        if let Err(e) = self.reconcile_locked(&mut st) {
            self.log("mobile_link_start_error", json!({ "error": e }));
        }
        let mk = |ms: u64, f: fn(&MobileLink)| {
            let w = Arc::downgrade(self);
            tokio::spawn(async move {
                let mut iv = tokio::time::interval(Duration::from_millis(ms));
                iv.tick().await;
                loop {
                    iv.tick().await;
                    let Some(ml) = w.upgrade() else { return };
                    f(&ml);
                }
            })
        };
        st.timers.push(mk(RECONCILE_MS, |ml| {
            let mut st = ml.lock();
            ml.pairing_active(&mut st);
            if let Err(e) = ml.reconcile_locked(&mut st) {
                ml.log("mobile_link_reconcile_error", json!({ "error": e }));
            }
        }));
        st.timers.push(mk(MAILBOX_LATEST_MS, MobileLink::push_mailbox_latest));
        st.timers.push(mk(EVENT_CHECK_MS, MobileLink::check_events));
    }

    /// `stop()`.
    pub fn stop(&self) {
        let mut st = self.lock();
        st.started = false;
        for t in st.timers.drain(..) {
            t.abort();
        }
        self.stop_link(&mut st, LinkKind::Lan);
        if let Some(r) = st.lan_relay.take() {
            r.close();
        }
        self.stop_link(&mut st, LinkKind::Remote);
        st.remote_url = None;
    }

    /// Eingebettetes Relay für einen Handy-WebSocket (`attachLan`); `None` = aus (Socket mit 1013 schließen).
    pub fn lan_relay(&self) -> Option<Arc<Relay>> {
        let st = self.lock();
        if !self.st_settings(&st).enabled {
            return None;
        }
        st.lan_relay.clone()
    }

    fn link_status(st: &Inner, kind: LinkKind) -> Value {
        st.links
            .get(&kind)
            .map_or(Value::Null, |l| json!({ "state": l.state, "online": l.online, "since": l.since, "lastError": l.last_error }))
    }

    /// `status()`.
    pub fn status(&self) -> Value {
        let mut st = self.lock();
        self.ensure_loaded(&mut st);
        let s = self.st_settings(&st);
        let pairing = self.pairing_status(&mut st).unwrap_or(Value::Null);
        let devs: Vec<Value> = self.devices(&mut st).iter().map(|d| self.public_device(&st, d)).collect();
        json!({
            "enabled": s.enabled,
            "useRelay": s.use_relay,
            "relayUrl": s.relay_url_raw,
            "relayUrlValid": s.relay_url.is_some(),
            "defaultRelayUrl": DEFAULT_RELAY_URL,
            "name": s.name,
            "boxId": st.signer.as_ref().map(|x| x.id.clone()),
            "storeError": st.store_error,
            "lan": Self::link_status(&st, LinkKind::Lan),
            "relay": Self::link_status(&st, LinkKind::Remote),
            "pairing": pairing,
            "devices": devs,
            // Entfernt und gesperrt, aber noch nicht gespeichert (die Oberfläche zeigt es als Warnung).
            "pendingRemovals": st.revoked,
            "maxDevices": MAX_DEVICES,
        })
    }

    /// Für Tests: Kennung der Box.
    pub fn box_id(&self) -> Option<String> {
        self.lock().signer.as_ref().map(|s| s.id.clone())
    }
}

/// Node `pushLog`-Schwere aus dem Ereignisnamen (wie `dvhub_api::auth::infer_severity`).
pub fn infer_severity(event: &str) -> Severity {
    let e = event.to_lowercase();
    let has = |words: &[&str]| e.split('_').any(|t| words.contains(&t));
    if has(&["error", "failed", "failure", "crash", "fatal"]) {
        Severity::Error
    } else if has(&["warn", "warning", "stale", "rejected", "skipped", "rollback"]) {
        Severity::Warn
    } else {
        Severity::Info
    }
}

const AUTOMATION_CONFIG_PATH: &str = "/api/schedule/automation/config";

/// Antwort von `/api/schedule/automation/config` auf die App-Sicht kürzen (Node `routes-api.js` 9179/9210).
fn narrow_automation(cfg: &Value, method: &str, status: u16, body: Value) -> Value {
    if status != 200 || !body.is_object() {
        return body;
    }
    let sma = cfg.get("schedule").and_then(|s| s.get("smallMarketAutomation"));
    let view = crate::automation_view::config_view(sma, crate::automation_view::plant_max_discharge_w(cfg));
    if method == "GET" {
        json!({
            "ok": true,
            "config": view,
            "optimizerEnabled": body.get("optimizerEnabled").cloned().unwrap_or(Value::Bool(false)),
            "globalMinSocPct": body.get("globalMinSocPct").cloned().unwrap_or(Value::Null),
        })
    } else {
        json!({ "ok": true, "config": view })
    }
}

/// Weg zum eingebetteten Relay im selben Prozess (`createMemorySocketPair`).
pub fn lan_socket(relay: Arc<Relay>) -> LinkSock {
    let (sock, rx) = ChanSock::new();
    let (tx, mut out_rx) = out_channel();
    let cid = relay.attach(sock.clone(), Some("in-process"));
    tokio::spawn(async move {
        while let Some(o) = out_rx.recv().await {
            let Some(cid) = cid else { break };
            match o {
                Out::Text(t) => {
                    relay.on_message(cid, Some(&t));
                    out_rx.sent(t.len());
                }
                Out::Close(code, reason) => {
                    crate::relay_core::RelaySock::close(&*sock, code, &reason);
                    relay.on_closed(cid);
                    break;
                }
            }
        }
        if let Some(cid) = cid {
            relay.on_closed(cid);
        }
    });
    LinkSock { tx, rx }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wartezeit_nur_fuer_die_historie() {
        let s = |n| Some(Duration::from_secs(n));
        for (method, path, rest, wait) in [
            ("GET", "/api/history/summary?view=year&wait=60&lean=1", "/api/history/summary?view=year&lean=1", s(60)),
            ("GET", "/api/history/viz/heatmap?wait=5", "/api/history/viz/heatmap", s(5)),
            ("GET", "/api/history/summary?view=year&wait=9999", "/api/history/summary?view=year", s(120)),
            ("GET", "/api/history/summary?view=year&wait=0", "/api/history/summary?view=year", s(1)),
            ("GET", "/api/history/summary?view=year&wait=bald", "/api/history/summary?view=year", None),
            ("GET", "/api/history/summary?view=year", "/api/history/summary?view=year", None),
            ("GET", "/api/history/summary", "/api/history/summary", None),
            ("GET", "/api/status?wait=60", "/api/status?wait=60", None),
            ("POST", "/api/history/import?wait=60", "/api/history/import?wait=60", None),
        ] {
            assert_eq!(take_wait(method, path), (rest.to_string(), wait), "{method} {path}");
        }
    }

    /// Rechnung von `s` Sekunden; `laufend` zählt, wie viele gerade rechnen.
    fn rechnung(s: u64, laufend: &Arc<AtomicUsize>) -> impl FnOnce() -> LoopbackReply + use<> {
        struct Ende(Arc<AtomicUsize>);
        impl Drop for Ende {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let laufend = laufend.clone();
        move || {
            laufend.fetch_add(1, Ordering::SeqCst);
            let ende = Ende(laufend);
            async move {
                tokio::time::sleep(Duration::from_secs(s)).await;
                drop(ende);
                Ok((200, json!(s)))
            }
            .boxed()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn langer_abruf_ueberlebt_die_pause_bis_zur_naechsten_anfrage() {
        let (mut running, laufend) = (Vec::new(), Arc::new(AtomicUsize::new(0)));
        let nie = || -> LoopbackReply { panic!("rechnet von vorn") };
        let s = Duration::from_secs;
        // 150 s: Die zweite Anfrage hört derselben Rechnung zu.
        assert_eq!(wait_for(long_fetch(&mut running, "jahr", rechnung(150, &laufend)), s(120)).await, Ok(computing(2)));
        tokio::time::sleep(s(10)).await;
        assert_eq!(wait_for(long_fetch(&mut running, "jahr", nie), s(120)).await, Ok((200, json!(150))));
        // 125 s: Fertig, bevor die App wieder fragt. Das Ergebnis liegt bereit.
        assert_eq!(wait_for(long_fetch(&mut running, "monat", rechnung(125, &laufend)), s(120)).await, Ok(computing(2)));
        tokio::time::sleep(s(10)).await;
        assert_eq!(wait_for(long_fetch(&mut running, "monat", nie), s(1)).await, Ok((200, json!(125))));
        // Die App fragt nicht wieder: Die Rechnung bricht ab, die nächste Anfrage beginnt neu.
        assert_eq!(wait_for(long_fetch(&mut running, "alle", rechnung(9999, &laufend)), s(120)).await, Ok(computing(2)));
        assert_eq!(laufend.load(Ordering::SeqCst), 1);
        tokio::time::sleep(s(16)).await;
        assert_eq!(laufend.load(Ordering::SeqCst), 0);
        assert_eq!(wait_for(long_fetch(&mut running, "alle", rechnung(3, &laufend)), s(120)).await, Ok((200, json!(3))));
        assert!(long_fetch(&mut running, "alle", rechnung(4, &laufend)).await == Ok((200, json!(4))), "Fertiges wird nicht aufgehoben");
    }

    #[tokio::test(start_paused = true)]
    async fn dritter_langer_abruf_verdraengt_den_aeltesten() {
        let (mut running, laufend) = (Vec::new(), Arc::new(AtomicUsize::new(0)));
        let s = Duration::from_secs;
        let mut start = |path: &str| tokio::spawn(wait_for(long_fetch(&mut running, path, rechnung(100, &laufend)), s(120)));
        let (jahr, noch_einmal, monat) = (start("jahr"), start("jahr"), start("monat"));
        tokio::time::sleep(s(1)).await;
        assert_eq!(laufend.load(Ordering::SeqCst), 2, "zweimal dieselbe Ansicht rechnet einmal");
        let woche = start("woche");
        tokio::time::sleep(s(1)).await;
        assert!(jahr.is_finished() && noch_einmal.is_finished() && !monat.is_finished());
        assert_eq!(laufend.load(Ordering::SeqCst), 2, "die Rechnung des Verdrängten bricht ab");
        assert_eq!((jahr.await.expect("join"), noch_einmal.await.expect("join")), (Ok(computing(10)), Ok(computing(10))));
        assert_eq!((monat.await.expect("join"), woche.await.expect("join")), (Ok((200, json!(100))), Ok((200, json!(100)))));
        assert_eq!(laufend.load(Ordering::SeqCst), 0);
    }
}
