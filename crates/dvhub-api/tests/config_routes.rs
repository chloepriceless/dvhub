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

#[tokio::test]
async fn lesen_geschwaerzt_und_speichern() {
    let dir = tmp("lesen");
    let (ctx, app) = setup(
        &dir,
        json!({ "apiToken": TOKEN, "mqtt": { "brokerUrl": "mqtt://user:pass@b.example:1883", "password": "geheim" }, "victron": { "host": "192.168.1.9" } }),
    );
    let (s, _, b) = call(&app, Method::GET, "/api/config", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["config"]["apiToken"], "***");
    assert_eq!(b["config"]["mqtt"], json!({ "brokerUrl": "mqtt://***:***@b.example:1883", "password": "***" }));
    assert_eq!(b["meta"]["exists"], true);
    let man =
        b["definition"]["fields"].as_array().expect("felder").iter().find(|f| f["path"] == "manufacturer").cloned().expect("hersteller");
    assert_eq!(man["options"], json!([{ "value": "victron", "label": "Victron", "beta": false }]));
    assert!(b["definition"]["restartSensitivePrefixes"].as_array().is_some_and(|a| a.len() > 5));

    // Geschwärzten Stand zurückschicken + Host ändern: Geheimnisse bleiben, Pfad geändert, Neustart nötig.
    let mut cfg = b["config"].clone();
    cfg["victron"]["host"] = json!("192.168.1.10");
    let (s, _, r) = call(&app, Method::POST, "/api/config", Some(json!({ "config": cfg })), &[]).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["changedPaths"], json!(["victron.host"]));
    assert_eq!(r["restartRequired"], true);
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("datei")).expect("json");
    assert_eq!(disk["apiToken"], TOKEN);
    assert_eq!(disk["mqtt"]["password"], "geheim");
    assert_eq!(disk["mqtt"]["brokerUrl"], "mqtt://user:pass@b.example:1883");
    assert_eq!(ctx.config.current().raw_config["victron"]["host"], "192.168.1.10");
    assert!(ctx.events.recent(20).iter().any(|e| e.event == "config_saved"));
    // Node `applyLoadedConfig` → `applySystemTimeZone(cfg)`: die Zone steht auch in optimizer/epex.
    assert_eq!(ctx.config.current().effective_config["optimizer"]["timezone"], "Europe/Berlin");
    assert_eq!(ctx.config.current().effective_config["epex"]["timezone"], "Europe/Berlin");

    // Ohne `apiToken` im Körper bleibt das Token der Box (Node setzt den Platzhalter ein).
    let (s, _, r) =
        call(&app, Method::POST, "/api/config", Some(json!({ "config": { "victron": { "host": "192.168.1.11" } } })), &[]).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("datei")).expect("json");
    assert_eq!(disk["apiToken"], TOKEN);
}

#[tokio::test]
async fn ablehnungen() {
    let dir = tmp("ablehnung");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let post = |v: Value| call(&app, Method::POST, "/api/config", Some(v), &[]);
    let (s, _, b) = post(json!({ "x": 1 })).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "config object required" })));
    let (s, _, b) = post(json!({ "config": { "boese": 1 } })).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "unknown_config_paths", "paths": ["boese"] })));
    let (s, _, b) = post(json!({ "config": { "apiToken": "kurz" } })).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("token_too_short")));
    let (s, _, b) = post(json!({ "config": { "epex": { "priceApiUrl": "https://10.0.0.1/x" } } })).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid_epex_price_api_url")));
    let (s, _, b) = post(json!({ "config": { "optimizer": { "allowGridCharge": true } } })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(b["error"], "legal_gate_flip_requires_confirmation");
    assert_eq!(b["paths"], json!(["optimizer.allowGridCharge"]));
    let (s, _, _) = call(
        &app,
        Method::POST,
        "/api/config",
        Some(json!({ "config": { "optimizer": { "allowGridCharge": true } } })),
        &[("x-confirm-legal-gate", "true")],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // Basis-Abgleich: die Box hat allowGridCharge inzwischen true, die Eingabe will false auf Basis false → Konflikt.
    let (s, _, b) = post(json!({ "config": { "optimizer": { "allowGridCharge": false, "x": 2 } }, "base": { "optimizer": { "allowGridCharge": false, "x": 1 } } })).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    // Gleich wie die Basis = vom Nutzer nicht geändert → Box-Wert gilt; nur `x` (Box hat keins) ist ein Konflikt.
    assert_eq!(b["conflicts"], json!([{ "path": "optimizer.x", "yours": 2, "base": 1 }]));
    let (s, _, b) = call(&app, Method::POST, "/api/config", None, &[]).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("config object required")));
}

#[tokio::test]
async fn export_verschluesselt_und_import() {
    let dir = tmp("export");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "mqtt": { "password": "mqtt-pw" } }));
    let (s, h, b) = call(&app, Method::GET, "/api/config/export", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get("content-disposition").map(|v| v.as_bytes()), Some(&b"attachment; filename=\"dvhub-config.json\""[..]));
    assert_eq!(b["mqtt"]["password"], "***");
    // Mit Geheimnissen nur mit Token (auch auf der Box selbst).
    let bearer = format!("Bearer {TOKEN}");
    let auth = [("authorization", bearer.as_str())];
    let (s, _, b) = call(&app, Method::POST, "/api/config/export", Some(json!({ "password": "kurz" })), &auth).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("password_too_short")));
    let (s, _, exported) = call(&app, Method::POST, "/api/config/export", Some(json!({ "password": "placeholder-pw" })), &auth).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(exported["_encryptedSecrets"]["paths"], json!(["mqtt.password", "apiToken"]));

    // Auf einer zweiten Box importieren: Geheimnis kommt zurück, falsches Passwort scheitert.
    let dir2 = tmp("import");
    let (_c2, app2) = setup(&dir2, json!({ "apiToken": TOKEN }));
    let (s, _, b) = call(&app2, Method::POST, "/api/config/import", Some(json!({ "config": exported, "password": "falsch!!" })), &[]).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("secrets_password_invalid")));
    let (s, _, b) =
        call(&app2, Method::POST, "/api/config/import", Some(json!({ "config": exported, "password": "placeholder-pw" })), &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(dir2.join("config.json")).expect("datei")).expect("json");
    assert_eq!(disk["mqtt"]["password"], "mqtt-pw");
    assert_eq!(disk["apiToken"], TOKEN);
}

#[tokio::test]
async fn einrichtung() {
    let dir = tmp("setup");
    let (ctx, app) = setup(&dir, Value::Null);
    assert!(ctx.config.current().needs_setup);
    let (s, _, b) = call(&app, Method::GET, "/api/setup/state", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["needsSetup"], true);
    assert_eq!(b["manufacturer"], "victron");
    let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(json!({ "victronHost": "http://x" })), &[]).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid_victron_host")));
    let (s, _, b) = call(
        &app,
        Method::POST,
        "/api/setup/complete",
        Some(json!({ "victronHost": " 192.168.1.20 ", "location": { "latitude": "52.5", "longitude": 13.4 } })),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["redirect"], "/");
    let raw = ctx.config.current().raw_config.clone();
    assert_eq!(raw["victron"]["host"], "192.168.1.20");
    assert_eq!(raw["forecast"]["location"]["latitude"], 52.5);
    assert_eq!(raw["setupCompleted"], true);
    let c = ctx.config.current();
    assert!(
        !c.needs_setup,
        "Fenster zu: exists={} valid={} err={:?} sc={}",
        c.exists, c.valid, c.parse_error, c.persisted_config["setupCompleted"]
    );
    let (s, h, b) = call(&app, Method::POST, "/api/setup/complete", Some(json!({ "victronHost": "1.2.3.4" })), &[]).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("setup_already_completed")), "{h:?}");
}

/// Folgen des Speicherns über die Ports wie Node `saveAndApplyConfig` + `config-routes.js` –
/// Folge-Dienste (`licenseService.syncProActive` & Co.) mit den geänderten Pfaden, EOS-Neuplan bei Planer-Feldern,
/// Zeitplan-Regeln von Hand in Export und Import, Hinweis „Anlage über dem Tarif“ aus der Lizenz.
#[tokio::test]
async fn folgen_des_speicherns_ueber_ports() {
    use dvhub_core::ports::{ConfigSaved, EosReplan, LicenseStatus, LicenseView, ScheduleRules};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Saved(Mutex<Vec<Vec<String>>>);
    impl ConfigSaved for Saved {
        fn after_save(&self, changed: &[String], effective: &Value) {
            assert!(effective.is_object(), "effektive Konfig fehlt");
            self.0.lock().expect("sperre").push(changed.to_vec());
        }
    }
    #[derive(Default)]
    struct Replan(Mutex<Vec<String>>);
    impl EosReplan for Replan {
        fn request_replan(&self, reason: &str) {
            self.0.lock().expect("sperre").push(reason.to_string());
        }
    }
    #[derive(Default)]
    struct Rules(Mutex<Vec<Value>>);
    #[async_trait::async_trait]
    impl ScheduleRules for Rules {
        async fn manual_rules(&self) -> Option<Vec<Value>> {
            Some(vec![json!({ "id": "hand-1", "target": "gridSetpointW", "value": -500 })])
        }
        async fn replace_manual_rules(&self, rules: &[Value]) -> Option<dvhub_core::ports::ReplacedRules> {
            *self.0.lock().expect("sperre") = rules.to_vec();
            Some(dvhub_core::ports::ReplacedRules { count: rules.len(), persisted: rules.iter().all(|r| r["id"] != "platte-voll") })
        }
    }
    struct Lic;
    impl LicenseView for Lic {
        fn status(&self) -> LicenseStatus {
            LicenseStatus::default()
        }
        fn kwp(&self) -> Option<(f64, f64)> {
            Some((10.0, 12.5))
        }
    }

    let dir = tmp("folgen");
    // Vorhandene Abschnitte: sonst meldet `collectChangedPaths` nur den Elternpfad (`optimizer`), und den nimmt
    // Node `configChangeNeedsEosReplan` nicht (Präfix `optimizer.`).
    let start = json!({ "apiToken": TOKEN, "victron": { "host": "192.168.1.8" }, "optimizer": { "batteryCapacityWh": 10000 } });
    std::fs::write(dir.join("config.json"), start.to_string()).expect("config");
    let her = dir.join("hersteller");
    std::fs::create_dir_all(&her).expect("hersteller");
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, her.join("victron.json")).expect("victron.json");
    let loaded = dvhub_config::load_config_file(dir.join("config.json")).expect("laden");
    let mut ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(0)), Paths::for_tests(&dir));
    ctx.license = Arc::new(Lic);
    let saved = Arc::new(Saved::default());
    let replan = Arc::new(Replan::default());
    let rules = Arc::new(Rules::default());
    ctx.ports.config_saved.add("test", saved.clone());
    ctx.ports.eos_replan.install(replan.clone());
    ctx.ports.schedule_rules.install(rules.clone());
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
    let app = dvhub_api::server::wrap(t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback), ctx.clone(), None);

    // Nicht-Planer-Feld: Folge-Dienst ja, Neuplan nein, Tarif-Hinweis aus LicenseView::kwp.
    let (s, _, r) = call(
        &app,
        Method::POST,
        "/api/config",
        Some(json!({ "config": { "victron": { "host": "192.168.1.9" }, "optimizer": { "batteryCapacityWh": 10000 } } })),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(saved.0.lock().expect("sperre").clone(), vec![vec!["victron.host".to_string()]]);
    assert!(replan.0.lock().expect("sperre").is_empty());
    assert_eq!(r["licenseCapWarning"]["maxKwp"], json!(10));
    assert_eq!(r["licenseCapWarning"]["systemKwp"], json!(12.5));
    assert_eq!(
        r["licenseCapWarning"]["message"],
        "Konfigurierte PV-Leistung (12.5 kWp) übersteigt den Lizenz-Tarif (10 kWp). Solange das so ist, sind die Pro-Funktionen aus, auch die Steuerung durch EOS. Anzeige und Prognose rechnen mit 10 kWp."
    );

    // Planer-Feld: Neuplan mit Grund `config` (Node `requestEosReplanAfterSave(ctx, 'config')`).
    let (s, _, r) = call(
        &app,
        Method::POST,
        "/api/config",
        Some(json!({ "config": { "victron": { "host": "192.168.1.9" }, "optimizer": { "batteryCapacityWh": 20000 } } })),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(replan.0.lock().expect("sperre").clone(), vec!["config".to_string()]);
    assert_eq!(saved.0.lock().expect("sperre").len(), 2);

    // Export trägt die Regeln von Hand in `schedule.rules` (Node `getManualScheduleRules`).
    let (s, _, e) = call(&app, Method::GET, "/api/config/export", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(e["schedule"]["rules"], json!([{ "id": "hand-1", "target": "gridSetpointW", "value": -500 }]));

    // Import ersetzt sie (Node `replaceManualScheduleRules`) und protokolliert die Anzahl.
    let imported = json!([{ "id": "neu", "target": "minSocPct", "value": 20 }, { "id": "neu2", "target": "minSocPct", "value": 30 }]);
    let (s, _, r) =
        call(&app, Method::POST, "/api/config/import", Some(json!({ "config": { "victron": { "host": "192.168.1.9" }, "optimizer": { "batteryCapacityWh": 20000 }, "schedule": { "rules": imported.clone() } } })),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(Value::Array(rules.0.lock().expect("sperre").clone()), imported);
    let ev = ctx.events.recent(50);
    let e = ev.iter().find(|e| e.event == "config_import_schedule_rules").expect("Ereignis config_import_schedule_rules");
    assert_eq!(e.details["count"], 2);
    assert!(r.get("persisted").is_none(), "{r}");

    // QUER-20: Regeldatei nicht schreibbar → die Antwort sagt, dass die Regeln nur bis zum Neustart gelten.
    let body = json!({ "config": { "victron": { "host": "192.168.1.9" }, "schedule": { "rules": [{ "id": "platte-voll", "target": "minSocPct", "value": 20 }] } } });
    let (s, _, r) = call(&app, Method::POST, "/api/config/import", Some(body), &[]).await;
    assert_eq!((s, &r["persisted"]), (StatusCode::OK, &json!(false)), "{r}");
    assert!(r["notice"].as_str().is_some_and(|t| t.contains("bis zum Neustart")), "{r}");
}

#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn geraetetausch_nimmt_schluessel_zurueck_bevor_config_oder_regeln_wechseln() {
    let dir = tmp("tausch-rollback");
    let (ctx, app) = setup(&dir, json!({"apiToken": TOKEN,"victron":{"host":"192.168.1.8"}}));
    let before = std::fs::read(dir.join("config.json")).unwrap();
    let tls = dir.join("tls");
    std::fs::create_dir_all(tls.join("key.pem")).unwrap();
    std::fs::write(tls.join("cert.pem"), "alt").unwrap();
    let files = json!({"config/tls/cert.pem":"bmV1","config/tls/key.pem":"YWJj"});
    let passphrase = format!("test-geraetetausch-{}", std::process::id());
    let blob = dvhub_api::config_secrets_crypto::encrypt_secrets(&json!({}), &passphrase, files.as_object(), None).unwrap().unwrap();
    let body = json!({"migrate":true,"password":passphrase,"config":{"_encryptedSecrets":blob,"victron":{"host":"192.168.1.9"}}});
    let auth = format!("Bearer {TOKEN}");
    let (status, _, v) = call(&app, Method::POST, "/api/config/import", Some(body.clone()), &[("authorization", &auth)]).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert_eq!(v["error"], "migration_files_failed");
    assert_eq!(std::fs::read(dir.join("config.json")).unwrap(), before);
    assert_eq!(ctx.config.current().raw_config["victron"]["host"], "192.168.1.8");
    assert_eq!(std::fs::read(tls.join("cert.pem")).unwrap(), b"alt");
    assert_eq!(std::fs::read_dir(&tls).unwrap().count(), 2);
    std::fs::remove_dir(tls.join("key.pem")).unwrap();
    // Alle Schlüssel sind installiert, aber das anschließende Speichern der Konfiguration scheitert.
    let blocker = dir.join("config.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let (status, _, v) = call(&app, Method::POST, "/api/config/import", Some(body.clone()), &[("authorization", &auth)]).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert_eq!(std::fs::read(dir.join("config.json")).unwrap(), before);
    assert_eq!(ctx.config.current().raw_config["victron"]["host"], "192.168.1.8");
    assert_eq!(std::fs::read(tls.join("cert.pem")).unwrap(), b"alt");
    assert_eq!(std::fs::read_dir(&tls).unwrap().count(), 1);
    std::fs::remove_dir(blocker).unwrap();
    let (status, _, v) = call(&app, Method::POST, "/api/config/import", Some(body), &[("authorization", &auth)]).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(std::fs::read(tls.join("cert.pem")).unwrap(), b"neu");
    assert_eq!(std::fs::read(tls.join("key.pem")).unwrap(), b"abc");
    assert_eq!(ctx.config.current().raw_config["victron"]["host"], "192.168.1.9");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Issue #59: Assistent und Einstellungen bekommen aus einer Quelle alle Profile, auch auf stable; Beta ist gekennzeichnet.
#[tokio::test]
async fn alle_hersteller_in_assistent_und_einstellungen() {
    let dir = tmp("assistent");
    std::fs::create_dir_all(dir.join("hersteller")).expect("hersteller");
    std::fs::write(dir.join("hersteller/probe.json"), r#"{"label":"Probe","beta":true}"#).expect("profil");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let (s, _, b) = call(&app, Method::GET, "/api/config", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    let fields = b["definition"]["fields"].as_array().expect("felder");
    let field = |p: &str| fields.iter().find(|f| f["path"] == p).cloned().expect("feld");
    let man = field("manufacturer");
    let victron = json!({ "value": "victron", "label": "Victron", "beta": false });
    assert_eq!(man["options"], json!([{ "value": "probe", "label": "Probe (Beta)", "beta": true }, victron]));
    assert!(man["betaHint"].as_str().is_some_and(|t| t.starts_with("Beta: noch nicht an echter Hardware getestet.")), "{man}");
    // Welche Felder ein Profil zeigt, entscheidet public/connection-setup.js.
    assert_eq!(field("victron.mqtt.broker")["setup"], json!({ "stepId": "transport", "order": 30 }));
    assert_eq!(field("victron.mqtt.topicPrefix")["setup"], json!({ "stepId": "transport", "order": 31 }));
}

/// Lange Namen stehen ganz in der Liste, „(Beta)“ genau einmal (Review 1.1.1, Befund 7).
#[tokio::test]
async fn lange_namen_ganz_und_beta_einmal() {
    let dir = tmp("langname");
    std::fs::create_dir_all(dir.join("hersteller")).expect("hersteller");
    let quelle = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/hersteller");
    let mut erwartet = Vec::new();
    for e in std::fs::read_dir(quelle).expect("profile").flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')) {
        let text = std::fs::read_to_string(e.path()).expect("profil");
        let label = serde_json::from_str::<Value>(&text).expect("json")["label"].as_str().expect("label").to_string();
        std::fs::write(dir.join("hersteller").join(e.file_name()), json!({ "label": label, "beta": true }).to_string()).expect("kopie");
        erwartet.push(format!("{} (Beta)", label.strip_suffix(" (Beta)").unwrap_or(&label)));
    }
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let (_, _, b) = call(&app, Method::GET, "/api/config", None, &[]).await;
    let fields = b["definition"]["fields"].as_array().expect("felder");
    let man = fields.iter().find(|f| f["path"] == "manufacturer").expect("feld");
    let namen: Vec<&str> = man["options"].as_array().expect("liste").iter().filter_map(|o| o["label"].as_str()).collect();
    for e in &erwartet {
        assert!(namen.contains(&e.as_str()), "{e} fehlt in {namen:?}");
    }
}

/// Issue #59: nicht ladbare Profile werden nicht angeboten; ein schon eingestelltes bleibt sichtbar, mit Fehler.
#[tokio::test]
async fn kaputte_profile_nicht_angeboten() {
    let dir = tmp("kaputtprofil");
    std::fs::create_dir_all(dir.join("hersteller")).expect("hersteller");
    std::fs::write(dir.join("hersteller/murks.json"), "{ kein json").expect("profil");
    std::fs::write(dir.join("hersteller/funk.json"), r#"{"label":"Funk","beta":true,"victron":{"transport":"rauchzeichen"}}"#)
        .expect("profil");
    let options = |b: &Value| {
        b["definition"]["fields"].as_array().expect("felder").iter().find(|f| f["path"] == "manufacturer").expect("feld")["options"].clone()
    };
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    let (_, _, b) = call(&app, Method::GET, "/api/config", None, &[]).await;
    assert_eq!(options(&b), json!([{ "value": "victron", "label": "Victron", "beta": false }]));
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "manufacturer": "funk" }));
    let (_, _, b) = call(&app, Method::GET, "/api/config", None, &[("authorization", &format!("Bearer {TOKEN}"))]).await;
    let o = options(&b);
    assert_eq!((o[0]["value"].clone(), o[0]["label"].clone()), (json!("funk"), json!("Funk (Beta) (Profil fehlerhaft)")), "{o}");
    assert!(o[0]["error"].as_str().is_some_and(|e| !e.is_empty()), "{o}");
    assert_eq!(o.as_array().map(Vec::len), Some(2), "{o}");
}

/// Issue #59: die Ersteinrichtung (`/`) bekommt alle Hersteller und speichert die gewählte Verbindung.
#[tokio::test]
async fn einrichtung_mit_hersteller() {
    let profiles = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir.join("hersteller")).expect("hersteller");
        for id in ["sofar", "bridge-mqtt", "dvhub-mqtt"] {
            let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../dvhub/hersteller/{id}.json"));
            std::fs::copy(from, dir.join(format!("hersteller/{id}.json"))).expect("profil");
        }
    };
    let dir = tmp("setup-sofar");
    profiles(&dir);
    let (ctx, app) = setup(&dir, Value::Null);
    let (_, _, b) = call(&app, Method::GET, "/api/setup/state", None, &[]).await;
    let ids: Vec<&str> = b["manufacturers"].as_array().expect("hersteller").iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(ids, ["bridge-mqtt", "dvhub-mqtt", "sofar", "victron"]);
    assert!(b["betaHint"].as_str().is_some_and(|h| h.starts_with("Beta:")), "{b}");
    for (body, err) in [
        (json!({ "manufacturer": "gibtsnicht", "victronHost": "h" }), "invalid_manufacturer"),
        (json!({ "manufacturer": "../victron", "victronHost": "h" }), "invalid_manufacturer"),
        (json!({ "manufacturer": "sofar" }), "invalid_victron_host"),
        (json!({ "manufacturer": "sofar", "mqttBroker": "mqtt://broker.local" }), "invalid_victron_host"),
        (json!({ "manufacturer": "bridge-mqtt" }), "invalid_victron_host"),
        (json!({ "manufacturer": "bridge-mqtt", "mqttBroker": "192.168.1.5" }), "invalid_mqtt_broker"),
    ] {
        let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body.clone()), &[]).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!(err)), "{body}");
    }
    let body = json!({ "manufacturer": "sofar", "victronHost": "192.168.1.30", "mqttBroker": "mqtt://versteckt" });
    let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body), &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let raw = ctx.config.current().raw_config.clone();
    assert_eq!((raw["manufacturer"].clone(), raw["victron"].clone()), (json!("sofar"), json!({ "host": "192.168.1.30" })));
    assert!(!ctx.config.current().needs_setup);

    for (id, body, victron) in [
        ("bridge-mqtt", json!({ "mqttBroker": " mqtt://broker.local:1883 " }), json!({ "mqtt": { "broker": "mqtt://broker.local:1883" } })),
        ("dvhub-mqtt", json!({ "victronHost": "egal", "topicPrefix": "haus" }), json!({ "mqtt": { "topicPrefix": "haus" } })),
    ] {
        let dir = tmp(&format!("setup-{id}"));
        profiles(&dir);
        let (ctx, app) = setup(&dir, Value::Null);
        let mut body = body;
        body["manufacturer"] = json!(id);
        let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body), &[]).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let c = ctx.config.current();
        assert_eq!((c.raw_config["manufacturer"].clone(), c.raw_config["victron"].clone()), (json!(id), victron));
        assert!(c.valid && !c.needs_setup, "{:?}", c.parse_error);
    }
}

/// Issue #58: eine alte, heute abgelehnte EOS-Adresse steuert nichts mehr und darf das Speichern nicht blockieren.
#[tokio::test]
async fn alte_eos_adresse_blockiert_nicht() {
    let dir = tmp("altadresse");
    let old = json!({ "url": "http://eos:8503" });
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "victron": { "host": "h" }, "optimizer": { "eosProxy": old } }));
    let bearer = format!("Bearer {TOKEN}");
    let save = |url: &str, port: u16| json!({ "config": { "httpPort": port, "victron": { "host": "h" }, "optimizer": { "eosProxy": { "url": url } } } });
    let (s, _, b) = call(&app, Method::POST, "/api/config", Some(save("http://eos:8503", 8081)), &[("authorization", &bearer)]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.current().raw_config["httpPort"], 8081);
    assert_eq!(ctx.config.current().raw_config["optimizer"]["eosProxy"]["url"], "http://eos:8503");
    // Geänderte Werte werden weiter geprüft.
    let (s, _, b) = call(&app, Method::POST, "/api/config", Some(save("http://example.com", 8081)), &[("authorization", &bearer)]).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid_eos_proxy_url")));
}

/// Issue #59: Hersteller und MQTT-Felder gibt es nur bei echter Ersteinrichtung; dort gelten die sichtbaren Felder.
#[tokio::test]
async fn einrichtung_hersteller_nur_beim_ersten_mal() {
    let profiles = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir.join("hersteller")).expect("hersteller");
        for id in ["bridge-mqtt", "dvhub-mqtt"] {
            let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../dvhub/hersteller/{id}.json"));
            std::fs::copy(from, dir.join(format!("hersteller/{id}.json"))).expect("profil");
        }
    };
    // Fertige Box, die nur ihr Profil verloren hat bzw. eine ungültige ID trägt: wie bisher, Hersteller bleibt.
    for id in ["sofar", "sofar.v2"] {
        let dir = tmp(&format!("verloren-{id}"));
        profiles(&dir);
        let (ctx, app) = setup(&dir, json!({ "manufacturer": id, "victron": { "host": "h" } }));
        assert!(ctx.config.current().needs_setup);
        let (_, _, b) = call(&app, Method::GET, "/api/setup/state", None, &[]).await;
        assert_eq!(b["chooseManufacturer"], false, "{id}");
        for key in ["manufacturer", "mqttBroker", "topicPrefix"] {
            let body = json!({ "victronHost": "h2", key: "victron" });
            let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body), &[]).await;
            assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("first_setup_only")), "{id} {key}");
        }
        assert_eq!(ctx.config.current().raw_config["victron"]["host"], "h");
        let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(json!({ "victronHost": "h2" })), &[]).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(ctx.config.current().raw_config["manufacturer"], id);
    }
    // Ersteinrichtung mit vorhandenen MQTT-Werten.
    let mqtt = json!({ "broker": "mqtt://alt:1883", "username": "u", "password": "p", "topicPrefix": "alt" });
    for (broker, kept) in [("mqtt://alt:1883", true), ("mqtt://neu:1883", false), ("", false)] {
        let dir = tmp(&format!("zugang-{}", broker.len() + usize::from(kept)));
        profiles(&dir);
        let (ctx, app) =
            setup(&dir, json!({ "setupCompleted": false, "manufacturer": "bridge-mqtt", "victron": { "host": "h", "mqtt": mqtt } }));
        let (_, _, b) = call(&app, Method::GET, "/api/setup/state", None, &[]).await;
        assert_eq!(b["chooseManufacturer"], true);
        for bad in [json!({ "mqttBroker": "ws:b" }), json!({ "mqttBroker": "mqtt://b:0" }), json!({ "topicPrefix": "haus/#" })] {
            let mut body = bad;
            body["manufacturer"] = json!("dvhub-mqtt");
            let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body.clone()), &[]).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{body} {b}");
        }
        let body = json!({ "manufacturer": "bridge-mqtt", "victronHost": "h", "mqttBroker": broker });
        let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body), &[]).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let now = ctx.config.current().raw_config["victron"]["mqtt"].clone();
        assert_eq!(now.get("broker").and_then(Value::as_str).unwrap_or(""), broker);
        let has = |k: &str| now.get(k).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
        assert_eq!((has("username"), has("password")), (kept, kept), "{broker}: {now}");
        assert_eq!(now["topicPrefix"], "alt", "bei der Bridge nicht sichtbar, bleibt");
    }
}

/// Box mit MQTT-Profilen und gespeicherten Werten; liefert den Stand nach einer Einrichtung.
async fn einrichten(name: &str, cfg: Value, body: Value) -> (Ctx, Value) {
    let dir = tmp(name);
    std::fs::create_dir_all(dir.join("hersteller")).expect("hersteller");
    for id in ["bridge-mqtt", "dvhub-mqtt"] {
        let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../dvhub/hersteller/{id}.json"));
        std::fs::copy(from, dir.join(format!("hersteller/{id}.json"))).expect("profil");
    }
    let (ctx, app) = setup(&dir, cfg);
    let (s, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(body), &[]).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    (ctx, b)
}

/// Issue #59: ändert die Einrichtung Hersteller, Adresse oder Broker, gehen die MQTT-Zugangsdaten weg, sonst bleiben sie.
#[tokio::test]
async fn einrichtung_zugangsdaten() {
    let mqtt = json!({ "broker": "mqtt://h:1883", "username": "u", "password": "p" });
    let old = |man: &str, done: bool| json!({ "setupCompleted": done, "manufacturer": man, "victron": { "host": "h", "mqtt": mqtt } });
    for (i, (cfg, body, kept)) in [
        (old("bridge-mqtt", false), json!({ "manufacturer": "bridge-mqtt", "victronHost": "h" }), true),
        (old("bridge-mqtt", false), json!({ "manufacturer": "dvhub-mqtt", "mqttBroker": "" }), false),
        (old("bridge-mqtt", false), json!({ "manufacturer": "dvhub-mqtt" }), false),
        // Fertige Box ohne Profil: Aufruf ohne `manufacturer`.
        (old("fehlt", true), json!({ "victronHost": "h2" }), false),
        (old("fehlt", true), json!({ "victronHost": "h" }), true),
    ]
    .into_iter()
    .enumerate()
    {
        let (ctx, _) = einrichten(&format!("zug{i}"), cfg, body.clone()).await;
        let now = ctx.config.current().raw_config["victron"]["mqtt"].clone();
        let has = |k: &str| now.get(k).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
        assert_eq!((has("username"), has("password")), (kept, kept), "{i} {body}: {now}");
    }
}

/// Issue #59: ein kaputtes voreingestelltes Profil sperrt die Ersteinrichtung nicht; fehlende Schlüssel ändern nichts; eine
/// fertige Box ohne Profil erfährt, dass sie weiter eine Einrichtung braucht.
#[tokio::test]
async fn einrichtung_fehlende_felder_und_profil() {
    let (ctx, b) = einrichten(
        "preset",
        json!({ "setupCompleted": false, "manufacturer": "fehlt", "victron": { "host": "h" } }),
        json!({ "manufacturer": "bridge-mqtt", "victronHost": "h" }),
    )
    .await;
    assert_eq!((ctx.config.current().raw_config["manufacturer"].clone(), b["needsSetup"].clone()), (json!("bridge-mqtt"), json!(false)));

    let mqtt = json!({ "broker": "mqtt://alt:1883", "topicPrefix": "alt" });
    let cfg = json!({ "setupCompleted": false, "manufacturer": "dvhub-mqtt", "victron": { "host": "h", "mqtt": mqtt } });
    let (ctx, _) = einrichten("ohne-schluessel", cfg, json!({ "manufacturer": "dvhub-mqtt" })).await;
    assert_eq!(ctx.config.current().raw_config["victron"]["mqtt"], mqtt);

    let dir = tmp("ohne-profil");
    let (_ctx, app) = setup(&dir, json!({ "manufacturer": "fehlt", "victron": { "host": "h" } }));
    let (_, _, b) = call(&app, Method::GET, "/api/setup/state", None, &[]).await;
    assert!(b["profileError"].as_str().is_some_and(|e| !e.is_empty()), "{b}");
    let (_, _, b) = call(&app, Method::POST, "/api/setup/complete", Some(json!({ "victronHost": "h" })), &[]).await;
    assert_eq!(b["needsSetup"], true, "{b}");
}
