//! T9-1/T13-1: Speichern und Import lehnen Werte außerhalb der Grenzen ab, die bisherige Einstellung bleibt, und es wird
//! nichts halb gespeichert.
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
    let d = std::env::temp_dir().join(format!("dvhub-ablehnen-{name}-{}", std::process::id()));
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

async fn post(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let (s, _, b) = call(app, Method::POST, uri, Some(body), &[("authorization", &format!("Bearer {TOKEN}"))]).await;
    (s, b)
}

#[tokio::test]
async fn ungueltige_schutzgrenzen_werden_abgelehnt() {
    let dir = tmp("grenzen");
    let alt = json!({ "apiToken": TOKEN, "peakShaving": {"enabled": true, "gridImportLimitW": 25000}, "gridConnection": {"limitKw": 29, "phaseLimitA": 50},
        "optimizer": {"hardFloorSocPct": 20}, "security": {"lanTrust": "strict"}, "feedInCap": {"mode": "watts", "watts": 600} });
    let (ctx, app) = setup(&dir, alt.clone());
    let datei = std::fs::read(dir.join("config.json")).expect("Datei");
    let neu = json!({ "apiToken": TOKEN, "peakShaving": {"enabled": true, "gridImportLimitW": 25}, "gridConnection": {"limitKw": 1.5, "phaseLimitA": 5},
        "optimizer": {"hardFloorSocPct": 120}, "security": {"lanTrust": "Strict"}, "feedInCap": {"mode": "watts", "watts": -1}, "scan": {"port": 503} });
    let vorher = ctx.config.effective().to_value();
    for uri in ["/api/config", "/api/config/import"] {
        let (s, b) = post(&app, uri, json!({"config": neu})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {b}");
        assert_eq!(b["ok"], false);
        assert_eq!(b["error"], "invalid_config_values");
        let f = b["fields"].as_array().expect("Felder");
        let pfade: Vec<&str> = f.iter().filter_map(|x| x["path"].as_str()).collect();
        for p in [
            "peakShaving.gridImportLimitW",
            "gridConnection.limitKw",
            "gridConnection.phaseLimitA",
            "optimizer.hardFloorSocPct",
            "security.lanTrust",
            "feedInCap.watts",
        ] {
            assert!(pfade.contains(&p), "{uri}: {p} fehlt in {pfade:?}");
        }
        assert_eq!(pfade.len(), 6);
        let peak = f.iter().find(|x| x["path"] == "peakShaving.gridImportLimitW").expect("Peak");
        assert_eq!((&peak["min"], &peak["max"], &peak["unit"]), (&json!(1000), &json!(10_000_000), &json!("W")));
        let m = peak["message"].as_str().expect("Meldung");
        assert!(
            m.contains("Bezugsgrenze am Netzanschluss") && m.contains("25") && m.contains("1.000") && m.contains("10.000.000 W"),
            "{m}"
        );
        assert!(b["detail"].as_str().is_some_and(|d| d.contains("nichts gespeichert") && d.contains(m)), "{b}");
        // Nichts halb gespeichert: auch der gültige Wert daneben nicht.
        assert_eq!(*ctx.config.effective(), vorher, "{uri}");
        assert_eq!(std::fs::read(dir.join("config.json")).expect("Datei"), datei, "{uri}");
    }
}

#[tokio::test]
async fn import_lehnt_ungueltige_handregeln_mit_ab() {
    let dir = tmp("regeln");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let (s, b) = post(
        &app,
        "/api/config/import",
        json!({"config": {"meterPollMs": 2000, "schedule": {"rules": [{"id": "r1", "target": "gridSetpointW", "value": "viel"}]}}}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    assert!(b["fields"][0]["path"].as_str().is_some_and(|p| p.starts_with("schedule.rules")), "{b}");
}

#[tokio::test]
async fn gueltige_und_geleerte_werte_werden_gespeichert() {
    let dir = tmp("gueltig");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "peakShaving": {"enabled": true, "gridImportLimitW": 25000} }));
    let (s, b) =
        post(&app, "/api/config", json!({"config": {"apiToken": TOKEN, "peakShaving": {"enabled": true, "gridImportLimitW": 1000}}})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.effective()["peakShaving"]["gridImportLimitW"], 1000);
    let (s, b) =
        post(&app, "/api/config", json!({"config": {"apiToken": TOKEN, "peakShaving": {"enabled": false, "gridImportLimitW": null}}}))
            .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.effective()["peakShaving"]["gridImportLimitW"], Value::Null);
}

/// Laden bereinigt weiter, aber sichtbar: als Systemhinweis im Status, bis ein gültiger Stand gespeichert ist.
#[tokio::test]
async fn bereinigter_wert_steht_als_systemhinweis_im_status() {
    let dir = tmp("hinweis");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "gridConnection": {"limitKw": 1.5} }));
    assert_eq!(ctx.config.effective()["gridConnection"]["limitKw"], 2, "Grenze bleibt");
    let hinweis = |b: &Value| b["systemWarnings"].as_array().and_then(|a| a.iter().find(|w| w["id"] == "config_values").cloned());
    let (_, _, b) = call(&app, Method::GET, "/api/status", None, &[]).await;
    let h = hinweis(&b).unwrap_or_else(|| panic!("kein Hinweis: {}", b["systemWarnings"]));
    assert_eq!(h["severity"], "error");
    assert!(h["message"].as_str().is_some_and(|m| m.contains("Netzanschluss") && m.contains("kW")), "{h}");
    let (s, _) = post(&app, "/api/config", json!({"config": {"apiToken": TOKEN, "gridConnection": {"limitKw": 30}}})).await;
    assert_eq!(s, StatusCode::OK);
    let (_, _, b) = call(&app, Method::GET, "/api/status", None, &[]).await;
    assert!(hinweis(&b).is_none(), "{}", b["systemWarnings"]);
}

/// Ein fremdes Speichern macht den Ersatzwert nicht zum Kundenwert; erst die Bestätigung genau dieses Felds beendet den Hinweis.
#[tokio::test]
async fn ersatzwert_bleibt_offen_bis_das_feld_bestaetigt_ist() {
    let dir = tmp("offen");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "gridConnection": {"limitKw": 1.5} }));
    let auth = format!("Bearer {TOKEN}");
    let (_, _, b) = call(&app, Method::GET, "/api/config", None, &[("authorization", &auth)]).await;
    let pfade = |b: &Value| -> Vec<String> {
        b["meta"]["review"].as_array().expect("review").iter().filter_map(|x| x["path"].as_str().map(String::from)).collect()
    };
    assert_eq!(pfade(&b), ["gridConnection.limitKw"], "{b}");
    assert!(b["meta"]["review"][0]["message"].as_str().is_some_and(|m| m.contains("1,5 kW") && m.contains("Zum Schutz gilt 2 kW")), "{b}");
    let mut cfg = b["config"].clone();
    cfg["meterPollMs"] = json!(3000);
    let (s, b) = post(&app, "/api/config", json!({"config": cfg})).await;
    assert_eq!((s, pfade(&b)), (StatusCode::OK, vec!["gridConnection.limitKw".to_string()]), "{b}");
    let (s, b) = post(&app, "/api/config", json!({"config": cfg, "confirmFields": ["gridConnection.limitKw"]})).await;
    assert_eq!((s, pfade(&b).len()), (StatusCode::OK, 0), "{b}");
    let datei: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("Datei")).expect("JSON");
    assert_eq!(datei["gridConnection"]["limitKw"], 2);
}

#[tokio::test]
async fn unbekannter_schaltertext_und_leerer_netzstandard_werden_abgelehnt() {
    let dir = tmp("schalter");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "schedule": {"defaultGridSetpointW": -50} }));
    for (cfg, pfad, text) in [
        (json!({"peakShaving": {"enabled": "aus"}}), "peakShaving.enabled", "ja oder nein"),
        (json!({"schedule": {"defaultGridSetpointW": null}}), "schedule.defaultGridSetpointW", "nicht leer"),
        (json!({"schedule": {"defaultGridSetpointW": ""}}), "schedule.defaultGridSetpointW", "nicht leer"),
    ] {
        let (s, b) = post(&app, "/api/config", json!({"config": cfg})).await;
        assert_eq!((s, &b["fields"][0]["path"]), (StatusCode::BAD_REQUEST, &json!(pfad)), "{b}");
        assert!(b["fields"][0]["message"].as_str().is_some_and(|m| m.contains(text)), "{b}");
    }
    // Bestand ohne Standard bleibt speicherbar.
    let dir = tmp("bestand-null");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "schedule": {"defaultGridSetpointW": null} }));
    let (s, b) =
        post(&app, "/api/config", json!({"config": {"apiToken": TOKEN, "meterPollMs": 3000, "schedule": {"defaultGridSetpointW": null}}}))
            .await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

fn datei(dir: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("Datei")).expect("JSON")
}

/// D1-7: Auch ein Import mit Handregeln leert den Netz-Standard nicht. R2-2-5: Er scheitert aber auch nicht mehr an einer
/// Sicherung ohne ihn. Der leere Wert der Datei gilt als nicht vorhanden, der Wert der Box bleibt, und die Antwort sagt das.
#[tokio::test]
async fn import_mit_handregeln_leert_den_netzstandard_nicht() {
    let dir = tmp("import-standard");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "schedule": {"defaultGridSetpointW": -50} }));
    for leer in [json!(null), json!("")] {
        let sicherung = json!({"meterPollMs": 3000, "schedule": {"defaultGridSetpointW": leer, "rules": []}});
        let (s, b) = post(&app, "/api/config/import", json!({"config": sicherung})).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(ctx.config.effective()["schedule"]["defaultGridSetpointW"], -50);
        assert_eq!(datei(&dir)["schedule"]["defaultGridSetpointW"], -50);
        assert!(b["hint"].as_str().is_some_and(|h| h.contains("Netz-Standard") && h.contains("bleibt") && h.contains("-50 W")), "{b}");
    }
}

/// R3-2-4: Fehlt der Netz-Standard in der Sicherung ganz (die andere Box hatte nie einen gesetzt), gilt dasselbe wie für einen
/// leeren: Der Eintrag dieser Box bleibt, wie er ist, und die Antwort sagt es. Bisher ersetzte still die Werksvorgabe von -40 W den
/// Wert der Box, obwohl das Änderungsprotokoll „es bleibt der Wert der Box“ verspricht.
#[tokio::test]
async fn import_ohne_netzstandard_feld_laesst_den_eintrag_der_box() {
    let sicherungen = [("feld", json!({"meterPollMs": 3000, "schedule": {"rules": []}})), ("abschnitt", json!({"meterPollMs": 3000}))];
    for (name, sicherung) in sicherungen {
        let dir = tmp(&format!("import-fehlt-{name}"));
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "schedule": {"defaultGridSetpointW": -50} }));
        let (s, b) = post(&app, "/api/config/import", json!({"config": sicherung})).await;
        assert_eq!(s, StatusCode::OK, "{name}: {b}");
        assert_eq!(ctx.config.effective()["meterPollMs"], 3000, "{name}: der Rest der Sicherung kommt an");
        assert_eq!(ctx.config.effective()["schedule"]["defaultGridSetpointW"], -50, "{name}");
        assert_eq!(datei(&dir)["schedule"]["defaultGridSetpointW"], -50, "{name}");
        assert!(
            b["hint"].as_str().is_some_and(|h| h.contains("Netz-Standard") && h.contains("bleibt") && h.contains("-50 W")),
            "{name}: {b}"
        );
    }
    // Ein Bestand ohne Netz-Standard bleibt ebenfalls, wie er ist: Es ändert sich nichts, also kein Hinweis.
    let dir = tmp("import-fehlt-bestand");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "schedule": {"defaultGridSetpointW": null} }));
    let (s, b) = post(&app, "/api/config/import", json!({"config": {"meterPollMs": 3000, "schedule": {"rules": []}}})).await;
    assert_eq!((s, &b["hint"]), (StatusCode::OK, &Value::Null), "{b}");
    assert!(datei(&dir)["schedule"].get("defaultGridSetpointW").is_some_and(Value::is_null), "{}", datei(&dir)["schedule"]);
    // Frische Box: Es galt die Werksvorgabe und gilt weiter, kein Hinweis.
    let dir = tmp("import-fehlt-frisch");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let (s, b) = post(&app, "/api/config/import", json!({"config": {"meterPollMs": 3000, "schedule": {"rules": []}}})).await;
    assert_eq!((s, &b["hint"]), (StatusCode::OK, &Value::Null), "{b}");
    assert_eq!(ctx.config.effective()["schedule"]["defaultGridSetpointW"], -40);
    assert!(datei(&dir)["schedule"].get("defaultGridSetpointW").is_none(), "{}", datei(&dir)["schedule"]);
}

/// R2-2-5: Geräte-Tausch. Die alte Box hatte keinen Netz-Standard, die neue ist frisch. Bisher: 400, nichts kam an, auch
/// Lizenz, Schlüssel und VPN-Profile nicht. Jetzt gilt die Werksvorgabe, mit Hinweis.
#[tokio::test]
async fn sicherung_ohne_netzstandard_laesst_sich_auf_frischer_box_einspielen() {
    let dir = tmp("import-frisch");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let sicherung = json!({"meterPollMs": 3000, "schedule": {"defaultGridSetpointW": null, "rules": []}});
    let (s, b) = post(&app, "/api/config/import", json!({"config": sicherung})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.effective()["meterPollMs"], 3000, "der Rest der Sicherung kommt an");
    assert_eq!(ctx.config.effective()["schedule"]["defaultGridSetpointW"], -40, "Werksvorgabe");
    assert!(datei(&dir)["schedule"].get("defaultGridSetpointW").is_none(), "{}", datei(&dir)["schedule"]);
    assert!(b["hint"].as_str().is_some_and(|h| h.contains("Netz-Standard") && h.contains("Werksvorgabe") && h.contains("-40 W")), "{b}");
    // Eine Sicherung mit Netz-Standard kommt ohne Hinweis an.
    let (s, b) = post(&app, "/api/config/import", json!({"config": {"schedule": {"defaultGridSetpointW": -120, "rules": []}}})).await;
    assert_eq!((s, &b["hint"]), (StatusCode::OK, &Value::Null), "{b}");
    assert_eq!(ctx.config.effective()["schedule"]["defaultGridSetpointW"], -120);
}

/// Ein Bestand ohne Netz-Standard bleibt beim Import, wie er ist: Es ändert sich nichts, also auch kein Hinweis.
#[tokio::test]
async fn import_in_bestand_ohne_netzstandard_aendert_nichts() {
    let dir = tmp("import-bestand-null");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "schedule": {"defaultGridSetpointW": null} }));
    let (s, b) = post(&app, "/api/config/import", json!({"config": {"schedule": {"defaultGridSetpointW": null, "rules": []}}})).await;
    assert_eq!((s, &b["hint"]), (StatusCode::OK, &Value::Null), "{b}");
    let d = datei(&dir);
    assert!(d["schedule"].get("defaultGridSetpointW").is_some_and(Value::is_null), "{}", d["schedule"]);
}

/// D1-5: Die Meldung nennt, was bei einem Steuerschalter erlaubt ist.
#[tokio::test]
async fn steuerschalter_als_text_wird_mit_klarer_meldung_abgelehnt() {
    let dir = tmp("steuerschalter");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    for wert in [json!("true"), json!(1)] {
        let (s, b) = post(&app, "/api/config", json!({"config": {"apiToken": TOKEN, "sma": {"controlEnabled": wert}}})).await;
        assert_eq!((s, &b["fields"][0]["path"]), (StatusCode::BAD_REQUEST, &json!("sma.controlEnabled")), "{b}");
        assert!(b["fields"][0]["message"].as_str().is_some_and(|m| m.contains("nur true oder false")), "{b}");
    }
}
