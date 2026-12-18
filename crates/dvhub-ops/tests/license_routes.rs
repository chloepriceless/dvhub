//! `/api/license/*` wie Node (`test/license-routes.test.js`): Statuscodes 200/400/422/503, Schlüssel nie im Klartext.

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::license::{LicenseHttp, LicenseOptions, LicenseService, TransportError};
use dvhub_ops::notifications::{OutPost, Poster};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Http(Mutex<VecDeque<(u16, Value)>>, Mutex<Vec<String>>);
#[async_trait]
impl LicenseHttp for Http {
    async fn post(&self, url: &str, _ct: &str, _b: String, _nr: bool) -> Result<(u16, String), TransportError> {
        self.1.lock().expect("l").push(url.to_string());
        match self.0.lock().expect("l").pop_front() {
            Some((s, b)) => Ok((s, b.to_string())),
            None => Err(TransportError { message: "fetch failed".into(), retryable: false }),
        }
    }
}
struct NoPost;
#[async_trait]
impl Poster for NoPost {
    async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
        Err("nein".into())
    }
}

async fn call(t: &RouteTable, ctx: &Ctx, m: Method, path: &str, body: &str) -> (StatusCode, Value) {
    let (def, _) = t.find(&m, path).expect("Route");
    let mut req = http::Request::builder().method(m.clone()).uri(path).body(Body::from(body.to_string())).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.expect("body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn lizenz_routen_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-licr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    let cfg = json!({ "licensing": { "keygenAccount": "acct" } });
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests(&dir));
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");

    // Ohne Dienst: 503 statt Absturz.
    let (s, b) = call(&t, &ctx, Method::GET, "/api/license/state", "").await;
    assert_eq!((s, b["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("license_service_unavailable")));

    let http = Arc::new(Http::default());
    let opts = LicenseOptions {
        account_public_key: None,
        activation_proxy_url: "https://proxy.test/x".into(),
        keygen_base: "https://license.test".into(),
        retry_delay: Duration::ZERO,
        base_dir: dir.clone(),
    };
    let svc = LicenseService::new(ctx.clone(), http.clone(), Arc::new(NoPost), opts);
    svc.load_state_from_disk();
    dvhub_ops::license::install_global(svc.clone());

    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate", "{kaputt").await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "invalid_json" })));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate", r#"{"key":"   "}"#).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "empty_key" })));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate", r#"{"key":42}"#).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("empty_key")));

    // NOT_FOUND → 422.
    http.0.lock().expect("l").push_back((200, json!({ "meta": { "valid": false, "code": "NOT_FOUND" } })));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate", r#"{"key":"DVHB-AAAA-BBBB-CCCC"}"#).await;
    assert_eq!((s, b), (StatusCode::UNPROCESSABLE_ENTITY, json!({ "ok": false, "status": "invalid", "code": "NOT_FOUND" })));
    assert_eq!(http.1.lock().expect("l")[0], "https://license.test/v1/accounts/acct/licenses/actions/validate-key");

    // Server weg → 503.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate", r#"{"key":"DVHB-AAAA-BBBB-CCCC"}"#).await;
    assert_eq!((s, b), (StatusCode::SERVICE_UNAVAILABLE, json!({ "ok": false, "error": "server_error" })));

    // VALID → 200; Bindung scheitert ohne appliance-id (Ergebnis reist mit).
    http.0
        .lock()
        .expect("l")
        .push_back((200, json!({ "meta": { "valid": true, "code": "VALID" }, "data": { "id": "lic-1", "attributes": {} } })));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate", r#"{"key":" DVHB-AAAA-BBBB-CCCC "}"#).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["nodeLock"], json!({ "ok": false, "error": "no_appliance_id", "reason": null }));

    // state: Schlüssel nie im Klartext, nur die letzten 4 Zeichen.
    let (s, b) = call(&t, &ctx, Method::GET, "/api/license/state", "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (b["status"].clone(), b["license_key"].clone(), b["key_fingerprint"].clone()),
        (json!("active"), Value::Null, json!("CCCC"))
    );
    assert!(!b.to_string().contains("DVHB-AAAA"), "Klartext-Schlüssel in /state");
    let disk = std::fs::read_to_string(dir.join("license_state.json")).expect("datei");
    assert!(disk.contains("DVHB-AAAA-BBBB-CCCC"), "Datei hält den Schlüssel (für Revalidate)");

    // activate-node-lock: ohne appliance-id → 422.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate-node-lock", "").await;
    assert_eq!((s, b["error"].clone()), (StatusCode::UNPROCESSABLE_ENTITY, json!("no_appliance_id")));
    // Mit appliance-id, aber ohne Kontoschlüssel (nur Tests) → 422 wie Node, kein Aufruf am Proxy.
    std::fs::write(dir.join("appliance-id"), "box-a").expect("aid");
    let before = http.1.lock().expect("l").len();
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/activate-node-lock", "").await;
    assert_eq!((s, b["error"].clone()), (StatusCode::UNPROCESSABLE_ENTITY, json!("no_account_public_key")));
    assert_eq!(http.1.lock().expect("l").len(), before);

    // remove → none; revalidate danach → 503 no_license_active.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/remove", "").await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "status": "none" })));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/license/revalidate", "").await;
    assert_eq!((s, b), (StatusCode::SERVICE_UNAVAILABLE, json!({ "ok": false, "error": "no_license_active" })));
    let _ = std::fs::remove_dir_all(&dir);
}
