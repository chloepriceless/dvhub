//! Broker-Grenzen: gehaltene Nachrichten (P1) und QoS-2-Wiederholung über einen Verbindungsabbruch (Befund P0 18-lesen-sungrow). Nur 127.0.0.1, freier Port, Pakete von
//! Hand, weil rumqttc die Wiederholung nicht steuern lässt.

use dvhub_read::mqtt_broker::MiniBroker;
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

type Seen = Arc<Mutex<Vec<String>>>;

/// Obergrenze für Ereignisse, die kommen müssen: großzügig, ein überlasteter Rechner ist kein Fehler.
const GEDULD: Duration = Duration::from_secs(30);

/// Abonnent auf `cmd/#` (wie die Befehlsannahme): empfangene Nutzlasten.
async fn subscriber(port: u16) -> (Seen, tokio::task::JoinHandle<()>) {
    let (c, mut ev) = AsyncClient::new(MqttOptions::new("sub", "127.0.0.1", port), 64);
    c.subscribe("cmd/#", QoS::AtMostOnce).await.expect("sub");
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let h = tokio::spawn(async move {
        let _c = c;
        loop {
            match ev.poll().await {
                Ok(Event::Incoming(Packet::Publish(p))) => s2.lock().expect("s").push(String::from_utf8_lossy(&p.payload).into_owned()),
                Ok(Event::Incoming(Packet::SubAck(_))) => {
                    if let Some(t) = tx.take() {
                        let _ = t.send(());
                    }
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    });
    rx.await.expect("suback");
    (seen, h)
}

async fn connect(port: u16, clean: bool) -> (TcpStream, bool) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    s.write_all(&[0x10, 14, 0, 4, b'M', b'Q', b'T', b'T', 4, if clean { 2 } else { 0 }, 0, 30, 0, 2, b'h', b'a']).await.expect("w");
    let a = read4(&mut s).await;
    assert_eq!((a[0], a[3]), (0x20, 0), "CONNACK");
    (s, a[2] == 1)
}

async fn read4(s: &mut TcpStream) -> [u8; 4] {
    let mut b = [0u8; 4];
    tokio::time::timeout(GEDULD, s.read_exact(&mut b)).await.expect("Antwort").expect("lesen");
    b
}

/// PUBLISH QoS 2 `cmd/emergency_stop` mit Paketnummer 7; wartet auf PUBREC, sendet kein PUBREL.
async fn publish(s: &mut TcpStream, payload: &str, dup: bool) {
    let topic = b"cmd/emergency_stop";
    let mut b = vec![if dup { 0x3C } else { 0x34 }, (2 + topic.len() + 2 + payload.len()) as u8, 0, topic.len() as u8];
    b.extend_from_slice(topic);
    b.extend_from_slice(&[0, 7]);
    b.extend_from_slice(payload.as_bytes());
    s.write_all(&b).await.expect("w");
    assert_eq!(read4(s).await, [0x50, 2, 0, 7], "PUBREC");
}

/// Wartet, bis der Abonnent `n` Befehle hat, und dann die feste Nachlaufzeit, in der nichts Weiteres kommen darf.
async fn erwarte(seen: &Seen, n: usize) {
    tokio::time::timeout(GEDULD, async {
        while seen.lock().expect("s").len() < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("keine {n} Befehle: {:?}", seen.lock().expect("s")));
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// Wartet, bis der Broker den Abbruch bemerkt hat (`$SYS/…/disconnect/clients`), statt eine Zeit zu raten.
struct Abbrueche {
    n: tokio::sync::watch::Receiver<usize>,
    _task: tokio::task::JoinHandle<()>,
}

impl Abbrueche {
    async fn neu(port: u16) -> Self {
        let (c, mut ev) = AsyncClient::new(MqttOptions::new("beobachter", "127.0.0.1", port), 16);
        c.subscribe("$SYS/+/disconnect/clients", QoS::AtMostOnce).await.expect("sub");
        let (tx, n) = tokio::sync::watch::channel(0);
        let (bereit, ok) = tokio::sync::oneshot::channel();
        let mut bereit = Some(bereit);
        let task = tokio::spawn(async move {
            let _c = c;
            while let Ok(e) = ev.poll().await {
                match e {
                    Event::Incoming(Packet::Publish(p)) if p.payload.as_ref() == b"ha" => tx.send_modify(|n| *n += 1),
                    Event::Incoming(Packet::SubAck(_)) => {
                        if let Some(t) = bereit.take() {
                            let _ = t.send(());
                        }
                    }
                    _ => {}
                }
            }
        });
        tokio::time::timeout(GEDULD, ok).await.expect("suback").expect("suback");
        Self { n, _task: task }
    }

    /// Schließt die Verbindung und wartet auf die nächste Abbruch-Meldung.
    async fn trenne(&mut self, s: TcpStream) {
        let vorher = *self.n.borrow_and_update();
        drop(s);
        tokio::time::timeout(GEDULD, self.n.wait_for(|x| *x > vorher)).await.expect("Abbruch").expect("Beobachter");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wiederholte_freigabe_nach_abbruch_wird_nicht_erneut_zugestellt() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let (seen, h) = subscriber(port).await;
    let got = || seen.lock().expect("s").clone();
    let mut weg = Abbrueche::neu(port).await;

    let (mut s, _) = connect(port, false).await;
    publish(&mut s, "OFF", false).await;
    weg.trenne(s).await;
    let (mut s, present) = connect(port, false).await;
    assert!(present, "Sitzung auch ohne Abo vorhanden");
    publish(&mut s, "OFF", true).await;
    erwarte(&seen, 1).await;
    assert_eq!(got(), ["OFF"], "Wiederholung nach Abbruch");

    // Ablösung bei noch offener alter Verbindung.
    let (mut s2, present) = connect(port, false).await;
    assert!(present);
    publish(&mut s2, "OFF", true).await;
    erwarte(&seen, 1).await;
    assert_eq!(got(), ["OFF"], "Wiederholung nach Ablösung");

    // Nach PUBREL ist die Nummer frei.
    s2.write_all(&[0x62, 2, 0, 7]).await.expect("w");
    assert_eq!(read4(&mut s2).await, [0x70, 2, 0, 7], "PUBCOMP");
    publish(&mut s2, "OFF", false).await;
    erwarte(&seen, 2).await;
    assert_eq!(got(), ["OFF", "OFF"]);

    // Client hat seinen Stand verloren und vergibt die Nummer neu: der Not-Halt darf nicht verschluckt werden.
    weg.trenne(s2).await;
    let (mut s3, _) = connect(port, false).await;
    publish(&mut s3, "ON", false).await;
    erwarte(&seen, 3).await;
    assert_eq!(got(), ["OFF", "OFF", "ON"]);

    // `clean = true` verwirft die Sitzung.
    weg.trenne(s3).await;
    let (mut s4, present) = connect(port, true).await;
    assert!(!present);
    publish(&mut s4, "ON", false).await;
    erwarte(&seen, 4).await;
    assert_eq!(got(), ["OFF", "OFF", "ON", "ON"]);
    h.abort();
    b.shutdown().await;
}

/// Befund P1 18-lesen-sungrow: gehaltene Nachrichten sind in Zahl und Größe begrenzt. Was schon gehalten wird, bleibt (z. B.
/// Discovery), lässt sich aktualisieren und löschen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gehaltene_nachrichten_sind_begrenzt() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let (c, mut ev) = AsyncClient::new(MqttOptions::new("pub", "127.0.0.1", port), 64);
    // PUBACKs zählen: Der Broker verarbeitet der Reihe nach, mit dem Beleg ist alles davor angekommen.
    let (tx, mut belege) = tokio::sync::watch::channel(0usize);
    let pump = tokio::spawn(async move {
        while let Ok(e) = ev.poll().await {
            if matches!(e, Event::Incoming(Packet::PubAck(_))) {
                tx.send_modify(|n| *n += 1);
            }
        }
    });
    c.publish("wichtig", QoS::AtLeastOnce, true, "alt").await.expect("p");
    for i in 0..12_000 {
        c.publish(format!("viel/{i}"), QoS::AtMostOnce, true, "x").await.expect("p");
    }
    c.publish("wichtig", QoS::AtLeastOnce, true, "neu").await.expect("p");
    tokio::time::timeout(GEDULD, belege.wait_for(|n| *n >= 2)).await.expect("PUBACK").expect("pump");
    let gehalten = retained(port, "#").await;
    assert_eq!(gehalten.len(), 10_000, "Zahl begrenzt");
    assert!(gehalten.contains(&("wichtig".to_string(), 3)));
    assert_eq!(retained(port, "wichtig").await.len(), 1);

    for i in 0..10_000 {
        c.publish(format!("viel/{i}"), QoS::AtMostOnce, true, "").await.expect("p");
    }
    // 8 MiB insgesamt: von 12 MB passt nur ein Teil.
    for i in 0..1_500 {
        c.publish(format!("mittel/{i}"), QoS::AtMostOnce, true, vec![b'x'; 8_000]).await.expect("p");
    }
    c.publish("ende", QoS::AtLeastOnce, false, "").await.expect("p");
    tokio::time::timeout(GEDULD, belege.wait_for(|n| *n >= 3)).await.expect("PUBACK").expect("pump");
    let bytes: usize = retained(port, "#").await.iter().map(|(t, n)| t.len() + n).sum();
    assert!((7_000_000..=8 * 1024 * 1024).contains(&bytes), "Größe begrenzt: {bytes}");
    pump.abort();
    b.shutdown().await;
}

/// Gehaltene Nachrichten, wie ein neuer Abonnent sie bekommt: (Topic, Länge).
async fn retained(port: u16, filter: &str) -> Vec<(String, usize)> {
    let mut o = MqttOptions::new(format!("leser-{filter}"), "127.0.0.1", port);
    o.set_max_packet_size(1 << 20, 1 << 20);
    let (c, mut ev) = AsyncClient::new(o, 64);
    c.subscribe(filter, QoS::AtMostOnce).await.expect("sub");
    // Ein zweites Abo ohne Treffer: Der Broker beantwortet es erst, wenn alle gehaltenen Nachrichten des ersten raus sind.
    c.subscribe("nichts/davon", QoS::AtMostOnce).await.expect("sub");
    let mut out = Vec::new();
    let (mut quittiert, mut frist) = (0, GEDULD);
    loop {
        match tokio::time::timeout(frist, ev.poll()).await {
            Ok(Ok(Event::Incoming(Packet::Publish(p)))) if p.retain => out.push((p.topic, p.payload.len())),
            Ok(Ok(Event::Incoming(Packet::SubAck(_)))) => {
                quittiert += 1;
                if quittiert == 2 {
                    // Nachlauf: Danach darf nichts Gehaltenes mehr kommen.
                    frist = Duration::from_millis(700);
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("Leser {filter}: {e}"),
            Err(_) => break,
        }
    }
    assert_eq!(quittiert, 2, "Leser {filter}: Abo unbestätigt");
    out
}
