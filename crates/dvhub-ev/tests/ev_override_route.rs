//! `POST /api/ev/override` und `GET /api/ev` über die Routen: ungültige Endzeit (Node `normalizeOverride`), Absender im
//! Protokoll, fehlender Ladepunkt eines weiteren Autos, Victron-Wallbox mit eigenem Herstellerprofil.
#![allow(clippy::unwrap_used)]
use async_trait::async_trait;
use dvhub_core::ports::{AppliedLimit, LicenseStatus, LicenseView, PortError, PortResult, VehicleView, WallboxPort, WallboxStatus};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_types::FakeClock;
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
    fn require_pro(&self, _f: &str) -> bool {
        true
    }
}
struct Lps;
impl VehicleView for Lps {
    fn evcc_loadpoints(&self) -> Option<Value> {
        Some(json!([{"id": 1, "connected": true, "vehicleSocPct": 80, "vehicleTitle": "Erstes Auto", "mode": "pv"}]))
    }
    fn evcc_status(&self) -> Option<Value> {
        Some(json!({"loadpoints": self.evcc_loadpoints(), "lastError": null}))
    }
}
/// Wallbox-Dienst, der das eigene Profil `meinprofil` als steuerbar kennt (Node: nicht in der Liste der unverträglichen).
struct Box_;
#[async_trait]
impl WallboxPort for Box_ {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _id: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::Unavailable("Attrappe".into()))
    }
    fn victron_wallbox_blocked(&self, cfg: &Value) -> Option<bool> {
        Some(cfg["manufacturer"] != json!("meinprofil"))
    }
}

fn ctx(name: &str, cfg_v: Value) -> Ctx {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ev-override-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = empty_config(dir.join("config.json"));
    cfg.raw_config = cfg_v.clone();
    cfg.effective_config = cfg_v;
    let mut c = Ctx::for_tests(cfg, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(&dir));
    c.license = Arc::new(Pro);
    c.ports.vehicle_view.install(Arc::new(Lps));
    c.ports.wallbox.install(Arc::new(Box_));
    let _s = dvhub_ev::services(&c);
    c
}

async fn call(c: &Ctx, m: Method, path: &str, body: &str) -> (u16, Value) {
    let routes = dvhub_ev::routes(c);
    let r = routes.iter().find(|r| r.meta.method == m && r.meta.path.as_str() == path).unwrap();
    let req = http::Request::builder()
        .method(m)
        .uri(path)
        .header("user-agent", "Testgeraet/1")
        .header("x-session-id", "s-42")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let resp = r.handler.call(req, c.clone()).await;
    let st = resp.status().as_u16();
    let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (st, serde_json::from_slice(&b).unwrap())
}

#[tokio::test]
async fn ungueltige_endzeit_wird_abgelehnt_statt_unbegrenzt_zu_laden() {
    let c = ctx("endzeit", json!({"evcc": {"url": "http://127.0.0.1:1"}, "optimizer": {"evEvccLoadpoint": 1}}));
    for until in ["\"kaputt\"", "{}", "[1,2]"] {
        let (st, out) = call(&c, Method::POST, "/api/ev/override", &format!("{{\"powerW\":6900,\"untilMs\":{until}}}")).await;
        assert_eq!((st, &out["error"]), (400, &json!("until must lie in the future")), "{until}: {out}");
    }
    let rt = dvhub_ev::service::lookup(&c).unwrap();
    assert!(rt.bridge().unwrap().status()["override"].is_null(), "kein Auftrag gespeichert");
}

#[tokio::test]
async fn absender_steht_im_protokoll() {
    let c = ctx("absender", json!({"evcc": {"url": "http://127.0.0.1:1"}, "optimizer": {"evEvccLoadpoint": 1}}));
    call(&c, Method::DELETE, "/api/ev/override", "").await;
    let e = c.events.recent(50).into_iter().find(|e| e.event == "ev_override_clear").unwrap();
    let a = e.actor.unwrap_or_default();
    assert_eq!((a.ua.as_deref(), a.session.as_deref()), (Some("Testgeraet/1"), Some("s-42")));
}

#[tokio::test]
async fn fehlender_zweiter_ladepunkt_zeigt_nicht_das_erste_auto() {
    let c = ctx("fehlt", json!({"evcc": {"url": "http://127.0.0.1:1"}, "optimizer": {"evEvccLoadpoint": 1, "evCars": [{"loadpoint": 2}]}}));
    let (_, out) = call(&c, Method::GET, "/api/ev", "").await;
    assert_eq!(out["vehicle"]["title"], json!("Erstes Auto"), "Gegenstück: Auto 1 ist sichtbar");
    let car = &out["cars"][0];
    assert_eq!(car["loadpoint"], json!(2));
    assert_eq!((&car["plugged"], &car["socPct"], &car["title"]), (&Value::Null, &Value::Null, &Value::Null), "{car}");
}

#[tokio::test]
async fn victron_wallbox_mit_eigenem_profil_ist_steuerbar() {
    let cfg = |m: &str| json!({"manufacturer": m, "victron": {"host": "127.0.0.1"}, "wallbox": {"type": "victron"}, "optimizer": {}});
    let blocked = |c: &Ctx| dvhub_ev::service::lookup(c).unwrap().bridge().unwrap().status()["chargerBlocked"].clone();
    assert_eq!(blocked(&ctx("eigenes", cfg("meinprofil"))), json!(false));
    assert_eq!(blocked(&ctx("fremdes", cfg("fronius"))), json!(true), "unverträgliches Profil bleibt gesperrt");
}

async fn call_uri(c: &Ctx, m: Method, path: &str, uri: &str, body: &str) -> (u16, Value) {
    let routes = dvhub_ev::routes(c);
    let r = routes.iter().find(|r| r.meta.method == m && r.meta.path.as_str() == path).unwrap();
    let req = http::Request::builder().method(m).uri(uri).body(axum::body::Body::from(body.to_string())).unwrap();
    let resp = r.handler.call(req, c.clone()).await;
    let st = resp.status().as_u16();
    let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (st, serde_json::from_slice(&b).unwrap())
}

fn override_of(c: &Ctx, car: Option<&str>) -> Value {
    let rt = dvhub_ev::service::lookup(c).unwrap();
    match car {
        None => rt.bridge().unwrap().status()["override"].clone(),
        Some(id) => {
            let x = rt.extras.lock().unwrap().clone().unwrap();
            x.statuses()[id]["override"].clone()
        }
    }
}

/// „Laden stoppen“ und Aufheben je Ladepunkt (dvhub#34): mit `loadpoint` (Feld oder Query) trifft der Auftrag das weitere Auto,
/// ohne `loadpoint` oder für das erste Auto wie Node das erste.
#[tokio::test]
async fn auftrag_mit_ladepunkt_trifft_das_weitere_auto() {
    let c = ctx(
        "je-ladepunkt",
        json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"evEvccLoadpoint": 1, "evEvccControl": true, "evCars": [{"loadpoint": 2}]}}),
    );
    let (st, out) = call(&c, Method::POST, "/api/ev/override", r#"{"kind":"stop","loadpoint":2}"#).await;
    assert_eq!(st, 200, "{out}");
    assert_eq!(override_of(&c, Some("ev22"))["kind"], json!("stop"), "Auto 2 hat den Auftrag");
    assert!(override_of(&c, None).is_null(), "Auto 1 bleibt ohne Auftrag");
    let e = c.events.recent(50).into_iter().find(|e| e.event == "ev_override_set").unwrap();
    assert_eq!(e.details["loadpoint"], json!(2), "Protokoll nennt den Ladepunkt");

    let (st, _) = call(&c, Method::POST, "/api/ev/override", r#"{"kind":"stop"}"#).await;
    assert_eq!(st, 200);
    assert_eq!(override_of(&c, None)["kind"], json!("stop"), "ohne Ladepunkt: erstes Auto wie Node");

    let (st, _) = call_uri(&c, Method::DELETE, "/api/ev/override", "/api/ev/override?loadpoint=2", "").await;
    assert_eq!(st, 200);
    assert!(override_of(&c, Some("ev22")).is_null(), "Aufheben für Ladepunkt 2");
    assert_eq!(override_of(&c, None)["kind"], json!("stop"), "Auftrag von Auto 1 bleibt");
    let (_, _) = call_uri(&c, Method::DELETE, "/api/ev/override", "/api/ev/override?loadpoint=1", "").await;
    assert!(override_of(&c, None).is_null(), "Ladepunkt 1 = erstes Auto");
}

/// `GET /api/ev` nennt mit weiteren Autos die wirksame Höchstleistung des ersten Autos (für die Ladeleistung je Auto im
/// EOS-Fahrplan); ohne weitere Autos bleibt die Antwort wie in Node.
#[tokio::test]
async fn hoechstleistung_des_ersten_autos_nur_mit_weiteren_autos() {
    let c = ctx(
        "leistung-zwei",
        json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evCars": [{"loadpoint": 2}]}}),
    );
    let (_, out) = call(&c, Method::GET, "/api/ev", "").await;
    assert_eq!(out["maxChargeWEffective"].as_f64(), Some(11000.0), "{out}");
    let c = ctx(
        "leistung-eins",
        json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"evEvccLoadpoint": 1, "evMaxChargeW": 11000}}),
    );
    let (_, out) = call(&c, Method::GET, "/api/ev", "").await;
    assert!(out.get("maxChargeWEffective").is_none() && out.get("cars").is_none(), "ein Auto: Antwort wie Node");
}

/// Codex P1: ein ungültiger oder unbekannter Ladepunkt wird abgelehnt (400), statt still das erste Auto zu steuern.
#[tokio::test]
async fn ungueltiger_oder_unbekannter_ladepunkt_wird_abgelehnt() {
    let c = ctx(
        "ladepunkt-falsch",
        json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"evEvccLoadpoint": 1, "evEvccControl": true, "evCars": [{"loadpoint": 2}]}}),
    );
    for body in [r#"{"kind":"stop","loadpoint":"2"}"#, r#"{"kind":"stop","loadpoint":0}"#, r#"{"kind":"stop","loadpoint":2.5}"#] {
        let (st, out) = call(&c, Method::POST, "/api/ev/override", body).await;
        assert_eq!((st, &out["error"]), (400, &json!("loadpoint_invalid")), "{body}: {out}");
    }
    let (st, out) = call(&c, Method::POST, "/api/ev/override", r#"{"kind":"stop","loadpoint":3}"#).await;
    assert_eq!((st, &out["error"]), (400, &json!("loadpoint_unknown")), "{out}");
    for q in ["?loadpoint=abc", "?loadpoint", "?loadpoint=", "?x=1&loadpoint", "?load%70oint=x"] {
        let (st, _) = call_uri(&c, Method::DELETE, "/api/ev/override", &format!("/api/ev/override{q}"), "").await;
        assert_eq!(st, 400, "{q}");
    }
    let (st, _) = call_uri(&c, Method::POST, "/api/ev/override", "/api/ev/override?loadpoint=7", r#"{"kind":"stop"}"#).await;
    assert_eq!(st, 400, "unbekannter Ladepunkt in der Query");
    assert!(override_of(&c, None).is_null(), "Auto 1 blieb unberührt");
    assert!(override_of(&c, Some("ev22")).is_null(), "Auto 2 blieb unberührt");
}

/// Codex P1 (Runde 2): ein gerade entferntes Auto (Brücke gibt den Ladepunkt noch zurück) nimmt keinen Auftrag mehr an.
#[tokio::test]
async fn entferntes_auto_nimmt_keinen_auftrag_mehr_an() {
    let cfg = json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"evEvccLoadpoint": 1, "evEvccControl": true, "evCars": [{"loadpoint": 2}]}});
    let c = ctx("entfernt", cfg.clone());
    let (st, out) = call(&c, Method::POST, "/api/ev/override", r#"{"kind":"stop","loadpoint":2}"#).await;
    assert_eq!(st, 200, "{out}");
    assert!(!override_of(&c, Some("ev22")).is_null(), "Auftrag an Auto 2");
    // Kodiert geschrieben trifft der Aufheben-Befehl trotzdem Auto 2.
    let (st, _) = call_uri(&c, Method::DELETE, "/api/ev/override", "/api/ev/override?load%70oint=%32", "").await;
    assert_eq!(st, 200);
    assert!(override_of(&c, Some("ev22")).is_null(), "Auftrag von Auto 2 aufgehoben");
    let mut next = (*c.config.current()).clone();
    next.effective_config["optimizer"]["evCars"] = json!([]);
    next.raw_config = next.effective_config.clone();
    c.config.publish(next);
    let (st, out) = call(&c, Method::POST, "/api/ev/override", r#"{"kind":"stop","loadpoint":2}"#).await;
    assert_eq!((st, &out["error"]), (400, &json!("loadpoint_unknown")), "{out}");
    assert!(override_of(&c, None).is_null(), "Auto 1 blieb unberührt");
}
