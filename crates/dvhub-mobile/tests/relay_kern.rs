//! Relay-Kern (`relay-core.js` @84694cce) an Sockets im Speicher: Anmeldung, Freigabeliste/Widerruf, Kopplungs-Token,
//! Rahmengrenze, Briefkasten. Ergänzt die Ende-zu-Ende-Tests, weil der Box-Agent Widerrufe zusätzlich selbst prüft.

use dvhub_core::SystemClock;
use dvhub_mobile::crypto::{Sign, Signer, b64u, issue_ticket, pair_relay_token, pair_token_hash, relay_auth_data};
use dvhub_mobile::relay_core::{ChanSock, Limits, Relay, RelayOptions, SockEvent, close};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedReceiver;

fn relay() -> Arc<Relay> {
    Relay::new(RelayOptions {
        name: "t".into(),
        limits: Limits::default(),
        clock: Arc::new(SystemClock),
        allow_box: Arc::new(|_| true),
        log: Arc::new(|_, _| {}),
    })
}

struct Peer {
    cid: u64,
    rx: UnboundedReceiver<SockEvent>,
}

impl Peer {
    fn open(r: &Relay, remote: &str) -> Self {
        let (s, rx) = ChanSock::new();
        let cid = r.attach(s, Some(remote)).expect("attach");
        Self { cid, rx }
    }
    async fn next(&mut self) -> SockEvent {
        tokio::time::timeout(std::time::Duration::from_secs(2), self.rx.recv()).await.expect("Zeit").expect("Ende")
    }
    async fn msg(&mut self) -> Value {
        match self.next().await {
            SockEvent::Text(t) => serde_json::from_str(&t).expect("json"),
            SockEvent::Closed { code, reason } => panic!("geschlossen {code} {reason}"),
        }
    }
    async fn closed(&mut self) -> (u16, String) {
        loop {
            if let SockEvent::Closed { code, reason } = self.next().await {
                return (code, reason);
            }
        }
    }
    fn send(&self, r: &Relay, v: &Value) {
        r.on_message(self.cid, Some(&v.to_string()));
    }
}

async fn box_online(r: &Relay, b: &Signer) -> Peer {
    let mut p = Peer::open(r, "10.0.0.1");
    let c = p.msg().await;
    let n = c["n"].as_str().expect("n");
    p.send(
        r,
        &json!({ "t": "auth", "role": "box", "pub": b64u(b.public_raw()), "sig": b64u(&b.sign(&relay_auth_data("box", n).expect("d"))) }),
    );
    assert_eq!(p.msg().await["t"], "ok");
    p
}

async fn device(r: &Relay, b: &Signer, d: &Signer, remote: &str) -> Peer {
    let mut p = Peer::open(r, remote);
    let c = p.msg().await;
    let n = c["n"].as_str().expect("n");
    let ticket = issue_ticket(b, &d.id, 4_000_000_000);
    p.send(r, &json!({ "t": "auth", "role": "device", "ticket": ticket, "pub": b64u(d.public_raw()), "sig": b64u(&d.sign(&relay_auth_data("device", n).expect("d"))) }));
    p
}

#[tokio::test]
async fn box_anmeldung_falsche_signatur() {
    let r = relay();
    let b = Signer::generate();
    let mut p = Peer::open(&r, "10.0.0.1");
    let _ = p.msg().await;
    p.send(&r, &json!({ "t": "auth", "role": "box", "pub": b64u(b.public_raw()), "sig": b64u(&b.sign(b"falsch")) }));
    assert_eq!(p.closed().await, (close::AUTH_FAILED, "auth_failed".into()));
}

#[tokio::test]
async fn freigabeliste_und_widerruf() {
    let r = relay();
    let (b, d) = (Signer::generate(), Signer::generate());
    let bx = box_online(&r, &b).await;
    bx.send(&r, &json!({ "t": "allow", "devs": [d.id] }));
    let mut dev = device(&r, &b, &d, "10.0.0.2").await;
    let ok = dev.msg().await;
    assert_eq!((ok["t"].clone(), ok["boxOnline"].clone()), (json!("ok"), json!(true)));
    // Widerruf trennt die laufende Verbindung …
    bx.send(&r, &json!({ "t": "allow", "devs": [] }));
    assert_eq!(dev.closed().await, (close::NOT_ALLOWED, "device_not_allowed".into()));
    // … und lässt keine neue mehr zu.
    let mut again = device(&r, &b, &d, "10.0.0.2").await;
    assert_eq!(again.closed().await, (close::NOT_ALLOWED, "device_not_allowed".into()));
    // Fremdes Ticket (andere Box) passt nicht zum Geräteschlüssel → abgewiesen.
    let other = Signer::generate();
    let mut p = Peer::open(&r, "10.0.0.3");
    let n = p.msg().await["n"].as_str().expect("n").to_string();
    let ticket = issue_ticket(&b, &other.id, 4_000_000_000);
    p.send(&r, &json!({ "t": "auth", "role": "device", "ticket": ticket, "pub": b64u(d.public_raw()), "sig": b64u(&d.sign(&relay_auth_data("device", &n).expect("d"))) }));
    assert_eq!(p.closed().await.0, close::AUTH_FAILED);
}

#[tokio::test]
async fn kopplungs_token() {
    let r = relay();
    let b = Signer::generate();
    let bx = box_online(&r, &b).await;
    let secret = [7u8; 32];
    let tok = pair_relay_token(&secret);
    // Ohne pair_open: abgewiesen.
    let mut p = Peer::open(&r, "10.0.0.5");
    let _ = p.msg().await;
    p.send(&r, &json!({ "t": "auth", "role": "pair", "box": b.id, "token": b64u(&tok) }));
    assert_eq!(p.closed().await, (close::AUTH_FAILED, "pairing_not_open".into()));
    bx.send(&r, &json!({ "t": "pair_open", "h": pair_token_hash(&tok), "ttlMs": 60_000 }));
    // Falscher Token: abgewiesen; richtiger: angenommen.
    let mut w = Peer::open(&r, "10.0.0.5");
    let _ = w.msg().await;
    w.send(&r, &json!({ "t": "auth", "role": "pair", "box": b.id, "token": b64u(&[1u8; 32]) }));
    assert_eq!(w.closed().await.0, close::AUTH_FAILED);
    let mut ok = Peer::open(&r, "10.0.0.6");
    let _ = ok.msg().await;
    ok.send(&r, &json!({ "t": "auth", "role": "pair", "box": b.id, "token": b64u(&tok) }));
    assert_eq!(ok.msg().await["t"], "ok");
}

#[tokio::test]
async fn rahmengrenze_und_unbekanntes() {
    let r = relay();
    let mut p = Peer::open(&r, "10.0.0.9");
    let _ = p.msg().await;
    let big = "x".repeat(Limits::default().device_frame_bytes + 10);
    r.on_message(p.cid, Some(&big));
    assert_eq!(p.closed().await, (close::LIMIT, "frame_too_large".into()));
    let mut q = Peer::open(&r, "10.0.0.9");
    let _ = q.msg().await;
    r.on_message(q.cid, None);
    assert_eq!(q.closed().await.0, close::PROTOCOL, "nur Text");
}

#[tokio::test]
async fn briefkasten_nur_fuer_eigenes_geraet() {
    let r = relay();
    let (b, d) = (Signer::generate(), Signer::generate());
    let bx = box_online(&r, &b).await;
    bx.send(&r, &json!({ "t": "allow", "devs": [d.id] }));
    bx.send(&r, &json!({ "t": "mbox_put", "dev": d.id, "slot": "latest", "d": b64u(b"geheim-verschluesselt") }));
    bx.send(&r, &json!({ "t": "mbox_put", "dev": "anderes", "d": b64u(b"x") }));
    let mut dev = device(&r, &b, &d, "10.0.0.2").await;
    assert_eq!(dev.msg().await["t"], "ok");
    dev.send(&r, &json!({ "t": "mbox_get" }));
    let m = loop {
        let m = dev.msg().await;
        if m["t"] == "mbox" {
            break m;
        }
    };
    let items = m["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["slot"], "latest");
    assert_eq!(items[0]["d"], json!(b64u(b"geheim-verschluesselt")));
}
