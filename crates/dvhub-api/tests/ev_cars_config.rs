//! Prüfung von `optimizer.evCars` beim Speichern (mehrere E-Autos, Oberfläche).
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

fn cars(list: Value, first: Option<u64>) -> Value {
    let mut opt = json!({ "evCars": list });
    if let Some(f) = first {
        opt["evEvccLoadpoint"] = json!(f);
    }
    json!({ "config": { "optimizer": opt } })
}

/// Weitere Autos (`optimizer.evCars`): sinnvolle Listen werden gespeichert, unsinnige mit Code und Klartext abgelehnt.
#[tokio::test]
async fn ev_cars_pruefung() {
    let dir = tmp("evcars");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "optimizer": { "eosOptimizeEv": true, "evEvccLoadpoint": 1 } }));
    let post = |v: Value| call(&app, Method::POST, "/api/config", Some(v), &[]);

    let (s, _, b) = post(cars(json!([{ "loadpoint": 2 }, { "loadpoint": 3, "evCapacityWh": 52000, "evMinSocPct": 30 }]), Some(1))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let raw = ctx.config.current().raw_config.clone();
    assert_eq!(raw["optimizer"]["evCars"], json!([{ "loadpoint": 2 }, { "loadpoint": 3, "evCapacityWh": 52000, "evMinSocPct": 30 }]));
    // Leere Liste ist erlaubt (entfernt alle weiteren Autos).
    let (s, _, b) = post(cars(json!([]), Some(1))).await;
    assert_eq!(s, StatusCode::OK, "{b}");

    let faelle = [
        (json!([{ "loadpoint": 0 }]), Some(1), "ev_cars_loadpoint_invalid"),
        (json!([{ "loadpoint": -2 }]), Some(1), "ev_cars_loadpoint_invalid"),
        (json!([{ "loadpoint": 1.5 }]), Some(1), "ev_cars_loadpoint_invalid"),
        (json!([{ "loadpoint": "zwei" }]), Some(1), "ev_cars_loadpoint_invalid"),
        (json!([{}]), Some(1), "ev_cars_loadpoint_invalid"),
        (json!([5]), Some(1), "ev_cars_entry_invalid"),
        (json!([{ "loadpoint": 2 }, { "loadpoint": 2 }]), Some(1), "ev_cars_loadpoint_duplicate"),
        (json!([{ "loadpoint": 1 }]), Some(1), "ev_cars_loadpoint_is_first"),
        (json!([{ "loadpoint": 1 }]), None, "ev_cars_loadpoint_is_first"),
        (json!([{ "loadpoint": 3 }]), Some(3), "ev_cars_loadpoint_is_first"),
        (json!([{ "loadpoint": 2, "evEvccLoadpoint": 1 }]), Some(1), "ev_cars_loadpoint_conflict"),
        (json!({ "loadpoint": 2 }), Some(1), "ev_cars_not_a_list"),
        (json!((2..11).map(|l| json!({ "loadpoint": l })).collect::<Vec<_>>()), Some(1), "ev_cars_too_many"),
    ];
    for (list, first, code) in faelle {
        let (s, _, b) = post(cars(list.clone(), first)).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!(code)), "{list}");
        assert!(b["detail"].as_str().is_some_and(|d| d.len() > 10), "Klartext fehlt: {b}");
    }
    // Abgelehnt heisst: nichts geschrieben.
    assert_eq!(ctx.config.current().raw_config["optimizer"]["evCars"], json!([]));
}
