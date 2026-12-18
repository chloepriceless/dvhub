//! `/api/status` leitet je Anfrage Felder aus anderen Teilen der Antwort ab (Node `buildApiStatusResponse`,
//! `routes-api.js:2763–2842` @84694cce):
//!
//! * `dvSeqBudget` ← `state.ctrl?.dvSeqBudget ?? null` (`routes-api.js:2798`),
//! * `batteryActuators` ← `state.ctrl?.batteryActuators ?? null` (`routes-api.js:2795`),
//! * `telemetryFreeze` ← `payload.victron?.freeze || null` (`routes-api.js:2813`),
//! * `telemetrySourceMismatch` ← `payload.victron?.sourceMismatch || null` (`routes-api.js:2833`),
//! * `sungrowSecond` ← `payload.victron?.sungrowSecond ?? null` (`routes-api.js:2789`),
//! * `identityProbe` ← `payload.victron?.identityProbe || null` (`routes-api.js:2827`).
//!
//! Gelaufen wird der echte Routenweg (`GET /api/status` über `RouteTable::into_router` und `dvhub_api::server::wrap`,
//! Aufruf per `tower::oneshot` mit `ConnectInfo` 127.0.0.1), aufgebaut wie `tests/integrations_routes.rs:20–58`.
//! Der Schlüssel bleibt immer in der Antwort – fehlt die Quelle, steht dort `null` (nie weglassen).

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

/// Die sechs abgeleiteten Felder mit ihren Quellen: zwei stehen in der ctrl-Scheibe, vier im fertigen
/// `victron`-Objekt der Antwort.
struct Quellen {
    dv_seq_budget: Value,
    battery_actuators: Value,
    freeze: Value,
    source_mismatch: Value,
    sungrow_second: Value,
    identity_probe: Value,
}

/// Quellen in Node-Form: `dvSeqBudget` wie `dv_flag.rs:239–246` (`{day,count,left,max}`, Zahlen),
/// `batteryActuators` wie `dvhub_actuators::host::status_value` (Objekt je emulate-Name).
fn quellen() -> Quellen {
    Quellen {
        dv_seq_budget: json!({ "day": "2026-12-09", "count": 2, "left": 10, "max": 12 }),
        battery_actuators: json!({ "ose": { "mode": "idle", "ok": true } }),
        freeze: json!({ "active": true, "since": 1_796_731_200_000_i64 }),
        source_mismatch: json!({ "mismatch": true, "modbus": "grid_w" }),
        sungrow_second: json!({ "ok": true, "soc": 40 }),
        identity_probe: json!({ "status": "mismatch", "text": "Kennung passt nicht" }),
    }
}

/// ctrl-Scheibe, wie sie Kern (`dv_flag.rs`) und Aktuator-Host (`host.rs:728`) schreiben.
fn ctrl_scheibe(q: &Quellen) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("dvSeqBudget".into(), q.dv_seq_budget.clone());
    o.insert("batteryActuators".into(), q.battery_actuators.clone());
    Value::Object(o)
}

/// victron-Scheibe mit den vier Feldern, aus denen Node `telemetryFreeze`, `telemetrySourceMismatch`,
/// `sungrowSecond` und `identityProbe` ableitet (alle vier stehen in `VICTRON_FIELDS`).
fn victron_scheibe(q: &Quellen) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("soc".into(), json!(50));
    o.insert("freeze".into(), q.freeze.clone());
    o.insert("sourceMismatch".into(), q.source_mismatch.clone());
    o.insert("sungrowSecond".into(), q.sungrow_second.clone());
    o.insert("identityProbe".into(), q.identity_probe.clone());
    Value::Object(o)
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p15-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("tmp");
    d
}

/// Wie `integrations_routes::setup`: echte Konfig-Datei, Routentabelle des Pakets, Auth-Kette, Server-Rahmen.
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

/// `GET /api/status` wie ein Browser/LAN-Gerät: Loopback-Peer, Token zusätzlich (wie `integrations_routes::cj`).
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

#[tokio::test]
async fn status_leitet_die_sechs_felder_ab() {
    let q = quellen();

    // ── 1. mit Quellen: jedes Feld trägt genau den Wert seiner Quelle ───────────────────────────────────────────
    let dir = tmp("status-ableitung");
    let (ctx, app) = setup(&dir);
    ctx.state.writer(Slice::Ctrl).expect("ctrl-Schreiber").set(ctrl_scheibe(&q));
    ctx.state.writer(Slice::Victron).expect("victron-Schreiber").set(victron_scheibe(&q));
    let (s, b) = cj(&app, "/api/status").await;
    assert_eq!(s, StatusCode::OK, "{}", b);
    // Sanity: die vier Werte stehen weiterhin im `victron`-Teilobjekt der Antwort.
    assert_eq!(b["victron"]["freeze"], q.freeze, "{}", b["victron"]);
    assert_eq!(b["victron"]["sourceMismatch"], q.source_mismatch, "{}", b["victron"]);
    assert_eq!(b["victron"]["sungrowSecond"], q.sungrow_second, "{}", b["victron"]);
    assert_eq!(b["victron"]["identityProbe"], q.identity_probe, "{}", b["victron"]);
    // Die sechs Top-Level-Felder.
    assert_eq!(b["dvSeqBudget"], q.dv_seq_budget, "dvSeqBudget nicht aus ctrl abgeleitet; Antwort: {b}");
    assert_eq!(b["batteryActuators"], q.battery_actuators, "batteryActuators nicht aus ctrl abgeleitet; Antwort: {b}");
    assert_eq!(b["telemetryFreeze"], q.freeze, "telemetryFreeze nicht aus victron abgeleitet; Antwort: {b}");
    assert_eq!(b["telemetrySourceMismatch"], q.source_mismatch, "telemetrySourceMismatch nicht abgeleitet; Antwort: {b}");
    assert_eq!(b["sungrowSecond"], q.sungrow_second, "sungrowSecond nicht aus victron abgeleitet; Antwort: {b}");
    assert_eq!(b["identityProbe"], q.identity_probe, "identityProbe nicht aus victron abgeleitet; Antwort: {b}");
    let _ = std::fs::remove_dir_all(&dir);

    // ── 2. ohne Quellen: Schlüssel bleibt vorhanden, Wert ist je Feld `null` ─────────────────────────────────────
    let dir2 = tmp("status-ableitung-leer");
    let (_ctx2, app2) = setup(&dir2);
    let (s, b) = cj(&app2, "/api/status").await;
    assert_eq!(s, StatusCode::OK, "{}", b);
    for k in ["dvSeqBudget", "batteryActuators", "telemetryFreeze", "telemetrySourceMismatch", "sungrowSecond", "identityProbe"] {
        assert_eq!(b.get(k), Some(&Value::Null), "Feld {k} fehlt oder ist nicht null; Antwort: {b}");
    }
    let _ = std::fs::remove_dir_all(&dir2);
}
