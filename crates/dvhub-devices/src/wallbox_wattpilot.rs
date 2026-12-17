//! Fronius Wattpilot über seine lokale WebSocket-Schnittstelle (Node `services/wallbox/wattpilot.js` und
//! `createWattpilotAdapter` in `adapters.js` @84694cce).
//!
//! Anmeldung „pbkdf2“: Schlüssel = Base64(PBKDF2-SHA512(Passwort, Seriennummer, 100 000 Runden, 256 Byte))[..32];
//! Antwort auf `authRequired`: sha256(token3 + token2 + sha256(token1 + Schlüssel)). Schreibbefehle gehen als
//! `securedMsg` mit HMAC-SHA256. Eine Verbindung je Box und Passwort für alle Aufrufer.
//!
//! Rust (A12): jeder `setValue` fragt vorher [`WallboxIo::permit_write`] (Tor); die Verbindung geht nur zu Adressen im
//! eigenen Netz (wie `ctx.http.lan`), Node prüft das nicht (A-P08 im Abweichungsbericht).

use async_trait::async_trait;
use futures_util::{FutureExt, SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256, Sha512};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, is_ok, js_min, n, num_of, obj, read_only_res, whole_amps};
use crate::wallbox_steps::{StepOpts, may_proceed, step_aborted};

const PBKDF2_ROUNDS: u32 = 100_000;
const CONNECT_TIMEOUT_MS: u64 = 8_000;
const RESPONSE_TIMEOUT_MS: u64 = 5_000;
const STALE_MS: f64 = 60_000.0;

fn pbkdf2_sha512(password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) {
    for (i, chunk) in out.chunks_mut(64).enumerate() {
        let Ok(mut mac) = Hmac::<Sha512>::new_from_slice(password) else { return };
        mac.update(salt);
        mac.update(&(i as u32 + 1).to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        let mut t = u;
        for _ in 1..rounds {
            let Ok(mut m) = Hmac::<Sha512>::new_from_slice(password) else { return };
            m.update(&u);
            u = m.finalize().into_bytes();
            for (a, b) in t.iter_mut().zip(u.iter()) {
                *a ^= b;
            }
        }
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
}

/// Schlüssel aus Passwort und Seriennummer (32 Zeichen).
pub fn wattpilot_password_key(password: &str, serial: &str) -> String {
    let mut out = [0u8; 256];
    pbkdf2_sha512(password.as_bytes(), serial.as_bytes(), PBKDF2_ROUNDS, &mut out);
    crate::wallbox_io::base64(&out).chars().take(32).collect()
}

/// Abgeleitete Schlüssel je (Passwort, Seriennummer), gemerkt unter SHA-256 statt im Klartext; höchstens 8 Einträge.
static KEY_CACHE: OnceLock<Mutex<Vec<([u8; 32], String)>>> = OnceLock::new();

/// Wie [`wattpilot_password_key`], aber jede Ableitung nur einmal je Prozess. Node rechnet bei jedem `authRequired`
/// neu (`crypto.pbkdf2`, in C schnell); 100 000 Runden SHA-512 brauchen auf kleinen Boards und im Debug-Bau Sekunden
/// und zählen gegen die 8-s-Anmeldefrist. Ergebnis gleich, nur die Rechenzeit fällt weg.
pub fn wattpilot_password_key_cached(password: &str, serial: &str) -> String {
    let mut h = Sha256::new();
    h.update((password.len() as u64).to_le_bytes());
    h.update(password.as_bytes());
    h.update(serial.as_bytes());
    let id: [u8; 32] = h.finalize().into();
    let cache = KEY_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    if let Some((_, k)) = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|(i, _)| *i == id) {
        return k.clone();
    }
    let key = wattpilot_password_key(password, serial);
    let mut g = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !g.iter().any(|(i, _)| *i == id) {
        if g.len() >= 8 {
            g.remove(0);
        }
        g.push((id, key.clone()));
    }
    key
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Antwort auf `authRequired`.
pub fn wattpilot_auth_hash(key: &str, token1: &str, token2: &str, token3: &str) -> String {
    let h1 = sha256_hex(&format!("{token1}{key}"));
    sha256_hex(&format!("{token3}{token2}{h1}"))
}

/// HMAC eines Schreibbefehls.
pub fn wattpilot_hmac(key: &str, payload: &str) -> String {
    let Ok(mut m) = Hmac::<Sha256>::new_from_slice(key.as_bytes()) else { return String::new() };
    m.update(payload.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

fn js_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => dvhub_config::js::to_js_string(Some(other)),
    }
}

#[derive(Default)]
struct Inner {
    tx: Option<mpsc::UnboundedSender<Message>>,
    epoch: u64,
    key: Option<String>,
    serial: Option<String>,
    authed: bool,
    last_error: Option<String>,
    last_message_at: f64,
    request_no: u64,
    status: Map<String, Value>,
    pending: HashMap<String, oneshot::Sender<Value>>,
    auth_waiter: Option<oneshot::Sender<Value>>,
}

/// Eine Verbindung zu einem Wattpilot (Node `createWattpilotConnection`).
pub struct WattpilotConnection {
    pub host: String,
    pw: String,
    io: Io,
    inner: Mutex<Inner>,
    connecting: tokio::sync::Mutex<()>,
}

fn clean_host(h: &str) -> String {
    let mut s = h.trim().to_string();
    for p in ["ws://", "wss://", "http://", "https://"] {
        if s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)) {
            s = s[p.len()..].to_string();
            break;
        }
    }
    s.split('/').next().unwrap_or("").to_string()
}

impl WattpilotConnection {
    pub fn new(settings: &Value, io: Io) -> Arc<Self> {
        Arc::new(Self {
            host: clean_host(&js_string(settings.get("host"))),
            pw: js_string(settings.get("password")),
            io,
            inner: Mutex::new(Inner::default()),
            connecting: tokio::sync::Mutex::new(()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn reset_locked(g: &mut Inner, error: Option<&str>) {
        if let Some(e) = error {
            g.last_error = Some(e.chars().take(160).collect());
        }
        g.authed = false;
        let msg = g.last_error.clone().unwrap_or_else(|| "connection closed".into());
        for (_, p) in g.pending.drain() {
            let _ = p.send(json!({"ok": false, "error": msg}));
        }
        if let Some(tx) = g.tx.take() {
            let _ = tx.send(Message::Close(None));
        }
        g.epoch += 1;
        if let Some(w) = g.auth_waiter.take() {
            let _ = w.send(json!({"ok": false, "error": g.last_error}));
        }
    }

    /// Wartende Anmeldung melden, sobald sie gelungen ist (Node `if (authed) done({ ok: true })`).
    fn release_auth(&self, epoch: u64) {
        let mut g = self.lock();
        if g.epoch == epoch
            && g.authed
            && let Some(w) = g.auth_waiter.take()
        {
            let _ = w.send(json!({"ok": true}));
        }
    }

    fn reset(&self, error: Option<&str>) {
        Self::reset_locked(&mut self.lock(), error);
    }

    fn send(&self, v: &Value) -> Result<(), String> {
        let g = self.lock();
        let tx = g.tx.as_ref().ok_or("Verbindung geschlossen")?;
        tx.send(Message::Text(dvhub_core::http::json_text(v).into())).map_err(|e| e.to_string())
    }

    async fn on_message(self: &Arc<Self>, raw: &str, epoch: u64) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else { return };
        let now = self.io.now_ms();
        {
            let mut g = self.lock();
            if g.epoch != epoch {
                return;
            }
            g.last_message_at = now;
        }
        match msg.get("type").and_then(Value::as_str).unwrap_or("") {
            "hello" => self.lock().serial = Some(js_string(msg.get("serial"))),
            "authRequired" => {
                let hash = msg.get("hash").and_then(Value::as_str).filter(|h| !h.is_empty()).unwrap_or("pbkdf2").to_string();
                if hash != "pbkdf2" {
                    self.reset(Some(&format!("Anmeldeverfahren {hash} wird nicht unterstützt")));
                    return;
                }
                let (pw, serial) = (self.pw.clone(), self.lock().serial.clone().unwrap_or_default());
                let key = tokio::task::spawn_blocking(move || wattpilot_password_key_cached(&pw, &serial)).await.unwrap_or_default();
                let mut t3 = [0u8; 16];
                if getrandom::fill(&mut t3).is_err() {
                    self.reset(Some("Zufallszahl fehlt"));
                    return;
                }
                let token3 = hex::encode(t3);
                let hash = wattpilot_auth_hash(&key, &js_string(msg.get("token1")), &js_string(msg.get("token2")), &token3);
                self.lock().key = Some(key);
                if let Err(e) = self.send(&json!({"type": "auth", "token3": token3, "hash": hash})) {
                    self.reset(Some(&e));
                }
            }
            "authError" => self.reset(Some("Passwort abgelehnt")),
            "authSuccess" => {
                // Gemeldet wird erst nach den übrigen sofort lesbaren Rahmen (`release_auth` im Lesetakt).
                let mut g = self.lock();
                g.authed = true;
                g.last_error = None;
            }
            "fullStatus" | "deltaStatus" => {
                if let Some(Value::Object(s)) = msg.get("status") {
                    self.lock().status.extend(s.clone());
                }
            }
            "response" => {
                let mut g = self.lock();
                if let Some(Value::Object(s)) = msg.get("status") {
                    g.status.extend(s.clone());
                }
                let id = js_string(msg.get("requestId"));
                let p = g.pending.remove(&id).or_else(|| g.pending.remove(&format!("{id}sm")));
                g.pending.remove(&format!("{id}sm"));
                if let Some(p) = p {
                    let r = if dvhub_config::js::truthy(msg.get("success")) {
                        json!({"ok": true})
                    } else {
                        let m = js_string(msg.get("message"));
                        json!({"ok": false, "error": if m.is_empty() { "Wattpilot lehnt ab".to_string() } else { m }})
                    };
                    let _ = p.send(r);
                }
            }
            _ => {}
        }
    }

    async fn open(self: &Arc<Self>) -> Result<(), String> {
        // Eine Frist für Namensauflösung, TCP und WebSocket-Handshake (Node startet die Zeitüberwachung vor dem
        // Aufbau). Die Verbindung geht ausschließlich an die geprüfte Adresse, nie an eine zweite Auflösung.
        let (host, port) = crate::wallbox_io::host_port(&self.host, 80);
        let url = format!("ws://{}/ws", self.host);
        let aufbau = async {
            let addr =
                tokio::net::lookup_host((host.as_str(), port)).await.map_err(|e| e.to_string())?.next().ok_or("Adresse nicht auflösbar")?;
            if !crate::ocpp_server::private_address(addr.ip()) {
                return Err("Wattpilot: nur Adressen im eigenen Netz".to_string());
            }
            let tcp = tokio::net::TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
            tokio_tungstenite::client_async(url, tcp).await.map_err(|e| e.to_string())
        };
        let (ws, _) = tokio::time::timeout(Duration::from_millis(CONNECT_TIMEOUT_MS), aufbau)
            .await
            .map_err(|_| "Zeitüberschreitung bei der Anmeldung".to_string())??;
        let (mut sink, mut source) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let epoch = {
            let mut g = self.lock();
            g.tx = Some(tx);
            g.epoch += 1;
            g.last_message_at = self.io.now_ms();
            g.epoch
        };
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                let close = matches!(m, Message::Close(_));
                if sink.send(m).await.is_err() || close {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let me = Arc::clone(self);
        tokio::spawn(async move {
            // Node verarbeitet alle Rahmen eines Lesevorgangs, bevor `connect` nach `authSuccess` weiterläuft (die Box
            // schickt `authSuccess` und `fullStatus` zusammen). Darum erst alle sofort lesbaren Rahmen verarbeiten,
            // dann die Anmeldung melden – sonst sieht `status()` direkt nach der Anmeldung einen leeren Stand.
            'lesen: loop {
                let mut next = Some(source.next().await);
                while let Some(item) = next.take() {
                    match item {
                        Some(Ok(Message::Text(t))) => me.on_message(&t, epoch).await,
                        Some(Ok(Message::Binary(b))) => me.on_message(&String::from_utf8_lossy(&b), epoch).await,
                        Some(Ok(Message::Close(_))) | None => {
                            me.release_auth(epoch);
                            break 'lesen;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            me.release_auth(epoch);
                            let mut g = me.lock();
                            if g.epoch == epoch {
                                Self::reset_locked(&mut g, Some(&e.to_string()));
                            }
                            return;
                        }
                    }
                    next = source.next().now_or_never();
                }
                me.release_auth(epoch);
            }
            let mut g = me.lock();
            if g.epoch == epoch {
                let e = g.last_error.clone().unwrap_or_else(|| "Verbindung geschlossen".into());
                Self::reset_locked(&mut g, Some(&e));
            }
        });
        Ok(())
    }

    /// Verbinden und anmelden (Node `connect`).
    pub async fn connect(self: &Arc<Self>) -> Value {
        if self.host.is_empty() {
            return json!({"ok": false, "error": "Wattpilot: Adresse fehlt"});
        }
        if self.pw.is_empty() {
            return json!({"ok": false, "error": "Wattpilot: Passwort fehlt"});
        }
        let _one = self.connecting.lock().await;
        {
            let g = self.lock();
            if g.tx.is_some() && g.authed && self.io.now_ms() - g.last_message_at < STALE_MS {
                return json!({"ok": true});
            }
        }
        if self.lock().tx.is_some() {
            self.reset(Some("keine Nachrichten mehr"));
        }
        let (wt, wr) = oneshot::channel();
        self.lock().auth_waiter = Some(wt);
        if let Err(e) = self.open().await {
            self.reset(Some(&e));
            return json!({"ok": false, "error": self.lock().last_error});
        }
        match tokio::time::timeout(Duration::from_millis(CONNECT_TIMEOUT_MS), wr).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => json!({"ok": false, "error": self.lock().last_error}),
            Err(_) => {
                self.reset(Some("Zeitüberschreitung bei der Anmeldung"));
                json!({"ok": false, "error": self.lock().last_error})
            }
        }
    }

    /// Einen Wert setzen (`amp`, `frc` …); wartet auf die Bestätigung der Box. Vorher fragt das Tor.
    pub async fn set_value(self: &Arc<Self>, name: &str, value: f64) -> Value {
        if let Err(e) = self.io.permit_write("wallbox:wattpilot", &format!("setValue {name}")).await {
            return json!({"ok": false, "error": e});
        }
        let c = self.connect().await;
        if !is_ok(&c) {
            return c;
        }
        // Der Aufbau kann Sekunden dauern: das Tor unmittelbar vor dem Senden noch einmal fragen (Not-Halt dazwischen).
        if let Err(e) = self.io.permit_write("wallbox:wattpilot", &format!("setValue {name}")).await {
            return json!({"ok": false, "error": e});
        }
        let (tx, rx) = oneshot::channel();
        let (id, msg) = {
            let mut g = self.lock();
            g.request_no += 1;
            let no = g.request_no;
            let id = format!("{no}sm");
            let payload = dvhub_core::http::json_text(&json!({"type": "setValue", "requestId": no, "key": name, "value": n(value)}));
            let hmac = wattpilot_hmac(g.key.as_deref().unwrap_or(""), &payload);
            g.pending.insert(id.clone(), tx);
            (id.clone(), json!({"type": "securedMsg", "data": payload, "requestId": id, "hmac": hmac}))
        };
        if let Err(e) = self.send(&msg) {
            self.lock().pending.remove(&id);
            return json!({"ok": false, "error": e});
        }
        match tokio::time::timeout(Duration::from_millis(RESPONSE_TIMEOUT_MS), rx).await {
            Ok(Ok(r)) => r,
            _ => {
                self.lock().pending.remove(&id);
                json!({"ok": false, "error": "Wattpilot hat nicht geantwortet"})
            }
        }
    }

    pub async fn read_status(self: &Arc<Self>) -> Value {
        let c = self.connect().await;
        if !is_ok(&c) {
            return c;
        }
        let g = self.lock();
        json!({"ok": true, "status": Value::Object(g.status.clone()), "serial": g.serial})
    }

    pub fn close(&self) {
        self.reset(None);
    }

    pub fn info(&self) -> Value {
        let g = self.lock();
        json!({"host": self.host, "serial": g.serial, "connected": g.authed, "lastError": g.last_error, "lastMessageAt": g.last_message_at})
    }
}

type Registry = Mutex<HashMap<String, Arc<WattpilotConnection>>>;
static CONNECTIONS: OnceLock<Registry> = OnceLock::new();

/// Eine Verbindung je Box und Passwort (Node `getWattpilotConnection`); neue Zugangsdaten schließen die alte.
pub fn get_wattpilot_connection(settings: &Value, io: &Io) -> Arc<WattpilotConnection> {
    let host = js_string(settings.get("host")).trim().to_string();
    let pw_hash: String = sha256_hex(&js_string(settings.get("password"))).chars().take(16).collect();
    let id = format!("{host}|{pw_hash}");
    let mut m = CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !m.contains_key(&id) {
        let prefix = format!("{host}|");
        let old: Vec<String> = m.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        for k in old {
            if let Some(c) = m.remove(&k) {
                c.close();
            }
        }
        m.insert(id.clone(), WattpilotConnection::new(settings, Arc::clone(io)));
    }
    m.get(&id).cloned().unwrap_or_else(|| WattpilotConnection::new(settings, Arc::clone(io)))
}

/// Nur für Tests.
pub fn reset_wattpilot_connections() {
    let mut m = CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for c in m.values() {
        c.close();
    }
    m.clear();
}

struct WattpilotAdapter {
    s: Settings,
    io: Io,
}

pub fn create_wattpilot_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(WattpilotAdapter { s, io })
}

/// Strom nie über `ama` (Absicherung/Kabel), wenn die Box einen gültigen Wert ≥ 6 meldet.
fn capped(st: &Value, a: f64) -> f64 {
    let max = num_of(st.get("ama"));
    if max.is_finite() && max >= 6.0 { js_min(whole_amps(a), max) } else { whole_amps(a) }
}

impl WattpilotAdapter {
    fn conn(&self) -> Arc<WattpilotConnection> {
        get_wattpilot_connection(&(self.s)(), &self.io)
    }
}

#[async_trait]
impl Charger for WattpilotAdapter {
    fn kind(&self) -> &'static str {
        "wattpilot"
    }
    fn is_configured(&self) -> bool {
        let s = (self.s)();
        !js_string(s.get("host")).trim().is_empty() && dvhub_config::js::truthy(s.get("password"))
    }
    fn has(&self, m: &str) -> bool {
        ["limit", "unlimit", "limitState", "dvhubState"].contains(&m)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let c = self.conn();
        let st = c.read_status().await;
        if !is_ok(&st) {
            return st;
        }
        let amps = capped(&st["status"], a);
        if !may_proceed(o) {
            return step_aborted();
        }
        let amp = c.set_value("amp", amps).await;
        if !is_ok(&amp) {
            return amp;
        }
        if may_proceed(o) { c.set_value("frc", 2.0).await } else { step_aborted() }
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        self.conn().set_value("frc", 1.0).await
    }
    async fn release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        self.conn().set_value("frc", 0.0).await
    }
    async fn limit(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let c = self.conn();
        let st = c.read_status().await;
        if !is_ok(&st) {
            return st;
        }
        let amp = c.set_value("amp", capped(&st["status"], a)).await;
        if !is_ok(&amp) || !o.resume {
            return amp;
        }
        let p = StepOpts { proceed: o.proceed.clone(), ..StepOpts::default() };
        if may_proceed(&p) { c.set_value("frc", 0.0).await } else { step_aborted() }
    }
    async fn unlimit(&self, orig: Option<f64>) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        match orig.filter(|a| a.is_finite() && *a >= 6.0) {
            Some(a) => self.conn().set_value("amp", a.floor()).await,
            None => json!({"ok": true}),
        }
    }
    async fn limit_state(&self, limit_a: f64) -> Value {
        let r = self.conn().read_status().await;
        if !is_ok(&r) {
            return json!({"known": false});
        }
        json!({"known": true, "active": num_of(r["status"].get("amp")) == capped(&r["status"], limit_a)})
    }
    async fn dvhub_state(&self, currents: &[f64]) -> Value {
        let r = self.conn().read_status().await;
        if !is_ok(&r) {
            return json!({"known": false});
        }
        let st = &r["status"];
        let cs: Vec<f64> = currents.iter().copied().filter(|c| c.is_finite()).collect();
        let amp = num_of(st.get("amp"));
        let amp_ok = cs.is_empty() || cs.iter().any(|c| amp == capped(st, *c));
        json!({"known": true, "active": num_of(st.get("frc")) == 2.0 && amp_ok})
    }
    async fn status(&self, _fresh: bool) -> Value {
        let r = self.conn().read_status().await;
        if !is_ok(&r) {
            let e = js_string(r.get("error"));
            return json!({"ok": false, "error": if e.is_empty() { "no status".to_string() } else { e }});
        }
        let d = &r["status"];
        let car = num_of(d.get("car"));
        let total_w = d.get("nrg").and_then(Value::as_array).map(|a| num_of(a.get(11))).filter(|x| x.is_finite());
        let amp = num_of(d.get("amp"));
        let raw = obj(vec![
            ("car", d.get("car").cloned().unwrap_or(Value::Null)),
            ("amp", d.get("amp").cloned().unwrap_or(Value::Null)),
            ("frc", d.get("frc").cloned().unwrap_or(Value::Null)),
            ("ama", d.get("ama").cloned().unwrap_or(Value::Null)),
            ("serial", r.get("serial").filter(|s| s.as_str().is_some_and(|s| !s.is_empty())).cloned().unwrap_or(Value::Null)),
        ]);
        json!({
            "ok": true,
            "connected": (2.0..=4.0).contains(&car),
            "charging": car == 2.0,
            "carState": if car == 3.0 { json!("waiting") } else if car == 4.0 { json!("complete") } else if car == 2.0 { json!("charging") } else { Value::Null },
            "powerW": total_w.map_or(Value::Null, n),
            "currentA": if amp.is_finite() { n(amp) } else { Value::Null },
            "vehicleSocPct": null,
            "raw": raw,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn schluessel_nur_einmal_abgeleitet() {
        let a = wattpilot_password_key_cached("pw-cache-test", "4711");
        assert_eq!(a, wattpilot_password_key("pw-cache-test", "4711"));
        let t = std::time::Instant::now();
        assert_eq!(wattpilot_password_key_cached("pw-cache-test", "4711"), a);
        assert!(t.elapsed() < std::time::Duration::from_millis(50), "{:?}", t.elapsed());
        assert_ne!(wattpilot_password_key_cached("pw-cache-test", "4712"), a);
    }

    /// Werte aus Node @84694cce (`wattpilotPasswordKey('geheim-Test','91234567')` usw.).
    #[test]
    fn schluessel_hash_hmac_wie_node() {
        let k = wattpilot_password_key("geheim-Test", "91234567");
        assert_eq!(k, "tDPh1ZMtE/emWHCFqznM0DkLRGqNXZAo");
        assert_eq!(wattpilot_auth_hash(&k, "t1abc", "t2def", "t3ghi"), "7abaa73bd4bea8f8b78ea9e790a1da1617555f15b0bfffe3a4af9bf97233b2b3");
        let payload = json!({"type": "setValue", "requestId": 3, "key": "amp", "value": n(16.0)}).to_string();
        assert_eq!(payload, r#"{"type":"setValue","requestId":3,"key":"amp","value":16}"#);
        assert_eq!(wattpilot_hmac(&k, &payload), "8d8c75dbd4642be0c8d438ac6b38092b16b5d1a8caec45e616da626aa22fe8bd");
        assert_eq!(clean_host(" WS://wp.local:81/ws "), "wp.local:81");
    }
}
