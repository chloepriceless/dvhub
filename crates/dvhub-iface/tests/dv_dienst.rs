//! DV-Modbus-Server am Kern: Umgebung über den Bus (`scheduler`, Befehle `dv_*`), Pro-Freigabe wie Node
//! (`server.js:3165–3186`) und die Scheiben `dvRegs`, `keepalive`, `dvControlValue`.

use dvhub_core::bus::Envelope;
use dvhub_core::ports::{CtrlView, LicenseStatus, LicenseView, ProActiveListener};
use dvhub_core::{Ctx, Service, Slice};
use dvhub_iface::dv_dienst::{CtxDvEnv, DvDienst};
use dvhub_iface::modbus_server::{DvEnv, DvServer};
use dvhub_types::FakeClock;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NOW: i64 = 1_796_738_820_000;

#[derive(Default)]
struct Sicht(Mutex<Map<String, Value>>);
impl CtrlView for Sicht {
    fn get(&self, key: &str) -> Option<Value> {
        self.0.lock().expect("Sperre").get(key).cloned()
    }
}
impl Sicht {
    fn set(&self, k: &str, v: Value) {
        self.0.lock().expect("Sperre").insert(k.into(), v);
    }
}

#[derive(Default)]
struct Lizenz {
    pro: AtomicBool,
    hoerer: Mutex<Option<ProActiveListener>>,
}
impl LicenseView for Lizenz {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: self.pro.load(Ordering::SeqCst), ..Default::default() }
    }
    fn on_pro_active_change(&self, cb: ProActiveListener) {
        *self.hoerer.lock().expect("Sperre") = Some(cb);
    }
}
impl Lizenz {
    fn wechsel(&self, active: bool) {
        self.pro.store(active, Ordering::SeqCst);
        let cb = self.hoerer.lock().expect("Sperre").clone().expect("Hörer angemeldet");
        cb(active);
    }
}

fn ctx(name: &str, raw: Value) -> (Ctx, Arc<Sicht>) {
    let dir = std::env::temp_dir().join(format!("dvhub-p18-dv-dienst-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    std::fs::write(dir.join("config.json"), serde_json::to_vec_pretty(&raw).expect("json")).expect("schreiben");
    let lc = dvhub_config::load_config_file_at(dir.join("config.json"), NOW).expect("Konfig");
    let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(NOW)), dvhub_core::paths::Paths::for_tests(&dir));
    let sicht = Arc::new(Sicht::default());
    ctx.ports.ctrl_view.install(sicht.clone());
    (ctx, sicht)
}

fn events(c: &Ctx, name: &str) -> Vec<Value> {
    c.events.recent(200).into_iter().filter(|e| e.event == name).map(|e| e.details).collect()
}

async fn bis(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

/// Kern-Attrappe am Bus: hält die Befehle fest; antwortet erst, wenn `frei` gesetzt ist, mit `antwort`.
fn kern(c: &Ctx, frei: Arc<tokio::sync::Semaphore>, antwort: Value) -> Arc<Mutex<Vec<(String, Value)>>> {
    let rufe = Arc::new(Mutex::new(Vec::new()));
    let r2 = rufe.clone();
    let mut inbox = c.bus.register("scheduler", 16).expect("anmelden");
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            r2.lock().expect("Sperre").push((cmd.name.clone(), cmd.payload.clone()));
            frei.acquire().await.expect("Semaphor").forget();
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"status": 200, "body": antwort})));
            }
        }
    });
    rufe
}

fn fc6(addr: u16, v: u16) -> Vec<u8> {
    let mut f = vec![0, 9, 0, 0, 0, 6, 1, 6];
    f.extend(addr.to_be_bytes());
    f.extend(v.to_be_bytes());
    f
}

fn fc16(addr: u16, vals: &[u16]) -> Vec<u8> {
    let n = vals.len() as u16;
    let mut f = vec![0, 9, 0, 0];
    f.extend((7 + 2 * n).to_be_bytes());
    f.extend([1, 16]);
    f.extend(addr.to_be_bytes());
    f.extend(n.to_be_bytes());
    f.push((2 * n) as u8);
    f.extend(vals.iter().flat_map(|v| v.to_be_bytes()));
    f
}

const ABGELEHNT: [u8; 9] = [0, 9, 0, 0, 0, 3, 1, 0x86, 4];

/// Die Bestätigung kommt erst, wenn der Kern den Befehl übernommen hat (Node übernimmt synchron vor der Antwort).
#[tokio::test]
async fn bestaetigung_erst_nach_der_uebernahme() {
    let (c, _s) = ctx("bestaetigung", json!({}));
    let frei = Arc::new(tokio::sync::Semaphore::new(0));
    let rufe = kern(&c, frei.clone(), json!({"ok": true, "forcedOff": true, "luox": null}));
    let server = DvServer::new(CtxDvEnv::new(c.clone()));
    let s2 = server.clone();
    let t = tokio::spawn(async move { s2.process_frame(&fc6(3, 1), "R").await });
    assert!(bis(|| rufe.lock().expect("Sperre").len() == 1).await);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!t.is_finished(), "Kern hat noch nicht übernommen");
    assert_eq!(server.shared().dv_regs_json(), json!({}), "Register erst nach der Übernahme");
    frei.add_permits(1);
    assert_eq!(t.await.expect("Aufgabe"), Some(fc6(3, 1)));
    assert_eq!(
        *rufe.lock().expect("Sperre"),
        vec![("dv_frame".to_owned(), json!({"steps": [{"cmd": "dv_forced_off", "reason": "fc16_addr3_0001"}]}))]
    );
    assert_eq!(server.shared().dv_regs_json(), json!({"3": 1}));
    assert_eq!(events(&c, "modbus_fc6")[0]["forcedOff"], json!(true), "Stand des Kerns");
}

/// Not-Halt erst beim Kern sichtbar: Ausnahme 0x04, nichts übernommen.
#[tokio::test]
async fn nothalt_des_kerns_lehnt_ab() {
    let (c, _s) = ctx("nothalt", json!({}));
    kern(&c, Arc::new(tokio::sync::Semaphore::new(9)), json!({"ok": false, "error": "nothalt"}));
    let server = DvServer::new(CtxDvEnv::new(c.clone()));
    assert_eq!(server.process_frame(&fc6(3, 1), "R").await, Some(ABGELEHNT.to_vec()));
    assert_eq!(server.shared().dv_regs_json(), json!({}));
    assert_eq!(
        events(&c, "modbus_write_rejected_nothalt"),
        vec![json!({"remote": "R", "fc": 6, "addr": 3, "values": [1], "profile": "plexlog", "exception": 4})]
    );
    assert!(events(&c, "modbus_fc6").is_empty());
}

/// Ohne Kern: keine falsche Bestätigung, kein eigener Stand; Lesen geht weiter.
#[tokio::test]
async fn ohne_kern_keine_bestaetigung() {
    let (c, sicht) = ctx("ohne-kern", json!({"dvInterface": {"profile": "luox"}}));
    let env = CtxDvEnv::new(c.clone());
    let server = DvServer::new(env.clone());
    assert_eq!(server.process_frame(&fc6(2, 40), "R").await, Some(ABGELEHNT.to_vec()));
    assert_eq!(events(&c, "dv_kern_unavailable")[0]["command"], "dv_limit_pct");
    assert_eq!(server.shared().dv_luox.expect("angelegt")["setpointPct"], json!(100));
    let lesen = [0, 9, 0, 0, 0, 6, 1, 3, 0, 2, 0, 1];
    assert_eq!(server.process_frame(&lesen, "R").await, Some(vec![0, 9, 0, 0, 0, 5, 1, 3, 2, 0, 100]));
    assert!(!env.writes_paused());
    sicht.set("discretionaryWritesPaused", json!(true));
    assert!(env.writes_paused());
}

/// LUOX: ein Rahmen = ein Befehl, Watchdog vor der Vorgabe. Holding 2 zeigt den Stand des Kerns, und viele Lesungen
/// erzeugen keinen einzigen Auftrag (auch bei stehendem Kern).
#[tokio::test]
async fn luox_rahmen_und_lesen() {
    let (c, sicht) = ctx("luox", json!({"dvInterface": {"profile": "luox", "luox": {"referencePowerW": 20000}}}));
    let frei = Arc::new(tokio::sync::Semaphore::new(1));
    let rufe = kern(&c, frei, json!({"ok": true, "forcedOff": false, "luox": {"setpointPct": 40, "watchdogAt": 1234}}));
    let server = DvServer::new(CtxDvEnv::new(c.clone()));
    assert_eq!(server.process_frame(&fc16(2, &[40, 7, 8]), "R").await, Some(vec![0, 9, 0, 0, 0, 6, 1, 16, 0, 2, 0, 3]));
    assert_eq!(
        *rufe.lock().expect("Sperre"),
        vec![(
            "dv_frame".to_owned(),
            json!({"steps": [{"cmd": "dv_watchdog_refresh"}, {"cmd": "dv_limit_pct", "pct": 40, "reason": "luox_holding2_40", "refW": 20000}]})
        )]
    );
    let lesen = [0, 9, 0, 0, 0, 6, 1, 3, 0, 2, 0, 3];
    let antwort = |pct: u8| Some(vec![0, 9, 0, 0, 0, 9, 1, 3, 6, 0, pct, 0, 7, 0, 8]);
    sicht.set("dvLuox", json!({"setpointPct": 40, "watchdogAt": 1234}));
    assert_eq!(server.process_frame(&lesen, "R").await, antwort(40));
    sicht.set("dvLuox", json!({"setpointPct": 100, "watchdogAt": 1234}));
    for _ in 0..500 {
        assert_eq!(server.process_frame(&lesen, "R").await, antwort(100), "Vorgabe abgelaufen");
    }
    assert_eq!(rufe.lock().expect("Sperre").len(), 1);
}

fn freier_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").expect("binden").local_addr().expect("Adresse").port()
}

async fn offen(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

async fn warte_offen(port: u16, soll: bool) -> bool {
    for _ in 0..200 {
        if offen(port).await == soll {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

/// Node `server.js:3172–3186`: ohne Pro lauscht der Server nicht; ein Lizenzwechsel öffnet bzw. schließt ihn.
#[tokio::test]
async fn server_nur_mit_pro() {
    let port = freier_port();
    let (mut c, _s) = ctx("pro", json!({"modbusListenHost": "127.0.0.1", "modbusListenPort": port, "keepalivePulseSec": 60}));
    let lizenz = Arc::new(Lizenz::default());
    c.license = lizenz.clone();
    let d = Arc::new(DvDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    assert_eq!(events(&c, "dv_interface_gated"), vec![json!({"reason": "license_inactive"})]);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!offen(port).await, "ohne Pro geschlossen");
    lizenz.wechsel(true);
    assert!(warte_offen(port, true).await, "Lizenz aktiv → offen");
    assert_eq!(events(&c, "dv_interface_opened"), vec![json!({"reason": "license_active"})]);
    lizenz.wechsel(false);
    assert!(warte_offen(port, false).await, "Lizenz weg → zu");
    assert_eq!(events(&c, "dv_interface_closed"), vec![json!({"reason": "license_inactive"})]);
    // Scheiben wie Node `state.dvRegs`, `state.keepalive`, `controlValue()`.
    assert!(bis(|| *c.state.get(Slice::DvControlValue) == json!(1)).await);
    assert_eq!(*c.state.get(Slice::DvRegs), json!({"0": 0, "1": 0, "3": 0, "4": 0}));
    assert_eq!(*c.state.get(Slice::Keepalive), json!({"modbusLastQuery": null, "appPulse": {"periodSec": 60}}));
    d.stop().await;

    // Mit Pro beim Start: gleich offen, kein `gated`.
    let port = freier_port();
    let (mut c, _s) = ctx("pro-an", json!({"modbusListenHost": "127.0.0.1", "modbusListenPort": port}));
    let lizenz = Arc::new(Lizenz::default());
    lizenz.pro.store(true, Ordering::SeqCst);
    c.license = lizenz;
    let d = Arc::new(DvDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    assert!(warte_offen(port, true).await);
    assert!(events(&c, "dv_interface_gated").is_empty());
    assert!(events(&c, "dv_interface_opened").is_empty(), "Start ohne Wechsel-Protokoll wie Node");
    d.stop().await;
    assert!(warte_offen(port, false).await, "Beenden schließt");
}

/// Node `polling.js:1259–1262`: jeder Poll-Takt setzt `state.dvRegs` 0/1/3/4 aus dem Netz-Zähler (Register 0 = u16(Summe),
/// 1 = 0xffff bei Einspeisung sonst 0). Bank 13.12.: Rust lieferte dem Direktvermarkter immer 0.
#[tokio::test]
async fn poll_takt_setzt_dv_register_wie_node() {
    let port = freier_port();
    let (c, _s) = ctx("poll-regs", json!({"modbusListenHost": "127.0.0.1", "modbusListenPort": port}));
    let d = Arc::new(DvDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    let zyklus = |regs: [u16; 5]| dvhub_core::ports::PollCycle {
        wall_ms: 1,
        mono: std::time::Instant::now(),
        meter: json!({"ok": true}),
        victron: json!({}),
        dv_regs: regs,
    };
    for l in c.ports.poll_cycle.all() {
        l.after_poll(&zyklus([2733, 0, 0, 0, 0])).await;
    }
    assert!(bis(|| *c.state.get(Slice::DvRegs) == json!({"0": 2733, "1": 0, "3": 0, "4": 0})).await, "{:?}", c.state.get(Slice::DvRegs));
    for l in c.ports.poll_cycle.all() {
        l.after_poll(&zyklus([65136, 0xffff, 0, 0, 0])).await;
    }
    assert!(bis(|| *c.state.get(Slice::DvRegs) == json!({"0": 65136, "1": 65535, "3": 0, "4": 0})).await);
    // Fehlgeschlagener Zählertakt (Node setzt die Register nur im Erfolgszweig): alles bleibt stehen.
    let mut fehl = zyklus([0, 0, 0, 0, 0]);
    fehl.meter = json!({"ok": false, "error": "timeout"});
    for l in c.ports.poll_cycle.all() {
        l.after_poll(&fehl).await;
    }
    assert!(!bis(|| *c.state.get(Slice::DvRegs) == json!({"0": 0, "1": 0, "3": 0, "4": 0})).await, "Fehltakt überschreibt nichts");
    assert_eq!(*c.state.get(Slice::DvRegs), json!({"0": 65136, "1": 65535, "3": 0, "4": 0}));
    d.stop().await;
}

/// Die Systemmeldung läuft im 1-s-Takt des Dienstes ab, auch wenn keine Abfrage mehr kommt; sie ist ein Hinweis (gelb).
#[tokio::test]
async fn systemmeldung_laeuft_ohne_weitere_abfrage_ab() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let port = freier_port();
    let (mut c, _s) = ctx("ablauf", json!({"modbusListenHost": "127.0.0.1", "modbusListenPort": port}));
    let uhr = Arc::new(FakeClock::new(NOW));
    c.clock = uhr.clone();
    let lizenz = Arc::new(Lizenz::default());
    lizenz.pro.store(true, Ordering::SeqCst);
    c.license = lizenz;
    let d = Arc::new(DvDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    assert!(warte_offen(port, true).await);
    let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("verbinden");
    sock.write_all(&fc6(100, 7)).await.expect("senden");
    let mut antwort = [0u8; 12];
    sock.read_exact(&mut antwort).await.expect("Antwort");
    let meldungen = || c.state.warnings_json();
    assert_eq!(meldungen()[0]["id"], "dv_unknown_command");
    assert_eq!(meldungen()[0].get("severity"), None, "Hinweis, kein Fehler");
    uhr.advance(7_200_001);
    for _ in 0..300 {
        if meldungen() == json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(meldungen(), json!([]));
    d.stop().await;
}
