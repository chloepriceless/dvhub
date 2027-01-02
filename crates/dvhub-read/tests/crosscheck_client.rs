//! MQTT-Client der Kreuzprobe gegen mqtt.js (Vektoren `testdata/vectors/crosscheck_client.json` aus
//! `tools/node-vectors/crosscheck-client.mjs`): gleiche Fälle, gleiche Zeiten, gleiche Ereignisfolge. Broker hier der
//! eingebettete [`MiniBroker`] (Node: aedes), TLS über einen rustls-Abschluss mit den Zertifikaten aus
//! `testdata/fixtures/certs` (nur für Tests erzeugt). Alles auf 127.0.0.1, Ports vom System.

use dvhub_read::crosscheck_client::{LiteClient, LiteEvent, LiteHandler, LiteOptions, is_self_issued, target_of};
use dvhub_read::mqtt_broker::MiniBroker;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn vectors() -> Value {
    serde_json::from_str(&std::fs::read_to_string(root().join("testdata/vectors/crosscheck_client.json")).expect("vektoren")).expect("json")
}

fn cert(name: &str) -> Vec<u8> {
    std::fs::read(root().join("testdata/fixtures/certs").join(name)).expect("zertifikat")
}

fn opts(v: &Value, broker: String, reject: bool) -> LiteOptions {
    let mut o = LiteOptions::crosscheck(&broker, "", "", reject);
    o.connect_timeout = Duration::from_millis(v["connectTimeoutMs"].as_u64().expect("ct"));
    o.reconnect_period = Duration::from_millis(v["reconnectPeriodMs"].as_u64().expect("rp"));
    o
}

type Log = Arc<Mutex<Vec<String>>>;

/// Obergrenze für Ereignisse, die kommen müssen: großzügig, ein überlasteter Rechner ist kein Fehler.
const GEDULD: Duration = Duration::from_secs(30);

async fn bis(was: &str, f: impl Fn() -> bool) {
    tokio::time::timeout(GEDULD, async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("ausgeblieben: {was}"));
}

fn recorder(log: Log, port_text: Option<u16>) -> LiteHandler {
    Arc::new(move |e| {
        let s = match e {
            LiteEvent::Connect => "connect".to_string(),
            LiteEvent::Error(t) => {
                let t = port_text.map_or(t.clone(), |p| t.replace(&format!(":{p}"), ":<port>"));
                format!("error:{t}")
            }
            LiteEvent::Message { topic, payload, retain } => {
                format!("message:{topic}|{}|{}", String::from_utf8_lossy(&payload), u8::from(retain))
            }
            LiteEvent::Close => return,
        };
        log.lock().expect("l").push(s);
    })
}

fn case<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["cases"].as_array().expect("cases").iter().find(|c| c["name"] == name).expect(name)
}

fn events(c: &Value) -> Vec<String> {
    c["events"].as_array().expect("events").iter().map(|e| e.as_str().expect("s").to_string()).collect()
}

/// TLS-Abschluss vor dem Broker (Node: `tls.createServer(…, aedes.handle)`).
async fn tls_front(key: &str, crt: &str, backend: u16) -> u16 {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert(key)));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versionen")
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert(crt))], key)
        .expect("server-config");
    let acc = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let acc = acc.clone();
            tokio::spawn(async move {
                let Ok(mut t) = acc.accept(s).await else { return };
                let Ok(mut b) = tokio::net::TcpStream::connect(("127.0.0.1", backend)).await else { return };
                let _ = tokio::io::copy_bidirectional(&mut t, &mut b).await;
            });
        }
    });
    port
}

async fn broker_case(v: &Value, name: &str, tls: bool) {
    let topics: Vec<String> = v["topics"].as_array().expect("t").iter().map(|t| t.as_str().expect("s").to_string()).collect();
    let portal = v["portal"].as_str().expect("portal");
    let b = MiniBroker::start(0).await.expect("broker");
    let bport = b.local_addr().port();
    // Helfer am Broker: gehaltener Wert vorab, Mithörer für die Keepalive-Anfrage.
    let mut mo = rumqttc::MqttOptions::new("helfer", "127.0.0.1", bport);
    mo.set_keep_alive(Duration::from_secs(30));
    let (helper, mut el) = rumqttc::AsyncClient::new(mo, 32);
    let seen: Log = Arc::default();
    let seen2 = seen.clone();
    let ready = Arc::new(tokio::sync::Notify::new());
    let r2 = ready.clone();
    let stored = Arc::new(tokio::sync::Notify::new());
    let st2 = stored.clone();
    tokio::spawn(async move {
        while let Ok(ev) = el.poll().await {
            match ev {
                rumqttc::Event::Incoming(rumqttc::Packet::PubAck(_)) => st2.notify_one(),
                rumqttc::Event::Incoming(rumqttc::Packet::SubAck(_)) => r2.notify_one(),
                rumqttc::Event::Incoming(rumqttc::Packet::Publish(p)) => seen2.lock().expect("l").push(p.topic.clone()),
                _ => {}
            }
        }
    });
    helper.subscribe(format!("R/{portal}/#"), rumqttc::QoS::AtMostOnce).await.expect("sub");
    ready.notified().await;
    // QoS 1: Mit dem PUBACK hält der Broker den Wert.
    helper.publish(&topics[0], rumqttc::QoS::AtLeastOnce, true, b"{\"value\":55}".to_vec()).await.expect("pub");
    tokio::time::timeout(GEDULD, stored.notified()).await.expect("PUBACK");
    let port = if tls { tls_front("ss.key.der", "ss.crt.der", bport).await } else { bport };
    let log: Log = Arc::default();
    let client = LiteClient::idle();
    let (c2, t2, p2) = (client.clone(), topics.clone(), portal.to_string());
    let rec = recorder(log.clone(), None);
    let on: LiteHandler = Arc::new(move |e| {
        let connect = e == LiteEvent::Connect;
        rec(e);
        if connect {
            // Wie die Kreuzprobe: abonnieren, Keepalive.
            assert!(c2.subscribe(&t2));
            assert!(c2.publish(&format!("R/{p2}/keepalive"), b""));
            assert!(!c2.publish(&format!("W/{p2}/settings/0/x"), b"{}"), "nur R/-Topics");
        }
    });
    let mut o = opts(v, format!("{}://127.0.0.1:{port}", if tls { "mqtts" } else { "mqtt" }), false);
    // Die Aufbaufrist ist hier nicht Gegenstand; unter Last meldete sie sonst „connack timeout“.
    o.connect_timeout = GEDULD;
    client.spawn(o, on);
    let c = case(v, name);
    let ka: Vec<String> = c["keepalive"].as_array().expect("ka").iter().map(|t| t.as_str().expect("s").to_string()).collect();
    // Erst wenn der gehaltene Wert da ist, steht das Abo.
    bis("connect und gehaltener Wert", || log.lock().expect("l").len() >= 2).await;
    helper.publish(&topics[1], rumqttc::QoS::AtMostOnce, false, b"{\"value\":-1200}".to_vec()).await.expect("pub");
    bis("Ereignisse", || log.lock().expect("l").len() >= events(c).len() && seen.lock().expect("l").len() >= ka.len()).await;
    // Nachlauf: Es darf nichts mehr kommen.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(client.connected());
    client.end();
    assert!(!client.connected());
    assert_eq!(*log.lock().expect("l"), events(c), "{name}");
    assert_eq!(*seen.lock().expect("l"), ka, "{name}: Keepalive am Broker");
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_wie_mqtt_js() {
    broker_case(&vectors(), "tcp", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_ohne_pruefung_wie_mqtt_js() {
    broker_case(&vectors(), "tls-beliebig", true).await;
}

/// Gegenstelle ohne Broker; zählt angenommene TCP-Verbindungen.
async fn raw_server(mode: &'static str) -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            n2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                match mode {
                    "rc5" | "rc4" => {
                        let _ = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await;
                        let rc = if mode == "rc5" { 5 } else { 4 };
                        let _ = s.write_all(&[0x20, 0x02, 0x00, rc]).await;
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    "stumm" => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    _ => {
                        let _ = s.shutdown().await;
                    }
                }
            });
        }
    });
    (port, n)
}

/// Ende eines Fehlerfalls: nach so vielen beendeten Sitzungen bzw. angenommenen Verbindungen (Node: was in sein
/// Zeitfenster passte). Dazwischen liegen Pausen von `reconnectPeriodMs`, darum auch die Mindestdauer.
enum Bis {
    /// `n` Sitzungen zu Ende, der Client baut weiter auf.
    Sitzungen(usize),
    /// `n`-te Verbindung angenommen.
    Annahmen(usize),
    /// Der Client gibt selbst auf; danach darf nichts mehr kommen.
    Aufgabe,
}

async fn error_case(
    v: &Value,
    name: &str,
    url: String,
    reject: bool,
    user: Option<(&str, &str)>,
    port: u16,
    accepts: Option<Arc<AtomicUsize>>,
) {
    let c = case(v, name);
    let expected = events(c);
    // Gezählt wird je Sitzung (`Close`), nicht nach Uhr: so bleiben Häufigkeit und Reihenfolge auch unter Last exakt.
    let (ende, mindestens) = match name {
        "connack-abgelehnt" | "connack-falsches-passwort" => (Bis::Aufgabe, 0),
        "connack-zeit" => (Bis::Annahmen(3), 1300),
        "sofort-zu" => (Bis::Annahmen(4), 750),
        _ => (Bis::Sitzungen(2), 250),
    };
    let log: Log = Arc::default();
    let mut o = opts(v, url, reject);
    if let Some((u, p)) = user {
        o.username = u.into();
        o.password = p.into();
    }
    // Wo die Aufbaufrist nicht Gegenstand ist, darf sie unter Last nicht zuschlagen (TLS unter Emulation).
    if name != "connack-zeit" {
        o.connect_timeout = GEDULD;
    }
    let client = LiteClient::idle();
    let sessions = Arc::new(AtomicUsize::new(0));
    let (c2, s2, rec) = (client.clone(), sessions.clone(), recorder(log.clone(), Some(port)));
    let stop_after = if let Bis::Sitzungen(n) = ende { Some(n) } else { None };
    let on: LiteHandler = Arc::new(move |e| {
        let close = e == LiteEvent::Close;
        rec(e);
        if close && Some(s2.fetch_add(1, Ordering::SeqCst) + 1) == stop_after {
            c2.end();
        }
    });
    let start = std::time::Instant::now();
    client.spawn(o, on);
    match ende {
        Bis::Sitzungen(n) => bis(name, || sessions.load(Ordering::SeqCst) >= n).await,
        Bis::Annahmen(n) => {
            let a = accepts.clone().expect("accepts");
            bis(name, || a.load(Ordering::SeqCst) >= n).await;
        }
        Bis::Aufgabe => bis(name, || sessions.load(Ordering::SeqCst) >= 1).await,
    }
    let dauer = start.elapsed();
    // Gibt der Client selbst auf, darf auch ohne `end()` nichts mehr kommen (Nachlauf länger als eine Pause).
    if matches!(ende, Bis::Aufgabe) {
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    client.end();
    // Nach `end()` kommt nichts mehr.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(*log.lock().expect("l"), expected, "{name}");
    if let Some(n) = accepts {
        assert_eq!(n.load(Ordering::SeqCst) as u64, c["accepts"].as_u64().expect("accepts"), "{name}: Verbindungsversuche");
    }
    assert!(dauer >= Duration::from_millis(mindestens), "{name}: zu schnell neu aufgebaut ({dauer:?})");
    // Obergrenze gegen einen viel zu langsamen Neuaufbau, reichlich für einen überlasteten Rechner.
    assert!(dauer <= Duration::from_millis(4 * mindestens + 4000), "{name}: zu langsam ({dauer:?})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fehler_wie_mqtt_js() {
    let v = vectors();
    let p = tls_front("ss.key.der", "ss.crt.der", 9).await;
    error_case(&v, "tls-selbstsigniert", format!("mqtts://127.0.0.1:{p}"), true, None, p, None).await;
    let p = tls_front("leaf.key.der", "leaf.crt.der", 9).await;
    error_case(&v, "tls-fremde-ca", format!("mqtts://127.0.0.1:{p}"), true, None, p, None).await;
    // Freier Port: binden, Nummer merken, freigeben.
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let p = l.local_addr().expect("addr").port();
    drop(l);
    error_case(&v, "verweigert", format!("mqtt://127.0.0.1:{p}"), false, None, p, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connack_und_neuaufbau_wie_mqtt_js() {
    let v = vectors();
    for (name, mode, user) in [
        ("connack-abgelehnt", "rc5", None),
        ("connack-falsches-passwort", "rc4", Some(("u", "falsch"))),
        ("connack-zeit", "stumm", None),
        ("sofort-zu", "zu", None),
    ] {
        let (p, n) = raw_server(mode).await;
        error_case(&v, name, format!("mqtt://127.0.0.1:{p}"), false, user, p, Some(n)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_verweigert_doppelt_wie_mqtt_js() {
    // mqtt.js `handleTLSerrors`: bei rejectUnauthorized kommt auch der TCP-Fehler eines mqtts-Ziels doppelt.
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let p = l.local_addr().expect("addr").port();
    drop(l);
    let log: Log = Arc::default();
    let mut o = LiteOptions::crosscheck(&format!("mqtts://127.0.0.1:{p}"), "", "", true);
    o.reconnect_period = Duration::from_secs(10);
    let closed = Arc::new(AtomicUsize::new(0));
    let (n, rec) = (closed.clone(), recorder(log.clone(), Some(p)));
    let on: LiteHandler = Arc::new(move |e| {
        if e == LiteEvent::Close {
            n.fetch_add(1, Ordering::SeqCst);
        }
        rec(e);
    });
    let c = LiteClient::start(o, on);
    bis("Fehler", || closed.load(Ordering::SeqCst) >= 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.end();
    assert_eq!(*log.lock().expect("l"), vec!["error:connect ECONNREFUSED 127.0.0.1:<port>"; 2]);
}

#[test]
fn ziele_und_zertifikate() {
    let t = target_of("mqtts://192.168.1.19:8883").expect("t");
    assert!(t.tls);
    assert_eq!((t.host.as_str(), t.port), ("192.168.1.19", 8883));
    let t = target_of("mqtt://user:pass@[::1]").expect("t");
    assert!(!t.tls);
    assert_eq!((t.host.as_str(), t.port, t.username.as_deref(), t.password.as_deref()), ("::1", 1883, Some("user"), Some("pass")));
    assert_eq!(target_of("ssl://h").expect("t").port, 8883);
    assert_eq!(target_of("ws://h:1").err().as_deref(), Some("Unknown protocol"));
    assert!(is_self_issued(&cert("ss.crt.der")));
    assert!(!is_self_issued(&cert("leaf.crt.der")));
    assert!(is_self_issued(&cert("ca.crt.der")));
    assert!(!is_self_issued(b"\x30\x03\x02\x01"));
}
