//! Benachrichtigungs-Routen wie Node (`test/notification-providers-*-route.test.js`, `notification-routes.test.js`):
//! Schwärzung, `***`-Übernahme, ntfy-Token nur für denselben Server, Ziel-Prüfung, Raten-Bremse, Test-Sendung.

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::notifications::{OutPost, Poster};
use dvhub_ops::web::ConfigWriter;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

/// Routen-Tabelle + Kontext; die Auth-Kette prüft `dvhub-api` (`dvhub-api/tests/auth_matrix.rs`), hier nur die Handler.
struct App(RouteTable, Ctx);

/// Speichert in den Kontext (wie `dvhub-api` ohne Datei).
struct MemWriter {
    saved: Mutex<Vec<Value>>,
    fail: bool,
}
#[async_trait]
impl ConfigWriter for MemWriter {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        if self.fail {
            return Err("disk full".into());
        }
        self.saved.lock().expect("l").push(next.clone());
        let mut l = dvhub_core::empty_config("/x/config.json");
        l.raw_config = next.clone();
        l.effective_config = next;
        ctx.config.publish(l);
        Ok(json!({ "ok": true }))
    }
}

#[derive(Default)]
struct FakePoster {
    sent: Mutex<Vec<OutPost>>,
}
#[async_trait]
impl Poster for FakePoster {
    async fn post(&self, p: OutPost) -> Result<(u16, String), String> {
        self.sent.lock().expect("l").push(p.clone());
        if p.url.contains("telegram") {
            return Ok((200, r#"{"ok":false,"description":"chat not found"}"#.into()));
        }
        Ok((200, r#"{"status":1}"#.into()))
    }
}

fn setup(raw: Value) -> (App, Ctx) {
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.raw_config = raw.clone();
    c.effective_config = raw;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests("/x"));
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");
    (App(t, ctx.clone()), ctx)
}

async fn call(app: &App, m: Method, path: &str, body: Option<&str>) -> (StatusCode, Value) {
    call_as(app, m, path, body, Some("Bearer t")).await
}

async fn call_as(app: &App, m: Method, path: &str, body: Option<&str>, auth: Option<&str>) -> (StatusCode, Value) {
    let (def, _) = app.0.find(&m, path).expect("Route");
    let mut b = http::Request::builder().method(m.clone()).uri(path);
    if let Some(a) = auth {
        b = b.header("authorization", a);
    }
    let mut req = b.body(Body::from(body.unwrap_or("").to_string())).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("192.168.1.5:5000".parse().expect("a")));
    let r = def.handler.call(req, app.1.clone()).await;
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.expect("body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn anbieter_routen_wie_node() {
    let w = Arc::new(MemWriter { saved: Mutex::new(vec![]), fail: false });
    dvhub_ops::web::set_config_writer(w.clone());
    let poster = Arc::new(FakePoster::default());
    dvhub_ops::notification_routes::set_test_poster(Some(poster.clone()));
    let raw = json!({ "apiToken": "t", "notifications": { "providers": {
        "ntfy": { "enabled": true, "topicUrl": "https://ntfy.sh/a", "token": "geheim" },
        "telegram": { "enabled": false, "botToken": "bt", "chatId": "42" } } } });
    let (app, ctx) = setup(raw);

    // GET: Geheimnisse geschwärzt.
    let (s, b) = call(&app, Method::GET, "/api/notifications/providers/ntfy", None).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "enabled": true, "topicUrl": "https://ntfy.sh/a", "token": "***" })));
    let (_, b) = call(&app, Method::GET, "/api/notifications/providers/pushover", None).await;
    assert_eq!(b, json!({ "ok": true, "enabled": false, "appToken": "", "userKey": "" }));

    // POST: kaputter Körper, kein Objekt, interne Adresse.
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/ntfy", Some("{x")).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid json")));
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/ntfy", Some("5")).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("object required")));
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/ntfy", Some(r#"{"topicUrl":"http://127.0.0.1/x"}"#)).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid_topicurl")));

    // `***` behält den Token nur für denselben Server.
    let (s, _) = call(
        &app,
        Method::POST,
        "/api/notifications/providers/ntfy",
        Some(r#"{"enabled":true,"topicUrl":"https://ntfy.sh/b","token":"***"}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        ctx.config.current().raw_config["notifications"]["providers"]["ntfy"],
        json!({ "enabled": true, "topicUrl": "https://ntfy.sh/b", "token": "geheim" })
    );
    call(
        &app,
        Method::POST,
        "/api/notifications/providers/ntfy",
        Some(r#"{"enabled":true,"topicUrl":"https://evil.example/b","token":"***"}"#),
    )
    .await;
    assert_eq!(
        ctx.config.current().raw_config["notifications"]["providers"]["ntfy"],
        json!({ "enabled": true, "topicUrl": "https://evil.example/b" })
    );
    assert_eq!(ctx.config.current().raw_config["apiToken"], "t", "übrige Konfig bleibt");
    assert!(
        ctx.events
            .recent(50)
            .iter()
            .any(|e| e.event == "ntfy_provider_saved" && e.actor.as_ref().and_then(|a| a.ip.as_deref()) == Some("192.168.1.5"))
    );

    // Telegram: `***` behält gespeicherte Werte.
    call(&app, Method::POST, "/api/notifications/providers/telegram", Some(r#"{"enabled":1,"botToken":"***","chatId":"***"}"#)).await;
    assert_eq!(
        ctx.config.current().raw_config["notifications"]["providers"]["telegram"],
        json!({ "enabled": true, "botToken": "bt", "chatId": "42" })
    );

    // Test-Sendungen: fehlende Zugangsdaten, Ergebnis des Anbieters, 502 bei Fehler.
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/pushover/test", Some("{}")).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("missing_credentials")));
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/pushover/test", Some(r#"{"appToken":"a1","userKey":"u1"}"#)).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true })));
    let sent = poster.sent.lock().expect("l").last().cloned().expect("gesendet");
    assert_eq!(sent.url, "https://api.pushover.net/1/messages.json");
    let pb: Value = serde_json::from_slice(&sent.body).expect("json");
    assert_eq!(pb["message"], "Test-Nachricht von DVhub — 2026-12-08T12:00:00.000Z");
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/telegram/test", Some("{}")).await;
    assert_eq!((s, b), (StatusCode::BAD_GATEWAY, json!({ "ok": false, "error": "chat not found" })));
    // 5 je Minute je Anbieter + Token, dann 429.
    for _ in 0..4 {
        call(&app, Method::POST, "/api/notifications/providers/pushover/test", Some(r#"{"appToken":"a1","userKey":"u1"}"#)).await;
    }
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/pushover/test", Some(r#"{"appToken":"a1","userKey":"u1"}"#)).await;
    assert_eq!((s, b), (StatusCode::TOO_MANY_REQUESTS, json!({ "ok": false, "error": "rate_limited", "retry_after_s": 60 })));
    // ntfy-Test: gespeicherter Token geht nicht an einen fremden Server.
    call(&app, Method::POST, "/api/notifications/providers/ntfy", Some(r#"{"enabled":true,"topicUrl":"https://ntfy.sh/c","token":"neu"}"#))
        .await;
    let (s, _) =
        call(&app, Method::POST, "/api/notifications/providers/ntfy/test", Some(r#"{"topicUrl":"https://other.example/x"}"#)).await;
    assert_eq!(s, StatusCode::OK);
    let sent = poster.sent.lock().expect("l").last().cloned().expect("gesendet");
    assert!(sent.headers.iter().all(|(k, _)| k != "Authorization"), "{sent:?}");

    // Kombinierte Seite: Kuma in `monitoring`, Intervall geklemmt, alter Kuma-Anbieter weg.
    let (s, _) = call(
        &app,
        Method::POST,
        "/api/integrations/notification-providers",
        Some(r#"{"ntfy":{"enabled":false,"topicUrl":"https://ntfy.sh/c","token":"***"},"uptime-kuma":{"enabled":true,"pushUrl":"https://kuma.example/api/push/x","pushIntervalSec":5}}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, b) = call(&app, Method::GET, "/api/integrations/notification-providers", None).await;
    assert_eq!(
        b,
        json!({ "ok": true, "ntfy": { "enabled": false, "topicUrl": "https://ntfy.sh/c", "token": "***" },
                "uptime-kuma": { "enabled": true, "pushUrl": "https://kuma.example/api/push/x", "pushIntervalSec": 30 } })
    );

    // Uptime Kuma: nur https/extern beim Einschalten, Intervall geklemmt, Test-Puls mit Signatur-Kopf.
    let (s, b) =
        call(&app, Method::POST, "/api/integrations/uptime-kuma", Some(r#"{"enabled":true,"pushUrl":"http://kuma.example/x"}"#)).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid_url")));
    let (s, _) = call(
        &app,
        Method::POST,
        "/api/integrations/uptime-kuma",
        Some(r#"{"enabled":false,"pushUrl":"http://kuma.example/x","pushIntervalSec":900}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, b) = call(&app, Method::GET, "/api/integrations/uptime-kuma", None).await;
    assert_eq!(b, json!({ "ok": true, "enabled": false, "pushUrl": "http://kuma.example/x", "pushIntervalSec": 600 }));
    let (s, b) = call(&app, Method::POST, "/api/integrations/uptime-kuma/test", Some("{}")).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "invalid_url" })));
    let (s, b) =
        call(&app, Method::POST, "/api/integrations/uptime-kuma/test", Some(r#"{"pushUrl":" https://kuma.example/api/push/t "}"#)).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true })));
    let sent = poster.sent.lock().expect("l").last().cloned().expect("gesendet");
    assert_eq!(
        (sent.method, sent.url.as_str()),
        ("GET", "https://kuma.example/api/push/t?status=up&msg=DVhub%20Test%20%E2%80%94%202026-12-08T12%3A00%3A00.000Z&ping=")
    );
    assert_eq!(sent.headers[0], ("x-dvhub-signature".to_string(), "unsigned".to_string()));

    // Ohne (gültiges) Token zeigen alle drei Leserouten nur den Server; Speichern und Testen mit dem Platzhalter nehmen das Original.
    let (kuma, thema) = ("https://kuma.example/api/push/ATTRAPPE", "https://ntfy.sh/ATTRAPPE");
    let voll =
        json!({ "ntfy": { "enabled": true, "topicUrl": thema, "token": "neu" }, "uptime-kuma": { "enabled": true, "pushUrl": kuma } });
    call(&app, Method::POST, "/api/integrations/notification-providers", Some(&voll.to_string())).await;
    let stand = |ctx: &Ctx| {
        let c = ctx.config.current().raw_config.clone();
        let ntfy = &c["notifications"]["providers"]["ntfy"];
        (c["monitoring"]["pushUrl"].clone(), ntfy["topicUrl"].clone(), ntfy["token"].clone())
    };
    let soll = (json!(kuma), json!(thema), json!("neu"));
    assert_eq!(stand(&ctx), soll);
    for auth in [None, Some("Bearer falsch")] {
        for p in ["/api/notifications/providers/ntfy", "/api/integrations/uptime-kuma", "/api/integrations/notification-providers"] {
            let (_, b) = call_as(&app, Method::GET, p, None, auth).await;
            assert!(!b.to_string().contains("ATTRAPPE") && b.to_string().contains("/***"), "{p}: {b}");
            let (s, r) = call_as(&app, Method::POST, p, Some(&b.to_string()), auth).await;
            assert_eq!(s, StatusCode::OK, "{p}: {r}");
            assert_eq!(stand(&ctx), soll, "{p}: Zurückspeichern behält das Original");
        }
    }
    for (p, body, ziel) in [
        ("/api/notifications/providers/ntfy/test", r#"{"topicUrl":"https://ntfy.sh/***","token":"***"}"#, thema),
        ("/api/integrations/uptime-kuma/test", r#"{"pushUrl":"https://kuma.example/***"}"#, kuma),
    ] {
        let (s, r) = call_as(&app, Method::POST, p, Some(body), None).await;
        assert_eq!(s, StatusCode::OK, "{p}: {r}");
        assert!(poster.sent.lock().expect("l").last().expect("gesendet").url.starts_with(ziel), "{p}");
    }
    // Platzhalter eines anderen Servers ist keine Adresse.
    for (p, body, code) in [
        ("/api/notifications/providers/ntfy", r#"{"enabled":true,"topicUrl":"https://anders.example/***"}"#, "invalid_topicurl"),
        ("/api/integrations/uptime-kuma", r#"{"enabled":true,"pushUrl":"https://anders.example/***"}"#, "invalid_url"),
    ] {
        let (s, r) = call_as(&app, Method::POST, p, Some(body), None).await;
        assert_eq!((s, &r["error"]), (StatusCode::BAD_REQUEST, &json!(code)), "{p}");
    }
    assert_eq!(stand(&ctx), soll);

    // Speichern scheitert → 500 „save failed“.
    dvhub_ops::web::set_config_writer(Arc::new(MemWriter { saved: Mutex::new(vec![]), fail: true }));
    let (s, b) = call(&app, Method::POST, "/api/notifications/providers/pushover", Some(r#"{"enabled":true}"#)).await;
    assert_eq!((s, b), (StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "error": "save failed" })));
    assert!(ctx.events.recent(80).iter().any(|e| e.event == "pushover_provider_save_error"));
    drop(w);
}
