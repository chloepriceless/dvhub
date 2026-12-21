//! `/api/admin/*` über die ganze Kette mit ersetztem Prozess-Starter. Erwartungen aus `routes/admin-routes.js` @84694cce.
//! Ein Test (globale Ersatz-Plätze für `Exec` und Dienst-Einstellungen).

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_api::admin_routes::{AdminSettings, Exec, ExecErr, ExecOut, set_admin_settings, set_exec};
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
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(1_765_195_200_000)), Paths::for_tests(dir));
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
    let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
    (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
}

async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:8080")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("x-actor", "tester");
    let mut req = req.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
    let r = app.clone().oneshot(req).await.expect("antwort");
    let (p, b) = r.into_parts();
    let bytes = b.collect().await.expect("body").to_bytes();
    (p.status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Antworten nach Befehlszeile (Präfix), Aufrufe werden mitgeschrieben.
struct FakeExec {
    calls: Mutex<Vec<String>>,
    answers: Vec<(&'static str, Result<&'static str, (i32, &'static str)>)>,
}

#[async_trait::async_trait]
impl Exec for FakeExec {
    async fn run(&self, cmd: &str, args: &[String], _t: u64, _cwd: Option<&Path>) -> Result<ExecOut, ExecErr> {
        let line = std::iter::once(cmd.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        self.calls.lock().expect("calls").push(line.clone());
        for (pre, a) in &self.answers {
            if line.starts_with(pre) {
                return match a {
                    Ok(o) => Ok(ExecOut { stdout: (*o).into(), stderr: String::new() }),
                    Err((c, e)) => Err(ExecErr {
                        code: Some(*c),
                        stderr: (*e).into(),
                        message: format!("Command failed: {line}"),
                        ..ExecErr::default()
                    }),
                };
            }
        }
        Err(ExecErr { code: Some(127), message: format!("kein Ersatz für {line}"), ..ExecErr::default() })
    }
}

fn disk(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).expect("lesen")).expect("json")
}

#[tokio::test]
async fn admin_routen_wie_node() {
    let fake = Arc::new(FakeExec {
        calls: Mutex::new(Vec::new()),
        answers: vec![
            ("sudo -n systemctl is-active dvhub.service", Ok("active\n")),
            ("sudo -n systemctl show dvhub.service --property=Id", Ok("dvhub.service\n")),
            ("sudo -n systemctl show dvhub.service", Ok("active\nrunning\nenabled\n")),
            ("sudo -n /usr/local/libexec/dvhub-apt refresh", Ok("")),
            (
                "sudo -n /usr/local/libexec/dvhub-apt list-upgradable",
                Ok(
                    "Listing...\nopenssl/stable-security 3.0.15-1 arm64 [upgradable from: 3.0.14-1]\ncurl/stable 8.1 arm64 [upgradable from: 8.0]\n",
                ),
            ),
            ("sudo -n /usr/local/libexec/dvhub-update fetch", Ok("")),
            ("git rev-parse HEAD", Ok("84694cce0123456789abcdef0123456789abcdef\n")),
            ("git describe --tags --exact-match HEAD", Ok("v1.0.12\n")),
            ("git tag --merged origin/main", Ok("v1.0.13\nv1.0.12\nci-7\n")),
            ("git log --oneline v1.0.12..v1.0.13", Ok("aaaaaaa fix: x\nbbbbbbb feat: y\n")),
        ],
    });
    set_exec(fake.clone());

    let dir = tmp("admin");
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));

    // Dienst-Aktionen aus (ENV fehlt): 403 wortgleich, Gesundheit sagt „disabled“.
    set_admin_settings(AdminSettings { service_actions_enabled: false, service_name: "dvhub.service".into(), use_sudo: true });
    for (m, p) in [
        (Method::GET, "/api/admin/system/info"),
        (Method::POST, "/api/admin/service/restart"),
        (Method::GET, "/api/admin/update/check"),
        (Method::GET, "/api/admin/update/status"),
        (Method::POST, "/api/admin/update/rollback"),
        (Method::POST, "/api/admin/update/channel"),
        (Method::POST, "/api/admin/system/reboot"),
    ] {
        let (s, b) = call(&app, m, p, None).await;
        assert_eq!((s, b), (StatusCode::FORBIDDEN, json!({ "ok": false, "error": "service actions disabled" })), "{p}");
    }
    let (s, h) = call(&app, Method::GET, "/api/admin/health", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["service"]["status"], "disabled");
    assert_eq!(h["service"]["detail"], "Service-Aktionen sind per ENV deaktiviert.");
    let ids: Vec<&str> = h["checks"].as_array().expect("checks").iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids, ["config", "setup", "meter", "epex", "service_actions", "telemetry"]);
    assert_eq!(h["runtime"]["transport"], "modbus");
    assert!(fake.calls.lock().expect("c").is_empty(), "ohne Dienst-Aktionen läuft kein Programm");

    // Token drehen: neues 64-Hex-Token auf der Platte, Ereignis mit Fingerabdrücken.
    let (s, b) = call(&app, Method::POST, "/api/admin/token/rotate", None).await;
    assert_eq!(s, StatusCode::OK);
    let new_token = b["token"].as_str().expect("token").to_string();
    assert_eq!(new_token.len(), 64);
    assert!(new_token.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(disk(&dir)["apiToken"], new_token);
    let ev = ctx.events.recent(50).into_iter().find(|e| e.event == "token_rotated").expect("token_rotated");
    assert_eq!(ev.details["actor"], "tester");
    assert_eq!(ev.details["newFingerprint"], b["fingerprint"]);
    assert_ne!(ev.details["oldFingerprint"], ev.details["newFingerprint"]);

    // Danach gilt nur noch das neue Token – zurückdrehen per Konfig, damit die Folge-Aufrufe durchgehen.
    let mut c = disk(&dir);
    c["apiToken"] = TOKEN.into();
    std::fs::write(dir.join("config.json"), c.to_string()).expect("schreiben");
    let (ctx, app) = setup(&dir, c);

    // Token zurückziehen ohne Dienst-Aktionen: gespeichert, aber 503 (kein Neustart).
    let (s, b) = call(&app, Method::POST, "/api/admin/token/revoke", None).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(b["restart"], "not_available");
    assert_eq!(b["error"], "service_actions_disabled");
    assert!(b["revokedFingerprint"].as_str().is_some_and(|f| !f.is_empty()));
    assert_eq!(disk(&dir)["apiToken"], "");
    assert!(ctx.events.recent(50).iter().any(|e| e.event == "token_revoked"));

    // Dienst-Aktionen an.
    let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
    set_admin_settings(AdminSettings { service_actions_enabled: true, service_name: "dvhub.service".into(), use_sudo: true });

    let (s, h) = call(&app, Method::GET, "/api/admin/health", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["service"]["status"], "active");
    assert_eq!(h["service"]["detail"], "systemctl erreichbar");
    assert_eq!(h["service"]["show"], "active\nrunning\nenabled");
    let sa = h["checks"].as_array().expect("c").iter().find(|c| c["id"] == "service_actions").cloned().expect("sa");
    assert_eq!(sa["ok"], true);
    assert_eq!(sa["detail"], "Service dvhub.service: active");

    let (s, b) = call(&app, Method::POST, "/api/admin/service/restart", None).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(b, json!({ "ok": true, "accepted": true, "service": "dvhub.service", "message": "Service restart scheduled" }));
    assert!(ctx.events.recent(50).iter().any(|e| e.event == "service_restart_scheduled"));

    let (s, b) = call(&app, Method::GET, "/api/admin/system/updates/check", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["totalCount"], 2);
    assert_eq!(b["securityCount"], 1);
    assert_eq!(b["packages"][0], json!({ "name": "openssl", "newVersion": "3.0.15-1", "currentVersion": "3.0.14-1" }));

    // git-Modus (kein .dvhub-release.json): Prüfen wie Node, Anwenden → A13, Status nur `mode: git`.
    let (s, b) = call(&app, Method::GET, "/api/admin/update/check", None).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["channel"], "stable");
    assert_eq!(b["current"]["tag"], "v1.0.12");
    assert_eq!(b["current"]["revision"], "84694cc");
    assert_eq!(b["latest"], json!({ "tag": "v1.0.13", "revision": null }));
    assert_eq!(b["updateAvailable"], true);
    assert_eq!(b["availableVersions"], json!(["v1.0.13", "v1.0.12"]));
    assert_eq!(b["changelog"], json!(["aaaaaaa fix: x", "bbbbbbb feat: y"]));

    let (s, b) = call(&app, Method::GET, "/api/admin/update/status", None).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "mode": "git" })));
    let (s, b) = call(&app, Method::POST, "/api/admin/update/rollback", None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["error"], "Rückweg gibt es nur bei Paket-Installationen");
    let (s, b) = call(&app, Method::POST, "/api/admin/update/apply", Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["error"], "git_update_unsupported");
    let (s, b) = call(&app, Method::POST, "/api/admin/update/channel", Some(json!({ "channel": "beta" }))).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "channel must be \"stable\" or \"dev\"" })));

    let _ = std::fs::remove_dir_all(&dir);
}
