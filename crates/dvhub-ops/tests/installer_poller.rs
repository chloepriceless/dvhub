//! Der 30-s-Abrufer (`dvhub_ops::installer_poller`, Node `startPolling`/`doPoll`/`execLoopback`) gegen Attrappen
//! auf 127.0.0.1: das externe Portal (`/api/pair/claim`, `/api/poll`, `/api/command-result`) und die „eigene“
//! Schnittstelle der Anlage (Loopback-Ziel der Kommandos). Nie gegen das echte Portal.

use axum::body::Body;
use axum::extract::{Json, Request as AxReq, State};
use axum::response::Response;
use dvhub_core::http::{LoopbackOnly, RouteTable, json as http_json};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_poller::{InstallerPoller, LicenseGate, run_loop};
use dvhub_ops::web::{DirectConfigWriter, set_config_writer};
use http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

const NOW_MS: i64 = 1_735_689_600_000;
const APPLIANCE_ID: &str = "appliance-test-01";
const API_TOKEN: &str = "secret-token";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Portal {
    polls: Mutex<Vec<(String, Value)>>,
    poll_replies: Mutex<VecDeque<(u16, Value)>>,
    results: Mutex<Vec<(String, Value)>>,
}

async fn p_claim() -> Response {
    http_json(StatusCode::OK, &json!({ "ok": true, "applianceToken": "tok-1", "status": "approved" }))
}
async fn p_poll(State(st): State<Arc<Portal>>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let tok = h.get("x-appliance-token").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    lock(&st.polls).push((tok, b));
    match lock(&st.poll_replies).pop_front() {
        Some((s, v)) => http_json(StatusCode::from_u16(s).expect("status"), &v),
        None => http_json(StatusCode::OK, &json!({ "ok": true, "approved": true, "commands": [] })),
    }
}
async fn p_result(State(st): State<Arc<Portal>>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let tok = h.get("x-appliance-token").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    lock(&st.results).push((tok, b));
    http_json(StatusCode::OK, &json!({ "ok": true }))
}

/// Eine Anfrage an die „eigene“ Schnittstelle der Anlage.
#[derive(Clone, Debug)]
struct Call {
    method: String,
    path: String,
    auth: String,
    host: String,
    legal_gate: Option<String>,
    body: Value,
}

#[derive(Default)]
struct Own {
    calls: Mutex<Vec<Call>>,
}

async fn own(State(st): State<Arc<Own>>, req: AxReq<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap_or_default();
    let h = |k: &str| parts.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let path = parts.uri.path().to_string();
    lock(&st.calls).push(Call {
        method: parts.method.to_string(),
        path: path.clone(),
        auth: h("authorization").unwrap_or_default(),
        host: h("host").unwrap_or_default(),
        legal_gate: h("x-confirm-legal-gate"),
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    });
    let v = match path.as_str() {
        "/api/support/tunnel/open" => {
            json!({ "ok": true, "status": { "open": true, "expiresAt": 4_000_000_000_000_i64, "uiToken": "GEHEIM" }, "secret": "x", "uiToken": "GEHEIM" })
        }
        "/api/support/tunnel/close" => json!({ "ok": true, "alreadyClosed": true, "path": "/etc/x" }),
        "/api/license/activate" => json!({ "ok": true, "uiToken": "GEHEIM", "state": { "list": [{ "uiToken": 1, "a": 2 }] } }),
        _ => json!({ "ok": false, "error": "nope", "uiToken": "GEHEIM" }),
    };
    http_json(StatusCode::OK, &v)
}

struct Lic {
    pro: AtomicBool,
    support: AtomicBool,
}
impl LicenseGate for Lic {
    fn pro_active(&self) -> bool {
        self.pro.load(Ordering::SeqCst)
    }
    fn support_eligible(&self) -> bool {
        self.support.load(Ordering::SeqCst)
    }
}

async fn serve(app: axum::Router) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let a = l.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(l, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    a
}

fn cmd_results(p: &Portal) -> Vec<Value> {
    lock(&p.results).last().map(|(_, b)| b["results"].as_array().cloned().unwrap_or_default()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abrufer_fuehrt_kommandos_mit_allen_schranken_aus_gegen_attrappen() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-poller-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    std::fs::write(dir.join("appliance-id"), APPLIANCE_ID).expect("appliance-id");

    // Attrappen: Portal und eigene Schnittstelle der Anlage.
    let portal = Arc::new(Portal::default());
    // Unter `/portal`: Node hängt `/api/...` an die volle Portal-URL (der Pfad bleibt erhalten).
    let paddr = serve(
        axum::Router::new().nest(
            "/portal",
            axum::Router::new()
                .route("/api/pair/claim", axum::routing::post(p_claim))
                .route("/api/pair/release", axum::routing::post(|| async { http_json(StatusCode::OK, &json!({ "ok": true })) }))
                .route("/api/poll", axum::routing::post(p_poll))
                .route("/api/command-result", axum::routing::post(p_result))
                .with_state(portal.clone()),
        ),
    )
    .await;
    let own_st = Arc::new(Own::default());
    let oaddr = serve(axum::Router::new().fallback(own).with_state(own_st.clone())).await;

    let cfg = json!({
        "apiToken": API_TOKEN,
        "httpPort": oaddr.port(),
        "allowedHosts": ["", "dvhub.test"],
        "installerPortal": { "enabled": true, "sessionTtlMin": 60 },
    });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(&dir));
    set_config_writer(Arc::new(DirectConfigWriter));

    // Die Anlage selbst (Installateur-Routen) für Kopplung und Einstellungen.
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    let aaddr = serve(app).await;
    let http = reqwest::Client::new();
    let base = format!("http://{aaddr}");
    let post = |p: &str, b: Value| {
        let (http, url) = (http.clone(), format!("{base}{p}"));
        async move {
            let r = http.post(url).bearer_auth(API_TOKEN).json(&b).send().await.expect("post");
            (r.status().as_u16(), r.json::<Value>().await.unwrap_or(Value::Null))
        }
    };

    let lic = Arc::new(Lic { pro: AtomicBool::new(false), support: AtomicBool::new(false) });
    let poller = Arc::new(InstallerPoller::new(lic.clone()));

    // Ungekoppelt: nichts passiert.
    assert_eq!(poller.poll_once(&ctx).await, json!({ "skipped": true }));

    let (st, v) =
        post("/api/installer/client/pair", json!({ "portalUrl": format!("http://{paddr}/portal"), "pairingCode": "654321" })).await;
    assert_eq!(st, 200, "pair: {v}");

    let queue = |reply: Value| lock(&portal.poll_replies).push_back((200, reply));
    let loop_calls = || lock(&own_st.calls).clone();

    // ── Kopf des Polls: Token-Header und Geräte-ID ──
    queue(json!({ "ok": true, "approved": true, "commands": [] }));
    let out = poller.poll_once(&ctx).await;
    assert_eq!(out, json!({ "ok": true, "approved": true, "executed": 0 }));
    {
        let polls = lock(&portal.polls);
        let (tok, body) = polls.last().expect("poll");
        assert_eq!(tok, "tok-1", "x-appliance-token");
        assert_eq!(body["applianceId"], json!(APPLIANCE_ID));
    }
    assert!(lock(&portal.results).is_empty(), "ohne Kommandos keine Quittung");

    // ── A. Unbekannte Typen, kaputte Einträge: nur `unknown_command`, nichts ausgeführt ──
    queue(json!({ "ok": true, "approved": true, "commands": [
        { "id": "u1", "type": "reboot" },
        { "type": "open_tunnel_x" },
        null,
        "open_tunnel",
        { "id": "u2", "type": ["open_tunnel"] },
    ] }));
    poller.poll_once(&ctx).await;
    let r = cmd_results(&portal);
    assert_eq!(r.len(), 5);
    assert_eq!(r[0], json!({ "id": "u1", "ok": false, "error": "unknown_command" }));
    assert_eq!(r[1], json!({ "ok": false, "error": "unknown_command" }), "ohne id bleibt id weg");
    assert_eq!(r[2], json!({ "ok": false, "error": "unknown_command" }));
    assert_eq!(r[4], json!({ "id": "u2", "ok": false, "error": "unknown_command" }));
    assert_eq!(lock(&portal.results).last().expect("res").1["applianceId"], json!(APPLIANCE_ID));
    assert!(loop_calls().is_empty(), "unbekannte Typen laufen nie gegen die eigene Schnittstelle");

    // ── B. Ohne Freigabe im Portal: keine Kommandos ──
    let n = lock(&portal.results).len();
    queue(json!({ "ok": true, "approved": false, "commands": [{ "id": "b1", "type": "close_tunnel" }] }));
    let out = poller.poll_once(&ctx).await;
    assert_eq!(out, json!({ "ok": true, "approved": false, "executed": 0 }));
    assert_eq!(lock(&portal.results).len(), n, "keine Quittung");
    assert!(loop_calls().is_empty());

    // ── C. Ohne Lizenz: nur Lizenz einspielen und Tunnel schließen ──
    queue(json!({ "ok": true, "commands": [
        { "id": "c1", "type": "open_tunnel", "args": { "ttlMin": 5 } },
        { "id": "c2", "type": "updates_check" },
        { "id": "c3", "type": "close_tunnel" },
        { "id": "c4", "type": "license_activate", "args": { "key": 123 } },
    ] }));
    poller.poll_once(&ctx).await;
    let r = cmd_results(&portal);
    assert_eq!(r[0], json!({ "id": "c1", "ok": false, "status": 403, "result": { "ok": false, "error": "license_required" } }));
    assert_eq!(r[1], json!({ "id": "c2", "ok": false, "status": 403, "result": { "ok": false, "error": "license_required" } }));
    assert_eq!(r[2]["ok"], json!(true), "close_tunnel geht immer: {}", r[2]);
    // Tunnel-Antwort nur als feste Codes: kein `path`, kein `uiToken`.
    assert_eq!(r[2]["result"], json!({ "ok": true, "alreadyClosed": true }));
    assert_eq!(r[3]["ok"], json!(true), "license_activate geht immer");
    assert_eq!(r[3]["result"], json!({ "ok": true, "state": { "list": [{ "a": 2 }] } }), "uiToken überall entfernt");
    let calls = loop_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].method.as_str(), calls[0].path.as_str()), ("POST", "/api/support/tunnel/close"));
    assert_eq!(calls[0].body, json!({}));
    assert_eq!(calls[1].path, "/api/license/activate");
    assert_eq!(calls[1].body, json!({ "key": "123" }), "String(args.key)");
    for c in &calls {
        assert_eq!(c.auth, format!("Bearer {API_TOKEN}"));
        assert_eq!(c.host, "dvhub.test", "erster nicht leerer Eintrag aus allowedHosts");
        assert_eq!(c.legal_gate, None, "x-confirm-legal-gate setzt die Anlage nie");
    }
    lock(&own_st.calls).clear();

    // ── D. Fernsupport-Berechtigung, aber kein Tunnel ohne Kunden-Freigabe ──
    lic.support.store(true, Ordering::SeqCst);
    queue(json!({ "ok": true, "commands": [
        { "id": "d1", "type": "open_tunnel" },
        { "id": "d2", "type": "updates_check" },
    ] }));
    poller.poll_once(&ctx).await;
    let r = cmd_results(&portal);
    assert_eq!(r[0], json!({ "id": "d1", "ok": false, "status": 403, "result": { "ok": false, "error": "tunnel_not_permitted" } }));
    assert_eq!(r[1]["id"], json!("d2"));
    assert_eq!(r[1]["ok"], json!(false), "Antwort der eigenen Route ok:false → ok:false");
    assert_eq!(r[1]["status"], json!(200));
    assert_eq!(r[1]["result"], json!({ "ok": false, "error": "nope" }));
    let calls = loop_calls();
    assert_eq!(calls.len(), 1, "open_tunnel wurde nicht ausgeführt");
    assert_eq!((calls[0].method.as_str(), calls[0].path.as_str()), ("GET", "/api/admin/update/check"));
    lock(&own_st.calls).clear();

    // ── E. Mit Freigabe: open_tunnel, ttlMin wie `Number(x) || 60` ──
    let (st, v) = post("/api/installer/settings", json!({ "allowTunnel": true, "uiToken": "egal" })).await;
    assert_eq!(st, 200, "settings: {v}");
    queue(json!({ "ok": true, "commands": [
        { "id": "e1", "type": "open_tunnel", "args": { "ttlMin": "abc" } },
        { "id": "e2", "type": "open_tunnel", "args": { "ttlMin": "15" } },
        { "id": "e3", "type": "open_tunnel", "args": { "shellPort": 22, "webPort": 49001 } },
        { "id": "e4", "type": "open_tunnel", "args": { "shellPort": 49001, "webPort": 49002 } },
    ] }));
    poller.poll_once(&ctx).await;
    let r = cmd_results(&portal);
    assert_eq!(r[0]["result"], json!({ "ok": true, "open": true, "expiresAt": 4_000_000_000_000_i64 }), "feste Codes, ohne uiToken/secret");
    assert_eq!(r[1]["ok"], json!(true));
    assert_eq!(r[2], json!({ "id": "e3", "ok": false, "status": 400, "result": { "ok": false, "error": "invalid_ports" } }));
    // Gültige Ports, aber kein Tunnel-Dienst zum Übernehmen: ports_not_saved, nichts geöffnet.
    assert_eq!(r[3], json!({ "id": "e4", "ok": false, "status": 400, "result": { "ok": false, "error": "ports_not_saved" } }));
    let calls = loop_calls();
    assert_eq!(calls.len(), 2, "nur e1 und e2 laufen");
    assert_eq!(calls[0].body, json!({ "ttlMin": 60 }), "Number('abc') || 60");
    assert_eq!(calls[1].body, json!({ "ttlMin": 15 }));
    lock(&own_st.calls).clear();

    // ── F. Takt: erster Poll nach min(15 s, Takt), dann im Takt, Ende per Shutdown ──
    let before = lock(&portal.polls).len();
    let lp = tokio::spawn(run_loop(ctx.clone(), poller.clone(), std::time::Duration::from_millis(80)));
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    ctx.shutdown.trigger();
    tokio::time::timeout(std::time::Duration::from_secs(5), lp).await.expect("Schleife endet").expect("join");
    assert!(lock(&portal.polls).len() >= before + 3, "Takt pollt wiederholt ({} → {})", before, lock(&portal.polls).len());

    // ── G. Portal lehnt ab (410): Kopplung gilt als tot, keine weiteren Polls ──
    lock(&portal.poll_replies).push_back((410, json!({ "ok": false, "error": "pairing_declined" })));
    let out = poller.poll_once(&ctx).await;
    assert_eq!(out, json!({ "ok": false, "revoked": true }));
    let n = lock(&portal.polls).len();
    assert_eq!(poller.poll_once(&ctx).await, json!({ "skipped": true, "reason": "revoked" }));
    assert_eq!(lock(&portal.polls).len(), n);

    // ── H. Portal-Zugang aus: nichts ──
    let (st, _) = post("/api/installer/settings", json!({ "enabled": false, "uiToken": "egal" })).await;
    assert_eq!(st, 200);
    assert_eq!(poller.poll_once(&ctx).await, json!({ "skipped": true, "reason": "disabled" }));

    let ev: Vec<String> = ctx.events.recent(400).iter().map(|e| e.event.clone()).collect();
    for want in ["installer_portal_command_denied", "installer_portal_command_executed", "installer_portal_poll_revoked"] {
        assert!(ev.iter().any(|e| e == want), "Ereignis {want} fehlt (aktuell: {ev:?})");
    }
}
