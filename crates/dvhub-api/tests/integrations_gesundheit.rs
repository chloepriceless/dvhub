//! `/api/integrations/health`: MQTT zeigt die lebende Verbindung, Börsenpreise werden nur wenige Male am Tag geholt.
//! Vorher blieb MQTT nach dem Wechsel von 1.0.x für immer beim letzten gesicherten Stand („keine Werte“), obwohl die
//! Verbindung stand (Anlage, 22.12.2026), und die Börsenpreise wurden 5 min nach jedem Abruf rot.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_api::hooks::{ServiceHooks, set_service_hooks};
use dvhub_api::integrations_health::{Sample, record_sample, tracker};
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use tower::ServiceExt;

const NOW: i64 = 1_796_731_200_000;
const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";

struct Fake(AtomicBool);

#[async_trait::async_trait]
impl ServiceHooks for Fake {
    fn mqtt_connected(&self) -> bool {
        self.0.load(SeqCst)
    }
    fn mqtt_status(&self, _limit: usize) -> Option<Value> {
        Some(json!({ "status": { "connectedAt": NOW - 90_000 }, "log": [] }))
    }
}

async fn health(app: &axum::Router) -> Value {
    dvhub_api::integrations_routes::clear_health_cache();
    let mut req = http::Request::builder()
        .uri("/api/integrations/health")
        .header("host", "127.0.0.1:8080")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    serde_json::from_slice(&r.into_body().collect().await.expect("body").to_bytes()).expect("json")
}

#[tokio::test]
async fn mqtt_nach_der_verbindung_und_boersenpreise_nach_dem_abrufabstand() {
    let fake = Arc::new(Fake(AtomicBool::new(true)));
    set_service_hooks(fake.clone());
    let dir = std::env::temp_dir().join(format!("dvhub-gesundheit-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("hersteller")).expect("tmp");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, dir.join("hersteller/victron.json")).expect("victron.json");
    let p = dir.join("config.json");
    std::fs::write(&p, json!({ "apiToken": TOKEN, "mqtt": { "enabled": true, "brokerUrl": "mqtt://127.0.0.1:1" } }).to_string())
        .expect("config");
    let ctx = Ctx::for_tests(dvhub_config::load_config_file(&p).expect("laden"), Arc::new(FakeClock::new(NOW)), Paths::for_tests(&dir));
    let table = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(http::StatusCode::NOT_FOUND, "nf") });
    let app = dvhub_api::server::wrap(table.into_router(dvhub_api::authorizer(), ctx.clone(), fallback), ctx, None);

    // Ohne gesicherten Stand: trotzdem da.
    let m = health(&app).await["mqtt"].clone();
    assert_eq!((m["status"].as_str(), m["statusReason"].as_str()), (Some("ok"), Some("ok")), "{m}");
    assert_eq!(m["uptimeSec"], 90, "verbunden seit");
    // Gesicherter Stand der alten Fassung, acht Tage alt.
    let alt =
        json!({ "version": 1, "lastSampleAt": "2026-11-30T20:56:32.436Z", "_internalLatencyMs": [7], "sampleIntervalHistogramMs": [5000] });
    tracker().load_rows(&[("mqtt".into(), alt)], NOW);
    let m = health(&app).await["mqtt"].clone();
    assert_eq!(m["status"], "ok", "die Verbindung zählt, nicht der alte Stand: {m}");
    assert_eq!(m["lastSampleAt"], Value::Null, "kein Wert von damals: {m}");
    fake.0.store(false, SeqCst);
    let m = health(&app).await["mqtt"].clone();
    assert_eq!((m["status"].as_str(), m["statusReason"].as_str()), (Some("err"), Some("disconnected")), "{m}");
    assert_eq!(m["uptimeSec"], Value::Null, "{m}");

    // Börsenpreise: drei Stunden nach einem guten Abruf ist alles in Ordnung, nach gut einem Tag nicht mehr.
    let h = 3_600_000;
    record_sample("epex", &Sample { success: Some(true), ..Sample::default() }, NOW - 30 * h);
    assert_eq!(health(&app).await["epex"]["status"], "err");
    record_sample("epex", &Sample { success: Some(true), ..Sample::default() }, NOW - 3 * h);
    assert_eq!(health(&app).await["epex"]["status"], "ok");
    // Der letzte Abruf ist gescheitert.
    record_sample("epex", &Sample { success: Some(false), ..Sample::default() }, NOW - h);
    let e = health(&app).await["epex"].clone();
    assert_eq!((e["status"].as_str(), e["statusReason"].as_str()), (Some("warn"), Some("errors")), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}
