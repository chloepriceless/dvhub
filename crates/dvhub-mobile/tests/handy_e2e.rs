//! Handy-Kopplung Ende zu Ende (nur 127.0.0.1 bzw. im Speicher): Box-Agent + eingebettetes Relay + Referenz-Client,
//! dann über einen eigenen Relay-Server (WebSocket) und über die Route `/api/mobile-link/ws` mit echtem Loopback.

use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_mobile::crypto::Signer;
use dvhub_mobile::link_agent::{Connect, Deps, Loopback, MobileLink, http_loopback_with, lan_socket, ws_connect};
use dvhub_mobile::link_client::{DevEvent, connect_device, pair_device};
use dvhub_mobile::relay_core::{Limits, Relay, RelayOptions};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p17-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

fn ctx_with(dir: &std::path::Path, cfg: Value) -> Ctx {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    Ctx::for_tests(lc, Arc::new(SystemClock), Paths::for_tests(dir))
}

fn echo_loopback(calls: Arc<Mutex<Vec<(String, String, Option<String>, String)>>>) -> Loopback {
    Arc::new(move |m: String, p: String, b: Option<String>, dev: String| {
        calls.lock().expect("l").push((m.clone(), p.clone(), b.clone(), dev.clone()));
        Box::pin(async move {
            if p.starts_with("/api/schedule/automation/config") {
                return Ok((
                    200,
                    json!({ "ok": true, "config": { "enabled": true, "location": { "latitude": 52.1 }, "stages": [1] }, "optimizerEnabled": true, "globalMinSocPct": 10, "plantBattery": {} }),
                ));
            }
            Ok((200, json!({ "m": m, "p": p, "b": b })))
        })
    })
}

fn deps(dir: &std::path::Path, connect: Connect, loopback: Loopback) -> Deps {
    Deps {
        data_dir: dir.to_path_buf(),
        connect,
        loopback,
        network_hosts: Arc::new(Vec::new),
        build_status: Arc::new(|| json!({ "soc": 55, "alarmsActive": 0, "alarmsSeverity": 0, "emergencyStop": false })),
        version: Arc::new(|| Some("1.1.0-test".into())),
    }
}

async fn wait_status(ml: &MobileLink, pred: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..200 {
        let s = ml.status();
        if pred(&s) {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("Zustand nicht erreicht: {}", ml.status());
}

/// Koppeln (Client im Hintergrund, Freigabe wie die Weboberfläche) → Zugangsdaten.
async fn pair(ml: &Arc<MobileLink>, signer: &Signer, connect: Connect, url: Option<String>, perms: Value) -> Value {
    let p = ml.start_pairing(Some("box.local:8080")).expect("start");
    let qr = p["qr"].as_str().expect("qr").to_string();
    assert!(p["qrSvg"].as_str().expect("svg").starts_with("<svg"));
    let token = p["approveToken"].clone();
    let code = Arc::new(Mutex::new(String::new()));
    let code2 = code.clone();
    let s2 = signer.clone();
    let task = tokio::spawn(async move {
        let mut on_wait = move |w: &Value| *code2.lock().expect("c") = w["code"].as_str().unwrap_or("").to_string();
        // Der Kopplungs-Token erreicht das Relay nach `start_pairing` erst einen Augenblick später (in echt scannt der
        // Mensch den Code nach Sekunden): `pairing_not_open` kurz wiederholen.
        let mut last = Err(String::new());
        for _ in 0..20 {
            last = pair_device(&qr, &s2, "Testhandy", "rust", url.as_deref(), &connect, 30_000, &mut on_wait).await;
            if !matches!(&last, Err(e) if e.contains("pairing_not_open")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        last
    });
    let mut st = Value::Null;
    for _ in 0..200 {
        st = ml.status();
        if st["pairing"]["status"] == "scanned" {
            break;
        }
        if task.is_finished() {
            panic!("Client vorzeitig fertig: {:?}", task.await.expect("join"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(st["pairing"]["status"], "scanned", "{st}");
    // Falscher Freigabe-Schlüssel → abgelehnt.
    assert_eq!(ml.approve_pairing(Some(&perms), None, Some(&json!("falsch"))).expect_err("token"), "approve_token_invalid");
    let r = ml.approve_pairing(Some(&perms), None, Some(&token)).expect("approve");
    assert_eq!(r["device"]["name"], "Testhandy");
    let creds = task.await.expect("join").expect("pair");
    assert_eq!(st["pairing"]["candidate"]["code"].as_str(), Some(code.lock().expect("c").as_str()), "Vergleichscode gleich");
    creds
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speicher_weg_koppeln_anfragen_live_briefkasten_entfernen() {
    let dir = tmp("mem");
    let ctx = ctx_with(
        &dir,
        json!({
            "httpPort": 8080,
            "mobileLink": { "enabled": true, "useRelay": false },
            "optimizer": { "maxDischargeW": 4000 },
            "schedule": { "smallMarketAutomation": { "enabled": true, "location": { "latitude": 52.1 }, "stages": [1] } },
        }),
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let holder: Arc<Mutex<Option<Arc<MobileLink>>>> = Arc::new(Mutex::new(None));
    let h2 = holder.clone();
    let connect: Connect = Arc::new(move |_url: String| {
        let ml = h2.lock().expect("h").clone();
        Box::pin(async move { ml.and_then(|m| m.lan_relay()).map(lan_socket).ok_or_else(|| "off".to_string()) })
    });
    let ml = MobileLink::new(ctx.clone(), deps(&dir, connect.clone(), echo_loopback(calls.clone())));
    *holder.lock().expect("h") = Some(ml.clone());
    ml.start();
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    let signer = Signer::generate();
    let creds = pair(&ml, &signer, connect.clone(), Some("mem".into()), json!(["read", "control"])).await;
    assert_eq!(creds["perms"], json!(["read", "control"]));
    assert_eq!(creds["boxId"], json!(ml.box_id()));
    assert!(creds["relay"].is_null(), "ohne Relay");
    // Ablage: 0600, ein Gerät.
    let side = dir.join("mobile-link.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&side).expect("m").permissions().mode() & 0o777, 0o600);
    }
    let store: Value = serde_json::from_str(&std::fs::read_to_string(&side).expect("r")).expect("j");
    assert_eq!(store["devices"].as_array().map(Vec::len), Some(1));

    let mut dev = connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.expect("connect");
    let st = ml.status();
    assert_eq!(st["devices"][0]["online"], true);
    // Lesen geht durch, mit Kennung des Geräts.
    let (s, b) = dev.request("GET", "/api/status?x=1", None, 5000).await.expect("req");
    assert_eq!((s, b["p"].clone()), (200, json!("/api/status?x=1")));
    assert_eq!(calls.lock().expect("c").last().map(|c| c.3.clone()), creds["devId"].as_str().map(str::to_string));
    // Steuern mit Recht control.
    let (s, b) = dev.request("POST", "/api/ev/override", Some(json!({ "mode": "now" })), 5000).await.expect("req");
    assert_eq!((s, b["b"].clone()), (200, json!("{\"mode\":\"now\"}")));
    // Nicht freigegeben → 403, kein Loopback.
    let n = calls.lock().expect("c").len();
    let (s, b) = dev.request("POST", "/api/config", Some(json!({})), 5000).await.expect("req");
    assert_eq!((s, b["error"].clone()), (403, json!("forbidden")));
    assert_eq!(calls.lock().expect("c").len(), n);
    // Börsenautomatik: nur die schmale Sicht (A-P17-8), Standort nie.
    let (s, b) = dev.request("GET", "/api/schedule/automation/config", None, 5000).await.expect("req");
    assert_eq!(s, 200);
    assert_eq!(
        b,
        json!({ "ok": true, "config": { "enabled": true, "maxDischargeW": -4000, "maxDischargeFromPlant": true }, "optimizerEnabled": true, "globalMinSocPct": 10 })
    );
    let n = calls.lock().expect("c").len();
    let (s, b) =
        dev.request("POST", "/api/schedule/automation/config", Some(json!({ "location": { "latitude": 1 } })), 5000).await.expect("req");
    assert_eq!((s, b["error"].clone()), (400, json!("field_not_allowed:location")));
    let (s, b) = dev.request("POST", "/api/schedule/automation/config", Some(json!({ "maxDischargeW": -10 })), 5000).await.expect("req");
    assert_eq!((s, b["error"].clone()), (409, json!("managed_by_plant")));
    assert_eq!(calls.lock().expect("c").len(), n, "abgelehnte Automatik-Schreibversuche erreichen die Box nicht");
    let (s, _) = dev.request("POST", "/api/schedule/automation/config", Some(json!({ "enabled": false })), 5000).await.expect("req");
    assert_eq!(s, 200);
    assert_eq!(calls.lock().expect("c").last().and_then(|c| c.2.clone()), Some("{\"enabled\":false}".into()));

    // Live-Werte.
    dev.subscribe(true, 1000);
    let ev = dev.wait_for(|e| matches!(e, DevEvent::Live(_)), 5000).await.expect("live");
    let DevEvent::Live(l) = ev else { unreachable!() };
    assert_eq!(l["status"]["soc"], 55);

    // Briefkasten (letzter Stand).
    ml.push_mailbox_latest();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let items = dev.fetch_mailbox().await.expect("mbox");
    let latest = items.iter().find(|i| i["slot"] == "latest").expect("latest");
    assert_eq!(latest["msg"]["status"]["soc"], 55);

    // Rechte ändern trennt die Sitzung; entfernen ebenso, danach ist das Ticket wertlos.
    let dev_id = creds["devId"].as_str().expect("id").to_string();
    ml.update_device(&dev_id, Some(&json!("Neu")), Some(&json!(["read"]))).expect("upd");
    dev.wait_for(|e| matches!(e, DevEvent::Closed(..)), 5000).await.expect("getrennt");
    let dev = connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.expect("wieder");
    let (s, _) = dev.request("POST", "/api/ev/override", Some(json!({})), 5000).await.expect("req");
    assert_eq!(s, 403, "nur noch lesen");
    let mut dev = dev;
    ml.remove_device(&dev_id).expect("rm");
    dev.wait_for(|e| matches!(e, DevEvent::Closed(..)), 5000).await.expect("getrennt");
    assert!(connect_device(creds, signer, Some("mem"), &connect).await.is_err(), "entferntes Gerät kommt nicht mehr rein");
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Not-Halt aus der App: geht durch, auch wenn vier Anfragen hängen und das Minutenkontingent verbraucht ist – aber nur mit
/// dem Recht „Steuern“.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_halt_geht_an_der_anfragegrenze_vorbei() {
    let dir = tmp("stopp");
    let ctx = ctx_with(&dir, json!({ "httpPort": 8080, "mobileLink": { "enabled": true, "useRelay": false } }));
    // Alles außer dem Stopp hängt.
    let loopback: Loopback = Arc::new(|_, p: String, _, _| {
        Box::pin(async move {
            if p != "/api/control/stop" {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Ok((200, json!({ "ok": true })))
        })
    });
    let holder: Arc<Mutex<Option<Arc<MobileLink>>>> = Arc::default();
    let h2 = holder.clone();
    let connect: Connect = Arc::new(move |_url: String| {
        let ml = h2.lock().expect("h").clone();
        Box::pin(async move { ml.and_then(|m| m.lan_relay()).map(lan_socket).ok_or_else(|| "off".to_string()) })
    });
    let ml = MobileLink::new(ctx, deps(&dir, connect.clone(), loopback));
    *holder.lock().expect("h") = Some(ml.clone());
    ml.start();
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    let signer = Signer::generate();
    let creds = pair(&ml, &signer, connect.clone(), Some("mem".into()), json!(["read", "control"])).await;
    let dev = Arc::new(connect_device(creds, signer, Some("mem"), &connect).await.expect("connect"));
    for _ in 0..4 {
        let d = dev.clone();
        tokio::spawn(async move { d.request("GET", "/api/status", None, 60_000).await });
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (s, _) = dev.request("GET", "/api/status", None, 5000).await.expect("req");
    assert_eq!(s, 429);
    let (s, _) = dev.request("POST", "/api/control/stop", None, 5000).await.expect("req");
    assert_eq!(s, 200);
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Relay-Server wie `relay-server.js` (eigene Umsetzung) auf 127.0.0.1:<frei>.
async fn relay_server() -> (u16, Arc<Relay>) {
    let relay = Relay::new(RelayOptions {
        name: "test-relay".into(),
        limits: Limits::default(),
        clock: Arc::new(SystemClock),
        allow_box: Arc::new(|_| true),
        log: Arc::new(|_, _| {}),
    });
    let r2 = relay.clone();
    let app = axum::Router::new().route(
        "/v1/ws",
        axum::routing::get(
            move |up: axum::extract::ws::WebSocketUpgrade,
                  axum::extract::ConnectInfo(a): axum::extract::ConnectInfo<std::net::SocketAddr>| {
                let r = r2.clone();
                async move { dvhub_mobile::ws::accept(up, r, Some(a.ip().to_string())) }
            },
        ),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("a").port();
    tokio::spawn(async move { axum::serve(l, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.expect("serve") });
    (port, relay)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fernweg_ueber_relay_server() {
    let (port, relay) = relay_server().await;
    let dir = tmp("remote");
    let url = format!("ws://127.0.0.1:{port}/v1/ws");
    let ctx = ctx_with(&dir, json!({ "httpPort": 8080, "mobileLink": { "enabled": true, "useRelay": true, "relayUrl": url } }));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let ml = MobileLink::new(ctx, deps(&dir, ws_connect(), echo_loopback(calls.clone())));
    ml.start();
    // Ohne Gerät und ohne Kopplung keine Verbindung nach außen.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ml.status()["relay"].is_null(), "kein Fernweg ohne Anlass");
    let signer = Signer::generate();
    let p = ml.start_pairing(None).expect("start");
    assert!(p["qr"].as_str().expect("qr").contains("&r=ws%3A%2F%2F127.0.0.1"), "Relay im QR");
    wait_status(&ml, |s| s["relay"]["online"] == true).await;
    let creds = pair(&ml, &signer, ws_connect(), Some(url.clone()), json!(["read"])).await;
    assert_eq!(creds["relay"], json!(url));
    let dev = connect_device(creds.clone(), signer.clone(), Some(&url), &ws_connect()).await.expect("connect");
    let (s, b) = dev.request("GET", "/api/status", None, 5000).await.expect("req");
    assert_eq!((s, b["p"].clone()), (200, json!("/api/status")));
    // Briefkasten über das ferne Relay.
    ml.push_mailbox_latest();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let items = dev.fetch_mailbox().await.expect("mbox");
    assert!(items.iter().any(|i| i["slot"] == "latest"));
    dev.close();
    ml.stop();
    relay.close();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Die Jahresansicht rechnet länger, als die App wartet: Mit `wait` sagt die Box das (202), und die nächste gleiche Anfrage
/// bekommt das Ergebnis derselben Rechnung. Ohne `wait` und außerhalb der Historie bleibt die kurze Grenze.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn historie_rechnet_laenger_als_die_app_wartet() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("a").port();
    let dir = tmp("wartezeit");
    let ctx = ctx_with(&dir, json!({ "httpPort": port, "mobileLink": { "enabled": true, "useRelay": false } }));
    let queue: dvhub_core::heavy::HeavyQueue<Value> = dvhub_core::heavy::HeavyQueue::new(2);
    let (gerechnet, weiter) = (Arc::new(AtomicUsize::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
    let anfragen = Arc::new(Mutex::new(Vec::new()));
    let (g2, w2, a2) = (gerechnet.clone(), weiter.clone(), anfragen.clone());
    let app = axum::Router::new()
        .route(
            "/api/history/summary",
            axum::routing::get(move |uri: http::Uri| {
                let key = uri.path_and_query().expect("query").to_string();
                a2.lock().expect("a").push(key.clone());
                let (q, g, w) = (queue.clone(), g2.clone(), w2.clone());
                async move {
                    let rechne = || async move {
                        g.fetch_add(1, Ordering::SeqCst);
                        w.acquire_owned().await.expect("offen").forget();
                        json!({ "ok": true, "view": "year" })
                    };
                    axum::Json(q.run(Some(&key), || false, rechne).await.expect("Ergebnis"))
                }
            }),
        )
        .route("/api/status", axum::routing::get(std::future::pending::<String>));
    tokio::spawn(async move { axum::serve(l, app).await.expect("serve") });
    let holder: Arc<Mutex<Option<Arc<MobileLink>>>> = Arc::default();
    let h2 = holder.clone();
    let connect: Connect = Arc::new(move |_url: String| {
        let ml = h2.lock().expect("h").clone();
        Box::pin(async move { ml.and_then(|m| m.lan_relay()).map(lan_socket).ok_or_else(|| "off".to_string()) })
    });
    let loopback = http_loopback_with(ctx.clone(), Duration::from_millis(300));
    let ml = MobileLink::new(ctx, deps(&dir, connect.clone(), loopback));
    *holder.lock().expect("h") = Some(ml.clone());
    ml.start();
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    let signer = Signer::generate();
    let creds = pair(&ml, &signer, connect.clone(), Some("mem".into()), json!(["read"])).await;
    let dev = Arc::new(connect_device(creds, signer, Some("mem"), &connect).await.expect("connect"));

    let jahr = "/api/history/summary?view=year&date=2026-12-23&lean=1";
    let zu_spaet = (502, json!({ "error": "loopback_timeout" }));
    assert_eq!(dev.request("GET", jahr, None, 9000).await.expect("req"), zu_spaet, "ohne wait wie bisher");
    assert_eq!(gerechnet.swap(0, Ordering::SeqCst), 1);
    let r = dev.request("GET", &format!("{jahr}&wait=1"), None, 9000).await.expect("req");
    assert_eq!(r, (202, json!({ "ok": false, "error": "computing", "retryAfterS": 2 })));
    // Auch aus dem Browser kommt dieselbe Rechnung.
    let browser = tokio::spawn(tokio::time::timeout(Duration::from_secs(9), reqwest::get(format!("http://127.0.0.1:{port}{jahr}"))));
    let d = dev.clone();
    let wieder = tokio::spawn(async move { d.request("GET", &format!("{jahr}&wait=60"), None, 9000).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    weiter.add_permits(1);
    assert_eq!(wieder.await.expect("join").expect("req"), (200, json!({ "ok": true, "view": "year" })));
    assert_eq!(browser.await.expect("join").expect("dieselbe Rechnung").expect("Antwort").status(), 200);
    assert_eq!(gerechnet.load(Ordering::SeqCst), 1, "eine Rechnung für alle");
    assert_eq!(*anfragen.lock().expect("a"), [jahr, jahr, jahr], "die lokale API sieht wait nicht");
    assert_eq!(dev.request("GET", "/api/status?wait=60", None, 9000).await.expect("req"), zu_spaet, "nur für die Historie");
    dev.close();
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Attrappe der lokalen API: Alles hängt, bis `weiter` geöffnet wird; Not-Halt und Tagesansicht antworten sofort. `offen` =
/// angekommen.
fn hanging_loopback(weiter: &Arc<tokio::sync::Semaphore>, offen: &Arc<Mutex<Vec<String>>>) -> Loopback {
    let (weiter, offen) = (weiter.clone(), offen.clone());
    Arc::new(move |_, p: String, _, _| {
        let weiter = weiter.clone();
        offen.lock().expect("o").push(p.clone());
        Box::pin(async move {
            if p != "/api/control/stop" && !p.contains("view=day") {
                weiter.acquire_owned().await.expect("offen").forget();
            }
            Ok((200, json!({ "p": p })))
        })
    })
}

/// Lange Abrufe der Historie (`wait`) halten weder die übrigen Anfragen des Handys auf noch den Not-Halt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lange_abrufe_haben_ihre_eigene_grenze() {
    let dir = tmp("lang");
    let ctx = ctx_with(&dir, json!({ "httpPort": 8080, "mobileLink": { "enabled": true, "useRelay": false } }));
    let (weiter, offen) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::default());
    let holder: Arc<Mutex<Option<Arc<MobileLink>>>> = Arc::default();
    let h2 = holder.clone();
    let connect: Connect = Arc::new(move |_url: String| {
        let ml = h2.lock().expect("h").clone();
        Box::pin(async move { ml.and_then(|m| m.lan_relay()).map(lan_socket).ok_or_else(|| "off".to_string()) })
    });
    let ml = MobileLink::new(ctx, deps(&dir, connect.clone(), hanging_loopback(&weiter, &offen)));
    *holder.lock().expect("h") = Some(ml.clone());
    ml.start();
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    let signer = Signer::generate();
    let creds = pair(&ml, &signer, connect.clone(), Some("mem".into()), json!(["read", "control"])).await;
    let dev = Arc::new(connect_device(creds, signer, Some("mem"), &connect).await.expect("connect"));
    // Anfrage abschicken und warten, bis sie in der lokalen API hängt.
    let open = async |path: &'static str| {
        let n = offen.lock().expect("o").len();
        let d = dev.clone();
        let task = tokio::spawn(async move { d.request("GET", path, None, 60_000).await.expect("req") });
        for _ in 0..200 {
            if offen.lock().expect("o").len() > n {
                return task;
            }
            assert!(!task.is_finished(), "{path}: {:?}", task.await);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{path} kam nicht an");
    };
    let jahr = open("/api/history/summary?view=year&wait=120").await;
    let tag = dev.request("GET", "/api/history/summary?view=day&wait=120", None, 5000).await.expect("req");
    assert_eq!(tag.0, 200);
    let monat = open("/api/history/summary?view=month&wait=120").await;
    let mut kurze = Vec::new();
    for _ in 0..4 {
        kurze.push(open("/api/status").await);
    }
    assert!(!jahr.is_finished(), "der fertige Tag belegt keinen Platz mehr");
    assert_eq!(dev.request("GET", "/api/status", None, 5000).await.expect("req").0, 429, "die fünfte normale Anfrage");
    assert_eq!(dev.request("POST", "/api/control/stop", None, 5000).await.expect("req").0, 200, "Not-Halt");
    // Der dritte lange Abruf verdrängt den ältesten.
    let woche = open("/api/history/summary?view=week&wait=120").await;
    let r = tokio::time::timeout(Duration::from_secs(5), jahr).await.expect("Jahr wartet noch").expect("join");
    assert_eq!(r, (202, json!({ "ok": false, "error": "computing", "retryAfterS": 10 })));
    assert!(!monat.is_finished() && !woche.is_finished());
    assert_eq!(dev.request("GET", "/api/status", None, 5000).await.expect("req").0, 429, "immer noch vier normale offen");
    weiter.add_permits(100);
    assert_eq!(monat.await.expect("join").0, 200);
    assert_eq!(woche.await.expect("join").0, 200);
    for k in kurze {
        assert_eq!(k.await.expect("join").0, 200);
    }
    assert_eq!(dev.request("GET", "/api/status", None, 5000).await.expect("req").0, 200, "Plätze wieder frei");
    dev.close();
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_ws_mit_echtem_loopback() {
    // Ein Webserver auf 127.0.0.1 mit der `dvhub-mobile`-Route /api/mobile-link/ws und einer Attrappe für /api/status;
    // httpPort zeigt auf ihn, damit der Agent seinen Loopback wirklich über HTTP macht.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("a").port();
    let dir = tmp("route");
    let ctx = ctx_with(&dir, json!({ "httpPort": port, "mobileLink": { "enabled": true, "useRelay": false } }));
    let seen = Arc::new(AtomicUsize::new(0));
    let headers = Arc::new(Mutex::new(Vec::new()));
    let routes = dvhub_mobile::routes(&ctx);
    let ws_route = routes.iter().find(|r| r.meta.path.as_str() == "/api/mobile-link/ws").expect("ws").handler.clone();
    let (c2, s2, h2) = (ctx.clone(), seen.clone(), headers.clone());
    let app = axum::Router::new()
        .route(
            "/api/mobile-link/ws",
            axum::routing::get(move |req: axum::extract::Request| {
                let (h, c) = (ws_route.clone(), c2.clone());
                async move { h.call(req, c).await }
            }),
        )
        .route(
            "/api/status",
            axum::routing::get(move |hm: http::HeaderMap| {
                s2.fetch_add(1, Ordering::SeqCst);
                h2.lock().expect("h").push(format!(
                    "{}|{}|{}",
                    hm.get("x-dvhub-client").and_then(|v| v.to_str().ok()).unwrap_or(""),
                    hm.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or(""),
                    hm.get("x-session-id").and_then(|v| v.to_str().ok()).unwrap_or("")
                ));
                async { axum::Json(json!({ "ok": true, "soc": 42 })) }
            }),
        );
    tokio::spawn(async move { axum::serve(l, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.expect("serve") });
    let ml = dvhub_mobile::shared_link(&ctx);
    ml.start();
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    let signer = Signer::generate();
    let url = format!("ws://127.0.0.1:{port}/api/mobile-link/ws");
    let creds = pair(&ml, &signer, ws_connect(), Some(url.clone()), json!(["read"])).await;
    let dev = connect_device(creds.clone(), signer, Some(&url), &ws_connect()).await.expect("connect");
    assert_eq!(dev.ok["boxOnline"], true);
    let (s, b) = dev.request("GET", "/api/status", None, 5000).await.expect("req");
    assert_eq!((s, b), (200, json!({ "ok": true, "soc": 42 })));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let h = headers.lock().expect("h")[0].clone();
    assert_eq!(h, format!("mobile-link|DVhub-Handy-App|mobile-link:{}", creds["devId"].as_str().expect("id")));
    dev.close();
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ausgeschaltet_keine_kopplung() {
    let dir = tmp("off");
    let ctx = ctx_with(&dir, json!({ "mobileLink": { "enabled": false } }));
    let ml = MobileLink::new(ctx, deps(&dir, ws_connect(), echo_loopback(Arc::default())));
    ml.start();
    assert_eq!(ml.start_pairing(None).expect_err("aus"), "mobile_link_disabled");
    assert!(ml.lan_relay().is_none());
    assert!(!dir.join("mobile-link.json").exists(), "ohne Einschalten keine Identität");
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Kreuzprobe gegen den Node-Relay-Server (`services/mobile-link/relay-server.js` @84694cce) auf dem Mac
/// (127.0.0.1:31720, aus dem Bau-Container über die Lima-Weiterleitung 192.168.5.2 erreichbar).
/// `P17_NODE_RELAY=ws://192.168.5.2:31720/v1/ws`; mit `P17_KREUZ_DIR` zusätzlich ein Node-Client
/// (`tools/p17/kreuz-node-relay.mjs`), der den QR-Code aus der Datei liest. Ohne Umgebung übersprungen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "braucht den lokalen Node-Relay (tools/p17/kreuz-node-relay.sh)"]
async fn kreuz_node_relay() {
    let Ok(url) = std::env::var("P17_NODE_RELAY") else { return };
    let dir = tmp("noderelay");
    let ctx = ctx_with(&dir, json!({ "httpPort": 8080, "mobileLink": { "enabled": true, "useRelay": true, "relayUrl": url } }));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let ml = MobileLink::new(ctx, deps(&dir, ws_connect(), echo_loopback(calls.clone())));
    ml.start();
    // 1) Box und Gerät in Rust, Relay in Node.
    let signer = Signer::generate();
    ml.start_pairing(None).expect("start");
    wait_status(&ml, |s| s["relay"]["online"] == true).await;
    let creds = pair(&ml, &signer, ws_connect(), Some(url.clone()), json!(["read"])).await;
    let dev = connect_device(creds.clone(), signer.clone(), Some(&url), &ws_connect()).await.expect("connect");
    assert_eq!(dev.ok["boxOnline"], true);
    let (s, b) = dev.request("GET", "/api/status", None, 5000).await.expect("req");
    assert_eq!((s, b["p"].clone()), (200, json!("/api/status")));
    ml.push_mailbox_latest();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let items = dev.fetch_mailbox().await.expect("mbox");
    assert_eq!(items.iter().find(|i| i["slot"] == "latest").map(|i| i["msg"]["status"]["soc"].clone()), Some(json!(55)));
    dev.close();
    // 2) Gerät in Node (Node-Client), Box in Rust, Relay in Node.
    if let Ok(x) = std::env::var("P17_KREUZ_DIR") {
        let xd = std::path::PathBuf::from(x);
        let p = ml.start_pairing(None).expect("start");
        std::fs::write(xd.join("qr.txt"), p["qr"].as_str().expect("qr")).expect("w");
        let st = wait_long(&ml, |s| s["pairing"]["status"] == "scanned", 60_000).await;
        assert_eq!(st["pairing"]["candidate"]["name"], "Node-Relay-Kreuzprobe");
        ml.approve_pairing(Some(&json!(["read"])), None, Some(&p["approveToken"])).expect("approve");
        // Node verbindet sich, fragt an, holt den Briefkasten; die Box bedient 30 s lang.
        for _ in 0..60 {
            ml.push_mailbox_latest();
            if xd.join("node-fertig.txt").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let node = std::fs::read_to_string(xd.join("node-fertig.txt")).expect("Node-Ergebnis");
        let v: Value = serde_json::from_str(&node).expect("json");
        assert_eq!(v["ok"], true, "{v}");
        assert!(calls.lock().expect("c").iter().any(|c| c.1 == "/api/status?node=1"), "Node-Anfrage kam an");
    }
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

async fn wait_long(ml: &MobileLink, pred: impl Fn(&Value) -> bool, ms: u64) -> Value {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    while tokio::time::Instant::now() < end {
        let s = ml.status();
        if pred(&s) {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("Zustand nicht erreicht: {}", ml.status());
}
