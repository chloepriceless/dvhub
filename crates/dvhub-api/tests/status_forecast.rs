//! `/api/status` projiziert `state.forecast` auf die sieben Felder von Node `buildCurrentStatusPayload`
//! (`server.js` @84694cce): Roh-Scheibe rein, Kurzfassung raus – Position des Schlüssels unverändert.
//! Erwartungen aus `routes-api.js` / `server.js` @84694cce.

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

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p15-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("tmp");
    d
}

fn setup(dir: &Path, cfg: Value) -> (Ctx, axum::Router) {
    let p = dir.join("config.json");
    let her = dir.join("hersteller");
    std::fs::create_dir_all(&her).expect("hersteller");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, her.join("victron.json")).expect("victron.json");
    std::fs::write(&p, cfg.to_string()).expect("config");
    let loaded = dvhub_config::load_config_file(&p).expect("laden");
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(dir));
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
    let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
    (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
}

async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let mut b = http::Request::builder().method(method).uri(uri).header("host", "127.0.0.1:8080");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let mut req = b.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    let (p, b) = r.into_parts();
    (p.status, String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned())
}

async fn cj(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let (s, t) = call(app, method, uri, body, headers).await;
    (s, serde_json::from_str(&t).unwrap_or(Value::Null))
}

/// Node-Feldreihenfolge `server.js:1061–1069`.
const FORECAST_FIELDS: &[&str] =
    &["totalMB", "pythonAvailable", "pvModel", "pvLastFetchAt", "loadLastFetchAt", "weatherLastFetchAt", "weatherError"];

#[tokio::test]
async fn status_forecast_kurzfassung_und_null() {
    let dir = tmp("status-forecast");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let bearer = format!("Bearer {TOKEN}");
    let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

    // Roh-Scheibe wie `publish` (crates/dvhub-forecast/src/forecast.rs:751) sie setzt: Datenzeilen inklusive.
    // Pro Scheibe gibt es genau EINEN Schreiber (dvhub_core::state) – einmal holen, mehrfach setzen.
    let forecast_writer = ctx.state.writer(Slice::Forecast).expect("schreiber");
    let roh = json!({
        "totalMB": 512,
        "pythonAvailable": false,
        "weather": { "lastFetchAt": "2026-01-02T03:04:05.000Z", "data": [{ "t": 1 }], "error": "x" },
        "pv": { "lastFetchAt": "2026-01-02T03:04:06.000Z", "model": null, "data": [{ "t": 2 }], "confidence": 0.3 },
        "load": { "lastFetchAt": "2026-01-02T03:04:07.000Z", "data": [{ "t": 3 }], "confidence": 0.3 },
        "price": { "source": "epex", "data": [{ "t": 4 }] }
    });
    forecast_writer.set(roh);

    let (s, b) = cj(&app, Method::GET, "/api/status", None, auth).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let f = b.get("forecast").expect("feld forecast");
    assert!(f.is_object(), "{}", f);
    let keys: Vec<&str> = f.as_object().expect("obj").keys().map(String::as_str).collect();
    assert_eq!(keys, FORECAST_FIELDS, "{}", f);
    let erwartet = json!({
        "totalMB": 512,
        "pythonAvailable": false,
        "pvModel": null,
        "pvLastFetchAt": "2026-01-02T03:04:06.000Z",
        "loadLastFetchAt": "2026-01-02T03:04:07.000Z",
        "weatherLastFetchAt": "2026-01-02T03:04:05.000Z",
        "weatherError": "x"
    });
    assert_eq!(f, &erwartet, "{}", f);
    for roh in ["pv", "load", "weather", "price"] {
        assert!(f.get(roh).is_none(), "Roh-Schlüssel {roh} in der Kurzfassung");
    }

    // Scheibe null → `forecast: null`.
    forecast_writer.set(Value::Null);
    let (s, b) = cj(&app, Method::GET, "/api/status", None, auth).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.as_object().expect("obj").contains_key("forecast"), "{}", b);
    assert_eq!(b["forecast"], Value::Null, "{}", b["forecast"]);
}

/// Dritter Fall: `totalMB: 0` darf nicht über einen falsy-Filter zu `null` werden – Node nutzt für
/// `totalMB` kein `||`; die übrigen sechs Felder bleiben wie im Fall 1 erwartet.
#[tokio::test]
async fn status_forecast_total_mb_null_ist_kein_falsy() {
    let dir = tmp("status-forecast-totalmb0");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let bearer = format!("Bearer {TOKEN}");
    let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

    let forecast_writer = ctx.state.writer(Slice::Forecast).expect("schreiber");
    forecast_writer.set(json!({
        "totalMB": 0,
        "pythonAvailable": false,
        "weather": { "lastFetchAt": "2026-01-02T03:04:05.000Z", "data": [{ "t": 1 }], "error": "x" },
        "pv": { "lastFetchAt": "2026-01-02T03:04:06.000Z", "model": null, "data": [{ "t": 2 }], "confidence": 0.3 },
        "load": { "lastFetchAt": "2026-01-02T03:04:07.000Z", "data": [{ "t": 3 }], "confidence": 0.3 },
        "price": { "source": "epex", "data": [{ "t": 4 }] }
    }));

    let (s, b) = cj(&app, Method::GET, "/api/status", None, auth).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let f = b.get("forecast").expect("feld forecast");
    let erwartet = json!({
        "totalMB": 0,
        "pythonAvailable": false,
        "pvModel": null,
        "pvLastFetchAt": "2026-01-02T03:04:06.000Z",
        "loadLastFetchAt": "2026-01-02T03:04:07.000Z",
        "weatherLastFetchAt": "2026-01-02T03:04:05.000Z",
        "weatherError": "x"
    });
    assert_eq!(f, &erwartet, "{}", f);
}
