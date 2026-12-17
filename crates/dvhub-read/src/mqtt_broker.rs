//! Eingebetteter MQTT-Broker (Node: aedes in `services/mqtt/index.js` @84694cce), schlank auf dem MQTT-3.1.1-Codec
//! von `rumqttc` (`mqttbytes::v4`) – keine weitere Abhängigkeit (`dvhub`: `rumqttd` zu schwer für kleine Boards).
//!
//! Umfang = was DVhub und seine Lieferanten (Home Assistant, Loxone, Node-RED-Brücken, der eigene Hub- und
//! Transport-Client) am eingebetteten Broker nutzen, Verhalten wie aedes mit Standard-Optionen:
//! * lauscht **nur auf 127.0.0.1** (T-04-02), Port aus `mqtt.embeddedBroker.port` (Standard 1883); belegt → Warnung,
//!   DVhub läuft ohne eingebetteten Broker weiter;
//! * jeder Client darf verbinden (aedes: `authenticate` erlaubt alle), leere Client-ID bekommt eine erzeugte; ein
//!   zweiter Client mit derselben ID löst den ersten ab;
//! * PUBLISH QoS 0/1/2 (PUBACK bzw. PUBREC/PUBREL/PUBCOMP), Zustellung mit min(QoS Nachricht, QoS Abo), je Client
//!   einmal (höchste passende QoS), Wildcards `+`/`#` (`$…`-Topics nicht über Wildcards der ersten Ebene);
//! * retained: letzter Wert je Topic, leere Nutzlast löscht, beim Abo mit `retain = true` nachgeliefert, an
//!   bestehende Abonnenten mit `retain = false` (MQTT 3.1.1, darauf baut T-MQTT-RETAIN im Transport);
//! * Testament (Last Will) bei Abbruch ohne DISCONNECT; Keepalive-Frist 1,5 × keepalive;
//! * hängender Client (Sendepuffer voll) wird getrennt (aedes 1.x `drainTimeout`).
//!
//! Wie aedes 1.2.0 (A-P05-23): MQTT 3.1 („MQIsdp“, Stufe 3) wird angenommen (intern auf 3.1.1 umgeschrieben; Client-ID
//! über 23 Zeichen → CONNACK 2), Sitzungen mit `clean = false` behalten Abos und aufgehobene QoS-1/2-Nachrichten
//! (`sessionPresent = true` bei Wiederkehr), `$SYS/<id>/{birth,heartbeat,new/clients,disconnect/clients,
//! new/subscribes,new/unsubscribes}` wie aedes (Herzschlag 60 s, Nutzlast = Broker-Kennung bzw. Client-ID).
//!
//! Grenzen (Speicher): höchstens [`SESSIONS_MAX`] gespeicherte Sitzungen (älteste fällt weg), je Sitzung höchstens
//! [`SESSION_QUEUE_MAX`] Nachrichten und [`SESSION_QUEUE_BYTES`] Bytes (älteste fallen weg). Nicht abgeholte
//! QoS-1-Zustellungen einer *bestehenden* Verbindung überleben deren Abbruch nicht (aedes: ja); Paketgrenze 1 MiB.

use bytes::BytesMut;
use rumqttc::mqttbytes::v4::{ConnAck, Packet, PubAck, PubComp, PubRec, PubRel, Publish, SubAck, Subscribe, UnsubAck};
use rumqttc::mqttbytes::{Error as CodecError, QoS};
use rumqttc::{ConnectReturnCode, SubscribeReasonCode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// Grenzen der gehaltenen Nachrichten (aedes: keine): jeder Client im Heimnetz könnte sonst den Speicher füllen.
const RETAINED_MAX: usize = 10_000;
const RETAINED_BYTES: usize = 8 * 1024 * 1024;
/// Größtes angenommenes Paket.
pub const MAX_PACKET: usize = 1 << 20;
/// Sendepuffer je Client (Pakete); voll = Client hängt → trennen.
pub const CLIENT_QUEUE: usize = 4096;
/// Gespeicherte Sitzungen (`clean = false`) insgesamt; darüber fällt die älteste weg.
pub const SESSIONS_MAX: usize = 256;
/// Aufgehobene Nachrichten je Sitzung; darüber fällt die älteste weg.
pub const SESSION_QUEUE_MAX: usize = 1000;
/// Aufgehobene Nutzlast je Sitzung in Bytes.
pub const SESSION_QUEUE_BYTES: usize = 4 << 20;
/// Eingehende QoS-2-Nachrichten je Client, die noch auf PUBREL warten (aedes `maxInflightInbound`); darüber trennen.
const INBOUND_MAX: usize = 1000;
/// Herzschlag-Takt der `$SYS`-Themen (aedes `heartbeatInterval`).
const HEARTBEAT: Duration = Duration::from_secs(60);
/// MQTT 3.1: Client-ID höchstens so lang (aedes `maxClientsIdLength`).
const MAX_ID_V31: usize = 23;
/// Ohne CONNECT nach dieser Zeit trennen.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// `topic` passt zu `filter` (MQTT 3.1.1 4.7; `$`-Topics nicht über `#`/`+` auf der ersten Ebene).
pub fn topic_matches(topic: &str, filter: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('#') || filter.starts_with('+')) {
        return false;
    }
    let mut t = topic.split('/');
    for f in filter.split('/') {
        if f == "#" {
            return true;
        }
        match t.next() {
            Some(x) if f == "+" || f == x => {}
            _ => return false,
        }
    }
    t.next().is_none()
}

/// Gültiger Abo-Filter (MQTT 3.1.1 4.7.1).
pub fn valid_filter(filter: &str) -> bool {
    if filter.is_empty() {
        return false;
    }
    let levels: Vec<&str> = filter.split('/').collect();
    for (i, l) in levels.iter().enumerate() {
        if l.contains('#') && (*l != "#" || i + 1 != levels.len()) {
            return false;
        }
        if l.contains('+') && *l != "+" {
            return false;
        }
    }
    true
}

fn qos_min(a: QoS, b: QoS) -> QoS {
    if (a as u8) <= (b as u8) { a } else { b }
}

struct Client {
    client_id: String,
    subs: Vec<(String, QoS)>,
    tx: mpsc::Sender<Packet>,
    next_pkid: u16,
    /// Trennen (abgelöst, hängend, Broker schließt).
    kick: Arc<tokio::sync::Notify>,
    /// CONNECT mit `clean = true`: nichts bleibt nach dem Ende.
    clean: bool,
    inbound: Inbound,
}

/// Zugestellte QoS-2-Nachrichten ohne PUBREL: Paketnummer → Prüfwert über Thema und Nutzlast. Gehört zur Sitzung
/// (MQTT-4.3.3-2, aedes `incomingStorePacket`): die Wiederholung nach einem Abbruch darf nicht erneut zugestellt werden,
/// sonst hebt ein altes `cmd/emergency_stop=OFF` einen neuen Not-Halt auf.
type Inbound = HashMap<u16, u64>;

fn digest(p: &Publish) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (&p.topic, &p.payload[..]).hash(&mut h);
    h.finish()
}

enum Qos2 {
    New,
    Duplicate,
    /// Verbindung abgelöst oder zu viele offene Nachrichten → trennen.
    Close,
}

/// Gespeicherte Sitzung eines abwesenden Clients (`clean = false`).
struct Session {
    subs: Vec<(String, QoS)>,
    queue: VecDeque<Publish>,
    bytes: usize,
    seq: u64,
    inbound: Inbound,
}

#[derive(Default)]
struct State {
    clients: HashMap<u64, Client>,
    retained: BTreeMap<String, Publish>,
    /// Topic + Nutzlast aller gehaltenen Nachrichten.
    retained_bytes: usize,
    retained_full: bool,
    sessions: HashMap<String, Session>,
    session_seq: u64,
    /// Broker-Kennung im `$SYS`-Thema (aedes: UUID).
    id: String,
}

impl State {
    /// Gehaltene Nachricht ablegen, ersetzen oder (leere Nutzlast) löschen. Ist der Vorrat voll, kommt kein neues Topic
    /// dazu; das Verdrängen älterer träfe Discovery-Nachrichten. Zugestellt wird trotzdem.
    fn keep_retained(&mut self, p: &Publish) {
        if let Some(old) = self.retained.remove(&p.topic) {
            self.retained_bytes -= old.topic.len() + old.payload.len();
        }
        if p.payload.is_empty() {
            return;
        }
        let bytes = self.retained_bytes + p.topic.len() + p.payload.len();
        if self.retained.len() >= RETAINED_MAX || bytes > RETAINED_BYTES {
            if !std::mem::replace(&mut self.retained_full, true) {
                tracing::warn!(
                    topics = self.retained.len(),
                    bytes = self.retained_bytes,
                    "MQTT-Broker: Vorrat gehaltener Nachrichten voll"
                );
            }
            return;
        }
        self.retained_bytes = bytes;
        let mut keep = p.clone();
        keep.dup = false;
        self.retained.insert(p.topic.clone(), keep);
    }

    /// Eingehende QoS-2-Nachricht vormerken. Ohne DUP und mit anderem Inhalt hat der Client seine Sitzung verloren und
    /// die Nummer neu vergeben: eine neue Nachricht (aedes verschluckt sie; es könnte ein Not-Halt sein).
    fn note_inbound(&mut self, conn_id: u64, p: &Publish) -> Qos2 {
        let Some(c) = self.clients.get_mut(&conn_id) else { return Qos2::Close };
        let d = digest(p);
        match c.inbound.get(&p.pkid) {
            Some(old) if p.dup || *old == d => return Qos2::Duplicate,
            None if c.inbound.len() >= INBOUND_MAX => return Qos2::Close,
            _ => {}
        }
        c.inbound.insert(p.pkid, d);
        Qos2::New
    }

    fn store_session(&mut self, client_id: &str, subs: Vec<(String, QoS)>, inbound: Inbound) {
        if subs.is_empty() && inbound.is_empty() {
            self.sessions.remove(client_id);
            return;
        }
        self.session_seq += 1;
        let seq = self.session_seq;
        let queue = self.sessions.remove(client_id).map(|s| (s.queue, s.bytes));
        let (queue, bytes) = queue.unwrap_or_default();
        if self.sessions.len() >= SESSIONS_MAX
            && let Some(oldest) = self.sessions.iter().min_by_key(|(_, s)| s.seq).map(|(k, _)| k.clone())
        {
            self.sessions.remove(&oldest);
        }
        self.sessions.insert(client_id.to_string(), Session { subs, queue, bytes, seq, inbound });
    }
}

/// Laufender Broker.
pub struct MiniBroker {
    state: Arc<Mutex<State>>,
    addr: SocketAddr,
    accept: Mutex<Option<tokio::task::JoinHandle<()>>>,
    conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

impl MiniBroker {
    /// Auf `127.0.0.1:port` lauschen (0 = freier Port, Tests). Fehler = Port belegt o. Ä.
    pub async fn start(port: u16) -> std::io::Result<Self> {
        Self::start_with_heartbeat(port, HEARTBEAT).await
    }

    /// Wie [`start`](Self::start), mit eigenem Herzschlag-Takt (Tests).
    pub async fn start_with_heartbeat(port: u16, heartbeat: Duration) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let state: Arc<Mutex<State>> = Arc::new(Mutex::new(State {
            id: format!("{:08x}-{:04x}-{:012x}", (nanos >> 64) as u32 ^ std::process::id(), addr.port(), nanos & 0xffff_ffff_ffff),
            ..State::default()
        }));
        let conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        // aedes: Geburtsanzeige beim Start, danach Herzschlag mit der Kennung als Nutzlast.
        let hb_state = state.clone();
        let hb = tokio::spawn(async move {
            sys(&hb_state, "birth", sys_id(&hb_state).into_bytes());
            let mut iv = tokio::time::interval(heartbeat);
            iv.tick().await;
            loop {
                iv.tick().await;
                sys(&hb_state, "heartbeat", sys_id(&hb_state).into_bytes());
            }
        });
        conns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(hb);
        let (st, cs) = (state.clone(), conns.clone());
        let accept = tokio::spawn(async move {
            loop {
                let Ok((sock, peer)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                // Doppelt hält besser: nur Verbindungen von Loopback.
                if !peer.ip().is_loopback() {
                    continue;
                }
                let _ = sock.set_nodelay(true);
                let h = tokio::spawn(serve_conn(sock, st.clone()));
                if let Ok(mut c) = cs.lock() {
                    c.retain(|h| !h.is_finished());
                    c.push(h);
                }
            }
        });
        Ok(Self { state, addr, accept: Mutex::new(Some(accept)), conns })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Anzahl verbundener Clients.
    pub fn client_count(&self) -> usize {
        self.state.lock().map(|s| s.clients.len()).unwrap_or(0)
    }

    /// Schließen: kein neues Annehmen, alle Verbindungen beenden (ohne Warten; [`shutdown`](Self::shutdown) wartet,
    /// bis der Port frei ist).
    pub fn close(&self) {
        drop(self.abort_all());
    }

    fn abort_all(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let mut hs: Vec<_> = self.accept.lock().ok().and_then(|mut a| a.take()).into_iter().collect();
        if let Ok(mut c) = self.conns.lock() {
            hs.extend(c.drain(..));
        }
        for h in &hs {
            h.abort();
        }
        if let Ok(mut s) = self.state.lock() {
            for (_, c) in s.clients.drain() {
                c.kick.notify_one();
            }
        }
        hs
    }

    /// Schließen und warten, bis Lauscher und Verbindungen weg sind (Node: `aedes.close()` + `netServer.close()`):
    /// danach ist der Port sofort wieder bindbar (Neustart des Hubs).
    pub async fn shutdown(&self) {
        for h in self.abort_all() {
            let _ = h.await;
        }
    }
}

impl Drop for MiniBroker {
    fn drop(&mut self) {
        self.close();
    }
}

/// Nachricht an alle passenden Abonnenten (je Client einmal, höchste passende QoS); hängende Clients trennen.
fn route(state: &Mutex<State>, p: &Publish) {
    let Ok(mut s) = state.lock() else { return };
    if p.retain {
        s.keep_retained(p);
    }
    // Abwesende Sitzungen (`clean = false`): QoS ≥ 1 aufheben, begrenzt.
    for sess in s.sessions.values_mut() {
        let best = sess.subs.iter().filter(|(f, _)| topic_matches(&p.topic, f)).map(|(_, q)| *q).max_by_key(|q| *q as u8);
        let Some(sq) = best else { continue };
        let q = qos_min(p.qos, sq);
        if q == QoS::AtMostOnce {
            continue;
        }
        let mut out = Publish::new(p.topic.clone(), q, p.payload.clone());
        out.retain = false;
        sess.bytes += out.payload.len();
        sess.queue.push_back(out);
        while sess.queue.len() > SESSION_QUEUE_MAX || sess.bytes > SESSION_QUEUE_BYTES {
            match sess.queue.pop_front() {
                Some(old) => sess.bytes = sess.bytes.saturating_sub(old.payload.len()),
                None => break,
            }
        }
    }
    let mut stuck = Vec::new();
    for (id, c) in s.clients.iter_mut() {
        let best = c.subs.iter().filter(|(f, _)| topic_matches(&p.topic, f)).map(|(_, q)| *q).max_by_key(|q| *q as u8);
        let Some(sq) = best else { continue };
        let mut out = Publish::new(p.topic.clone(), qos_min(p.qos, sq), p.payload.clone());
        out.retain = false;
        if out.qos != QoS::AtMostOnce {
            c.next_pkid = c.next_pkid.wrapping_add(1).max(1);
            out.pkid = c.next_pkid;
        }
        if c.tx.try_send(Packet::Publish(out)).is_err() {
            stuck.push(*id);
        }
    }
    for id in stuck {
        if let Some(c) = s.clients.remove(&id) {
            c.kick.notify_one();
            tracing::warn!(client = c.client_id.as_str(), "MQTT-Broker: Client hängt (Sendepuffer voll), getrennt");
        }
    }
}

fn sys_id(state: &Mutex<State>) -> String {
    state.lock().map(|s| s.id.clone()).unwrap_or_default()
}

/// `$SYS/<Kennung>/<unter>` (QoS 0, nicht gehalten) an alle passenden Abonnenten – wie aedes.
fn sys(state: &Mutex<State>, sub: &str, payload: Vec<u8>) {
    let id = sys_id(state);
    let mut p = Publish::new(format!("$SYS/{id}/{sub}"), QoS::AtMostOnce, payload);
    p.retain = false;
    route(state, &p);
}

fn varint(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

enum Connect31 {
    /// Paket noch unvollständig.
    Incomplete,
    /// Unverändert (3.1.1 o. Ä.) oder auf 3.1.1 umgeschrieben.
    Ok,
    /// CONNACK mit diesem Rückgabecode.
    Refuse(u8),
}

/// MQTT 3.1 („MQIsdp“, Stufe 3) auf 3.1.1 („MQTT“, Stufe 4) umschreiben; der Rest des Pakets ist gleich.
fn normalize_connect(buf: &mut BytesMut) -> Connect31 {
    if buf.len() < 2 {
        return Connect31::Incomplete;
    }
    if buf[0] != 0x10 {
        return Connect31::Ok;
    }
    let (mut rem, mut mult, mut n) = (0usize, 1usize, 0usize);
    loop {
        let Some(&b) = buf.get(1 + n) else { return Connect31::Incomplete };
        rem += usize::from(b & 0x7f) * mult;
        n += 1;
        if b & 0x80 == 0 {
            break;
        }
        mult *= 128;
        if n >= 4 {
            return Connect31::Ok;
        }
    }
    let head = 1 + n;
    let total = head + rem;
    if buf.len() < total {
        return Connect31::Incomplete;
    }
    if rem < 12 || buf[head..head + 8] != [0, 6, b'M', b'Q', b'I', b's', b'd', b'p'] || buf[head + 8] != 3 {
        return Connect31::Ok;
    }
    let id_at = head + 12;
    let id_len = buf.get(id_at..id_at + 2).map_or(0, |b| usize::from(u16::from_be_bytes([b[0], b[1]])));
    if id_len > MAX_ID_V31 {
        return Connect31::Refuse(2);
    }
    let mut out = vec![0x10];
    varint(rem - 2, &mut out);
    out.extend_from_slice(&[0, 4, b'M', b'Q', b'T', b'T', 4]);
    out.extend_from_slice(&buf[head + 9..total]);
    out.extend_from_slice(&buf[total..]);
    *buf = BytesMut::from(&out[..]);
    Connect31::Ok
}

async fn read_connect(sock: &mut tokio::net::tcp::OwnedReadHalf, buf: &mut BytesMut) -> Result<Packet, String> {
    loop {
        match normalize_connect(buf) {
            Connect31::Refuse(c) => return Err(format!("refused:{c}")),
            Connect31::Incomplete => {}
            Connect31::Ok => match Packet::read(buf, MAX_PACKET) {
                Ok(p) => return Ok(p),
                Err(CodecError::InsufficientBytes(_)) => {}
                Err(e) => return Err(e.to_string()),
            },
        }
        let n = sock.read_buf(buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("eof".into());
        }
    }
}

async fn read_packet(sock: &mut tokio::net::tcp::OwnedReadHalf, buf: &mut BytesMut) -> Result<Packet, String> {
    loop {
        match Packet::read(buf, MAX_PACKET) {
            Ok(p) => return Ok(p),
            Err(CodecError::InsufficientBytes(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
        let n = sock.read_buf(buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("eof".into());
        }
    }
}

async fn serve_conn(sock: TcpStream, state: Arc<Mutex<State>>) {
    let (mut rd, mut wr) = sock.into_split();
    let mut buf = BytesMut::with_capacity(4096);
    let first = match tokio::time::timeout(CONNECT_TIMEOUT, read_connect(&mut rd, &mut buf)).await {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            reject_connect(&mut wr, &e).await;
            return;
        }
        Err(_) => return,
    };
    let Packet::Connect(connect) = first else { return };
    let conn_id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let client_id = if connect.client_id.is_empty() { format!("aedes_{conn_id:x}") } else { connect.client_id.clone() };
    let keep_alive = connect.keep_alive;
    let will = connect.last_will.clone();
    let (tx, rx) = mpsc::channel::<Packet>(CLIENT_QUEUE);
    let kick = Arc::new(tokio::sync::Notify::new());
    let clean = connect.clean_session;
    let Some((session_present, pending)) = register_client(&state, conn_id, &client_id, clean, &tx, &kick) else { return };
    sys(&state, "new/clients", client_id.clone().into_bytes());
    let writer = spawn_writer(rx, wr);
    let _ = tx.send(Packet::ConnAck(ConnAck::new(ConnectReturnCode::Success, session_present))).await;
    for p in pending {
        let _ = tx.send(Packet::Publish(p)).await;
    }
    let deadline = (keep_alive > 0).then(|| Duration::from_millis(u64::from(keep_alive) * 1500));
    let mut clean_exit = false;
    loop {
        let read = async {
            match deadline {
                Some(d) => tokio::time::timeout(d, read_packet(&mut rd, &mut buf)).await.unwrap_or_else(|_| Err("keepalive".into())),
                None => read_packet(&mut rd, &mut buf).await,
            }
        };
        let pkt = tokio::select! {
            r = read => r,
            () = kick.notified() => { clean_exit = true; break; }
        };
        let Ok(pkt) = pkt else { break };
        match pkt {
            Packet::Publish(p) => {
                if p.topic.is_empty() || p.topic.contains(['+', '#']) {
                    break;
                }
                match p.qos {
                    QoS::AtMostOnce => route(&state, &p),
                    QoS::AtLeastOnce => {
                        route(&state, &p);
                        let _ = tx.try_send(Packet::PubAck(PubAck::new(p.pkid)));
                    }
                    QoS::ExactlyOnce => {
                        // Zustellung beim ersten PUBLISH; Wiederholung (DUP) desselben Pakets nicht erneut.
                        let note = state.lock().map_or(Qos2::Close, |mut s| s.note_inbound(conn_id, &p));
                        match note {
                            Qos2::New => route(&state, &p),
                            Qos2::Duplicate => {}
                            Qos2::Close => break,
                        }
                        let _ = tx.try_send(Packet::PubRec(PubRec::new(p.pkid)));
                    }
                }
            }
            Packet::PubRel(r) => {
                if let Ok(mut s) = state.lock()
                    && let Some(c) = s.clients.get_mut(&conn_id)
                {
                    c.inbound.remove(&r.pkid);
                }
                let _ = tx.try_send(Packet::PubComp(PubComp::new(r.pkid)));
            }
            Packet::PubRec(r) => {
                let _ = tx.try_send(Packet::PubRel(PubRel::new(r.pkid)));
            }
            Packet::PubAck(_) | Packet::PubComp(_) => {}
            Packet::Subscribe(sub) => {
                let Some((codes, retained)) = subscribe_locked(&state, conn_id, &sub) else { break };
                let granted: Vec<Value> = sub
                    .filters
                    .iter()
                    .zip(&codes)
                    .map(|(f, c)| json!({ "topic": f.path, "qos": if matches!(c, SubscribeReasonCode::Failure) { 128 } else { f.qos as u8 } }))
                    .collect();
                let _ = tx.send(Packet::SubAck(SubAck::new(sub.pkid, codes))).await;
                sys(&state, "new/subscribes", json!({ "clientId": client_id, "subs": granted }).to_string().into_bytes());
                for r in retained {
                    let _ = tx.send(Packet::Publish(r)).await;
                }
            }
            Packet::Unsubscribe(u) => {
                if let Ok(mut s) = state.lock()
                    && let Some(c) = s.clients.get_mut(&conn_id)
                {
                    c.subs.retain(|(p, _)| !u.topics.contains(p));
                }
                let _ = tx.send(Packet::UnsubAck(UnsubAck::new(u.pkid))).await;
                sys(&state, "new/unsubscribes", json!({ "clientId": client_id, "subs": u.topics }).to_string().into_bytes());
            }
            Packet::PingReq => {
                let _ = tx.try_send(Packet::PingResp);
            }
            Packet::Disconnect => {
                clean_exit = true;
                break;
            }
            // Zweites CONNECT oder Pakete, die nur ein Broker sendet: Protokollfehler → trennen.
            _ => break,
        }
    }
    finish_conn(&state, conn_id, &client_id, clean_exit, will, tx, writer).await;
}

/// Beantwortet ein abgelehntes CONNECT (Protokollversion, Client-Kennung) mit dem passenden CONNACK.
async fn reject_connect(wr: &mut tokio::net::tcp::OwnedWriteHalf, e: &str) {
    if let Some(code) = e.strip_prefix("refused:") {
        let rc = if code == "2" { ConnectReturnCode::BadClientId } else { ConnectReturnCode::RefusedProtocolVersion };
        let mut out = BytesMut::new();
        if ConnAck::new(rc, false).write(&mut out).is_ok() {
            let _ = wr.write_all(&out).await;
        }
    } else if e.contains("protocol") {
        // MQTT 3.1 („MQIsdp“) oder 5: Protokollversion nicht unterstützt.
        let mut out = BytesMut::new();
        if ConnAck::new(ConnectReturnCode::RefusedProtocolVersion, false).write(&mut out).is_ok() {
            let _ = wr.write_all(&out).await;
        }
    }
}

/// Trägt den Client ein (löst einen gleichnamigen ab, erbt dessen Abos bei `clean = false`) und liefert, ob die Sitzung
/// fortgesetzt wird, samt aufgestauten Paketen. `None`, wenn die Sperre vergiftet ist.
fn register_client(
    state: &Arc<Mutex<State>>,
    conn_id: u64,
    client_id: &str,
    clean: bool,
    tx: &mpsc::Sender<Packet>,
    kick: &Arc<tokio::sync::Notify>,
) -> Option<(bool, Vec<Publish>)> {
    let mut session_present = false;
    let mut pending: Vec<Publish> = Vec::new();
    let mut subs0: Vec<(String, QoS)> = Vec::new();
    let mut inbound0 = Inbound::new();
    let mut next_pkid = 0u16;
    let Ok(mut s) = state.lock() else { return None };
    // Zweiter Client mit derselben ID löst den ersten ab; seine Abos erbt eine Sitzung mit `clean = false`.
    let mut inherited: Option<(Vec<(String, QoS)>, Inbound)> = None;
    s.clients.retain(|_, c| {
        let same = c.client_id == client_id;
        if same {
            if !c.clean {
                inherited = Some((std::mem::take(&mut c.subs), std::mem::take(&mut c.inbound)));
            }
            c.kick.notify_one();
        }
        !same
    });
    if clean {
        s.sessions.remove(client_id);
    } else {
        if let Some((subs, inbound)) = inherited {
            s.store_session(client_id, subs, inbound);
        }
        if let Some(sess) = s.sessions.remove(client_id) {
            session_present = true;
            subs0 = sess.subs;
            inbound0 = sess.inbound;
            pending = sess.queue.into_iter().collect();
        }
    }
    for p in &mut pending {
        next_pkid = next_pkid.wrapping_add(1).max(1);
        p.pkid = next_pkid;
    }
    s.clients.insert(
        conn_id,
        Client { client_id: client_id.to_string(), subs: subs0, tx: tx.clone(), next_pkid, kick: kick.clone(), clean, inbound: inbound0 },
    );
    Some((session_present, pending))
}

/// Schreibt die Pakete der Warteschlange in den Socket; endet bei DISCONNECT oder Schreibfehler.
fn spawn_writer(mut rx: mpsc::Receiver<Packet>, mut wr: tokio::net::tcp::OwnedWriteHalf) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut out = BytesMut::with_capacity(4096);
        while let Some(p) = rx.recv().await {
            out.clear();
            if p.write(&mut out, MAX_PACKET).is_err() {
                continue;
            }
            let close = matches!(p, Packet::Disconnect);
            if close || wr.write_all(&out).await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    })
}

/// Trägt die Abos eines SUBSCRIBE ein und sammelt die dazu passenden gehaltenen Nachrichten. `None`: Client nicht mehr eingetragen.
fn subscribe_locked(state: &Arc<Mutex<State>>, conn_id: u64, sub: &Subscribe) -> Option<(Vec<SubscribeReasonCode>, Vec<Publish>)> {
    let mut codes = Vec::new();
    let mut retained = Vec::new();
    if let Ok(mut s) = state.lock() {
        let snapshot: Vec<Publish> = s.retained.values().cloned().collect();
        let c = s.clients.get_mut(&conn_id)?;
        for f in &sub.filters {
            if !valid_filter(&f.path) {
                codes.push(SubscribeReasonCode::Failure);
                continue;
            }
            c.subs.retain(|(p, _)| *p != f.path);
            c.subs.push((f.path.clone(), f.qos));
            codes.push(SubscribeReasonCode::Success(f.qos));
            for r in snapshot.iter().filter(|r| topic_matches(&r.topic, &f.path)) {
                let mut out = Publish::new(r.topic.clone(), qos_min(r.qos, f.qos), r.payload.clone());
                out.retain = true;
                if out.qos != QoS::AtMostOnce {
                    c.next_pkid = c.next_pkid.wrapping_add(1).max(1);
                    out.pkid = c.next_pkid;
                }
                retained.push(out);
            }
        }
    }
    Some((codes, retained))
}

/// Räumt nach dem Ende der Verbindung auf: Client austragen, Sitzung merken, Will senden, Schreiber beenden.
async fn finish_conn(
    state: &Arc<Mutex<State>>,
    conn_id: u64,
    client_id: &str,
    clean_exit: bool,
    will: Option<rumqttc::LastWill>,
    tx: mpsc::Sender<Packet>,
    writer: tokio::task::JoinHandle<()>,
) {
    // Sitzung mit `clean = false`: Abos bleiben für die Wiederkehr.
    let removed = state
        .lock()
        .map(|mut s| match s.clients.remove(&conn_id) {
            Some(c) => {
                if !c.clean {
                    s.store_session(&c.client_id, c.subs, c.inbound);
                }
                true
            }
            None => false,
        })
        .unwrap_or(false);
    if removed {
        sys(state, "disconnect/clients", client_id.to_string().into_bytes());
    }
    if !clean_exit
        && removed
        && let Some(w) = will
    {
        let mut p = Publish::new(w.topic, w.qos, w.message);
        p.retain = w.retain;
        route(state, &p);
    }
    let _ = tx.try_send(Packet::Disconnect);
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
}
