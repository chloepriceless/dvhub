//! Nachweis H: OCPP-Zentrale und OCPP-Treiber gegen die Aufnahme aus Node @84694cce (`tools/ocpp-referenz.mjs`,
//! Skript `tests/data/ocpp-skript.json`). Ein Test-Ladepunkt (WebSocket-Client, nur 127.0.0.1) spielt dasselbe
//! Skript; verglichen werden alle Rahmen an den Ladepunkt, die Treiber-Ergebnisse, die Ansichten und das Protokoll.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{FakeIo, norm};
use dvhub_devices::ocpp::{OcppApi, create_ocpp_adapter};
use dvhub_devices::ocpp_server::{OcppDeps, OcppServer};
use dvhub_devices::wallbox_io::Io;
use dvhub_devices::wallbox_steps::StepOpts;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const PORT: u16 = 30821;
const NODE_PORT: u64 = 30820;
const NOW: i64 = 1_700_000_123_456;

type Waiters = Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocpp_zentrale_wie_node() {
    let skript: Value = serde_json::from_str(include_str!("data/ocpp-skript.json")).unwrap();
    let want: Value = serde_json::from_str(include_str!("data/ocpp-84694cce.json")).unwrap();
    let fake = Arc::new(FakeIo::new(&json!({})));
    let io: Io = fake.clone();
    let logs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let l2 = Arc::clone(&logs);
    let server = OcppServer::new(OcppDeps {
        cfg: Arc::new(|| json!({"enabled": true, "host": "127.0.0.1", "port": PORT})),
        log: Arc::new(move |e, d| l2.lock().unwrap().push(json!({"e": e, "d": d}))),
        io: io.clone(),
        paused: Arc::new(|| false),
        now_ms: Arc::new(|| NOW),
        call_timeout_ms: 1500,
    });
    assert_eq!(server.start().await, json!({"started": true, "port": PORT}));
    let srv: Arc<dyn OcppApi> = server.clone();
    let adapter = create_ocpp_adapter(Arc::new(|| json!({})), io.clone(), Arc::new(move || Some(Arc::clone(&srv))));
    let out = Arc::new(Mutex::new(Vec::<Value>::new()));
    let waiters: Waiters = Arc::new(Mutex::new(HashMap::new()));
    let mut tx_out: Option<mpsc::UnboundedSender<Message>> = None;
    let answers = skript["answers"].clone();
    for st in skript["steps"].as_array().unwrap() {
        if let Some(path) = st.get("connect").and_then(Value::as_str) {
            let mut req = format!("ws://127.0.0.1:{PORT}{path}").into_client_request().unwrap();
            req.headers_mut().insert("sec-websocket-protocol", "ocpp1.6".parse().unwrap());
            let (ws, resp) = tokio_tungstenite::connect_async(req).await.unwrap();
            let proto = resp.headers().get("sec-websocket-protocol").map(|h| h.to_str().unwrap().to_string());
            out.lock().unwrap().push(json!({"connected": proto}));
            let (mut sink, mut source) = ws.split();
            let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
            tokio::spawn(async move {
                while let Some(m) = rx.recv().await {
                    let close = matches!(m, Message::Close(_));
                    let _ = sink.send(m).await;
                    if close {
                        break;
                    }
                }
            });
            let (o2, w2, a2, t2) = (Arc::clone(&out), Arc::clone(&waiters), answers.clone(), tx.clone());
            tokio::spawn(async move {
                while let Some(Ok(Message::Text(t))) = source.next().await {
                    let m: Value = serde_json::from_str(&t).unwrap();
                    o2.lock().unwrap().push(json!({"frame": m}));
                    if m[0] == 2 {
                        if let Some(a) = a2.get(m[2].as_str().unwrap()) {
                            let reply = if a[0] == 3 { json!([3, m[1], a[1]]) } else { json!([4, m[1], a[1], a[2], {}]) };
                            let _ = t2.send(Message::Text(reply.to_string().into()));
                        }
                    } else if let Some(w) = w2.lock().unwrap().remove(m[1].as_str().unwrap_or("")) {
                        let _ = w.send(());
                    }
                }
            });
            tx_out = Some(tx);
        } else if let Some(s) = st.get("send") {
            let tx = tx_out.as_ref().unwrap();
            if let Some(text) = s.as_str() {
                tx.send(Message::Text(text.to_string().into())).unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
            let (wt, wr) = oneshot::channel();
            waiters.lock().unwrap().insert(s[1].as_str().unwrap().to_string(), wt);
            tx.send(Message::Text(s.to_string().into())).unwrap();
            let _ = tokio::time::timeout(std::time::Duration::from_millis(1500), wr).await;
        } else if let Some(ms) = st.get("settle").and_then(Value::as_u64) {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        } else if let Some(m) = st.get("adapter").and_then(Value::as_str) {
            let a = st["a"].get(0).and_then(Value::as_f64).unwrap_or(f64::NAN);
            let r = match m {
                "status" => adapter.status(false).await,
                "charge" => adapter.charge(a, &StepOpts::default()).await,
                "stop" => adapter.stop(&StepOpts::default()).await,
                "release" => adapter.release().await,
                "identity" => adapter.identity().map_or(Value::Null, Value::String),
                other => panic!("{other}"),
            };
            out.lock().unwrap().push(json!({"adapter": m, "r": r}));
        } else if let Some(c) = st.get("call") {
            let r = server.call_action(c[0].as_str().unwrap(), c[1].as_str().unwrap(), c[2].clone()).await;
            out.lock().unwrap().push(json!({"call": c[1], "r": r}));
        } else if st.get("view").is_some() {
            out.lock().unwrap().push(json!({"view": {"list": server.list(), "status": server.status()}}));
        } else if let Some(ro) = st.get("readOnly") {
            fake.read_only.store(ro == &json!(true), Ordering::SeqCst);
        } else if st.get("close").is_some() {
            tx_out.as_ref().unwrap().send(Message::Close(None)).unwrap();
        }
    }
    server.stop().await;
    let swap_port = |v: &Value| {
        serde_json::from_str::<Value>(&v.to_string().replace(&format!("\"port\":{NODE_PORT}"), &format!("\"port\":{PORT}"))).unwrap()
    };
    let got_out = out.lock().unwrap().clone();
    let want_out = want["out"].as_array().unwrap();
    for (i, (g, w)) in got_out.iter().zip(want_out).enumerate() {
        assert_eq!(norm(g), norm(&swap_port(w)), "Schritt {i}");
    }
    assert_eq!(got_out.len(), want_out.len());
    assert_eq!(norm(&Value::Array(logs.lock().unwrap().clone())), norm(&swap_port(&want["logs"])));
}

/// Gespeicherter Not-Halt beim Start: die Wallbox meldet sich mit `BootNotification`, DVhub schickt ihr
/// im Halt keine `ChangeConfiguration`; ohne Halt schon (Gegenprobe im selben Test).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_im_not_halt_sendet_keine_konfiguration() {
    for (port, halt) in [(30822u16, true), (30823u16, false)] {
        let fake = Arc::new(FakeIo::new(&json!({})));
        let io: Io = fake.clone();
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let l2 = Arc::clone(&logs);
        let server = OcppServer::new(OcppDeps {
            cfg: Arc::new(move || json!({"enabled": true, "host": "127.0.0.1", "port": port})),
            log: Arc::new(move |e, _| l2.lock().unwrap().push(e.to_string())),
            io,
            paused: Arc::new(move || halt),
            now_ms: Arc::new(|| NOW),
            call_timeout_ms: 1500,
        });
        assert_eq!(server.start().await, json!({"started": true, "port": port}));
        let mut req = format!("ws://127.0.0.1:{port}/ocpp/WB%201").into_client_request().unwrap();
        req.headers_mut().insert("sec-websocket-protocol", "ocpp1.6".parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let (mut sink, mut source) = ws.split();
        let boot = json!([2, "b1", "BootNotification", {"chargePointVendor": "ABL", "chargePointModel": "eM4", "firmwareVersion": "1.8"}]);
        sink.send(Message::Text(boot.to_string().into())).await.unwrap();
        let mut aktionen = Vec::<String>::new();
        let ende = tokio::time::Instant::now() + std::time::Duration::from_millis(800);
        while let Ok(Some(Ok(Message::Text(t)))) = tokio::time::timeout_at(ende, source.next()).await {
            let m: Value = serde_json::from_str(&t).unwrap();
            if m[0] == 2 {
                aktionen.push(m[2].as_str().unwrap().to_string());
                // ChangeConfiguration beantworten, sonst wartet die Zentrale auf die Frist.
                let _ = sink.send(Message::Text(json!([3, m[1], {"status": "Accepted"}]).to_string().into())).await;
            }
        }
        let skipped = logs.lock().unwrap().iter().any(|e| e == "ocpp_boot_config_skipped");
        if halt {
            assert!(aktionen.is_empty(), "im Not-Halt gesendet: {aktionen:?}");
            assert!(skipped);
        } else {
            assert!(aktionen.iter().any(|a| a == "ChangeConfiguration"), "Gegenprobe: ohne Halt kommt Konfiguration: {aktionen:?}");
        }
        server.stop().await;
    }
}
