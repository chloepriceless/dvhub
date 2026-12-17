//! WebSocket der Handy-App im Heimnetz – `server.js` `onMobileLinkUpgrade` + `wrapWebSocket`/`createSocketGuard` aus
//! `services/mobile-link/relay-core.js` @84694cce.
//!
//! Kein Token: wer etwas bekommt, entscheidet allein die Kryptografie im eingebetteten Relay (Ticket + Signatur bzw.
//! Kopplungs-Token aus dem QR-Code). Grenzen (A-P17-4): Nachricht ≤ 512 KiB (Node `maxPayload`), vor der Anmeldung
//! 8 KiB je Rahmen, danach die Rollen-Grenze des Relays; Ausgang höchstens 8 MiB unabgeholt, sonst Trennung; Ping
//! alle 25 s, ohne Antwort Trennung. Die Node-Budgets je Absender-Adresse über alle Verbindungen (`inPerRemote` …)
//! ersetzt die Verbindungsgrenze des Relays (`maxConnections` 64, `maxDevicePerSource`).

use crate::relay_core::{Relay, RelaySock, SockEvent};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

pub const MAX_PAYLOAD: usize = 512 * 1024;
pub const PRE_AUTH_FRAME_BYTES: usize = 8 * 1024;
pub const MAX_BUFFERED_BYTES: usize = 8 * 1024 * 1024;
pub const PING_MS: u64 = 25_000;

/// Socket-Seite fürs Relay: Senden in eine Warteschlange, Rahmengrenze für den Leser.
pub struct WsSock {
    tx: tokio::sync::mpsc::UnboundedSender<SockEvent>,
    frame_max: AtomicUsize,
    buffered: Arc<AtomicUsize>,
    closed: AtomicBool,
}

impl RelaySock for WsSock {
    fn send(&self, text: String) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let n = self.buffered.fetch_add(text.len(), Ordering::SeqCst) + text.len();
        if n > MAX_BUFFERED_BYTES {
            self.close(1013, "backpressure");
            return;
        }
        let _ = self.tx.send(SockEvent::Text(text));
    }
    fn close(&self, code: u16, reason: &str) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(SockEvent::Closed { code, reason: reason.into() });
        }
    }
    fn set_frame_limit(&self, bytes: usize) {
        self.frame_max.store(bytes.min(MAX_PAYLOAD), Ordering::SeqCst);
    }
}

/// Upgrade annehmen und die Verbindung ans Relay hängen (`attachLan`).
pub fn accept(up: WebSocketUpgrade, relay: Arc<Relay>, remote: Option<String>) -> axum::response::Response {
    up.max_message_size(MAX_PAYLOAD).max_frame_size(MAX_PAYLOAD).on_upgrade(move |ws| serve(ws, relay, remote))
}

async fn serve(ws: WebSocket, relay: Arc<Relay>, remote: Option<String>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<SockEvent>();
    let buffered = Arc::new(AtomicUsize::new(0));
    let sock = Arc::new(WsSock {
        tx,
        frame_max: AtomicUsize::new(PRE_AUTH_FRAME_BYTES),
        buffered: buffered.clone(),
        closed: AtomicBool::new(false),
    });
    let Some(cid) = relay.attach(sock.clone(), remote.as_deref()) else {
        let (mut sink, _) = ws.split();
        // Relay lehnt ab (voll/aus): Schließgrund steht schon in rx.
        if let Ok(SockEvent::Closed { code, reason }) = rx.try_recv() {
            let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
        }
        return;
    };
    let (mut sink, mut stream) = ws.split();
    let alive = Arc::new(AtomicBool::new(true));
    let alive_w = alive.clone();
    let mut writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_millis(PING_MS));
        ping.tick().await;
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Some(SockEvent::Text(t)) => {
                        let n = t.len();
                        // Nimmt die Gegenstelle nichts ab, läuft hier auch kein Ping: dieselbe Frist wie ohne Pong.
                        let ok = matches!(tokio::time::timeout(Duration::from_millis(PING_MS), sink.send(Message::text(t))).await, Ok(Ok(())));
                        buffered.fetch_sub(n, Ordering::SeqCst);
                        if !ok { break; }
                    }
                    Some(SockEvent::Closed { code, reason }) => {
                        let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                        break;
                    }
                    None => break,
                },
                _ = ping.tick() => {
                    if !alive_w.swap(false, Ordering::SeqCst) { break; }
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
                }
            }
        }
    });
    // Endet der Schreiber (kein Pong, Gegenstelle nimmt nichts ab, Relay schließt), ist die Verbindung zu: ohne das
    // wartete der Leser weiter und der Platz im Relay bliebe belegt (Node `terminate()`).
    let mut writer_done = false;
    loop {
        let m = tokio::select! {
            m = stream.next() => match m {
                Some(m) => m,
                None => break,
            },
            _ = &mut writer => {
                writer_done = true;
                break;
            }
        };
        match m {
            Ok(Message::Text(t)) => {
                if t.len() > sock.frame_max.load(Ordering::SeqCst) {
                    sock.close(1009, "too_big");
                    break;
                }
                relay.on_message(cid, Some(t.as_str()));
            }
            Ok(Message::Binary(b)) => {
                if b.len() > sock.frame_max.load(Ordering::SeqCst) {
                    sock.close(1009, "too_big");
                    break;
                }
                relay.on_message(cid, None);
            }
            Ok(Message::Pong(_)) => alive.store(true, Ordering::SeqCst),
            Ok(Message::Ping(_)) => {}
            Ok(Message::Close(_)) | Err(_) => break,
        }
        if sock.closed.load(Ordering::SeqCst) {
            break;
        }
    }
    sock.close(1000, "");
    relay.on_closed(cid);
    drop(sock);
    // Schreiber noch die Schließnachricht senden lassen, dann beenden.
    if !writer_done && tokio::time::timeout(Duration::from_secs(2), &mut writer).await.is_err() {
        writer.abort();
    }
}
