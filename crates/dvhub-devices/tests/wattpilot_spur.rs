//! Nachweis H: Wattpilot-Treiber (WebSocket, Anmeldung pbkdf2, securedMsg mit HMAC) gegen die Aufnahme aus Node
//! @84694cce (`tools/wattpilot-referenz.mjs`). Die Attrappe hier ist dieselbe wie dort (nur 127.0.0.1).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{FakeIo, norm};
use dvhub_devices::wallbox_io::Io;
use dvhub_devices::wallbox_steps::StepOpts;
use dvhub_devices::wallbox_wattpilot::{self as wp, create_wattpilot_adapter};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_tungstenite::tungstenite::Message;

const SERIAL: &str = "91234567";
const PW: &str = "geheim-Test";

type Shared = Arc<Mutex<(Vec<Value>, Value, Option<String>)>>;

async fn attrappe(l: tokio::net::TcpListener, shared: Shared, key: String) {
    loop {
        let (s, _) = l.accept().await.unwrap();
        let (sh, key) = (Arc::clone(&shared), key.clone());
        tokio::spawn(async move {
            let ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let (mut tx, mut rx) = ws.split();
            let send = |v: Value| Message::Text(v.to_string().into());
            tx.send(send(json!({"type": "hello", "serial": SERIAL, "hostname": "Wattpilot"}))).await.unwrap();
            tx.send(send(json!({"type": "authRequired", "token1": "tok1", "token2": "tok2", "hash": "pbkdf2"}))).await.unwrap();
            while let Some(Ok(Message::Text(t))) = rx.next().await {
                let m: Value = serde_json::from_str(&t).unwrap();
                let mut out = Vec::new();
                {
                    let mut g = sh.lock().unwrap();
                    if m["type"] == "auth" {
                        let t3 = m["token3"].as_str().unwrap();
                        let ok = m["hash"] == wp::wattpilot_auth_hash(&key, "tok1", "tok2", t3)
                            && t3.len() == 32
                            && t3.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
                        g.0.push(json!({"type": "auth", "ok": ok}));
                        if ok {
                            out.push(json!({"type": "authSuccess"}));
                            out.push(json!({"type": "fullStatus", "partial": false, "status": g.1.clone()}));
                        } else {
                            out.push(json!({"type": "authError", "message": "Wrong password"}));
                        }
                    } else if m["type"] == "securedMsg" {
                        let data = m["data"].as_str().unwrap();
                        let d: Value = serde_json::from_str(data).unwrap();
                        g.0.push(json!({"type": "securedMsg", "requestId": m["requestId"], "data": data, "hmacOk": m["hmac"] == wp::wattpilot_hmac(&key, data)}));
                        let k = d["key"].as_str().unwrap().to_string();
                        if g.2.as_deref() == Some(k.as_str()) {
                            g.2 = None;
                            out.push(json!({"type": "response", "requestId": d["requestId"], "success": false, "message": "nein"}));
                        } else {
                            g.1[&k] = d["value"].clone();
                            out.push(json!({"type": "response", "requestId": d["requestId"], "success": true, "status": {k: d["value"]}}));
                        }
                    } else {
                        g.0.push(json!({"other": m}));
                    }
                }
                // Antworten eines Rahmens in einem Schreibvorgang (wie die Node-Attrappe: zwei `emit` im selben Takt).
                for v in out {
                    tx.feed(send(v)).await.unwrap();
                }
                tx.flush().await.unwrap();
            }
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wattpilot_wie_node() {
    let want: Value = serde_json::from_str(include_str!("data/wattpilot-84694cce.json")).unwrap();
    // Unter Last (ci.sh, Debug-Bau) brauchte die Schlüssel-Ableitung im Anmeldeweg mehr als die 8-s-Frist: beide
    // Schlüssel vorab ableiten, der Treiber nimmt sie aus dem Speicher. Lauschen vor dem Start statt 50 ms warten.
    let key = wp::wattpilot_password_key_cached(PW, SERIAL);
    let _ = wp::wattpilot_password_key_cached("falsch", SERIAL);
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let status = json!({"car": 2, "amp": 10, "frc": 0, "ama": 16, "nrg": [230, 230, 230, 0, 10, 10, 10, 2300, 2300, 2300, 0, 6900]});
    let shared: Shared = Arc::new(Mutex::new((Vec::new(), status, None)));
    tokio::spawn(attrappe(l, Arc::clone(&shared), key));
    let io: Io = Arc::new(FakeIo::new(&json!({})));
    let host = format!("127.0.0.1:{port}");
    let h = host.clone();
    let a = create_wattpilot_adapter(Arc::new(move || json!({"host": h, "password": PW})), Arc::clone(&io));
    let h = host.clone();
    let bad = create_wattpilot_adapter(Arc::new(move || json!({"host": h, "password": "falsch"})), Arc::clone(&io));
    let no_host = create_wattpilot_adapter(Arc::new(|| json!({"password": "x"})), Arc::clone(&io));
    let h = host.clone();
    let no_pw = create_wattpilot_adapter(Arc::new(move || json!({"host": h})), Arc::clone(&io));
    let d = StepOpts::default();
    let mut got = Vec::new();
    for s in want["out"].as_array().unwrap() {
        let m = s["m"].as_str().unwrap();
        if m == "chargeRejected" {
            shared.lock().unwrap().2 = Some("amp".into());
        }
        let r = match m {
            "isConfigured" => json!(a.is_configured()),
            "status" | "statusAfter" => a.status(false).await,
            "charge20" => a.charge(20.0, &d).await,
            "limit10resume" => a.limit(10.0, &StepOpts { resume: true, ..StepOpts::default() }).await,
            "limitState10" => a.limit_state(10.0).await,
            "limitState11" => a.limit_state(11.0).await,
            "dvhubState" => a.dvhub_state(&[10.0]).await,
            "stop" => a.stop(&d).await,
            "dvhubStateStopped" => a.dvhub_state(&[]).await,
            "release" => a.release().await,
            "unlimit13.7" => a.unlimit(Some(13.7)).await,
            "unlimitNull" => a.unlimit(None).await,
            "chargeRejected" => a.charge(8.0, &d).await,
            "badStatus" => bad.status(false).await,
            "noHost" => no_host.status(false).await,
            "noPw" => no_pw.charge(6.0, &d).await,
            other => panic!("{other}"),
        };
        let frames: Vec<Value> = std::mem::take(&mut shared.lock().unwrap().0);
        got.push(json!({"m": m, "r": r, "frames": frames}));
    }
    wp::reset_wattpilot_connections();
    for (g, w) in got.iter().zip(want["out"].as_array().unwrap()) {
        assert_eq!(norm(g), norm(w), "{}", w["m"]);
    }
}

/// Gegenstelle nimmt TCP an, antwortet dem WebSocket-Handshake nie. Der Aufbau muss in der Anmeldefrist
/// enden (sonst hält er die Sperre der EV-Brücke und blockiert die Not-Halt-Rücknahme).
#[tokio::test(start_paused = true)]
async fn haengender_handshake_endet_in_der_frist() {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let _stumm = tokio::spawn(async move {
        let mut offen = Vec::new();
        loop {
            offen.push(l.accept().await.unwrap());
        }
    });
    let io: Io = Arc::new(FakeIo::new(&json!({})));
    let host = format!("127.0.0.1:{port}");
    let a = create_wattpilot_adapter(Arc::new(move || json!({"host": host, "password": PW})), io);
    let r = tokio::time::timeout(std::time::Duration::from_secs(20), a.status(false)).await.expect("hängt über die Frist");
    assert_eq!(r["ok"], json!(false), "{r}");
    wp::reset_wattpilot_connections();
}

/// Das Tor wird nach dem Verbindungsaufbau noch einmal gefragt. Tritt der Not-Halt während des
/// Aufbaus ein, darf kein Schreibrahmen mehr hinausgehen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_halt_waehrend_des_aufbaus_sendet_nichts() {
    let key = wp::wattpilot_password_key_cached(PW, SERIAL);
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let shared: Shared = Arc::new(Mutex::new((Vec::new(), json!({"car": 2, "amp": 10, "frc": 0, "ama": 16}), None)));
    tokio::spawn(attrappe(l, Arc::clone(&shared), key));
    let fake = Arc::new(FakeIo::new(&json!({})));
    fake.permit_fail_from.store(2, std::sync::atomic::Ordering::SeqCst);
    let io: Io = fake;
    let host = format!("127.0.0.1:{port}");
    let a = create_wattpilot_adapter(Arc::new(move || json!({"host": host, "password": PW})), io);
    let r = a.release().await;
    assert_eq!(r["ok"], json!(false), "{r}");
    let frames = shared.lock().unwrap().0.clone();
    assert!(frames.iter().all(|f| f["type"] != "securedMsg"), "{frames:?}");
    wp::reset_wattpilot_connections();
}
