//! Routen `/api/db/*` (Node `routes/admin-routes.js` 381–520) und `/api/storage/*` (Node `routes-api.js` 5930–5960)
//! @84694cce. Auth/LAN-Gruppen wie `schema/routes.json`; die Prüfung macht das Gerüst (`dvhub-api`).

use crate::db_backup::{PgRuntime, SysRunner, admin_database, pg_dump_command, run_db_restore};
use crate::dump_stream::{DumpStart, start_dump};
use crate::service::{StoreRuntime, data_dir, is_container};
use crate::timescale_maintenance::{read_timescale_status, run_timescale_ext_upgrade};
use dvhub_core::Ctx;
use dvhub_core::events::{Actor, Severity};
use dvhub_core::http::{self as dh, AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;

const P: &str = "P11";
/// Node `MAX_RESTORE_BYTES` (8 GB).
pub const MAX_RESTORE_BYTES: u64 = 8 * 1024 * 1024 * 1024;

pub fn routes(rt: Arc<StoreRuntime>) -> Vec<RouteDef> {
    let r = |f: fn(Arc<StoreRuntime>, Request, Ctx) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>>| {
        let rt = rt.clone();
        handler(move |req, ctx| f(rt.clone(), req, ctx))
    };
    vec![
        RouteDef::new(P, Method::GET, PathMatch::Exact("/api/db/backup"), AuthClass::TokenOnly, r(|rt, q, c| Box::pin(backup(rt, q, c)))),
        RouteDef::new(
            P,
            Method::POST,
            PathMatch::Exact("/api/db/backup/ticket"),
            AuthClass::TokenOnly,
            r(|rt, q, c| Box::pin(backup_ticket(rt, q, c))),
        ),
        RouteDef::new(
            P,
            Method::GET,
            PathMatch::Exact("/api/db/backup/file"),
            AuthClass::Ticket,
            r(|rt, q, c| Box::pin(backup_file(rt, q, c))),
        ),
        RouteDef::new(
            P,
            Method::POST,
            PathMatch::Exact("/api/db/backup/run"),
            AuthClass::LanOrToken,
            r(|rt, q, c| Box::pin(backup_run(rt, q, c))),
        ),
        RouteDef::new(
            P,
            Method::GET,
            PathMatch::Exact("/api/db/backup/status"),
            AuthClass::LanOrToken,
            r(|rt, q, c| Box::pin(backup_status(rt, q, c))),
        )
        .lan_group("history"),
        RouteDef::new(
            P,
            Method::POST,
            PathMatch::Exact("/api/db/restore"),
            AuthClass::TokenOnly,
            r(|rt, q, c| Box::pin(restore(rt, q, c))),
        ),
        RouteDef::new(
            P,
            Method::GET,
            PathMatch::Exact("/api/db/timescale/status"),
            AuthClass::LanOrToken,
            r(|rt, q, c| Box::pin(ts_status(rt, q, c))),
        )
        .lan_group("history"),
        RouteDef::new(
            P,
            Method::POST,
            PathMatch::Exact("/api/db/timescale/upgrade"),
            AuthClass::ServiceAction,
            r(|rt, q, c| Box::pin(ts_upgrade(rt, q, c))),
        ),
        RouteDef::new(
            P,
            Method::POST,
            PathMatch::Exact("/api/storage/profile"),
            AuthClass::LanOrToken,
            r(|rt, q, c| Box::pin(storage_profile(rt, q, c))),
        ),
        RouteDef::new(
            P,
            Method::GET,
            PathMatch::Exact("/api/storage/status"),
            AuthClass::LanOrToken,
            r(|rt, q, c| Box::pin(storage_status(rt, q, c))),
        )
        .lan_group("status"),
    ]
}

fn db_enabled(ctx: &Ctx) -> Option<Value> {
    let cfg = ctx.config.effective();
    if cfg.pointer("/telemetry/enabled").is_some_and(js_truthy) {
        cfg.pointer("/telemetry/database").filter(|d| js_truthy(d)).cloned()
    } else {
        None
    }
}

/// JS-Wahrheit eines Konfigwerts (`!x`): `0.0` ist wie `0` falsch.
fn js_truthy(v: &Value) -> bool {
    dvhub_types::jsvalue::truthy(Some(v))
}

fn disabled() -> Response {
    dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "telemetry database disabled"}))
}

fn code(n: u16) -> StatusCode {
    StatusCode::from_u16(n).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Absender wie Node `actorContext(req)` (IP aus der Verbindung bzw. `x-forwarded-for` wertet das Gerüst aus).
fn actor(req: &Request) -> Actor {
    let h = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let ip = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_string());
    Actor { ip, ua: h("user-agent"), session: h("x-dvhub-session") }
}

fn service_actions_enabled() -> bool {
    std::env::var("DV_ENABLE_SERVICE_ACTIONS").ok().as_deref() == Some("1")
}

fn query(req: &Request, key: &str) -> Option<String> {
    req.uri().query()?.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then(|| v.replace('+', " "))
    })
}

/// So lange gilt ein Download-Schein, und so viele dürfen zugleich offen sein.
const TICKET_MS: i64 = 2 * 60_000;
const TICKETS_MAX: usize = 8;

/// Einmal-Schein für einen Datenbank-Download. Ein Browser schreibt große Dateien nur über einen gewöhnlichen Link direkt
/// auf die Platte, und einem Link kann er das API-Token nicht mitgeben.
struct Ticket {
    id: String,
    scope: String,
    until: i64,
    /// Token der Box beim Ausstellen: Wird es gedreht oder zurückgezogen, gilt der Schein nicht mehr.
    token: String,
}

/// Offene Scheine (nur im Speicher; ein Neustart verwirft sie).
#[derive(Default)]
pub struct BackupTickets(std::sync::Mutex<Vec<Ticket>>);

impl BackupTickets {
    fn issue(&self, scope: &str, token: &str, now: i64) -> String {
        let id = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let mut l = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        l.retain(|t| t.until > now);
        if l.len() >= TICKETS_MAX {
            l.remove(0);
        }
        l.push(Ticket { id: id.clone(), scope: scope.into(), until: now + TICKET_MS, token: token.into() });
        id
    }

    /// Löst den Schein ein (danach ist er verbraucht) und nennt seinen Umfang.
    fn redeem(&self, id: &str, token: &str, now: i64) -> Option<String> {
        let mut l = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let i = l.iter().position(|t| dh::ct_eq(t.id.as_bytes(), id.as_bytes()))?;
        let t = l.remove(i);
        // Obere Grenze auch nach unten prüfen: Stellt jemand die Uhr zurück, lebt der Schein nicht länger.
        (now < t.until && t.until - now <= TICKET_MS && !token.is_empty() && t.token == token).then_some(t.scope)
    }
}

fn api_token(ctx: &Ctx) -> String {
    ctx.config.effective().get("apiToken").and_then(Value::as_str).unwrap_or_default().to_string()
}

fn scope_of(req: &Request) -> String {
    query(req, "scope").filter(|s| !s.is_empty()).unwrap_or_else(|| "full".into())
}

async fn backup_ticket(rt: Arc<StoreRuntime>, req: Request, ctx: Ctx) -> Response {
    let Some(db) = db_enabled(&ctx) else { return disabled() };
    let scope = scope_of(&req);
    // Was sich vorher prüfen lässt, hier melden: Nach dem Link sieht man keinen Fehlertext mehr.
    if let Err((c, body)) = pg_dump_command(&scope, &db, &PgRuntime::from_process()) {
        return dh::json(code(c), &body);
    }
    let id = rt.tickets.issue(&scope, &api_token(&ctx), ctx.clock.now_ms());
    let url = format!("/api/db/backup/file?ticket={id}");
    dh::json(StatusCode::OK, &json!({"ok": true, "url": url, "expiresInSec": TICKET_MS / 1000}))
}

async fn backup_file(rt: Arc<StoreRuntime>, req: Request, ctx: Ctx) -> Response {
    let id = query(&req, "ticket").unwrap_or_default();
    match rt.tickets.redeem(&id, &api_token(&ctx), ctx.clock.now_ms()) {
        Some(scope) => backup_scope(scope, &ctx).await,
        None => dh::text(
            StatusCode::FORBIDDEN,
            "Dieser Download-Link gilt nicht mehr (er gilt nur einmal und nur kurz). Bitte die Sicherung in den Einstellungen neu herunterladen.",
        ),
    }
}

async fn backup(_rt: Arc<StoreRuntime>, req: Request, ctx: Ctx) -> Response {
    backup_scope(scope_of(&req), &ctx).await
}

async fn backup_scope(scope: String, ctx: &Ctx) -> Response {
    let Some(db) = db_enabled(ctx) else { return disabled() };
    let stamp = crate::db_backup_scheduler::stamp(ctx.clock.now_ms());
    let ev = ctx.events.clone();
    let log: crate::dump_stream::DumpLog = std::sync::Arc::new(move |e: &str, d: Value| ev.push(e, d, Severity::Info));
    let rt = PgRuntime::from_process();
    let db = admin_database(&db, &rt, &SysRunner).await;
    let (cmd, args, env) = match pg_dump_command(&scope, &db, &rt) {
        Ok(x) => x,
        Err((c, body)) => return dh::json(code(c), &body),
    };
    match start_dump(&cmd, &args, &env, &scope, log).await {
        DumpStart::Error(c, body) => dh::json(code(c), &body),
        DumpStart::Stream(b) => {
            let mut r =
                dh::download(&crate::db_backup::backup_filename(&scope, &stamp), "application/octet-stream", axum::body::Body::new(*b));
            r.headers_mut().insert(http::header::CACHE_CONTROL, http::HeaderValue::from_static("no-store"));
            r
        }
    }
}

async fn backup_status(rt: Arc<StoreRuntime>, _req: Request, _ctx: Ctx) -> Response {
    match rt.backup.get() {
        None => dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "backup scheduler unavailable"})),
        Some(s) => dh::json(StatusCode::OK, &json!({"ok": true, "status": s.status()})),
    }
}

async fn backup_run(rt: Arc<StoreRuntime>, _req: Request, _ctx: Ctx) -> Response {
    let Some(s) = rt.backup.get() else {
        return dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "backup scheduler unavailable"}));
    };
    // Als eigener Auftrag: ein verworfener HTTP-Handler lässt Sicherung und Laufsperre nicht halb zurück (V-DB P2).
    let s = s.clone();
    let r = tokio::spawn(async move { s.run_now("manual").await })
        .await
        .unwrap_or_else(|_| json!({"ok": false, "error": "backup task failed"}));
    dh::json(if r["ok"] == json!(true) { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR }, &r)
}

async fn restore(_rt: Arc<StoreRuntime>, req: Request, ctx: Ctx) -> Response {
    let container = is_container();
    if !container && !service_actions_enabled() {
        return dh::json(StatusCode::FORBIDDEN, &json!({"ok": false, "error": "service actions disabled"}));
    }
    let Some(db) = db_enabled(&ctx) else { return disabled() };
    let who = actor(&req);
    let tmp = std::env::temp_dir().join(format!("dvhub-restore-{}.dump", uuid::Uuid::new_v4()));
    let bytes = match save_upload(req, &tmp).await {
        Ok(n) => n,
        Err(e) => {
            let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&tmp));
            return if e == "TOO_LARGE" {
                dh::json(StatusCode::PAYLOAD_TOO_LARGE, &json!({"ok": false, "error": "body_too_large"}))
            } else {
                dh::json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "upload_failed", "detail": e}))
            };
        }
    };
    let magic = std::fs::File::open(&tmp).ok().and_then(|mut f| {
        use std::io::Read;
        let mut h = [0u8; 5];
        f.read_exact(&mut h).ok().map(|_| &h == b"PGDMP")
    });
    if magic != Some(true) {
        let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&tmp));
        return dh::json(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "invalid_dump", "hint": "Erwartet wird eine .dump-Datei im pg_dump-Custom-Format (-Fc)."}),
        );
    }
    ctx.events.push_by("db_restore_start", json!({"bytes": bytes}), Severity::Warn, who.clone());
    // Eigener Auftrag (V-DB P1): bricht der HTTP-Handler ab, laufen Wiederherstellung samt Aufräumen
    // (Sperre lösen, Wiederherstellungsmodus verlassen) trotzdem zu Ende, wie bei Node.
    let tmp_s = tmp.to_string_lossy().into_owned();
    let r = tokio::spawn(async move {
        let r = run_db_restore(&db, &tmp_s, &PgRuntime::from_process(), &SysRunner).await;
        let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&tmp_s));
        r
    })
    .await
    .unwrap_or_else(|_| json!({"ok": false, "code": null, "stderr": "restore task failed", "hadTimescale": false}));
    if r["ok"] == json!(true) {
        ctx.events.push_by(
            "db_restore_ok",
            json!({"bytes": bytes, "hadTimescale": r["hadTimescale"], "ignoredErrors": r["ignoredErrors"]}),
            Severity::Warn,
            who,
        );
        return dh::json(
            StatusCode::OK,
            &json!({"ok": true, "hadTimescale": r["hadTimescale"], "ignoredErrors": r["ignoredErrors"], "restartRecommended": true}),
        );
    }
    let stderr = r["stderr"].as_str().unwrap_or_default();
    ctx.events.push_by(
        "db_restore_failed",
        json!({"bytes": bytes, "code": r["code"], "stderr": stderr.chars().take(300).collect::<String>()}),
        Severity::Error,
        who,
    );
    dh::json(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({"ok": false, "error": "restore_failed", "code": r["code"], "detail": stderr.chars().take(800).collect::<String>(), "hadTimescale": r["hadTimescale"], "restartRecommended": true}),
    )
}

/// Node `saveUploadToFile`: Körper ohne Puffern in die Datei, Obergrenze 8 GB.
async fn save_upload(req: Request, file: &std::path::Path) -> Result<u64, String> {
    use axum::body::HttpBody;
    use tokio::io::AsyncWriteExt;
    let mut f = tokio::fs::File::create(file).await.map_err(|e| e.to_string())?;
    let mut body = req.into_body();
    let mut n: u64 = 0;
    loop {
        let frame = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
        match frame {
            None => break,
            Some(Err(e)) => return Err(e.to_string()),
            Some(Ok(fr)) => {
                if let Ok(data) = fr.into_data() {
                    n += data.len() as u64;
                    if n > MAX_RESTORE_BYTES {
                        return Err("TOO_LARGE".into());
                    }
                    f.write_all(&data).await.map_err(|e| e.to_string())?;
                }
            }
        }
    }
    f.flush().await.map_err(|e| e.to_string())?;
    Ok(n)
}

async fn ts_status(_rt: Arc<StoreRuntime>, _req: Request, ctx: Ctx) -> Response {
    let Some(db) = db_enabled(&ctx) else { return disabled() };
    let file = data_dir().join("timescale-status.json");
    dh::json(StatusCode::OK, &read_timescale_status(Some(&file), &db, &SysRunner).await)
}

async fn ts_upgrade(_rt: Arc<StoreRuntime>, req: Request, ctx: Ctx) -> Response {
    if !service_actions_enabled() {
        return dh::json(StatusCode::FORBIDDEN, &json!({"ok": false, "error": "service actions disabled"}));
    }
    let Some(db) = db_enabled(&ctx) else { return disabled() };
    let who = actor(&req);
    ctx.events.push_by("timescale_upgrade_start", json!({}), Severity::Warn, who.clone());
    let sleep = |ms: u64| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(tokio::time::sleep(std::time::Duration::from_millis(ms)))
    };
    let mut r = run_timescale_ext_upgrade(&db, &SysRunner, &sleep).await;
    if r["ok"] == json!(true) && r["restarted"] == json!(true) && r.get("alreadyCurrent").is_none_or(|v| !js_truthy(v)) {
        ctx.events.push_by("timescale_upgrade_ok", json!({"from": r["from"], "to": r["to"]}), Severity::Warn, who);
        r["appRestartScheduled"] = json!(true);
        // Node: ctx.scheduleServiceRestart() NACH der Antwort → `dvhub-ops` (Port `ops_control`); der Port startet erst nach
        // der laufenden Antwort neu. Protokoll wie bisher (die Vorgabe ohne `dvhub-ops` meldet nur).
        ctx.events.push("service_restart_requested", json!({"reason": "timescale_upgrade"}), Severity::Warn);
        ctx.ports.ops_control.get().request_service_restart("timescale_upgrade");
        return dh::json(StatusCode::OK, &r);
    }
    if r["ok"] == json!(true) {
        ctx.events.push_by("timescale_upgrade_noop", json!({"from": r["from"]}), Severity::Info, who);
        r["appRestartScheduled"] = json!(false);
        return dh::json(StatusCode::OK, &r);
    }
    let detail: String = r["detail"].as_str().unwrap_or_default().chars().take(200).collect();
    ctx.events.push_by("timescale_upgrade_failed", json!({"error": r["error"], "detail": detail}), Severity::Error, who);
    r["appRestartScheduled"] = json!(false);
    dh::json(StatusCode::INTERNAL_SERVER_ERROR, &r)
}

async fn storage_status(rt: Arc<StoreRuntime>, _req: Request, ctx: Ctx) -> Response {
    let mut out = json!({"ok": true});
    let st = rt.guard.get().and_then(|g| g.status()).unwrap_or_else(|| json!({"level": "unbekannt"}));
    if let (Some(o), Some(s)) = (out.as_object_mut(), st.as_object()) {
        for (k, v) in s {
            o.insert(k.clone(), v.clone());
        }
    }
    out["compression"] = rt.guard.get().map(|g| g.compression_status()).unwrap_or(Value::Null);
    out["timescaleTuning"] = rt.tuning.lock().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or(Value::Null);
    out["container"] = json!(is_container());
    let full = ctx.config.effective().pointer("/telemetry/logRetention/mode") == Some(&json!("full"));
    out["logMode"] = json!(if full { "full" } else { "standard" });
    dh::json(StatusCode::OK, &out)
}

async fn storage_profile(rt: Arc<StoreRuntime>, req: Request, ctx: Ctx) -> Response {
    let who = actor(&req);
    let body = match read_json(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let choice = match body.get("choice") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(o) => o.to_string(),
    };
    if !["auto", "gross", "mittel", "klein", "winzig"].contains(&choice.as_str()) {
        return dh::json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "choice must be auto, gross, mittel, klein or winzig"}));
    }
    let r = match rt.guard.get() {
        None => json!({"ok": false, "error": "storage_guard_unavailable"}),
        Some(g) => match g.choose_profile(&choice) {
            Ok(st) => json!({"ok": true, "mode": st.get("mode"), "base": st.get("base"), "profile": g.profile_view(), "applying": true}),
            Err(e) => json!({"ok": false, "error": e}),
        },
    };
    let ok = r["ok"] == json!(true);
    ctx.events.push_by(
        "storage_profile_request",
        json!({"choice": choice, "ok": ok, "error": r.get("error").cloned().unwrap_or(Value::Null)}),
        Severity::Info,
        who,
    );
    if r["error"] == json!("storage_guard_unavailable") {
        return dh::json(StatusCode::SERVICE_UNAVAILABLE, &r);
    }
    dh::json(if ok { StatusCode::OK } else { StatusCode::CONFLICT }, &r)
}

/// Node `readJsonBody` (Fehler → 400 `invalid json`, leerer Körper → `{}`).
async fn read_json(req: Request) -> Result<Value, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
        .await
        .map_err(|_| dh::json(StatusCode::PAYLOAD_TOO_LARGE, &json!({"ok": false, "error": "body_too_large"})))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| dh::json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid json"})))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use http_body_util_shim::to_json;

    /// Node: `!cfg.telemetry?.enabled` – `0.0` ist falsy wie `0`.
    #[test]
    fn null_komma_null_ist_falsy() {
        assert!(!js_truthy(&serde_json::from_str("0.0").unwrap()));
        assert!(!js_truthy(&json!(0)));
        assert!(!js_truthy(&json!("")));
        assert!(!js_truthy(&json!(false)));
        assert!(js_truthy(&json!(0.5)));
        assert!(js_truthy(&json!({})));
    }

    mod http_body_util_shim {
        pub async fn to_json(r: dvhub_core::http::Response) -> (u16, serde_json::Value) {
            let s = r.status().as_u16();
            let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            (s, serde_json::from_slice(&b).unwrap_or(serde_json::Value::Null))
        }
    }

    fn ctx(cfg: Value) -> Ctx {
        let mut lc = dvhub_core::empty_config("/x/config.json");
        lc.effective_config = cfg;
        Ctx::for_tests(lc, Arc::new(dvhub_core::FakeClock::new(0)), dvhub_core::Paths::for_tests("/x"))
    }

    fn post(body: &str) -> Request {
        http::Request::builder().method("POST").uri("/x").body(axum::body::Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn routen_wie_schema() {
        let rt = StoreRuntime::new(None);
        let defs = routes(rt);
        let schema: Value = serde_json::from_str(include_str!("../../../schema/routes.json")).unwrap();
        let list = schema.as_array().cloned().or_else(|| schema.get("routes").and_then(Value::as_array).cloned()).unwrap();
        let want: Vec<(String, String, String, Option<String>)> = list
            .iter()
            .filter(|r| r["package"] == "P11")
            .map(|r| {
                (
                    r["method"].as_str().unwrap().into(),
                    r["path"].as_str().unwrap().into(),
                    r["auth"].as_str().unwrap().into(),
                    r["lanGroup"].as_str().map(str::to_string),
                )
            })
            .collect();
        assert_eq!(want.len(), 10);
        for d in &defs {
            let m = &d.meta;
            let got = (m.method.to_string(), m.path.as_str().to_string(), format!("{:?}", m.auth), m.lan_group.map(str::to_string));
            assert!(want.contains(&got), "{got:?} nicht in {want:?}");
        }
        assert_eq!(defs.len(), 10);
    }

    /// Ein Schein gilt einmal, zwei Minuten und nur, solange das Token der Box dasselbe ist.
    #[test]
    fn schein_gilt_einmal_und_kurz() {
        let t = BackupTickets::default();
        let id = t.issue("energy15m", "A", 1000);
        assert_eq!(id.len(), 64);
        assert_eq!(t.redeem("", "A", 1000), None);
        assert_eq!(t.redeem(&id[..63], "A", 1000), None);
        assert_eq!(t.redeem(&id, "A", 1000 + TICKET_MS - 1).as_deref(), Some("energy15m"));
        assert_eq!(t.redeem(&id, "A", 1001), None, "nur einmal");
        for (wer, wann) in [("A", 1000 + TICKET_MS), ("A", 999), ("B", 1000), ("", 1000)] {
            let id = t.issue("full", "A", 1000);
            assert_eq!(t.redeem(&id, wer, wann), None, "{wer} {wann}");
            assert_eq!(t.redeem(&id, "A", 1000), None, "auch ein abgelehnter Versuch verbraucht ihn");
        }
        let alt = t.issue("full", "A", 1000);
        let ids: Vec<String> = (0..TICKETS_MAX).map(|_| t.issue("full", "A", 1000)).collect();
        assert_eq!(t.redeem(&alt, "A", 1000), None, "ältester weicht");
        assert!(ids.iter().all(|i| t.redeem(i, "A", 1000).is_some()));
    }

    #[tokio::test]
    async fn download_mit_schein() {
        let rt = StoreRuntime::new(None);
        let db = json!({"name": "dvhub", "user": "dvhub", "password": "x", "host": "127.0.0.1"});
        let c = ctx(json!({"apiToken": "A", "telemetry": {"enabled": true, "database": db}}));
        let get = |u: &str| http::Request::builder().uri(u).body(axum::body::Body::empty()).unwrap();
        let (s, v) = to_json(backup_ticket(rt.clone(), get("/x?scope=gibtesnicht"), c.clone()).await).await;
        assert_eq!(s, 400, "{v}");
        let (s, v) = to_json(backup_ticket(rt.clone(), get("/x?scope=energy15m"), c.clone()).await).await;
        assert_eq!((s, v["ok"].clone(), v["expiresInSec"].clone()), (200, json!(true), json!(120)), "{v}");
        let url = v["url"].as_str().unwrap().to_string();
        assert!(url.starts_with("/api/db/backup/file?ticket=") && !url.contains("scope"));
        // Hier gibt es kein pg_dump: Es zählt, dass der Schein angenommen wird und danach verbraucht ist.
        let r = backup_file(rt.clone(), get(&url), c.clone()).await;
        assert_ne!(r.status(), StatusCode::FORBIDDEN);
        let r = backup_file(rt.clone(), get(&url), c.clone()).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert_eq!(backup_file(rt, get("/x"), c).await.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn speicher_routen_ohne_wache() {
        let rt = StoreRuntime::new(None);
        let c = ctx(json!({"telemetry": {"logRetention": {"mode": "full"}}}));
        let (s, v) = to_json(storage_status(rt.clone(), post(""), c.clone()).await).await;
        assert_eq!(s, 200);
        assert_eq!(v["level"], "unbekannt");
        assert_eq!(v["logMode"], "full");
        assert_eq!(v["compression"], Value::Null);
        let (s, v) = to_json(storage_profile(rt.clone(), post(r#"{"choice":"riesig"}"#), c.clone()).await).await;
        assert_eq!((s, v["error"].as_str().unwrap()), (400, "choice must be auto, gross, mittel, klein or winzig"));
        let (s, v) = to_json(storage_profile(rt.clone(), post(r#"{"choice":"klein"}"#), c.clone()).await).await;
        assert_eq!((s, v), (503, json!({"ok": false, "error": "storage_guard_unavailable"})));
        let (s, _) = to_json(storage_profile(rt.clone(), post("{kaputt"), c.clone()).await).await;
        assert_eq!(s, 400);
        let (s, v) = to_json(backup_status(rt.clone(), post(""), c.clone()).await).await;
        assert_eq!((s, v["error"].as_str().unwrap()), (503, "backup scheduler unavailable"));
        let (s, v) = to_json(ts_status(rt.clone(), post(""), c.clone()).await).await;
        assert_eq!((s, v), (503, json!({"ok": false, "error": "telemetry database disabled"})));
    }
}
