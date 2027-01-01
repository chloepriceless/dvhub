//! Routen `/api/datenspende/*` wie Node @84694cce (`routes-api.js:5775–5900`): 503 ohne Dienst, Nonce/Bearer,
//! Fern-Support darf nicht einwilligen, Fehlerabbildung der Einrichtung (502/401/400, Schritt, Geheimnisse
//! bereinigt), Einstellungen (Prüfung, nur Ausschalten ohne Nonce, 409 ohne Verknüpfung, Quellen zusammengeführt),
//! Nachversand, Trennen.

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::datenspende::{self as ds, Datenspende};
use dvhub_ops::datenspende_client::{DsClient, DsRequest, DsTransport};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Stub(Mutex<VecDeque<Result<(u16, String), String>>>, Mutex<Vec<DsRequest>>);

#[async_trait]
impl DsTransport for Stub {
    async fn send(&self, r: DsRequest) -> Result<(u16, String), String> {
        self.1.lock().expect("l").push(r);
        self.0.lock().expect("l").pop_front().unwrap_or_else(|| Err("ECONNREFUSED".into()))
    }
}

fn set_cfg(ctx: &Ctx, cfg: &Value) {
    let mut l = (*ctx.config.current()).clone();
    l.raw_config = cfg.clone();
    l.effective_config = cfg.clone();
    ctx.config.publish(l);
}

async fn call(t: &RouteTable, ctx: &Ctx, m: Method, path: &str, body: &str, tunnel: bool) -> (StatusCode, Value) {
    let (def, _) = t.find(&m, path).expect("Route");
    let mut req = http::Request::builder().method(m.clone()).uri(path).body(Body::from(body.to_string())).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    if tunnel {
        req.extensions_mut().insert(dvhub_core::http::SupportTunnel);
    }
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), 1 << 22).await.expect("body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn last_event(ctx: &Ctx, name: &str) -> Option<(Value, Option<String>)> {
    ctx.events.recent(1000).iter().rev().find(|e| e.event == name).map(|e| (e.details.clone(), e.actor.as_ref().and_then(|a| a.ua.clone())))
}

#[tokio::test]
async fn routen_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-ds-r-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_724_000_000)),
        Paths::for_tests(&dir),
    );
    set_cfg(&ctx, &json!({ "apiToken": "geheim-token-123456", "datenspende": { "sources": { "pv": false } } }));
    dvhub_ops::web::set_config_writer(Arc::new(dvhub_ops::web::DirectConfigWriter));
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");
    ds::install_global(None);
    let (s, b) = call(&t, &ctx, Method::GET, "/api/datenspende/status", "", false).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("datenspende_unavailable")));

    let stub = Arc::new(Stub::default());
    let d = Datenspende::with_client(ctx.clone(), DsClient::new("http://127.0.0.1:31699", stub.clone()), Box::new(|| 0.5), false);
    ds::install_global(Some(d.clone()));
    let (s, b) = call(&t, &ctx, Method::GET, "/api/datenspende/status", "", false).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!((b["ok"].clone(), b["linked"].clone(), b["sources"]["pv"].clone()), (json!(true), json!(false), json!(false)));
    let tok = b["uiToken"].as_str().expect("token").to_string();

    // Fern-Support willigt nie ein, auch nicht mit Nonce.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/link", &format!(r#"{{"uiToken":"{tok}","consent":true}}"#), true).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("support_tunnel_consent_denied")));
    // Ohne Nonce: 403.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/link", r#"{"consent":true}"#, false).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("ui_token_required")));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/link", "{kaputt", false).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");

    // Ohne Einwilligung → 400 consent_required; Verbindungsfehler → 502 mit Schritt; Server spiegelt Passwort → bereinigt.
    let link = |body: &str| format!(r#"{{"uiToken":"{tok}",{body}}}"#);
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/link", &link(r#""username":"a","password":"example-pw""#), false).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("consent_required")));
    let tok = ctx.ports.ui_nonce.issue();
    let link = |body: &str| format!(r#"{{"uiToken":"{tok}",{body}}}"#);
    let (s, b) = call(
        &t,
        &ctx,
        Method::POST,
        "/api/datenspende/link",
        &link(r#""mode":"signin","username":"a","password":"example-pw","consent":true"#),
        false,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    assert_eq!(
        b,
        json!({ "ok": false, "error": "connection_error", "step": "sign-in", "stepLabel": "Anmelden", "detail": "Verbindungsfehler: ECONNREFUSED" })
    );
    let (log, _) = last_event(&ctx, "datenspende_link_failed").expect("log");
    assert_eq!(log["reason"], json!("ECONNREFUSED"));
    stub.0.lock().expect("l").push_back(Ok((401, r#"{"error":"invalid_credentials","message":"example-pw falsch"}"#.into())));
    let tok = ctx.ports.ui_nonce.issue();
    let body = format!(r#"{{"uiToken":"{tok}","mode":"signin","username":"a","password":"example-pw","consent":true}}"#);
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/link", &body, false).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!((b["error"].clone(), b["detail"].clone()), (json!("invalid_credentials"), json!("401 invalid_credentials: *** falsch")));
    let (log, _) = last_event(&ctx, "datenspende_link_failed").expect("log");
    assert_eq!((log["status"].clone(), log["serverMessage"].clone()), (json!(401), json!("*** falsch")));
    assert!(!log.to_string().contains("example-pw"), "Passwort nie im Protokoll");

    // Einstellungen: Prüfungen.
    let (tr, cr) = (&t, &ctx);
    let post = move |b: String| async move { call(tr, cr, Method::POST, "/api/datenspende/settings", &b, false).await };
    let bearer_less = |x: &str| x.to_string();
    for (body, err) in [
        (r#"{"enabled":"ja"}"#, "enabled_must_be_boolean"),
        (r#"{"intervalSec":4}"#, "intervalSec_5_bis_300"),
        (r#"{"intervalSec":10.5}"#, "intervalSec_5_bis_300"),
        (r#"{"clientType":"dvhub"}"#, "clientType_ungueltig"),
        (r#"{"sources":5}"#, "sources_ungueltig"),
        (r#"{"sources":{"pv":"ja"}}"#, "source_ungueltig:pv"),
        (r#"{"sources":{"foo":true}}"#, "source_ungueltig:foo"),
        (r#"{"sources":["x"]}"#, "source_ungueltig:0"),
        (r#"{}"#, "nichts_zu_aendern"),
    ] {
        let (s, b) = post(bearer_less(body)).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!(err)), "{body}");
    }
    // Nur Ausschalten geht ohne Nonce (und über den Tunnel), Rest braucht Nonce; Einschalten ohne Verknüpfung → 409.
    let (s, _) = post(r#"{"enabled":false}"#.into()).await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/settings", r#"{"enabled":false}"#, true).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = post(r#"{"intervalSec":30}"#.into()).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("ui_token_required")));
    let tok = ctx.ports.ui_nonce.issue();
    let (s, b) =
        call(&t, &ctx, Method::POST, "/api/datenspende/settings", &format!(r#"{{"uiToken":"{tok}","intervalSec":30}}"#), true).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("support_tunnel_consent_denied")));
    let tok = ctx.ports.ui_nonce.issue();
    let (s, b) = post(format!(r#"{{"uiToken":"{tok}","enabled":true}}"#)).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::CONFLICT, json!("nicht_verknuepft")));
    let tok = ctx.ports.ui_nonce.issue();
    let (s, b) = post(format!(r#"{{"uiToken":"{tok}","intervalSec":"30","sources":{{"gridVoltage":true}},"clientType":"shelly"}}"#)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        ctx.config.current().raw_config["datenspende"],
        json!({ "sources": { "pv": false, "gridVoltage": true }, "enabled": false, "intervalSec": 30, "clientType": "shelly" })
    );
    assert_eq!(
        (b["intervalSec"].clone(), b["clientType"].clone(), b["sources"]["gridVoltage"].clone()),
        (json!(30), json!("shelly"), json!(true))
    );

    // Nachversand: falsche Aktion, Stop ohne Nonce, Start ohne Verknüpfung → 409.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/backfill", r#"{"action":"x"}"#, false).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("action_start_oder_stop")));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/backfill", r#"{"action":"stop"}"#, false).await;
    assert_eq!((s, b["ok"].clone()), (StatusCode::OK, json!(true)));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/backfill", r#"{"action":"start"}"#, false).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("ui_token_required")));
    let tok = ctx.ports.ui_nonce.issue();
    let (s, b) =
        call(&t, &ctx, Method::POST, "/api/datenspende/backfill", &format!(r#"{{"uiToken":"{tok}","action":"start"}}"#), false).await;
    assert_eq!((s, b["error"].clone(), b["detail"].clone()), (StatusCode::CONFLICT, json!("not_linked"), json!("Nicht verknüpft")));

    // Verknüpfen per API-Key → Spende an, Protokoll mit Akteur.
    stub.0.lock().expect("l").push_back(Ok((200, r#"{"clientId":"c-9"}"#.into())));
    let tok = ctx.ports.ui_nonce.issue();
    let (s, b) = call(
        &t,
        &ctx,
        Method::POST,
        "/api/datenspende/link",
        &format!(r#"{{"uiToken":"{tok}","mode":"apikey","apiKey":"KEY-0123456789abcdef","consent":true}}"#),
        false,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((b["linked"].clone(), b["enabled"].clone(), b["clientId"].clone()), (json!(true), json!(true), json!("c-9")));
    assert_eq!(ctx.config.current().raw_config["datenspende"]["enabled"], json!(true));
    let (log, _) = last_event(&ctx, "datenspende_setting_changed").expect("log");
    assert_eq!(log, json!({ "enabled": true, "via": "link" }));
    assert!(!b.to_string().contains("KEY-0123456789abcdef"), "API-Key nie in der Antwort");

    // Trennen braucht Nonce, schaltet aus, löscht den Zugang.
    let (s, _) = call(&t, &ctx, Method::POST, "/api/datenspende/unlink", "{}", false).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let tok = ctx.ports.ui_nonce.issue();
    let (s, b) = call(&t, &ctx, Method::POST, "/api/datenspende/unlink", &format!(r#"{{"uiToken":"{tok}"}}"#), true).await;
    assert_eq!((s, b["linked"].clone(), b["enabled"].clone()), (StatusCode::OK, json!(false), json!(false)));
    // Den Zugang löscht der Schreiber im Hintergrund.
    let t = std::time::Instant::now();
    while dir.join(ds::SIDECAR_NAME).exists() && t.elapsed() < std::time::Duration::from_secs(20) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!dir.join(ds::SIDECAR_NAME).exists());
    let (_, ua) = last_event(&ctx, "datenspende_setting_changed").expect("log");
    assert!(ua.unwrap_or_default().starts_with("Support-Tunnel | "), "Akteur über den Tunnel markiert");
    let _ = std::fs::remove_dir_all(&dir);
}
