//! Installateur-Routen bei ausgeschaltetem Portal und falscher Methode (Node `handleInstallerRequest` @84694cce,
//! `routes-api.js` 3120–3375): Portal aus → 503 `installer_portal_disabled` (auch auf nicht vorhandenen Pfaden und falschen
//! Methoden), Portal an → 401 ohne Sitzung bzw. 405 auf Kundenrouten.

use dvhub_core::http::{LoopbackOnly, RouteTable};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;

async fn rig(enabled: bool, tag: &str) -> (String, reqwest::Client) {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instdis-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    let cfg = json!({ "installerPortal": { "enabled": enabled } });
    std::fs::write(dir.join("config.json"), cfg.to_string()).expect("config");
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_735_689_600_000)), Paths::for_tests(&dir));
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx, axum::Router::new());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = l.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(l, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    (format!("http://{addr}"), reqwest::Client::new())
}

async fn call(b: &(String, reqwest::Client), m: Method, path: &str) -> (u16, Value) {
    let r = b.1.request(m, format!("{}{}", b.0, path)).send().await.expect("Antwort");
    (r.status().as_u16(), r.json::<Value>().await.unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_aus_503_auch_bei_falscher_methode_und_unbekanntem_pfad() {
    let b = rig(false, "aus").await;
    let want = json!({ "ok": false, "error": "installer_portal_disabled" });
    for (m, p) in [
        (Method::GET, "/api/installer/register"),
        (Method::GET, "/api/installer/login"),
        (Method::GET, "/api/installer/login/challenge"),
        (Method::GET, "/api/installer/confirm"),
        (Method::GET, "/api/installer/revoke"),
        (Method::GET, "/api/installer/client/pair"),
        (Method::GET, "/api/installer/client/disconnect"),
        (Method::POST, "/api/installer/list"),
        (Method::POST, "/api/installer/client/status"),
        (Method::GET, "/api/installer/gibt-es-nicht"),
        (Method::DELETE, "/api/installer/info"),
        (Method::GET, "/api/installer"),
    ] {
        assert_eq!(call(&b, m.clone(), p).await, (503, want.clone()), "{m} {p}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_an_405_auf_kundenrouten_401_ohne_sitzung() {
    let b = rig(true, "an").await;
    assert_eq!(call(&b, Method::GET, "/api/installer/confirm").await, (405, json!({ "ok": false, "error": "method_not_allowed" })));
    assert_eq!(call(&b, Method::POST, "/api/installer/list").await.0, 405);
    let (st, v) = call(&b, Method::GET, "/api/installer/gibt-es-nicht").await;
    assert_eq!((st, v["error"].as_str()), (401, Some("installer_session_invalid")));
    let (st, v) = call(&b, Method::GET, "/api/installer/register").await;
    assert_eq!((st, v["error"].as_str()), (401, Some("installer_session_invalid")));
}
