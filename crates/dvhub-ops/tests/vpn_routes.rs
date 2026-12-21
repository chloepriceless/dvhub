//! `/api/vpn/*` wie Node (`routes-api.js:9332–9486`): 503 ohne Manager, Upload (JSON und multipart) mit Protokoll nur
//! über Größe/Fingerabdruck, Verlauf nur `vpn_*`, Start/Stopp mit Akteur. Nur Attrappen-Profile, gestelltes System.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::exec::{ExecErr, ExecOut};
use dvhub_ops::vpn_manager::{self as vpn, Child, VpnManager, VpnSys};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

struct Still;
#[async_trait::async_trait]
impl VpnSys for Still {
    async fn exec(&self, _c: &str, _a: &[String], _t: Option<u64>) -> Result<ExecOut, ExecErr> {
        Ok(ExecOut::default())
    }
    fn spawn(&self, _c: &str, _a: &[String]) -> Result<Child, String> {
        Err("kein Start im Test".into())
    }
    fn iface_exists(&self, _i: &str) -> bool {
        true
    }
    fn process_is_openvpn(&self, _p: i64) -> Option<bool> {
        None
    }
    fn read_pid_file(&self) -> Option<String> {
        None
    }
    async fn sleep(&self, _ms: u64) {}
}

async fn call(t: &RouteTable, ctx: &Ctx, m: Method, path: &str, ct: &str, body: &str) -> (StatusCode, Value) {
    let (def, _) = t.find(&m, path).expect("Route");
    let mut req = http::Request::builder().method(m.clone()).uri(path).header("content-type", ct).header("x-actor", "tester");
    req = req.header("user-agent", "UA");
    let mut req = req.body(Body::from(body.to_string())).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.expect("body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

const OVPN: &str = "client\nremote dv.example.net 1194\n<ca>\nATTRAPPE\n</ca>\n";

#[tokio::test]
async fn routen_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-vpnr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    let cfg = json!({ "vpn": { "protocol": "openvpn", "profileName": "dv" } });
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests(&dir));
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");
    for p in ["/api/vpn/status", "/api/vpn/config", "/api/vpn/history"] {
        let def = t.find(&Method::GET, p).expect("r").0;
        assert_eq!(def.meta.pro, Some("vpn-manager"), "{p}");
    }
    vpn::install_global(None);
    assert_eq!(call(&t, &ctx, Method::GET, "/api/vpn/status", "", "").await.0, StatusCode::SERVICE_UNAVAILABLE);
    // Verlauf braucht keinen Manager (Node prüft dort nicht).
    assert_eq!(call(&t, &ctx, Method::GET, "/api/vpn/history", "", "").await.0, StatusCode::OK);
    let m = VpnManager::with_sys(ctx.clone(), Arc::new(Still), dir.join("vpn"));
    vpn::install_global(Some(m.clone()));

    let (s, b) = call(&t, &ctx, Method::POST, "/api/vpn/config/upload", "application/json", "{}").await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "missing ovpn/config field" })));
    let (s, b) =
        call(&t, &ctx, Method::POST, "/api/vpn/config/upload", "application/json", &json!({ "ovpn": "client\nup /x" }).to_string()).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["ok"], false);
    let (s, b) = call(&t, &ctx, Method::POST, "/api/vpn/config/upload", "application/json", &json!({ "config": OVPN }).to_string()).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "profile": "dv" })));
    let up = ctx.events.recent(50).into_iter().rfind(|e| e.event == "vpn_config_uploaded").expect("log");
    assert_eq!(
        up.details,
        json!({ "actor": "tester", "actorIp": "127.0.0.1", "sizeBytes": OVPN.len(), "fingerprint": up.details["fingerprint"], "protocol": "openvpn" })
    );
    assert_eq!(up.details["fingerprint"].as_str().map(str::len), Some(16));
    assert!(!up.details.to_string().contains("ATTRAPPE"), "Profilinhalt im Protokoll");

    // multipart: ohne boundary, ohne Profil-Teil, mit Profil + CA.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/vpn/config/upload", "multipart/form-data", "x").await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("missing boundary")));
    let mp = |parts: &[(&str, &str, &str)]| {
        let mut b = String::new();
        for (name, fname, data) in parts {
            b += &format!("--XB\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\n\r\n{data}\r\n");
        }
        b + "--XB--\r\n"
    };
    let ct = "multipart/form-data; boundary=XB";
    let (s, b) = call(&t, &ctx, Method::POST, "/api/vpn/config/upload", ct, &mp(&[("x", "x.txt", "y")])).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("missing config file part (.ovpn or .conf)")));
    let (s, b) =
        call(&t, &ctx, Method::POST, "/api/vpn/config/upload", ct, &mp(&[("file", "dv.ovpn", OVPN), ("ca", "ca.crt", "CA-ATTRAPPE")]))
            .await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "profile": "dv" })));
    assert_eq!(std::fs::read_to_string(dir.join("vpn/profiles/dv/ca.crt")).expect("ca"), "CA-ATTRAPPE");

    // Details: Blöcke nie im Klartext.
    let (s, b) = call(&t, &ctx, Method::GET, "/api/vpn/config", "", "").await;
    assert_eq!((s, b["configExists"].clone()), (StatusCode::OK, json!(true)));
    assert!(!b.to_string().contains("ATTRAPPE"), "{b}");

    // Start: Prozess startet nicht (gestellt) → Fehlerzustand, Route 200 wie Node; Stopp protokolliert mit Akteur.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/vpn/start", "", "").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["ok"], true);
    let (s, b) = call(&t, &ctx, Method::POST, "/api/vpn/stop", "", "").await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true })));
    let stopped = ctx.events.recent(50).into_iter().rfind(|e| e.event == "vpn_stopped" && e.actor.is_some()).expect("Akteur");
    assert_eq!(stopped.details, json!({ "profile": "dv" }));
    let (_, h) = call(&t, &ctx, Method::GET, "/api/vpn/history", "", "").await;
    let h = h.as_array().expect("a").clone();
    assert!(!h.is_empty() && h.iter().all(|r| r["event"].as_str().is_some_and(|e| e.starts_with("vpn_"))), "{h:?}");
    assert!(h.iter().all(|r| r["ts"].is_string() && r["level"].is_string()));
    vpn::install_global(None);
    let _ = std::fs::remove_dir_all(&dir);
}
