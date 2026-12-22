//! Befund P1 18-lesen-sungrow: Zugangsdaten in der Broker-Adresse (`mqtt://user:pass@host`) kommen beim Broker an und gehen
//! wie bei mqtt.js den eigenen Feldern vor. Attrappe auf 127.0.0.1 liest nur das CONNECT.

use dvhub_io::mqtt::{MqttTransport, TransportConfig, system_time_source};
use dvhub_read::mqtt_hub::MqttHub;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

async fn broker() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    (l, port)
}

/// Benutzername und Passwort aus dem nächsten CONNECT.
async fn zugang(l: &TcpListener) -> (String, String) {
    let lesen = async {
        let (mut s, _) = l.accept().await.expect("accept");
        let mut kopf = [0u8; 2];
        s.read_exact(&mut kopf).await.expect("Kopf");
        assert_eq!(kopf[0], 0x10, "CONNECT");
        let mut b = vec![0u8; usize::from(kopf[1])];
        s.read_exact(&mut b).await.expect("Rumpf");
        assert_eq!(b[7] & 0xC0, 0xC0, "Benutzer und Passwort gesetzt");
        let mut teile = Vec::new();
        let mut i = 10;
        while i < b.len() {
            let n = usize::from(u16::from_be_bytes([b[i], b[i + 1]]));
            teile.push(String::from_utf8_lossy(&b[i + 2..i + 2 + n]).into_owned());
            i += 2 + n;
        }
        (teile[1].clone(), teile[2].clone())
    };
    tokio::time::timeout(Duration::from_secs(5), lesen).await.expect("CONNECT kommt")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_nimmt_die_zugangsdaten_der_adresse() {
    let (l, port) = broker().await;
    let cfg = json!({"mqtt": {"enabled": true, "brokerUrl": format!("mqtt://us%40er:p%23w@127.0.0.1:{port}"),
        "username": "feld", "password": "feldpw"}});
    let hub = MqttHub::new(Arc::new(move || cfg.clone()), Arc::new(|_, _, _| {}), Arc::new(|| 0));
    let h2 = hub.clone();
    let t = tokio::spawn(async move { h2.start().await });
    assert_eq!(zugang(&l).await, ("us@er".into(), "p#w".into()));
    let status = hub.status().to_string();
    assert!(!status.contains("p%23w") && !status.contains("p#w"), "Status ohne Passwort");
    t.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_nimmt_die_zugangsdaten_der_adresse() {
    let (l, port) = broker().await;
    let v = json!({"mqtt": {"schema": "dvhub", "broker": format!("mqtt://us%40er:p%23w@127.0.0.1:{port}"),
        "username": "feld", "password": "feldpw"}});
    let t = MqttTransport::new(TransportConfig::from_victron(&v, None, None), system_time_source(), None);
    let t2 = t.clone();
    let h = tokio::spawn(async move { t2.init().await });
    assert_eq!(zugang(&l).await, ("us@er".into(), "p#w".into()));
    h.abort();
}
