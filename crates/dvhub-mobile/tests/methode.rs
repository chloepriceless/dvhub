//! Node `routes-api.js:5521`: alles unter `/api/mobile-link/` außer `GET /status` (und den eigenen GET-Pfaden davor) ist
//! nur per POST erlaubt, sonst 405 `{ok:false,error:"method_not_allowed"}` (vorher: Rust antwortete 404).

use dvhub_core::{Ctx, Paths, SystemClock};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn nicht_post_auf_kopplungspfad_ist_405_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p17-methode-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let cfg = json!({ "mobileLink": { "enabled": false } });
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let ctx = Ctx::for_tests(lc, Arc::new(SystemClock), Paths::for_tests(&dir));
    let routes = dvhub_mobile::routes(&ctx);
    for (m, p) in [
        ("GET", "/api/mobile-link/pair/start"),
        ("DELETE", "/api/mobile-link/devices/remove"),
        ("PUT", "/api/mobile-link/settings"),
        ("GET", "/api/mobile-link/unbekannt"),
    ] {
        let method = http::Method::from_bytes(m.as_bytes()).expect("m");
        let Some(r) = routes
            .iter()
            .find(|r| r.meta.method == method && r.meta.path.as_str() != "/api/mobile-link/status" && r.meta.path.matches(p).is_some())
        else {
            panic!("{m} {p}: keine Route (404 statt 405)");
        };
        let req = http::Request::builder().method(method).uri(p).body(axum::body::Body::empty()).expect("req");
        let res = r.handler.call(req, ctx.clone()).await;
        assert_eq!(res.status().as_u16(), 405, "{m} {p}");
        let b = axum::body::to_bytes(res.into_body(), 4096).await.expect("body");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&b).expect("json"), json!({ "ok": false, "error": "method_not_allowed" }));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
