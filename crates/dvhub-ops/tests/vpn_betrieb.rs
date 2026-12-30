//! VPN-Manager mit gestelltem System (keine echten Befehle, keine echten Profile; nur
//! Attrappen-Schlüssel im temporären Ordner).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::exec::{ExecErr, ExecOut};
use dvhub_ops::vpn_manager::{Child, ChildEvent, VpnManager, VpnSys};
use serde_json::{Value, json};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const WG: &str = "[Interface]\nPrivateKey = ATTRAPPEprivatKEY0000000000000000000000000=\nAddress = 10.9.0.2/32\nDNS = 10.9.0.1\n\n[Peer]\nPublicKey = ATTRAPPEpublicKEY000000000000000000000000=\nEndpoint = dv.example.net:51820\nAllowedIPs = 10.9.0.0/24\nPersistentKeepalive = 25\n";
const OVPN: &str = "client\ndev tun\nproto udp\nremote dv.example.net 1194\nresolv-retry infinite\nnobind\nremote-cert-tls server\ncomp-lzo\nverb 4\n<ca>\n-----BEGIN ATTRAPPE-----\nAAAA\n-----END ATTRAPPE-----\n</ca>\n<cert>\n-----BEGIN ATTRAPPE-----\nBBBB\n-----END ATTRAPPE-----\n</cert>\n<key>\n-----BEGIN ATTRAPPE-----\nCCCC\n-----END ATTRAPPE-----\n</key>\n\n# -- DVhub forced directives --\nscript-security 0\npersist-tun\npersist-key\nkeepalive 10 60\nverb 3";

const IPSEC: &str = "conn dv\n  keyexchange=ikev2\n  left=%defaultroute\n  leftauth=pubkey\n  leftcert=client.pem\n  right=dv.example.net\n  rightsubnet=10.9.0.0/24\n  auto=add\n";

#[derive(Default)]
struct Fake {
    /// Befehle (als eine Zeile), die scheitern, solange der Teiltext passt.
    fail: Mutex<Vec<String>>,
    log: Mutex<Vec<String>>,
    ifaces: Mutex<Vec<String>>,
    /// Verlangte Wartezeiten in ms (gewartet werden höchstens 20).
    sleeps: Mutex<Vec<u64>>,
    /// Hält Befehle mit diesem Teiltext auf, bis der Test freigibt.
    hold: Mutex<Option<(String, Arc<tokio::sync::Notify>)>>,
    /// Fehlertext scheiternder Befehle (leer = Vorgabe).
    stderr: Mutex<String>,
    wg_status: Mutex<String>,
    child: Mutex<Option<mpsc::UnboundedSender<ChildEvent>>>,
    spawns: Mutex<usize>,
    /// Datenträger voll: `dvhub-ipsec-link link` endet mit Exit 4, außer die letzte geprüfte Fassung liegt noch da.
    voll: std::sync::atomic::AtomicBool,
    geprueft: std::sync::atomic::AtomicBool,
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
        let hold = self.hold.lock().unwrap().clone();
        if let Some((_, gate)) = hold.filter(|(t, _)| line.contains(t.as_str())) {
            gate.notified().await;
        }
        if self.fail.lock().unwrap().iter().any(|f| line.contains(f.as_str())) {
            return Err(ExecErr {
                code: Some(1),
                stdout: String::new(),
                stderr: match self.stderr.lock().unwrap().as_str() {
                    "" => "sudo: a password is required".into(),
                    t => t.into(),
                },
                message: "Command failed".into(),
            });
        }
        if line.contains("dvhub-ipsec-link unlink ") {
            self.geprueft.store(false, SeqCst);
        } else if line.contains("dvhub-ipsec-link link ") {
            if self.voll.load(SeqCst) && !self.geprueft.load(SeqCst) {
                let stderr = "dvhub-ipsec-link: geprüfte Kopie nicht geschrieben (Datenträger voll oder schreibgeschützt?)".into();
                return Err(ExecErr { code: Some(4), stdout: String::new(), stderr, message: "Command failed".into() });
            }
            self.geprueft.store(true, SeqCst);
        }
        if line.contains("wireguard status") {
            return Ok(ExecOut { stdout: self.wg_status.lock().unwrap().clone(), stderr: String::new() });
        }
        if line.contains("ipsec status") {
            return Ok(ExecOut { stdout: "dv{1}: ESTABLISHED".into(), stderr: String::new() });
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
        self.sleeps.lock().unwrap().push(ms);
        tokio::time::sleep(std::time::Duration::from_millis(ms.min(20))).await;
    }
}

fn setup_ctx(tag: &str, proto: &str, threshold: u32, watchdog: bool) -> (Arc<VpnManager>, Arc<Fake>, Ctx, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-vpn-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let prof = dir.join("vpn/profiles/direktvermarkter");
    std::fs::create_dir_all(&prof).unwrap();
    std::fs::write(prof.join("wg0.conf"), WG).unwrap();
    std::fs::write(prof.join("client.ovpn"), OVPN).unwrap();
    std::fs::write(prof.join("ipsec.conf"), IPSEC).unwrap();
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_724_000_000)),
        Paths::for_tests(&dir),
    );
    let cfg = json!({ "vpn": { "protocol": proto, "profileName": "direktvermarkter",
        "watchdog": { "enabled": watchdog, "failThreshold": threshold, "intervalMs": 3_600_000, "maxBackoffMs": 120_000 } }, "modbusListenPort": 502 });
    let mut l = (*ctx.config.current()).clone();
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    ctx.config.publish(l);
    let fake = Arc::new(Fake::default());
    let m = VpnManager::with_sys(ctx.clone(), fake.clone(), dir.join("vpn"));
    (m, fake, ctx, dir)
}
fn setup(tag: &str, proto: &str, threshold: u32, watchdog: bool) -> (Arc<VpnManager>, Arc<Fake>, std::path::PathBuf) {
    let (m, f, _, dir) = setup_ctx(tag, proto, threshold, watchdog);
    (m, f, dir)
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

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nicht eingetreten: {what}");
}

/// T10-1: Scheitert der erste Aufbau (Stromausfall, der Router ist noch nicht da), versucht DVhub es mit wachsendem
/// Abstand weiter und verbindet, sobald das Netz da ist. Schwelle 3 wie in der Vorgabe.
#[tokio::test]
async fn erster_aufbau_scheitert_dann_verbindet_dvhub_von_selbst() {
    for (proto, up) in [("wireguard", "wireguard up"), ("ipsec", "ipsec up")] {
        let (m, fake, dir) = setup(&format!("boot-{proto}"), proto, 3, true);
        fake.fail.lock().unwrap().push(up.into());
        m.start().await.unwrap();
        assert_eq!(st(&m, "status"), json!("error"), "{proto}");
        until(proto, || fake.count(up) >= 4).await;
        let waits: Vec<u64> = fake.sleeps.lock().unwrap().iter().copied().filter(|w| *w >= 5000).collect();
        assert_eq!(waits[..3], [5000, 10_000, 20_000], "{proto}: wachsender Abstand");
        fake.ifaces.lock().unwrap().push("wg0".into());
        fake.fail.lock().unwrap().clear();
        until(proto, || st(&m, "status") == json!("connected")).await;
        assert_eq!(st(&m, "lastError"), Value::Null);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let n = fake.count(up);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(fake.count(up), n, "{proto}: verbunden, keine weiteren Versuche");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Datenträger voll beim Start (Exit 4 des Helfers, noch keine geprüfte Fassung): DVhub versucht es weiter und verbindet, sobald
/// wieder Platz ist.
#[tokio::test]
async fn ipsec_start_bei_vollem_datentraeger_wird_wiederholt() {
    let (m, fake, dir) = setup("voll-start", "ipsec", 3, true);
    fake.voll.store(true, SeqCst);
    m.start().await.unwrap();
    assert_eq!(st(&m, "status"), json!("error"));
    until("dritter Versuch", || fake.count("dvhub-ipsec-link link") >= 3).await;
    assert_eq!(fake.count("ipsec up"), 0);
    fake.voll.store(false, SeqCst);
    until("verbunden", || st(&m, "status") == json!("connected")).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Datenträger voll, während die Verbindung wiederholt wird: Die letzte geprüfte Fassung bleibt liegen und gilt weiter. Erst der
/// bewusste Stopp entfernt sie, auch mitten in den Wiederholungen.
#[tokio::test]
async fn ipsec_wiederholung_behaelt_die_letzte_gepruefte_fassung() {
    let (m, fake, dir) = setup("voll-weiter", "ipsec", 3, true);
    fake.fail.lock().unwrap().push("ipsec up".into());
    m.start().await.unwrap();
    assert!(fake.geprueft.load(SeqCst));
    fake.voll.store(true, SeqCst);
    until("zweiter Versuch", || fake.count("dvhub-ipsec-link link") >= 2).await;
    fake.fail.lock().unwrap().clear();
    until("verbunden trotz vollem Datenträger", || st(&m, "status") == json!("connected")).await;
    assert_eq!(fake.count("dvhub-ipsec-link unlink"), 0);
    m.stop().await.unwrap();
    assert!(!fake.geprueft.load(SeqCst), "bewusst getrennt: Fassung entfernt");
    // Stopp mitten in den Wiederholungen.
    fake.voll.store(false, SeqCst);
    fake.fail.lock().unwrap().push("ipsec up".into());
    m.start().await.unwrap();
    let n = fake.count("ipsec up");
    until("weiterer Versuch", || fake.count("ipsec up") > n).await;
    m.stop().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!fake.geprueft.load(SeqCst), "nach dem Stopp liegt nichts mehr da");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Bewusst getrennt: keine weiteren Versuche, auch wenn der Stopp mitten in einen Aufbau fällt und dieser noch gelingt.
#[tokio::test]
async fn stopp_beendet_die_versuche() {
    for (proto, up) in [("wireguard", "wireguard up"), ("ipsec", "ipsec up")] {
        for late_ok in [None, Some(false), Some(true)] {
            let (m, fake, dir) = setup(&format!("stopp-{proto}-{late_ok:?}"), proto, 3, true);
            fake.fail.lock().unwrap().push(up.into());
            m.start().await.unwrap();
            until("zweiter Versuch", || fake.count(up) >= 2).await;
            if let Some(ok) = late_ok {
                let gate = Arc::new(tokio::sync::Notify::new());
                *fake.hold.lock().unwrap() = Some((up.into(), gate.clone()));
                let n = fake.count(up);
                until("Aufbau läuft", || fake.count(up) > n).await;
                if ok {
                    fake.fail.lock().unwrap().clear();
                    fake.ifaces.lock().unwrap().push("wg0".into());
                }
                m.stop().await.unwrap();
                *fake.hold.lock().unwrap() = None;
                gate.notify_waiters();
            } else {
                m.stop().await.unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let n = fake.count(up);
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            assert_eq!(fake.count(up), n, "{proto} {late_ok:?}: kein Versuch nach dem Stopp");
            assert_eq!(st(&m, "status"), json!("disconnected"), "{proto} {late_ok:?}: {}", m.status());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// Ohne Überwachung (`vpn.watchdog.enabled` aus) und bei unbrauchbarem Profil bleibt es bei einem Versuch.
#[tokio::test]
async fn keine_versuche_ohne_ueberwachung_oder_profil() {
    let (m, fake, dir) = setup("ohne-wd", "wireguard", 3, false);
    fake.fail.lock().unwrap().push("wireguard up".into());
    m.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(fake.count("wireguard up"), 1);
    let (m2, fake2, dir2) = setup("ohne-profil", "wireguard", 3, true);
    std::fs::remove_file(dir2.join("vpn/profiles/direktvermarkter/wg0.conf")).unwrap();
    m2.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!((fake2.count("wireguard"), st(&m2, "reconnectAttempts")), (0, json!(0)));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// `vpn.enabled` in den Einstellungen ausgeschaltet: laufende Wiederholungen enden.
#[tokio::test]
async fn ausschalten_beendet_die_versuche() {
    for (proto, up) in [("wireguard", "wireguard up"), ("ipsec", "ipsec up")] {
        let (m, fake, ctx, dir) = setup_ctx(&format!("aus-{proto}"), proto, 3, true);
        fake.fail.lock().unwrap().push(up.into());
        m.start().await.unwrap();
        until("zweiter Versuch", || fake.count(up) >= 2).await;
        let mut c = (*ctx.config.current()).clone();
        c.raw_config["vpn"]["enabled"] = json!(false);
        c.effective_config = c.raw_config.clone();
        ctx.config.publish(c);
        until(proto, || st(&m, "status") == json!("disconnected")).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let n = fake.count(up);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!((fake.count(up), st(&m, "status")), (n, json!("disconnected")), "{proto}");
        assert!(!fake.geprueft.load(SeqCst), "{proto}: ausgeschaltet, keine Fassung bleibt liegen");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Kaputtes WireGuard-Profil: ein Versuch, dann Fehler. Ein Namensfehler (Netz noch nicht da) wird weiter versucht, obwohl `wg`
/// auch ihn mit „Configuration parsing error“ abschließt.
#[tokio::test]
async fn kaputtes_wireguard_profil_wird_nicht_endlos_versucht() {
    let faelle = [
        (WG.replace("PublicKey", "#PublicKey"), "", false),
        (WG.to_string(), "Key is not the correct length or format: `abc'\nConfiguration parsing error", false),
        (WG.to_string(), "Line unrecognized: `Adress=10.0.0.2'\nConfiguration parsing error", false),
        (WG.to_string(), "Name or service not known: `dv.example.net:51820'\nConfiguration parsing error", true),
    ];
    for (i, (profil, stderr, weiter)) in faelle.into_iter().enumerate() {
        let (m, fake, dir) = setup(&format!("kaputt-{i}"), "wireguard", 3, true);
        std::fs::write(dir.join("vpn/profiles/direktvermarkter/wg0.conf"), profil).unwrap();
        fake.fail.lock().unwrap().push("wireguard up".into());
        *fake.stderr.lock().unwrap() = stderr.into();
        m.start().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(fake.count("wireguard up") > 1, weiter, "{i}: {stderr}");
        assert!(weiter || st(&m, "status") == json!("error"), "{i}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// „Neu verbinden“ tippen und die Seite wechseln: Der Webserver verwirft die Anfrage, der Aufbau läuft trotzdem zu Ende.
/// Sonst galt der Aufbau für immer als laufend, und bis zum Neustart kam kein Tunnel mehr zustande.
#[tokio::test]
async fn abgebrochene_anfrage_laesst_den_aufbau_zu_ende_laufen() {
    let (m, fake, ctx, dir) = setup_ctx("abbruch", "wireguard", 3, false);
    dvhub_ops::vpn_manager::install_global(Some(m.clone()));
    let gate = Arc::new(tokio::sync::Notify::new());
    *fake.hold.lock().unwrap() = Some(("wireguard up".into(), gate.clone()));
    let routes = dvhub_core::http::RouteTable::new(dvhub_ops::vpn_manager::routes(&ctx)).unwrap();
    let (def, _) = routes.find(&http::Method::POST, "/api/vpn/restart").unwrap();
    let mut req = http::Request::new(axum::body::Body::empty());
    req.extensions_mut().insert(axum::extract::ConnectInfo::<std::net::SocketAddr>("127.0.0.1:5000".parse().unwrap()));
    let anfrage = def.handler.call(req, ctx.clone());
    assert!(tokio::time::timeout(std::time::Duration::from_millis(300), anfrage).await.is_err(), "Aufbau hängt noch");
    assert_eq!(fake.count("wireguard up"), 1);
    *fake.hold.lock().unwrap() = None;
    fake.ifaces.lock().unwrap().push("wg0".into());
    gate.notify_waiters();
    for _ in 0..100 {
        if st(&m, "status") == json!("connected") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!((st(&m, "status"), fake.count("wireguard up")), (json!("connected"), 1), "{}", m.status());
    dvhub_ops::vpn_manager::install_global(None);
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
