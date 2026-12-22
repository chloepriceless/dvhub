//! VPN wie Node @84694cce (`tools/node-vectors/vpn.mjs`): Profilprüfung (OpenVPN, WireGuard, IPsec), sichere
//! OpenVPN-Fassung, Profilnamen und -pfade sowie ein Ablauf mit gestelltem System (Import, Start/Stopp je Protokoll,
//! Prozess-Ausgaben und -Ende, Modbus-Umleitung, Fehlerwege) – je Schritt Ergebnis, Aufrufe, gestartete Prozesse,
//! Protokoll, Status und Profildateien (mit Rechten). Alle Profile sind Attrappen ohne echte Schlüssel.

use async_trait::async_trait;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::exec::{ExecErr, ExecOut};
use dvhub_ops::vpn_manager::{self as vpn, CertFiles, Child, ChildEvent, VpnManager, VpnSys};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../testdata/vpn-vectors.json")).expect("json")
}

fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

#[test]
fn pruefer_wie_node() {
    let v = vectors();
    let va = &v["valid"];
    for c in arr(&va["ovpn"]) {
        assert_eq!(vpn::validate_ovpn(s(&c["c"])), c["out"], "validateOvpnConfig {}", c["c"]);
    }
    for c in arr(&va["wg"]) {
        assert_eq!(vpn::validate_wireguard(s(&c["c"])), c["out"], "validateWireGuardConfig {}", c["c"]);
    }
    for c in arr(&va["ipsec"]) {
        assert_eq!(vpn::validate_ipsec(s(&c["c"])), c["out"], "validateIPSecConfig {}", c["c"]);
    }
    for c in arr(&va["secure"]) {
        assert_eq!(json!(vpn::build_secure_config(s(&c["c"]))), c["out"], "buildSecureConfig {}", c["c"]);
    }
    for c in arr(&va["byFile"]) {
        let got = vpn::validate_profile_file(s(&c["f"]), s(&c["c"]), c["dangerousOnly"] == true);
        assert_eq!(got, c["out"], "validateVpnProfileFile {c}");
    }
    for c in arr(&va["names"]) {
        assert_eq!(json!(vpn::sanitize_profile_name(Some(&c["n"]))), c["out"], "sanitizeProfileName {}", c["n"]);
    }
    let tmp = "/tmp/vpn-vec-fest";
    let profiles = PathBuf::from(format!("{tmp}/vpn/profiles"));
    for c in arr(&va["refs"]) {
        let p = s(&c["p"]).replace("<TMP>", tmp);
        let r = vpn::vpn_profile_ref(&p, &profiles).map(|r| json!({ "profile": r.profile, "file": r.file })).unwrap_or(Value::Null);
        assert_eq!(r, c["ref"], "vpnProfileRef {}", c["p"]);
        assert_eq!(json!(vpn::ipsec_source_profile(&p, &profiles)), c["ipsec"], "ipsecSourceProfile {}", c["p"]);
    }
}

#[test]
fn kleine_helfer() {
    assert_eq!(vpn::extract_ipsec_conn_name("conn %default\nconn a.b\n"), Some("a.b".into()));
    assert_eq!(vpn::extract_ipsec_conn_name("conn %default-x\n"), None);
    assert_eq!(vpn::extract_ipsec_conn_name("conn %defaultx\n"), None);
    assert_eq!(vpn::extract_ipsec_conn_name(" conn a\n"), None);
    assert_eq!(vpn::parse_openssl_date("Mar  5 01:02:03 2027 GMT"), Some(1_804_208_523_000));
    assert_eq!(vpn::parse_openssl_date("kaputt"), None);
    let p = vpn::parse_multipart(
        "x\r\n--B\r\nContent-Disposition: form-data; name=\"config\"; filename=\"a.ovpn\"\r\n\r\nremote x\r\n--B\r\nContent-Disposition: form-data; name=\"ca\"\r\n\r\nCA\r\n--B--\r\n",
        "B",
    );
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].name.as_deref(), p[0].filename.as_deref(), p[0].data.as_str()), (Some("config"), Some("a.ovpn"), "remote x"));
    assert_eq!((p[1].name.as_deref(), p[1].data.as_str()), (Some("ca"), "CA"));
}

// ── gestelltes System (wie die Attrappen in vpn.mjs) ──

#[derive(Default)]
struct Fake {
    tmp: String,
    exec: Mutex<Vec<Value>>,
    spawn: Arc<Mutex<Vec<Value>>>,
    ifaces: Mutex<Vec<String>>,
    fail_next: Mutex<Option<Value>>,
    child: Mutex<Option<mpsc::UnboundedSender<ChildEvent>>>,
    sleeps: std::sync::atomic::AtomicUsize,
}

impl Fake {
    fn rel(&self, x: &str) -> String {
        x.replace(&self.tmp, "<TMP>")
    }
}

#[async_trait]
impl VpnSys for Fake {
    async fn exec(&self, cmd: &str, args: &[String], timeout_ms: Option<u64>) -> Result<ExecOut, ExecErr> {
        let a: Vec<String> = args.iter().map(|x| self.rel(x)).collect();
        self.exec.lock().expect("l").push(json!({ "cmd": cmd, "args": a, "timeout": timeout_ms }));
        let line = std::iter::once(cmd.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        let f = self.fail_next.lock().expect("l").take();
        if let Some(f) = f {
            if line.contains(s(&f["match"])) {
                return Err(ExecErr {
                    code: Some(1),
                    stdout: String::new(),
                    stderr: s(&f["stderr"]).into(),
                    message: s(&f["message"]).into(),
                });
            }
            *self.fail_next.lock().expect("l") = Some(f);
        }
        let out = |o: &str| Ok(ExecOut { stdout: o.into(), stderr: String::new() });
        if line.contains(" addr show ") {
            return out("3: tun0: <POINTOPOINT> mtu 1500\n    inet 10.8.0.6/24 scope global tun0\n");
        }
        if cmd == "openssl" {
            return out("notAfter=Dec 20 12:00:00 2026 GMT\n");
        }
        if line.contains("ipsec status") {
            return out("Security Associations (1 up):\n dvlink[1]: ESTABLISHED 3 seconds ago\n");
        }
        out("")
    }

    fn spawn(&self, cmd: &str, args: &[String]) -> Result<Child, String> {
        let a: Vec<String> = args.iter().map(|x| self.rel(x)).collect();
        self.spawn.lock().expect("l").push(json!({ "cmd": cmd, "args": a }));
        let (tx, rx) = mpsc::unbounded_channel();
        *self.child.lock().expect("l") = Some(tx.clone());
        let calls = Arc::clone(&self.spawn);
        Ok(Child {
            pid: None,
            events: rx,
            kill: Arc::new(move |sig: &str| {
                calls.lock().expect("l").push(json!({ "kill": sig }));
                let _ = tx.send(ChildEvent::Exit(None, Some(sig.to_string())));
            }),
        })
    }

    fn iface_exists(&self, iface: &str) -> bool {
        self.ifaces.lock().expect("l").iter().any(|i| i == iface)
    }

    fn process_is_openvpn(&self, _pid: i64) -> Option<bool> {
        None
    }

    fn read_pid_file(&self) -> Option<String> {
        None
    }

    async fn sleep(&self, _ms: u64) {
        // Die Uhr steht (wie `Date` in vpn.mjs): ein Warten auf ein fehlendes Interface liefe endlos. Der ganze Ablauf
        // braucht weniger als 20 Pausen – mehr heißt „hängt“ und soll als Fehler enden, nicht als Hänger.
        let n = self.sleeps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(n < 200, "gestelltes System: zu viele Pausen (Warteschleife ohne Ende?)");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn set_cfg(ctx: &Ctx, cfg: &Value) {
    let mut l = (*ctx.config.current()).clone();
    l.raw_config = cfg.clone();
    l.effective_config = cfg.clone();
    ctx.config.publish(l);
}

fn files(root: &Path, fake: &Fake) -> Value {
    fn walk(d: &Path, out: &mut Map<String, Value>, fake: &Fake) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        let mut names: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        names.sort();
        for p in names {
            if p.is_dir() {
                walk(&p, out, fake);
            } else {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&p).expect("m").permissions().mode() & 0o777;
                out.insert(
                    fake.rel(&p.to_string_lossy()),
                    json!({ "mode": format!("{mode:o}"), "content": std::fs::read_to_string(&p).unwrap_or_default() }),
                );
            }
        }
    }
    let mut m = Map::new();
    walk(&root.join("vpn"), &mut m, fake);
    Value::Object(m)
}

fn rel_deep(v: &Value, fake: &Fake) -> Value {
    serde_json::from_str(&serde_json::to_string(v).expect("s").replace(&fake.tmp, "<TMP>")).expect("p")
}

fn unrel(v: &Value, tmp: &str) -> Value {
    serde_json::from_str(&serde_json::to_string(v).expect("s").replace("<TMP>", tmp)).expect("p")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ablauf_wie_node() {
    let v = vectors();
    let dir = std::env::temp_dir().join(format!("dvhub-p16-vpn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let tmp = dir.to_string_lossy().into_owned();
    let clock = Arc::new(FakeClock::new(v["now"].as_i64().expect("now")));
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock, Paths::for_tests(&dir));
    let ka = ctx.state.writer(Slice::Keepalive).expect("ka");
    set_cfg(
        &ctx,
        &json!({ "vpn": { "protocol": "openvpn", "profileName": "direktvermarkter", "watchdog": { "enabled": false } }, "modbusListenPort": 502 }),
    );
    let fake = Arc::new(Fake { tmp: tmp.clone(), ..Fake::default() });
    let m = VpnManager::with_sys(ctx.clone(), fake.clone(), dir.join("vpn"));
    vpn::install_global(Some(m.clone()));
    for st in arr(&v["steps"]) {
        let name = s(&st["name"]).to_string();
        let (e0, s0, l0) = (fake.exec.lock().expect("l").len(), fake.spawn.lock().expect("l").len(), ctx.events.recent(100_000).len());
        for a in arr(&st["pre"]) {
            let a = unrel(&a, &tmp);
            if let Some(c) = a.get("cfg") {
                set_cfg(&ctx, c);
            }
            if let Some(i) = a.get("ifaces") {
                *fake.ifaces.lock().expect("l") = arr(i).iter().map(|x| s(x).to_string()).collect();
            }
            if let Some(w) = a.get("writeFile") {
                let p = dir.join(s(&w[0]));
                std::fs::create_dir_all(p.parent().expect("p")).expect("mk");
                std::fs::write(&p, s(&w[1])).expect("w");
            }
            if let Some(f) = a.get("failNext") {
                *fake.fail_next.lock().expect("l") = Some(f.clone());
            }
            if let Some(k) = a.get("keepalive") {
                ka.set(k.clone());
            }
            let send = |ev: ChildEvent| {
                let _ = fake.child.lock().expect("l").as_ref().expect("child").send(ev);
            };
            if let Some(x) = a.get("emitStderr") {
                send(ChildEvent::Stderr(s(x).into()));
            }
            if let Some(x) = a.get("emitStdout") {
                send(ChildEvent::Stdout(s(x).into()));
            }
            if let Some(x) = a.get("emitExit") {
                send(ChildEvent::Exit(x[0].as_i64().map(|c| c as i32), x[1].as_str().map(str::to_string)));
            }
            // Node: Ereignisse laufen sofort; hier den Ereignis-Aufgaben Zeit geben.
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let call = &st["call"];
        let mut result = None;
        let mut error = None;
        match s(&call["op"]) {
            "status" => result = Some(m.status()),
            "details" => result = Some(m.config_details().await),
            "import" => {
                let f = |k: &str| call["files"].get(k).and_then(Value::as_str).map(str::to_string);
                let cf = CertFiles { ca: f("ca"), cert: f("cert"), key: f("key"), ta: f("ta"), secrets: f("secrets") };
                result = Some(m.import_config(s(&call["content"]), &cf).await.expect("import"));
            }
            "start" => error = m.start().await.err(),
            "stop" => {
                let _ = m.stop().await;
            }
            "restart" => error = m.restart().await.err(),
            "redirect" => m.set_modbus_redirect(call.get("want")).await,
            "validate" => result = Some(m.validate_config(s(&call["content"]))),
            "none" => {}
            o => panic!("op {o}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        if let Some(r) = &result {
            assert_eq!(rel_deep(r, &fake), st["result"], "{name}: Ergebnis");
        }
        assert_eq!(json!(error), st.get("error").cloned().unwrap_or(Value::Null), "{name}: Fehler");
        assert_eq!(Value::Array(fake.exec.lock().expect("l")[e0..].to_vec()), st["exec"], "{name}: Aufrufe");
        assert_eq!(Value::Array(fake.spawn.lock().expect("l")[s0..].to_vec()), st["spawn"], "{name}: Prozesse");
        let log: Vec<Value> = ctx.events.recent(100_000)[l0..].iter().map(|e| json!([e.event, rel_deep(&e.details, &fake)])).collect();
        assert_eq!(Value::Array(log), st["log"], "{name}: Protokoll");
        assert_eq!(rel_deep(&m.status(), &fake), st["status"], "{name}: Status");
        assert_eq!(files(&dir, &fake), st["files"], "{name}: Dateien");
    }
    // Die Scheibe `vpn` trägt `state.vpn` (ohne die Status-Zusätze).
    let sl = ctx.state.get(Slice::Vpn);
    assert_eq!(sl["status"], "disconnected");
    assert!(sl.get("modbusRedirect").is_none());
    vpn::install_global(None);
    let _ = std::fs::remove_dir_all(&dir);
}
