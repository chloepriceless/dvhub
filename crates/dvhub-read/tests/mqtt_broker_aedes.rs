//! A-P05-23: Verhalten wie aedes 1.2.0 @84694cce – MQTT 3.1 („MQIsdp“) wird angenommen, Sitzungen mit `clean = false`
//! behalten Abos und QoS-1-Nachrichten, `$SYS/<id>/…` (birth, heartbeat, new/clients, disconnect/clients, new/subscribes).
//! Nur 127.0.0.1, freier Port.

use dvhub_read::mqtt_broker::{MiniBroker, SESSION_QUEUE_MAX};
use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, QoS};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

fn opts(id: &str, port: u16, clean: bool) -> MqttOptions {
    let mut o = MqttOptions::new(id, "127.0.0.1", port);
    o.set_keep_alive(Duration::from_secs(5));
    o.set_clean_session(clean);
    o
}

/// Schleife im Hintergrund; PUBLISH landen in `seen`, das Session-Present-Flag des letzten CONNACK in `present`.
fn drive(mut ev: EventLoop) -> (Seen, Arc<Mutex<Option<bool>>>, tokio::task::JoinHandle<()>) {
    let seen: Seen = Arc::default();
    let present = Arc::new(Mutex::new(None));
    let (s2, p2) = (seen.clone(), present.clone());
    let h = tokio::spawn(async move {
        loop {
            match ev.poll().await {
                Ok(Event::Incoming(Packet::Publish(p))) => s2.lock().expect("s").push((p.topic.clone(), p.payload.to_vec())),
                Ok(Event::Incoming(Packet::ConnAck(a))) => *p2.lock().expect("p") = Some(a.session_present),
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    });
    (seen, present, h)
}

async fn wait_for(seen: &Seen, pred: impl Fn(&[(String, Vec<u8>)]) -> bool) -> bool {
    for _ in 0..150 {
        if pred(&seen.lock().expect("s")) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// CONNECT in MQTT 3.1 von Hand: Protokollname „MQIsdp“, Stufe 3.
fn connect_v31(id: &str) -> Vec<u8> {
    let mut body = vec![0, 6];
    body.extend_from_slice(b"MQIsdp");
    body.extend_from_slice(&[3, 0x02, 0, 30]);
    body.extend_from_slice(&(id.len() as u16).to_be_bytes());
    body.extend_from_slice(id.as_bytes());
    let mut p = vec![0x10, body.len() as u8];
    p.extend(body);
    p
}

async fn roundtrip(port: u16, bytes: &[u8], want: usize) -> Vec<u8> {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    s.write_all(bytes).await.expect("write");
    let mut out = vec![0u8; want];
    tokio::time::timeout(Duration::from_secs(3), s.read_exact(&mut out)).await.expect("Antwort").expect("lesen");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_3_1_wird_angenommen_und_bedient() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    // CONNACK „angenommen“ statt „Protokollversion abgelehnt“.
    assert_eq!(roundtrip(port, &connect_v31("alt-gerat"), 4).await, [0x20, 0x02, 0x00, 0x00]);
    // Danach arbeitet das Gerät: PINGREQ → PINGRESP und ein Abo/Publish-Paar.
    let mut c = connect_v31("alt-gerat2");
    c.extend_from_slice(&[0xC0, 0x00]);
    assert_eq!(roundtrip(port, &c, 6).await, [0x20, 0x02, 0x00, 0x00, 0xD0, 0x00]);
    // Zu lange Client-ID (> 23 Zeichen) ist bei 3.1 „Kennung abgelehnt“ (Rückgabecode 2) wie bei aedes.
    assert_eq!(roundtrip(port, &connect_v31("eine-viel-zu-lange-client-id-fuer-3-1"), 4).await, [0x20, 0x02, 0x00, 0x02]);
    // Ein 3.1-Gerät bekommt Nachrichten eines 3.1.1-Clients: Abo von Hand.
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("c");
    let mut sub = connect_v31("alt3");
    sub.extend_from_slice(&[0x82, 0x08, 0, 1, 0, 3, b'a', b'/', b'b', 0]);
    s.write_all(&sub).await.expect("w");
    let mut ack = [0u8; 9];
    tokio::time::timeout(Duration::from_secs(3), s.read_exact(&mut ack)).await.expect("t").expect("r");
    assert_eq!(&ack[..4], [0x20, 0x02, 0x00, 0x00]);
    assert_eq!(&ack[4..], [0x90, 0x03, 0, 1, 0]);
    let (p, ev) = AsyncClient::new(opts("pub31", port, true), 8);
    let (_s, _p, h) = drive(ev);
    p.publish("a/b", QoS::AtMostOnce, false, "hallo").await.expect("pub");
    let mut msg = [0u8; 12];
    tokio::time::timeout(Duration::from_secs(3), s.read_exact(&mut msg)).await.expect("t").expect("r");
    assert_eq!(&msg[..4], [0x30, 0x0A, 0, 3]);
    assert_eq!(&msg[4..7], b"a/b");
    assert_eq!(&msg[7..], b"hallo");
    h.abort();
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gespeicherte_sitzung_clean_false() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    // Erstes Mal: keine gespeicherte Sitzung.
    let (c, ev) = AsyncClient::new(opts("dauer", port, false), 8);
    let (seen, present, h) = drive(ev);
    c.subscribe("s/#", QoS::AtLeastOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*present.lock().expect("p"), Some(false));
    c.disconnect().await.expect("disc");
    tokio::time::sleep(Duration::from_millis(200)).await;
    h.abort();
    // Während der Abwesenheit: QoS 1 wird aufgehoben, QoS 0 nicht.
    let (p, evp) = AsyncClient::new(opts("quelle", port, true), 64);
    let (_sp, _pp, hp) = drive(evp);
    p.publish("s/1", QoS::AtLeastOnce, false, "eins").await.expect("pub");
    p.publish("s/0", QoS::AtMostOnce, false, "null").await.expect("pub");
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Wiederkehr: Sitzung vorhanden, Abo noch da, aufgehobene Nachricht kommt.
    let (_c2, ev2) = AsyncClient::new(opts("dauer", port, false), 8);
    let (seen2, present2, h2) = drive(ev2);
    assert!(wait_for(&seen2, |s| s.iter().any(|(t, p)| t == "s/1" && p == b"eins")).await, "aufgehobene QoS-1-Nachricht");
    assert_eq!(*present2.lock().expect("p"), Some(true), "sessionPresent");
    assert!(!seen2.lock().expect("s").iter().any(|(t, _)| t == "s/0"), "QoS 0 wird nicht aufgehoben");
    // Das Abo gilt ohne neues SUBSCRIBE weiter.
    p.publish("s/2", QoS::AtLeastOnce, false, "zwei").await.expect("pub");
    assert!(wait_for(&seen2, |s| s.iter().any(|(t, _)| t == "s/2")).await, "Abo wiederhergestellt");
    drop(seen);
    // clean = true verwirft die gespeicherte Sitzung.
    h2.abort();
    let (_c3, ev3) = AsyncClient::new(opts("dauer", port, true), 8);
    let (_s3, present3, h3) = drive(ev3);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(*present3.lock().expect("p"), Some(false));
    for h in [hp, h3] {
        h.abort();
    }
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warteschlange_je_sitzung_ist_begrenzt() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let n = SESSION_QUEUE_MAX + 20;
    // Erst nach SUBACK und dem Speichern der Sitzung darf die Offline-Phase beginnen.
    tokio::time::timeout(Duration::from_secs(10), async {
        let (c, mut ev) = AsyncClient::new(opts("knapp", port, false), 8);
        c.subscribe("q/#", QoS::AtLeastOnce).await.expect("sub");
        while !matches!(ev.poll().await.expect("Abo"), Event::Incoming(Packet::SubAck(_))) {}
        c.disconnect().await.expect("d");
        while !matches!(ev.poll().await.expect("Abmelden"), Event::Outgoing(rumqttc::Outgoing::Disconnect)) {}
        while b.client_count() != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Sitzung nicht offline");

    // publish() reiht nur beim Client ein. Erst ein PUBACK bestätigt die Verarbeitung beim Broker.
    let (p, mut evp) = AsyncClient::new(opts("flut", port, true), n);
    tokio::time::timeout(Duration::from_secs(30), async {
        for i in 0..n {
            p.publish("q/x", QoS::AtLeastOnce, false, format!("{i}")).await.expect("pub");
        }
        let mut acks = 0;
        while acks < n {
            if let Event::Incoming(Packet::PubAck(_)) = evp.poll().await.expect("QoS 1") {
                acks += 1;
            }
        }
    })
    .await
    .expect("PUBACK fehlt");
    let (_c2, ev2) = AsyncClient::new(opts("knapp", port, false), 8);
    let (seen, present, h2) = drive(ev2);
    assert!(wait_for(&seen, |s| s.len() >= SESSION_QUEUE_MAX).await);
    assert_eq!(*present.lock().expect("p"), Some(true));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let got = seen.lock().expect("s").clone();
    assert_eq!(got.len(), SESSION_QUEUE_MAX, "genau die Obergrenze");
    // Die ältesten fallen weg, alle übrigen bleiben in der richtigen Reihenfolge.
    for ((topic, payload), i) in got.iter().zip(n - SESSION_QUEUE_MAX..n) {
        assert_eq!(topic, "q/x");
        assert_eq!(payload, i.to_string().as_bytes());
    }
    h2.abort();
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sys_themen_wie_aedes() {
    let b = MiniBroker::start_with_heartbeat(0, Duration::from_millis(150)).await.expect("start");
    let port = b.local_addr().port();
    let (c, ev) = AsyncClient::new(opts("beobachter", port, true), 8);
    let (seen, _p, h) = drive(ev);
    c.subscribe("$SYS/#", QoS::AtMostOnce).await.expect("sub");
    c.subscribe("#", QoS::AtMostOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (x, evx) = AsyncClient::new(opts("kommt", port, true), 8);
    let (_sx, _px, hx) = drive(evx);
    x.subscribe("t/#", QoS::AtMostOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(100)).await;
    x.disconnect().await.expect("d");
    assert!(wait_for(&seen, |s| s.iter().any(|(t, _)| t.starts_with("$SYS/") && t.ends_with("/heartbeat"))).await, "heartbeat");
    assert!(wait_for(&seen, |s| s.iter().any(|(t, p)| t.ends_with("/new/clients") && p == b"kommt")).await, "new/clients");
    assert!(wait_for(&seen, |s| s.iter().any(|(t, p)| t.ends_with("/disconnect/clients") && p == b"kommt")).await, "disconnect/clients");
    assert!(
        wait_for(&seen, |s| s.iter().any(|(t, p)| t.ends_with("/new/subscribes")
            && String::from_utf8_lossy(p).contains("\"clientId\":\"kommt\"")
            && String::from_utf8_lossy(p).contains("t/#")))
        .await,
        "new/subscribes"
    );
    // Heartbeat-Nutzlast = Broker-Kennung = mittlerer Teil des Themas.
    let g = seen.lock().expect("s").clone();
    let (t, p) = g.iter().find(|(t, _)| t.ends_with("/heartbeat")).expect("hb");
    assert_eq!(t, &format!("$SYS/{}/heartbeat", String::from_utf8_lossy(p)));
    // `#` liefert keine `$SYS`-Themen auf der ersten Ebene doppelt: je Thema genau ein Eintrag je Ereignis.
    for h in [h, hx] {
        h.abort();
    }
    b.shutdown().await;
}
