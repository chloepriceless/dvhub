//! Status-Haken-Felder: `/api/status` berechnet je Anfrage `gridVoltage` (Frische nach der Wanduhr,
//! Node `routes-api.js:2816` / `services/grid-voltage.js:104–116`), `victronAlarms`
//! (`routes-api.js:2804` `buildVictronAlarmsPayload(payload.victron?.alarms, now, cfg.victron?.alarms?.pollIntervalMs)`,
//! Rust über den Haken `victron_alarms_payload` → `dvhub_read::victron_alarms::build_victron_alarms_payload`) und
//! `heater` (`server.js:1040–1043`: `{reservation: state.optimizer?.heaterReservation ?? null, energyToday: state.optimizer?.heaterEnergyToday ?? null}`,
//! siehe `docs/abweichungen/P15-status-haken.md`). Routenweg wie `integrations_routes.rs`: Echte `GET`-Anfrage gegen
//! `dvhub_api::routes`/`server::wrap` mit ergesetzten Diensten (`set_service_hooks`).

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_api::hooks::{ServiceHooks, set_service_hooks};
use dvhub_core::http::RouteTable;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// Der Haken ist prozessweit: die Tests dieser Datei laufen nacheinander.
static HOOK_LOCK: Mutex<()> = Mutex::new(());

const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";
/// Wanduhr der Test-`Ctx` (FakeClock) – wie in `integrations_routes.rs`.
const NOW: i64 = 1_796_731_200_000;

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p15-status-haken-{name}-{}", std::process::id()));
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
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(NOW)), Paths::for_tests(dir));
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
    let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
    (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
}

async fn get_status(app: &axum::Router, bearer: &str) -> (StatusCode, Value) {
    let mut req = http::Request::builder()
        .method(Method::GET)
        .uri("/api/status")
        .header("host", "127.0.0.1:8080")
        .header("authorization", bearer)
        .body(Body::empty())
        .expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    let (p, b) = r.into_parts();
    let text = String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned();
    (p.status, serde_json::from_str(&text).expect("json"))
}

/// Ersetzte Fremd-Dienste: `victronAlarms` kommt aus dem Haken; der Haken bekommt wie Node
/// `payload.victron?.alarms` + `cfg.victron?.alarms?.pollIntervalMs` – die Annahmen werden aufgezeichnet.
#[derive(Default)]
struct Fake {
    alarms_state: Mutex<Vec<Option<Value>>>,
    alarms_poll: Mutex<Vec<Option<Value>>>,
}

#[async_trait::async_trait]
impl ServiceHooks for Fake {
    fn victron_alarms_payload(&self, state: Option<&Value>, _now_ms: i64, poll_interval_ms: Option<&Value>) -> Option<Value> {
        self.alarms_state.lock().expect("s").push(state.cloned());
        self.alarms_poll.lock().expect("p").push(poll_interval_ms.cloned());
        Some(json!({
            "configured": true,
            "active": [{ "id": "LowSOC", "severity": 2, "text": "SoC niedrig" }],
            "updatedAt": NOW - 10_000,
            "ageMs": 10_000,
            "stale": false,
            "severity": 2
        }))
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn status_haken_felder_je_anfrage() {
    let _g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fake = Arc::new(Fake::default());
    set_service_hooks(fake.clone());
    let cfg = json!({
        "apiToken": TOKEN,
        "victron": { "alarms": { "pollIntervalMs": 15_000 } }
    });
    let bearer = format!("Bearer {TOKEN}");

    // ── Frische Netzspannung + Alarm-Payload aus dem Haken + Optimierer-Reservierung ──────────────────────────
    let dir = tmp("frisch");
    let (ctx, app) = setup(&dir, cfg.clone());
    ctx.state.writer(Slice::Victron).expect("w").set(json!({
        "soc": 50,
        "gridVoltage": {
            "l1": 229.9, "l2": 230.2, "l3": 230,
            "frequencyHz": 49.99, "updatedAt": NOW - 30_000, "source": "victron_mqtt"
        },
        "alarms": { "configured": true, "active": [{ "id": "LowSOC", "severity": 2 }], "updatedAt": NOW - 10_000 }
    }));
    ctx.state.writer(Slice::Optimizer).expect("w").set(json!({
        "heaterReservation": { "reservedWh": 1200.5, "byDay": { "Mon": 1200.5 } },
        "heaterEnergyToday": { "elwa": { "date": "2026-12-13", "wh": 321.5 } },
        "enabled": true
    }));
    let (s, v) = get_status(&app, &bearer).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // gridVoltage: 30 s alt → frisch, alle Schlüssel wie `freshGridVoltage`.
    assert_eq!(
        v["gridVoltage"],
        json!({
            "ok": true, "l1": 229.9, "l2": 230.2, "l3": 230,
            "frequencyHz": 49.99, "updatedAt": NOW - 30_000, "source": "victron_mqtt"
        }),
        "{v}"
    );
    // victronAlarms: der Haken-Wert steht in der Antwort (Node `routes-api.js:2804`).
    assert_eq!(
        v["victronAlarms"],
        json!({
            "configured": true,
            "active": [{ "id": "LowSOC", "severity": 2, "text": "SoC niedrig" }],
            "updatedAt": NOW - 10_000,
            "ageMs": 10_000,
            "stale": false,
            "severity": 2
        }),
        "{v}"
    );
    // Der Haken bekommt Alarm-Zustand der Victron-Scheibe + pollIntervalMs der Konfig.
    assert_eq!(
        fake.alarms_state.lock().expect("s").last(),
        Some(&Some(json!({ "configured": true, "active": [{ "id": "LowSOC", "severity": 2 }], "updatedAt": NOW - 10_000 }))),
        "Haken bekommt payload.victron.alarms"
    );
    assert_eq!(fake.alarms_poll.lock().expect("p").last(), Some(&Some(json!(15_000))), "Haken bekommt cfg.victron.alarms.pollIntervalMs");
    // heater: reservation und energyToday (Node `state.optimizer.heaterEnergyToday ?? null`, server.js:1055)
    // aus der Optimierer-Scheibe.
    assert_eq!(
        v["heater"],
        json!({ "reservation": { "reservedWh": 1200.5, "byDay": { "Mon": 1200.5 } },
                "energyToday": { "elwa": { "date": "2026-12-13", "wh": 321.5 } } }),
        "{v}"
    );
    // isDay bleibt der letzte Schlüssel der Antwort (unverändert).
    let keys: Vec<&str> = v.as_object().expect("obj").keys().map(String::as_str).collect();
    assert_eq!(keys.last(), Some(&"isDay"), "{keys:?}");

    // ── Veraltete Netzspannung, fehlende Reservierung, `heater` bleibt ein Objekt ────────────────────────────
    let dir = tmp("veraltet");
    let (ctx, app) = setup(&dir, cfg);
    ctx.state.writer(Slice::Victron).expect("w").set(json!({
        "gridVoltage": { "l1": 229.9, "updatedAt": NOW - 200_000 }
    }));
    // Optimierer-Scheibe bleibt `null` (Dienst nicht gestartet) → reservation null.
    let (s, v) = get_status(&app, &bearer).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["gridVoltage"], json!({ "ok": false, "reason": "voltage_stale" }), "{v}");
    assert_eq!(v["heater"], json!({ "reservation": null, "energyToday": null }), "{v}");

    // ── Kein Haken (Vorgabe `None`): der Scheiben-Wert von `victronAlarms` bleibt stehen ────────────────────
    set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
    let dir = tmp("kein-haken");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    ctx.state.writer(Slice::VictronAlarms).expect("w").set(json!({ "marker": "scheibenwert" }));
    let (s, v) = get_status(&app, &bearer).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["victronAlarms"], json!({ "marker": "scheibenwert" }), "ohne Haken bleibt die Scheibe stehen");
}

/// Zwei Nachschlagewerte für die §14a-Anzeige: Node `routes-api.js`/`server.js:1037` `p14a: ctx.p14a?.summary?.() ?? null`
/// und `services/paragraph14a/index.js:769–770` `state.ctrl.p14aBatteryGridW/p14aWallboxCapW = ui.batteryGridW/wallboxCapW`.
struct P14aFake {
    summary: Option<Value>,
    ctrl: Option<Value>,
}

#[async_trait::async_trait]
impl ServiceHooks for P14aFake {
    fn lookup(&self, name: &str) -> Option<Value> {
        match name {
            "p14a.summary" => self.summary.clone(),
            "p14a.ctrl" => self.ctrl.clone(),
            _ => None,
        }
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn status_p14a_summary_und_ctrl_felder_aus_dem_dienst() {
    let _g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let bearer = format!("Bearer {TOKEN}");
    let cfg = json!({ "apiToken": TOKEN });
    let summary = json!({
        "active": true, "suspended": null, "limitW": 4200, "source": "eebus", "belowPmin": false, "pminW": 4200, "n": 2,
        "gzf": 0.8, "formula": "x", "allocation": "prio", "demandFirst": true, "budgetW": 4200,
        "shares": { "speicher": 1000, "wallbox": 3200 }, "reserved": {}, "wallboxHoldW": null, "wallboxHoldReason": null,
        "consumerHoldW": null, "batteryAssist": {}, "issues": [], "devices": [], "relay": { "enabled": false }
    });
    set_service_hooks(Arc::new(P14aFake {
        summary: Some(summary.clone()),
        ctrl: Some(json!({ "p14aBatteryGridW": 1000, "p14aWallboxCapW": 3200 })),
    }));
    let dir = tmp("p14a");
    let (ctx, app) = setup(&dir, cfg.clone());
    ctx.state.writer(Slice::Ctrl).expect("w").set(json!({ "gridSetpointW": 5 }));
    let (s, v) = get_status(&app, &bearer).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["p14a"], summary, "{v}");
    assert_eq!(v["ctrl"]["p14aBatteryGridW"], json!(1000), "{v}");
    assert_eq!(v["ctrl"]["p14aWallboxCapW"], json!(3200), "{v}");
    assert_eq!(v["ctrl"]["gridSetpointW"], json!(5), "bestehende Felder bleiben: {v}");

    // Leerer Zustand (§14a nicht aktiv): Felder da, Werte null – genau wie `ui.batteryGridW = null`.
    set_service_hooks(Arc::new(P14aFake { summary: None, ctrl: Some(json!({ "p14aBatteryGridW": null, "p14aWallboxCapW": null })) }));
    let (_, v) = get_status(&app, &bearer).await;
    assert!(v["ctrl"].as_object().expect("ctrl").contains_key("p14aBatteryGridW"), "{v}");
    assert_eq!(v["ctrl"]["p14aBatteryGridW"], Value::Null, "{v}");
    assert_eq!(v["ctrl"]["p14aWallboxCapW"], Value::Null, "{v}");
}
