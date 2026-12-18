//! `POST /api/sungrow/release` am echten Weg (Route → `force_release` des echten Aktuators → echtes Tor →
//! Fake-Modbus). Port von Node `test/sungrow-release-route.test.js` @84694cce plus Gerüst-Fälle (Route
//! eingehängt, kein Aktuator, kaputtes JSON).

mod common;
use common::*;
use dvhub_core::{AuthClass, Ctx, PathMatch, Severity};
use dvhub_sungrow::routes::{SungrowSlot, routes_with};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};

fn ctx() -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-p07-route-{}", uniq()));
    let paths = dvhub_core::Paths::from_config(&dir.join("config.json"), dir.join("public"), dir.join("hersteller"));
    Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(dvhub_core::FakeClock::new(T0)), paths)
}

/// Node `setup(cfg)`: ein WR, Forced, Gerät steht in Modus 2 / Entladen 3000 W (nicht von DVhub).
fn setup(tweak_cfg: impl FnOnce(&mut Value)) -> Rig {
    let mut cfg = load_sungrow_config(json!({ "gridPositiveMeans": "grid_import", "sungrow": { "controlMode": "forced" } }));
    tweak_cfg(&mut cfg);
    let state = json!({ "victron": { "errors": {}, "fieldUpdatedAt": {}, "device": sungrow_device(json!({})) }, "meter": {}, "ctrl": {} });
    let mut img = sungrow_image();
    img.holding.insert(MODE, 2);
    img.holding.insert(CMD, 0xbb);
    img.holding.insert(POWER, 3000);
    build(cfg, state, None, img)
}

async fn post(slot: SungrowSlot, ctx: &Ctx, body: &str) -> (StatusCode, Value) {
    let route = routes_with(slot).into_iter().next().expect("Route");
    let req = http::Request::builder()
        .method(Method::POST)
        .uri("/api/sungrow/release")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("Anfrage");
    let res = route.handler.call(req, ctx.clone()).await;
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("Antwort");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn slot_of(r: &Rig) -> SungrowSlot {
    Arc::new(RwLock::new(Some(r.ems.clone())))
}

#[test]
fn route_ist_eingehaengt_wie_schema() {
    let defs = dvhub_sungrow::routes(&ctx());
    let d = defs
        .iter()
        .find(|d| matches!(d.meta.path, PathMatch::Exact("/api/sungrow/release")))
        .expect("POST /api/sungrow/release eingehängt");
    assert_eq!(d.meta.method, Method::POST);
    assert_eq!(d.meta.auth, AuthClass::LanOrToken);
    assert_eq!(d.meta.package, "P07");
    assert_eq!(d.meta.lan_group, None);
}

#[tokio::test]
async fn gueltige_konfiguration_freigabe_bestaetigt() {
    let r = setup(|_| {});
    let c = ctx();
    let (st, b) = post(slot_of(&r), &c, r#"{"confirm":true}"#).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["ok"], true);
    assert_ne!(b["sent"], false);
    assert!(b["requestedAt"].is_number());
    assert_eq!(r.bus.log(), vec![format!("M:{CMD}=204"), format!("M:{MODE}=0")]);
    assert_eq!(dev_regs(&r, MASTER_HOST).0, 0);
    let log = c.events.recent(10).into_iter().find(|e| e.event == "sungrow_manual_release").expect("Protokoll");
    assert_eq!(log.details["ok"], true);
    assert_eq!(log.severity, Severity::Info);
    assert!(log.actor.is_some());
}

#[tokio::test]
async fn ohne_confirm_400_nichts_geschrieben() {
    let r = setup(|_| {});
    let (st, b) = post(slot_of(&r), &ctx(), "{}").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["error"], "confirm_required");
    let (st, b) = post(slot_of(&r), &ctx(), "").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["error"], "confirm_required");
    let (st, b) = post(slot_of(&r), &ctx(), "{kaputt").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["error"], "invalid_json");
    assert!(r.bus.log().is_empty());
}

#[tokio::test]
async fn ungueltiges_profil_409_nicht_gesendet() {
    // Wie Node `loadConfigFile` bei kaputtem hersteller/sungrow.json: writeSafety.ok=false, Schreibblöcke leer (R-T2.1).
    let r = setup(|c| {
        c["controlWrite"] = json!({});
        c["writeSafety"] = json!({ "ok": false, "reason": "manufacturer_profile_error", "manufacturer": "sungrow" });
    });
    let c = ctx();
    let (st, b) = post(slot_of(&r), &c, r#"{"confirm":true}"#).await;
    assert_eq!(st, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["ok"], false);
    assert_eq!(b["sent"], false);
    assert_eq!(b["error"], "config_unsafe_manufacturer_profile_error");
    assert!(b["requestedAt"].is_number());
    assert!(r.bus.log().is_empty());
    let log = c.events.recent(10).into_iter().find(|e| e.event == "sungrow_manual_release").expect("Protokoll");
    assert_eq!(log.details["ok"], false);
    assert_eq!(log.details["sent"], false);
}

#[tokio::test]
async fn ohne_sungrow_ems_profil_409_not_configured() {
    let r = setup(|c| c["controlWrite"] = json!({ "gridSetpointW": { "enabled": true, "address": 2700 } }));
    let (st, b) = post(slot_of(&r), &ctx(), r#"{"confirm":true}"#).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(b["ok"], false);
    assert_eq!(b["sent"], false);
    assert_eq!(b["error"], "sungrow_ems_not_configured");
    assert!(r.bus.log().is_empty());
}

#[tokio::test]
async fn ohne_aktuator_409_sungrow_not_active() {
    let (st, b) = post(Arc::new(RwLock::new(None)), &ctx(), r#"{"confirm":true}"#).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(b, json!({ "ok": false, "error": "sungrow_not_active" }));
}
