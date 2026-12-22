//! Gegenprüfung: Flut großer fremder Nachrichten, während DVhub selbst viel sendet. Nur 127.0.0.1.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use dvhub_read::mqtt_hub::MqttHub;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn publish(topic: &str, body: &[u8]) -> Vec<u8> {
    let mut n = 2 + topic.len() + body.len();
    let mut out = vec![0x30];
    while n > 127 {
        out.push((n & 0x7f) as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend((topic.len() as u16).to_be_bytes());
    out.extend(topic.as_bytes());
    out.extend(body);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flut_in_beide_richtungen() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (conns, rx) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (c2, rx2) = (conns.clone(), rx.clone());
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let nr = c2.fetch_add(1, SeqCst);
            let (mut r, mut w) = s.into_split();
            let rx = rx2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let _ = r.read(&mut buf).await;
                let _ = w.write_all(&[0x20, 2, 0, 0]).await;
                let _ = r.read(&mut buf).await;
                let _ = w.write_all(&[0x90, 3, buf[2], buf[3], 0]).await;
                tokio::spawn(async move {
                    while let Ok(n) = r.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        rx.fetch_add(n, SeqCst);
                    }
                });
                if nr == 0 {
                    let big = publish("fremd/gross", &vec![b'x'; 900_000]);
                    for _ in 0..100 {
                        if w.write_all(&big).await.is_err() {
                            return;
                        }
                    }
                }
                while w.write_all(&publish("control/halt", b"1")).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            });
        }
    });
    let cfg = json!({"mqtt": {"enabled": true, "brokerUrl": format!("mqtt://127.0.0.1:{port}"), "reconnectPeriodMs": 1000}});
    let hub = Arc::new(MqttHub::new(
        Arc::new(move || cfg.clone()),
        Arc::new(|m: &str, _, _: &str| {
            let _ = m;
        }),
        Arc::new(|| 1_796_740_632_000),
    ));
    let (gross, halt) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (g2, h2) = (gross.clone(), halt.clone());
    let h = hub.clone();
    hub.subscribe(
        "#",
        Arc::new(move |t: &str, _: &[u8], _: bool| {
            if t == "control/halt" {
                h2.fetch_add(1, SeqCst);
            } else {
                g2.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_millis(10));
                for _ in 0..2 {
                    h.try_publish("dvhub/state", vec![b'y'; 500_000], 0, false);
                }
            }
        }),
    );
    hub.start().await;
    let t0 = Instant::now();
    while (halt.load(SeqCst) == 0 || gross.load(SeqCst) < 100) && t0.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(gross.load(SeqCst), 100, "alle fremden Nachrichten angekommen");
    assert!(halt.load(SeqCst) > 0, "control/halt kommt trotz der Flut an");
    assert_eq!(conns.load(SeqCst), 1, "die Verbindung bleibt bestehen");
    assert!(hub.connected() && rx.load(SeqCst) > 500_000, "eigene Sendungen gehen hinaus");
}
