//! `GET/POST /api/battery/grid-share*` gegen Node @84694cce: dieselben Dateien (Zustand + Protokoll, erzeugt vom
//! Node-Zähler über zwei Tage mit Reset, `tests/data/grid-share/dir`), Soll aus Nodes Lese-Zähler
//! (`createGridShareTracker({ readOnly: true })`: `summary()`, `protocol(n)`, `homeFromGridInRange`, `protocolCsv()`,
//! `reset()`) – erzeugt mit `crates/dvhub-grid/tools/grid-share-probe.mjs`.

use axum::body::to_bytes;
use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_grid::grid_share::{self, GridShareView};
use http::{Request, StatusCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/grid-share")
}

fn want() -> Value {
    serde_json::from_str(&std::fs::read_to_string(data().join("want.json")).expect("want.json")).expect("JSON")
}

fn ctx() -> Ctx {
    let dir = data().join("dir");
    let mut cfg = dvhub_core::empty_config(dir.join("config.json"));
    cfg.effective_config = want()["cfg"].clone();
    Ctx::for_tests(cfg, Arc::new(SystemClock), Paths::for_tests(dir))
}

async fn body(r: axum::response::Response) -> (StatusCode, Vec<u8>) {
    let s = r.status();
    (s, to_bytes(r.into_body(), usize::MAX).await.expect("Body").to_vec())
}

async fn get(view: &GridShareView, ctx: &Ctx, q: Option<&str>) -> Value {
    let (s, b) = body(grid_share::get(view, ctx, q)).await;
    assert_eq!(s, StatusCode::OK);
    serde_json::from_slice(&b).expect("JSON")
}

fn with(summary: &Value, extra: Value) -> Value {
    let mut o = json!({"ok": true});
    o.as_object_mut().expect("o").extend(summary.as_object().expect("summary").clone());
    o.as_object_mut().expect("o").extend(extra.as_object().expect("extra").clone());
    o
}

#[tokio::test]
async fn stand_protokoll_und_bereich_wie_node() {
    let w = want();
    let ctx = ctx();
    let view = GridShareView::new(ctx.paths.data_dir.clone());
    assert_eq!(get(&view, &ctx, None).await, with(&w["summary"], json!({"protocol": w["protocol400"]})));
    assert_eq!(get(&view, &ctx, Some("limit=3")).await, with(&w["summary"], json!({"protocol": w["protocol3"]})));
    assert_eq!(
        get(&view, &ctx, Some("limit=3&from=2026-11-01&to=2026-12-31")).await,
        with(&w["summary"], json!({"protocol": w["protocol3"], "range": w["range"]}))
    );
    assert_eq!(
        get(&view, &ctx, Some("limit=3&from=2026-13-01&to=x")).await,
        with(&w["summary"], json!({"protocol": w["protocol3"], "range": w["rangeBad"]}))
    );
    // nur `from`: kein Bereich
    assert_eq!(get(&view, &ctx, Some("limit=3&from=2026-11-01")).await, with(&w["summary"], json!({"protocol": w["protocol3"]})));
}

#[tokio::test]
async fn csv_wie_node() {
    let w = want();
    let view = GridShareView::new(ctx().paths.data_dir.clone());
    let r = grid_share::csv(&view);
    let h = r.headers().clone();
    let (s, b) = body(r).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(String::from_utf8(b).expect("UTF-8"), w["csv"].as_str().expect("csv"));
    assert_eq!(h["content-type"], "text/csv; charset=utf-8");
    assert_eq!(h["content-disposition"], "attachment; filename=\"netzstrom-im-akku-protokoll.csv\"");
    assert_eq!(h["cache-control"], "no-store");
}

fn post(headers: &[(&str, &str)], b: &str) -> dvhub_core::http::Request {
    let mut r = Request::builder().method("POST").uri("/api/battery/grid-share/reset");
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    r.body(axum::body::Body::from(b.to_string())).expect("Anfrage")
}

#[tokio::test]
async fn reset_nur_mit_bestaetigung_und_lesend_409() {
    let w = want();
    let ctx = ctx();
    let view = GridShareView::new(ctx.paths.data_dir.clone());
    let (s, b) = body(grid_share::reset(&view, &ctx, post(&[], "{}")).await).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_slice::<Value>(&b).expect("JSON"),
        json!({"ok": false, "error": "legal_gate_requires_confirmation", "hint": "Add header x-confirm-legal-gate: true"})
    );
    let ja = [("x-confirm-legal-gate", "true")];
    let (s, b) = body(grid_share::reset(&view, &ctx, post(&ja, "{kaputt")).await).await;
    assert_eq!(
        (s, serde_json::from_slice::<Value>(&b).expect("JSON")),
        (StatusCode::BAD_REQUEST, json!({"ok": false, "error": "invalid_json_body"}))
    );
    let (s, b) = body(grid_share::reset(&view, &ctx, post(&ja, r#"{"reason":"x"}"#)).await).await;
    assert_eq!((s, serde_json::from_slice::<Value>(&b).expect("JSON")), (StatusCode::CONFLICT, w["reset"].clone()));
    let (s, _) = body(grid_share::reset(&view, &ctx, post(&ja, "")).await).await;
    assert_eq!(s, StatusCode::CONFLICT, "leerer Körper = {{}}");
    // Lesend: Dateien unverändert
    let p = ctx.paths.data_dir.join("battery_grid_share_log.jsonl");
    assert_eq!(std::fs::read_to_string(p).expect("Protokoll").lines().count(), 5);
}

/// Regeltakt-Port: `services()` setzt `grid_hooks`; die Sperre kommt aus dem Zählerstand wie Nodes `isLocked()`.
#[test]
fn regeltakt_sperre_aus_dem_zaehler() {
    let ctx = ctx();
    assert!(!ctx.ports.grid_hooks.get().grid_share_locked(), "Vorgabe ohne P04: nicht gesperrt");
    let _ = dvhub_grid::services(&ctx);
    assert_eq!(Value::Bool(ctx.ports.grid_hooks.get().grid_share_locked()), want()["summary"]["locked"]);
    assert_eq!(want()["summary"]["locked"], Value::Bool(true), "Aufzeichnung endet gesperrt");
    // ohne Zustandsdatei: Zähler 0 → frei
    let leer = std::env::temp_dir().join(format!("p04-gs-leer-{}", std::process::id()));
    std::fs::create_dir_all(&leer).expect("Ordner");
    let mut cfg = dvhub_core::empty_config(leer.join("config.json"));
    cfg.effective_config = want()["cfg"].clone();
    let c2 = Ctx::for_tests(cfg, Arc::new(SystemClock), Paths::for_tests(&leer));
    let _ = dvhub_grid::services(&c2);
    assert!(!c2.ports.grid_hooks.get().grid_share_locked());
    std::fs::remove_dir_all(&leer).ok();
}
