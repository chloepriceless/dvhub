//! Referenz-Client der Geräteseite – `services/mobile-link/client.js` @84694cce.
//!
//! Macht, was die Handy-App macht: QR-Code lesen, koppeln, am Relay anmelden, Handshake, verschlüsselte Anfragen,
//! Live-Werte, Briefkasten. Für Tests (Ende-zu-Ende gegen das eigene und das Node-Relay).

use crate::crypto::{
    DeviceHandshake, PairDevice, Session, Sign, Signer, b64u, from_b64u, js_json, key_id, open_mailbox, pair_relay_token, relay_auth_data,
};
use crate::link_agent::{Connect, LinkSock, Out};
use crate::qr::parse_pair_payload;
use crate::relay_core::SockEvent;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

fn enc(obj: &Value) -> String {
    b64u(js_json(obj).as_bytes())
}

fn dec(d: &str) -> Result<Value, String> {
    let b = from_b64u(d, None).map_err(|e| e.0.to_string())?;
    crate::crypto::parse_json(&b).map_err(|e| e.0.to_string())
}

/// Nachrichten-Warteschlange über einem Socket (`channel(sock)`).
pub struct Chan {
    sock: LinkSock,
    pub closed: Option<(u16, String)>,
}

impl Chan {
    pub fn new(sock: LinkSock) -> Self {
        Self { sock, closed: None }
    }
    pub fn send(&self, obj: &Value) {
        self.sock.tx.send(Out::Text(js_json(obj)));
    }
    pub fn close(&self) {
        self.sock.tx.send(Out::Close(1000, "bye".into()));
    }
    fn closed_err(&self) -> String {
        let (c, r) = self.closed.clone().unwrap_or((1006, String::new()));
        format!("closed:{}", if r.is_empty() { c.to_string() } else { r })
    }
    /// Nächste JSON-Nachricht.
    pub async fn next(&mut self, timeout_ms: u64) -> Result<Value, String> {
        if self.closed.is_some() {
            return Err(self.closed_err());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            match tokio::time::timeout_at(deadline, self.sock.rx.recv()).await {
                Err(_) => return Err("timeout".into()),
                Ok(None) => {
                    self.closed = Some((1006, String::new()));
                    return Err(self.closed_err());
                }
                Ok(Some(SockEvent::Closed { code, reason })) => {
                    self.closed = Some((code, reason));
                    return Err(self.closed_err());
                }
                Ok(Some(SockEvent::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        return Ok(v);
                    }
                }
            }
        }
    }
    pub async fn next_of(&mut self, types: &[&str], timeout_ms: u64) -> Result<Value, String> {
        loop {
            let m = self.next(timeout_ms).await?;
            if m.get("t").and_then(Value::as_str).is_some_and(|t| types.contains(&t)) {
                return Ok(m);
            }
        }
    }
}

/// Koppeln: QR-Inhalt → Zugangsdaten (`pairDevice`). `on_wait` bekommt `p_wait` mit dem Vergleichscode (`code`).
pub async fn pair_device(
    qr: &str,
    signer: &Signer,
    name: &str,
    model: &str,
    url: Option<&str>,
    connect: &Connect,
    wait_ms: u64,
    on_wait: &mut (dyn FnMut(&Value) + Send),
) -> Result<Value, String> {
    let p = parse_pair_payload(qr).map_err(|e| e.0.to_string())?;
    let target = url.map(str::to_string).or_else(|| p.lan.first().cloned()).or_else(|| p.relay.clone()).ok_or("no_route")?;
    let box_id = key_id(&p.box_public_raw);
    let mut ch = Chan::new(connect(target).await?);
    let r = async {
        ch.next_of(&["challenge"], 15_000).await?;
        ch.send(&json!({ "t": "auth", "role": "pair", "box": box_id, "token": b64u(&pair_relay_token(&p.secret)) }));
        ch.next_of(&["ok"], 15_000).await?;
        let mut hs = PairDevice::new(&p.box_public_raw, &p.secret, signer, None, None);
        ch.send(&json!({ "t": "data", "d": enc(&hs.hello()) }));
        let p2 = dec(ch.next_of(&["data"], 15_000).await?["d"].as_str().unwrap_or(""))?;
        let out = hs.on_p2(&p2, name, model).map_err(|e| e.0.to_string())?;
        let mut session: Session = out.session;
        ch.send(&json!({ "t": "data", "d": session.seal(&out.p3) }));
        loop {
            let m = ch.next_of(&["data"], wait_ms).await?;
            let msg = session.open(m["d"].as_str().unwrap_or("")).map_err(|e| e.0.to_string())?;
            match msg.get("t").and_then(Value::as_str) {
                Some("p_wait") => {
                    let mut w = msg.clone();
                    if let Some(o) = w.as_object_mut() {
                        o.insert("code".into(), json!(out.code));
                    }
                    on_wait(&w);
                }
                Some("p_denied") => return Err("pairing_denied".to_string()),
                Some("p_ok") => {
                    return Ok(json!({
                        "v": 1, "boxPub": b64u(&p.box_public_raw), "boxId": box_id,
                        "boxName": msg.get("box").and_then(|b| b.get("name")).filter(|n| dvhub_config::js::truthy(Some(n))).cloned().unwrap_or(json!(p.name)),
                        "devId": msg["dev"], "name": msg["name"], "perms": msg["perms"], "ticket": msg["ticket"], "mailboxKey": msg["mailboxKey"],
                        "relay": msg.get("relay").filter(|r| !r.is_null()).cloned().unwrap_or_else(|| json!(p.relay)),
                        "lan": p.lan,
                    }));
                }
                _ => {}
            }
        }
    }
    .await;
    ch.close();
    r
}

enum Cmd {
    Req { m: String, p: String, b: Option<Value>, reply: oneshot::Sender<(u16, Value)> },
    Sub { live: bool, interval_ms: u64 },
    Mbox { reply: oneshot::Sender<Value> },
    Ack(Vec<String>),
    Raw(Value),
    Close,
}

/// Ereignisse einer Geräte-Verbindung.
#[derive(Debug, Clone)]
pub enum DevEvent {
    Welcome(Value),
    Live(Value),
    Message(Value),
    BoxOffline,
    BoxOnline,
    ProtocolError(String),
    Closed(u16, String),
}

/// Verbundenes Gerät (`connectDevice`).
pub struct Device {
    cmd: mpsc::UnboundedSender<Cmd>,
    pub events: mpsc::UnboundedReceiver<DevEvent>,
    pub creds: Value,
    pub ok: Value,
}

impl Device {
    /// Anfrage `req` → `(Status, Körper)`.
    pub async fn request(&self, m: &str, p: &str, b: Option<Value>, timeout_ms: u64) -> Result<(u16, Value), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd.send(Cmd::Req { m: m.into(), p: p.into(), b, reply: tx }).map_err(|_| "closed")?;
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(_)) => Err("box_offline".into()),
            Err(_) => Err("timeout".into()),
        }
    }
    pub fn subscribe(&self, live: bool, interval_ms: u64) {
        let _ = self.cmd.send(Cmd::Sub { live, interval_ms });
    }
    /// Briefkasten abholen und entschlüsseln: `[{id, slot, ts, msg}]`.
    pub async fn fetch_mailbox(&self) -> Result<Vec<Value>, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd.send(Cmd::Mbox { reply: tx }).map_err(|_| "closed")?;
        let res = tokio::time::timeout(Duration::from_secs(10), rx).await.map_err(|_| "timeout")?.map_err(|_| "closed")?;
        let key = from_b64u(self.creds["mailboxKey"].as_str().unwrap_or(""), Some(32)).map_err(|e| e.0.to_string())?;
        let dev = self.creds["devId"].as_str().unwrap_or("");
        let mut out = Vec::new();
        for it in res.get("items").and_then(Value::as_array).cloned().unwrap_or_default() {
            let msg = open_mailbox(&key, dev, it["d"].as_str().unwrap_or("")).map_err(|e| e.0.to_string())?;
            out.push(json!({ "id": it["id"], "slot": it.get("slot").filter(|s| dvhub_config::js::truthy(Some(s))).cloned().unwrap_or(Value::Null), "ts": it["ts"], "msg": msg }));
        }
        Ok(out)
    }
    pub fn ack_mailbox(&self, ids: Vec<String>) {
        let _ = self.cmd.send(Cmd::Ack(ids));
    }
    /// Rohe Relay-Nachricht senden (Tests).
    pub fn send_raw(&self, v: Value) {
        let _ = self.cmd.send(Cmd::Raw(v));
    }
    pub fn close(&self) {
        let _ = self.cmd.send(Cmd::Close);
    }
    /// Auf das nächste Ereignis einer Art warten.
    pub async fn wait_for(&mut self, pred: impl Fn(&DevEvent) -> bool, timeout_ms: u64) -> Result<DevEvent, String> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Err(_) => return Err("timeout".into()),
                Ok(None) => return Err("closed".into()),
                Ok(Some(e)) if pred(&e) => return Ok(e),
                Ok(Some(_)) => {}
            }
        }
    }
}

/// Als gekoppeltes Gerät verbinden; wartet auf `welcome`, wenn die Box online ist.
pub async fn connect_device(creds: Value, signer: Signer, url: Option<&str>, connect: &Connect) -> Result<Device, String> {
    let target = url
        .map(str::to_string)
        .or_else(|| creds.get("lan").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).map(str::to_string))
        .or_else(|| creds.get("relay").and_then(Value::as_str).map(str::to_string))
        .ok_or("no_route")?;
    let box_pub = from_b64u(creds["boxPub"].as_str().unwrap_or(""), Some(65)).map_err(|e| e.0.to_string())?;
    let mut ch = Chan::new(connect(target).await?);
    let c = ch.next_of(&["challenge"], 15_000).await?;
    let n = c["n"].as_str().unwrap_or("").to_string();
    let data = relay_auth_data("device", &n).map_err(|e| e.0.to_string())?;
    ch.send(&json!({ "t": "auth", "role": "device", "ticket": creds["ticket"], "pub": b64u(signer.public_raw()), "sig": b64u(&signer.sign(&data)) }));
    let ok = ch.next_of(&["ok"], 15_000).await?;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<DevEvent>();
    let (ready_tx, ready_rx) = oneshot::channel::<Result<Value, String>>();
    let box_online = ok.get("boxOnline") == Some(&Value::Bool(true));
    tokio::spawn(async move {
        let mut hs: Option<DeviceHandshake<'_>> = None;
        let mut session: Option<Session> = None;
        let mut welcome: Option<Value> = None;
        let mut ready = Some(ready_tx);
        let mut pending: HashMap<String, oneshot::Sender<(u16, Value)>> = HashMap::new();
        let mut mbox_wait: Option<oneshot::Sender<Value>> = None;
        let mut next_id = 1u64;
        macro_rules! start_hs {
            () => {{
                session = None;
                welcome = None;
                let h = DeviceHandshake::new(&box_pub, &signer, None, None);
                ch.send(&json!({ "t": "data", "d": enc(&h.hello()) }));
                hs = Some(h);
            }};
        }
        if box_online {
            start_hs!();
        }
        loop {
            tokio::select! {
                m = ch.next(24 * 3_600_000) => {
                    let m = match m {
                        Ok(m) => m,
                        Err(_) => {
                            let (c, r) = ch.closed.clone().unwrap_or((1006, String::new()));
                            if let Some(t) = ready.take() { let _ = t.send(Err(format!("closed:{r}"))); }
                            let _ = ev_tx.send(DevEvent::Closed(c, r));
                            return;
                        }
                    };
                    match m.get("t").and_then(Value::as_str) {
                        Some("mbox") => { if let Some(w) = mbox_wait.take() { let _ = w.send(m); } }
                        Some("box_offline") => { session = None; hs = None; let _ = ev_tx.send(DevEvent::BoxOffline); }
                        Some("box_online") => { start_hs!(); }
                        Some("data") => {
                            let d = m["d"].as_str().unwrap_or("").to_string();
                            let r: Result<(), String> = (|| {
                                if let Some(mut h) = hs.take() {
                                    let r = h.on_hs2(&dec(&d)?).map_err(|e| e.0.to_string())?;
                                    ch.send(&json!({ "t": "data", "d": enc(&r.hs3) }));
                                    session = Some(r.session);
                                    welcome = None;
                                    return Ok(());
                                }
                                let Some(s) = session.as_mut() else { return Ok(()) };
                                let msg = s.open(&d).map_err(|e| e.0.to_string())?;
                                if welcome.is_none() {
                                    if msg.get("t").and_then(Value::as_str) != Some("welcome") { return Err("welcome_expected".into()); }
                                    welcome = Some(msg.clone());
                                    if let Some(t) = ready.take() { let _ = t.send(Ok(msg.clone())); }
                                    let _ = ev_tx.send(DevEvent::Welcome(msg));
                                    return Ok(());
                                }
                                match msg.get("t").and_then(Value::as_str) {
                                    Some("res") => {
                                        let id = dvhub_config::js::to_js_string(msg.get("id"));
                                        if let Some(p) = pending.remove(&id) {
                                            let s = msg.get("s").and_then(Value::as_u64).unwrap_or(0) as u16;
                                            let _ = p.send((s, msg.get("b").cloned().unwrap_or(Value::Null)));
                                        }
                                    }
                                    Some("live") => { let _ = ev_tx.send(DevEvent::Live(msg)); }
                                    _ => { let _ = ev_tx.send(DevEvent::Message(msg)); }
                                }
                                Ok(())
                            })();
                            if let Err(e) = r {
                                if let Some(t) = ready.take() { let _ = t.send(Err(e.clone())); }
                                let _ = ev_tx.send(DevEvent::ProtocolError(e));
                            }
                        }
                        _ => {}
                    }
                }
                c = cmd_rx.recv() => match c {
                    None | Some(Cmd::Close) => { ch.close(); return; }
                    Some(Cmd::Req { m, p, b, reply }) => {
                        let Some(s) = session.as_mut() else { drop(reply); continue };
                        let id = next_id.to_string();
                        next_id += 1;
                        let mut o = Map::new();
                        o.insert("t".into(), json!("req"));
                        o.insert("id".into(), json!(id));
                        o.insert("m".into(), json!(m));
                        o.insert("p".into(), json!(p));
                        if let Some(b) = b { o.insert("b".into(), b); }
                        let sealed = s.seal(&Value::Object(o));
                        pending.insert(id, reply);
                        ch.send(&json!({ "t": "data", "d": sealed }));
                    }
                    Some(Cmd::Sub { live, interval_ms }) => {
                        if let Some(s) = session.as_mut() {
                            let sealed = s.seal(&json!({ "t": "sub", "live": live, "intervalMs": interval_ms }));
                            ch.send(&json!({ "t": "data", "d": sealed }));
                        }
                    }
                    Some(Cmd::Mbox { reply }) => { mbox_wait = Some(reply); ch.send(&json!({ "t": "mbox_get" })); }
                    Some(Cmd::Ack(ids)) => ch.send(&json!({ "t": "mbox_ack", "ids": ids })),
                    Some(Cmd::Raw(v)) => ch.send(&v),
                }
            }
        }
    });
    if box_online {
        match tokio::time::timeout(Duration::from_secs(15), ready_rx).await {
            Ok(Ok(Ok(_))) => {}
            Ok(Ok(Err(e))) => return Err(e),
            _ => return Err("handshake_timeout".into()),
        }
    }
    Ok(Device { cmd: cmd_tx, events: ev_rx, creds, ok })
}
