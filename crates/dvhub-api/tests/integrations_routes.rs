//! Integrations-, Eingangs- und Discovery-Routen über die ganze Kette mit ersetzten Fremd-Diensten.
//! Erwartungen aus `routes-api.js` / `services/input-push.js` / `services/dataflow.js` @84694cce.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_api::hooks::{HookResult, ServiceHooks, set_service_hooks};
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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

#[derive(Default)]
struct Fake {
    transport: Mutex<Option<Value>>,
    ingested: Mutex<Vec<(String, f64)>>,
    actions: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ServiceHooks for Fake {
    fn transport(&self) -> Option<Value> {
        self.transport.lock().expect("t").clone()
    }
    fn transport_ingest(&self, input: &str, value: f64, _now: i64) -> bool {
        self.ingested.lock().expect("i").push((input.into(), value));
        input != "battery_soc"
    }
    fn pickup(&self, _now: i64) -> Option<Value> {
        Some(json!({
            "flat": { "dvhub_control_grid_setpoint_w": -500, "dvhub_control_source": "eos" },
            "scheduleActive": { "gridSetpointW": -500 },
            "dv": { "dvControlValue": 1, "forcedOff": false },
            "control": { "source": "eos", "values": { "gridSetpointW": { "value": -500, "source": "eos" } } },
            "gridLimit": { "active": false }
        }))
    }
    async fn system_discovery(&self, q: &Value) -> HookResult {
        Ok(if q.get("kind").and_then(Value::as_str) == Some("x") {
            json!({ "ok": false, "error": "unknown_kind" })
        } else {
            json!({ "ok": true, "systems": [] })
        })
    }
    async fn action(&self, name: &str, _args: &Value) -> HookResult {
        self.actions.lock().expect("a").push(name.into());
        match name {
            "mqtt.republishHaDiscovery" => Ok(json!(7)),
            "mqtt.clearHaDiscovery" => Ok(Value::Null),
            _ => Err(dvhub_api::hooks::NOT_AVAILABLE.into()),
        }
    }
}

fn disk(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("lesen")).expect("json")
}

/// Issue #60: `/api/status` (`setup.plant`) und die Wechselrichter-Karte nennen den eingestellten Hersteller.
#[tokio::test]
async fn hersteller_in_status_und_integrationen() {
    let dir = tmp("hersteller60");
    let her = dir.join("hersteller");
    std::fs::create_dir_all(&her).expect("dir");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/fronius.json");
    std::fs::copy(src, her.join("fronius.json")).expect("fronius.json");
    let (_ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "manufacturer": "fronius" }));
    let bearer = format!("Bearer {TOKEN}");
    let auth: &[(&str, &str)] = &[("authorization", &bearer)];
    let label =
        serde_json::from_str::<Value>(&std::fs::read_to_string(her.join("fronius.json")).expect("lesen")).expect("json")["label"].clone();
    assert!(label.is_string());
    let (_, st) = cj(&app, Method::GET, "/api/status", None, auth).await;
    assert_eq!(st["setup"]["plant"], json!({ "manufacturer": "fronius", "label": label }));
    let (_, st) = cj(&app, Method::GET, "/api/integrations/status", None, auth).await;
    assert_eq!(st["victron"]["manufacturer"], "fronius");
    assert_eq!(st["victron"]["label"], label);
    assert_eq!(st["victron"]["transport"], "modbus");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn integrationen_eingang_discovery_wie_node() {
    let fake = Arc::new(Fake::default());
    set_service_hooks(fake.clone());
    let dir = tmp("integr");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN, "telemetry": { "historyImport": { "vrmToken": "geheim-vrm" } } }));
    let bearer = format!("Bearer {TOKEN}");
    let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

    // VRM: Token nie im Klartext; „***“ behält, leer löscht.
    let (s, b) = cj(&app, Method::GET, "/api/integrations/vrm", None, auth).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "enabled": false, "vrmPortalId": "", "vrmToken": "***" })));
    let (s, _) = cj(
        &app,
        Method::POST,
        "/api/integrations/vrm",
        Some(json!({ "enabled": true, "vrmPortalId": "c0619ab", "vrmToken": "***" })),
        auth,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        disk(&dir)["telemetry"]["historyImport"],
        json!({ "vrmToken": "geheim-vrm", "enabled": true, "provider": "vrm", "vrmPortalId": "c0619ab" })
    );
    let (_, _) = cj(&app, Method::POST, "/api/integrations/vrm", Some(json!({ "enabled": false, "vrmToken": "" })), auth).await;
    assert!(disk(&dir)["telemetry"]["historyImport"].get("vrmToken").is_none());
    let (s, b) = cj(&app, Method::POST, "/api/integrations/vrm", Some(json!("x")), auth).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("object required")));

    // MID: Grenzen, Modus, Vorzeichen.
    let (s, _) = cj(
        &app,
        Method::POST,
        "/api/integrations/mid",
        Some(json!({ "mode": "modbus", "name": "  Zähler  ", "modbus": { "host": " 10.0.0.9 ", "port": 99999, "unitId": -3, "quantity": 500, "fc": 4 }, "gridPositiveMeans": "grid_import", "manufacturer": "Nix!" })),
        auth,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let d = disk(&dir);
    assert_eq!(
        d["meterSource"]["modbus"],
        json!({ "host": "10.0.0.9", "port": 65535, "unitId": 0, "address": 0, "quantity": 125, "fc": 4, "timeoutMs": 1200 })
    );
    assert_eq!((d["meterSource"]["label"].clone(), d["gridPositiveMeans"].clone()), (json!("Zähler"), json!("grid_import")));
    assert!(d.get("manufacturer").is_none(), "unbekannter Hersteller wird nicht übernommen");
    let (_, b) = cj(&app, Method::GET, "/api/integrations/mid", None, auth).await;
    assert_eq!((b["mode"].clone(), b["name"].clone()), (json!("modbus"), json!("Zähler")));

    // Home Assistant: Präfix gesäubert, Discovery neu veröffentlicht.
    let (s, b) =
        cj(&app, Method::POST, "/api/integrations/homeassistant", Some(json!({ "enabled": true, "prefix": " ha prefix!/x " })), auth).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "enabled": true, "published": 7 })));
    assert_eq!(disk(&dir)["mqtt"]["haDiscovery"]["prefix"], "haprefix/x");
    let (_, b) = cj(&app, Method::POST, "/api/integrations/homeassistant", Some(json!({ "enabled": false })), auth).await;
    assert_eq!(b["published"], 0);
    assert_eq!(fake.actions.lock().expect("a").as_slice(), ["mqtt.republishHaDiscovery", "mqtt.clearHaDiscovery"]);

    // evcc: Prüfungen und Wallbox-Zugangsdaten bleiben bei „***“.
    for (body, err) in [
        (json!({ "url": "evcc.local" }), "url must be http(s)://…"),
        (json!({ "dashboardLoadpoint": 65 }), "dashboardLoadpoint must be 1..64"),
        (json!({ "eos": { "phases": 2 } }), "eos.phases must be 1 or 3"),
        (
            json!({ "wallbox": { "type": "tesla" } }),
            "wallbox.type must be evcc|openevse|goe|wattpilot|victron|openwb|eebus|charx|warp|ocpp|keba|heidelberg|bender|salia|peblar|nrgkick|abl|smartwb|nexblue|smartevse|em2go|daheimladen|schneider|phoenix",
        ),
        (json!({ "wallbox": { "keba": { "host": "a b" } } }), "wallbox.keba.host must be an address or hostname"),
    ] {
        let (s, b) = cj(&app, Method::POST, "/api/integrations/evcc", Some(body), auth).await;
        assert_eq!((s, b["error"].as_str()), (StatusCode::BAD_REQUEST, Some(err)));
    }
    let (s, b) = cj(
        &app,
        Method::POST,
        "/api/integrations/evcc",
        Some(json!({ "url": " http://evcc:7070 ", "dashboardLoadpoint": "2", "eos": { "maxChargeW": 11000.4 }, "wallbox": { "type": "openevse", "openevse": { "url": "http://oe", "password": "pw1" } } })),
        auth,
    )
    .await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "url": "http://evcc:7070", "dashboardLoadpoint": 2 })));
    let (_, _) = cj(
        &app,
        Method::POST,
        "/api/integrations/evcc",
        Some(json!({ "wallbox": { "openevse": { "url": "http://oe", "password": "***" } } })),
        auth,
    )
    .await;
    let d = disk(&dir);
    assert_eq!((d["wallbox"]["openevse"]["password"].clone(), d["optimizer"]["evMaxChargeW"].clone()), (json!("pw1"), json!(11000)));
    let (_, b) = cj(&app, Method::GET, "/api/integrations/evcc", None, auth).await;
    assert_eq!((b["wallbox"]["type"].clone(), b["wallbox"]["openevse"]["passwordSet"].clone()), (json!("openevse"), json!(true)));
    assert_eq!(b["eos"]["maxChargeW"], 11000);

    // Loxone: Zeitstempel, Steuerzeilen zuerst, Blöcke zuletzt.
    let (s, t) = call(&app, Method::GET, "/api/integration/loxone", None, auth).await;
    assert_eq!(s, StatusCode::OK);
    let lines: Vec<&str> = t.split('\n').collect();
    assert!(lines[0].starts_with("timestamp="));
    assert_eq!(&lines[1..3], ["dvhub_control_grid_setpoint_w=-500", "dvhub_control_source=eos"]);
    assert_eq!(lines[3], "dvControlValue=1");
    let (_, ha) = cj(&app, Method::GET, "/api/integration/home-assistant", None, auth).await;
    assert_eq!(ha["scheduleActive"], json!({ "gridSetpointW": -500 }));
    assert_eq!(ha["gridDirection"], "neutral");

    // Datenfluss: Steuerzeilen aus der Abholung, Loxone-Kanal mit Byte-Versatz.
    let (s, df) = cj(&app, Method::GET, "/api/integrations/dataflow", None, auth).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(df["out"]["control"]["rows"][0]["label"], "Netz-Sollwert");
    assert_eq!(df["out"]["dvSignal"], json!({ "value": 1, "forcedOff": false }));
    assert_eq!(df["out"]["channels"][0]["controlByteOffset"], json!(lines[0].len() + 1));

    // Eingang: ohne Transport 503, falscher Schlüssel 401, Push nimmt an.
    let (s, b) = cj(&app, Method::POST, "/api/input/push", Some(json!({ "grid_w": 1 })), &[]).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("input_push_unavailable")));
    *fake.transport.lock().expect("t") =
        Some(json!({ "type": "mqtt", "schema": "dvhub", "brokerMode": "push-only", "staleMaxAgeMs": 60000, "inputStatus": {} }));
    let (s, b) = cj(&app, Method::POST, "/api/input/push", Some(json!({ "grid_w": 1 })), &[("x-dvhub-push-key", "falsch")]).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("push_key_invalid")));
    let (s, st) = cj(&app, Method::GET, "/api/input/status", None, auth).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (st["active"].clone(), st["pushKeySet"].clone(), st["broker"].clone()),
        (
            json!(true),
            json!(false),
            json!("kein Broker — nur HTTP-Push (für MQTT: MQTT-Integration einschalten oder Broker-URL eintragen)")
        )
    );
    let (s, b) = cj(&app, Method::POST, "/api/input/push-key", Some(json!({ "uiToken": "falsch" })), &[]).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::FORBIDDEN, Some("ui_token_required")));
    let (s, b) = cj(&app, Method::POST, "/api/input/push-key", Some(json!({ "uiToken": st["uiToken"] })), &[]).await;
    assert_eq!(s, StatusCode::OK);
    let key = b["key"].as_str().expect("key").to_string();
    assert_eq!(key.len(), 64);
    // Mit gesetztem Schlüssel: ein anderer Schlüssel bleibt draußen (Mutation M10).
    let (s, b) =
        cj(&app, Method::POST, "/api/input/push", Some(json!({ "grid_w": 1 })), &[("x-dvhub-push-key", "a".repeat(64).as_str())]).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("push_key_invalid")));
    let (s, b) =
        cj(&app, Method::GET, "/api/input/push?grid_w=-1200,5&soc_pct=55&foo=1", None, &[("x-dvhub-push-key", key.as_str())]).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "accepted": ["grid_w"], "errors": ["foo: unbekanntes Feld"] })));
    assert_eq!(fake.ingested.lock().expect("i").as_slice(), [("grid_total".to_string(), -1200.5), ("battery_soc".to_string(), 55.0)]);
    assert!(ctx.events.recent(100).iter().any(|e| e.event == "input_push_key_regenerated"));

    // Discovery: ok:false → 400.
    let (s, _) = cj(&app, Method::GET, "/api/discovery/systems?kind=x", None, auth).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = cj(&app, Method::GET, "/api/discovery/systems", None, auth).await;
    assert_eq!(s, StatusCode::OK);

    // MQTT-Aktion: falsche Aktion 400, kein Hub 503.
    let (s, b) = cj(&app, Method::POST, "/api/integrations/mqtt/action", Some(json!({ "action": "boom" })), auth).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_action")));
    let (s, b) = cj(&app, Method::POST, "/api/integrations/mqtt/action", Some(json!({ "action": "reconnect" })), auth).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("mqtt_hub_unavailable")));

    // Gesundheit: Tracker + featured, MQTT nur wenn eingeschaltet.
    dvhub_api::integrations_health::record_sample(
        "victron",
        &dvhub_api::integrations_health::Sample { latency_ms: Some(12.0), success: Some(true), firmware: None, every_ms: None },
        1_796_731_200_000 - 4_000,
    );
    dvhub_api::integrations_health::record_sample("mqtt", &Default::default(), 1_796_731_200_000);
    dvhub_api::integrations_routes::clear_health_cache();
    let (s, h) = cj(&app, Method::GET, "/api/integrations/health", None, auth).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["featured"], json!({ "victronHeartbeatSec": 4, "victronEssMode": null }));
    assert!(h.get("mqtt").is_none() && h.get("victron").is_some());

    let (s, st) = cj(&app, Method::GET, "/api/integrations/status", None, auth).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(st["mqtt"]["broker"], "embedded");
    assert_eq!(st["evcc"]["wallboxType"], "openevse");
    assert_eq!(st["p14a"], json!({ "available": false }));
    let _ = std::fs::remove_dir_all(&dir);
}
