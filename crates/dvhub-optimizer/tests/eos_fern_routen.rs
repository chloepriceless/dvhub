//! Fernrouten-Tests (Sammeldatei).
//!
//! A-P09-5 · `GET /api/eos/remote/debug` über die **echte** Route (`dvhub_optimizer::routes::all()`),
//! Node `routes-api.js:7329–7345` (@84694cce):
//!
//! 1. kein Diagnosepaket-Port → 404 `{ok:false, error:"eos_remote_off"}` (Node 7331);
//! 2. Port gesetzt, liefert `None` → 404 `{ok:false, error:"no_debug_bundle"}` (Node 7333);
//! 3. Port liefert `{"jobId":"run-1 x"}` → 200, JSON-Anhang `eos-diagnose-run-1x.json`,
//!    `Cache-Control: no-store`, Body = dasselbe JSON-Objekt (`safeId` strippt alles außer `[A-Za-z0-9_-]`,
//!    Node 7336–7345);
//! 4. Verdrahtung: `services()` startet ohne Diagnosepaket-Port (1.1 hat keinen Fernrechendienst,
//!    Nachbesserung 10.12.) → 404 `{ok:false, error:"eos_remote_off"}` wie Node routes-api.js:7331.
//!
//! A-P09-6 · `POST /api/eos/restart` über die **echte** Route, Node `routes-api.js:6059–6075` +
//! `services/optimizer/eos-restarter.js` (@84694cce):
//!
//! 1. POST bei idle-Engine → **202** `{ok:true, accepted:true, restart:status()}` mit `restart.canRestart:true`,
//!    `mode:"in_process"`, `helperSeenAt:null` (Node 6074, eos-restarter.js:106–129); der Neustart stößt genau
//!    einen Lauf an;
//! 2. sofort zweiter POST (Lauf flüchtig) → **202** `{alreadyRunning:true}` (Node 6064);
//! 3. Engine aus (`optimizer.eosProxy.enabled` fehlt/false) → **409** `{error:"eos_off", restart:status()}`
//!    (Node 6063, eos-restarter.js:45 `if (!proxy.enabled) return { ok: false, reason: 'eos_off' }`);
//! 4. kein Baustein/kein Engine-Port → **503** `{error:"eos_restart_unavailable"}` (Node 6061, Paritätsschutz);
//! 5. Verdrahtung: das echte `services()` setzt den Baustein (`eos_restart::install_default`).
//!
//! A-P09-7 · `GET /api/eos/restart-request` über die **echte** Route, Node `routes-api.js:7250–7254` +
//! `helperPoll` in `services/optimizer/eos-restarter.js:177–190` (@84694cce):
//!
//! 1. GET ohne Anforderung → 200 `{ok:true, requestedAt:null}` (Node 7252, Paritätsschutz);
//! 2. nach `POST /api/eos/restart` (Engine-Stub) → 200 + `requestedAt` als ms-Zahl (Node 7254, helperPoll);
//! 3. sofort zweites GET → `requestedAt:null` — die Anfrage ist verbraucht (helperPoll meldet sie einmalig).
//!
//! A-P09-8 · `POST /api/eos/solution-ready` über die **echte** Route, Node `routes-api.js:7259–7266` (@84694cce):
//!
//! 1. Loopback-POST bei verdrahtetem Baustein/Engine-Port → **204** ohne Body (Node 7265–7266); die
//!    Lösungs-Prüfung wird genau einmal angestoßen;
//! 2. ohne Baustein/Engine-Port → **503** `{ok:false, error:"eos_monitor_unavailable"}` (Node 7263, Paritätsschutz);
//! 3. Verdrahtung: das echte `services()` setzt den Baustein (`eos_solution_ready::install_default`).
//!
//! Jeder Test hat einen eigenen Datenordner, weil die Ports je Datenordner gesetzt sind (wie der Dienst-Registry).

use axum::body::Body;
use dvhub_core::http::AuthClass;
use dvhub_core::{Ctx, FakeClock, RouteTable};
use dvhub_optimizer::eos_remote_debug::{self, set_debug_bundle_port};
use dvhub_optimizer::eos_restart::{EnginePort, EosRestart, RestartExec, set_restart_ctl};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

fn ctx_at(root: &str) -> Ctx {
    Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(FakeClock::new(0)), dvhub_core::Paths::for_tests(root))
}

/// Die echte Route aus [`RouteTable`] suchen und damit anfragen (Status, Kopfzeilen, Body).
async fn get_remote_debug(ctx: &Ctx) -> (u16, http::HeaderMap, Vec<u8>) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::GET, "/api/eos/remote/debug").expect("Route vorhanden");
    assert_eq!(def.meta.auth, AuthClass::LanOrToken, "Auth wie registrationsseitig");
    let req = axum::extract::Request::builder().method(Method::GET).uri("/api/eos/remote/debug").body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, headers, body.to_vec())
}

fn header(headers: &http::HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
}

#[tokio::test]
async fn remote_debug_ohne_port_404_eos_remote_off() {
    let ctx = ctx_at("/x/eos-fern-ohne-port");
    let (status, _, body) = get_remote_debug(&ctx).await;
    // Node 7331: `if (!ctx.eosRemote?.fetchDebugBundle) return json(res, 404, { ok: false, error: 'eos_remote_off' });`
    assert_eq!(status, 404);
    assert_eq!(serde_json::from_slice::<Value>(&body).ok(), Some(json!({"ok": false, "error": "eos_remote_off"})));
}

#[tokio::test]
async fn remote_debug_port_ohne_paket_404_no_debug_bundle() {
    let ctx = ctx_at("/x/eos-fern-port-leer");
    set_debug_bundle_port(ctx.paths.data_dir.clone(), Some(Arc::new(|| None)));
    let (status, _, body) = get_remote_debug(&ctx).await;
    // Node 7333: `if (!b) return json(res, 404, { ok: false, error: 'no_debug_bundle' });`
    assert_eq!(status, 404);
    assert_eq!(serde_json::from_slice::<Value>(&body).ok(), Some(json!({"ok": false, "error": "no_debug_bundle"})));
}

#[tokio::test]
async fn remote_debug_paket_wird_als_anhang_ausgegeben() {
    let ctx = ctx_at("/x/eos-fern-paket");
    let bundle = json!({"jobId": "run-1 x", "plan": {"rows": 3}});
    let seen = bundle.clone();
    set_debug_bundle_port(ctx.paths.data_dir.clone(), Some(Arc::new(move || Some(seen.clone()))));
    let (status, headers, body) = get_remote_debug(&ctx).await;
    // Node 7336–7345: 200, JSON-Anhang, `safeId` = `String(b.jobId ?? '').replace(/[^A-Za-z0-9_-]/g, '')`.
    assert_eq!(status, 200);
    assert!(
        header(&headers, "content-type").is_some_and(|v| v.starts_with("application/json")),
        "content-type: {:?}",
        headers.get("content-type")
    );
    assert_eq!(header(&headers, "content-disposition").as_deref(), Some(r#"attachment; filename="eos-diagnose-run-1x.json""#));
    assert_eq!(header(&headers, "cache-control").as_deref(), Some("no-store"));
    assert_eq!(serde_json::from_slice::<Value>(&body).ok(), Some(bundle));
}

#[tokio::test]
async fn services_gestartet_ohne_port_404_eos_remote_off_wie_node() {
    // Echter Aufrufer: `services()` (Produktiv-Andockung). 1.1 hat keinen Fernrechendienst (`eos-remote.js` fehlt),
    // der Diagnosepaket-Port bleibt `None` → die Route antwortet 404 `eos_remote_off` wie Node ohne
    // `ctx.eosRemote` (routes-api.js:7331 `if (!ctx.eosRemote?.fetchDebugBundle) return json(res, 404,
    // { ok: false, error: 'eos_remote_off' });`).
    let ctx = ctx_at("/x/eos-fern-dienst");
    let _svcs = dvhub_optimizer::services(&ctx);
    assert!(eos_remote_debug::debug_bundle_port(&ctx).is_none(), "services() setzt keinen Diagnosepaket-Port (kein Fernrechendienst)");
    let (status, _, body) = get_remote_debug(&ctx).await;
    assert_eq!(status, 404);
    assert_eq!(serde_json::from_slice::<Value>(&body).ok(), Some(json!({"ok": false, "error": "eos_remote_off"})));
}

// --- A-P09-6 · POST /api/eos/restart -------------------------------------------------------------------------------

fn ctx_with_eos(root: &str, eos_enabled: bool) -> Ctx {
    let mut loaded = dvhub_core::empty_config(format!("{root}-config.json"));
    loaded.effective_config = json!({"optimizer": {"eosProxy": {"enabled": eos_enabled}}});
    Ctx::for_tests(loaded, Arc::new(FakeClock::new(0)), dvhub_core::Paths::for_tests(root))
}

/// Engine-Stub (Node `exec(['restart', serviceName])`, eos-restarter.js:157): zählt die Aufrufe und gibt den
/// „Neustart-Lauf“ erst frei, wenn der Test ihn freigibt – so bleibt `restarting` bis dahin wahr.
fn stub_ctl(engine: bool) -> (Arc<EosRestart>, Arc<Notify>, Arc<AtomicUsize>) {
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
    let port: EnginePort = Arc::new(move |_ctx: &Ctx| engine);
    (Arc::new(EosRestart::new(exec, port)), release, calls)
}

/// Die echte Route aus [`RouteTable`] suchen und damit anfragen (Status + JSON-Body).
async fn post_restart(ctx: &Ctx) -> (u16, Value) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::POST, "/api/eos/restart").expect("Route vorhanden");
    assert_eq!(def.meta.auth, AuthClass::LanOrToken, "Auth wie registrationsseitig");
    let req = axum::extract::Request::builder().method(Method::POST).uri("/api/eos/restart").body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

#[tokio::test]
async fn restart_post_202_und_stoesst_den_neustart_an() {
    let ctx = ctx_with_eos("/x/eos-restart-an", true);
    let (ctl, release, calls) = stub_ctl(true);
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));
    let (status, body) = post_restart(&ctx).await;
    // Node 6074: `return json(res, 202, { ok: true, accepted: true, restart: ctx.eosRestarter.status() });`
    assert_eq!(status, 202);
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["accepted"], json!(true));
    assert_eq!(body.get("alreadyRunning"), None);
    // Node `status()` (eos-restarter.js:106–129), prozess-intern adapted.
    let r = &body["restart"];
    assert_eq!(r["canRestart"], json!(true));
    assert_eq!(r["reason"], Value::Null);
    assert_eq!(r["serviceName"], json!("eos.service"));
    assert_eq!(r["stallRestartMin"], json!(90), "Default eos-restarter.js:27 (90 min)");
    assert_eq!(r["stalledForMin"], Value::Null);
    assert_eq!(r["restarting"], json!(true));
    assert_eq!(r["restarts"], json!(0));
    assert_eq!(r["lastRestart"]["ok"], json!(true), "Node 155: lastRestart = {{ …, ok: true, pending: true }}");
    assert_eq!(r["lastRestart"]["pending"], json!(true));
    assert_eq!(r["mode"], json!("in_process"));
    assert_eq!(r["helperSeenAt"], Value::Null);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "Der Neustart stößt genau einen Lauf an");
    release.notify_one();
}

#[tokio::test]
async fn restart_post_waehrend_des_laufs_202_already_running() {
    let ctx = ctx_with_eos("/x/eos-restart-laeuft", true);
    let (ctl, release, calls) = stub_ctl(true);
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));
    let (s1, b1) = post_restart(&ctx).await;
    assert_eq!(s1, 202);
    assert_eq!(b1.get("alreadyRunning"), None);
    let (s2, b2) = post_restart(&ctx).await;
    // Node 6064: `if (st.restarting) return json(res, 202, { ok: true, accepted: true, alreadyRunning: true, restart: st });`
    assert_eq!(s2, 202);
    assert_eq!(b2["ok"], json!(true));
    assert_eq!(b2["accepted"], json!(true));
    assert_eq!(b2["alreadyRunning"], json!(true));
    assert_eq!(b2["restart"]["restarting"], json!(true));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "Während des Laufs geht kein zweiter Neustart raus");
    release.notify_one();
}

#[tokio::test]
async fn restart_post_engine_aus_409_eos_off() {
    let ctx = ctx_with_eos("/x/eos-restart-aus", false);
    let (ctl, release, calls) = stub_ctl(true);
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));
    let (status, body) = post_restart(&ctx).await;
    // Node 6063: `if (!st.canRestart) return json(res, 409, { ok: false, error: st.reason, restart: st });`
    // eos-restarter.js:45: `if (!proxy.enabled) return { ok: false, reason: 'eos_off' };`
    assert_eq!(status, 409);
    assert_eq!(body["ok"], json!(false));
    assert_eq!(body["error"], json!("eos_off"));
    assert_eq!(body["restart"]["canRestart"], json!(false));
    assert_eq!(body["restart"]["reason"], json!("eos_off"));
    assert_eq!(body["restart"]["mode"], json!("in_process"));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "Kein Neustart ohne Enabled");
    release.notify_one();
}

#[tokio::test]
async fn restart_post_ohne_engine_port_503() {
    // (a) ohne Baustein: Node 6061 `if (!ctx.eosRestarter) return json(res, 503, { ok: false, error:
    // 'eos_restart_unavailable' });`
    let ctx_a = ctx_with_eos("/x/eos-restart-keiner", true);
    set_restart_ctl(ctx_a.paths.data_dir.clone(), None);
    let (status, body) = post_restart(&ctx_a).await;
    assert_eq!(status, 503);
    assert_eq!(body, json!({"ok": false, "error": "eos_restart_unavailable"}));
    // (b) Baustein ohne Engine-Port: genauso gibt es kein `ctx.eosRestarter` → 503.
    let ctx_b = ctx_with_eos("/x/eos-restart-ohne-port", true);
    let (ctl, release, _calls) = stub_ctl(false);
    set_restart_ctl(ctx_b.paths.data_dir.clone(), Some(ctl));
    let (status, body) = post_restart(&ctx_b).await;
    assert_eq!(status, 503);
    assert_eq!(body, json!({"ok": false, "error": "eos_restart_unavailable"}));
    release.notify_one();
}

#[tokio::test]
async fn services_verdrahten_den_neustart_baustein() {
    // Echter Aufrufer: `services()` dockt `eos_restart::install_default` an. Ohne Dienst-Start (kein Engine-Port)
    // bleibt die Route beim 503-Zweig; nach dem Start nimmt sie den 202/409-Pfad.
    let ctx = ctx_with_eos("/x/eos-restart-dienst", true);
    let _svcs = dvhub_optimizer::services(&ctx);
    assert!(dvhub_optimizer::eos_restart::is_installed(&ctx), "services() setzt den Neustart-Baustein");
    let (status, body) = post_restart(&ctx).await;
    assert_eq!(status, 503, "ohne Dienst-Takt gibt es keinen Engine-Port");
    assert_eq!(body, json!({"ok": false, "error": "eos_restart_unavailable"}));
}

// --- A-P09-7 · GET /api/eos/restart-request -------------------------------------------------------------------------------

/// Die echte Route aus [`RouteTable`] suchen und damit anfragen (Status + JSON-Body). Auth wie registrationsseitig:
/// Loopback (Node routes-api.js:7251 erzwingt `loopback_only` über den Authorizer).
async fn get_restart_request(ctx: &Ctx) -> (u16, Value) {
    get_restart_request_uri(ctx, "/api/eos/restart-request").await
}

async fn get_restart_request_uri(ctx: &Ctx, uri: &str) -> (u16, Value) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::GET, "/api/eos/restart-request").expect("Route vorhanden");
    assert_eq!(def.meta.auth, AuthClass::Loopback, "Auth wie registrationsseitig");
    let req = axum::extract::Request::builder().method(Method::GET).uri(uri).body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

#[tokio::test]
async fn restart_request_ohne_anforderung_requested_at_null() {
    let ctx = ctx_with_eos("/x/eos-rr-leer", true);
    // Node 7252: `if (!ctx.eosRestarter?.helperPoll) return json(res, 200, { ok: true, requestedAt: null });`
    let (status, body) = get_restart_request(&ctx).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"ok": true, "requestedAt": null}));
}

#[tokio::test]
async fn restart_request_meldet_und_verbraucht_die_anforderung() {
    let ctx = ctx_with_eos("/x/eos-rr-meldet", true);
    let (ctl, release, _calls) = stub_ctl(true);
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));
    let (s1, _b1) = post_restart(&ctx).await;
    assert_eq!(s1, 202, "Vorbedingung: `POST /api/eos/restart` legt die Anfrage ab (A-P09-6)");
    // Node routes-api.js:7254 + eos-restarter.js:177–190: `requestedAt` = `containerRequest.at` (ms) …
    let (s2, b2) = get_restart_request(&ctx).await;
    assert_eq!(s2, 200);
    assert_eq!(b2["ok"], json!(true));
    let requested_at = b2.get("requestedAt").expect("requestedAt-Feld");
    assert!(requested_at.is_number(), "requestedAt = ms-Zahl, hier: {requested_at}");
    // … eine Abfrage OHNE `?boot=` lässt sie offen (Node eos-restarter.js:179–182: `Number(undefined)` = NaN,
    // `helperBootAt` bleibt null) – Koordinator 11.12.: der Alt-Test verlangte hier fälschlich „verbraucht“.
    let (s3, b3) = get_restart_request(&ctx).await;
    assert_eq!(s3, 200);
    assert_eq!(&b3["requestedAt"], requested_at, "ohne boot bleibt die Anforderung offen: {b3}");
    // Erst ein Wächter-Start nach der Anforderung (`boot >= at`) schließt sie ab (Node 182–190) …
    let boot = requested_at.as_f64().unwrap_or(0.0) as i64 + 1;
    let (s4, b4) = get_restart_request_uri(&ctx, &format!("/api/eos/restart-request?boot={boot}")).await;
    assert_eq!(s4, 200);
    assert_eq!(b4, json!({"ok": true, "requestedAt": null}));
    // … danach bleibt sie geschlossen.
    let (s5, b5) = get_restart_request(&ctx).await;
    assert_eq!(s5, 200);
    assert_eq!(b5, json!({"ok": true, "requestedAt": null}));
    release.notify_one();
}

// --- A-P09-8 · POST /api/eos/solution-ready -------------------------------------------------------------------------------

use dvhub_optimizer::eos_solution_ready::{EosSolutionReady, set_solution_ready_ctl};

/// Engine-Port-Stub: Vorhanden-Sein fest (der 503-Zweig ist der andere Fall: „kein Engine-/Monitor-Port“, Node 7263).
fn engine_port(here: bool) -> dvhub_optimizer::eos_restart::EnginePort {
    Arc::new(move |_ctx: &Ctx| here)
}

/// „notifySolutionReady“-Stub (Node `ctx.eosMonitor.notifySolutionReady`): zählt die Aufrufe der Lösungs-Prüfung.
fn solution_stub(calls: Arc<AtomicUsize>) -> dvhub_optimizer::eos_solution_ready::SolutionReadyExec {
    Arc::new(move || {
        let c = calls.clone();
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    })
}

/// Die echte Route aus [`RouteTable`] suchen und mit Body anfragen (Node `req.resume()` verwirft ihn, 7261).
async fn post_solution_ready(ctx: &Ctx) -> (u16, Vec<u8>) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::POST, "/api/eos/solution-ready").expect("Route vorhanden");
    assert_eq!(def.meta.auth, AuthClass::Loopback, "Auth wie registrationsseitig (Node 7260: loopback_only)");
    let req = axum::extract::Request::builder()
        .method(Method::POST)
        .uri("/api/eos/solution-ready")
        .body(Body::from("{\"ready\":true}"))
        .expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, body.to_vec())
}

#[tokio::test]
async fn solution_ready_loopback_mit_engine_port_204_ohne_body() {
    let ctx = ctx_with_eos("/x/eos-sr-204", true);
    let calls = Arc::new(AtomicUsize::new(0));
    set_solution_ready_ctl(
        ctx.paths.data_dir.clone(),
        Some(Arc::new(EosSolutionReady::new(solution_stub(calls.clone()), engine_port(true)))),
    );
    let (status, body) = post_solution_ready(&ctx).await;
    // Node 7265–7266: `ctx.eosMonitor.notifySolutionReady().catch(() => {}); res.writeHead(204); res.end();`
    assert_eq!(status, 204);
    assert!(body.is_empty(), "204 ohne Body");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "Die Lösungs-Prüfung wurde angestoßen");
}

#[tokio::test]
async fn solution_ready_ohne_port_503() {
    let ctx = ctx_with_eos("/x/eos-sr-503", true);
    set_solution_ready_ctl(ctx.paths.data_dir.clone(), None);
    let (status, body) = post_solution_ready(&ctx).await;
    // Node 7263: `if (!ctx.eosMonitor?.notifySolutionReady) return json(res, 503, { ok: false, error: 'eos_monitor_unavailable' });`
    assert_eq!(status, 503);
    assert_eq!(serde_json::from_slice::<Value>(&body).ok(), Some(json!({"ok": false, "error": "eos_monitor_unavailable"})));
}

#[tokio::test]
async fn services_verdrahten_den_loesungs_melde_baustein() {
    // Echter Aufrufer: `services()` dockt `eos_solution_ready::install_default` an. Ohne Dienst-Takt (kein
    // Engine-Port) bleibt die Route beim 503-Zweig; der Baustein ist trotzdem gesetzt.
    let ctx = ctx_with_eos("/x/eos-sr-dienst", true);
    let _svcs = dvhub_optimizer::services(&ctx);
    assert!(dvhub_optimizer::eos_solution_ready::is_installed(&ctx), "services() setzt den Lösungs-Melde-Baustein");
    let (status, body) = post_solution_ready(&ctx).await;
    assert_eq!(status, 503, "ohne Dienst-Takt gibt es keinen Engine-Port");
    assert_eq!(serde_json::from_slice::<Value>(&body).ok(), Some(json!({"ok": false, "error": "eos_monitor_unavailable"})));
}
