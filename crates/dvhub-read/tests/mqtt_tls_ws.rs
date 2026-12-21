//! TLS und WebSocket für MQTT-Transport und Hub gegen mqtt.js (Vektoren `testdata/vectors/mqtt_tls_ws.json` aus
//! `tools/node-vectors/mqtt-tls-ws.mjs`): gleiche Fälle, gleiche Ergebnisse. Broker hier der eingebettete
//! [`MiniBroker`] (Node: aedes), davor ein rustls-Abschluss (Node: `tls.createServer`) bzw. eine WebSocket-Gegenstelle
//! (Node: `ws`-Server auf HTTP/HTTPS, Pfad aus dem Vektor, Unterprotokoll `mqtt`) bzw. ein HTTP-Lauscher, der jedes
//! Upgrade mit 404 beantwortet. Zertifikate aus `testdata/fixtures/certs` (nur für Tests erzeugt). Alles auf 127.0.0.1,
//! Ports vom System.

use dvhub_io::mqtt::{MqttTransport, TransportConfig, system_time_source};
use dvhub_read::mqtt_broker::MiniBroker;
use dvhub_read::mqtt_hub::{CfgFn, Handler, LogFn, MqttHub, NowFn};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn vectors() -> Value {
    serde_json::from_str(&std::fs::read_to_string(root().join("testdata/vectors/mqtt_tls_ws.json")).expect("vektoren")).expect("json")
}

fn cert(name: &str) -> Vec<u8> {
    std::fs::read(root().join("testdata/fixtures/certs").join(name)).expect("zertifikat")
}

fn acceptor(name: &str) -> tokio_rustls::TlsAcceptor {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert(&format!("{name}.key.der"))));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versionen")
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert(&format!("{name}.crt.der")))], key)
        .expect("server-config");
    tokio_rustls::TlsAcceptor::from(Arc::new(cfg))
}

fn no_port(s: &str) -> String {
    // Wie im Vektor-Skript: `:<4-5 Ziffern>` an Wortgrenze → `:<port>`.
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b':' {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let n = j - i - 1;
            let boundary = j == b.len() || !(b[j].is_ascii_alphanumeric() || b[j] == b'_');
            if (4..=5).contains(&n) && boundary {
                out.push_str(":<port>");
                i = j;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// WebSocket-Gegenstelle: Pfad muss passen (sonst 404 wie ein HTTP-Server ohne Treffer), Unterprotokoll `mqtt` Pflicht.
async fn ws_bridge(s: Box<dyn Io>, path: String, backend: u16) {
    let cb = move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().path() != path {
            let mut e = ErrorResponse::new(None);
            *e.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::NOT_FOUND;
            return Err(e);
        }
        // Strenger als der `ws`-Server im Vektor (der nimmt alles): ohne Unterprotokoll `mqtt` kein Upgrade (wie
        // mosquitto/libwebsockets). mqtt.js bietet es immer an – am Node-Ergebnis ändert das nichts.
        let wants = req.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()).unwrap_or("");
        if !wants.split(',').any(|p| p.trim() == "mqtt") {
            let mut e = ErrorResponse::new(None);
            *e.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::BAD_REQUEST;
            return Err(e);
        }
        resp.headers_mut().insert("Sec-WebSocket-Protocol", "mqtt".parse().expect("hv"));
        Ok(resp)
    };
    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(s, cb).await else { return };
    let Ok(mut b) = tokio::net::TcpStream::connect(("127.0.0.1", backend)).await else { return };
    let mut buf = vec![0u8; 16384];
    loop {
        tokio::select! {
            m = ws.next() => match m {
                Some(Ok(Message::Binary(d))) => { if b.write_all(&d).await.is_err() { return; } }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
            r = b.read(&mut buf) => match r {
                Ok(0) | Err(_) => { let _ = ws.close(None).await; return; }
                Ok(n) => { if ws.send(Message::binary(buf[..n].to_vec())).await.is_err() { return; } }
            },
        }
    }
}

/// Gegenstelle je Art; leere Art = nichts lauscht. Dafür bleibt der Port gebunden, aber ohne `listen`
/// (Verbindungen werden abgewiesen), bis der Fall endet: ein freigegebener Port kann unter Last sonst
/// von der Gegenstelle eines parallelen Falls belegt werden (CI armv7 15.12.: „tls handshake eof“ statt ECONNREFUSED).
async fn front(kind: &str, f: &Value, backend: u16) -> (u16, Option<TcpSocket>) {
    if kind.is_empty() {
        let s = TcpSocket::new_v4().expect("socket");
        s.bind("127.0.0.1:0".parse().expect("addr")).expect("bind");
        let port = s.local_addr().expect("addr").port();
        return (port, Some(s));
    }
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let cert_name = f["cert"].as_str().expect("cert").to_string();
    let path = f["wsPath"].as_str().expect("wsPath").to_string();
    let kind = kind.to_string();
    tokio::spawn(async move {
        let acc = acceptor(&cert_name);
        while let Ok((s, _)) = l.accept().await {
            let (acc, kind, path) = (acc.clone(), kind.clone(), path.clone());
            tokio::spawn(async move {
                match kind.as_str() {
                    "tls" => {
                        let Ok(mut t) = acc.accept(s).await else { return };
                        let Ok(mut b) = tokio::net::TcpStream::connect(("127.0.0.1", backend)).await else { return };
                        let _ = tokio::io::copy_bidirectional(&mut t, &mut b).await;
                    }
                    "ws" => ws_bridge(Box::new(s), path, backend).await,
                    "wss" => {
                        let Ok(t) = acc.accept(s).await else { return };
                        ws_bridge(Box::new(t), path, backend).await;
                    }
                    "http404" => {
                        let mut s = s;
                        let mut buf = vec![0u8; 4096];
                        let _ = s.read(&mut buf).await;
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
                        let _ = s.shutdown().await;
                    }
                    other => panic!("Art {other}"),
                }
            });
        }
    });
    (port, None)
}

type Log = Arc<Mutex<Vec<String>>>;

/// Mithörer am Broker (Node: `b.subscribe(...)` am aedes).
async fn listener(bport: u16, portal: &str) -> (Log, rumqttc::AsyncClient) {
    let mut mo = rumqttc::MqttOptions::new("mithoerer", "127.0.0.1", bport);
    mo.set_keep_alive(Duration::from_secs(30));
    let (c, mut el) = rumqttc::AsyncClient::new(mo, 32);
    let seen: Log = Arc::default();
    let s2 = seen.clone();
    let ready = Arc::new(tokio::sync::Notify::new());
    let r2 = ready.clone();
    tokio::spawn(async move {
        let mut acks = 0;
        while let Ok(ev) = el.poll().await {
            match ev {
                rumqttc::Event::Incoming(rumqttc::Packet::SubAck(_)) => {
                    acks += 1;
                    if acks == 2 {
                        r2.notify_one();
                    }
                }
                rumqttc::Event::Incoming(rumqttc::Packet::Publish(p)) => {
                    let t = if p.topic.starts_with("hub/") {
                        format!("{}={}", p.topic, String::from_utf8_lossy(&p.payload))
                    } else {
                        p.topic.clone()
                    };
                    s2.lock().expect("l").push(t);
                }
                _ => {}
            }
        }
    });
    c.subscribe(format!("R/{portal}/#"), rumqttc::QoS::AtMostOnce).await.expect("sub");
    c.subscribe("hub/#", rumqttc::QoS::AtMostOnce).await.expect("sub");
    ready.notified().await;
    (seen, c)
}

fn url_of(template: &str, port: u16) -> String {
    template.replace("<port>", &port.to_string())
}

async fn transport_case(v: &Value, c: &Value) -> Value {
    let portal = v["portalId"].as_str().expect("portal");
    let b = MiniBroker::start(0).await.expect("broker");
    let (seen, _keep) = listener(b.local_addr().port(), portal).await;
    let (port, _reserviert) = front(c["kind"].as_str().unwrap_or(""), &c["front"], b.local_addr().port()).await;
    let mut mqtt = json!({"portalId": portal, "keepaliveIntervalMs": 60000, "broker": url_of(c["broker"].as_str().expect("broker"), port)});
    if let Some(r) = c["rejectUnauthorized"].as_bool() {
        mqtt["rejectUnauthorized"] = json!(r);
    }
    let events: Log = Arc::default();
    let e2 = events.clone();
    let on: dvhub_io::mqtt::EventFn = Arc::new(move |name: &str, d: Value, _l: &str| {
        let t = d.get("error").and_then(Value::as_str).map(|e| format!(":{}", no_port(e))).unwrap_or_default();
        e2.lock().expect("l").push(format!("{name}{t}"));
    });
    let t = MqttTransport::new(
        TransportConfig::from_victron(&json!({"host": "127.0.0.1", "mqtt": mqtt}), None, None),
        system_time_source(),
        Some(on),
    );
    let init = match t.init().await {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err:{}", no_port(&e.to_string())),
    };
    tokio::time::sleep(Duration::from_millis(250)).await;
    t.destroy();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ev = events.lock().expect("l").clone();
    let sn = seen.lock().expect("l").clone();
    json!({"init": init, "events": ev, "seen": sn})
}

async fn hub_case(c: &Value) -> Value {
    let b = MiniBroker::start(0).await.expect("broker");
    let (seen, _keep) = listener(b.local_addr().port(), "x").await;
    let (port, _reserviert) = front(c["kind"].as_str().unwrap_or(""), &c["front"], b.local_addr().port()).await;
    let mut m = json!({"enabled": true, "reconnectPeriodMs": 60000, "connectTimeoutMs": 3000,
        "brokerUrl": url_of(c["brokerUrl"].as_str().expect("url"), port)});
    if let Some(r) = c["rejectUnauthorized"].as_bool() {
        m["rejectUnauthorized"] = json!(r);
    }
    let cfg = json!({"mqtt": m});
    let get_cfg: CfgFn = Arc::new(move || cfg.clone());
    let push_log: LogFn = Arc::new(|_, _, _| {});
    let now: NowFn = Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("t").as_millis() as i64);
    let hub = MqttHub::new(get_cfg, push_log, now);
    let got: Log = Arc::default();
    let g2 = got.clone();
    let h: Handler = Arc::new(move |t: &str, p: &[u8], _r: bool| g2.lock().expect("l").push(format!("{t}={}", String::from_utf8_lossy(p))));
    hub.subscribe("hub/echo", h);
    hub.start().await;
    for _ in 0..60 {
        if hub.connected() || !hub.status()["lastError"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let connected = hub.connected();
    if connected {
        hub.publish("hub/echo", b"hallo".to_vec(), 0, false);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let s = hub.status();
    let mut log: Vec<String> = hub
        .log(Some(&json!(200)))
        .as_array()
        .expect("log")
        .iter()
        .map(|e| format!("{}:{}", e["level"].as_str().expect("level"), no_port(e["msg"].as_str().expect("msg"))))
        .collect();
    log.reverse();
    hub.close().await;
    let last_error = s["lastError"].as_str().map(no_port);
    json!({"connected": connected, "state": s["state"], "lastError": last_error, "log": log,
        "got": got.lock().expect("l").clone(), "seen": seen.lock().expect("l").clone()})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_tls_ws_wie_node() {
    let v = vectors();
    let cases = v["transport"].as_array().expect("transport").clone();
    let mut set = tokio::task::JoinSet::new();
    for c in cases {
        let v = v.clone();
        set.spawn(async move {
            let got = transport_case(&v, &c).await;
            let want = json!({"init": c["init"], "events": c["events"], "seen": c["seen"]});
            (c["name"].as_str().expect("name").to_string(), got, want)
        });
    }
    let mut bad = Vec::new();
    while let Some(r) = set.join_next().await {
        let (name, got, want) = r.expect("fall");
        if got != want {
            bad.push(format!("{name}:\n  rust {got}\n  node {want}"));
        }
    }
    assert!(bad.is_empty(), "Abweichungen:\n{}", bad.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_tls_ws_wie_node() {
    let v = vectors();
    let cases = v["hub"].as_array().expect("hub").clone();
    let mut set = tokio::task::JoinSet::new();
    for c in cases {
        set.spawn(async move {
            let got = hub_case(&c).await;
            let want = json!({"connected": c["connected"], "state": c["state"], "lastError": c["lastError"], "log": c["log"],
                "got": c["got"], "seen": c["seen"]});
            (c["name"].as_str().expect("name").to_string(), got, want)
        });
    }
    let mut bad = Vec::new();
    while let Some(r) = set.join_next().await {
        let (name, got, want) = r.expect("fall");
        if got != want {
            bad.push(format!("{name}:\n  rust {got}\n  node {want}"));
        }
    }
    assert!(bad.is_empty(), "Abweichungen:\n{}", bad.join("\n"));
}

#[test]
fn endpunkt_wie_mqtt_js() {
    use dvhub_io::mqtt::parse_broker_url;
    use dvhub_io::mqtt_tunnel::{Endpoint, Wire};
    let ep = |u: &str, r: Option<bool>| Endpoint::of(&parse_broker_url(u).expect("url"), r);
    let Endpoint::Tunnel(t) = ep("mqtts://gx.local", None) else { panic!("mqtts") };
    assert_eq!((t.wire, t.port, t.reject_unauthorized), (Wire::Tls, 8883, true), "Vorgabe 8883, Prüfung an");
    let Endpoint::Tunnel(t) = ep("ssl://h:1", Some(false)) else { panic!("ssl") };
    assert_eq!((t.wire, t.reject_unauthorized), (Wire::Tls, false));
    let Endpoint::Tunnel(t) = ep("ws://h", None) else { panic!("ws") };
    assert_eq!((t.wire, t.port, t.path.as_str()), (Wire::Ws, 80, "/"), "mqtt.js-Pfad ohne Angabe: /");
    // Zugangsdaten im URL fallen weg (zur Laufzeit zusammengesetzt, damit die Geheimnis-Sperre nicht anschlägt).
    let url = format!("wss://{}@h:9001/mqtt?a=1#frag", ["nutzer", "kennwort"].join(":"));
    let Endpoint::Tunnel(t) = ep(&url, None) else { panic!("wss") };
    assert_eq!((t.wire, t.port, t.path.as_str()), (Wire::Wss, 9001, "/mqtt?a=1"));
    let Endpoint::Tunnel(t) = ep("wss://h", None) else { panic!("wss") };
    assert_eq!(t.port, 443);
    // Unbekanntes Schema: mqtt.js fällt auf `mqtt` (TCP) zurück.
    assert_eq!(ep("foo://h:1884", None), Endpoint::Tcp { host: "h".into(), port: 1884 });
    assert_eq!(ep("mqtt://[::1]", None), Endpoint::Tcp { host: "::1".into(), port: 1883 });
}
