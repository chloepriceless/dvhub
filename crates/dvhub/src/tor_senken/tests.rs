//! Das echte Tor (`build_ctx` mit `echtes_tor`) gegen Attrappen auf 127.0.0.1: jede Senke ist angeschlossen, schreibt an das
//! Gerät ihres eigenen Aufrufs und hält Nur-Lesen, Schattenmodus, RTU-Rahmen und Mindestabstand ein.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::serve::{ServeOpts, build_ctx, echtes_tor_senken};
use dvhub_core::{Ctx, LegacyFn, LegacyTarget, LegacyWire};
use dvhub_gate::{GateOp, NeutralPolicy, PointPolicy, PolicyCore, ReleaseState, TargetClass};
use dvhub_record::write::{Impl, Mode, Outcome, TargetKind};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Ein Schreibrahmen: (Unit, Funktion, Adresse, erstes Wort).
type Schreib = (u8, u8, u16, u16);
type Beim = Box<dyn Fn() + Send + Sync>;

/// Modbus-Gerät, wahlweise RTU über TCP; merkt Verbindungen, Anfragezeiten und Schreibrahmen.
#[derive(Default)]
struct Geraet {
    port: u16,
    verbindungen: AtomicUsize,
    /// (Beginn der Anfrage, Ende der Antwort, Schreiben?)
    zeiten: Mutex<Vec<(Instant, Instant, bool)>>,
    schreiben: Mutex<Vec<Schreib>>,
    beim_ersten_write: Mutex<Option<Beim>>,
}

impl Geraet {
    async fn start(rtu: bool) -> Arc<Self> {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g = Arc::new(Self { port: l.local_addr().unwrap().port(), ..Self::default() });
        let g2 = g.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                g2.verbindungen.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(g2.clone().bedienen(s, rtu));
            }
        });
        g
    }

    async fn bedienen(self: Arc<Self>, mut s: TcpStream, rtu: bool) -> Option<()> {
        loop {
            let mut kopf = [0u8; 6];
            if !rtu {
                s.read_exact(&mut kopf).await.ok()?;
            }
            // Unit, Funktion, Adresse, Wort/Anzahl
            let mut p = vec![0u8; 6];
            s.read_exact(&mut p).await.ok()?;
            let von = Instant::now();
            let wort = |b: &[u8], i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
            let schreibt = p[1] > 4;
            let mut erstes = wort(&p, 4);
            if p[1] == 16 {
                let mut daten = vec![0u8; 1 + 2 * usize::from(erstes)];
                s.read_exact(&mut daten).await.ok()?;
                erstes = wort(&daten, 1);
            }
            if rtu {
                let mut crc = [0u8; 2];
                s.read_exact(&mut crc).await.ok()?;
            }
            if schreibt {
                self.schreiben.lock().unwrap().push((p[0], p[1], wort(&p, 2), erstes));
                if let Some(f) = self.beim_ersten_write.lock().unwrap().take() {
                    f();
                }
            }
            let mut antwort = p.clone();
            if !schreibt {
                let n = wort(&p, 4) * 2;
                antwort = vec![p[0], p[1], n as u8];
                antwort.resize(3 + usize::from(n), 0);
            }
            if rtu {
                let c = dvhub_io::modbus::crc16_modbus(&antwort);
                antwort.extend_from_slice(&c.to_le_bytes());
            } else {
                let mut r = vec![kopf[0], kopf[1], 0, 0];
                r.extend_from_slice(&(antwort.len() as u16).to_be_bytes());
                r.extend_from_slice(&antwort);
                antwort = r;
            }
            s.write_all(&antwort).await.ok()?;
            self.zeiten.lock().unwrap().push((von, Instant::now(), schreibt));
        }
    }

    fn writes(&self) -> Vec<Schreib> {
        self.schreiben.lock().unwrap().clone()
    }
}

/// Kleiner MQTT-Abonnent (3.1.1, QoS 0) auf alles.
async fn mithoeren(port: u16) -> Arc<Mutex<Vec<(String, String)>>> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(&[0x10, 13, 0, 4, b'M', b'Q', b'T', b'T', 4, 2, 0, 0, 0, 1, b'h']).await.unwrap();
    s.write_all(&[0x82, 6, 0, 1, 0, 1, b'#', 0]).await.unwrap();
    let out: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let (o, (bereit, warte)) = (out.clone(), tokio::sync::oneshot::channel());
    tokio::spawn(async move {
        let mut bereit = Some(bereit);
        loop {
            let Ok(art) = s.read_u8().await else { return };
            let (mut len, mut shift) = (0usize, 0);
            loop {
                let Ok(b) = s.read_u8().await else { return };
                len |= usize::from(b & 0x7f) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    break;
                }
            }
            let mut b = vec![0u8; len];
            if s.read_exact(&mut b).await.is_err() {
                return;
            }
            if art >> 4 == 9
                && let Some(b) = bereit.take()
            {
                let _ = b.send(());
            }
            if art >> 4 == 3 {
                let n = usize::from(u16::from_be_bytes([b[0], b[1]]));
                let t = String::from_utf8_lossy(&b[2..2 + n]).into_owned();
                o.lock().unwrap().push((t, String::from_utf8_lossy(&b[2 + n..]).into_owned()));
            }
        }
    });
    warte.await.unwrap();
    out
}

fn ordner(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dvhub-senken-{name}-{}", std::process::id()));
    let profile = dir.join("hersteller");
    std::fs::create_dir_all(&profile).unwrap();
    for n in ["victron.json", "dvhub-mqtt.json", "sungrow.json"] {
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller").join(n), profile.join(n)).unwrap();
    }
    dir
}

fn kontext(dir: &Path, cfg: &Value) -> Ctx {
    // Port, Rahmen und Takt bestimmt das Hersteller-Profil, nicht die Anwender-Konfig.
    if cfg["victron"]["port"].is_number() {
        let datei = dir.join("hersteller/victron.json");
        let mut p: Value = serde_json::from_str(&std::fs::read_to_string(&datei).unwrap()).unwrap();
        for k in ["port", "framing", "requestPacing"] {
            if let Some(v) = cfg["victron"].get(k) {
                p["victron"][k] = v.clone();
            }
        }
        std::fs::write(&datei, p.to_string()).unwrap();
    }
    let config = dir.join("config.json");
    std::fs::write(&config, cfg.to_string()).unwrap();
    build_ctx(&ServeOpts {
        config,
        public_dir: dir.into(),
        profiles_dir: dir.join("hersteller"),
        listen: None,
        echtes_tor: !dvhub_io::guard::is_read_only(),
    })
    .unwrap()
}

/// Neuer gültiger Konfig-Stand (ohne Datei).
fn konfig(ctx: &Ctx, f: impl FnOnce(&mut Value)) {
    let mut next = (*ctx.config.current()).clone();
    f(&mut next.effective_config);
    ctx.config.publish(next);
}

fn op(device: &str, point: &str, value: f64) -> GateOp {
    GateOp::from_json(&json!({
        "device": device, "point": point, "value": value, "source": "manual", "kind": "write", "action": "command",
        "lease": null, "constraints": {"set": {}, "caps": {}, "enforcedBy": []}, "validUntilMs": null,
        "tick": {"loop": "event", "seq": 1}, "step": 0
    }))
    .unwrap()
}

fn wire(address: i64, wort: u16, port: Option<u16>) -> LegacyWire {
    let target = port.map(|p| LegacyTarget { host: "127.0.0.1".into(), port: Some(p), timeout_ms: Some(2000) });
    LegacyWire { func: LegacyFn::WriteSingle, address, words: vec![wort], unit: Some(7), target }
}

async fn anmelden(gate: &dvhub_core::GateHandle, device: &str, point: &str, class: TargetClass) {
    let core = PolicyCore { class, resource: class.as_str(), unit: None, neutral: NeutralPolicy::Never };
    let p = PointPolicy::from_core(core, TargetKind::Modbus, None, 0.0, false, dvhub_gate::DEFAULT_ORDER);
    gate.set_device_policies(device, [(point.to_string(), p)].into_iter().collect()).await.unwrap();
    gate.set_release(device, ReleaseState::Open);
}

const EIGENES_ZIEL: [(&str, TargetClass); 3] =
    [("gx2", TargetClass::BatteryGrid), ("ps-builtin", TargetClass::BatteryGrid), ("wallbox", TargetClass::Wallbox)];

fn modbus_cfg(port: u16) -> Value {
    json!({"victron": {"host": "127.0.0.1", "port": port, "unitId": 100}, "telemetry": {"enabled": false},
        "controlWrite": {"maxDischargeW": {"enabled": true, "address": 2704}}})
}

/// 01/02 P1: zweite GX und eingebaute Spitzenkappung erreichen ihr Gerät über das echte Tor, nie den Wechselrichter.
#[tokio::test]
async fn zweite_gx_spitzenkappung_und_wallbox_erreichen_ihr_geraet() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (haupt, ziel) = (Geraet::start(false).await, Geraet::start(false).await);
    let dir = ordner("ziel");
    let ctx = kontext(&dir, &modbus_cfg(haupt.port));
    for (i, (device, class)) in EIGENES_ZIEL.into_iter().enumerate() {
        anmelden(&ctx.gate, device, "p", class).await;
        let r = ctx.gate.submit_legacy(op(device, "p", 5.0), wire(100 + i as i64, 5, Some(ziel.port)), None).await;
        assert_eq!(r.outcome, Outcome::Ok, "{device}: {r:?}");
        // Ohne Ziel: nichts, auch nicht an den Wechselrichter.
        let r = ctx.gate.submit_legacy(op(device, "p", 5.0), wire(200, 5, None), None).await;
        assert_eq!(r.outcome, Outcome::Error, "{device}: {r:?}");
    }
    assert_eq!(ziel.writes(), vec![(7, 6, 100, 5), (7, 6, 101, 5), (7, 6, 102, 5)]);
    assert_eq!(haupt.writes(), vec![]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Die Lese-Dienste des Programms (MQTT-Griffe und Poller); zurück kommt der Poller.
async fn lesen(ctx: &Ctx) -> Arc<dyn dvhub_core::Service> {
    let alle = dvhub_read::services(ctx);
    for s in alle.iter().take(2) {
        s.clone().start(ctx.clone()).await.unwrap();
    }
    assert_eq!(alle[1].name(), "poller");
    alle[1].clone()
}

async fn warten(was: &str, f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("Zeit abgelaufen: {was}");
}

fn mqtt_cfg(port: u16, prefix: &str) -> Value {
    json!({"manufacturer": "dvhub-mqtt", "victron": {"transport": "mqtt", "mqtt": {"schema": "dvhub", "topicPrefix": prefix, "broker": format!("mqtt://127.0.0.1:{port}")}},
        "telemetry": {"enabled": false}, "controlWrite": {"gridSetpointW": {"enabled": true}}})
}

/// 01/02 P0: ein MQTT-Wechselrichter bekommt seinen Sollwert (Topic des Schemas aus der Konfig). Nach einem Wechsel der
/// MQTT-Einstellungen geht nichts über die alte Verbindung hinaus, bis der Transport erneuert ist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_wechselrichter_bekommt_den_sollwert() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let b = dvhub_read::mqtt_broker::MiniBroker::start(0).await.unwrap();
    let port = b.local_addr().port();
    let post = mithoeren(port).await;
    let dir = ordner("mqtt");
    let ctx = kontext(&dir, &mqtt_cfg(port, "haus"));
    let poller = lesen(&ctx).await;
    warten("MQTT verbunden", || ctx.ports.mqtt_transport.get().connected()).await;
    ctx.gate.set_release("inverter", ReleaseState::Open);
    let r = ctx.gate.submit_legacy(op("inverter", "gridSetpointW", -1500.0), LegacyWire::mqtt(), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let steuern = || -> Vec<(String, String)> { post.lock().unwrap().iter().filter(|(t, _)| t.contains("/control/")).cloned().collect() };
    warten("Sollwert am Broker", || !steuern().is_empty()).await;
    let erst = steuern();
    assert!(erst.len() == 1 && erst[0].0.starts_with("haus/control/") && erst[0].1.contains("-1500"), "{erst:?}");

    // Poller steht: der alte Transport bleibt. Neuer Präfix → kein Write über die alte Verbindung.
    let alt = ctx.ports.mqtt_transport.get();
    assert!(alt.serves(&ctx.config.current().effective_config));
    poller.stop().await;
    konfig(&ctx, |c| c["victron"]["mqtt"]["topicPrefix"] = json!("neu"));
    let r = ctx.gate.submit_legacy(op("inverter", "gridSetpointW", -1600.0), LegacyWire::mqtt(), None).await;
    assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(dvhub_gate::Delivery::NotSent)), "{r:?}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(steuern(), erst);
    b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 02 P1: Schreiben an einen Wechselrichter hinter einem RS485-Gateway im RTU-Rahmen, im Mindestabstand und auf derselben
/// Verbindung wie der Poller (Node: ein Transport). Andere Geräte bleiben Modbus TCP.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rtu_und_mindestabstand_gelten_auch_beim_schreiben() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    const ABSTAND: u64 = 120;
    let (rtu, tcp) = (Geraet::start(true).await, Geraet::start(false).await);
    let dir = ordner("rtu");
    let mut cfg = modbus_cfg(rtu.port);
    cfg["victron"]["framing"] = json!("rtu-over-tcp");
    cfg["victron"]["requestPacing"] = json!({"minRequestGapMs": ABSTAND});
    let ctx = kontext(&dir, &cfg);
    let poller = lesen(&ctx).await;
    eprintln!(
        "DBG {} {:?} {}",
        ctx.config.current().effective_config["victron"],
        ctx.config.current().valid,
        ctx.config.current().effective_config["writeSafety"]
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    warten("Poller liest", || !rtu.zeiten.lock().unwrap().is_empty()).await;
    ctx.gate.set_release("inverter", ReleaseState::Open);
    for w in 1..=3u16 {
        let r = ctx.gate.submit_legacy(op("inverter", "maxDischargeW", f64::from(w)), wire(2704, w, Some(rtu.port)), None).await;
        assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    }
    anmelden(&ctx.gate, "wallbox", "p", TargetClass::Wallbox).await;
    let r = ctx.gate.submit_legacy(op("wallbox", "p", 9.0), wire(50, 9, Some(tcp.port)), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    poller.stop().await;
    assert_eq!(rtu.writes(), vec![(7, 6, 2704, 1), (7, 6, 2704, 2), (7, 6, 2704, 3)]);
    assert_eq!(tcp.writes(), vec![(7, 6, 50, 9)]);
    assert_eq!(rtu.verbindungen.load(Ordering::SeqCst), 1, "Lesen und Schreiben auf einer Verbindung");
    let z = rtu.zeiten.lock().unwrap().clone();
    for p in z.windows(2).filter(|p| p[0].2 || p[1].2) {
        let ms = p[1].0.saturating_duration_since(p[0].1).as_millis();
        assert!(ms + 10 >= u128::from(ABSTAND), "Abstand {ms} ms");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 18-lesen-sungrow P1: ein WiNet-S bedient nur eine Modbus-Verbindung. Poller, Einzellesung und Schreibsenke liegen
/// deshalb je Sungrow-Wechselrichter auf derselben.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sungrow_liest_und_schreibt_je_wechselrichter_auf_einer_verbindung() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (master, slave) = (Geraet::start(false).await, Geraet::start(false).await);
    let dir = ordner("sungrow-bus");
    let datei = dir.join("hersteller/sungrow.json");
    let mut p: Value = serde_json::from_str(&std::fs::read_to_string(&datei).unwrap()).unwrap();
    p["victron"]["port"] = json!(master.port);
    std::fs::write(&datei, p.to_string()).unwrap();
    let cfg = json!({"manufacturer": "sungrow", "victron": {"host": "127.0.0.1"}, "telemetry": {"enabled": false},
        "sungrow": {"secondInverter": {"host": "127.0.0.1", "port": slave.port, "unitId": 1}}});
    let ctx = kontext(&dir, &cfg);
    let poller = lesen(&ctx).await;
    let gelesen = |g: &Geraet| !g.zeiten.lock().unwrap().is_empty();
    warten("Poller liest beide", || gelesen(&master) && gelesen(&slave)).await;
    for (device, g) in [("sungrow-master", &master), ("sungrow-slave", &slave)] {
        anmelden(&ctx.gate, device, "p", TargetClass::BatteryGrid).await;
        let r = ctx.gate.submit_legacy(op(device, "p", 204.0), wire(13050, 204, Some(g.port)), None).await;
        assert_eq!(r.outcome, Outcome::Ok, "{device}: {r:?}");
        assert_eq!(g.writes(), vec![(7, 6, 13050, 204)], "{device}");
    }
    let lesung = dvhub_core::ports::RegisterReadRequest {
        fc: 4,
        address: 5214,
        quantity: 2,
        target: Some(dvhub_core::ports::RegisterTarget { host: "127.0.0.1".into(), port: slave.port }),
        unit_id: Some(1),
        timeout_ms: Some(2000),
    };
    ctx.ports.register_read.get().read(lesung).await.unwrap();
    assert_eq!(slave.verbindungen.load(Ordering::SeqCst), 1, "Slave: Lesen und Schreiben auf einer Verbindung");
    assert_eq!(master.verbindungen.load(Ordering::SeqCst), 1, "Master: Lesen und Schreiben auf einer Verbindung");
    poller.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 P0: nach dem Wechsel der Wallbox gibt der alte Adapter noch SEINE Box frei, nicht die neu gewählte.
#[tokio::test]
async fn wallboxwechsel_schreibt_an_die_alte_box() {
    use dvhub_devices::wallbox_io::{MbConn, WallboxIo};
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (alt, neu) = (Geraet::start(false).await, Geraet::start(false).await);
    let dir = ordner("wechsel");
    let mut cfg = modbus_cfg(1);
    cfg["wallbox"] = json!({"type": "keba", "keba": {"host": "127.0.0.1", "port": alt.port}});
    let ctx = kontext(&dir, &cfg);
    let io = dvhub_devices::wallbox_ctx::CtxIo::new(ctx.clone());
    let c = MbConn { host: "127.0.0.1".into(), port: alt.port, unit_id: 255, timeout_ms: 2000 };
    io.mb_write_single(&c, 5004, 6000.0).await.unwrap();
    let port = neu.port;
    konfig(&ctx, |c| c["wallbox"] = json!({"type": "heidelberg", "heidelberg": {"host": "127.0.0.1", "port": port}}));
    io.mb_write_single(&c, 5014, 0.0).await.unwrap();
    assert_eq!(alt.writes(), vec![(255, 6, 5004, 6000), (255, 6, 5014, 0)]);
    assert_eq!(neu.writes(), vec![]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01/02 P0: wechselt die Konfig zwischen den beiden Registern einer DV-Abregelung, gehen trotzdem beide an das Gerät, für
/// das der Takt sie berechnet hat.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn dv_abregelung_bleibt_bei_einem_geraet() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (a, b) = (Geraet::start(false).await, Geraet::start(false).await);
    let dir = ordner("dv");
    let mut cfg = modbus_cfg(a.port);
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707},
        "dontFeedExcessAcPv": {"enabled": true, "address": 2708}});
    let ctx = kontext(&dir, &cfg);
    let kern = dvhub_kern::regeltakt::Kern::new(ctx.clone());
    let (c2, port_b) = (ctx.clone(), b.port);
    *a.beim_ersten_write.lock().unwrap() = Some(Box::new(move || {
        konfig(&c2, |c| {
            for p in ["/victron", "/controlWrite/maxDischargeW", "/dvControl/feedExcessDcPv", "/dvControl/dontFeedExcessAcPv"] {
                c.pointer_mut(p).unwrap()["port"] = json!(port_b);
            }
        });
        for h in c2.ports.config_saved.all() {
            h.after_save(&[], &c2.config.effective());
        }
        // Die Antwort auf das erste Register kommt erst, wenn auch die Richtlinien des Tors auf Gerät B stehen.
        std::thread::sleep(Duration::from_millis(300));
    }));
    let lauf = ctx.config.effective();
    {
        let mut st = kern.st.lock().await;
        kern.apply_dv_victron_control(&mut st, &lauf, false, true, Some("dv_forced_off")).await;
    }
    let adr = |g: &Geraet| g.writes().iter().map(|w| w.2).collect::<BTreeSet<_>>();
    assert_eq!((adr(&a), adr(&b)), (BTreeSet::from([2707, 2708]), BTreeSet::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 P0: der Not-Halt sperrt das Tor sofort und speichert den Halt, auch während ein Takt noch läuft.
#[tokio::test]
async fn not_halt_sperrt_das_tor_waehrend_ein_takt_laeuft() {
    let dir = ordner("halt");
    let ctx = kontext(&dir, &modbus_cfg(1));
    let kern = dvhub_kern::regeltakt::Kern::new(ctx.clone());
    let takt = kern.st.lock().await;
    let k = kern.clone();
    let halt =
        tokio::spawn(
            async move { k.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor { ip: None, ua: None, session: None }).await },
        );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(ctx.gate.is_halted(), "Tor offen, solange der Takt läuft");
    // Der Halt wartet nicht auf die Platte (`fsync`); geschrieben wird er trotzdem, solange der Takt noch läuft.
    let pfad = ctx.paths.state_file("control_state.json");
    for _ in 0..500 {
        if pfad.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let datei = std::fs::read_to_string(pfad).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&datei).unwrap()["discretionaryWritesPaused"], true);
    drop(takt);
    assert_eq!(halt.await.unwrap().0, 200);
    assert!(ctx.gate.is_halted() && ctx.gate.halt_info().await.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

async fn alle_wege(gate: &dvhub_core::GateHandle, port: u16) -> Vec<Outcome> {
    let mut out = Vec::new();
    for (device, class) in EIGENES_ZIEL {
        if !gate.is_read_only() {
            anmelden(gate, device, "p", class).await;
        }
        out.push(gate.submit_legacy(op(device, "p", 5.0), wire(100, 5, Some(port)), None).await.outcome);
    }
    gate.set_release("inverter", ReleaseState::Open);
    out.push(gate.submit_legacy(op("inverter", "maxDischargeW", 5.0), wire(2704, 5, Some(port)), None).await.outcome);
    out.push(gate.submit_legacy(op("inverter", "gridSetpointW", 5.0), LegacyWire::mqtt(), None).await.outcome);
    out
}

/// Schattenmodus: über keine Senke verlässt etwas den Rechner.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schattenmodus_haelt_alle_senken_still() {
    struct Leer;
    impl dvhub_gate::EventOut for Leer {
        fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
    }
    let g = Geraet::start(false).await;
    let b = dvhub_read::mqtt_broker::MiniBroker::start(0).await.unwrap();
    let post = mithoeren(b.local_addr().port()).await;
    let dir = ordner("schatten");
    let mut cfg = mqtt_cfg(b.local_addr().port(), "haus");
    cfg["controlWrite"]["maxDischargeW"] = json!({"enabled": true, "address": 2704});
    let ctx = kontext(&dir, &cfg);
    let poller = lesen(&ctx).await;
    warten("MQTT verbunden", || ctx.ports.mqtt_transport.get().connected()).await;
    let settings = dvhub_gate::Settings {
        implementation: Impl::Rust,
        mode: Mode::Shadow,
        read_only: false,
        released: EIGENES_ZIEL.iter().map(|(_, c)| *c).collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let pol = dvhub_gate::Policies::from_config(&dvhub_config::EffectiveConfig::new(ctx.config.effective().to_value())).unwrap();
    let router = Arc::new(echtes_tor_senken(&ctx).unwrap());
    let gate: dvhub_core::GateHandle = Arc::new(dvhub_gate::Gate::new(router, dvhub_core::SystemClock, Arc::new(Leer), settings, pol));
    assert_eq!(alle_wege(&gate, g.port).await, vec![Outcome::ShadowSuppressed; 5]);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(g.verbindungen.load(Ordering::SeqCst), 0);
    assert!(!post.lock().unwrap().iter().any(|(t, _)| t.contains("/control/")));
    poller.stop().await;
    b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// `DVHUB_READ_ONLY=1` in einem eigenen Prozess (die Sperre gilt prozessweit): weder das Tor des Dienstes noch die nackten
/// Senken schreiben.
#[test]
fn nur_lesen_haelt_alle_senken_still() {
    let exe = std::env::current_exe().unwrap();
    // armv7-Tests laufen unter qemu: auch der Kindprozess braucht den Emulator (scripts/ci.sh).
    let mut cmd = match std::env::var("DVHUB_TEST_EMULATOR").ok().filter(|e| !e.is_empty()) {
        Some(emu) => {
            let mut c = std::process::Command::new(emu);
            c.arg(exe);
            c
        }
        None => std::process::Command::new(exe),
    };
    let r = cmd
        .args(["--exact", "tor_senken::tests::kind_nur_lesen", "--ignored", "--test-threads=1"])
        .env("DVHUB_READ_ONLY", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&r.stderr));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "läuft im Kindprozess von nur_lesen_haelt_alle_senken_still"]
async fn kind_nur_lesen() {
    use dvhub_gate::{Sink, WireOp};
    use dvhub_record::write::{Target, Wire};
    assert!(dvhub_io::guard::is_read_only(), "nur mit DVHUB_READ_ONLY=1");
    let g = Geraet::start(false).await;
    let b = dvhub_read::mqtt_broker::MiniBroker::start(0).await.unwrap();
    let post = mithoeren(b.local_addr().port()).await;
    let dir = ordner("lesen");
    let ctx = kontext(&dir, &mqtt_cfg(b.local_addr().port(), "haus"));
    let poller = lesen(&ctx).await;
    warten("MQTT verbunden", || ctx.ports.mqtt_transport.get().connected()).await;
    assert_eq!(alle_wege(&ctx.gate, g.port).await, vec![Outcome::BlockedReadonly; 5]);
    // Selbst am Tor vorbei: der Transport lehnt ab.
    let router = echtes_tor_senken(&ctx).unwrap();
    for (device, kind) in [
        ("gx2", TargetKind::Modbus),
        ("ps-builtin", TargetKind::Modbus),
        ("wallbox", TargetKind::Modbus),
        ("inverter", TargetKind::Modbus),
        ("inverter", TargetKind::Mqtt),
    ] {
        let w = WireOp {
            op_id: "x".into(),
            action: dvhub_gate::Action::Command,
            device: device.into(),
            point: "gridSetpointW".into(),
            value: dvhub_record::write::EngValue::Number(5.0),
            target: Target { kind: Some(kind), device: device.into() },
            wire: Wire {
                host: Some("127.0.0.1".into()),
                port: Some(g.port),
                unit_id: Some(1),
                fc: Some(6),
                address: Some(10),
                values: Some(vec![5]),
                ..Wire::default()
            },
            timeout_ms: Some(1000),
            remaining_ms: None,
            generation: None,
        };
        assert!(router.write_ack(&w).await.is_err(), "{device} {kind:?}");
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(g.writes(), vec![]);
    assert!(!post.lock().unwrap().iter().any(|(t, _)| t.contains("/control/")));
    poller.stop().await;
    b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Produktivcode einer Datei: ohne Kommentarzeilen und ohne Testmodule (`#[cfg(test)] … mod x { … }` bis `}` am Zeilenanfang).
fn produktiv(text: &str) -> String {
    let mut out = String::new();
    let mut zeilen = text.lines().peekable();
    while let Some(l) = zeilen.next() {
        if l == "#[cfg(test)]" {
            let mut im_modul = false;
            for t in zeilen.by_ref() {
                im_modul |= t.starts_with("mod ") || t.starts_with("pub mod ") || t.starts_with("pub(crate) mod ");
                if t == "}" || t.ends_with(';') && !t.starts_with(' ') || !im_modul && !t.starts_with("#[") {
                    break;
                }
            }
        } else if !l.trim_start().starts_with("//") {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn quellen(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "tests") {
                quellen(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") && p.file_name().is_some_and(|n| n != "tests.rs") {
            out.push(p);
        }
    }
}

/// Vollständigkeit: jeder Geräteschreibweg mit Roh-Registern (`submit_legacy`) und jeder Gerätename eines Tor-Geräts steht
/// hier mit seinen Senken, und das echte Tor hat sie angeschlossen. Ein neuer Schreibweg oder Gerätename macht den Test rot,
/// bis seine Senke in `echtes_tor_senken` hängt und er hier eingetragen ist.
#[test]
fn jedes_geraet_am_tor_hat_seine_senke() {
    // Aufrufstelle → Gerätenamen (`*` = Namen mit diesem Anfang).
    let roh: BTreeMap<&str, &[&str]> = BTreeMap::from([
        ("dvhub-kern/src/dv_flag.rs", &["inverter"][..]),
        ("dvhub-kern/src/regeltakt.rs", &["inverter"]),
        ("dvhub-kern/src/halt_grid_setpoint.rs", &["inverter"]),
        ("dvhub-actuators/src/host.rs", &["battery-*"]),
        ("dvhub-sungrow/src/sungrow/ems/mod.rs", &["sungrow-master", "sungrow-slave"]),
        ("dvhub-devices/src/gate_raw.rs", &["wallbox", "mypv-*"]),
        ("dvhub-grid/src/mg_dienst.rs", &["gx2"]),
        ("dvhub-grid/src/peak_shaving_builtin.rs", &["ps-builtin"]),
    ]);
    // Wer ein `GateDevice` baut; `shelly`/`actuator` senden selbst (`submit_raw`) und brauchen keine Senke.
    let geraete = BTreeSet::from([
        "dvhub-devices/src/device_actuator.rs",
        "dvhub-devices/src/device_mypv.rs",
        "dvhub-devices/src/devices.rs",
        "dvhub-devices/src/wallbox_ctx.rs",
    ]);
    let ohne_senke = BTreeSet::from(["shelly", "actuator"]);

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut dateien = Vec::new();
    for c in std::fs::read_dir(crates).unwrap().flatten() {
        // Das Tor selbst, seine Hülle und der Abspieler sind keine Schreibwege.
        if !["dvhub-gate", "dvhub-core", "dvhub-replay"].iter().any(|n| c.file_name() == *n) && c.path().join("src").is_dir() {
            quellen(&c.path().join("src"), &mut dateien);
        }
    }
    assert!(dateien.len() > 200, "Quelltext nicht gefunden: {}", dateien.len());
    let (mut roh_ist, mut geraete_ist, mut namen) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for d in &dateien {
        let text = produktiv(&std::fs::read_to_string(d).unwrap());
        let rel = d.strip_prefix(crates).unwrap().to_str().unwrap().to_string();
        if text.contains(".submit_legacy(") {
            roh_ist.insert(rel.clone());
        }
        if text.contains("GateDevice::new(") {
            geraete_ist.insert(rel.clone());
        }
        // `pub const …GATE_DEVICE: &str = "name";`
        for l in text.lines().filter(|l| l.contains("GATE_DEVICE: &str = ")) {
            namen.insert(l.split('"').nth(1).unwrap().to_string());
        }
    }
    assert_eq!(roh_ist, roh.keys().map(ToString::to_string).collect(), "Schreibweg neu oder weg: hier und in echtes_tor_senken eintragen");
    assert_eq!(geraete_ist, geraete.iter().map(ToString::to_string).collect(), "Tor-Gerät neu oder weg: hier eintragen");

    let dir = ordner("alle");
    let cfg = json!({"victron": {"host": "127.0.0.1"}, "telemetry": {"enabled": false},
        "devices": [{"schedulable": true, "id": "h1", "name": "h1", "kind": "modulating", "plan": {"maxPowerW": 3000},
            "endpoint": {"type": "mypv", "host": "127.0.0.1", "port": 502, "unit": 1}}]});
    std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();
    let ctx = build_ctx(&ServeOpts {
        config: dir.join("config.json"),
        public_dir: dir.clone(),
        profiles_dir: dir.join("hersteller"),
        listen: None,
        echtes_tor: false,
    })
    .unwrap();
    let senken = echtes_tor_senken(&ctx).unwrap().devices();
    let hat = |name: &str| match name.strip_suffix('*') {
        Some(a) => senken.iter().any(|s| s.starts_with(a)),
        None => senken.iter().any(|s| s == name),
    };
    for (datei, wer) in &roh {
        for name in *wer {
            assert!(hat(name), "{datei}: Gerät {name} hat im echten Tor keine Senke ({senken:?})");
        }
    }
    for name in namen.iter().filter(|n| !ohne_senke.contains(n.as_str())) {
        assert!(hat(name), "Gerätename {name} hat im echten Tor keine Senke ({senken:?})");
    }
    for a in dvhub_actuators::battery_actuators::KNOWN.iter().filter(|n| dvhub_actuators::host::supports(n)) {
        let name = dvhub_actuators::host::gate_device(a);
        assert!(hat(&name), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
