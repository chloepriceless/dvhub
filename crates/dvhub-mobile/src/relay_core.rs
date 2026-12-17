//! Blindes Relay zwischen DVhub und gekoppelten Handys – `services/mobile-link/relay-core.js` @84694cce.
//!
//! In DVhub läuft es eingebettet für das Heimnetz (`/api/mobile-link/ws`): das Handy spricht dasselbe Protokoll wie
//! mit relay.dvhub.de direkt mit der Box. Der eigenständige Dienst (`relay-server.js`) gehört nicht zu DVhub 1.1.
//!
//! Das Relay hat kein Register: die Box weist sich mit ihrer Signatur aus (Kanal = Hash ihres Schlüssels), ein Gerät
//! mit einem von der Box unterschriebenen Ticket und seiner Signatur, ein Handy beim Koppeln mit dem Token aus dem
//! QR-Code. Briefkasten je Gerät: letzter Stand + wenige Ereignisse, höchstens 24 h, alles verschlüsselt.
//!
//! Sockets sind abstrakt ([`RelaySock`]); eingehende Rahmen meldet der Besitzer des Sockets mit [`Relay::on_message`],
//! das Ende mit [`Relay::on_closed`]. Alles läuft unter einer Sperre; `send`/`close` eines Sockets dürfen nicht
//! blockieren und nicht ins Relay zurückrufen (Kanäle).
//!
//! Abweichungen (docs/abweichungen/P17.md): A-P17-3 „größte Quelle“ exakt statt Zweierpotenz-Eimer;
//! A-P17-4 Speicherwächter am WebSocket (`createSocketGuard`, `ws`-Interna) als Rahmen-/Puffergrenzen in [`crate::ws`].

use crate::crypto::{
    b64u, from_b64u, from_b64u_val, js_json, key_id, random_array, relay_auth_data, sha256, verify_sig_val, verify_ticket,
};
use dvhub_types::Clock;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};

/// `CLOSE`.
pub mod close {
    pub const NORMAL: u16 = 4000;
    pub const REPLACED: u16 = 4001;
    pub const AUTH_FAILED: u16 = 4002;
    pub const NOT_ALLOWED: u16 = 4003;
    pub const BOX_OFFLINE: u16 = 4004;
    pub const LIMIT: u16 = 4008;
    pub const PROTOCOL: u16 = 4009;
    pub const AUTH_TIMEOUT: u16 = 4010;
    pub const SHUTDOWN: u16 = 4011;
}

/// `DEFAULT_LIMITS`.
#[derive(Debug, Clone)]
pub struct Limits {
    pub auth_timeout_ms: u64,
    pub max_connections: usize,
    pub max_connections_per_remote: usize,
    pub max_connections_per_group: usize,
    pub max_connections_per_wide_group: usize,
    pub max_allow_per_box: usize,
    pub max_boxes: usize,
    pub max_device_conns_per_box: usize,
    pub max_pair_conns_per_box: usize,
    pub box_frame_bytes: usize,
    pub device_frame_bytes: usize,
    pub rate_window_ms: i64,
    pub box_frames_per_window: u64,
    pub box_bytes_per_window: usize,
    pub device_frames_per_window: u64,
    pub device_bytes_per_window: usize,
    pub pair_ttl_max_ms: i64,
    pub mailbox_items: usize,
    pub mailbox_bytes: usize,
    pub mailbox_latest_bytes: usize,
    pub mailbox_ttl_ms: i64,
    pub mailbox_bytes_per_box: usize,
    pub mailbox_bytes_per_source: usize,
    pub mailbox_total_bytes: usize,
    pub max_mailboxes: usize,
    pub new_boxes_per_source: f64,
    pub new_box_refill_ms: f64,
    pub new_box_sources_tracked: usize,
    pub revoked_per_box: usize,
    pub revoked_boxes: usize,
    pub revoked_boxes_per_source: usize,
    pub revoked_boxes_per_wide_source: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            auth_timeout_ms: 10_000,
            max_connections: 4_000,
            max_connections_per_remote: 64,
            max_connections_per_group: 256,
            max_connections_per_wide_group: 1024,
            max_allow_per_box: 32,
            max_boxes: 10_000,
            max_device_conns_per_box: 16,
            max_pair_conns_per_box: 2,
            box_frame_bytes: 1024 * 1024,
            device_frame_bytes: 256 * 1024,
            rate_window_ms: 10_000,
            box_frames_per_window: 600,
            box_bytes_per_window: 16 * 1024 * 1024,
            device_frames_per_window: 200,
            device_bytes_per_window: 1024 * 1024,
            pair_ttl_max_ms: 10 * 60_000,
            mailbox_items: 64,
            mailbox_bytes: 512 * 1024,
            mailbox_latest_bytes: 64 * 1024,
            mailbox_ttl_ms: 24 * 3_600_000,
            mailbox_bytes_per_box: 2 * 1024 * 1024,
            mailbox_bytes_per_source: 4 * 1024 * 1024,
            mailbox_total_bytes: 64 * 1024 * 1024,
            max_mailboxes: 20_000,
            new_boxes_per_source: 16.0,
            new_box_refill_ms: 60_000.0,
            new_box_sources_tracked: 10_000,
            revoked_per_box: 32,
            revoked_boxes: 2_000,
            revoked_boxes_per_source: 16,
            revoked_boxes_per_wide_source: 256,
        }
    }
}

/// `FRAME_SLACK`.
pub const FRAME_SLACK: usize = 4096;
const MAILBOX_OVERHEAD: usize = 512;
const ITEM_OVERHEAD: usize = 256;
const BOX_OVERHEAD: usize = 1024;
const NO_SOURCE: &str = "-";
const NEW_BOX_OVERFLOW: &str = "\u{0}overflow";

/// Ein Socket aus Sicht des Relays.
pub trait RelaySock: Send + Sync {
    fn send(&self, text: String);
    fn close(&self, code: u16, reason: &str);
    /// Rahmengrenze nach der Anmeldung (Rolle); vorher gilt die kleine Grenze des Sockets.
    fn set_frame_limit(&self, _bytes: usize) {}
}

fn parse_hex4(s: &str) -> Option<u32> {
    (!s.is_empty() && s.len() <= 4 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
        .then(|| u32::from_str_radix(s, 16).ok())
        .flatten()
}

/// `^([0-9a-f]{1,4}:[0-9a-f]{1,4}:[0-9a-f]{1,4}):([0-9a-f]{1,4})::/64$` → (Präfix, 4. Gruppe).
fn v6_64(remote: &str) -> Option<(String, u32)> {
    let r = remote.strip_suffix("::/64")?;
    let parts: Vec<&str> = r.split(':').collect();
    if parts.len() != 4 || parts.iter().any(|p| parse_hex4(p).is_none()) {
        return None;
    }
    Some((parts[..3].join(":"), parse_hex4(parts[3])?))
}

/// `sourceGroup(remote)` – IPv6-/64 → /56, sonst unverändert.
pub fn source_group(remote: Option<&str>) -> Option<String> {
    let r = remote.filter(|r| !r.is_empty())?;
    Some(match v6_64(r) {
        Some((p, g)) => format!("{p}:{:x}::/56", g & 0xff00),
        None => r.to_string(),
    })
}

/// `sourceWideGroup(remote)` – IPv6-/64 → /48.
pub fn source_wide_group(remote: Option<&str>) -> Option<String> {
    let r = remote.filter(|r| !r.is_empty())?;
    Some(match v6_64(r) {
        Some((p, _)) => format!("{p}::/48"),
        None => r.to_string(),
    })
}

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `isStr(v, max)`.
fn is_str(v: Option<&Value>, max: usize) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty() && (s.len() <= max || js_len(s) <= max))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Box,
    Device,
    Pair,
}

struct Conn {
    sock: Arc<dyn RelaySock>,
    remote: Option<String>,
    group: Option<String>,
    wide: Option<String>,
    cid: String,
    role: Option<Role>,
    box_id: Option<String>,
    dev_id: Option<String>,
    challenge: String,
    rate: (i64, u64, usize),
}

#[derive(Default)]
struct BoxEntry {
    conn: Option<u64>,
    allow: Option<HashSet<String>>,
    pair: Option<(String, i64)>,
    devices: Vec<u64>,
    pairs: Vec<u64>,
}

struct Item {
    id: String,
    ts: i64,
    d: String,
    cost: usize,
    box_id: String,
    dev_id: String,
    src: String,
}

#[derive(Default)]
struct Mbox {
    latest: Option<u64>,
    items: VecDeque<u64>,
    bytes: usize,
    src: String,
}

struct MbBox {
    bytes: usize,
    devs: HashMap<String, Mbox>,
    src: String,
}

#[derive(Default)]
struct Src {
    bytes: i64,
    items: BTreeSet<u64>,
}

struct Revoked {
    last: Option<HashSet<String>>,
    gone: VecDeque<String>,
    src: String,
    wide: String,
}

/// Optionen von `createRelay`.
pub struct RelayOptions {
    pub name: String,
    pub limits: Limits,
    pub clock: Arc<dyn Clock>,
    pub allow_box: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub log: Arc<dyn Fn(&str, Value) + Send + Sync>,
}

struct State {
    closed: bool,
    next_cid: u64,
    conns: HashMap<u64, Conn>,
    conn_order: Vec<u64>,
    boxes: HashMap<String, BoxEntry>,
    per_remote: HashMap<String, usize>,
    per_group: HashMap<String, Vec<u64>>,
    per_group_order: Vec<String>,
    per_wide: HashMap<String, usize>,
    // Briefkasten
    mb_boxes: HashMap<String, MbBox>,
    items: BTreeMap<u64, Item>,
    mb_seq: u64,
    mailbox_count: usize,
    mailbox_total: i64,
    srcs: HashMap<String, Src>,
    src_order: Vec<String>,
    new_box_tokens: HashMap<String, (f64, i64)>,
    revoked: Vec<(String, Revoked)>,
    revoked_per_src: HashMap<String, usize>,
    revoked_per_wide: HashMap<String, usize>,
}

/// Das Relay (`createRelay`).
pub struct Relay {
    o: RelayOptions,
    st: Mutex<State>,
    me: Weak<Relay>,
}

fn dec(map: &mut HashMap<String, usize>, key: &str) {
    if let Some(n) = map.get_mut(key) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            map.remove(key);
        }
    }
}

impl Relay {
    pub fn new(o: RelayOptions) -> Arc<Self> {
        let st = State {
            closed: false,
            next_cid: 1,
            conns: HashMap::new(),
            conn_order: Vec::new(),
            boxes: HashMap::new(),
            per_remote: HashMap::new(),
            per_group: HashMap::new(),
            per_group_order: Vec::new(),
            per_wide: HashMap::new(),
            mb_boxes: HashMap::new(),
            items: BTreeMap::new(),
            mb_seq: 0,
            mailbox_count: 0,
            mailbox_total: 0,
            srcs: HashMap::new(),
            src_order: Vec::new(),
            new_box_tokens: HashMap::new(),
            revoked: Vec::new(),
            revoked_per_src: HashMap::new(),
            revoked_per_wide: HashMap::new(),
        };
        let r = Arc::new_cyclic(|me| Self { o, st: Mutex::new(st), me: me.clone() });
        // Minutentakt: Abgelaufenes aus den Briefkästen, volle Eimer vergessen.
        let w = Arc::downgrade(&r);
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                let mut iv = tokio::time::interval(std::time::Duration::from_secs(60));
                iv.tick().await;
                loop {
                    iv.tick().await;
                    let Some(r) = w.upgrade() else { return };
                    if r.prune() {
                        return;
                    }
                }
            });
        }
        r
    }

    fn now(&self) -> i64 {
        self.o.clock.now_ms()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Minutentakt (auch für Tests); `true` = Relay geschlossen.
    pub fn prune(&self) -> bool {
        let now = self.now();
        let mut st = self.lock();
        if st.closed {
            return true;
        }
        self.mb_prune(&mut st, now);
        let (full, refill) = (self.o.limits.new_boxes_per_source, self.o.limits.new_box_refill_ms);
        st.new_box_tokens.retain(|_, (n, t)| *n + (now - *t) as f64 / refill < full);
        false
    }

    // ── Verbindungen ─────────────────────────────────────────────────────────────────────────────────────────────

    fn send(st: &State, cid: u64, obj: &Value) {
        if let Some(c) = st.conns.get(&cid) {
            c.sock.send(js_json(obj));
        }
    }

    fn close_conn(&self, st: &mut State, cid: u64, code: u16, reason: &str) {
        let Some(c) = st.conns.get(&cid) else { return };
        c.sock.close(code, reason);
        self.on_closed_locked(st, cid);
    }

    /// `attach(sock, { remote })` → Kennung der Verbindung (`None` = abgewiesen und geschlossen).
    pub fn attach(&self, sock: Arc<dyn RelaySock>, remote: Option<&str>) -> Option<u64> {
        let now = self.now();
        let l = &self.o.limits;
        let mut st = self.lock();
        if st.closed {
            sock.close(close::SHUTDOWN, "shutdown");
            return None;
        }
        let remote = remote.filter(|r| !r.is_empty()).map(str::to_string);
        let group = source_group(remote.as_deref());
        let wide = source_wide_group(remote.as_deref());
        if remote.as_ref().is_some_and(|r| st.per_remote.get(r).copied().unwrap_or(0) >= l.max_connections_per_remote)
            || group.as_ref().is_some_and(|g| st.per_group.get(g).map_or(0, Vec::len) >= l.max_connections_per_group)
            || wide.as_ref().is_some_and(|w| st.per_wide.get(w).copied().unwrap_or(0) >= l.max_connections_per_wide_group)
        {
            sock.close(close::LIMIT, "too_many_connections");
            return None;
        }
        if st.conns.len() >= l.max_connections && !self.evict_for_newcomer(&mut st, group.as_deref()) {
            sock.close(close::LIMIT, "relay_full");
            return None;
        }
        if let Some(r) = &remote {
            *st.per_remote.entry(r.clone()).or_default() += 1;
        }
        if let Some(w) = &wide {
            *st.per_wide.entry(w.clone()).or_default() += 1;
        }
        let id = st.next_cid;
        st.next_cid += 1;
        let challenge = b64u(&random_array::<32>());
        st.conns.insert(
            id,
            Conn {
                sock,
                remote,
                group: group.clone(),
                wide,
                cid: id.to_string(),
                role: None,
                box_id: None,
                dev_id: None,
                challenge: challenge.clone(),
                rate: (now, 0, 0),
            },
        );
        st.conn_order.push(id);
        if let Some(g) = group {
            if !st.per_group.contains_key(&g) {
                st.per_group_order.push(g.clone());
            }
            st.per_group.entry(g).or_default().push(id);
        }
        // Anmeldefrist.
        let w = self.me.clone();
        let ms = l.auth_timeout_ms;
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                if let Some(r) = w.upgrade() {
                    let mut st = r.lock();
                    if st.conns.get(&id).is_some_and(|c| c.role.is_none()) {
                        r.close_conn(&mut st, id, close::AUTH_TIMEOUT, "auth_timeout");
                    }
                }
            });
        }
        Self::send(&st, id, &json!({ "t": "challenge", "n": challenge, "relay": self.o.name, "v": 1 }));
        Some(id)
    }

    fn evict_for_newcomer(&self, st: &mut State, group: Option<&str>) -> bool {
        let own = group.and_then(|g| st.per_group.get(g)).map_or(0, Vec::len);
        let mut best: Option<&String> = None;
        for g in &st.per_group_order {
            if let Some(set) = st.per_group.get(g)
                && best.is_none_or(|b| set.len() > st.per_group.get(b).map_or(0, Vec::len))
            {
                best = Some(g);
            }
        }
        let Some(bg) = best.cloned() else { return false };
        let victims = st.per_group.get(&bg).cloned().unwrap_or_default();
        if victims.len() < own + 2 {
            return false;
        }
        let victim = victims.iter().find(|c| st.conns.get(c).is_some_and(|c| c.role.is_none())).or(victims.last()).copied();
        let Some(v) = victim else { return false };
        (self.o.log)("relay_full_evict", json!({ "group": bg }));
        self.close_conn(st, v, close::LIMIT, "relay_full");
        true
    }

    /// Der Socket ist zu (Gegenstelle weg).
    pub fn on_closed(&self, cid: u64) {
        let mut st = self.lock();
        self.on_closed_locked(&mut st, cid);
    }

    fn on_closed_locked(&self, st: &mut State, cid: u64) {
        let Some(conn) = st.conns.remove(&cid) else { return };
        st.conn_order.retain(|c| *c != cid);
        if let Some(r) = &conn.remote {
            dec(&mut st.per_remote, r);
        }
        if let Some(w) = &conn.wide {
            dec(&mut st.per_wide, w);
        }
        if let Some(g) = &conn.group
            && let Some(set) = st.per_group.get_mut(g)
        {
            set.retain(|c| *c != cid);
            if set.is_empty() {
                st.per_group.remove(g);
                st.per_group_order.retain(|x| x != g);
            }
        }
        let Some(box_id) = conn.box_id.clone() else { return };
        let Some(e) = st.boxes.get_mut(&box_id) else { return };
        if conn.role == Some(Role::Box) && e.conn == Some(cid) {
            e.conn = None;
            e.allow = None;
            e.pair = None;
            let devs = e.devices.clone();
            let pairs = e.pairs.clone();
            for d in devs {
                Self::send(st, d, &json!({ "t": "box_offline" }));
            }
            for p in pairs {
                self.close_conn(st, p, close::BOX_OFFLINE, "box_offline");
            }
            (self.o.log)("relay_box_offline", json!({ "box": box_id }));
        } else if matches!(conn.role, Some(Role::Device | Role::Pair)) {
            if conn.role == Some(Role::Device) {
                e.devices.retain(|c| *c != cid);
            } else {
                e.pairs.retain(|c| *c != cid);
            }
            if let Some(bc) = e.conn {
                Self::send(st, bc, &json!({ "t": "close", "c": conn.cid }));
            }
        }
        Self::drop_box_if_idle(st, &box_id);
    }

    fn drop_box_if_idle(st: &mut State, box_id: &str) {
        if st.boxes.get(box_id).is_some_and(|e| e.conn.is_none() && e.devices.is_empty() && e.pairs.is_empty()) {
            st.boxes.remove(box_id);
        }
    }

    fn rate_ok(&self, c: &mut Conn, len: usize, now: i64) -> bool {
        let l = &self.o.limits;
        if now - c.rate.0 >= l.rate_window_ms {
            c.rate = (now, 0, 0);
        }
        c.rate.1 += 1;
        c.rate.2 += len;
        let is_box = c.role == Some(Role::Box);
        c.rate.1 <= if is_box { l.box_frames_per_window } else { l.device_frames_per_window }
            && c.rate.2 <= if is_box { l.box_bytes_per_window } else { l.device_bytes_per_window }
    }

    /// Ein Rahmen kam an (`None` = Binärrahmen).
    pub fn on_message(&self, cid: u64, text: Option<&str>) {
        let now = self.now();
        let mut st = self.lock();
        let Some(conn) = st.conns.get_mut(&cid) else { return };
        let Some(text) = text else {
            return self.close_conn(&mut st, cid, close::PROTOCOL, "text_only");
        };
        let max = if conn.role == Some(Role::Box) { self.o.limits.box_frame_bytes } else { self.o.limits.device_frame_bytes };
        let len = js_len(text);
        if len > max {
            return self.close_conn(&mut st, cid, close::LIMIT, "frame_too_large");
        }
        if !self.rate_ok(conn, len, now) {
            return self.close_conn(&mut st, cid, close::LIMIT, "rate_limited");
        }
        let role = conn.role;
        let msg: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => return self.close_conn(&mut st, cid, close::PROTOCOL, "bad_json"),
        };
        let Some(t) = msg.as_object().and_then(|m| m.get("t")).and_then(Value::as_str).map(str::to_string) else {
            return self.close_conn(&mut st, cid, close::PROTOCOL, "bad_message");
        };
        match role {
            None => self.on_auth(&mut st, cid, &t, &msg, now),
            Some(Role::Box) => self.on_box_message(&mut st, cid, &t, &msg, now),
            Some(_) => self.on_peer_message(&mut st, cid, &t, &msg, now),
        }
    }

    fn on_auth(&self, st: &mut State, cid: u64, t: &str, msg: &Value, now: i64) {
        let l = &self.o.limits;
        if t != "auth" {
            return self.close_conn(st, cid, close::PROTOCOL, "auth_expected");
        }
        let challenge = st.conns.get(&cid).map(|c| c.challenge.clone()).unwrap_or_default();
        let role = msg.get("role").and_then(Value::as_str);
        match role {
            Some("box") => {
                let Ok(pub_raw) = from_b64u_val(msg.get("pub"), Some(65)) else {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                };
                let data = relay_auth_data("box", &challenge).unwrap_or_default();
                if !verify_sig_val(&pub_raw, &data, msg.get("sig")) {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                }
                let box_id = key_id(&pub_raw);
                if !(self.o.allow_box)(&box_id) {
                    return self.close_conn(st, cid, close::NOT_ALLOWED, "box_not_allowed");
                }
                if !st.boxes.contains_key(&box_id) && st.boxes.len() >= l.max_boxes {
                    return self.close_conn(st, cid, close::LIMIT, "relay_full");
                }
                let e = st.boxes.entry(box_id.clone()).or_default();
                let old = e.conn.replace(cid);
                e.allow = None;
                e.pair = None;
                let pairs = e.pairs.clone();
                let devices = e.devices.clone();
                if let Some(c) = st.conns.get_mut(&cid) {
                    c.role = Some(Role::Box);
                    c.box_id = Some(box_id.clone());
                    c.sock.set_frame_limit(l.box_frame_bytes + FRAME_SLACK);
                }
                if let Some(o) = old {
                    // Neue Verbindung derselben Box gewinnt.
                    if let Some(oc) = st.conns.get_mut(&o) {
                        oc.box_id = None;
                    }
                    self.close_conn(st, o, close::REPLACED, "replaced");
                    for p in pairs {
                        self.close_conn(st, p, close::BOX_OFFLINE, "box_offline");
                    }
                }
                Self::send(st, cid, &json!({ "t": "ok", "role": "box", "box": box_id }));
                for d in devices {
                    if old.is_some() {
                        Self::send(st, d, &json!({ "t": "box_offline" }));
                    }
                    Self::open_to_box(st, &box_id, d);
                    Self::send(st, d, &json!({ "t": "box_online" }));
                }
                (self.o.log)("relay_box_online", json!({ "box": box_id }));
            }
            Some("device") => {
                let tk = verify_ticket(msg.get("ticket"), now.div_euclid(1000));
                let Ok(pub_raw) = from_b64u_val(msg.get("pub"), Some(65)) else {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                };
                let Some((box_id, dev_id)) = tk.filter(|(_, d)| key_id(&pub_raw) == *d) else {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                };
                let data = relay_auth_data("device", &challenge).unwrap_or_default();
                if !verify_sig_val(&pub_raw, &data, msg.get("sig")) {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                }
                if !(self.o.allow_box)(&box_id) {
                    return self.close_conn(st, cid, close::NOT_ALLOWED, "box_not_allowed");
                }
                let existing = st.boxes.get(&box_id);
                let blocked = match existing.and_then(|e| e.allow.as_ref()) {
                    Some(allow) => !allow.contains(&dev_id),
                    None => st.revoked.iter().find(|(b, _)| *b == box_id).is_some_and(|(_, r)| r.gone.contains(&dev_id)),
                };
                if blocked {
                    return self.close_conn(st, cid, close::NOT_ALLOWED, "device_not_allowed");
                }
                if existing.is_none() && st.boxes.len() >= l.max_boxes {
                    return self.close_conn(st, cid, close::LIMIT, "relay_full");
                }
                let e = st.boxes.entry(box_id.clone()).or_default();
                if e.devices.len() >= l.max_device_conns_per_box {
                    return self.close_conn(st, cid, close::LIMIT, "too_many_devices");
                }
                e.devices.push(cid);
                let online = e.conn.is_some();
                if let Some(c) = st.conns.get_mut(&cid) {
                    c.role = Some(Role::Device);
                    c.box_id = Some(box_id.clone());
                    c.dev_id = Some(dev_id);
                    c.sock.set_frame_limit(l.device_frame_bytes + FRAME_SLACK);
                }
                Self::send(st, cid, &json!({ "t": "ok", "role": "device", "box": box_id, "boxOnline": online }));
                Self::open_to_box(st, &box_id, cid);
            }
            Some("pair") => {
                let box_id = is_str(msg.get("box"), 64).map(str::to_string);
                let p = box_id.as_ref().and_then(|b| st.boxes.get(b)).filter(|e| e.conn.is_some()).and_then(|e| e.pair.clone());
                let (Some(box_id), Some((h, exp))) = (box_id, p) else {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "pairing_not_open");
                };
                if exp <= now {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "pairing_not_open");
                }
                let Ok(tok) = from_b64u_val(msg.get("token"), Some(32)) else {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                };
                if !safe_equal(&b64u(&sha256(&tok)), &h) {
                    return self.close_conn(st, cid, close::AUTH_FAILED, "auth_failed");
                }
                let Some(e) = st.boxes.get_mut(&box_id) else { return };
                if e.pairs.len() >= l.max_pair_conns_per_box {
                    return self.close_conn(st, cid, close::LIMIT, "too_many_pairings");
                }
                e.pair = None; // nur einmal verwendbar
                e.pairs.push(cid);
                if let Some(c) = st.conns.get_mut(&cid) {
                    c.role = Some(Role::Pair);
                    c.box_id = Some(box_id.clone());
                    c.sock.set_frame_limit(l.device_frame_bytes + FRAME_SLACK);
                }
                Self::send(st, cid, &json!({ "t": "ok", "role": "pair", "box": box_id, "boxOnline": true }));
                Self::open_to_box(st, &box_id, cid);
            }
            _ => self.close_conn(st, cid, close::AUTH_FAILED, "unknown_role"),
        }
    }

    fn open_to_box(st: &State, box_id: &str, peer: u64) {
        let Some(bc) = st.boxes.get(box_id).and_then(|e| e.conn) else { return };
        let Some(p) = st.conns.get(&peer) else { return };
        let role = match p.role {
            Some(Role::Device) => "device",
            Some(Role::Pair) => "pair",
            _ => return,
        };
        let mut m = Map::new();
        m.insert("t".into(), json!("open"));
        m.insert("c".into(), json!(p.cid));
        m.insert("role".into(), json!(role));
        if let Some(d) = &p.dev_id {
            m.insert("dev".into(), json!(d));
        }
        Self::send(st, bc, &Value::Object(m));
    }

    fn peer_of(st: &State, box_id: &str, c: &str) -> Option<u64> {
        let e = st.boxes.get(box_id)?;
        e.devices.iter().chain(e.pairs.iter()).copied().find(|id| st.conns.get(id).is_some_and(|x| x.cid == c))
    }

    fn on_box_message(&self, st: &mut State, cid: u64, t: &str, msg: &Value, now: i64) {
        let l = &self.o.limits;
        let Some(box_id) = st.conns.get(&cid).and_then(|c| c.box_id.clone()) else {
            return self.close_conn(st, cid, close::REPLACED, "replaced");
        };
        if st.boxes.get(&box_id).and_then(|e| e.conn) != Some(cid) {
            return self.close_conn(st, cid, close::REPLACED, "replaced");
        }
        match t {
            "data" => {
                let peer = is_str(msg.get("c"), 32).and_then(|c| Self::peer_of(st, &box_id, c));
                if let (Some(p), Some(d)) = (peer, is_str(msg.get("d"), l.box_frame_bytes)) {
                    Self::send(st, p, &json!({ "t": "data", "d": d }));
                }
            }
            "close" => {
                if let Some(p) = is_str(msg.get("c"), 32).and_then(|c| Self::peer_of(st, &box_id, c)) {
                    let reason = is_str(msg.get("reason"), 64).unwrap_or("closed_by_box").to_string();
                    self.close_conn(st, p, close::NORMAL, &reason);
                }
            }
            "allow" => {
                let devs = msg.get("devs").and_then(Value::as_array);
                let Some(devs) = devs.filter(|d| d.len() <= l.max_allow_per_box && d.iter().all(|x| is_str(Some(x), 64).is_some())) else {
                    return self.close_conn(st, cid, close::PROTOCOL, "bad_allow");
                };
                let allow: HashSet<String> = devs.iter().filter_map(Value::as_str).map(str::to_string).collect();
                let remote = st.conns.get(&cid).and_then(|c| c.remote.clone());
                let prev = st.boxes.get_mut(&box_id).and_then(|e| e.allow.replace(allow.clone()));
                self.note_allow(
                    st,
                    &box_id,
                    prev,
                    &allow,
                    &source_group(remote.as_deref()).unwrap_or_else(|| NO_SOURCE.into()),
                    &source_wide_group(remote.as_deref()).unwrap_or_else(|| NO_SOURCE.into()),
                );
                let devices = st.boxes.get(&box_id).map(|e| e.devices.clone()).unwrap_or_default();
                for d in devices {
                    if st.conns.get(&d).and_then(|c| c.dev_id.as_ref()).is_some_and(|id| !allow.contains(id)) {
                        self.close_conn(st, d, close::NOT_ALLOWED, "device_not_allowed");
                    }
                }
                let mdevs: Vec<String> = st.mb_boxes.get(&box_id).map(|b| b.devs.keys().cloned().collect()).unwrap_or_default();
                for dev in mdevs {
                    if !allow.contains(&dev) {
                        self.mb_clear(st, &box_id, &dev);
                    }
                }
            }
            "pair_open" => {
                let ttl = msg.get("ttlMs").map_or(f64::NAN, |v| dvhub_config::js::to_number(Some(v)));
                let Some(h) = is_str(msg.get("h"), 64).filter(|_| ttl.is_finite() && ttl > 0.0) else {
                    return Self::send(st, cid, &json!({ "t": "error", "e": "bad_pair_open" }));
                };
                let exp = now + (ttl.min(l.pair_ttl_max_ms as f64)) as i64;
                if let Some(e) = st.boxes.get_mut(&box_id) {
                    e.pair = Some((h.to_string(), exp));
                }
            }
            "pair_close" => {
                if let Some(e) = st.boxes.get_mut(&box_id) {
                    e.pair = None;
                }
            }
            "mbox_put" => {
                let (Some(dev), Some(d)) = (is_str(msg.get("dev"), 64), is_str(msg.get("d"), l.mailbox_bytes)) else { return };
                if !st.boxes.get(&box_id).and_then(|e| e.allow.as_ref()).is_some_and(|a| a.contains(dev)) {
                    return;
                }
                let latest = msg.get("slot").and_then(Value::as_str) == Some("latest");
                let remote = st.conns.get(&cid).and_then(|c| c.remote.clone());
                let src = source_group(remote.as_deref()).unwrap_or_else(|| NO_SOURCE.into());
                if let Some(e) = self.mb_put(st, &box_id, dev, d, latest, &src, now) {
                    let mut m = Map::new();
                    m.insert("t".into(), json!("error"));
                    m.insert("e".into(), json!(e));
                    m.insert("dev".into(), json!(dev));
                    if latest {
                        m.insert("slot".into(), json!("latest"));
                    }
                    if let Some(r) = is_str(msg.get("ref"), 32) {
                        m.insert("ref".into(), json!(r));
                    }
                    Self::send(st, cid, &Value::Object(m));
                }
            }
            "mbox_clear" => {
                if let Some(dev) = is_str(msg.get("dev"), 64) {
                    let dev = dev.to_string();
                    self.mb_clear(st, &box_id, &dev);
                }
            }
            "ping" => Self::send(st, cid, &json!({ "t": "pong" })),
            _ => self.close_conn(st, cid, close::PROTOCOL, "unknown_type"),
        }
    }

    fn on_peer_message(&self, st: &mut State, cid: u64, t: &str, msg: &Value, now: i64) {
        let l = &self.o.limits;
        let (role, box_id, dev_id, my_cid) = match st.conns.get(&cid) {
            Some(c) => (c.role, c.box_id.clone().unwrap_or_default(), c.dev_id.clone().unwrap_or_default(), c.cid.clone()),
            None => return,
        };
        match t {
            "data" => {
                let Some(d) = is_str(msg.get("d"), l.device_frame_bytes) else {
                    return self.close_conn(st, cid, close::PROTOCOL, "bad_data");
                };
                match st.boxes.get(&box_id).and_then(|e| e.conn) {
                    Some(bc) => Self::send(st, bc, &json!({ "t": "data", "c": my_cid, "d": d })),
                    None => Self::send(st, cid, &json!({ "t": "error", "e": "box_offline" })),
                }
            }
            "mbox_get" => {
                if role != Some(Role::Device) {
                    return self.close_conn(st, cid, close::PROTOCOL, "unknown_type");
                }
                self.mb_prune_one(st, &box_id, &dev_id, now);
                let mut items = Vec::new();
                if let Some(m) = st.mb_boxes.get(&box_id).and_then(|b| b.devs.get(&dev_id)) {
                    if let Some(it) = m.latest.and_then(|s| st.items.get(&s)) {
                        items.push(json!({ "id": it.id, "ts": it.ts, "d": it.d, "slot": "latest" }));
                    }
                    for s in &m.items {
                        if let Some(it) = st.items.get(s) {
                            items.push(json!({ "id": it.id, "ts": it.ts, "d": it.d }));
                        }
                    }
                }
                Self::send(st, cid, &json!({ "t": "mbox", "items": items }));
            }
            "mbox_ack" => {
                let ids = msg.get("ids").and_then(Value::as_array);
                let (Some(ids), Some(Role::Device)) = (ids, role) else {
                    return self.close_conn(st, cid, close::PROTOCOL, "bad_ack");
                };
                let want: HashSet<String> = ids.iter().take(l.mailbox_items + 1).map(|v| dvhub_config::js::to_js_string(Some(v))).collect();
                let Some(m) = st.mb_boxes.get(&box_id).and_then(|b| b.devs.get(&dev_id)) else { return };
                let hits: Vec<u64> = m.items.iter().copied().filter(|s| st.items.get(s).is_some_and(|it| want.contains(&it.id))).collect();
                for s in hits {
                    self.mb_remove_entry(st, s);
                }
                self.mb_tidy(st, &box_id, &dev_id);
            }
            "ping" => Self::send(st, cid, &json!({ "t": "pong" })),
            _ => self.close_conn(st, cid, close::PROTOCOL, "unknown_type"),
        }
    }

    // ── Freigaben (Strix H-0004) ─────────────────────────────────────────────────────────────────────────────────

    fn revoked_drop(st: &mut State, box_id: &str) -> Option<Revoked> {
        let i = st.revoked.iter().position(|(b, _)| b == box_id)?;
        let (_, r) = st.revoked.remove(i);
        dec(&mut st.revoked_per_src, &r.src);
        dec(&mut st.revoked_per_wide, &r.wide);
        Some(r)
    }

    fn note_allow(
        &self,
        st: &mut State,
        box_id: &str,
        prev_allow: Option<HashSet<String>>,
        allow: &HashSet<String>,
        src: &str,
        wide: &str,
    ) {
        let l = &self.o.limits;
        let mut r =
            Self::revoked_drop(st, box_id).unwrap_or(Revoked { last: None, gone: VecDeque::new(), src: src.into(), wide: wide.into() });
        r.src = src.into();
        r.wide = wide.into();
        if let Some(prev) = prev_allow.or_else(|| r.last.clone()) {
            let mut prev: Vec<&String> = prev.iter().collect();
            prev.sort();
            for dev in prev {
                if !allow.contains(dev) {
                    r.gone.retain(|g| g != dev);
                    r.gone.push_back(dev.clone());
                }
            }
        }
        r.gone.retain(|g| !allow.contains(g));
        while r.gone.len() > l.revoked_per_box {
            r.gone.pop_front();
        }
        r.last = Some(allow.clone());
        if st.revoked_per_src.get(src).copied().unwrap_or(0) >= l.revoked_boxes_per_source {
            if let Some(id) = st.revoked.iter().find(|(_, x)| x.src == src).map(|(b, _)| b.clone()) {
                Self::revoked_drop(st, &id);
            }
        } else if st.revoked_per_wide.get(wide).copied().unwrap_or(0) >= l.revoked_boxes_per_wide_source
            && let Some(id) = st.revoked.iter().find(|(_, x)| x.wide == wide).map(|(b, _)| b.clone())
        {
            Self::revoked_drop(st, &id);
        }
        st.revoked.push((box_id.to_string(), r));
        *st.revoked_per_src.entry(src.into()).or_default() += 1;
        *st.revoked_per_wide.entry(wide.into()).or_default() += 1;
        while st.revoked.len() > l.revoked_boxes {
            let max = st.revoked_per_wide.values().copied().max().unwrap_or(0);
            let victim =
                st.revoked.iter().find(|(_, x)| st.revoked_per_wide.get(&x.wide).copied().unwrap_or(0) == max).map(|(b, _)| b.clone());
            let victim = victim.unwrap_or_else(|| st.revoked[0].0.clone());
            Self::revoked_drop(st, &victim);
        }
    }

    // ── Briefkasten ──────────────────────────────────────────────────────────────────────────────────────────────

    fn src_adjust(st: &mut State, key: &str, delta: i64) {
        if !st.srcs.contains_key(key) {
            if delta <= 0 {
                return;
            }
            st.srcs.insert(key.into(), Src::default());
            st.src_order.push(key.into());
        }
        let s = st.srcs.get_mut(key).expect("src");
        s.bytes += delta;
        if s.bytes <= 0 && s.items.is_empty() {
            st.srcs.remove(key);
            st.src_order.retain(|k| k != key);
        }
    }

    /// Quelle mit eigenen Einträgen, die am meisten belegt (Node: höchster Zweierpotenz-Eimer).
    fn src_biggest(st: &State) -> Option<u64> {
        let mut best: Option<(u32, &Src)> = None;
        for k in &st.src_order {
            let Some(s) = st.srcs.get(k) else { continue };
            if s.bytes <= 0 || s.items.is_empty() {
                continue;
            }
            let bi = 31 - (s.bytes.min(0x7fff_ffff) as u32).leading_zeros();
            if best.is_none_or(|(b, _)| bi > b) {
                best = Some((bi, s));
            }
        }
        best.and_then(|(_, s)| s.items.first().copied())
    }

    fn new_box_allowed(&self, st: &mut State, src: &str, now: i64) -> bool {
        let l = &self.o.limits;
        let mut key = src.to_string();
        if !st.new_box_tokens.contains_key(&key) && st.new_box_tokens.len() >= l.new_box_sources_tracked {
            key = NEW_BOX_OVERFLOW.into();
        }
        match st.new_box_tokens.get_mut(&key) {
            None => {
                if l.new_boxes_per_source < 1.0 {
                    return false;
                }
                st.new_box_tokens.insert(key, (l.new_boxes_per_source - 1.0, now));
                true
            }
            Some((n, t)) => {
                *n = l.new_boxes_per_source.min(*n + (now - *t) as f64 / l.new_box_refill_ms);
                *t = now;
                if *n < 1.0 {
                    return false;
                }
                *n -= 1.0;
                true
            }
        }
    }

    fn mb_remove_entry(&self, st: &mut State, seq: u64) {
        let Some(it) = st.items.remove(&seq) else { return };
        if let Some(b) = st.mb_boxes.get_mut(&it.box_id)
            && let Some(m) = b.devs.get_mut(&it.dev_id)
        {
            if m.latest == Some(seq) {
                m.latest = None;
            } else {
                m.items.retain(|s| *s != seq);
            }
            m.bytes -= it.cost;
            b.bytes -= it.cost;
        }
        if let Some(s) = st.srcs.get_mut(&it.src) {
            s.items.remove(&seq);
        }
        Self::src_adjust(st, &it.src, -(it.cost as i64));
        st.mailbox_total -= it.cost as i64;
    }

    fn mb_tidy(&self, st: &mut State, box_id: &str, dev_id: &str) {
        let Some(b) = st.mb_boxes.get_mut(box_id) else { return };
        let mut freed = None;
        if b.devs.get(dev_id).is_some_and(|m| m.latest.is_none() && m.items.is_empty())
            && let Some(m) = b.devs.remove(dev_id)
        {
            b.bytes -= m.bytes;
            freed = Some((m.src, m.bytes));
        }
        let box_empty = b.devs.is_empty();
        if let Some((src, bytes)) = freed {
            st.mailbox_count -= 1;
            st.mailbox_total -= bytes as i64;
            Self::src_adjust(st, &src, -(bytes as i64));
        }
        if box_empty && let Some(b) = st.mb_boxes.remove(box_id) {
            st.mailbox_total -= b.bytes as i64;
            Self::src_adjust(st, &b.src, -(b.bytes as i64));
        }
    }

    fn mb_evict(&self, st: &mut State, seq: u64) {
        let Some((b, d)) = st.items.get(&seq).map(|it| (it.box_id.clone(), it.dev_id.clone())) else { return };
        self.mb_remove_entry(st, seq);
        self.mb_tidy(st, &b, &d);
    }

    fn mb_clear(&self, st: &mut State, box_id: &str, dev_id: &str) {
        let Some(m) = st.mb_boxes.get(box_id).and_then(|b| b.devs.get(dev_id)) else { return };
        let mut all: Vec<u64> = m.latest.into_iter().collect();
        all.extend(m.items.iter().rev());
        for s in all {
            self.mb_remove_entry(st, s);
        }
        self.mb_tidy(st, box_id, dev_id);
    }

    fn mb_prune_one(&self, st: &mut State, box_id: &str, dev_id: &str, now: i64) {
        let cutoff = now - self.o.limits.mailbox_ttl_ms;
        loop {
            let Some(m) = st.mb_boxes.get(box_id).and_then(|b| b.devs.get(dev_id)) else { return };
            match m.items.front().copied().filter(|s| st.items.get(s).is_some_and(|it| it.ts < cutoff)) {
                Some(s) => self.mb_remove_entry(st, s),
                None => break,
            }
        }
        if let Some(s) = st.mb_boxes.get(box_id).and_then(|b| b.devs.get(dev_id)).and_then(|m| m.latest)
            && st.items.get(&s).is_some_and(|it| it.ts < cutoff)
        {
            self.mb_remove_entry(st, s);
        }
        self.mb_tidy(st, box_id, dev_id);
    }

    fn mb_prune(&self, st: &mut State, now: i64) {
        let cutoff = now - self.o.limits.mailbox_ttl_ms;
        while let Some((&s, it)) = st.items.first_key_value() {
            if it.ts >= cutoff {
                break;
            }
            self.mb_evict(st, s);
        }
    }

    fn mb_oldest_of_box(st: &State, box_id: &str) -> Option<u64> {
        let b = st.mb_boxes.get(box_id)?;
        b.devs.values().flat_map(|m| m.latest.into_iter().chain(m.items.front().copied())).min()
    }

    #[allow(clippy::too_many_arguments)]
    fn mb_put(&self, st: &mut State, box_id: &str, dev_id: &str, d: &str, latest: bool, src: &str, now: i64) -> Option<&'static str> {
        let l = &self.o.limits;
        let b64ok = {
            let core = d.trim_end_matches('=');
            !core.is_empty() && d.len() - core.len() <= 2 && core.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        };
        if !b64ok {
            return Some("bad_data");
        }
        if if latest { d.len() > l.mailbox_latest_bytes } else { d.len() > l.mailbox_bytes } {
            return Some("too_large");
        }
        self.mb_prune_one(st, box_id, dev_id, now);
        if !st.mb_boxes.contains_key(box_id) && !self.new_box_allowed(st, src, now) {
            return Some("relay_busy");
        }
        let cost = d.len() + ITEM_OVERHEAD;
        if latest && let Some(s) = st.mb_boxes.get(box_id).and_then(|b| b.devs.get(dev_id)).and_then(|m| m.latest) {
            self.mb_remove_entry(st, s);
        }
        if !latest {
            while let Some(m) = st.mb_boxes.get(box_id).and_then(|b| b.devs.get(dev_id)) {
                let Some(first) = m.items.front().copied() else { break };
                if m.items.len() >= l.mailbox_items || m.bytes + cost > l.mailbox_bytes + MAILBOX_OVERHEAD {
                    self.mb_remove_entry(st, first);
                } else {
                    break;
                }
            }
            let mb = st.mb_boxes.get(box_id).and_then(|b| b.devs.get(dev_id)).map_or(MAILBOX_OVERHEAD, |m| m.bytes);
            if mb + cost > l.mailbox_bytes + MAILBOX_OVERHEAD {
                self.mb_tidy(st, box_id, dev_id);
                return Some("too_large");
            }
        }
        loop {
            let b = st.mb_boxes.get(box_id);
            let has_m = b.is_some_and(|b| b.devs.contains_key(dev_id));
            let need = cost + if has_m { 0 } else { MAILBOX_OVERHEAD } + if b.is_some() { 0 } else { BOX_OVERHEAD };
            if b.map_or(0, |b| b.bytes) + need > l.mailbox_bytes_per_box {
                match Self::mb_oldest_of_box(st, box_id) {
                    Some(old) => {
                        self.mb_evict(st, old);
                        continue;
                    }
                    None => {
                        self.mb_tidy(st, box_id, dev_id);
                        return Some("too_large");
                    }
                }
            }
            let sb = st.srcs.get(src);
            if sb.map_or(0, |s| s.bytes) + need as i64 > l.mailbox_bytes_per_source as i64 {
                match sb.and_then(|s| s.items.first().copied()) {
                    Some(old) => {
                        self.mb_evict(st, old);
                        continue;
                    }
                    None => {
                        self.mb_tidy(st, box_id, dev_id);
                        return Some("relay_busy");
                    }
                }
            }
            if st.mailbox_total + need as i64 > l.mailbox_total_bytes as i64 || (!has_m && st.mailbox_count >= l.max_mailboxes) {
                match Self::src_biggest(st).or_else(|| st.items.keys().next().copied()) {
                    Some(old) => {
                        self.mb_evict(st, old);
                        continue;
                    }
                    None => {
                        self.mb_tidy(st, box_id, dev_id);
                        return Some("relay_full");
                    }
                }
            }
            break;
        }
        if !st.mb_boxes.contains_key(box_id) {
            st.mb_boxes.insert(box_id.into(), MbBox { bytes: BOX_OVERHEAD, devs: HashMap::new(), src: src.into() });
            st.mailbox_total += BOX_OVERHEAD as i64;
            Self::src_adjust(st, src, BOX_OVERHEAD as i64);
        }
        if !st.mb_boxes.get(box_id).is_some_and(|b| b.devs.contains_key(dev_id)) {
            if let Some(b) = st.mb_boxes.get_mut(box_id) {
                b.devs.insert(dev_id.into(), Mbox { bytes: MAILBOX_OVERHEAD, src: src.into(), ..Mbox::default() });
                b.bytes += MAILBOX_OVERHEAD;
            }
            st.mailbox_count += 1;
            st.mailbox_total += MAILBOX_OVERHEAD as i64;
            Self::src_adjust(st, src, MAILBOX_OVERHEAD as i64);
        }
        st.mb_seq += 1;
        let seq = st.mb_seq;
        let id = if latest { "latest".to_string() } else { seq.to_string() };
        st.items.insert(seq, Item { id, ts: now, d: d.into(), cost, box_id: box_id.into(), dev_id: dev_id.into(), src: src.into() });
        if let Some(b) = st.mb_boxes.get_mut(box_id) {
            if let Some(m) = b.devs.get_mut(dev_id) {
                if latest {
                    m.latest = Some(seq);
                } else {
                    m.items.push_back(seq);
                }
                m.bytes += cost;
            }
            b.bytes += cost;
        }
        Self::src_adjust(st, src, cost as i64);
        if let Some(s) = st.srcs.get_mut(src) {
            s.items.insert(seq);
        }
        st.mailbox_total += cost as i64;
        None
    }

    // ── Betrieb ──────────────────────────────────────────────────────────────────────────────────────────────────

    /// `stats()`.
    pub fn stats(&self) -> Value {
        let st = self.lock();
        let online = st.boxes.values().filter(|e| e.conn.is_some()).count();
        let devices: usize = st.boxes.values().map(|e| e.devices.len()).sum();
        json!({ "boxesOnline": online, "deviceConnections": devices, "mailboxes": st.mailbox_count, "mailboxBytes": st.mailbox_total,
                "mailboxSources": st.srcs.len(), "connections": st.conns.len() })
    }

    /// `close()` – alle Verbindungen mit 4011 trennen, alles vergessen.
    pub fn close(&self) {
        let mut st = self.lock();
        st.closed = true;
        let ids: Vec<u64> = st.conn_order.clone();
        for id in ids {
            self.close_conn(&mut st, id, close::SHUTDOWN, "shutdown");
        }
        st.mb_boxes.clear();
        st.items.clear();
        st.srcs.clear();
        st.src_order.clear();
        st.new_box_tokens.clear();
        st.per_group.clear();
        st.per_wide.clear();
        st.revoked.clear();
        st.revoked_per_src.clear();
        st.revoked_per_wide.clear();
        st.mailbox_count = 0;
        st.mailbox_total = 0;
    }
}

fn safe_equal(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    x.len() == y.len() && x.iter().zip(y).fold(0u8, |acc, (p, q)| acc | (p ^ q)) == 0
}

/// Base64url-Prüfung wie `fromB64u` ohne Längenvorgabe (für Tests der Briefkasten-Blöcke).
pub fn is_b64u(s: &str) -> bool {
    from_b64u(s, None).is_ok()
}

// ── Speicher-Sockets (eingebettetes Relay ↔ Box-Agent, `createMemorySocketPair`) ────────────────────────────────

/// Ereignis an einem Kanal-Socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SockEvent {
    Text(String),
    Closed { code: u16, reason: String },
}

/// Socket, der Rahmen in einen Kanal legt (Relay-Seite des Box-Agenten, Handy-WebSocket).
pub struct ChanSock {
    tx: tokio::sync::mpsc::UnboundedSender<SockEvent>,
    closed: std::sync::atomic::AtomicBool,
}

impl ChanSock {
    pub fn new() -> (Arc<Self>, tokio::sync::mpsc::UnboundedReceiver<SockEvent>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Arc::new(Self { tx, closed: std::sync::atomic::AtomicBool::new(false) }), rx)
    }
}

impl RelaySock for ChanSock {
    fn send(&self, text: String) {
        if !self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = self.tx.send(SockEvent::Text(text));
        }
    }
    fn close(&self, code: u16, reason: &str) {
        if !self.closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let _ = self.tx.send(SockEvent::Closed { code, reason: reason.into() });
        }
    }
}
