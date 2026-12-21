//! `/api/support/tunnel/*` wie Node (`routes-api.js:7586–7631`): 503 ohne Dienst, Status mit Nonce, Öffnen nur mit
//! Nonce/Bearer und nie über den Tunnel selbst, Schließen ohne Nonce (Not-Aus). Gestelltes System, nichts startet.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::support_tunnel::{self as st, SupportTunnel, TunnelSys};
use dvhub_ops::vpn_manager::Child;
use http::Method;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

struct Sys;
#[async_trait::async_trait]
impl TunnelSys for Sys {
    fn bin_exists(&self, _p: &str) -> bool {
        false
    }
    fn read_proc(&self, _p: &str) -> Option<String> {
        None
    }
    fn spawn(&self, _b: &str, _a: &[String]) -> Result<Child, String> {
        Err("kein Start im Test".into())
    }
    async fn systemctl(&self, _a: &str) -> Result<(), String> {
        Ok(())
    }
    fn unit_mode(&self) -> bool {
        false
    }
    fn is_alive(&self, _p: i64) -> bool {
        false
    }
    fn boot_id(&self) -> Option<String> {
        None
    }
    fn run_dir(&self) -> Option<PathBuf> {
        None
    }
    fn in_container(&self) -> bool {
        false
    }
    fn sshd_ready(&self) -> bool {
        false
    }
    async fn sleep(&self, _ms: u64) {}
}

async fn call(t: &RouteTable, ctx: &Ctx, m: Method, path: &str, body: &str, tunnel: bool, bearer: Option<&str>) -> (u16, Value) {
    let (def, _) = t.find(&m, path).expect("Route");
    let mut b = http::Request::builder().method(m.clone()).uri(path).header("content-type", "application/json").header("user-agent", "UA");
    if let Some(tok) = bearer {
        b = b.header("authorization", format!("Bearer {tok}"));
    }
    let mut req = b.body(Body::from(body.to_string())).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    if tunnel {
        req.extensions_mut().insert(dvhub_core::http::SupportTunnel);
    }
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status().as_u16();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.expect("body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn routen_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-tunr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    let cfg = json!({ "apiToken": "example-tok-123" });
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let mut paths = Paths::for_tests(&dir);
    paths.data_dir = dir.clone();
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_726_400_000)), paths);
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");

    for (m, p) in [
        (Method::GET, "/api/support/tunnel/status"),
        (Method::POST, "/api/support/tunnel/open"),
        (Method::POST, "/api/support/tunnel/close"),
    ] {
        let (s, b) = call(&t, &ctx, m, p, "{}", false, None).await;
        assert_eq!((s, b), (503, json!({ "ok": false, "error": "support_tunnel_unavailable" })), "{p}");
    }
    st::install_global(SupportTunnel::new(ctx.clone(), Arc::new(Sys)));

    let (s, b) = call(&t, &ctx, Method::GET, "/api/support/tunnel/status", "", false, None).await;
    assert_eq!(s, 200);
    assert_eq!(
        (b["ok"].clone(), b["open"].clone(), b["provisioned"].clone(), b["mode"].clone()),
        (json!(true), json!(false), json!(false), json!("process"))
    );
    let tok = b["uiToken"].as_str().expect("tok").to_string();
    assert_eq!(tok.len(), 32);

    // Über den Tunnel: nie öffnen/verlängern, auch nicht mit gültigem Nonce.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/support/tunnel/open", &json!({ "uiToken": tok }).to_string(), true, None).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("support_tunnel_self_extend")));
    assert!(ctx.events.recent(5).iter().any(|e| e.event == "support_tunnel_self_extend_denied"));

    // Ohne Nonce/Bearer: 403.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/support/tunnel/open", "{}", false, None).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("ui_token_required")));
    let (s, _) = call(&t, &ctx, Method::POST, "/api/support/tunnel/open", "{", false, None).await;
    assert_eq!(s, 400);

    // Mit Nonce: Box nicht eingerichtet → 409 not_provisioned; Nonce ist danach verbraucht.
    let (s, b) =
        call(&t, &ctx, Method::POST, "/api/support/tunnel/open", &json!({ "uiToken": tok, "durationMin": 120 }).to_string(), false, None)
            .await;
    assert_eq!((s, b["error"].as_str()), (409, Some("not_provisioned")), "{b}");
    let (s, _) = call(&t, &ctx, Method::POST, "/api/support/tunnel/open", &json!({ "uiToken": tok }).to_string(), false, None).await;
    assert_eq!(s, 403, "Nonce nur einmal");
    // Bearer statt Nonce.
    let (s, _) = call(&t, &ctx, Method::POST, "/api/support/tunnel/open", "{}", false, Some("example-tok-123")).await;
    assert_eq!(s, 409);
    let (s, _) = call(&t, &ctx, Method::POST, "/api/support/tunnel/open", "{}", false, Some("falsch")).await;
    assert_eq!(s, 403);

    // Schließen: ohne Nonce, auch über den Tunnel (Not-Aus).
    let (s, b) = call(&t, &ctx, Method::POST, "/api/support/tunnel/close", "", true, None).await;
    assert_eq!((s, b["ok"].clone(), b["alreadyClosed"].clone()), (200, json!(true), json!(true)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Dienst-Weg (`dvhub-support-tunnel.service`): Auftragsdatei + `systemctl`, Zustand aus `tunnel-state.json`.
struct UnitSys {
    sup: PathBuf,
    start_ok: bool,
    unit_writes_state: bool,
    calls: std::sync::Mutex<Vec<String>>,
}
#[async_trait::async_trait]
impl TunnelSys for UnitSys {
    fn bin_exists(&self, _p: &str) -> bool {
        true
    }
    fn read_proc(&self, _p: &str) -> Option<String> {
        None
    }
    fn spawn(&self, _b: &str, _a: &[String]) -> Result<Child, String> {
        Err("nie im Dienst-Weg".into())
    }
    async fn systemctl(&self, a: &str) -> Result<(), String> {
        self.calls.lock().expect("l").push(a.to_string());
        if a == "start" {
            if !self.start_ok {
                return Err("Failed to start unit: Access denied".into());
            }
            if self.unit_writes_state {
                let req: Value = serde_json::from_str(&std::fs::read_to_string(self.sup.join("tunnel.json")).expect("auftrag")).expect("j");
                std::fs::write(
                    self.sup.join("tunnel-state.json"),
                    json!({ "pid": 4242, "startedAt": 1_796_726_400_500_i64, "expiresAt": req["expiresAt"] }).to_string(),
                )
                .expect("w");
            } else {
                std::fs::write(
                    self.sup.join("tunnel.log"),
                    "Versuch: 2026-12-08T10:40:00.000Z\nTunnel: Relay a\nHost key verification failed.\n",
                )
                .expect("w");
            }
        }
        if a == "stop" {
            let _ = std::fs::remove_file(self.sup.join("tunnel-state.json"));
        }
        Ok(())
    }
    fn unit_mode(&self) -> bool {
        true
    }
    fn is_alive(&self, p: i64) -> bool {
        p == 4242
    }
    fn boot_id(&self) -> Option<String> {
        None
    }
    fn run_dir(&self) -> Option<PathBuf> {
        None
    }
    fn in_container(&self) -> bool {
        false
    }
    fn sshd_ready(&self) -> bool {
        false
    }
    async fn sleep(&self, _ms: u64) {}
}

fn unit_box(n: &str) -> (Ctx, PathBuf) {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-unit-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sup = dir.join("support");
    std::fs::create_dir_all(&sup).expect("sup");
    std::fs::write(dir.join("appliance-id"), "box-7\n").expect("w");
    std::fs::write(sup.join("relay_id_ed25519"), "ATTRAPPE\n").expect("w");
    std::fs::write(
        sup.join("relay.json"),
        r#"{"host":"support.dvhub.de","port":47821,"user":"dvhub-support","shellPort":49001,"webPort":49002}"#,
    )
    .expect("w");
    let mut paths = Paths::for_tests(&dir);
    paths.data_dir = dir.clone();
    (Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(FakeClock::new(1_796_726_400_000)), paths), dir)
}

#[tokio::test]
async fn dienst_weg_wie_node() {
    let a = json!({ "actor_ip": "192.168.1.10", "actor_ua": "UA", "actor_session": null });
    // Erfolgreich öffnen, Auftrag mit Node-`openedBy` (Node liest `actor.ip`/`via` – beim Routen-Akteur leer).
    let (ctx, dir) = unit_box("ok");
    let sys = Arc::new(UnitSys { sup: dir.join("support"), start_ok: true, unit_writes_state: true, calls: Default::default() });
    let t = SupportTunnel::new(ctx.clone(), sys.clone());
    let r = t.open(&json!(30), Some(&a)).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!((r["status"]["mode"].clone(), r["status"]["open"].clone()), (json!("service"), json!(true)));
    assert_eq!(r["status"]["expiresAt"], json!(1_796_726_400_000_i64 + 30 * 60_000));
    let req: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("support/tunnel.json")).expect("auftrag")).expect("j");
    assert_eq!(req["openedBy"], json!({ "ip": null, "via": null }));
    assert_eq!((req["ttlMin"].clone(), req["localWebPort"].clone(), req["localShellPort"].clone()), (json!(30), json!(47822), json!(22)));
    assert!(std::fs::read_to_string(dir.join("support/tunnel.log")).expect("log").starts_with("Versuch: 2026-12-08T10:40:00.000Z"));
    assert!(ctx.events.recent(10).iter().any(|e| e.event == "support_tunnel_opened" && e.details["binary"] == "service"));
    // Nochmal öffnen = verlängern.
    let r = t.open(&json!(60), Some(&a)).await;
    assert_eq!((r["refreshed"].clone(), r["alreadyOpen"].clone()), (json!(true), json!(true)));
    // Schließen: stop, Auftrag weg, Protokoll.
    let r = t.close(Some(&a)).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert!(!dir.join("support/tunnel.json").exists());
    assert_eq!(*sys.calls.lock().expect("l"), vec!["start".to_string(), "stop".to_string()]);
    assert!(ctx.events.recent(10).iter().any(|e| e.event == "support_tunnel_closed" && e.details["reason"] == "manual"));
    let r = t.close(Some(&a)).await;
    assert_eq!(r["alreadyClosed"], json!(true));

    // Dienst endet von selbst → beim nächsten Status `unit_exited` (extern).
    let r = t.open(&json!(30), Some(&a)).await;
    assert_eq!(r["ok"], json!(true));
    std::fs::remove_file(dir.join("support/tunnel-state.json")).expect("rm");
    std::fs::write(dir.join("support/tunnel.log"), "Versuch: 2026-12-08T10:40:00.000Z\nPermission denied (publickey).\n").expect("w");
    let s = t.status();
    assert_eq!(
        (s["open"].clone(), s["lastError"].clone(), s["lastErrorAt"].clone()),
        (json!(false), json!("Permission denied (publickey)."), json!(1_796_726_400_000_i64))
    );
    let closed = ctx.events.recent(20).into_iter().rev().find(|e| e.event == "support_tunnel_closed").expect("closed");
    assert_eq!((closed.details["reason"].clone(), closed.details["external"].clone()), (json!("unit_exited"), json!(true)));
    assert_eq!(closed.details["detail"], json!("Permission denied (publickey)."));
    let _ = std::fs::remove_dir_all(&dir);

    // Start schlägt fehl → spawn_failed mit Text.
    let (ctx, dir) = unit_box("fail");
    let t = SupportTunnel::new(
        ctx.clone(),
        Arc::new(UnitSys { sup: dir.join("support"), start_ok: false, unit_writes_state: false, calls: Default::default() }),
    );
    let r = t.open(&Value::Null, Some(&a)).await;
    assert_eq!(r, json!({ "ok": false, "error": "spawn_failed", "detail": "Failed to start unit: Access denied" }));
    let _ = std::fs::remove_dir_all(&dir);

    // Dienst startet, Tunnel steht nicht → tunnel_failed mit dem Protokoll-Ende (ohne Info-Zeilen).
    let (ctx, dir) = unit_box("tf");
    let t = SupportTunnel::new(
        ctx.clone(),
        Arc::new(UnitSys { sup: dir.join("support"), start_ok: true, unit_writes_state: false, calls: Default::default() }),
    );
    let r = t.open(&Value::Null, Some(&a)).await;
    assert_eq!(r, json!({ "ok": false, "error": "tunnel_failed", "detail": "Host key verification failed." }));
    assert!(
        ctx.events.recent(5).iter().any(|e| e.event == "support_tunnel_error" && e.details["error"] == "Host key verification failed.")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
