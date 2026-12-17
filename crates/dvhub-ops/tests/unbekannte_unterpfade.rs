//! Unbekannte Unterpfade und falsche Methoden unter `/api/ortsnetz/*` und `/api/datenspende/*` wie Node @84694cce
//! (`routes-api.js:5580/5626` und `:5775/5900`): `startsWith`-Zweig, ohne Dienst 503 `*_unavailable`, sonst 404 JSON
//! `{ ok: false, error: 'not_found' }` (nie ein Text ohne JSON).

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::datenspende::{self as ds, Datenspende};
use dvhub_ops::datenspende_client::{DsClient, DsRequest, DsTransport};
use dvhub_ops::notifications::{OutPost, Poster};
use dvhub_ops::ortsnetz::Ortsnetz;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

struct Stub;
#[async_trait]
impl DsTransport for Stub {
    async fn send(&self, _r: DsRequest) -> Result<(u16, String), String> {
        Err("ECONNREFUSED".into())
    }
}
struct Post;
#[async_trait]
impl Poster for Post {
    async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
        Err("leer".into())
    }
}

async fn call(t: &RouteTable, ctx: &Ctx, m: Method, path: &str) -> (StatusCode, String, Value) {
    let found = t.find(&m, path);
    let (def, _) = found.unwrap_or_else(|| panic!("keine Route für {m} {path}"));
    let mut req = http::Request::builder().method(m).uri(path).body(Body::empty()).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.expect("body");
    (s, ct, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn unbekannte_unterpfade_und_falsche_methoden_antworten_json() {
    let dir = std::env::temp_dir().join(format!("dvhub-s13-unterpfade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_724_000_000)),
        Paths::for_tests(&dir),
    );
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");
    let pfade = [
        (Method::GET, "/api/ortsnetz/unbekannt", "ortsnetz_unavailable"),
        (Method::GET, "/api/ortsnetz/settings", "ortsnetz_unavailable"),
        (Method::DELETE, "/api/ortsnetz/status", "ortsnetz_unavailable"),
        (Method::GET, "/api/datenspende/unbekannt", "datenspende_unavailable"),
        (Method::GET, "/api/datenspende/link", "datenspende_unavailable"),
        (Method::PUT, "/api/datenspende/status", "datenspende_unavailable"),
    ];
    // Ohne Dienst: 503.
    ds::install_global(None);
    for (m, p, e) in &pfade {
        let (s, ct, b) = call(&t, &ctx, m.clone(), p).await;
        assert_eq!((s, b["error"].clone(), b["ok"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!(e), json!(false)), "{m} {p}");
        assert!(ct.contains("json"), "{m} {p}: {ct}");
    }
    // Mit Dienst: 404 not_found als JSON.
    ds::install_global(Some(Datenspende::with_client(
        ctx.clone(),
        DsClient::new("http://127.0.0.1:31699", Arc::new(Stub)),
        Box::new(|| 0.5),
        false,
    )));
    dvhub_ops::ortsnetz::install_global(Ortsnetz::new(ctx.clone(), Arc::new(Post)));
    for (m, p, _) in &pfade {
        let (s, ct, b) = call(&t, &ctx, m.clone(), p).await;
        assert_eq!((s, b), (StatusCode::NOT_FOUND, json!({ "ok": false, "error": "not_found" })), "{m} {p}");
        assert!(ct.contains("json"), "{m} {p}: {ct}");
    }
    // Die echten Routen bleiben unberührt.
    let (s, _, b) = call(&t, &ctx, Method::GET, "/api/ortsnetz/status").await;
    assert_eq!((s, b["ok"].clone()), (StatusCode::OK, json!(true)));
    let (s, _, b) = call(&t, &ctx, Method::GET, "/api/datenspende/status").await;
    assert_eq!((s, b["ok"].clone()), (StatusCode::OK, json!(true)));
    let _ = std::fs::remove_dir_all(&dir);
}
