//! Versuchsbegrenzung des Installateur-Portals (Node `checkRateLimit` am Anfang von `handleInstallerRequest`,
//! routes-api.js:1947 und :3123 @84694cce): 120 Aufrufe je Minute und Client von außen, 600 aus dem Heimnetz,
//! IPv6 je /64 zusammengefasst, Antwort `429 {"error":"Too many requests"}` mit `Retry-After: 60`.
//! Alles gegen einen Server auf 127.0.0.1; den Absender liefert `X-Forwarded-For` über den vertrauten Proxy 127.0.0.1.

use dvhub_core::http::{LoopbackOnly, RouteTable};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use serde_json::json;
use std::sync::Arc;

fn test_ctx(dir: &std::path::Path) -> Ctx {
    let cfg = json!({
        "apiToken": "secret-token",
        "trustProxy": true,
        "trustedProxyIps": ["127.0.0.1"],
        "installerPortal": { "enabled": true },
    });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    Ctx::for_tests(l, Arc::new(FakeClock::new(1_735_689_600_000)), Paths::for_tests(dir))
}

struct Rig {
    base: String,
    http: reqwest::Client,
}

/// `GET /api/installer/info` ohne Sitzung (401), als Absender `from` (leer = direkt von 127.0.0.1).
async fn hit(rig: &Rig, from: &str) -> reqwest::Response {
    let mut r = rig.http.get(format!("{}/api/installer/info", rig.base));
    if !from.is_empty() {
        r = r.header("x-forwarded-for", from);
    }
    r.send().await.expect("Antwort")
}

async fn burst(rig: &Rig, from: &str, n: usize) {
    for i in 0..n {
        let r = hit(rig, from).await;
        assert_ne!(r.status().as_u16(), 429, "Aufruf {} von {from} darf noch nicht begrenzt werden", i + 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn versuchsbegrenzung_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    let ctx = test_ctx(&dir);
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    let rig = Rig { base: format!("http://{addr}"), http: reqwest::Client::new() };

    // Von außen: 120 je Minute, der 121. wird begrenzt.
    burst(&rig, "203.0.113.5", 120).await;
    let r = hit(&rig, "203.0.113.5").await;
    assert_eq!(r.status().as_u16(), 429, "121. Aufruf von außen");
    assert_eq!(r.headers().get("retry-after").and_then(|v| v.to_str().ok()), Some("60"));
    assert_eq!(r.headers().get("content-type").and_then(|v| v.to_str().ok()), Some("application/json"), "ohne charset wie Node");
    assert_eq!(r.headers().get("x-content-type-options").and_then(|v| v.to_str().ok()), Some("nosniff"), "Sicherheitskopf");
    let v: serde_json::Value = r.json().await.expect("JSON");
    assert_eq!(v, json!({ "error": "Too many requests" }));
    // Ein anderer Absender ist nicht betroffen.
    assert_ne!(hit(&rig, "203.0.113.6").await.status().as_u16(), 429, "anderer Absender");

    // IPv6 zählt je /64: zwei Adressen desselben Präfixes teilen den Eimer.
    burst(&rig, "2001:db8:1:2::1", 60).await;
    burst(&rig, "2001:db8:1:2:ffff::7", 60).await;
    assert_eq!(hit(&rig, "2001:db8:1:2::1").await.status().as_u16(), 429, "gleiches /64");
    assert_ne!(hit(&rig, "2001:db8:1:3::1").await.status().as_u16(), 429, "anderes /64 bleibt frei");

    // Heimnetz: 600 je Minute.
    burst(&rig, "192.168.1.5", 600).await;
    assert_eq!(hit(&rig, "192.168.1.5").await.status().as_u16(), 429, "601. Aufruf aus dem Heimnetz");

    // Die Box selbst (direkt von 127.0.0.1, ohne Weiterleitung) zählt als Heimnetz.
    burst(&rig, "", 600).await;
    assert_eq!(hit(&rig, "").await.status().as_u16(), 429, "601. Aufruf von Loopback");

    // Die Begrenzung gilt auf jeder Installateur-Route (Anmeldung, Kundenrouten, Delegierungen).
    for (m, p) in [
        (reqwest::Method::POST, "/api/installer/register"),
        (reqwest::Method::POST, "/api/installer/login/challenge"),
        (reqwest::Method::GET, "/api/installer/list"),
        (reqwest::Method::GET, "/api/installer/settings"),
        (reqwest::Method::GET, "/api/installer/client/status"),
        (reqwest::Method::GET, "/api/installer/status"),
    ] {
        let r = rig.http.request(m, format!("{}{p}", rig.base)).header("x-forwarded-for", "203.0.113.5").send().await.expect("Antwort");
        assert_eq!(r.status().as_u16(), 429, "{p} ist begrenzt");
    }
}
