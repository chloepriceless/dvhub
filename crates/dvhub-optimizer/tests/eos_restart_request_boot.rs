//! A-P09-7 (eos-restart-boot): `GET /api/eos/restart-request` wertet `?boot=` aus.
//!
//! Node eos-restarter.js:176–191 (`helperPoll`):
//! 1. POST /api/eos/restart legt eine Anforderung ab (`containerRequest.at`).
//! 2. GET ohne `boot` meldet `requestedAt` und die Anforderung bleibt **offen**.
//! 3. GET mit `boot` < `requestedAt` → Anforderung bleibt **offen**.
//! 4. GET mit `boot >= requestedAt` schließt sie ab, nächste Abfrage meldet `null`.
//!
//! Engine-Stub wie in `eos_fern_routen.rs`. Kein DB-/Hardware-Zugriff.

use axum::body::Body;
use dvhub_core::http::AuthClass;
use dvhub_core::{Ctx, FakeClock, RouteTable};
use dvhub_optimizer::eos_restart::{EnginePort, EosRestart, RestartExec, set_restart_ctl};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

/// Clock bei t=1_000_000 ms (damit `requestedAt > 0` und `boot < requestedAt` testbar ist).
const START_MS: i64 = 1_000_000;

fn ctx_with_eos(root: &str) -> Ctx {
    let mut loaded = dvhub_core::empty_config(format!("{root}-config.json"));
    loaded.effective_config = json!({"optimizer": {"eosProxy": {"enabled": true}}});
    Ctx::for_tests(loaded, Arc::new(FakeClock::new(START_MS)), dvhub_core::Paths::for_tests(root))
}

/// Engine-Stub (Node `exec(['restart', serviceName])`, eos-restarter.js:157): zählt die Aufrufe und blockiert
/// bis der Test ihn freigibt — so bleibt die Neustart-Anforderung (und `restarting`) offen.
fn stub_ctl() -> (Arc<EosRestart>, Arc<Notify>, Arc<AtomicUsize>) {
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let (r, c) = (release.clone(), calls.clone());
    let exec: RestartExec = Arc::new(move || {
        let (r, c) = (r.clone(), c.clone());
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
            r.notified().await;
            Ok(json!({"ok": true}))
        })
    });
    let port: EnginePort = Arc::new(move |_ctx: &Ctx| true);
    (Arc::new(EosRestart::new(exec, port)), release, calls)
}

/// POST /api/eos/restart über die echte Route.
async fn post_restart(ctx: &Ctx) -> (u16, Value) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::POST, "/api/eos/restart").expect("Route vorhanden");
    let req = axum::extract::Request::builder().method(Method::POST).uri("/api/eos/restart").body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

/// GET /api/eos/restart-request über die echte Route (mit optionalem `?boot=`-Parameter). Auth wie
/// registrationsseitig: Loopback (Node routes-api.js:7251 erzwingt `loopback_only` über den Authorizer).
async fn get_restart_request(ctx: &Ctx, boot: Option<&str>) -> (u16, Value) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::GET, "/api/eos/restart-request").expect("Route vorhanden");
    assert_eq!(def.meta.auth, AuthClass::Loopback, "Auth wie registrationsseitig");
    let uri = match boot {
        Some(b) => format!("/api/eos/restart-request?boot={b}"),
        None => "/api/eos/restart-request".to_string(),
    };
    let req = axum::extract::Request::builder().method(Method::GET).uri(&uri).body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

/// Fall 1+2: POST legt eine Anforderung ab; GET ohne `boot` meldet `requestedAt` und die Anforderung bleibt offen.
#[tokio::test]
async fn post_legt_anforderung_ab_get_ohne_boot_meldet_sie_und_lasset_sie_offen() {
    let ctx = ctx_with_eos("/x/eos-boot-abc");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    // Fall 1: POST /api/eos/restart legt eine Anforderung ab (eos-restarter.js:151).
    let (s1, b1) = post_restart(&ctx).await;
    assert_eq!(s1, 202, "POST 202 accepted");
    assert_eq!(b1["ok"], json!(true));
    assert_eq!(b1["accepted"], json!(true));

    // Fall 2: GET ohne boot meldet requestedAt (Zahl > 0) und die Anforderung bleibt offen.
    let (s2, b2) = get_restart_request(&ctx, None).await;
    assert_eq!(s2, 200);
    assert_eq!(b2["ok"], json!(true));
    let requested_at = b2.get("requestedAt").expect("requestedAt-Feld");
    assert!(requested_at.is_number(), "requestedAt = ms-Zahl, hier: {requested_at}");
    assert!(requested_at.as_f64().is_some_and(|v| v > 0.0), "requestedAt > 0 bei START_MS={START_MS}");

    // Erneuter GET ohne boot → requestedAt immer noch gleich (Anforderung ist NICHT verbraucht).
    let (s3, b3) = get_restart_request(&ctx, None).await;
    assert_eq!(s3, 200);
    assert_eq!(b3["requestedAt"], *requested_at, "Anforderung bleibt offen ohne boot");

    release.notify_one();
}

/// Fall 3: GET mit `boot` < `requestedAt` lässt die Anforderung offen.
#[tokio::test]
async fn get_mit_boot_unter_requested_at_lasset_anforderung_offen() {
    let ctx = ctx_with_eos("/x/eos-boot-alt");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    let (s1, _) = post_restart(&ctx).await;
    assert_eq!(s1, 202);

    // Hole requestedAt.
    let (s2, b2) = get_restart_request(&ctx, None).await;
    assert_eq!(s2, 200);
    let requested_at = b2["requestedAt"].as_f64().expect("requestedAt als Zahl");
    assert!(requested_at > 0.0);

    // GET mit boot < requestedAt (Node eos-restarter.js:182: `helperBootAt >= containerRequest.at` ist falsch).
    let older_boot = (requested_at as i64) - 1;
    let (s3, b3) = get_restart_request(&ctx, Some(&older_boot.to_string())).await;
    assert_eq!(s3, 200);
    assert_eq!(b3["requestedAt"].as_f64(), Some(requested_at), "Anforderung bleibt offen bei boot < requestedAt (eos-restarter.js:182)");

    // Erneuter GET ohne boot → immer noch offen.
    let (s4, b4) = get_restart_request(&ctx, None).await;
    assert_eq!(s4, 200);
    assert_eq!(b4["requestedAt"].as_f64(), Some(requested_at), "Anforderung unverändert offen");

    release.notify_one();
}

/// Fall 4: GET mit `boot >= requestedAt` schließt die Anforderung ab; nächste Abfrage meldet `null`.
#[tokio::test]
async fn get_mit_boot_gleich_oder_nach_requested_at_schliesst_ab() {
    let ctx = ctx_with_eos("/x/eos-boot-neu");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    let (s1, _) = post_restart(&ctx).await;
    assert_eq!(s1, 202);

    // Hole requestedAt.
    let (s2, b2) = get_restart_request(&ctx, None).await;
    assert_eq!(s2, 200);
    let requested_at = b2["requestedAt"].as_f64().expect("requestedAt als Zahl");

    // GET mit boot == requestedAt (eos-restarter.js:182: `helperBootAt >= containerRequest.at` → wahr).
    let (s3, b3) = get_restart_request(&ctx, Some(&requested_at.to_string())).await;
    assert_eq!(s3, 200);
    assert_eq!(b3["requestedAt"], Value::Null, "boot >= requestedAt schließt ab (eos-restarter.js:183–188)");

    // Nächste Abfrage → immer noch null.
    let (s4, b4) = get_restart_request(&ctx, None).await;
    assert_eq!(s4, 200);
    assert_eq!(b4, json!({"ok": true, "requestedAt": null}), "Anforderung ist verbraucht");

    release.notify_one();
}
