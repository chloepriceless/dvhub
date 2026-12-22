//! Befunde V-API1/V-API2: gleichzeitiges Speichern und Bestätigung gegen den normalisierten Stand.

//! Konfig- und Einrichtungs-Routen über die ganze Kette (Auth + Hülle) an einer echten config.json im Temp-Ordner.
//! Erwartungen aus `routes/config-routes.js`/`routes-api.js` @84694cce abgelesen.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p15-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("tmp");
    d
}

fn setup(dir: &std::path::Path, cfg: Value) -> (Ctx, axum::Router) {
    let p = dir.join("config.json");
    // Herstellerprofil wie auf der Box, sonst gilt die Config als ungültig (Einrichtung bliebe offen).
    let her = dir.join("hersteller");
    std::fs::create_dir_all(&her).expect("hersteller");
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, her.join("victron.json")).expect("victron.json");
    if !cfg.is_null() {
        std::fs::write(&p, cfg.to_string()).expect("config");
    }
    let loaded = dvhub_config::load_config_file(&p).expect("laden");
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(0)), Paths::for_tests(dir));
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
    let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
    (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, http::HeaderMap, Value) {
    let mut b = http::Request::builder().method(method).uri(uri).header("host", "127.0.0.1:8080");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let mut req = b.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    let (p, b) = r.into_parts();
    let bytes = b.collect().await.expect("body").to_bytes();
    (p.status, p.headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";

/// Befund V-API1 (P0): Abschalten des Netzladens und ein gleichzeitiges Speichern der VRM-Einstellungen. Das zweite
/// Speichern las den alten Stand und schrieb die Freigabe ohne Bestätigung zurück.
#[tokio::test]
async fn paralleles_speichern_verliert_keine_aenderung() {
    let dir = tmp("parallel");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "optimizer": { "allowGridCharge": true } }));
    for runde in 0..10 {
        // Zurück auf „an“, dann gleichzeitig: abschalten + andere Einstellung.
        let (s, _, b) = call(
            &app,
            Method::POST,
            "/api/config",
            Some(json!({ "config": { "optimizer": { "allowGridCharge": true } } })),
            &[("x-confirm-legal-gate", "true")],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let aus = call(&app, Method::POST, "/api/config", Some(json!({ "config": { "optimizer": { "allowGridCharge": false } } })), &[]);
        let vrm = call(
            &app,
            Method::POST,
            "/api/integrations/vrm",
            Some(json!({ "enabled": true, "vrmPortalId": format!("p{runde}"), "vrmToken": "t" })),
            &[],
        );
        let ((s1, _, b1), (s2, _, b2)) = tokio::join!(aus, vrm);
        assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK), "{b1} {b2}");
        let disk: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("datei")).expect("json");
        assert_eq!(disk["optimizer"]["allowGridCharge"], false, "Runde {runde}: Abschalten ging verloren");
        assert_eq!(disk["telemetry"]["historyImport"]["vrmPortalId"], format!("p{runde}"), "Runde {runde}");
        assert_eq!(ctx.config.current().raw_config["optimizer"]["allowGridCharge"], false);
    }
}

/// Befund V-API2 (P0): `1` und `"true"` werden beim Speichern zu `true`; die Bestätigung gilt für den normalisierten Stand.
#[tokio::test]
async fn netzladen_als_zahl_oder_text_braucht_die_bestaetigung() {
    let dir = tmp("gate-typ");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    for (pfad, wert) in [("allowGridCharge", json!(1)), ("gridChargeWithoutMispel", json!("true")), ("allowGridDischarge", json!(1))] {
        let (s, _, b) = call(&app, Method::POST, "/api/config", Some(json!({ "config": { "optimizer": { pfad: wert } } })), &[]).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{pfad}: {b}");
        assert_eq!(b["error"], "legal_gate_flip_requires_confirmation");
        assert_eq!(b["paths"], json!([format!("optimizer.{pfad}")]));
        assert_ne!(ctx.config.current().raw_config["optimizer"][pfad], json!(true), "{pfad} darf nicht gespeichert sein");
    }
    // Mit Bestätigung (eigene Testinstanz) geht es durch.
    let (s, _, b) = call(
        &app,
        Method::POST,
        "/api/config",
        Some(json!({ "config": { "optimizer": { "allowGridCharge": 1 } } })),
        &[("x-confirm-legal-gate", "true")],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.current().raw_config["optimizer"]["allowGridCharge"], true);
}

/// Befund V-API4 (P0): evcc-Ladepunkt 11 war für die Integrationsroute gültig (1..64), der Sanierer entfernte ihn (max. 10)
/// und es galt still Ladepunkt 1.
#[tokio::test]
async fn evcc_ladepunkt_elf_bleibt_erhalten() {
    let dir = tmp("lp11");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let (s, _, b) = call(&app, Method::POST, "/api/integrations/evcc", Some(json!({ "eos": { "loadpoint": 11 } })), &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.current().raw_config["optimizer"]["evEvccLoadpoint"], 11);
    assert_eq!(ctx.config.current().effective_config["optimizer"]["evEvccLoadpoint"], 11);
    // Außerhalb 1..64 weiter abgelehnt, nichts gespeichert.
    let (s, _, _) = call(&app, Method::POST, "/api/integrations/evcc", Some(json!({ "eos": { "loadpoint": 65 } })), &[]).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(ctx.config.current().raw_config["optimizer"]["evEvccLoadpoint"], 11);
}

/// Befund V-API5 (P1): Ladepunkt des ersten Autos auf den eines weiteren Autos stellen darf keine unspeicherbare
/// Konfiguration hinterlassen.
#[tokio::test]
async fn evcc_route_prueft_die_mehrfahrzeug_zuordnung() {
    let dir = tmp("lp-first");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "optimizer": { "evEvccLoadpoint": 1, "evCars": [{ "loadpoint": 2 }] } }));
    let (s, _, b) = call(&app, Method::POST, "/api/integrations/evcc", Some(json!({ "eos": { "loadpoint": 2 } })), &[]).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    assert_eq!(b["error"], "ev_cars_loadpoint_is_first");
    assert_eq!(ctx.config.current().raw_config["optimizer"]["evEvccLoadpoint"], 1);
    // Die Konfiguration bleibt normal speicherbar.
    let (s, _, b) = call(&app, Method::POST, "/api/config", Some(json!({ "config": { "victron": { "host": "192.168.1.9" } } })), &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// Befund V-API9 (P1): Das Einrichtungsfenster einer schon eingerichteten Box (Herstellerprofil verloren) gibt das Token nicht
/// ohne Bearer heraus. Die echte Ersteinrichtung steht in `zugriff_token.rs`.
#[tokio::test]
async fn einrichtung_gibt_vorhandenes_token_nur_mit_bearer_heraus() {
    let dir = tmp("setup-token");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "setupCompleted": true, "manufacturer": "gibtesnicht" }));
    assert!(ctx.config.current().needs_setup);
    let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(json!({ "victronHost": "192.168.1.20" })), &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["apiToken"], "", "Token nicht ohne Nachweis herausgeben");
    assert_eq!(ctx.config.current().raw_config["apiToken"], TOKEN, "Token bleibt gespeichert");

    let dir = tmp("setup-token-bearer");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "setupCompleted": false }));
    let auth = format!("Bearer {TOKEN}");
    let (s, _, b) = call(
        &app,
        Method::POST,
        "/api/setup/complete",
        Some(json!({ "victronHost": "192.168.1.20" })),
        &[("authorization", auth.as_str())],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["apiToken"], TOKEN);
}

/// Die Oberfläche („Neuen Token erzeugen“) schickt kein Bootstrap-Token: nach dem Zurückziehen muss ein neues Token möglich
/// bleiben, sonst ist der Zugriff von außen dauerhaft gesperrt (wie Node).
#[tokio::test]
async fn nach_dem_zurueckziehen_laesst_sich_ein_neues_token_erzeugen() {
    let dir = tmp("rotate-nach-revoke");
    let (ctx, app) = setup(&dir, json!({ "apiToken": "" }));
    let (s, _, b) = call(&app, Method::POST, "/api/admin/token/rotate", None, &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.current().raw_config["apiToken"], b["token"]);
}

// ── Zugangsdaten in Antworten, Größe der Sicherung ────────────────────────────────────────────────

/// Eingebettete Zugangsdaten in evcc-URL, MID-URL und -Host erscheinen nicht in den Antworten; schickt die Oberfläche den
/// geschwärzten Wert unverändert zurück, bleibt der gespeicherte erhalten.
#[tokio::test]
async fn zugangsdaten_in_integrationsantworten_geschwaerzt_und_wiederhergestellt() {
    let dir = tmp("urlcreds");
    let (ctx, app) = setup(
        &dir,
        json!({ "apiToken": TOKEN, "evcc": { "url": "http://evccuser:evccpw@evcc.example:7070" },
                "meterSource": { "mode": "http", "http": { "url": "http://mu:mpw@meter.example/m", "jsonPath": "a" },
                                 "modbus": { "host": "bu:bpw@192.0.2.12" } },
                "victron": { "mqtt": { "broker": "mqtt://vu:vpw@mqtt.example:1883" } } }),
    );
    let bearer = format!("Bearer {TOKEN}");
    let auth = [("authorization", bearer.as_str())];
    for (uri, geheim) in [
        ("/api/integrations/mid", "mpw"),
        ("/api/integrations/mid", "bpw"),
        ("/api/integrations/status", "evccpw"),
        ("/api/integrations/victron", "vpw"),
    ] {
        let (s, _, b) = call(&app, Method::GET, uri, None, &auth).await;
        assert_eq!(s, StatusCode::OK, "{uri}");
        assert!(!b.to_string().contains(geheim), "{uri} gibt {geheim} heraus: {b}");
    }
    // Unverändert zurück: der gespeicherte Wert bleibt.
    let (_, _, mid) = call(&app, Method::GET, "/api/integrations/mid", None, &auth).await;
    let (s, _, b) = call(&app, Method::POST, "/api/integrations/mid", Some(mid), &auth).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let raw = ctx.config.current().raw_config.clone();
    assert_eq!(raw["meterSource"]["http"]["url"], "http://mu:mpw@meter.example/m");
    assert_eq!(raw["meterSource"]["modbus"]["host"], "bu:bpw@192.0.2.12");
    // Die Sicherung ohne Passwort zeigt auch die evcc-URL geschwärzt.
    let (s, _, exp) = call(&app, Method::GET, "/api/config/export", None, &auth).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!exp.to_string().contains("evccpw"), "Sicherung: {exp}");
}

/// Eine Sicherung über 256 KiB (zwei Mal Base64) nimmt der eigene Import an (vorher 413).
#[tokio::test]
async fn import_nimmt_die_eigene_grosse_sicherung_an() {
    let dir = tmp("grossimport");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let auth = [("authorization", format!("Bearer {TOKEN}"))];
    let auth: Vec<(&str, &str)> = auth.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (s, _, b) = call(
        &app,
        Method::POST,
        "/api/config/import",
        Some(json!({ "config": { "apiToken": TOKEN }, "_pad": "x".repeat(300 * 1024) })),
        &auth,
    )
    .await;
    assert_ne!(s, StatusCode::PAYLOAD_TOO_LARGE, "{b}");
    let (s, _, _) = call(&app, Method::POST, "/api/config", Some(json!({ "config": {}, "_pad": "x".repeat(300 * 1024) })), &auth).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "normales Speichern bleibt bei 256 KiB");
}

/// Prometheus: die Freeze-Anzeige folgt dem Stand des Wächters (vorher immer 0).
#[tokio::test]
async fn metrik_freeze_folgt_dem_waechter() {
    let dir = tmp("metrikfreeze");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let bearer = format!("Bearer {TOKEN}");
    let w = ctx.state.writer(dvhub_core::state::Slice::Victron).expect("w");
    w.set(json!({ "freeze": { "active": true } }));
    let req = http::Request::builder().uri("/api/metrics").header("host", "127.0.0.1:8080").header("authorization", bearer.as_str());
    let mut req = req.body(Body::empty()).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    let bytes = r.into_body().collect().await.expect("body").to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.lines().any(|l| l == "dvhub_telemetry_freeze_active 1"), "{text}");
}
