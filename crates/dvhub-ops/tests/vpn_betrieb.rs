//! VPN-Manager mit gestelltem System (keine echten Befehle, keine echten Profile; nur
//! Attrappen-Schlüssel im temporären Ordner).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::exec::{ExecErr, ExecOut};
use dvhub_ops::vpn_manager::{Child, ChildEvent, VpnManager, VpnSys};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const WG: &str = "[Interface]\nPrivateKey = ATTRAPPEprivatKEY0000000000000000000000000=\nAddress = 10.9.0.2/32\nDNS = 10.9.0.1\n\n[Peer]\nPublicKey = ATTRAPPEpublicKEY000000000000000000000000=\nEndpoint = dv.example.net:51820\nAllowedIPs = 10.9.0.0/24\nPersistentKeepalive = 25\n";
const OVPN: &str = "client\ndev tun\nproto udp\nremote dv.example.net 1194\nresolv-retry infinite\nnobind\nremote-cert-tls server\ncomp-lzo\nverb 4\n<ca>\n-----BEGIN ATTRAPPE-----\nAAAA\n-----END ATTRAPPE-----\n</ca>\n<cert>\n-----BEGIN ATTRAPPE-----\nBBBB\n-----END ATTRAPPE-----\n</cert>\n<key>\n-----BEGIN ATTRAPPE-----\nCCCC\n-----END ATTRAPPE-----\n</key>\n\n# -- DVhub forced directives --\nscript-security 0\npersist-tun\npersist-key\nkeepalive 10 60\nverb 3";

#[derive(Default)]
struct Fake {
    /// Befehle (als eine Zeile), die scheitern, solange der Teiltext passt.
    fail: Mutex<Vec<String>>,
    log: Mutex<Vec<String>>,
    ifaces: Mutex<Vec<String>>,
    wg_status: Mutex<String>,
    child: Mutex<Option<mpsc::UnboundedSender<ChildEvent>>>,
    spawns: Mutex<usize>,
}
impl Fake {
    fn count(&self, needle: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|l| l.contains(needle)).count()
    }
}

#[async_trait]
impl VpnSys for Fake {
    async fn exec(&self, cmd: &str, args: &[String], _t: Option<u64>) -> Result<ExecOut, ExecErr> {
        let line = std::iter::once(cmd.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        self.log.lock().unwrap().push(line.clone());
        if self.fail.lock().unwrap().iter().any(|f| line.contains(f.as_str())) {
            return Err(ExecErr {
                code: Some(1),
                stdout: String::new(),
                stderr: "sudo: a password is required".into(),
                message: "Command failed".into(),
            });
        }
        if line.contains("wireguard status") {
            return Ok(ExecOut { stdout: self.wg_status.lock().unwrap().clone(), stderr: String::new() });
        }
        if line.contains(" addr show ") {
            return Ok(ExecOut { stdout: "3: wg0\n    inet 10.8.0.6/24 scope global wg0\n".into(), stderr: String::new() });
        }
        Ok(ExecOut::default())
    }
    fn spawn(&self, _c: &str, _a: &[String]) -> Result<Child, String> {
        *self.spawns.lock().unwrap() += 1;
        let (tx, rx) = mpsc::unbounded_channel();
        *self.child.lock().unwrap() = Some(tx.clone());
        Ok(Child {
            pid: None,
            events: rx,
            kill: Arc::new(move |sig: &str| {
                let _ = tx.send(ChildEvent::Exit(None, Some(sig.to_string())));
            }),
        })
    }
    fn iface_exists(&self, iface: &str) -> bool {
        self.ifaces.lock().unwrap().iter().any(|i| i == iface)
    }
    fn process_is_openvpn(&self, _pid: i64) -> Option<bool> {
        None
    }
    fn read_pid_file(&self) -> Option<String> {
        None
    }
    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(ms.min(20))).await;
    }
}

fn setup(tag: &str, proto: &str, threshold: u32, watchdog: bool) -> (Arc<VpnManager>, Arc<Fake>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-vpn-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let prof = dir.join("vpn/profiles/direktvermarkter");
    std::fs::create_dir_all(&prof).unwrap();
    std::fs::write(prof.join("wg0.conf"), WG).unwrap();
    std::fs::write(prof.join("client.ovpn"), OVPN).unwrap();
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_724_000_000)),
        Paths::for_tests(&dir),
    );
    let cfg = json!({ "vpn": { "protocol": proto, "profileName": "direktvermarkter",
        "watchdog": { "enabled": watchdog, "failThreshold": threshold, "intervalMs": 3_600_000, "maxBackoffMs": 50 } }, "modbusListenPort": 502 });
    let mut l = (*ctx.config.current()).clone();
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    ctx.config.publish(l);
    let fake = Arc::new(Fake::default());
    let m = VpnManager::with_sys(ctx, fake.clone(), dir.join("vpn"));
    (m, fake, dir)
}

fn st(m: &VpnManager, k: &str) -> Value {
    m.status()[k].clone()
}

/// Scheitert das Abschalten und der Tunnel steht noch, meldet der Stopp einen Fehler statt „getrennt“.
#[tokio::test]
async fn stopp_meldet_fehler_wenn_tunnel_stehen_bleibt() {
    let (m, fake, dir) = setup("stop", "wireguard", 3, false);
    *fake.ifaces.lock().unwrap() = vec!["wg0".into()];
    m.start().await.unwrap();
    assert_eq!(st(&m, "status"), json!("connected"));
    fake.fail.lock().unwrap().push("wireguard down".into());
    assert!(m.stop().await.is_err(), "Tunnel steht noch: Fehler erwartet");
    assert_eq!(st(&m, "status"), json!("connected"));
    // Interface weg: der Befehl ist egal, der Tunnel ist unten.
    fake.ifaces.lock().unwrap().clear();
    assert!(m.stop().await.is_ok());
    assert_eq!(st(&m, "status"), json!("disconnected"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Eine nicht entfernbare Umleitung bleibt vermerkt, der Fehler wird gezeigt, die Löschung wiederholt.
#[tokio::test]
async fn umleitung_bleibt_vermerkt_wenn_loeschen_scheitert() {
    let (m, fake, dir) = setup("redir", "wireguard", 3, false);
    *fake.ifaces.lock().unwrap() = vec!["wg0".into()];
    m.start().await.unwrap();
    m.set_modbus_redirect(Some(&json!({ "fromPort": 502, "toPort": 1502 }))).await;
    assert_eq!(st(&m, "modbusRedirect")["active"], json!(true));
    fake.fail.lock().unwrap().push("dvhub-modbus-redirect del".into());
    m.set_modbus_redirect(None).await;
    let r = st(&m, "modbusRedirect");
    assert_eq!(r["active"], json!(true), "Regel steht noch: {r}");
    assert!(r["error"].is_string(), "{r}");
    let n = fake.count("redirect del");
    m.set_modbus_redirect(None).await;
    assert_eq!(fake.count("redirect del"), n + 1, "Löschung muss wiederholt werden");
    fake.fail.lock().unwrap().clear();
    m.set_modbus_redirect(None).await;
    let r = st(&m, "modbusRedirect");
    assert_eq!((r["active"].clone(), r["error"].clone()), (json!(false), Value::Null), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Veralteter WireGuard-Handshake zählt über die Durchläufe hoch und löst bei der Schwelle die
/// Wiederverbindung aus (vorher setzte derselbe Durchlauf den Zähler wieder auf 0).
#[tokio::test]
async fn veralteter_handshake_loest_wiederverbindung_aus() {
    let (m, fake, dir) = setup("wgdog", "wireguard", 3, true);
    *fake.ifaces.lock().unwrap() = vec!["wg0".into()];
    m.start().await.unwrap();
    // Handshake vor 1000 s (Uhr 1_796_724_000 s).
    *fake.wg_status.lock().unwrap() = format!("wg0\tpub\t{}\n", 1_796_724_000 - 1000);
    for _ in 0..2 {
        m.health_check().await;
        assert_eq!(st(&m, "reconnectAttempts"), json!(0));
        assert_eq!(st(&m, "watchdogOk"), json!(false));
    }
    m.health_check().await;
    assert_eq!(st(&m, "reconnectAttempts"), json!(1), "dritter Fehlschlag muss reconnecten");
    let _ = std::fs::remove_dir_all(&dir);
}

async fn connect_ovpn(tag: &str, threshold: u32) -> (Arc<VpnManager>, Arc<Fake>, std::path::PathBuf) {
    let (m, fake, dir) = setup(tag, "openvpn", threshold, true);
    *fake.ifaces.lock().unwrap() = vec!["tun0".into()];
    m.start().await.unwrap();
    assert_eq!(st(&m, "status"), json!("connected"));
    (m, fake, dir)
}

async fn wait_attempts(m: &VpnManager, n: i64) -> bool {
    for _ in 0..100 {
        if st(m, "reconnectAttempts").as_i64() == Some(n) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    false
}

/// Stirbt ein verbundener OpenVPN-Prozess, wird sofort neu verbunden, auch bei Schwelle 3.
#[tokio::test]
async fn prozessabsturz_verbindet_neu() {
    let (m, fake, dir) = connect_ovpn("crash", 3).await;
    let tx = fake.child.lock().unwrap().clone().unwrap();
    tx.send(ChildEvent::Exit(Some(1), None)).unwrap();
    assert!(wait_attempts(&m, 1).await, "Wiederverbindung nach Absturz erwartet: {}", m.status());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ein manueller Stopp (Prozessende während des Stopps) löst keine Wiederverbindung aus.
#[tokio::test]
async fn manueller_stopp_verbindet_nicht_neu() {
    let (m, fake, dir) = connect_ovpn("manual", 1).await;
    m.stop().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(st(&m, "reconnectAttempts"), json!(0), "{}", m.status());
    assert_eq!(st(&m, "status"), json!("disconnected"));
    assert_eq!(*fake.spawns.lock().unwrap(), 1, "kein zweiter Prozess");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Der Stopp braucht keine Pro-Lizenz (die übrigen VPN-Routen schon).
#[test]
fn stopp_route_ohne_pro_pflicht() {
    let (m, _f, dir) = setup("route", "openvpn", 3, false);
    let _ = m;
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("c.json")), Arc::new(FakeClock::new(0)), Paths::for_tests(&dir));
    let routes = dvhub_ops::vpn_manager::routes(&ctx);
    let pro = |p: &str| routes.iter().find(|r| format!("{:?}", r.meta.path).contains(p)).map(|r| r.meta.pro);
    assert_eq!(pro("/api/vpn/stop"), Some(None));
    assert_eq!(pro("/api/vpn/start"), Some(Some("vpn-manager")));
    let _ = std::fs::remove_dir_all(&dir);
}
