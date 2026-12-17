//! Beleg-Test: `/api/status` liefert den Stand der Akku-Aktuatoren. Node liest
//! `state.ctrl?.batteryActuators ?? null` (`routes-api.js:2795`); in Rust schreibt der Host (`dvhub-actuators`) seinen Stand
//! nach jeder Aktion in die eigene Scheibe `Slice::BatteryActuators` statt in die Ctrl-Scheibe (`dvhub-kern`, tabu —
//! `crates/dvhub-actuators/src/host.rs:520–522` `publish()`), daher liest `build_api_status` zuerst
//! `ctrl.batteryActuators` und fällt sonst auf die Scheibe zurück (gleiche Null-Regel `?? null`,
//! `crates/dvhub-api/src/status.rs:352–353`). Das Feld `batteryActuators` gibt es genau einmal.
//!
//! Gelaufen wird der echte Routenweg (`GET /api/status` über `RouteTable::into_router` und `dvhub_api::server::wrap`,
//! Aufruf per `tower::oneshot` mit `ConnectInfo` 127.0.0.1), aufgebaut wie `tests/status_ableitung.rs:76–91`.
//!
//! War vor der Umsetzung rot: keine Rust-Quelle für `ctrl.batteryActuators`, die Scheibe wurde mit `null`
//! überschrieben → `/api/status` lieferte immer `batteryActuators: null`.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";

/// Zählt Vorkommen des Schlüssels `batteryActuators` NUR auf der obersten Ebene der Antwort:
/// genau eines darf existieren — die Scheibe darf nicht zusätzlich als zweites Top-Level-Feld mit
/// anderem Inhalt auftauchen. Verschachtelt wird bewusst NICHT gezählt bzw. der Wert unter `ctrl`
/// explizit übersprungen: die ctrl-Scheibe wird als Passthrough mit ausgegeben (Node-Routing,
/// `routes-api.js:2795` liest `state.ctrl?.batteryActuators`), und dort darf das Feld Node-konform
/// enthalten sein, ohne ein doppeltes Top-Level-Feld zu sein.
fn count_field(v: &Value) -> usize {
    // Nur die oberste Ebene zählt (bewusst keine Rekursion, kein Zählen in Werte hinein):
    // der ctrl-Passthrough (Wert unter dem Schlüssel `ctrl`) trägt das Feld Node-konform mit
    // (routes-api.js:2795 liest `state.ctrl?.batteryActuators`), das ist kein doppeltes
    // Top-Level-Feld. `b.as_object()` liefert genau die Top-Level-Schlüssel der Antwort.
    v.as_object().map(|o| o.keys().filter(|k| *k == "batteryActuators").count()).unwrap_or(0)
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p15-battery-actuators-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("tmp");
    d
}

/// Wie `status_ableitung::setup`: echte Konfig-Datei, Routentabelle des Pakets, Auth-Kette, Server-Rahmen.
fn setup(dir: &Path) -> (Ctx, axum::Router) {
    let p = dir.join("config.json");
    let her = dir.join("hersteller");
    std::fs::create_dir_all(&her).expect("hersteller");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, her.join("victron.json")).expect("victron.json");
    std::fs::write(&p, json!({ "apiToken": TOKEN }).to_string()).expect("config");
    let loaded = dvhub_config::load_config_file(&p).expect("laden");
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(dir));
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
    let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
    (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
}

/// `GET /api/status` wie ein Browser/LAN-Gerät: Loopback-Peer, Token zusätzlich (wie `status_ableitung::cj`).
async fn cj(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let bearer = format!("Bearer {TOKEN}");
    let mut b = http::Request::builder().method(Method::GET).uri(uri).header("host", "127.0.0.1:8080");
    b = b.header("authorization", bearer.as_str());
    let mut req = b.body(Body::empty()).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    let (p, b) = r.into_parts();
    let text = String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned();
    (p.status, serde_json::from_str(&text).expect("json"))
}

/// Scheibe `Slice::BatteryActuators` gefüllt, ctrl ohne das Feld → `/api/status` liefert den Inhalt der Scheibe.
#[tokio::test]
async fn api_status_nimmt_die_scheibe_wenn_ctrl_null_ist() {
    let dir = tmp("scheibe");
    let (ctx, app) = setup(&dir);
    ctx.state.writer(Slice::Ctrl).expect("ctrl-Schreiber").set(json!({}));
    ctx.state
        .writer(Slice::BatteryActuators)
        .expect("batteryActuators-Schreiber")
        .set(json!({"deye-hp3": {"actuator": "deye-hp3", "owns": true}}));
    let (s, b) = cj(&app, "/api/status").await;
    assert_eq!(s, StatusCode::OK, "{}", b);
    assert_eq!(
        b["batteryActuators"],
        json!({"deye-hp3": {"actuator": "deye-hp3", "owns": true}}),
        "die Scheibe muss der Rückfall sein; Antwort: {b}"
    );
    assert_eq!(b["ctrl"].get("batteryActuators"), b.get("batteryActuators"));
    assert_eq!(count_field(&b), 1, "das Feld batteryActuators gibt es genau einmal; Antwort: {b}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ist `ctrl.batteryActuators` gesetzt, gewinnt ctrl (Node `?? null` nimmt den ersten nicht-null-Wert).
#[tokio::test]
async fn ctrl_gewinnt_gegen_die_scheibe() {
    let dir = tmp("ctrl-gewinnt");
    let (ctx, app) = setup(&dir);
    ctx.state
        .writer(Slice::Ctrl)
        .expect("ctrl-Schreiber")
        .set(json!({"batteryActuators": {"deye-hp3": {"actuator": "deye-hp3", "owns": false}}}));
    ctx.state
        .writer(Slice::BatteryActuators)
        .expect("batteryActuators-Schreiber")
        .set(json!({"deye-hp3": {"actuator": "deye-hp3", "owns": true}}));
    let (s, b) = cj(&app, "/api/status").await;
    assert_eq!(s, StatusCode::OK, "{}", b);
    assert_eq!(b["batteryActuators"], json!({"deye-hp3": {"actuator": "deye-hp3", "owns": false}}), "ctrl muss gewinnen; Antwort: {b}");
    assert_eq!(b["ctrl"].get("batteryActuators"), b.get("batteryActuators"));
    assert_eq!(count_field(&b), 1, "das Feld batteryActuators gibt es genau einmal; Antwort: {b}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Weder ctrl noch Scheibe gefüllt → `batteryActuators: null` (Null-Regel wie bisher, Schlüssel bleibt).
#[tokio::test]
async fn ohne_quelle_ist_das_feld_null() {
    let dir = tmp("leer");
    let (ctx, app) = setup(&dir);
    ctx.state.writer(Slice::Ctrl).expect("ctrl-Schreiber").set(json!({}));
    let (s, b) = cj(&app, "/api/status").await;
    assert_eq!(s, StatusCode::OK, "{}", b);
    assert!(b["batteryActuators"].is_null(), "ohne Quelle muss das Feld null sein; Antwort: {b}");
    assert_eq!(b["ctrl"].get("batteryActuators"), b.get("batteryActuators"));
    assert_eq!(count_field(&b), 1, "das Feld batteryActuators gibt es genau einmal; Antwort: {b}");
    let _ = std::fs::remove_dir_all(&dir);
}
