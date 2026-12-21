//! Support-Tunnel gegen Node @84694cce (`tools/node-vectors/support-tunnel.mjs`): reine Helfer und Codes, Abläufe im
//! Prozess-Modus mit gestelltem System (nichts startet, kein Netz), echtem Wegwerf-Ordner, gestellter Uhr und
//! angehaltener Tokio-Zeit für das Auto-Schließen. Nur Attrappen-Schlüssel.

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::license::DirectNotify;
use dvhub_ops::support_tunnel::{self as st, SupportTunnel, TunnelSys};
use dvhub_ops::support_tunnel_codes as codes;
use dvhub_ops::vpn_manager::{Child, ChildEvent};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

fn vectors() -> Value {
    let t = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/support-tunnel-vectors.json")).expect("vektoren");
    serde_json::from_str(&t).expect("json")
}

#[test]
fn helfer_wie_node() {
    let v = vectors();
    let p = &v["pure"];
    for c in p["validateRelayPorts"].as_array().expect("a") {
        let got = st::validate_relay_ports(&c["in"]).map_or(Value::Null, |(s, w)| json!({ "shellPort": s, "webPort": w }));
        assert_eq!(got, c["out"], "{c}");
    }
    for c in p["normalizePublicKey"].as_array().expect("a") {
        assert_eq!(st::normalize_public_key(&c["in"]).map_or(Value::Null, Value::String), c["out"], "{c}");
    }
    for c in p["sshKeyFingerprint"].as_array().expect("a") {
        assert_eq!(st::ssh_key_fingerprint(c["in"].as_str().expect("s")).map_or(Value::Null, Value::String), c["out"], "{c}");
    }
    for c in p["clampTtlMin"].as_array().expect("a") {
        let a = c["in"].as_array().expect("a");
        assert_eq!(json!(st::clamp_ttl_min(a.first(), a.get(1))), json!(c["out"].as_f64().expect("n")), "{c}");
    }
    for c in p["supportWebPort"].as_array().expect("a") {
        assert_eq!(st::support_web_port_from(c["in"]["DVHUB_SUPPORT_WEB_PORT"].as_str()), c["out"].as_i64().expect("n"), "{c}");
    }
    for c in p["buildTunnelArgs"].as_array().expect("a") {
        match st::build_tunnel_args(&c["in"], c["binary"].as_str().expect("b")) {
            Ok(a) => assert_eq!(json!(a), c["out"], "{c}"),
            Err(e) => assert_eq!(json!(e), c["error"], "{c}"),
        }
    }
    for c in p["classifyTunnelError"].as_array().expect("a") {
        let got = codes::classify_tunnel_error(c["in"].as_str().unwrap_or(""), 47822, &[22, 2222]);
        assert_eq!(got.map_or(Value::Null, |s| json!(s)), c["out"], "{c}");
    }
    for c in p["portalTunnelResult"].as_array().expect("a") {
        assert_eq!(codes::portal_tunnel_result(&c["in"]), c["out"], "{c}");
    }
    for c in p["tunnelLogCode"].as_array().expect("a") {
        assert_eq!(codes::tunnel_log_code(&c["in"]), c["out"].as_str().expect("s"), "{c}");
    }
}

// ── gestelltes System ───────────────────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Rec {
    spawns: Mutex<Vec<Value>>,
    tx: Mutex<Option<mpsc::UnboundedSender<ChildEvent>>>,
    notes: Mutex<Vec<Value>>,
}

struct Sys {
    bins: Vec<&'static str>,
    tcp: Option<&'static str>,
    rec: Arc<Rec>,
}

#[async_trait::async_trait]
impl TunnelSys for Sys {
    fn bin_exists(&self, p: &str) -> bool {
        self.bins.contains(&p)
    }
    fn read_proc(&self, p: &str) -> Option<String> {
        let t = self.tcp?;
        Some(if p.ends_with('6') { "sl\n".into() } else { t.into() })
    }
    fn spawn(&self, bin: &str, args: &[String]) -> Result<Child, String> {
        self.rec.spawns.lock().expect("l").push(json!({ "bin": bin, "args": args }));
        let (tx, rx) = mpsc::unbounded_channel();
        *self.rec.tx.lock().expect("l") = Some(tx);
        let rec = self.rec.clone();
        Ok(Child {
            pid: Some(4242),
            events: rx,
            kill: Arc::new(move |sig: &str| rec.spawns.lock().expect("l").push(json!({ "kill": sig }))),
        })
    }
    async fn systemctl(&self, _a: &str) -> Result<(), String> {
        Err("nicht im Prozess-Modus".into())
    }
    fn unit_mode(&self) -> bool {
        false
    }
    fn is_alive(&self, _p: i64) -> bool {
        false
    }
    fn boot_id(&self) -> Option<String> {
        Some("boot-1".into())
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

#[async_trait::async_trait]
impl DirectNotify for Rec {
    async fn send_direct(&self, event: &str, level: &str, title: &str, body: &str) -> usize {
        self.notes.lock().expect("l").push(json!({ "event": event, "level": level, "title": title, "body": body }));
        1
    }
}

const TCP: &str = "sl local rem st\n0: 00000000:0016 00000000:0000 0A x\n";
const BINS: &[&str] = &["/usr/bin/autossh", "/usr/bin/ssh"];
const T0: i64 = 1_796_726_400_000;

struct H {
    tun: Arc<SupportTunnel>,
    ctx: Ctx,
    clock: Arc<FakeClock>,
    rec: Arc<Rec>,
    dir: PathBuf,
    steps: Vec<(String, Value)>,
}

fn harness(n: &str, provisioned: bool, cfg: Value, bins: &[&'static str], tcp: Option<&'static str>, pubk: &str) -> H {
    let dir = std::env::temp_dir().join(format!("p16-tun-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sup = dir.join("support");
    std::fs::create_dir_all(&dir).expect("dir");
    if provisioned {
        std::fs::create_dir_all(&sup).expect("sup");
        std::fs::write(dir.join("appliance-id"), "Box-0001\n").expect("w");
        std::fs::write(sup.join("relay_id_ed25519"), "ATTRAPPE\n").expect("w");
        std::fs::write(sup.join("relay_id_ed25519.pub"), format!("{pubk}\n")).expect("w");
        std::fs::write(
            sup.join("relay.json"),
            r#"{"host":"support.dvhub.de","port":47821,"user":"dvhub-support","shellPort":49001,"webPort":49002}"#,
        )
        .expect("w");
    }
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let clock = Arc::new(FakeClock::new(T0));
    let mut paths = Paths::for_tests(&dir);
    paths.data_dir = dir.clone();
    let ctx = Ctx::for_tests(l, clock.clone(), paths);
    let rec = Arc::new(Rec::default());
    let tun = SupportTunnel::new(ctx.clone(), Arc::new(Sys { bins: bins.to_vec(), tcp, rec: rec.clone() }));
    tun.set_notify_direct(rec.clone());
    H { tun, ctx, clock, rec, dir, steps: Vec::new() }
}

fn scrub(v: &Value, dir: &Path) -> Value {
    let mut v = v.clone();
    fn walk(v: &mut Value, d: &str) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    if k == "uiToken"
                        && let Value::String(s) = x
                    {
                        *x = json!(format!("<{}>", s.len()));
                    } else {
                        walk(x, d);
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, d)),
            Value::String(s) => *s = s.replace(d, "<DATA>"),
            _ => {}
        }
    }
    walk(&mut v, &dir.display().to_string());
    v
}

impl H {
    fn step(&mut self, name: &str, v: Value) {
        let s = scrub(&v, &self.dir);
        self.steps.push((name.into(), s));
    }
    async fn settle() {
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
    }
    fn send(&self, e: ChildEvent) {
        let _ = self.rec.tx.lock().expect("l").as_ref().expect("tx").send(e);
    }
    async fn check(self, want: &Value, name: &str) {
        Self::settle().await;
        let steps = want["steps"].as_array().expect("steps");
        assert_eq!(self.steps.len(), steps.len(), "{name}: Schritte");
        for ((n, got), w) in self.steps.iter().zip(steps) {
            assert_eq!(n, w["name"].as_str().expect("n"), "{name}");
            assert_eq!(got, &w["out"], "{name}/{n}");
        }
        let log: Vec<Value> =
            self.ctx.events.recent(500).iter().map(|e| json!({ "event": e.event, "details": scrub(&e.details, &self.dir) })).collect();
        let wlog: Vec<Value> =
            want["log"].as_array().expect("log").iter().map(|e| json!({ "event": e["event"], "details": e["details"] })).collect();
        assert_eq!(log, wlog, "{name}: Protokoll");
        // Akteur: IP wie Node (Node-Akteur `actor_ip`).
        let ips: Vec<Option<String>> = self.ctx.events.recent(500).iter().map(|e| e.actor.as_ref().and_then(|a| a.ip.clone())).collect();
        let wips: Vec<Option<String>> =
            want["log"].as_array().expect("log").iter().map(|e| e["actor"]["actor_ip"].as_str().map(str::to_string)).collect();
        assert_eq!(ips, wips, "{name}: Akteure");
        assert_eq!(scrub(&json!(*self.rec.notes.lock().expect("l")), &self.dir), want["notes"], "{name}: Meldungen");
        assert_eq!(scrub(&json!(*self.rec.spawns.lock().expect("l")), &self.dir), want["spawns"], "{name}: Starts");
        let sup = self.dir.join("support");
        let actions = std::fs::read_to_string(sup.join("actions.json")).ok().map(|t| serde_json::from_str::<Value>(&t).expect("j"));
        assert_eq!(actions.map(|a| scrub(&a, &self.dir)).unwrap_or(Value::Null), want["actionsFile"], "{name}: actions.json");
        let relay = std::fs::read_to_string(sup.join("relay.json")).ok();
        assert_eq!(relay.map_or(Value::Null, Value::String), want["relayFile"], "{name}: relay.json");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn actor() -> Value {
    json!({ "actor_ip": "192.168.1.10", "actor_ua": "UA", "actor_session": null })
}

#[tokio::test(start_paused = true)]
async fn ablaeufe_wie_node() {
    let v = vectors();
    let pubk = v["pub"].as_str().expect("pub").to_string();
    let f = &v["flows"];
    let a = actor();

    {
        let mut h = harness("ne", false, json!({}), &[], None, &pubk);
        h.step("status", h.tun.status());
        h.step("open", h.tun.open(&json!(30), Some(&a)).await);
        h.step("close", h.tun.close(Some(&a)).await);
        h.step("lite", h.tun.lite_status());
        h.step("publicKey", h.tun.public_key().unwrap_or(Value::Null));
        h.check(&f["nicht_eingerichtet"], "nicht_eingerichtet").await;
    }
    {
        let mut h = harness("os", true, json!({ "support": { "tunnel": { "autoCloseMin": 30 } } }), BINS, Some(TCP), &pubk);
        h.step("status", h.tun.status());
        h.step("publicKey", h.tun.public_key().unwrap_or(Value::Null));
        h.step("open", h.tun.open(&json!(1000), Some(&a)).await);
        h.clock.advance(60_000);
        h.step("lite", h.tun.lite_status());
        h.step("open_again", h.tun.open(&Value::Null, Some(&json!({ "actor_ip": "10.0.0.2" }))).await);
        h.send(ChildEvent::Stderr("  Warning: Permanently added  \n".into()));
        H::settle().await;
        h.step("stderr", h.tun.status()["lastError"].clone());
        h.step("close", h.tun.close(Some(&a)).await);
        h.step("close_again", h.tun.close(Some(&a)).await);
        h.check(&f["oeffnen_schliessen"], "oeffnen_schliessen").await;
    }
    {
        let mut h = harness("ac", true, json!({}), BINS, Some(TCP), &pubk);
        h.step("open", h.tun.open(&json!(5), Some(&a)).await);
        H::settle().await; // Zeitgeber-Aufgabe hat ihre Frist angemeldet
        h.clock.advance(4 * 60_000);
        h.step("lite_kurz", h.tun.lite_status());
        // Zeitgeber: 5 min ab dem Öffnen; Node `fire()` stellt die Uhr um die volle Frist weiter.
        h.clock.advance(5 * 60_000);
        tokio::time::advance(std::time::Duration::from_millis(5 * 60_000 + 1)).await;
        H::settle().await;
        h.step("fire", json!(300_000));
        h.step("status", h.tun.status());
        h.check(&f["auto_close"], "auto_close").await;
    }
    {
        let mut h = harness("pe", true, json!({}), &["/usr/bin/ssh"], Some(TCP), &pubk);
        h.step("open", h.tun.open(&json!("20"), Some(&a)).await);
        h.send(ChildEvent::Stderr("ssh: connect to host support.dvhub.de port 47821: Connection refused".into()));
        h.send(ChildEvent::Exit(Some(255), None));
        H::settle().await;
        h.step("status", h.tun.status());
        h.check(&f["prozess_ende"], "prozess_ende").await;
    }
    {
        let mut h = harness("pk", true, json!({ "httpPort": 47822 }), BINS, Some(TCP), &pubk);
        h.step("open", h.tun.open(&Value::Null, Some(&a)).await);
        h.step("status", h.tun.status());
        h.check(&f["port_konflikt"], "port_konflikt").await;
    }
    {
        let mut h = harness("pn", true, json!({}), BINS, Some(TCP), &pubk);
        h.step("assign_bad", h.tun.assign_relay_ports(&json!({ "shellPort": 1, "webPort": 2 }), Some(&a)).await);
        h.step("assign", h.tun.assign_relay_ports(&json!({ "shellPort": 49011, "webPort": "49012" }), Some(&a)).await);
        h.step("assign_same", h.tun.assign_relay_ports(&json!({ "shellPort": 49011, "webPort": 49012 }), Some(&a)).await);
        let tok = h.tun.status()["uiToken"].clone();
        h.step("tok_falsch", json!(h.tun.consume_ui_token(Some(&json!("x".repeat(32))))));
        h.step("tok_zahl", json!(h.tun.consume_ui_token(Some(&json!(5)))));
        h.step("tok_ok", json!(h.tun.consume_ui_token(Some(&tok))));
        h.step("tok_wieder", json!(h.tun.consume_ui_token(Some(&tok))));
        let tok2 = h.tun.status()["uiToken"].clone();
        h.clock.advance(10 * 60 * 1000 + 1);
        h.step("tok_abgelaufen", json!(h.tun.consume_ui_token(Some(&tok2))));
        h.step("open", h.tun.open(&json!(60), Some(&a)).await);
        h.step(
            "rec1",
            h.tun.record_action(&json!({ "method": "POST", "route": "/api/config", "status": 200, "keys": ["a", "b"], "changedPaths": ["p1", "p2", "p3", "p4", "p5", "p6"], "kind": "config", "label": "Einstellungen" })),
        );
        h.clock.advance(1000);
        h.step(
            "rec2",
            h.tun.record_action(
                &json!({ "method": "POST", "route": "/api/config", "status": 200, "keys": [], "kind": "config", "label": "Einstellungen" }),
            ),
        );
        h.clock.advance(61_000);
        h.step("rec3", h.tun.record_action(&json!({ "method": "POST", "route": "/api/config", "status": 200, "kind": "config" })));
        h.step(
            "rec4",
            h.tun.record_action(&json!({ "method": "GET".repeat(5), "route": "x".repeat(200), "status": "abc", "keys": ["k".repeat(70)] })),
        );
        h.step("recent", json!(h.tun.recent_actions()));
        h.step("lite", h.tun.lite_status());
        h.check(&f["ports_nonce_aktionen"], "ports_nonce_aktionen").await;
    }
    {
        let mut h = harness("ak", true, json!({}), BINS, Some(TCP), &pubk);
        for i in 0..70 {
            let mut e = json!({ "method": "POST", "route": format!("/r{i}"), "status": 200 });
            if i % 2 == 1 {
                e["kind"] = json!("k");
                e["label"] = json!("L");
            }
            h.tun.record_action(&e);
        }
        let routes: Vec<Value> = h.tun.recent_actions().iter().map(|a| a["route"].clone()).collect();
        h.step("recent", json!(routes));
        h.check(&f["aktionen_kappung"], "aktionen_kappung").await;
    }
    {
        let mut h = harness("sa", true, json!({ "support": { "localUser": { "enabled": false } } }), BINS, Some(TCP), &pubk);
        h.step("status", h.tun.status());
        h.check(&f["shell_aus"], "shell_aus").await;
        let mut h = harness("sh", true, json!({}), BINS, Some("sl\n0: 00000000:0050 00000000:0000 0A\n"), &pubk);
        h.step("status", h.tun.status());
        h.check(&f["sshd_hoert_nicht"], "sshd_hoert_nicht").await;
        let cfg = json!({ "support": { "relay": { "host": "eigen.example", "port": "2200", "shellPort": 49500, "webPort": 49501 } } });
        let mut h = harness("kp", true, cfg, BINS, None, &pubk);
        h.step("status", h.tun.status());
        h.check(&f["kein_proc_cfg_relay"], "kein_proc_cfg_relay").await;
    }
}
