//! Paketgrenze von Hub und Transport (T3-1, T3-2): große Nachrichten kommen an, zu große fallen einzeln weg, die Verbindung
//! bleibt. Broker nur auf 127.0.0.1, Port vom System.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use dvhub_io::mqtt::{MqttTransport, TransportConfig, system_time_source};
use dvhub_read::mqtt_broker::MiniBroker;
use dvhub_read::mqtt_hub::MqttHub;
use rumqttc::{AsyncClient, MqttOptions, QoS};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NOW: i64 = 1_796_740_632_000;
type Log = Arc<Mutex<Vec<String>>>;

fn hub(port: u16) -> (MqttHub, Log) {
    let cfg = json!({"mqtt": {"enabled": true, "brokerUrl": format!("mqtt://127.0.0.1:{port}"), "reconnectPeriodMs": 1000}});
    let log: Log = Arc::default();
    let l2 = log.clone();
    let h = MqttHub::new(
        Arc::new(move || cfg.clone()),
        Arc::new(move |m: &str, _, _: &str| l2.lock().unwrap().push(m.to_string())),
        Arc::new(|| NOW),
    );
    (h, log)
}

async fn bis(what: &str, f: impl Fn() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("nicht eingetreten: {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eigene_nachricht_ueber_der_grenze_wird_einzeln_verworfen() {
    let broker = MiniBroker::start(0).await.unwrap();
    let (hub, log) = hub(broker.local_addr().port());
    let got: Log = Arc::default();
    let g2 = got.clone();
    hub.subscribe("t/#", Arc::new(move |t: &str, _: &[u8], _: bool| g2.lock().unwrap().push(t.to_string())));
    hub.start().await;
    bis("verbunden", || hub.connected()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..3 {
        assert!(!hub.try_publish("t/riesig", vec![b'x'; 1 << 20], 0, false), "über der Grenze: nicht angenommen");
    }
    assert!(hub.try_publish("t/gross", vec![b'x'; 900_000], 0, false));
    assert!(hub.try_publish("t/klein", b"1".to_vec(), 0, false));
    bis("kleine Nachricht", || got.lock().unwrap().len() == 2).await;
    assert_eq!(*got.lock().unwrap(), ["t/gross", "t/klein"]);
    assert_eq!(hub.status()["reconnects"], 0);
    assert_eq!(log.lock().unwrap().iter().filter(|m| m.contains("t/riesig")).count(), 1, "einmal gemeldet");
}

/// Nachgebauter Broker: nimmt CONNECT und SUBSCRIBE an und schickt je Verbindung erst eine Nachricht zu 3 MiB, dann „klein“.
async fn riesen_broker(qos: u8, klein: &'static str) -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let publish = move |topic: &str, body: &[u8]| {
        let mut v = (topic.len() as u16).to_be_bytes().to_vec();
        v.extend_from_slice(topic.as_bytes());
        if qos > 0 {
            v.extend_from_slice(&[0, 9]);
        }
        v.extend_from_slice(body);
        let mut out = vec![0x30 | (qos << 1)];
        let mut n = v.len();
        while n > 127 {
            out.push((n & 0x7f) as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
        out.extend(v);
        out
    };
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(&[0x20, 2, 0, 0]).await;
                // SUBSCRIBE: Paketnummer aus dem Kopf (kurzes Paket: 2 Byte fester Kopf), alle Filter mit QoS 0/1 bestätigen.
                let n = s.read(&mut buf).await.unwrap_or(0);
                if n < 4 {
                    return;
                }
                let head = if buf[1] & 0x80 == 0 { 2 } else { 3 };
                let mut i = head + 2;
                let mut codes = vec![];
                while i + 2 < n && codes.len() < 100 {
                    i += 2 + usize::from(u16::from_be_bytes([buf[i], buf[i + 1]])) + 1;
                    codes.push(qos);
                }
                let mut ack = vec![0x90, 2 + codes.len() as u8, buf[head], buf[head + 1]];
                ack.extend(codes);
                let _ = s.write_all(&ack).await;
                let _ = s.write_all(&publish("zigbee2mqtt/bridge/devices", &vec![b'x'; 3 << 20])).await;
                loop {
                    if s.write_all(&publish(klein, b"7")).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fremde_nachricht_ueber_der_grenze_wird_uebersprungen() {
    let port = riesen_broker(0, "steckdose/power").await;
    let (hub, log) = hub(port);
    let got: Log = Arc::default();
    let g2 = got.clone();
    hub.subscribe("#", Arc::new(move |t: &str, _: &[u8], _: bool| g2.lock().unwrap().push(t.to_string())));
    hub.start().await;
    bis("Werte nach der großen Nachricht", || got.lock().unwrap().len() >= 10).await;
    assert!(got.lock().unwrap().iter().all(|t| t == "steckdose/power"), "{:?}", got.lock().unwrap());
    assert_eq!(hub.status()["reconnects"], 0, "{}", hub.status()["lastError"]);
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|m| m.contains("zigbee2mqtt/bridge/devices")).count(), 1, "{log:?}");
}

/// Fremde Nachricht über den alten 10 KB, unter der neuen Grenze: kommt an.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grosse_fremde_nachricht_am_eigenen_broker() {
    let broker = MiniBroker::start(0).await.unwrap();
    let port = broker.local_addr().port();
    let mut o = MqttOptions::new("z2m", "127.0.0.1", port);
    o.set_max_packet_size(1 << 20, 1 << 20);
    let (c, mut ev) = AsyncClient::new(o, 64);
    tokio::spawn(async move { while ev.poll().await.is_ok() {} });
    c.publish("zigbee2mqtt/bridge/devices", QoS::AtLeastOnce, true, vec![b'x'; 20_000]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (hub, _) = hub(port);
    let got = Arc::new(Mutex::new(0usize));
    let g2 = got.clone();
    hub.subscribe(
        "#",
        Arc::new(move |_: &str, p: &[u8], _: bool| {
            let mut g = g2.lock().unwrap();
            *g = g.max(p.len());
        }),
    );
    hub.start().await;
    bis("große Nachricht", || *got.lock().unwrap() == 20_000).await;
    assert_eq!(hub.status()["reconnects"], 0);
}

/// Der Transport zur Anlage (`dvhub-io`): 20 KB auf einem abonnierten Thema trennen die Sitzung nicht.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_uebersteht_grosse_nachricht() {
    let broker = MiniBroker::start(0).await.unwrap();
    let port = broker.local_addr().port();
    let victron = json!({"mqtt": {"broker": format!("mqtt://127.0.0.1:{port}"), "portalId": "abc"}});
    let cfg = TransportConfig::from_victron(&victron, None, None);
    let topic = cfg.topic_maps().read_topic("soc").unwrap().to_string();
    let events: Log = Arc::default();
    let e2 = events.clone();
    let t = MqttTransport::new(
        cfg,
        system_time_source(),
        Some(Arc::new(move |e: &str, _: Value, _: &str| e2.lock().unwrap().push(e.to_string()))),
    );
    t.init().await.unwrap();
    let mut o = MqttOptions::new("gx", "127.0.0.1", port);
    o.set_max_packet_size(1 << 20, 1 << 20);
    let (c, mut ev) = AsyncClient::new(o, 64);
    tokio::spawn(async move { while ev.poll().await.is_ok() {} });
    c.publish(&topic, QoS::AtLeastOnce, false, vec![b'x'; 20_000]).await.unwrap();
    c.publish(&topic, QoS::AtLeastOnce, false, "{\"value\":55}").await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.read_point("soc").await.unwrap().0, Some(55.0));
    assert!(!events.lock().unwrap().iter().any(|e| e == "mqtt_disconnected"), "{:?}", events.lock().unwrap());
    t.destroy();
}
