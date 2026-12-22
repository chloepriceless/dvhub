//! `GET /api/p14a/status` und `PUT /api/p14a/devices` gegen Node @84694cce (routes-api.js:5978/5983). Soll aus
//! `tools/p14a-route-probe.mjs` (Node-Dienst mit derselben Konfig, ohne EEBUS/Brücke/MQTT/Akku-Hilfe, Akku −1,5 kW).
//! Die Rechnung selbst belegt `p14a_service_trace.rs` (7416 Ereignisse); hier geht es um Verdrahtung, Speichern,
//! Fehlerantworten und Protokoll.

use axum::body::{Body, to_bytes};
use dvhub_core::ports::Telemetry;
use dvhub_core::{Ctx, PathMatch, Paths, SystemClock};
use dvhub_types::telemetry::{LiveSample, LiveSnapshot, SampleSource};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;

fn want() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/p14a/want.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("want.json")).expect("JSON")
}

struct Fix {
    tx: watch::Sender<Arc<LiveSnapshot>>,
}

impl Telemetry for Fix {
    fn snapshot(&self) -> Arc<LiveSnapshot> {
        self.tx.borrow().clone()
    }
    fn subscribe(&self) -> watch::Receiver<Arc<LiveSnapshot>> {
        self.tx.subscribe()
    }
}

/// Speicherweg wie `dvhub serve`, ohne dessen Folgen.
struct Speicher;
#[async_trait::async_trait]
impl dvhub_core::ports::ConfigWriter for Speicher {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        let l = dvhub_config::save_config_file_at(&ctx.config.current().path, &next, ctx.clock.now_ms()).map_err(|e| e.to_string())?;
        ctx.config.publish(l);
        Ok(json!({"ok": true}))
    }
}

fn ctx(name: &str, cfg: &Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-p14a-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let ctx = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    ctx.ports.config_writer.install(Arc::new(Speicher));
    let mut snap = LiveSnapshot::default();
    let now = ctx.clock.now_ms();
    for (k, v) in [("batteryPowerW", -1500.0), ("grid_total_w", 2500.0)] {
        snap.apply(LiveSample {
            series: k.into(),
            ts_ms: now,
            mono: Instant::now(),
            value: Some(v),
            unit: None,
            source: SampleSource::LocalPoll,
            stale: false,
        });
    }
    ctx.ports.telemetry.install(Arc::new(Fix { tx: watch::channel(Arc::new(snap)).0 }));
    ctx
}

fn with_ok(summary: &Value) -> Value {
    let mut o = json!({"ok": true});
    o.as_object_mut().expect("o").extend(summary.as_object().expect("summary").clone());
    o
}

async fn call(ctx: &Ctx, method: &str, path: &str, body: &str) -> (u16, Value) {
    let routes = dvhub_grid::routes(ctx);
    let r =
        routes.iter().find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, PathMatch::Exact(p) if p == path)).expect("Route");
    let req = http::Request::builder().method(method).uri(path).body(Body::from(body.to_string())).expect("req");
    let res = r.handler.call(req, ctx.clone()).await;
    let s = res.status().as_u16();
    let b = to_bytes(res.into_body(), usize::MAX).await.expect("Body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn events(ctx: &Ctx) -> Vec<(String, Value)> {
    ctx.events.recent(100).into_iter().map(|e| (e.event, e.details)).collect()
}

#[tokio::test]
async fn ohne_dienst_503() {
    let w = want();
    let ctx = ctx("ohne", &w["cfgA"]);
    assert_eq!(call(&ctx, "GET", "/api/p14a/status", "").await, (503, json!({"ok": false, "error": "p14a not available"})));
}

#[tokio::test]
async fn status_wie_node() {
    let w = want();
    let ctx = ctx("status", &w["cfgA"]);
    let _ = dvhub_grid::services(&ctx);
    assert_eq!(call(&ctx, "GET", "/api/p14a/status", "").await, (200, with_ok(&w["a"]["summary"])));
    assert!(events(&ctx).iter().any(|(e, d)| e == "paragraph14a_released" && d == &json!({})));
    // ohne Vorgabe: kein Anteil für den Regeltakt (Node `state.ctrl.p14aBatteryGridW = null`)
    assert_eq!(ctx.ports.grid_hooks.get().p14a_battery_grid_w(), None);
    let c = ctx_with_relay(&w);
    let _ = dvhub_grid::services(&c);
    assert_eq!(call(&c, "GET", "/api/p14a/status", "").await, (200, with_ok(&w["c"]["summary"])));
}

fn ctx_with_relay(w: &Value) -> Ctx {
    ctx("relay", &w["cfgC"])
}

#[tokio::test]
async fn geraete_speichern_wie_node() {
    let w = want();
    let ctx = ctx("put", &w["cfgA"]);
    let _ = dvhub_grid::services(&ctx);
    assert_eq!(
        call(&ctx, "PUT", "/api/p14a/devices", r#"{"devices": {}}"#).await,
        (400, json!({"ok": false, "error": "devices_must_be_array"}))
    );
    assert_eq!(call(&ctx, "PUT", "/api/p14a/devices", "").await, (400, json!({"ok": false, "error": "devices_must_be_array"})));
    assert_eq!(call(&ctx, "PUT", "/api/p14a/devices", "{kaputt").await.0, 400);
    let body = json!({"devices": w["devicesB"]}).to_string();
    let (s, got) = call(&ctx, "PUT", "/api/p14a/devices", &body).await;
    assert_eq!(s, 200);
    // gespeichert (sparse raw_config) und wirksam
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(ctx.paths.data_dir.join("config.json")).expect("config")).expect("JSON");
    // Node config-model.js:6787 ergänzt beim Speichern die id (`manual-<n>`) – Rust ebenso.
    let mut norm = w["devicesB"].clone();
    norm[1]["id"] = json!("manual-2");
    assert_eq!(saved["paragraph14a"]["devices"], norm);
    assert_eq!(ctx.config.current().raw_config["paragraph14a"]["devices"], norm);
    assert_eq!(got["devices"], w["b"]["summary"]["devices"], "Geräteliste wie Node");
    for k in ["pminW", "n", "gzf", "formula", "active", "allocation", "demandFirst"] {
        assert_eq!(got[k], w["b"]["summary"][k], "{k}");
    }
    let saved_ev = ctx.events.recent(100).into_iter().find(|e| e.event == "paragraph14a_devices_saved").expect("Protokoll");
    assert_eq!(saved_ev.details, json!({"count": 2}));
    assert!(saved_ev.actor.is_some(), "mit Absender");
}

/// `PUT /api/p14a/wallbox-pair` (1.1.1): Angabe speichern, ändern, zurücknehmen; unbekanntes Paar oder falscher Wert → 400.
#[tokio::test]
async fn wallbox_paar_speichern() {
    let ctx = ctx("paar", &json!({"paragraph14a": {"enabled": true}}));
    let _ = dvhub_grid::services(&ctx);
    let put = |b: Value| {
        let ctx = ctx.clone();
        async move { call(&ctx, "PUT", "/api/p14a/wallbox-pair", &b.to_string()).await }
    };
    for (b, e) in [
        (json!({"same": true}), "pair_required"),
        (json!({"pair": "x", "same": "ja"}), "same_must_be_boolean_or_null"),
        (
            json!({"pair": "x", "same": true}),
            "Diese Frage gibt es nicht mehr, zum Beispiel weil der Ladepunkt umbenannt wurde. Bitte die Seite neu laden.",
        ),
    ] {
        assert_eq!(put(b).await, (400, json!({"ok": false, "error": e})));
    }
    assert_eq!(put(json!({"pair": "x", "same": null})).await.0, 200, "zurücknehmen geht immer");
}
