//! `services/wallbox/ocpp-server.js` @84694cce — DVhubs OCPP-1.6J-Zentrale: Ladepunkte verbinden sich per WebSocket
//! (`ws://<dvhub>:8889/<id>`), DVhub nimmt Boot, Status, Zählerwerte und Vorgänge an und kann Aktionen senden.
//!
//! Nur aus dem eigenen Netz (RFC 1918, Loopback, fe80/fc/fd); mit Passwort per Basic Auth. Schreibende Aktionen
//! (alles außer `TriggerMessage`, `GetConfiguration`, `GetCompositeSchedule`) laufen über das Tor
//! ([`WallboxIo::permit_write`]); für die Tor-Senke `OcppSink` bietet die Zentrale [`dvhub_gate::sinks::ocpp::OcppChannel`].

use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};

use crate::evcc_integration::PushLog;
use crate::wallbox_io::{Io, js_round, n, num_of};

pub const DEFAULT_PORT: u16 = 8889;
const HEARTBEAT_S: u64 = 60;
const METER_INTERVAL_S: u64 = 10;
/// Feste, großzügige Obergrenzen (echte Anlagen erreichen sie nie): gleichzeitige Handshakes, Frist je Handshake,
/// bekannte Ladepunkte, Connectoren je Ladepunkt, offene Aufrufe je Ladepunkt, Sendewarteschlange, Nachrichtengröße,
/// Länge der Ladepunkt-ID.
pub const MAX_HANDSHAKES: usize = 64;
pub const HANDSHAKE_TIMEOUT_S: u64 = 10;
pub const MAX_POINTS: usize = 256;
pub const MAX_CONNECTORS: usize = 64;
pub const MAX_PENDING: usize = 64;
pub const SEND_QUEUE: usize = 256;
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;
pub const MAX_ID_LEN: usize = 128;
const READ_ACTIONS: [&str; 3] = ["TriggerMessage", "GetConfiguration", "GetCompositeSchedule"];

/// `privateAddress(addr)`.
pub fn private_address(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback() && o == [127, 0, 0, 1]
                || o[0] == 10
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            let s = v6.to_string().to_lowercase();
            s.starts_with("fe80") || s.starts_with("fd") || s.starts_with("fc")
        }
    }
}

fn to_watts(v: Option<&Value>, unit: Option<&Value>) -> Value {
    let x = num_of(v);
    if !x.is_finite() {
        return Value::Null;
    }
    let kw =
        unit.filter(|u| dvhub_config::js::truthy(Some(u))).is_some_and(|u| dvhub_config::js::to_js_string(Some(u)).to_lowercase() == "kw");
    n(js_round(if kw { x * 1000.0 } else { x }))
}

fn to_wh(v: Option<&Value>, unit: Option<&Value>) -> Value {
    let x = num_of(v);
    if !x.is_finite() {
        return Value::Null;
    }
    let kwh =
        unit.filter(|u| dvhub_config::js::truthy(Some(u))).is_some_and(|u| dvhub_config::js::to_js_string(Some(u)).to_lowercase() == "kwh");
    n(js_round(if kwh { x * 1000.0 } else { x }))
}

/// Ladepunkt-ID aus dem Pfad (`/ocpp/<id>` oder `/<id>`, URL-dekodiert).
pub fn cp_id_from_path(path: &str) -> String {
    let p = path.split('?').next().unwrap_or("");
    let p = p.trim_start_matches('/');
    let p = p.strip_prefix("ocpp/").unwrap_or(p);
    let p = p.trim_end_matches('/');
    percent_decode(p)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(h), Some(l)) =
                (b.get(i + 1).and_then(|c| (*c as char).to_digit(16)), b.get(i + 2).and_then(|c| (*c as char).to_digit(16)))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Messwerte kommen nur während der Ladung: Endet sie, bliebe die letzte Leistung sonst stehen. Der nächste Messwert gilt wieder.
fn ohne_ladung(c: &mut Value) {
    for k in ["powerW", "currentA"] {
        if !c[k].is_null() {
            c[k] = json!(0);
        }
    }
}

fn empty_connector() -> Value {
    json!({"status": null, "errorCode": null, "transactionId": null, "powerW": null, "energyWh": null, "currentA": null, "meterAt": null})
}

struct Conn {
    epoch: u64,
    tx: mpsc::Sender<Message>,
}

struct Cp {
    id: String,
    conn: Option<Conn>,
    vendor: Value,
    model: Value,
    firmware: Value,
    connectors: BTreeMap<i64, Value>,
    /// Zuletzt gemeldeter Vorgang je Connector: Nummer und „von DVhub gestartet“.
    started: BTreeMap<i64, (i64, bool)>,
    connected_at: Value,
    last_seen: Value,
    pending: HashMap<String, (String, oneshot::Sender<Value>)>,
}

#[derive(Default)]
struct Inner {
    /// Einfügereihenfolge wie Node `Map`.
    order: Vec<String>,
    points: HashMap<String, Cp>,
    listening_port: Option<u16>,
    local_addr: Option<SocketAddr>,
    last_error: Option<String>,
    msg_id: u64,
    tx_id: i64,
    epoch: u64,
    task: Option<JoinHandle<()>>,
    /// Wird bei jedem `start`/`stop` erhöht: Handshakes älterer Listener werden nicht mehr registriert.
    listen_gen: u64,
}

/// Abhängigkeiten der Zentrale.
pub struct OcppDeps {
    /// `ctx.getCfg().ocpp`.
    pub cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub log: PushLog,
    pub io: Io,
    /// Not-Halt („als ob aus“): keine Konfiguration beim Boot senden (Node `state.ctrl.discretionaryWritesPaused`).
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub call_timeout_ms: u64,
}

pub struct OcppServer {
    d: OcppDeps,
    inner: Mutex<Inner>,
    handshakes: Arc<std::sync::atomic::AtomicUsize>,
    me: Weak<OcppServer>,
}

fn iso(ms: i64) -> Value {
    dvhub_types::tz::iso_string(ms as f64).map_or(Value::Null, Value::String)
}

impl OcppServer {
    pub fn new(d: OcppDeps) -> Arc<Self> {
        let tx_id = ((d.now_ms)() / 1000).rem_euclid(1_000_000);
        Arc::new_cyclic(|me| Self {
            d,
            inner: Mutex::new(Inner { tx_id, ..Default::default() }),
            handshakes: Arc::default(),
            me: me.clone(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn cfg(&self) -> Value {
        (self.d.cfg)()
    }

    fn port_of(c: &Value) -> u16 {
        let p = num_of(c.get("port"));
        if p.is_nan() || p == 0.0 { DEFAULT_PORT } else { p as u16 }
    }

    fn log(&self, e: &str, d: Value) {
        (self.d.log)(e, d);
    }

    /// Tatsächlich gebundene Adresse (Tests mit Port 0).
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.lock().local_addr
    }

    /// Handshakes, die gerade laufen (Tests).
    pub fn pending_handshakes(&self) -> usize {
        self.handshakes.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `start()`.
    pub async fn start(&self) -> Value {
        let c = self.cfg();
        if c.get("enabled") != Some(&Value::Bool(true)) || self.lock().task.is_some() {
            return json!({"started": false});
        }
        let port = Self::port_of(&c);
        let host = c
            .get("host")
            .filter(|h| dvhub_config::js::truthy(Some(h)))
            .map_or("0.0.0.0".to_string(), |h| dvhub_config::js::to_js_string(Some(h)));
        let listener = match TcpListener::bind((host.as_str(), port)).await {
            Ok(l) => l,
            Err(e) => {
                let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                    format!("Port {port} belegt (läuft evcc mit eigener OCPP-Zentrale? Anderen Port wählen)")
                } else {
                    format!("OCPP-Zentrale startet nicht: {e}")
                };
                let mut g = self.lock();
                if g.last_error.as_deref() != Some(&msg) {
                    drop(g);
                    self.log("ocpp_start_error", json!({"port": port, "error": msg}));
                    g = self.lock();
                }
                g.last_error = Some(msg.clone());
                return json!({"started": false, "error": msg});
            }
        };
        let me = self.me.clone();
        let local = listener.local_addr().ok();
        let gen_now = {
            let mut g = self.lock();
            g.listen_gen += 1;
            g.listen_gen
        };
        let counter = Arc::clone(&self.handshakes);
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept().await else {
                    // z. B. keine Dateideskriptoren mehr: nicht im Kreis drehen
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                };
                let Some(srv) = me.upgrade() else { return };
                if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= MAX_HANDSHAKES {
                    counter.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    continue; // Verbindung fällt (drop) – zu viele offene Handshakes
                }
                let guard = HandshakeSlot(Arc::clone(&counter));
                tokio::spawn(async move { srv.on_tcp(stream, peer, gen_now, guard).await });
            }
        });
        {
            let mut g = self.lock();
            g.task = Some(task);
            g.listening_port = Some(port);
            g.local_addr = local;
            g.last_error = None;
        }
        self.log("ocpp_listening", json!({"port": port}));
        json!({"started": true, "port": port})
    }

    /// `stop()`.
    pub async fn stop(&self) {
        let mut g = self.lock();
        let Some(t) = g.task.take() else { return };
        t.abort();
        g.listen_gen += 1;
        for cp in g.points.values_mut() {
            cp.conn = None;
        }
        g.listening_port = None;
        g.local_addr = None;
    }

    /// `reconcile()`: Einstellungen übernehmen (an/aus, Port).
    pub async fn reconcile(&self) {
        let c = self.cfg();
        let port = Self::port_of(&c);
        if c.get("enabled") != Some(&Value::Bool(true)) {
            self.lock().last_error = None;
            if self.lock().task.is_some() {
                self.stop().await;
                self.log("ocpp_stopped", json!({}));
            }
            return;
        }
        let running = {
            let g = self.lock();
            g.task.is_some().then_some(g.listening_port)
        };
        if let Some(p) = running
            && p != Some(port)
        {
            self.stop().await;
        }
        if self.lock().task.is_none() {
            self.start().await;
        }
    }

    async fn on_tcp(self: Arc<Self>, stream: tokio::net::TcpStream, peer: SocketAddr, gen_at: u64, slot: HandshakeSlot) {
        let mut path = String::new();
        let callback = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
            let reject = |code: StatusCode, text: &str| {
                let mut r = ErrorResponse::new(Some(text.to_string()));
                *r.status_mut() = code;
                r
            };
            if !private_address(peer.ip()) {
                return Err(reject(StatusCode::FORBIDDEN, "Forbidden"));
            }
            // Passwort wie Node `verifyClient`: das aktuelle zum Zeitpunkt der Anfrage, nicht beim Annehmen der TCP-Verbindung.
            let pw = {
                let c = self.cfg();
                c.get("password")
                    .filter(|p| dvhub_config::js::truthy(Some(p)))
                    .map(|p| dvhub_config::js::to_js_string(Some(p)))
                    .unwrap_or_default()
            };
            if !pw.is_empty() {
                let hdr = req.headers().get("authorization").and_then(|h| h.to_str().ok()).unwrap_or("");
                let given = hdr
                    .split_once(' ')
                    .filter(|(s, _)| s.eq_ignore_ascii_case("basic"))
                    .and_then(|(_, b)| decode_b64(b.trim()))
                    .map(|t| t.split(':').skip(1).collect::<Vec<_>>().join(":"));
                if given.as_deref() != Some(pw.as_str()) {
                    return Err(reject(StatusCode::UNAUTHORIZED, "Unauthorized"));
                }
            }
            path = req.uri().to_string();
            if cp_id_from_path(&path).chars().count() > MAX_ID_LEN {
                return Err(reject(StatusCode::BAD_REQUEST, "Bad Request"));
            }
            let offered = req
                .headers()
                .get_all("sec-websocket-protocol")
                .iter()
                .filter_map(|h| h.to_str().ok())
                .flat_map(|s| s.split(','))
                .any(|p| p.trim() == "ocpp1.6");
            if offered {
                resp.headers_mut().insert("sec-websocket-protocol", HeaderValue::from_static("ocpp1.6"));
            }
            Ok(resp)
        };
        let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let shake = tokio_tungstenite::accept_hdr_async_with_config(stream, callback, Some(cfg));
        let Ok(Ok(ws)) = tokio::time::timeout(std::time::Duration::from_secs(HANDSHAKE_TIMEOUT_S), shake).await else { return };
        drop(slot);
        let cp_id = cp_id_from_path(&path);
        let (mut sink, mut source) = ws.split();
        let (tx, mut rx) = mpsc::channel::<Message>(SEND_QUEUE);
        let Some(epoch) = ({
            let mut g = self.lock();
            // Der Listener, der diese Verbindung angenommen hat, läuft nicht mehr (stop/Neustart): nicht registrieren.
            if g.listen_gen != gen_at || g.task.is_none() {
                return;
            }
            if !g.points.contains_key(&cp_id) && g.points.len() >= MAX_POINTS {
                // Voll: den ältesten getrennten Ladepunkt verwerfen, sonst abweisen.
                let Some(old) = g.order.iter().find(|i| g.points.get(*i).is_some_and(|c| c.conn.is_none())).cloned() else { return };
                g.points.remove(&old);
                g.order.retain(|i| *i != old);
            }
            g.epoch += 1;
            let epoch = g.epoch;
            let now = iso((self.d.now_ms)());
            if !g.points.contains_key(&cp_id) {
                g.order.push(cp_id.clone());
                g.points.insert(
                    cp_id.clone(),
                    Cp {
                        id: cp_id.clone(),
                        conn: None,
                        vendor: Value::Null,
                        model: Value::Null,
                        firmware: Value::Null,
                        connectors: BTreeMap::new(),
                        started: BTreeMap::new(),
                        connected_at: Value::Null,
                        last_seen: Value::Null,
                        pending: HashMap::new(),
                    },
                );
            }
            if let Some(cp) = g.points.get_mut(&cp_id) {
                // Alte Verbindung desselben Ladepunkts beenden (Sender fällt weg → Schreiber schließt).
                cp.conn = Some(Conn { epoch, tx: tx.clone() });
                cp.pending = HashMap::new();
                cp.connected_at = now.clone();
                cp.last_seen = now;
            }
            Some(epoch)
        }) else {
            return;
        };
        self.log("ocpp_connected", json!({"id": cp_id, "remote": peer.ip().to_string()}));
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        drop(tx);
        while let Some(msg) = source.next().await {
            let Ok(msg) = msg else { break };
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                Message::Close(_) => break,
                _ => continue,
            };
            if !self.is_current(&cp_id, epoch) {
                break;
            }
            self.on_message(&cp_id, &text);
        }
        writer.abort();
        // close
        let pend = {
            let mut g = self.lock();
            let Some(cp) = g.points.get_mut(&cp_id) else { return };
            let mine = cp.conn.as_ref().is_some_and(|c| c.epoch == epoch);
            if mine {
                cp.conn = None;
            }
            (mine, if mine { std::mem::take(&mut cp.pending) } else { HashMap::new() })
        };
        if pend.0 {
            self.log("ocpp_disconnected", json!({"id": cp_id}));
        }
        for (_, (_, p)) in pend.1 {
            let _ = p.send(json!([4, null, "GenericError", "Verbindung getrennt"]));
        }
    }

    fn is_current(&self, cp_id: &str, epoch: u64) -> bool {
        self.lock().points.get(cp_id).and_then(|c| c.conn.as_ref()).is_some_and(|c| c.epoch == epoch)
    }

    fn send_to(&self, cp_id: &str, v: &Value) {
        let mut g = self.lock();
        let Some(cp) = g.points.get_mut(cp_id) else { return };
        if let Some(c) = cp.conn.as_ref()
            && c.tx.try_send(Message::Text(dvhub_core::http::json_text(v).into())).is_err()
        {
            // Gegenstelle liest nicht (Warteschlange voll) oder ist schon weg: Verbindung kappen statt unbegrenzt puffern.
            cp.conn = None;
        }
    }

    fn on_message(&self, cp_id: &str, raw: &str) {
        let now = (self.d.now_ms)();
        if let Some(cp) = self.lock().points.get_mut(cp_id) {
            cp.last_seen = iso(now);
        }
        let Ok(m) = serde_json::from_str::<Value>(raw) else { return };
        let Some(a) = m.as_array() else { return };
        let kind = num_of(a.first());
        if kind == 2.0 {
            let id = a.get(1).cloned().unwrap_or(Value::Null);
            let action = a.get(2).map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_default();
            let p = a.get(3).cloned().unwrap_or(Value::Null);
            self.handle_call(cp_id, id, &action, &p);
        } else if kind == 3.0 || kind == 4.0 {
            let key = a.get(1).map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_default();
            let pend = self.lock().points.get_mut(cp_id).and_then(|cp| cp.pending.remove(&key));
            if let Some((_, tx)) = pend {
                let _ = tx.send(m.clone());
            }
        }
    }

    fn reply(&self, cp: &str, id: Value, payload: Value) {
        self.send_to(cp, &json!([3, id, payload]));
    }

    /// Connector-Eintrag; neue Kennungen über [`MAX_CONNECTORS`] hinaus werden ignoriert (`None`).
    fn connector<'a>(cp: &'a mut Cp, n: Option<&Value>) -> Option<&'a mut Value> {
        let k = num_of(n);
        let k = if k.is_nan() { 0 } else { k as i64 };
        if !cp.connectors.contains_key(&k) && cp.connectors.len() >= MAX_CONNECTORS {
            return None;
        }
        Some(cp.connectors.entry(k).or_insert_with(empty_connector))
    }

    fn handle_call(&self, cp_id: &str, id: Value, action: &str, p: &Value) {
        let now = (self.d.now_ms)();
        let t = iso(now);
        let g = |k: &str| p.get(k).cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null);
        match action {
            "BootNotification" => {
                let (vendor, model) = {
                    let mut inner = self.lock();
                    let Some(cp) = inner.points.get_mut(cp_id) else { return };
                    cp.vendor = g("chargePointVendor");
                    cp.model = g("chargePointModel");
                    cp.firmware = g("firmwareVersion");
                    (cp.vendor.clone(), cp.model.clone())
                };
                self.reply(cp_id, id, json!({"status": "Accepted", "currentTime": t, "interval": HEARTBEAT_S}));
                self.log("ocpp_boot", json!({"id": cp_id, "vendor": vendor, "model": model}));
                let ro = self.d.io.read_only();
                if (self.d.paused)() || ro {
                    self.log("ocpp_boot_config_skipped", json!({"id": cp_id, "reason": if ro { "read_only" } else { "not_halt" }}));
                    return;
                }
                if let Some(me) = self.me.upgrade() {
                    let id = cp_id.to_string();
                    tokio::spawn(async move {
                        let a = me.call_action(
                            &id,
                            "ChangeConfiguration",
                            json!({"key": "MeterValueSampleInterval", "value": METER_INTERVAL_S.to_string()}),
                        );
                        let b = me.call_action(&id, "ChangeConfiguration", json!({"key": "MeterValuesSampledData", "value": "Energy.Active.Import.Register,Power.Active.Import,Current.Import"}));
                        let _ = tokio::join!(a, b);
                    });
                }
            }
            "Heartbeat" => self.reply(cp_id, id, json!({"currentTime": t})),
            "StatusNotification" => {
                if let Some(cp) = self.lock().points.get_mut(cp_id)
                    && let Some(c) = Self::connector(cp, p.get("connectorId"))
                {
                    c["status"] = g("status");
                    if c["status"] != "Charging" {
                        ohne_ladung(c);
                    }
                    c["errorCode"] = g("errorCode");
                }
                self.reply(cp_id, id, json!({}));
            }
            "MeterValues" => {
                if let Some(cp) = self.lock().points.get_mut(cp_id)
                    && let Some(c) = Self::connector(cp, p.get("connectorId"))
                {
                    {
                        let mut currents = Vec::new();
                        for mv in p.get("meterValue").and_then(Value::as_array).into_iter().flatten() {
                            for sv in mv.get("sampledValue").and_then(Value::as_array).into_iter().flatten() {
                                let m = sv
                                    .get("measurand")
                                    .filter(|m| dvhub_config::js::truthy(Some(m)))
                                    .and_then(Value::as_str)
                                    .unwrap_or("Energy.Active.Import.Register");
                                let phase = dvhub_config::js::truthy(sv.get("phase"));
                                if m == "Power.Active.Import" && !phase {
                                    c["powerW"] = to_watts(sv.get("value"), sv.get("unit"));
                                } else if m == "Energy.Active.Import.Register" && !phase {
                                    c["energyWh"] = to_wh(sv.get("value"), sv.get("unit"));
                                } else if m == "Current.Import" {
                                    let a = num_of(sv.get("value"));
                                    if a.is_finite() {
                                        currents.push(a);
                                    }
                                }
                            }
                        }
                        if !currents.is_empty() {
                            c["currentA"] = n(crate::wallbox_io::js_max_of(&currents));
                        }
                        if let Some(tx) = p.get("transactionId").filter(|v| !v.is_null()) {
                            c["transactionId"] = tx.clone();
                        }
                        c["meterAt"] = t.clone();
                    }
                }
                self.reply(cp_id, id, json!({}));
            }
            "Authorize" => self.reply(cp_id, id, json!({"idTagInfo": {"status": "Accepted"}})),
            "StartTransaction" => {
                let tx = {
                    let mut inner = self.lock();
                    inner.tx_id += 1;
                    let tx = inner.tx_id;
                    if let Some(cp) = inner.points.get_mut(cp_id)
                        && let Some(c) = Self::connector(cp, p.get("connectorId"))
                    {
                        c["transactionId"] = json!(tx);
                        let own = p.get("idTag").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case(crate::ocpp::ID_TAG));
                        cp.started.insert(num_of(p.get("connectorId")) as i64, (tx, own));
                    }
                    tx
                };
                self.log(
                    "ocpp_transaction_start",
                    json!({"id": cp_id, "connectorId": p.get("connectorId").cloned().unwrap_or(Value::Null), "transactionId": tx}),
                );
                self.reply(cp_id, id, json!({"transactionId": tx, "idTagInfo": {"status": "Accepted"}}));
            }
            "StopTransaction" => {
                if let Some(cp) = self.lock().points.get_mut(cp_id) {
                    let want = p.get("transactionId");
                    for c in cp.connectors.values_mut() {
                        if want.is_some() && c.get("transactionId") == want && !c["transactionId"].is_null() {
                            c["transactionId"] = Value::Null;
                            ohne_ladung(c);
                        }
                    }
                }
                self.log(
                    "ocpp_transaction_stop",
                    json!({"id": cp_id, "transactionId": p.get("transactionId").cloned().unwrap_or(Value::Null)}),
                );
                self.reply(cp_id, id, json!({"idTagInfo": {"status": "Accepted"}}));
            }
            "DataTransfer" => self.reply(cp_id, id, json!({"status": "UnknownVendorId"})),
            "FirmwareStatusNotification" | "DiagnosticsStatusNotification" => self.reply(cp_id, id, json!({})),
            _ => self.send_to(cp_id, &json!([4, id, "NotImplemented", format!("Aktion {action} wird von DVhub nicht unterstützt"), {}])),
        }
    }

    /// Aufruf ohne Lese-Modus/Tor-Prüfung (für die Tor-Senke, die selbst das Tor ist).
    pub async fn call_raw(&self, cp_id: &str, action: &str, payload: Value) -> Value {
        let (id, rx) = {
            let mut g = self.lock();
            if !g.points.get(cp_id).is_some_and(|c| c.conn.is_some()) {
                return json!({"ok": false, "error": format!("Ladepunkt {cp_id} nicht verbunden")});
            }
            g.msg_id += 1;
            let id = format!("dv{}", g.msg_id);
            let Some(cp) = g.points.get_mut(cp_id) else { return json!({"ok": false}) };
            if cp.pending.len() >= MAX_PENDING {
                return json!({"ok": false, "error": format!("{action}: zu viele offene Aufrufe")});
            }
            let (tx, rx) = oneshot::channel();
            cp.pending.insert(id.clone(), (action.to_string(), tx));
            (id, rx)
        };
        self.send_to(cp_id, &json!([2, id, action, payload]));
        let r = tokio::time::timeout(std::time::Duration::from_millis(self.d.call_timeout_ms), rx).await;
        match r {
            Ok(Ok(m)) => {
                if num_of(m.get(0)) == 3.0 {
                    let pl = m.get(2).filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!({}));
                    json!({"ok": true, "payload": pl})
                } else {
                    let code = m.get(2).map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_default();
                    let text = m
                        .get(3)
                        .filter(|v| dvhub_config::js::truthy(Some(v)))
                        .map(|v| dvhub_config::js::to_js_string(Some(v)))
                        .unwrap_or_default();
                    json!({"ok": false, "error": dvhub_config::js::trim(&format!("{action}: {code} {text}")).to_string()})
                }
            }
            _ => {
                if let Some(cp) = self.lock().points.get_mut(cp_id) {
                    cp.pending.remove(&id);
                }
                json!({"ok": false, "error": format!("{action}: keine Antwort")})
            }
        }
    }

    /// `callAction(cpId, action, payload)`.
    pub async fn call_action(&self, cp_id: &str, action: &str, payload: Value) -> Value {
        if !READ_ACTIONS.contains(&action) {
            if self.d.io.read_only() {
                return json!({"ok": false, "error": "read_only"});
            }
            if let Err(e) = self.d.io.permit_write(&format!("ocpp:{cp_id}"), action).await {
                return json!({"ok": false, "error": e});
            }
        }
        self.call_raw(cp_id, action, payload).await
    }

    fn view(cp: &Cp) -> Value {
        let mut conns = Map::new();
        for (k, v) in &cp.connectors {
            conns.insert(k.to_string(), v.clone());
        }
        json!({
            "id": cp.id, "connected": cp.conn.is_some(), "vendor": cp.vendor, "model": cp.model, "firmware": cp.firmware,
            "connectedAt": cp.connected_at, "lastSeen": cp.last_seen, "connectors": conns,
        })
    }

    pub fn charge_point_view(&self, id: &str) -> Option<Value> {
        self.lock().points.get(id).map(Self::view)
    }

    pub fn list_view(&self) -> Vec<Value> {
        let g = self.lock();
        g.order.iter().filter_map(|id| g.points.get(id)).map(Self::view).collect()
    }

    /// `status()` (für `GET /api/ocpp/status`).
    pub fn status(&self) -> Value {
        let c = self.cfg();
        let (listening, err) = {
            let g = self.lock();
            (g.task.is_some(), g.last_error.clone())
        };
        json!({"enabled": c.get("enabled") == Some(&Value::Bool(true)), "listening": listening, "port": Self::port_of(&c), "error": err, "chargePoints": self.list_view()})
    }
}

#[async_trait::async_trait]
impl crate::ocpp::OcppApi for OcppServer {
    async fn call_action(&self, cp: &str, action: &str, payload: Value) -> Value {
        OcppServer::call_action(self, cp, action, payload).await
    }
    fn charge_point(&self, id: &str) -> Option<Value> {
        self.charge_point_view(id)
    }
    fn list(&self) -> Vec<Value> {
        self.list_view()
    }
    fn own_transaction(&self, cp: &str, connector: u32, tx: &Value) -> Option<bool> {
        let g = self.lock();
        let (nr, own) = g.points.get(cp)?.started.get(&i64::from(connector))?;
        (tx.as_i64() == Some(*nr)).then_some(*own)
    }
}

/// Belegter Handshake-Platz; wird beim Fallenlassen frei.
struct HandshakeSlot(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for HandshakeSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn decode_b64(s: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn adressen_und_pfade_wie_node() {
        for (a, ok) in [
            ("127.0.0.1", true),
            ("10.1.2.3", true),
            ("172.16.0.1", true),
            ("172.32.0.1", false),
            ("192.168.77.5", true),
            ("8.8.8.8", false),
            ("::1", true),
            ("::ffff:192.168.1.2", true),
            ("fd00::1", true),
            ("2001:db8::1", false),
        ] {
            assert_eq!(private_address(a.parse().unwrap()), ok, "{a}");
        }
        assert_eq!(cp_id_from_path("/ocpp/Box%201/?x=1"), "Box 1");
        assert_eq!(cp_id_from_path("//wb7"), "wb7");
        assert_eq!(decode_b64("dXNlcjpwYTpzcw==").unwrap(), "user:pa:ss");
        assert_eq!(to_watts(Some(&json!("1.5")), Some(&json!("kW"))), json!(1500));
        assert_eq!(to_wh(Some(&json!(12.4)), None), json!(12));
    }
}
