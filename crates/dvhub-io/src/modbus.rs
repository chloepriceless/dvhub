//! Modbus-TCP-Client, Verhalten wie `transport-modbus.js` (release/1.0.10).
//!
//! * eine TCP-Verbindung je `host:port`, ein Aktor-Task besitzt den Socket;
//! * Anfragen strikt nacheinander; eingereiht wird **beim Aufruf** (wie `Promise.all` in Node);
//! * Zeitüberschreitung je Anfrage (Vorgabe 1000 ms) → `modbus timeout`, Socket zu, Rest läuft weiter;
//! * Socket-Fehler/-Ende → laufende **und alle wartenden** Anfragen scheitern (Node `_fail`);
//! * Verbindungsaufbau mit eigener Frist (Vorgabe 5000 ms), 30 s Leerlauf → Verbindung zu;
//! * Antwortprüfung TID/Protokoll/Unit (`invalid modbus response`), Ausnahme (`modbus exception N`),
//!   FC (`unexpected fc N`).
//!
//! # Schreib-Griff nur über das Tor (Typgarantie)
//! Lesen geht über [`ModbusReader`] (klonbar, nur FC 1–4 – ein Schreib-FC wird vor dem Einreihen
//! abgelehnt). Schreiben geht **nur** über [`ModbusWriter`]; den gibt es genau einmal, aus
//! [`ModbusClient::split`], und er ist nicht klonbar. Er gehört dem Schreibtor (`dvhub-gate`);
//! `scripts/ci.sh` prüft, dass kein anderes Crate ihn erwähnt.
//!
//! # Zweite Sperre unmittelbar vor dem Draht
//! Der Verbindungs-Task prüft **direkt vor `write_all`** jeden Schreibrahmen erneut: Nur-Lesen,
//! Generation (Not-Halt erhöht sie über [`ModbusWriter::fence`] – vorher eingereihte Writes werden
//! verworfen) und Frist der Absicht. Ein schon eingereihter Sollwert kann also nach dem Not-Halt
//! nicht mehr auf den Draht.
//!
//! # Anfrage-Taktung E7 (`transport-modbus.js` @ 8c0f34ea)
//! Je Verbindung `host:port` eine [`Pacing`] aus dem Herstellerprofil ([`ClientOptions::pacing`], nur für die
//! Anlagen-Verbindung): Mindestabstand vom Ende einer Anfrage (Antwort, Fehler, Zeitüberschreitung) bis zur nächsten –
//! auf Pool-Ebene gemerkt, gilt also auch über einen Neuaufbau –, Pause nach jedem (Neu-)Aufbau, höchstens
//! `max_registers_per_request` Register je Lese-Anfrage (FC 3/4): längere Blöcke werden in Teil-Anfragen zerlegt
//! (direkt hintereinander eingereiht), atomare Lesungen der Lese-Engine dagegen abgelehnt
//! ([`ModbusError::AtomicOverCap`], Node `MODBUS_ATOMIC_OVER_CAP`). Die Wartezeit gilt für Lesen und Schreiben; ein in
//! der Wartezeit überholter Write geht nicht mehr raus (Prüfung direkt vor dem Draht). Ohne Taktung: kein Zeitgeber,
//! keine Wartezeit, alles wie vorher.
//!
//! Abweichungen von Node (bewusst, ABWEICHUNGEN): kürzere Antwort als `quantity` ist ein Fehler
//! (`modbus short response`; Node machte daraus fehlende Wörter = 0 W bei „Zähler ok“); eine
//! Zeitüberschreitung lässt nicht den Rest des Takts scheitern; Rahmen > 260 Byte sind ungültig;
//! Warteschlange begrenzt (256); TCP-Keepalive nicht gesetzt; OS-Fehlertexte lauten anders.

use crate::guard;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModbusError {
    #[error("modbus timeout")]
    Timeout,
    #[error("modbus connect timeout")]
    ConnectTimeout,
    #[error("connection closed")]
    Closed,
    #[error("pool cleanup")]
    PoolCleanup,
    #[error("{0}")]
    Io(String),
    #[error("invalid modbus response")]
    InvalidResponse,
    #[error("modbus short response ({got} von {want} Registern)")]
    ShortResponse { want: u16, got: u16 },
    #[error("modbus exception {0}")]
    Exception(u8),
    #[error("unexpected fc {0}")]
    UnexpectedFc(u8),
    #[error("invalid write ack")]
    InvalidWriteAck,
    /// Nur-Lesen-Sperre: der Rahmen hat den Draht nie erreicht.
    #[error("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc={0})")]
    ReadOnly(u8),
    /// Lese-Griff mit Schreib-FC benutzt.
    #[error("Lese-Griff: FC {0} ist kein Lesezugriff")]
    NotARead(u8),
    /// Not-Halt (Generation erhöht) nach dem Einreihen – Write verworfen, nie gesendet.
    #[error("Write verworfen: Not-Halt nach dem Einreihen")]
    Fenced,
    /// Frist der Schreibabsicht vor dem Senden abgelaufen – nie gesendet.
    #[error("Write verworfen: Frist abgelaufen")]
    Expired,
    #[error("Warteschlange voll")]
    QueueFull,
    /// Wartete noch in der Schlange, als die Verbindung scheiterte/geschlossen wurde – nie gesendet.
    #[error("nicht gesendet: {0}")]
    Unsent(String),
    #[error("modbus write multiple: {0}")]
    BadWrite(&'static str),
    /// E7: atomare Lesung (ein Messzeitpunkt) über dem Registerdeckel der Verbindung – nie zerlegt, nie gesendet.
    /// Text wörtlich wie Node (`code: 'MODBUS_ATOMIC_OVER_CAP'`); erkennbar über [`is_atomic_over_cap`].
    #[error(
        "modbus read: {total} Register ab {address} müssen in einer Anfrage gelesen werden, die Verbindung erlaubt höchstens {cap} (maxRegistersPerRequest)"
    )]
    AtomicOverCap { total: u16, address: u16, cap: u16 },
    /// E12: RTU-Antwort passt nicht zur Anfrage (Unit, FC, Länge, CRC, Echo, Bytes danach) – nie ein Wert.
    #[error("modbus rtu: {0}")]
    Rtu(String),
    /// E12: Unit-ID 0 wäre am RS485-Bus ein Broadcast – nie gesendet.
    #[error("modbus rtu: Unit-ID 0 wäre am RS485-Bus ein Broadcast an jedes Gerät — nicht gesendet")]
    RtuBroadcast,
}

/// Ist dieser Fehlertext die Ablehnung einer atomaren Lesung über dem Registerdeckel (Node
/// `e.code === 'MODBUS_ATOMIC_OVER_CAP'`)? Die Treiber sehen Fehler nur als Text; den Text baut allein
/// [`ModbusError::AtomicOverCap`].
pub fn is_atomic_over_cap(msg: &str) -> bool {
    msg.starts_with("modbus read: ")
        && msg.ends_with(" (maxRegistersPerRequest)")
        && msg.contains(" müssen in einer Anfrage gelesen werden")
}

impl ModbusError {
    /// Wie Nodes `err.code === 'DVHUB_READ_ONLY'`.
    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly(_))
    }
    /// Ging dieser Rahmen nachweislich nicht auf den Draht?
    pub fn not_sent(&self) -> bool {
        matches!(
            self,
            Self::ReadOnly(_)
                | Self::NotARead(_)
                | Self::Fenced
                | Self::Expired
                | Self::QueueFull
                | Self::Unsent(_)
                | Self::BadWrite(_)
                | Self::AtomicOverCap { .. }
                | Self::RtuBroadcast
                | Self::ConnectTimeout
                | Self::Io(_)
        )
    }
}

/// Eine Lese-Anfrage (Felder wie `mbRequest` in Node).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReadRequest {
    pub host: String,
    pub port: u16,
    pub unit_id: u8,
    pub fc: u8,
    pub address: u16,
    pub quantity: u16,
    /// Frist für Senden + Antwort; `None` = 1000 ms wie Node.
    pub timeout_ms: Option<u64>,
}

/// Anfrage-Taktung einer Verbindung (E7, Node `normalizeModbusPacing`). 0 = aus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pacing {
    /// Mindestabstand vom Ende einer Anfrage bis zur nächsten auf derselben Verbindung.
    pub min_request_gap_ms: u64,
    /// Pause nach jedem (Neu-)Aufbau der Verbindung vor der ersten Anfrage.
    pub connect_delay_ms: u64,
    /// Höchstens so viele Register je Lese-Anfrage FC 3/4 (1…124).
    pub max_registers_per_request: u16,
}

/// Taktung für genau eine Verbindung `host:port` (Node `modbusPacingFromConfig`: nur die Anlagen-Verbindung
/// `victron.host:victron.port`; Wallboxen, Zähler auf anderen Adressen, andere Ports ungetaktet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacingRule {
    pub host: String,
    pub port: u16,
    pub pacing: Pacing,
}

/// E12: RTU über TCP (transparentes RS485-Gateway) für genau eine Verbindung `host:port` (Node
/// `modbusFramingFromConfig`: nur `victron.host:victron.port` mit `victron.framing: "rtu-over-tcp"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtuRule {
    pub host: String,
    pub port: u16,
}

/// Mindestabstand zwischen zwei RTU-Anfragen (Stille am Bus); ein größerer Taktungsabstand gewinnt.
const RTU_MIN_GAP_MS: u64 = 50;
const RTU_RECOVERY_MIN_MS: u64 = 1000;
const RTU_RECOVERY_MAX_MS: u64 = 60_000;

/// CRC-16/MODBUS (Polynom 0xA001 reflektiert, Start 0xFFFF; Prüfwert „123456789“ = 0x4B37).
pub fn crc16_modbus(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xffff;
    for b in bytes {
        crc ^= u16::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xa001 } else { crc >> 1 };
        }
    }
    crc
}

/// MBAP-Anfrage → RTU-Rahmen: Unit-ID + PDU, dahinter die CRC (Low-Byte zuerst).
pub fn rtu_request_from_mbap(req: &[u8]) -> Vec<u8> {
    let body = req.get(6..).unwrap_or(&[]);
    let mut out = body.to_vec();
    out.extend_from_slice(&crc16_modbus(body).to_le_bytes());
    out
}

/// Ergebnis von [`parse_rtu_response`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtuParse {
    Incomplete,
    Error(String),
    /// Die Antwort als MBAP-Rahmen mit der TID der Anfrage.
    Frame(Vec<u8>),
}

/// `parseRtuResponse(buf, req)` (transport-modbus.js E12): RTU-Antwort gegen die MBAP-Anfrage prüfen.
pub fn parse_rtu_response(buf: &[u8], req: &[u8]) -> RtuParse {
    let (unit, fc) = (req[6], req[7]);
    let Some(&b0) = buf.first() else { return RtuParse::Incomplete };
    if b0 != unit {
        return RtuParse::Error(format!("Antwort von Unit-ID {b0}, erwartet {unit}"));
    }
    let Some(&rfc) = buf.get(1) else { return RtuParse::Incomplete };
    let len: usize = if rfc == (fc | 0x80) {
        5
    } else if rfc != fc {
        return RtuParse::Error(format!("Funktionscode {rfc} in der Antwort, erwartet {fc}"));
    } else if (1..=4).contains(&fc) {
        let Some(&count) = buf.get(2) else { return RtuParse::Incomplete };
        let quantity = usize::from(u16::from_be_bytes([req[10], req[11]]));
        let want = if fc <= 2 { quantity.div_ceil(8) } else { quantity * 2 };
        if usize::from(count) != want {
            return RtuParse::Error(format!("{count} Datenbytes in der Antwort, erwartet {want}"));
        }
        5 + want
    } else if matches!(fc, 5 | 6 | 15 | 16) {
        8
    } else {
        return RtuParse::Error(format!("Funktionscode {fc} wird über RTU nicht unterstützt"));
    };
    if buf.len() < len {
        return RtuParse::Incomplete;
    }
    if u16::from_le_bytes([buf[len - 2], buf[len - 1]]) != crc16_modbus(&buf[..len - 2]) {
        return RtuParse::Error("CRC falsch".into());
    }
    if buf.len() > len {
        return RtuParse::Error(format!("{} Byte nach dem Ende der Antwort", buf.len() - len));
    }
    if rfc == fc && fc >= 5 {
        let ack = u16::from_be_bytes([buf[2], buf[3]]);
        let want = u16::from_be_bytes([req[8], req[9]]);
        if ack != want {
            return RtuParse::Error(format!("Bestätigung für Register {ack}, erwartet {want}"));
        }
        if fc == 15 || fc == 16 {
            let (aq, rq) = (u16::from_be_bytes([buf[4], buf[5]]), u16::from_be_bytes([req[10], req[11]]));
            if aq != rq {
                return RtuParse::Error(format!("Bestätigung für {aq} Register, erwartet {rq}"));
            }
        }
    }
    let mut f = Vec::with_capacity(6 + len - 2);
    f.extend_from_slice(&req[0..2]);
    f.extend_from_slice(&0u16.to_be_bytes());
    f.extend_from_slice(&((len - 2) as u16).to_be_bytes());
    f.extend_from_slice(&buf[..len - 2]);
    RtuParse::Frame(f)
}

/// Datenstrom einer Modbus-Verbindung: TCP oder (in Tests) ein Speicher-Duplex.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

pub type BoxStream = Box<dyn Stream>;
pub type DialFuture = Pin<Box<dyn Future<Output = std::io::Result<BoxStream>> + Send>>;

/// Verbindungsaufbau. Vorgabe: TCP mit `TCP_NODELAY`; Tests setzen einen eigenen Wähler (Fake-Gerät, virtuelle Zeit).
#[derive(Clone)]
pub struct Dialer(Arc<dyn Fn(&str, u16) -> DialFuture + Send + Sync>);

impl Dialer {
    pub fn new(f: impl Fn(&str, u16) -> DialFuture + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    fn tcp() -> Self {
        Self::new(|host, port| {
            let host = host.to_string();
            Box::pin(async move {
                let s = TcpStream::connect((host.as_str(), port)).await?;
                let _ = s.set_nodelay(true);
                Ok(Box::new(s) as BoxStream)
            })
        })
    }
}

impl std::fmt::Debug for Dialer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dialer")
    }
}

/// Regeln der Anlagen-Verbindung (Node `pacingFor`/`framingFor`): Taktung (E7) und RTU über TCP (E12) je `host:port`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkRules {
    pub pacing: Vec<PacingRule>,
    pub rtu: Vec<RtuRule>,
    /// Gegenstellen (Host, Port), die nur eine Verbindung vertragen: ohne Takt und Rahmen trotzdem gemeinsamer Bus.
    pub shared: Vec<(String, u16)>,
}

/// [`LinkRules`] je Anfrage frisch aus der gültigen Konfig (Node `modbusPacingFromConfig(() => cfg)`).
#[derive(Clone)]
pub struct LinkRulesSource(Arc<dyn Fn() -> LinkRules + Send + Sync>);

impl LinkRulesSource {
    pub fn new(f: impl Fn() -> LinkRules + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
}

impl std::fmt::Debug for LinkRulesSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LinkRulesSource")
    }
}

/// Regel einer Verbindung.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct LinkRule {
    pacing: Option<Pacing>,
    rtu: bool,
    shared: bool,
}

impl LinkRule {
    fn any(self) -> bool {
        self.pacing.is_some() || self.rtu || self.shared
    }
}

/// Verbindungen und ihr Takt-Gedächtnis.
#[derive(Default)]
struct BusState {
    pool: std::sync::Mutex<HashMap<String, Conn>>,
    /// E7: Ende der letzten Anfrage je `host:port` – auf Pool-Ebene, damit der Abstand auch über einen Neuaufbau
    /// (Leerlauf, `drop_connections`, Zeitüberschreitung) hinweg gilt (Node `lastTransferEndAt`).
    last_end: Arc<std::sync::Mutex<HashMap<String, tokio::time::Instant>>>,
    /// E12: Ende der Ruhezeit nach einem RTU-Fehler (Pool-Ebene, `rtuQuietUntil`).
    quiet: Arc<std::sync::Mutex<HashMap<String, tokio::time::Instant>>>,
}

/// Gemeinsame Verbindungen mehrerer Clients zu getakteten, RTU- oder als `shared` benannten Gegenstellen. Node hat dafür einen Transport: Lesen
/// und Schreiben teilen sich eine Verbindung, eine Schlange und den Abstand. Eine zweite Verbindung zum selben
/// transparenten RS485-Gateway bekäme dessen serielle Bytes ebenfalls, zwei Anfragen träfen sich am Bus. Ungeregelte
/// Verbindungen (Modbus TCP ohne Takt) bleiben je Client eigen, außer der Client nennt einen `device_bus`.
#[derive(Clone, Default)]
pub struct SharedBus(Arc<BusState>);

impl SharedBus {
    /// Der Bus der Anlage in diesem Prozess (Poller und Schreibsenken).
    pub fn plant() -> Self {
        static PLANT: std::sync::OnceLock<SharedBus> = std::sync::OnceLock::new();
        PLANT.get_or_init(Self::default).clone()
    }

    /// Der Bus der Geräte (Wallbox, Heizstab, zweite GX u. a.): Lesen und Schreiben an dasselbe `host:port` teilen eine
    /// Verbindung, auch ohne Takt. Node hat je Gerät einen Transport für beide Richtungen; der AC THOR lässt nur einen
    /// Modbus-Teilnehmer zu (`services/devices/mypv.js:12–15`).
    pub fn devices() -> Self {
        static DEVICES: std::sync::OnceLock<SharedBus> = std::sync::OnceLock::new();
        DEVICES.get_or_init(Self::default).clone()
    }
}

impl std::fmt::Debug for SharedBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedBus")
    }
}

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub connect_timeout: Duration,
    pub idle_close: Duration,
    /// Nur-Lesen für diesen Client (zusätzlich zur Prozess-Sperre aus `guard`).
    pub read_only: bool,
    pub queue_cap: usize,
    /// Anfrage-Taktung je Verbindung (E7); leer = ungetaktet.
    pub pacing: Vec<PacingRule>,
    /// RTU über TCP je Verbindung (E12); leer = Modbus TCP.
    pub rtu: Vec<RtuRule>,
    /// Gegenstellen auf dem gemeinsamen Bus ([`LinkRules::shared`]).
    pub shared: Vec<(String, u16)>,
    /// Regeln je Anfrage statt der festen `pacing`/`rtu` (Schreibsenken: folgen der gültigen Konfig).
    pub rules: Option<LinkRulesSource>,
    /// Geregelte Verbindungen (Takt/RTU) mit anderen Clients teilen; `None` = eigene.
    pub bus: Option<SharedBus>,
    /// Bus für ungeregelte Verbindungen (Geräte): sie liegen dort statt je Client eigen; `None` = eigene.
    pub device_bus: Option<SharedBus>,
    /// Verbindungsaufbau; `None` = TCP.
    pub dialer: Option<Dialer>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_millis(5000),
            idle_close: Duration::from_millis(30_000),
            read_only: false,
            queue_cap: 256,
            pacing: Vec::new(),
            rtu: Vec::new(),
            shared: Vec::new(),
            rules: None,
            bus: None,
            device_bus: None,
            dialer: None,
        }
    }
}

/// Prüfung direkt vor dem Draht (nur bei Schreibrahmen).
struct WriteCheck {
    fence: Arc<AtomicU64>,
    generation: u64,
    deadline: Option<Instant>,
    read_only: bool,
}

struct Job {
    frame: Vec<u8>,
    timeout: Duration,
    reply: oneshot::Sender<Result<Vec<u8>, ModbusError>>,
    write: Option<WriteCheck>,
}

struct Conn {
    tx: mpsc::Sender<Job>,
    shutdown: watch::Sender<bool>,
    /// Eine Anfrage ist auf dem Draht (zwischen Senden und Ende). `drop_connections` setzt dann das Ende sofort
    /// (Node `destroy()` → `_markTransferEnd()` synchron), damit ein Nachfolger den Abstand nicht unterläuft.
    busy: Arc<std::sync::atomic::AtomicBool>,
    /// E12: Ruhezeit der zuletzt gesendeten RTU-Anfrage in ms (mit dem Aktor geteilt, für `drop_connections`).
    recovery: Arc<AtomicU64>,
    /// Regel, mit der der Aktor läuft (ändert sie sich, wird neu verbunden).
    rule: LinkRule,
}

type Reply = oneshot::Receiver<Result<Vec<u8>, ModbusError>>;

/// Ein Fehler, der vor dem Einreihen feststeht, kommt wie in Node erst nach einem Schritt der Laufzeit an (abgelehntes
/// Promise → Mikroaufgabe): gleichzeitig angestoßene Lesungen reihen ihre erste Anfrage vorher ein.
fn deferred_err(e: ModbusError) -> ReadFut {
    Box::pin(async move {
        tokio::task::yield_now().await;
        Err(e)
    })
}

struct Inner {
    own: BusState,
    tid: AtomicU32,
    opts: ClientOptions,
    dialer: Dialer,
    /// Feste Regeln (ohne `opts.rules`).
    fixed: HashMap<String, LinkRule>,
}

/// Erste Regel je Verbindung gilt; eine Taktung ganz ohne Wirkung zählt nicht (Node: normalize → null).
fn rule_table(r: &LinkRules) -> HashMap<String, LinkRule> {
    let mut m: HashMap<String, LinkRule> = HashMap::new();
    for p in &r.pacing {
        if p.pacing != Pacing::default() {
            m.entry(conn_key(&p.host, p.port)).or_default().pacing.get_or_insert(p.pacing);
        }
    }
    for x in &r.rtu {
        m.entry(conn_key(&x.host, x.port)).or_default().rtu = true;
    }
    for (host, port) in &r.shared {
        m.entry(conn_key(host, *port)).or_default().shared = true;
    }
    m
}

const MAX_FRAME: usize = 260;

type ReadFut = Pin<Box<dyn Future<Output = Result<Vec<u16>, ModbusError>> + Send>>;

fn conn_key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

impl Inner {
    fn next_tid(&self) -> u16 {
        // Node: (tidCounter++ & 0xffff) || 1
        let t = (self.tid.fetch_add(1, Ordering::Relaxed) & 0xffff) as u16;
        if t == 0 { 1 } else { t }
    }

    fn read_only(&self) -> bool {
        self.opts.read_only || guard::is_read_only()
    }

    fn rule_of(&self, key: &str) -> LinkRule {
        match &self.opts.rules {
            Some(f) => rule_table(&(f.0)()).get(key).copied().unwrap_or_default(),
            None => self.fixed.get(key).copied().unwrap_or_default(),
        }
    }

    /// Geregelte Verbindungen liegen auf dem gemeinsamen Bus, alle anderen beim Client.
    fn state_of(&self, rule: LinkRule) -> &BusState {
        match &self.opts.bus {
            Some(b) if rule.any() => &b.0,
            _ => self.opts.device_bus.as_ref().map_or(&self.own, |b| &b.0),
        }
    }

    fn pacing_of(&self, host: &str, port: u16) -> Option<Pacing> {
        self.rule_of(&conn_key(host, port)).pacing
    }

    fn enqueue(
        &self,
        host: &str,
        port: u16,
        frame: Vec<u8>,
        timeout_ms: Option<u64>,
        write: Option<WriteCheck>,
    ) -> Result<Reply, ModbusError> {
        self.enqueue_batch(host, port, vec![(frame, timeout_ms, write)]).pop().unwrap_or(Err(ModbusError::Closed))
    }

    /// Rahmen in einem Zug einreihen (unter einer Sperre): Teil-Anfragen einer zerlegten Lesung stehen direkt
    /// hintereinander, auch wenn andere Griffe gleichzeitig einreihen. Ergebnis je Rahmen.
    fn enqueue_batch(
        &self,
        host: &str,
        port: u16,
        frames: Vec<(Vec<u8>, Option<u64>, Option<WriteCheck>)>,
    ) -> Vec<Result<Reply, ModbusError>> {
        let key = conn_key(host, port);
        let rule = self.rule_of(&key);
        let state = self.state_of(rule);
        let mut pool = state.pool.lock().unwrap_or_else(|e| e.into_inner());
        // Anderer Rahmen oder Takt als bisher (Konfig geändert): alte Verbindung zu, neue mit der neuen Regel.
        if pool.get(&key).is_some_and(|c| c.rule != rule)
            && let Some(c) = pool.remove(&key)
        {
            state.close(&key, &c);
        }
        let mut out: Vec<Result<Reply, ModbusError>> = Vec::with_capacity(frames.len());
        for (frame, timeout_ms, write) in frames {
            // Ein Teil ließ sich nicht einreihen: die übrigen auch nicht (in Node leert nichts die Schlange während der
            // synchronen Schleife) – nie einen späteren Teil senden, dessen Antwort keiner mehr will.
            if let Some(Err(e)) = out.last() {
                let e = e.clone();
                out.push(Err(e));
                continue;
            }
            if let Some(fc) = guard::modbus_write_function_code(&frame) {
                if self.read_only() {
                    guard::note_blocked_write(&format!("Modbus fc={fc} an {host}:{port}"));
                    out.push(Err(ModbusError::ReadOnly(fc)));
                    continue;
                }
                if write.is_none() {
                    out.push(Err(ModbusError::NotARead(fc)));
                    continue;
                }
            }
            let (reply, rx) = oneshot::channel();
            let job = Job { frame, timeout: Duration::from_millis(timeout_ms.filter(|t| *t > 0).unwrap_or(1000)), reply, write };
            if !pool.get(&key).is_some_and(|c| !c.tx.is_closed()) {
                let (tx, rx) = mpsc::channel(self.opts.queue_cap.max(1));
                let (sd_tx, sd_rx) = watch::channel(false);
                let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let recovery = Arc::new(AtomicU64::new(RTU_RECOVERY_MIN_MS));
                let actor = Actor {
                    key: key.clone(),
                    host: host.to_string(),
                    port,
                    connect_timeout: self.opts.connect_timeout,
                    idle: self.opts.idle_close,
                    dialer: self.dialer.clone(),
                    pacing: rule.pacing,
                    last_end: state.last_end.clone(),
                    busy: busy.clone(),
                    rtu: rule.rtu,
                    quiet: state.quiet.clone(),
                    recovery: recovery.clone(),
                };
                tokio::spawn(actor.run(rx, sd_rx));
                pool.insert(key.clone(), Conn { tx, shutdown: sd_tx, busy, recovery, rule });
            }
            let Some(conn) = pool.get(&key) else {
                out.push(Err(ModbusError::Closed));
                continue;
            };
            out.push(
                conn.tx
                    .try_send(job)
                    .map_err(|e| match e {
                        mpsc::error::TrySendError::Full(_) => ModbusError::QueueFull,
                        mpsc::error::TrySendError::Closed(_) => ModbusError::Closed,
                    })
                    .map(|()| rx),
            );
        }
        out
    }

    /// Node `mbRequest(args, opts)`: nur FC 1–4; mit Registerdeckel (E7, FC 3/4) zerlegen – die Teil-Anfragen (Node
    /// `mbRequestOnce`, je eine TID) stehen direkt hintereinander in der Schlange, das Ergebnis ist ihre
    /// Aneinanderreihung, der erste Fehler gewinnt (`Promise.all`) – bzw. eine atomare Lesung ablehnen. TIDs nur für
    /// Anfragen, die eingereiht werden.
    fn start_read(&self, req: &ReadRequest, atomic: bool) -> ReadFut {
        let (unit, fc) = (req.unit_id, req.fc);
        if !(1..=4).contains(&fc) {
            return deferred_err(ModbusError::NotARead(fc));
        }
        let cap = if fc == 3 || fc == 4 { self.pacing_of(&req.host, req.port).map_or(0, |p| p.max_registers_per_request) } else { 0 };
        let (total, address) = (req.quantity, req.address);
        let mut parts: Vec<(u16, u16)> = vec![(address, total)];
        if cap > 0 && total > cap && u32::from(address) + u32::from(total) - 1 <= 0xffff {
            if atomic {
                return deferred_err(ModbusError::AtomicOverCap { total, address, cap });
            }
            parts = (0..total).step_by(usize::from(cap)).map(|off| (address + off, cap.min(total - off))).collect();
        }
        let parts: Vec<(u16, u16, u16)> = parts.into_iter().map(|(a, q)| (self.next_tid(), a, q)).collect();
        let frames = parts.iter().map(|(tid, a, q)| (encode_read(*tid, unit, fc, *a, *q), req.timeout_ms, None)).collect();
        let replies = self.enqueue_batch(&req.host, req.port, frames);
        // Eine Teil-Anfrage ließ sich nicht einreihen: Fehler sofort (nach einem Schritt), nicht erst nach den Antworten
        // der vorderen Teile; die schon eingereihten gehen trotzdem raus wie in Node.
        let mut rxs = Vec::with_capacity(replies.len());
        for r in replies {
            match r {
                Ok(rx) => rxs.push(rx),
                Err(e) => return deferred_err(e),
            }
        }
        Box::pin(async move {
            let mut out = Vec::with_capacity(usize::from(total));
            for (rx, (tid, _, q)) in rxs.into_iter().zip(parts) {
                let resp = rx.await.map_err(|_| ModbusError::Closed)??;
                out.extend(decode_read_response(&resp, tid, unit, fc, q)?);
            }
            Ok(out)
        })
    }

    /// Alle Verbindungen schließen: Aktoren beenden, laufende und wartende Anfragen scheitern. Auf dem gemeinsamen Bus
    /// nur die Verbindungen, für die dieser Client eine Regel hat (Node: derselbe Transport, also auch wartende Writes).
    fn drop_connections(&self) -> usize {
        let mut n = self.own.drain(|_| true);
        if let Some(bus) = &self.opts.bus {
            let live = self.opts.rules.as_ref().map(|f| rule_table(&(f.0)()));
            let table = live.as_ref().unwrap_or(&self.fixed);
            n += bus.0.drain(|key| table.contains_key(key));
        }
        if let Some(bus) = &self.opts.device_bus {
            n += bus.0.drain(|_| true);
        }
        n
    }
}

impl BusState {
    fn drain(&self, which: impl Fn(&str) -> bool) -> usize {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = pool.keys().filter(|k| which(k)).cloned().collect();
        for key in &keys {
            if let Some(c) = pool.remove(key) {
                self.close(key, &c);
            }
        }
        keys.len()
    }

    /// Eine Verbindung abbauen (schon aus dem Pool genommen).
    fn close(&self, key: &str, c: &Conn) {
        // E7: eine laufende Anfrage endet jetzt (Node `destroy()`), nicht erst, wenn der alte Aktor dran ist.
        if c.busy.swap(false, Ordering::SeqCst) {
            let now = tokio::time::Instant::now();
            if let Ok(mut m) = self.last_end.lock() {
                m.insert(key.to_string(), now);
            }
            // E12: die Antwort einer abgebrochenen RTU-Anfrage kann noch am Bus sein – Ruhezeit (Node destroy()).
            if c.rule.rtu
                && let Ok(mut q) = self.quiet.lock()
            {
                let until = now + Duration::from_millis(c.recovery.load(Ordering::SeqCst));
                if q.get(key).is_none_or(|u| until > *u) {
                    q.insert(key.to_string(), until);
                }
            }
        }
        let _ = c.shutdown.send(true);
    }
}

/// Modbus-TCP-Client mit Verbindungs-Pool. Bewusst **nicht** klonbar: der Schreib-Griff entsteht
/// genau einmal über [`split`](Self::split).
pub struct ModbusClient {
    inner: Arc<Inner>,
}

/// Lese-Griff (klonbar). Treiber bekommen nur diesen Typ.
#[derive(Clone)]
pub struct ModbusReader {
    inner: Arc<Inner>,
}

/// Schreib-Griff – gehört dem Schreibtor. Nicht klonbar.
pub struct ModbusWriter {
    inner: Arc<Inner>,
    fence: Arc<AtomicU64>,
}

impl ModbusClient {
    pub fn new(opts: ClientOptions) -> Self {
        let dialer = opts.dialer.clone().unwrap_or_else(Dialer::tcp);
        let fixed = rule_table(&LinkRules { pacing: opts.pacing.clone(), rtu: opts.rtu.clone(), shared: opts.shared.clone() });
        Self { inner: Arc::new(Inner { own: BusState::default(), tid: AtomicU32::new(1), opts, dialer, fixed }) }
    }

    /// Nur-Lese-Client ohne Schreib-Griff (Treiber, Messbetrieb).
    pub fn read_only(opts: ClientOptions) -> ModbusReader {
        Self::new(opts).reader()
    }

    pub fn reader(&self) -> ModbusReader {
        ModbusReader { inner: self.inner.clone() }
    }

    /// Lese- und Schreib-Griff trennen (einmal beim Verdrahten; der Client ist danach weg).
    pub fn split(self) -> (ModbusReader, ModbusWriter) {
        (ModbusReader { inner: self.inner.clone() }, ModbusWriter { inner: self.inner, fence: Arc::new(AtomicU64::new(0)) })
    }
}

impl ModbusReader {
    pub async fn read(&self, req: &ReadRequest) -> Result<Vec<u16>, ModbusError> {
        self.inner.start_read(req, false).await
    }

    /// Reiht die Anfrage **sofort** ein und gibt die Antwort als Future zurück (Reihenfolge der
    /// Aufrufe = Reihenfolge auf dem Draht). Über dem Registerdeckel der Verbindung (E7) in Teil-Anfragen zerlegt.
    pub fn start_read(&self, req: &ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, ModbusError>> + Send + use<> {
        self.inner.start_read(req, false)
    }

    /// Wie [`start_read`](Self::start_read), aber atomar (Node `opts.atomic`): ein Messzeitpunkt, nie zerlegt – über
    /// dem Registerdeckel [`ModbusError::AtomicOverCap`].
    pub fn start_read_atomic(&self, req: &ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, ModbusError>> + Send + use<> {
        self.inner.start_read(req, true)
    }

    pub fn drop_connections(&self) -> usize {
        self.inner.drop_connections()
    }
}

impl ModbusWriter {
    /// Aktuelle Generation (das Schreibtor hält sie bei der Zulassung einer Absicht fest).
    pub fn generation(&self) -> u64 {
        self.fence.load(Ordering::SeqCst)
    }

    /// `generation`: bei der Zulassung festgehaltene Generation (`None` = jetzt).
    fn check(&self, deadline: Option<Instant>, generation: Option<u64>) -> WriteCheck {
        WriteCheck {
            fence: self.fence.clone(),
            generation: generation.unwrap_or_else(|| self.fence.load(Ordering::SeqCst)),
            deadline,
            read_only: self.inner.opts.read_only,
        }
    }

    /// Not-Halt: Generation erhöhen. Alle bis jetzt eingereihten Writes werden vor dem Senden verworfen.
    pub fn fence(&self) -> u64 {
        self.fence.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// `mbWriteSingle` (FC 6).
    pub async fn write_single(
        &self,
        host: &str,
        port: u16,
        unit_id: u8,
        address: u16,
        value: u16,
        timeout_ms: Option<u64>,
        deadline: Option<Instant>,
        generation: Option<u64>,
    ) -> Result<(), ModbusError> {
        let tid = self.inner.next_tid();
        let mut f = Vec::with_capacity(12);
        f.extend_from_slice(&tid.to_be_bytes());
        f.extend_from_slice(&0u16.to_be_bytes());
        f.extend_from_slice(&6u16.to_be_bytes());
        f.push(unit_id);
        f.push(6);
        f.extend_from_slice(&address.to_be_bytes());
        f.extend_from_slice(&value.to_be_bytes());
        let rx = self.inner.enqueue(host, port, f, timeout_ms, Some(self.check(deadline, generation)))?;
        let r = rx.await.map_err(|_| ModbusError::Closed)??;
        check_write_ack(&r, tid, unit_id, 6, address)
    }

    /// `mbWriteCoil` (FC 5, Write Single Coil): ein = 0xFF00, aus = 0x0000; die Antwort spiegelt Adresse und Wert
    /// (Node `transport-modbus.js` `mbWriteCoil`, Phoenix EV Charge Control Coil 400).
    #[allow(clippy::too_many_arguments)]
    pub async fn write_coil(
        &self,
        host: &str,
        port: u16,
        unit_id: u8,
        address: u16,
        on: bool,
        timeout_ms: Option<u64>,
        deadline: Option<Instant>,
        generation: Option<u64>,
    ) -> Result<(), ModbusError> {
        let tid = self.inner.next_tid();
        let mut f = Vec::with_capacity(12);
        f.extend_from_slice(&tid.to_be_bytes());
        f.extend_from_slice(&0u16.to_be_bytes());
        f.extend_from_slice(&6u16.to_be_bytes());
        f.push(unit_id);
        f.push(5);
        f.extend_from_slice(&address.to_be_bytes());
        f.extend_from_slice(&(if on { 0xff00u16 } else { 0 }).to_be_bytes());
        let rx = self.inner.enqueue(host, port, f, timeout_ms, Some(self.check(deadline, generation)))?;
        let r = rx.await.map_err(|_| ModbusError::Closed)??;
        check_write_ack(&r, tid, unit_id, 5, address)
    }

    /// `mbWriteMultiple` (FC 16).
    pub async fn write_multiple(
        &self,
        host: &str,
        port: u16,
        unit_id: u8,
        address: u16,
        words: &[u16],
        timeout_ms: Option<u64>,
        deadline: Option<Instant>,
        generation: Option<u64>,
    ) -> Result<(), ModbusError> {
        if words.is_empty() {
            return Err(ModbusError::BadWrite("empty values"));
        }
        if words.len() > 123 {
            return Err(ModbusError::BadWrite("too many values"));
        }
        let tid = self.inner.next_tid();
        let n = words.len() as u16;
        let mut f = Vec::with_capacity(13 + words.len() * 2);
        f.extend_from_slice(&tid.to_be_bytes());
        f.extend_from_slice(&0u16.to_be_bytes());
        f.extend_from_slice(&(7 + n * 2).to_be_bytes());
        f.push(unit_id);
        f.push(16);
        f.extend_from_slice(&address.to_be_bytes());
        f.extend_from_slice(&n.to_be_bytes());
        f.push((n * 2) as u8);
        for w in words {
            f.extend_from_slice(&w.to_be_bytes());
        }
        let rx = self.inner.enqueue(host, port, f, timeout_ms, Some(self.check(deadline, generation)))?;
        let r = rx.await.map_err(|_| ModbusError::Closed)??;
        check_write_ack(&r, tid, unit_id, 16, address)?;
        if u16::from_be_bytes([r[10], r[11]]) != n {
            return Err(ModbusError::InvalidWriteAck);
        }
        Ok(())
    }
}

/// Verbindungsfehler im Wortlaut von Node/libuv (`connect ECONNREFUSED 127.0.0.1:502`): Fehlertexte in Scan-Zeilen
/// und Zuständen stimmen dann überein, und die Einordnung nach Code (`ECONNREFUSED` …) greift. Unbekannte Arten
/// behalten den Rust-Text.
pub fn node_connect_error(e: &std::io::Error, host: &str, port: u16) -> String {
    use std::io::ErrorKind as K;
    let code = match e.kind() {
        K::ConnectionRefused => "ECONNREFUSED",
        K::ConnectionReset => "ECONNRESET",
        K::TimedOut => "ETIMEDOUT",
        K::HostUnreachable => "EHOSTUNREACH",
        K::NetworkUnreachable => "ENETUNREACH",
        K::AddrNotAvailable => "EADDRNOTAVAIL",
        _ => return e.to_string(),
    };
    let h = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    format!("connect {code} {h}:{port}")
}

pub fn encode_read(tid: u16, unit_id: u8, fc: u8, address: u16, quantity: u16) -> Vec<u8> {
    let mut f = Vec::with_capacity(12);
    f.extend_from_slice(&tid.to_be_bytes());
    f.extend_from_slice(&0u16.to_be_bytes());
    f.extend_from_slice(&6u16.to_be_bytes());
    f.push(unit_id);
    f.push(fc);
    f.extend_from_slice(&address.to_be_bytes());
    f.extend_from_slice(&quantity.to_be_bytes());
    f
}

/// Antwortprüfung wie `mbRequest(...).then(frame => …)`, zusätzlich: es müssen genau `quantity`
/// Register (bei FC 1/2: ⌈quantity/8⌉ Bytes) kommen – sonst Fehler statt fehlender Wörter.
pub fn decode_read_response(frame: &[u8], tid: u16, unit_id: u8, fc: u8, quantity: u16) -> Result<Vec<u16>, ModbusError> {
    if frame.len() < 8 {
        return Err(ModbusError::InvalidResponse);
    }
    let r_tid = u16::from_be_bytes([frame[0], frame[1]]);
    let pid = u16::from_be_bytes([frame[2], frame[3]]);
    let unit = frame[6];
    let r_fc = frame[7];
    if pid != 0 || unit != unit_id || r_tid != tid {
        return Err(ModbusError::InvalidResponse);
    }
    if r_fc & 0x80 == 0x80 {
        return Err(ModbusError::Exception(frame.get(8).copied().unwrap_or(0)));
    }
    if r_fc != fc {
        return Err(ModbusError::UnexpectedFc(r_fc));
    }
    let byte_count = usize::from(frame.get(8).copied().unwrap_or(0));
    let data = frame.get(9..).unwrap_or(&[]);
    let want_bytes = if fc <= 2 { usize::from(quantity).div_ceil(8) } else { usize::from(quantity) * 2 };
    if byte_count != want_bytes || data.len() < want_bytes {
        let got = (byte_count.min(data.len()) / 2) as u16;
        return Err(ModbusError::ShortResponse { want: quantity, got });
    }
    Ok(data[..want_bytes].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect())
}

fn check_write_ack(frame: &[u8], tid: u16, unit_id: u8, fc: u8, address: u16) -> Result<(), ModbusError> {
    if frame.len() < 8 {
        return Err(ModbusError::InvalidWriteAck);
    }
    let r_tid = u16::from_be_bytes([frame[0], frame[1]]);
    let pid = u16::from_be_bytes([frame[2], frame[3]]);
    if pid != 0 || frame[6] != unit_id || r_tid != tid {
        return Err(ModbusError::InvalidWriteAck);
    }
    if frame[7] & 0x80 == 0x80 {
        return Err(ModbusError::Exception(frame.get(8).copied().unwrap_or(0)));
    }
    if frame[7] != fc || frame.len() < 12 {
        return Err(ModbusError::InvalidWriteAck);
    }
    if u16::from_be_bytes([frame[8], frame[9]]) != address {
        return Err(ModbusError::InvalidWriteAck);
    }
    Ok(())
}

async fn read_frame(s: &mut BoxStream) -> Result<Vec<u8>, ModbusError> {
    let mut head = [0u8; 7];
    s.read_exact(&mut head).await.map_err(|_| ModbusError::Closed)?;
    let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
    let total = 6 + len;
    if len == 0 || total > MAX_FRAME {
        return Err(ModbusError::InvalidResponse);
    }
    let mut f = vec![0u8; total];
    f[..7].copy_from_slice(&head);
    s.read_exact(&mut f[7..]).await.map_err(|_| ModbusError::Closed)?;
    Ok(f)
}

/// E12: RTU-Antwort lesen, bis sie vollständig ist oder nicht passt.
async fn read_rtu(s: &mut BoxStream, req: &[u8]) -> Result<Vec<u8>, ModbusError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 300];
    loop {
        match parse_rtu_response(&buf, req) {
            RtuParse::Frame(f) => return Ok(f),
            RtuParse::Error(e) => return Err(ModbusError::Rtu(e)),
            RtuParse::Incomplete => {
                let n = s.read(&mut tmp).await.map_err(|_| ModbusError::Closed)?;
                if n == 0 {
                    return Err(ModbusError::Closed);
                }
                buf.extend_from_slice(&tmp[..n]);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drain {
    Empty,
    Bytes,
    Closed,
}

/// Liegen ohne offene Anfrage schon Bytes an (oder ist die Verbindung zu)? Ohne zu warten lesen und verwerfen.
fn drain_now(s: &mut BoxStream) -> Drain {
    let mut tmp = [0u8; 300];
    let mut out = Drain::Empty;
    loop {
        match futures_now(s.read(&mut tmp)) {
            None => return out,
            Some(Ok(0) | Err(_)) => return Drain::Closed,
            Some(Ok(_)) => out = Drain::Bytes,
        }
    }
}

enum Idle {
    Bytes,
    Closed,
}

/// Auf Bytes ohne offene Anfrage warten (nur `watch`, sonst nie fertig): Bytes werden verworfen.
async fn idle_read(s: Option<&mut BoxStream>, watch: bool) -> Idle {
    let Some(s) = s.filter(|_| watch) else { return std::future::pending().await };
    let mut tmp = [0u8; 300];
    match s.read(&mut tmp).await {
        Ok(0) | Err(_) => Idle::Closed,
        Ok(_) => Idle::Bytes,
    }
}

/// Ein Future genau einmal abfragen (ohne zu warten).
fn futures_now<F: Future>(f: F) -> Option<F::Output> {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(v) => Some(v),
        std::task::Poll::Pending => None,
    }
}

/// Wartende Anfragen abbrechen. Sie gingen nie auf den Draht → `Unsent`.
fn fail_queued(rx: &mut mpsc::Receiver<Job>, err: &ModbusError) {
    while let Ok(j) = rx.try_recv() {
        let _ = j.reply.send(Err(ModbusError::Unsent(err.to_string())));
    }
}

/// Zweite Sperre direkt vor dem Draht. `Some(err)` = nicht senden.
fn pre_wire_check(job: &Job) -> Option<ModbusError> {
    let w = job.write.as_ref()?;
    let fc = guard::modbus_write_function_code(&job.frame).unwrap_or(0);
    if w.read_only || guard::is_read_only() {
        guard::note_blocked_write(&format!("Modbus fc={fc} (vor dem Draht)"));
        return Some(ModbusError::ReadOnly(fc));
    }
    if w.fence.load(Ordering::SeqCst) != w.generation {
        return Some(ModbusError::Fenced);
    }
    if w.deadline.is_some_and(|d| Instant::now() > d) {
        return Some(ModbusError::Expired);
    }
    None
}

/// Verbindungs-Task einer `host:port`-Verbindung: besitzt den Socket, arbeitet die Schlange strikt nacheinander ab.
struct Actor {
    key: String,
    host: String,
    port: u16,
    connect_timeout: Duration,
    idle: Duration,
    dialer: Dialer,
    pacing: Option<Pacing>,
    last_end: Arc<std::sync::Mutex<HashMap<String, tokio::time::Instant>>>,
    busy: Arc<std::sync::atomic::AtomicBool>,
    rtu: bool,
    quiet: Arc<std::sync::Mutex<HashMap<String, tokio::time::Instant>>>,
    /// Ruhezeit der zuletzt gesendeten RTU-Anfrage in ms (Bytes ohne offene Anfrage, Abbau).
    recovery: Arc<AtomicU64>,
}

/// `rtuRecoveryMs(entry)`: Zeitlimit der Anfrage, mindestens 1 s, höchstens 60 s.
fn rtu_recovery(timeout: Duration) -> Duration {
    timeout.clamp(Duration::from_millis(RTU_RECOVERY_MIN_MS), Duration::from_millis(RTU_RECOVERY_MAX_MS))
}

impl Actor {
    /// E7: eine Anfrage ist zu Ende (Antwort, Fehler, Zeitüberschreitung) – Bezugspunkt für den Mindestabstand.
    fn mark_end(&self) {
        if let Ok(mut m) = self.last_end.lock() {
            m.insert(self.key.clone(), tokio::time::Instant::now());
        }
    }

    fn recovery(&self) -> Duration {
        Duration::from_millis(self.recovery.load(Ordering::SeqCst))
    }

    /// E12: Ruhezeit starten; `extend` verlängert eine laufende (nach einem Fehler), sonst nur, wenn keine läuft.
    fn start_quiet(&self, d: Duration, extend: bool) {
        if let Ok(mut q) = self.quiet.lock() {
            let now = tokio::time::Instant::now();
            let until = now + d;
            let cur = q.get(&self.key).copied();
            if if extend { cur.is_none_or(|c| until > c) } else { cur.is_none_or(|c| c <= now) } {
                q.insert(self.key.clone(), until);
            }
        }
    }

    /// E7/E12: frühester Sendezeitpunkt (Node `_next`): Pause nach dem Aufbau, Abstand zum Ende der letzten Anfrage
    /// (RTU mindestens 50 ms), Ende einer RTU-Ruhezeit. Ohne Taktung und ohne RTU: sofort.
    fn ready_at(&self, connected_at: tokio::time::Instant) -> Option<tokio::time::Instant> {
        let now = tokio::time::Instant::now();
        let quiet = if self.rtu {
            let mut q = self.quiet.lock().ok()?;
            match q.get(&self.key).copied() {
                Some(u) if u <= now => {
                    q.remove(&self.key);
                    None
                }
                u => u,
            }
        } else {
            None
        };
        if self.pacing.is_none() && quiet.is_none() && !self.rtu {
            return None;
        }
        let gap = self.pacing.map_or(0, |p| p.min_request_gap_ms);
        let gap = if self.rtu { gap.max(RTU_MIN_GAP_MS) } else { gap };
        let mut ready = self.pacing.map(|p| connected_at + Duration::from_millis(p.connect_delay_ms));
        if let Some(end) = self.last_end.lock().ok().and_then(|m| m.get(&self.key).copied()) {
            let e = end + Duration::from_millis(gap);
            ready = Some(ready.map_or(e, |r| r.max(e)));
        }
        if let Some(q) = quiet {
            ready = Some(ready.map_or(q, |r| r.max(q)));
        }
        Some(ready.unwrap_or(now))
    }

    async fn run(self, mut rx: mpsc::Receiver<Job>, mut shutdown: watch::Receiver<bool>) {
        let mut sock: Option<BoxStream> = None;
        let mut connected_at = tokio::time::Instant::now();
        // E12: eine Anfrage, deren schon bestehende Verbindung beim Senden als geschlossen auffällt (Ende im Leerlauf):
        // genau einmal mit neuer Verbindung weiter (Node baut nach `close` ohne Anfrage neu auf).
        let mut carry: Option<Job> = None;
        // Leerlauf-Frist ab der letzten eigenen Anfrage; fremde Bytes verlängern sie nicht.
        let mut idle_at: Option<tokio::time::Instant> = None;
        'next: loop {
            let (job, carried) = match self.next_job(&mut sock, &mut idle_at, &mut carry, &mut rx, &mut shutdown).await {
                Next::Job(j, carried) => (j, carried),
                Next::Again => continue 'next,
                Next::Stop => return,
            };
            if *shutdown.borrow() {
                let _ = job.reply.send(Err(ModbusError::PoolCleanup));
                fail_queued(&mut rx, &ModbusError::PoolCleanup);
                return;
            }
            if let Some(e) = pre_wire_check(&job) {
                let _ = job.reply.send(Err(e));
                continue;
            }
            let fresh = sock.is_none();
            let Some(job) = self.connect_if_needed(&mut sock, &mut connected_at, job, &mut rx).await else { continue };
            // E7/E12: auf den Takt der Verbindung warten. RTU: fremde Bytes in der Wartezeit verwerfen (Ruhezeit ab
            // Eintreffen, falls keine läuft), Ende der Verbindung → neu verbinden. Ein in der Wartezeit überholter Write
            // geht danach nicht raus; ein Abbau beendet das Warten sofort.
            let mut waited = false;
            loop {
                if self.rtu
                    && let Some(s) = sock.as_mut()
                {
                    match drain_now(s) {
                        // Verbindung, die schon vor dieser Anfrage bestand, ist zu (Ende im Leerlauf): einmal neu
                        // verbinden. Sonst wie Node `_fail`: diese und alle wartenden Anfragen scheitern.
                        Drain::Closed if !fresh && !carried && !waited => {
                            sock = None;
                            carry = Some(job);
                            continue 'next;
                        }
                        Drain::Closed => {
                            sock = None;
                            let _ = job.reply.send(Err(ModbusError::Closed));
                            fail_queued(&mut rx, &ModbusError::Closed);
                            continue 'next;
                        }
                        Drain::Bytes => self.start_quiet(self.recovery(), false),
                        Drain::Empty => {}
                    }
                }
                let Some(ready) = self.ready_at(connected_at).filter(|r| *r > tokio::time::Instant::now()) else { break };
                waited = true;
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => {
                        let _ = job.reply.send(Err(ModbusError::PoolCleanup));
                        fail_queued(&mut rx, &ModbusError::PoolCleanup);
                        return;
                    }
                    ev = idle_read(sock.as_mut(), self.rtu) => match ev {
                        Idle::Bytes => self.start_quiet(self.recovery(), false),
                        // Ende während der Wartezeit: wie Node `_fail` – diese und alle wartenden Anfragen scheitern.
                        Idle::Closed => {
                            sock = None;
                            let _ = job.reply.send(Err(ModbusError::Closed));
                            fail_queued(&mut rx, &ModbusError::Closed);
                            continue 'next;
                        }
                    },
                    _ = tokio::time::sleep_until(ready) => {}
                }
            }
            if waited && let Some(e) = pre_wire_check(&job) {
                let _ = job.reply.send(Err(e));
                continue;
            }
            // E12: Unit-ID 0 ist am RS485-Bus ein Broadcast (jedes Gerät führt einen Write aus) – nie senden.
            if self.rtu && job.frame.get(6) == Some(&0) {
                let _ = job.reply.send(Err(ModbusError::RtuBroadcast));
                continue;
            }
            if !self.exchange(&mut sock, job, &mut rx, &mut shutdown).await {
                return;
            }
        }
    }

    /// Wartet auf den nächsten Auftrag: übernommener Auftrag zuerst, sonst Warteschlange bis zur Leerlauf-Frist;
    /// im Leerlauf wird eine offene Verbindung mitgelesen.
    async fn next_job(
        &self,
        sock: &mut Option<BoxStream>,
        idle_at: &mut Option<tokio::time::Instant>,
        carry: &mut Option<Job>,
        rx: &mut mpsc::Receiver<Job>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Next {
        match carry.take() {
            Some(j) => Next::Job(j, true),
            None => {
                let open = sock.is_some();
                let deadline = *idle_at.get_or_insert_with(|| tokio::time::Instant::now() + self.idle);
                // E12: eine offene RTU-Verbindung wird auch im Leerlauf gelesen (Node `data`/`close` ohne Anfrage):
                // fremde Bytes verwerfen und Ruhezeit ab Eintreffen, Ende der Verbindung → neu verbinden.
                // Auch Modbus-TCP: Node entfernt die Verbindung im `close`-Handler schon im Leerlauf, der nächste Auftrag
                // baut neu auf (Befund P1 03-aktoren). Fremde Bytes zählen nur bei RTU (Ruhezeit).
                let watch = open;
                let got = tokio::select! {
                    biased;
                    _ = shutdown.changed() => {
                        fail_queued(rx, &ModbusError::PoolCleanup);
                        return Next::Stop;
                    }
                    ev = idle_read(sock.as_mut(), watch) => {
                        match ev {
                            Idle::Bytes => {
                                if self.rtu {
                                    self.start_quiet(self.recovery(), false);
                                }
                            }
                            Idle::Closed => {
                                *sock = None;
                                *idle_at = None;
                            }
                        }
                        return Next::Again;
                    }
                    j = async {
                        if open { tokio::time::timeout_at(deadline, rx.recv()).await.ok() } else { Some(rx.recv().await) }
                    } => j,
                };
                *idle_at = None;
                match got {
                    None => {
                        *sock = None; // Leerlauf → zu (Node MB_IDLE_MS)
                        Next::Again
                    }
                    Some(None) => Next::Stop,
                    Some(Some(j)) => Next::Job(j, false),
                }
            }
        }
    }

    /// Baut die Verbindung auf, falls keine besteht. `None`: der Auftrag ist beantwortet (Fehler), nächster Durchlauf.
    async fn connect_if_needed(
        &self,
        sock: &mut Option<BoxStream>,
        connected_at: &mut tokio::time::Instant,
        job: Job,
        rx: &mut mpsc::Receiver<Job>,
    ) -> Option<Job> {
        if sock.is_none() {
            match tokio::time::timeout(self.connect_timeout, (self.dialer.0)(&self.host, self.port)).await {
                Ok(Ok(s)) => {
                    *sock = Some(s);
                    *connected_at = tokio::time::Instant::now();
                }
                Ok(Err(e)) => {
                    let err = ModbusError::Io(node_connect_error(&e, &self.host, self.port));
                    let _ = job.reply.send(Err(err.clone()));
                    fail_queued(rx, &err);
                    return None;
                }
                Err(_) => {
                    let _ = job.reply.send(Err(ModbusError::ConnectTimeout));
                    fail_queued(rx, &ModbusError::ConnectTimeout);
                    return None;
                }
            }
            // Verbindungsaufbau kann dauern: unmittelbar vor dem Draht noch einmal prüfen.
            if let Some(e) = pre_wire_check(&job) {
                let _ = job.reply.send(Err(e));
                return None;
            }
        }
        Some(job)
    }

    /// Sendet den Rahmen und liest die Antwort. `false`: der Abbau lief, die Schleife endet.
    async fn exchange(
        &self,
        sock: &mut Option<BoxStream>,
        job: Job,
        rx: &mut mpsc::Receiver<Job>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> bool {
        let Some(s) = sock.as_mut() else { return true };
        let started = Instant::now();
        let rtu = self.rtu;
        if rtu {
            self.recovery.store(rtu_recovery(job.timeout).as_millis() as u64, Ordering::SeqCst);
        }
        self.busy.store(true, Ordering::SeqCst);
        let res = tokio::select! {
            biased;
            _ = shutdown.changed() => {
                // Das Ende hat `drop_connections` schon gesetzt (busy); sonst (Pool weg) hier.
                if self.busy.swap(false, Ordering::SeqCst) {
                    self.mark_end();
                    if rtu {
                        self.start_quiet(self.recovery(), true);
                    }
                }
                let _ = job.reply.send(Err(ModbusError::PoolCleanup));
                fail_queued(rx, &ModbusError::PoolCleanup);
                return false;
            }
            r = tokio::time::timeout(job.timeout, async {
                if rtu {
                    s.write_all(&rtu_request_from_mbap(&job.frame)).await.map_err(|_| ModbusError::Closed)?;
                    read_rtu(s, &job.frame).await
                } else {
                    s.write_all(&job.frame).await.map_err(|_| ModbusError::Closed)?;
                    read_frame(s).await
                }
            }) => r,
        };
        self.mark_end();
        self.busy.store(false, Ordering::SeqCst);
        match res {
            Ok(Ok(frame)) => {
                let _ = job.reply.send(Ok(frame));
            }
            Ok(Err(e @ ModbusError::Rtu(_))) => {
                // Antwort passt nicht: diese Anfrage scheitert, Socket verwerfen, Ruhezeit; Schlange läuft weiter.
                *sock = None;
                self.start_quiet(self.recovery(), true);
                let _ = job.reply.send(Err(e));
            }
            Ok(Err(e)) => {
                *sock = None;
                if rtu {
                    self.start_quiet(self.recovery(), true);
                }
                let _ = job.reply.send(Err(e.clone()));
                fail_queued(rx, &e);
            }
            Err(_) => {
                tracing::debug!(host = %self.host, port = self.port, waited_ms = started.elapsed().as_millis() as u64, "modbus timeout");
                *sock = None;
                if rtu {
                    self.start_quiet(self.recovery(), true);
                }
                let _ = job.reply.send(Err(ModbusError::Timeout));
            }
        }
        true
    }
}

/// Ergebnis von `Actor::next_job`.
enum Next {
    Job(Job, bool),
    Again,
    Stop,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_modbus_pruefwert() {
        // RevEng-Katalog CRC-16/MODBUS: check = 0x4B37.
        assert_eq!(crc16_modbus(b"123456789"), 0x4b37);
        // Lese-Anfrage Unit 1, FC 3, 100, 2 → CRC Low-Byte zuerst.
        let rtu = rtu_request_from_mbap(&encode_read(7, 1, 3, 100, 2));
        assert_eq!(&rtu[..6], &[1, 3, 0, 100, 0, 2]);
        assert_eq!(u16::from_le_bytes([rtu[6], rtu[7]]), crc16_modbus(&rtu[..6]));
    }

    #[test]
    fn rahmen_wie_node() {
        assert_eq!(encode_read(1, 100, 4, 820, 3), vec![0, 1, 0, 0, 0, 6, 100, 4, 3, 52, 0, 3]);
    }

    #[test]
    fn antwortpruefung() {
        let ok = [0, 7, 0, 0, 0, 7, 100, 4, 4, 0x12, 0x34, 0xff, 0xff];
        assert_eq!(decode_read_response(&ok, 7, 100, 4, 2), Ok(vec![0x1234, 0xffff]));
        assert_eq!(decode_read_response(&ok, 8, 100, 4, 2), Err(ModbusError::InvalidResponse));
        assert_eq!(decode_read_response(&ok, 7, 1, 4, 2), Err(ModbusError::InvalidResponse));
        assert_eq!(decode_read_response(&ok, 7, 100, 3, 2), Err(ModbusError::UnexpectedFc(4)));
        let exc = [0, 7, 0, 0, 0, 3, 100, 0x84, 2];
        assert_eq!(decode_read_response(&exc, 7, 100, 4, 1), Err(ModbusError::Exception(2)));
    }

    #[test]
    fn zu_kurze_antwort_ist_ein_fehler_nie_null_watt() {
        // Zähler 820–822 angefragt, nur ein Register geliefert: Node machte daraus L2 = L3 = 0 W
        // bei „Zähler ok“. Hier ein Fehler – der Zähler gilt dann als gestört.
        let short = [0, 7, 0, 0, 0, 5, 100, 4, 2, 0, 5];
        assert_eq!(decode_read_response(&short, 7, 100, 4, 3), Err(ModbusError::ShortResponse { want: 3, got: 1 }));
        // Byte-Anzahl stimmt, aber Rahmen abgeschnitten.
        let cut = [0, 7, 0, 0, 0, 9, 100, 4, 6, 0, 5, 0, 6];
        assert!(matches!(decode_read_response(&cut, 7, 100, 4, 3), Err(ModbusError::ShortResponse { .. })));
        // Zu lang ist ebenso falsch.
        let long = [0, 7, 0, 0, 0, 7, 100, 4, 4, 0, 5, 0, 6];
        assert!(matches!(decode_read_response(&long, 7, 100, 4, 1), Err(ModbusError::ShortResponse { .. })));
    }
}
