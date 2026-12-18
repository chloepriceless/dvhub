//! Tote und blockierte WebSocket-Gegenstellen: echte Verbindungen auf 127.0.0.1, Zeit von Hand.
#![allow(clippy::unwrap_used)]

use dvhub_core::SystemClock;
use dvhub_mobile::link_agent::{Out, ws_connect};
use dvhub_mobile::relay_core::{Limits, Relay, RelayOptions, SockEvent};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn relay_server() -> (u16, Arc<Relay>) {
    let relay = Relay::new(RelayOptions {
        name: "test-relay".into(),
        limits: Limits { auth_timeout_ms: 3_600_000, ..Limits::default() },
        clock: Arc::new(SystemClock),
        allow_box: Arc::new(|_| true),
        log: Arc::new(|_, _| {}),
    });
    let r2 = relay.clone();
    let app = axum::Router::new().route(
        "/v1/ws",
        axum::routing::get(move |up: axum::extract::ws::WebSocketUpgrade| {
            let r = r2.clone();
            async move { dvhub_mobile::ws::accept(up, r, Some("127.0.0.1".into())) }
        }),
    );
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, relay)
}

/// Kurz echte Zeit für den Socket-Verkehr, dann `s` Sekunden vorspulen.
async fn vor(s: u64) {
    std::thread::sleep(Duration::from_millis(20));
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(s)).await;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(2));
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
}

/// Handy weg, TCP offen (kein Pong): der Platz im Relay wird frei.
#[tokio::test]
async fn totes_handy_gibt_seinen_platz_frei() {
    let (port, relay) = relay_server().await;
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!(
        "GET /v1/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut b = [0u8; 12];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(&b, b"HTTP/1.1 101");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(relay.stats()["connections"], 1);
    tokio::time::pause();
    for _ in 0..4 {
        vor(26).await;
    }
    assert_eq!(relay.stats()["connections"], 0, "Verbindung ohne Pong bleibt im Relay");
    drop(s);
}

/// Relay, das nach dem Handschlag nichts mehr liest.
async fn stummes_relay() -> (String, tokio::task::JoinHandle<tokio_tungstenite::WebSocketStream<TcpStream>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://127.0.0.1:{}/v1/ws", l.local_addr().unwrap().port());
    let h = tokio::spawn(async move { tokio_tungstenite::accept_async(l.accept().await.unwrap().0).await.unwrap() });
    (url, h)
}

#[tokio::test]
async fn blockiertes_relay_wird_bei_vollem_ausgang_getrennt() {
    let (url, h) = stummes_relay().await;
    let mut sock = ws_connect()(url).await.unwrap();
    let _still = h.await.unwrap();
    for _ in 0..64 {
        sock.tx.send(Out::Text("x".repeat(1024 * 1024)));
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let ev = tokio::time::timeout(Duration::from_secs(5), sock.rx.recv()).await.expect("Verbindung bleibt trotz vollem Ausgang offen");
    assert!(matches!(ev, Some(SockEvent::Closed { .. })), "{ev:?}");
}

#[tokio::test]
async fn blockiertes_relay_wird_nach_der_sendefrist_getrennt() {
    let (url, h) = stummes_relay().await;
    let mut sock = ws_connect()(url).await.unwrap();
    let _still = h.await.unwrap();
    // Weniger als die Ausgangsgrenze, mehr als der Socket abnimmt.
    for _ in 0..8 {
        sock.tx.send(Out::Text("x".repeat(1024 * 1024)));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(sock.rx.try_recv().is_err(), "noch verbunden");
    tokio::time::pause();
    for _ in 0..4 {
        vor(26).await;
    }
    assert!(matches!(sock.rx.try_recv(), Ok(SockEvent::Closed { .. })), "Sendefrist greift nicht");
}
