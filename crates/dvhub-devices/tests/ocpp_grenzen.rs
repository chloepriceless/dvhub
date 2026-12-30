//! (OCPP): Stationsidentität je Ladebefehl, Grenzen der Zentrale, Passwort beim Handshake.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use async_trait::async_trait;
use common::FakeIo;
use dvhub_devices::ocpp::{OcppApi, create_ocpp_adapter};
use dvhub_devices::ocpp_server::{OcppDeps, OcppServer};
use dvhub_devices::wallbox_io::Io;
use dvhub_devices::wallbox_steps::StepOpts;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// Zwei Stationen; nach dem ersten Befehl fällt A weg, B steckt mit Auto ohne Vorgang.
struct Zwei {
    calls: Mutex<Vec<(String, String)>>,
    a_weg: AtomicBool,
}

#[async_trait]
impl OcppApi for Zwei {
    async fn call_action(&self, cp: &str, action: &str, _p: Value) -> Value {
        self.calls.lock().unwrap().push((cp.to_string(), action.to_string()));
        if action == "SetChargingProfile" {
            self.a_weg.store(true, Ordering::SeqCst);
        }
        json!({"ok": true, "payload": {"status": "Accepted"}})
    }
    fn charge_point(&self, id: &str) -> Option<Value> {
        Some(json!({"id": id, "connected": true, "connectors": {"1": {"status": "Preparing", "transactionId": null}}}))
    }
    fn list(&self) -> Vec<Value> {
        let mut v = vec![];
        if !self.a_weg.load(Ordering::SeqCst) {
            v.push(json!({"id": "A", "connected": true}));
        }
        v.push(json!({"id": "B", "connected": true}));
        v
    }
}

#[tokio::test]
async fn ladebefehl_bleibt_bei_einer_station() {
    let fake = Arc::new(FakeIo::new(&json!({})));
    let io: Io = fake;
    let api = Arc::new(Zwei { calls: Mutex::new(vec![]), a_weg: AtomicBool::new(false) });
    let srv: Arc<dyn OcppApi> = api.clone();
    let adapter = create_ocpp_adapter(Arc::new(|| json!({})), io, Arc::new(move || Some(Arc::clone(&srv))));
    let _ = adapter.charge(10.0, &StepOpts::default()).await;
    let calls = api.calls.lock().unwrap().clone();
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|(cp, _)| cp == "A"), "alle Schritte an Station A, war: {calls:?}");
}

fn zentrale(cfg: Value, now_ms: i64) -> (Arc<OcppServer>, Arc<Mutex<Value>>) {
    let cfg = Arc::new(Mutex::new(cfg));
    let c2 = Arc::clone(&cfg);
    let io: Io = Arc::new(FakeIo::new(&json!({})));
    let s = OcppServer::new(OcppDeps {
        cfg: Arc::new(move || c2.lock().unwrap().clone()),
        log: Arc::new(|_, _| {}),
        io,
        paused: Arc::new(|| false),
        now_ms: Arc::new(move || now_ms),
        call_timeout_ms: 1500,
    });
    (s, cfg)
}

async fn verbinde(
    port: u16,
    id: &str,
    auth: Option<&str>,
) -> Result<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>, String> {
    let mut req = format!("ws://127.0.0.1:{port}/{id}").into_client_request().unwrap();
    req.headers_mut().insert("sec-websocket-protocol", "ocpp1.6".parse().unwrap());
    if let Some(a) = auth {
        req.headers_mut().insert("authorization", a.parse().unwrap());
    }
    tokio_tungstenite::connect_async(req).await.map(|(w, _)| w).map_err(|e| e.to_string())
}

#[tokio::test]
async fn passwort_gilt_beim_handshake_nicht_beim_annehmen() {
    let (srv, cfg) = zentrale(json!({"enabled": true, "host": "127.0.0.1", "port": 30831}), 1_700_000_000_000);
    srv.start().await;
    let port = srv.local_addr().unwrap().port();
    // TCP offen, Handshake noch nicht gesendet; danach wird das Passwort gesetzt.
    let mut roh = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    *cfg.lock().unwrap() = json!({"enabled": true, "host": "127.0.0.1", "port": 30831, "password": "geheim"});
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    roh.write_all(
        format!("GET /X HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: ocpp1.6\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut buf = vec![0u8; 512];
    let n = tokio::time::timeout(std::time::Duration::from_secs(3), roh.read(&mut buf)).await.unwrap().unwrap();
    let kopf = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(kopf.starts_with("HTTP/1.1 401"), "Passwort muss beim Handshake gelten: {kopf}");
    assert!(srv.list_view().is_empty());
}

#[tokio::test]
async fn ohne_passwort_laeuft_die_box_weiter_mit_passwort_nur_mit_richtigem() {
    let (srv, cfg) = zentrale(json!({"enabled": true, "host": "127.0.0.1", "port": 30832}), 1_700_000_000_000);
    srv.start().await;
    let port = srv.local_addr().unwrap().port();
    assert!(verbinde(port, "frei", None).await.is_ok());
    *cfg.lock().unwrap() = json!({"enabled": true, "host": "127.0.0.1", "port": 30832, "password": "pw"});
    assert!(verbinde(port, "zu", None).await.is_err());
    // base64("box:pw")
    assert!(verbinde(port, "auf", Some("Basic Ym94OnB3")).await.is_ok());
}

#[tokio::test]
async fn nach_stop_gibt_es_keine_nachtraeglichen_verbindungen() {
    let (srv, _cfg) = zentrale(json!({"enabled": true, "host": "127.0.0.1", "port": 30833}), 1_700_000_000_000);
    srv.start().await;
    let port = srv.local_addr().unwrap().port();
    let mut roh = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    srv.stop().await;
    use tokio::io::AsyncWriteExt;
    let _ = roh
        .write_all(
            "GET /Gast HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
                .as_bytes(),
        )
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(srv.list_view().is_empty(), "nach stop() darf kein Ladepunkt mehr erscheinen");
}

#[tokio::test]
async fn haengende_handshakes_werden_begrenzt() {
    let (srv, _cfg) = zentrale(json!({"enabled": true, "host": "127.0.0.1", "port": 30834}), 1_700_000_000_000);
    srv.start().await;
    let port = srv.local_addr().unwrap().port();
    let mut offen = vec![];
    for _ in 0..(dvhub_devices::ocpp_server::MAX_HANDSHAKES + 20) {
        offen.push(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // Ein ordentlicher Ladepunkt kommt trotzdem nicht durch, solange die Plätze belegt sind – aber der Zähler ist hart begrenzt.
    assert!(srv.pending_handshakes() <= dvhub_devices::ocpp_server::MAX_HANDSHAKES);
    drop(offen);
}

#[tokio::test]
async fn unbekannte_ladepunkte_sind_begrenzt() {
    let (srv, _cfg) = zentrale(json!({"enabled": true, "host": "127.0.0.1", "port": 30835}), 1_700_000_000_000);
    srv.start().await;
    let port = srv.local_addr().unwrap().port();
    let max = dvhub_devices::ocpp_server::MAX_POINTS;
    for i in 0..(max + 10) {
        let mut w = verbinde(port, &format!("cp{i}"), None).await.unwrap();
        w.send(Message::Text(json!([2, "1", "Heartbeat", {}]).to_string().into())).await.unwrap();
        let _ = w.next().await;
        let _ = w.close(None).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(srv.list_view().len() <= max, "Ladepunkte {} > {max}", srv.list_view().len());
}

/// Messwerte kommen nur während der Ladung. Danach darf die letzte Leistung nicht stehen bleiben: Sie zählte sonst bis zur
/// nächsten Ladung als laufendes Laden.
#[tokio::test]
async fn nach_der_ladung_steht_keine_leistung_mehr() {
    let (srv, _cfg) = zentrale(json!({"enabled": true, "host": "127.0.0.1", "port": 30841}), 1_700_000_000_000);
    srv.start().await;
    let mut box_ = verbinde(srv.local_addr().unwrap().port(), "WB", None).await.unwrap();
    let status = |s: &str| ("StatusNotification", json!({"connectorId": 1, "status": s, "errorCode": "NoError"}));
    let messwert = |w: i64, a: i64| {
        let v = json!([{"measurand": "Power.Active.Import", "value": w.to_string(), "unit": "W"}, {"measurand": "Current.Import", "value": a.to_string()}]);
        ("MeterValues", json!({"connectorId": 1, "meterValue": [{"timestamp": "x", "sampledValue": v}]}))
    };
    let start = ("StartTransaction", json!({"connectorId": 1, "idTag": "karte", "meterStart": 0}));
    let mut tx = Value::Null;
    for (nr, ((aktion, p), erwartet)) in [
        (status("Preparing"), json!([null, null])),
        (start.clone(), json!([null, null])),
        (status("Charging"), json!([null, null])),
        (messwert(11_000, 16), json!([11_000, 16])),
        (("StopTransaction", json!({"meterStop": 5})), json!([0, 0])),
        (status("Available"), json!([0, 0])),
        (start, json!([0, 0])),
        (status("Charging"), json!([0, 0])),
        (messwert(7_000, 10), json!([7_000, 10])),
        (status("SuspendedEV"), json!([0, 0])),
        // Meldet die Box im Warten selbst eine Leistung, gilt die.
        (messwert(40, 1), json!([40, 1])),
        (status("Charging"), json!([40, 1])),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = p;
        if aktion == "StopTransaction" {
            p["transactionId"] = tx.clone();
        }
        box_.send(Message::Text(json!([2, "1", aktion, p]).to_string().into())).await.unwrap();
        let antwort = tokio::time::timeout(std::time::Duration::from_secs(3), box_.next()).await.unwrap().unwrap().unwrap();
        let antwort: Value = serde_json::from_str(antwort.to_text().unwrap()).unwrap();
        if aktion == "StartTransaction" {
            tx = antwort[2]["transactionId"].clone();
        }
        let c = OcppApi::charge_point(&*srv, "WB").unwrap()["connectors"]["1"].clone();
        assert_eq!(json!([c["powerW"], c["currentA"]]), erwartet, "Schritt {nr}: {aktion}");
    }
}
