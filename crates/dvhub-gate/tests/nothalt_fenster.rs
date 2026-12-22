//! Befunde „Codex über ganz 1.1“ (14.12.2026): der Not-Halt trifft genau in die Fenster zwischen Vorprüfung, Verteiler und
//! Transport; Änderungen an einem Gerät lassen fremde Befehle in Ruhe. Alles über den echten Modbus-Client gegen eine
//! Attrappe auf 127.0.0.1.

mod common;
use common::*;
use dvhub_gate::modbus_sink::ModbusSink;
use dvhub_gate::sinks::SinkRouter;
use dvhub_gate::{
    Gate, LegacyCall, LegacyFn, NeutralPolicy, PointPolicy, PolicyCore, ReadBack, ReleaseState, Settings, Sink, SinkError, TargetClass,
    WireOp,
};
use dvhub_io::modbus::{ClientOptions, Dialer, Pacing, PacingRule};
use dvhub_record::write::{Impl, Mode, Outcome, TargetKind};
use dvhub_types::FakeClock;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Tor = Gate<Arc<SinkRouter>, FakeClock>;
type Haken = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

async fn geraet(schreib: Arc<Mutex<Vec<u16>>>) -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let schreib = schreib.clone();
            tokio::spawn(async move {
                let mut f = [0u8; 12];
                while s.read_exact(&mut f).await.is_ok() {
                    schreib.lock().expect("lock").push(u16::from_be_bytes([f[8], f[9]]));
                    if s.write_all(&f).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

/// Modbus-Senke, die an einer bestimmten Stelle einen Haken auslöst (der „andere Thread“, deterministisch).
struct MitHaken {
    innen: ModbusSink,
    nach_vorpruefung: Haken,
    bei_generation: Haken,
}

impl Sink for MitHaken {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.innen.write(op).await
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
    fn fence(&self) {
        self.innen.fence();
    }
    fn generation(&self) -> Option<u64> {
        if let Some(h) = self.bei_generation.get() {
            h();
        }
        self.innen.generation()
    }
    /// Das Tor fragt das unmittelbar nach den Vorprüfungen.
    fn legacy_offered(&self, _: &str, _: LegacyFn) -> bool {
        if let Some(h) = self.nach_vorpruefung.get() {
            h();
        }
        true
    }
}

fn pol() -> PointPolicy {
    let core = PolicyCore { class: TargetClass::Wallbox, resource: "wallbox", unit: None, neutral: NeutralPolicy::Never };
    PointPolicy::from_core(core, TargetKind::Modbus, None, 0.0, false, dvhub_gate::DEFAULT_ORDER)
}

async fn tor(router: Arc<SinkRouter>, geraete: &[&str]) -> Arc<Tor> {
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let g = Arc::new(Gate::new(router, FakeClock::new(1), Arc::new(Collect::default()), settings, dvhub_gate::Policies::default()));
    for d in geraete {
        g.set_device_policies(d, [("p".to_string(), pol())].into_iter().collect()).await.expect("richtlinie");
        g.set_release(d, ReleaseState::Open);
    }
    g
}

fn call(device: &str, port: u16, address: i64) -> LegacyCall {
    LegacyCall {
        sink: device.into(),
        func: LegacyFn::WriteSingle,
        host: Some("127.0.0.1".into()),
        port: Some(port),
        unit_id: Some(1),
        address,
        words: vec![1],
        timeout_ms: Some(2000),
    }
}

/// 01 P0: Not-Halt nach den Vorprüfungen, vor der Zustellung → der Befehl geht nicht mehr hinaus.
#[tokio::test]
async fn not_halt_zwischen_vorpruefung_und_zustellung() {
    for im_verteiler in [false, true] {
        let w = Arc::new(Mutex::new(Vec::new()));
        let port = geraet(w.clone()).await;
        let (a, b): (Haken, Haken) = Default::default();
        let router = Arc::new(SinkRouter::new());
        let innen = ModbusSink::legacy(Arc::new(|| None), &ClientOptions::default());
        router.attach("wallbox", Arc::new(MitHaken { innen, nach_vorpruefung: a.clone(), bei_generation: b.clone() })).expect("attach");
        let g = tor(router, &["wallbox"]).await;
        let r = g.submit_legacy(intent("wallbox", "p", 1.0, "t"), call("wallbox", port, 10), None).await;
        assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
        let g2 = Arc::downgrade(&g);
        let halt: Box<dyn Fn() + Send + Sync> = Box::new(move || {
            if let Some(g) = g2.upgrade() {
                g.engage_halt();
            }
        });
        assert!(if im_verteiler { &b } else { &a }.set(halt).is_ok());
        let r = g.submit_legacy(intent("wallbox", "p", 1.0, "t"), call("wallbox", port, 11), None).await;
        assert_ne!(r.outcome, Outcome::Ok, "im Verteiler: {im_verteiler}: {r:?}");
        assert_eq!(w.lock().expect("lock").clone(), vec![10], "nach dem Not-Halt kam noch ein Write an");
        assert!(g.is_halted());
    }
}

/// 01 P1: Anmeldung eines neuen Wallbox-Punkts (und engere Freigabe) entwertet nur Befehle dieses Geräts; ein wartender
/// Befehl des Wechselrichters geht hinaus. Der Not-Halt entwertet alles.
#[tokio::test]
async fn aenderung_an_einem_geraet_laesst_fremde_befehle_in_ruhe() {
    for (was, inverter_kommt_an, wallbox_kommt_an) in
        [("punkt", true, false), ("freigabe", true, false), ("epoche", true, false), ("halt", false, false)]
    {
        let w = Arc::new(Mutex::new(Vec::new()));
        let port = geraet(w.clone()).await;
        // Verbindungsaufbau dauert: der Befehl steht solange in der Schlange.
        let opts = ClientOptions {
            dialer: Some(Dialer::new(move |_, _| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    Ok(Box::new(tokio::net::TcpStream::connect(("127.0.0.1", port)).await?) as _)
                })
            })),
            ..ClientOptions::default()
        };
        let router = Arc::new(SinkRouter::new());
        dvhub_gate::modbus_sink::attach_legacy_modbus(&router, ["inverter", "wallbox"], Arc::new(|| None), &opts).expect("senken");
        let g = tor(router, &["inverter", "wallbox"]).await;
        let start = |d: &'static str, adr: i64| {
            let g = g.clone();
            tokio::spawn(async move { g.submit_legacy(intent(d, "p", 1.0, "t"), call(d, port, adr), None).await })
        };
        let (inv, wb) = (start("inverter", 1), start("wallbox", 2));
        tokio::time::sleep(Duration::from_millis(100)).await;
        match was {
            "punkt" => {
                let pts = [("p".to_string(), pol()), ("neu".to_string(), pol())].into_iter().collect();
                g.set_device_policies("wallbox", pts).await.expect("richtlinie");
            }
            "freigabe" => {
                g.set_release("wallbox", ReleaseState::SetupIncomplete);
            }
            "epoche" => {
                g.advance_lease_epoch("wallbox", "wallbox");
            }
            _ => {
                g.engage_halt();
            }
        }
        let (inv, wb) = (inv.await.expect("task"), wb.await.expect("task"));
        assert_eq!(inv.outcome == Outcome::Ok, inverter_kommt_an, "{was}: {inv:?}");
        assert_eq!(wb.outcome == Outcome::Ok, wallbox_kommt_an, "{was}: {wb:?}");
        let mut soll = Vec::new();
        if inverter_kommt_an {
            soll.push(1);
        }
        assert_eq!(w.lock().expect("lock").clone(), soll, "{was}");
    }
}

/// Nennt der Aufruf sein Ziel, ergänzt die Richtlinie nichts aus einem anderen Konfig-Stand; ein leeres Ziel geht nirgends hin.
#[tokio::test]
async fn ziel_des_aufrufs_gilt_allein() {
    let (wa, wb) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let (a, b) = (geraet(wa.clone()).await, geraet(wb.clone()).await);
    let router = Arc::new(SinkRouter::new());
    let ep: dvhub_gate::modbus_sink::Endpoint = Arc::new(move || {
        Some(dvhub_config::profile::Conn { host: Some("127.0.0.1".into()), port: Some(b), unit_id: Some(1), timeout_ms: None })
    });
    dvhub_gate::modbus_sink::attach_legacy_modbus(&router, ["inverter"], ep, &ClientOptions::default()).expect("senke");
    let g = tor(router, &["inverter"]).await;
    let r = g.submit_legacy(intent("inverter", "p", 1.0, "t"), call("inverter", a, 7), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let leer = LegacyCall { host: Some(String::new()), ..call("inverter", a, 8) };
    let r = g.submit_legacy(intent("inverter", "p", 1.0, "t"), leer, None).await;
    assert_eq!(r.delivery, Some(dvhub_gate::Delivery::NotSent), "{r:?}");
    assert_eq!((wa.lock().expect("lock").clone(), wb.lock().expect("lock").len()), (vec![7], 0));
}

/// Das SolaX-Entsperrpasswort (Punkt `solaxUnlock`) geht auf den Draht, steht aber in keinem Ereignis; andere Punkte zeigen
/// ihre Rohwörter weiter.
#[tokio::test]
async fn entsperrpasswort_steht_in_keinem_ereignis() {
    const PASSWORT: u16 = 43981;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let draht = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.expect("accept");
        let mut woerter = Vec::new();
        for _ in 0..2 {
            let mut f = [0u8; 12];
            s.read_exact(&mut f).await.expect("rahmen");
            woerter.push(u16::from_be_bytes([f[10], f[11]]));
            s.write_all(&f).await.expect("antwort");
        }
        woerter
    });
    let router = SinkRouter::new();
    dvhub_gate::modbus_sink::attach_legacy_modbus(&router, ["battery-solax"], Arc::new(|| None), &ClientOptions::default()).expect("senke");
    let out = Arc::new(Collect::default());
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let g = Gate::new(router, FakeClock::new(1), out.clone(), settings, dvhub_gate::Policies::default());
    let pts = ["solaxUnlock", "p"].map(|p| (p.to_string(), pol()));
    g.set_device_policies("battery-solax", pts.into_iter().collect()).await.expect("richtlinie");
    g.set_release("battery-solax", ReleaseState::Open);
    for (point, wort) in [("solaxUnlock", PASSWORT), ("p", 77)] {
        let c = LegacyCall { words: vec![wort], ..call("battery-solax", port, 0) };
        let r = g.submit_legacy(intent("battery-solax", point, 0.0, "t"), c, None).await;
        assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    }
    assert_eq!(draht.await.expect("gerät"), vec![PASSWORT, 77]);
    let text: Vec<String> = out.0.lock().expect("lock").iter().map(|e| serde_json::to_string(e).expect("json")).collect();
    assert!(!text.iter().any(|t| t.contains("43981")), "{text:?}");
    let werte = |p: &str| -> Vec<Option<Vec<u16>>> {
        out.0.lock().expect("lock").iter().filter(|e| e.point == p).filter_map(|e| e.wire.as_ref().map(|w| w.values.clone())).collect()
    };
    assert_eq!((werte("solaxUnlock"), werte("p")), (vec![None], vec![Some(vec![77])]));
}

/// SMA Speedwire, hingenommene Grenzen (docs/SMA.md „Bekannte Grenzen“): Der Akku-Treiber schreibt über eine getaktete
/// Verbindung (eine Schlange, Mindestabstand). (a) Reiht er nach einer noch wartenden Freigabe die Rückgabe ein, kommen
/// beide in dieser Reihenfolge an: der letzte Write am Gerät ist die Rückgabe. (b) Ein Write, der beim Not-Halt noch in
/// der Schlange wartet, geht nicht mehr hinaus, und neue kommen nicht durch.
#[tokio::test]
async fn getaktete_schlange_rueckgabe_zuletzt_und_not_halt_sperrt_sofort() {
    let w = Arc::new(Mutex::new(Vec::new()));
    let port = geraet(w.clone()).await;
    let takt = Pacing { min_request_gap_ms: 300, connect_delay_ms: 0, max_registers_per_request: 10 };
    let opts = ClientOptions { pacing: vec![PacingRule { host: "127.0.0.1".into(), port, pacing: takt }], ..ClientOptions::default() };
    let router = Arc::new(SinkRouter::new());
    router.attach("akku", Arc::new(ModbusSink::legacy(Arc::new(|| None), &opts))).expect("attach");
    let g = tor(router, &["akku"]).await;
    let senden = |a: i64| {
        let g = g.clone();
        tokio::spawn(async move { g.submit_legacy(intent("akku", "p", 1.0, "t"), call("akku", port, a), None).await })
    };
    // (a) Sollwert, Freigabe (802), Rückgabe (803) kurz nacheinander eingereiht.
    let h1 = senden(40149);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let h2 = senden(802);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let h3 = senden(803);
    for h in [h1, h2, h3] {
        assert_eq!(h.await.expect("task").outcome, Outcome::Ok);
    }
    assert_eq!(w.lock().expect("lock").clone(), vec![40149, 802, 803], "FIFO: Rückgabe zuletzt");
    // (b) Ein Write wartet auf den Abstand; der Not-Halt kommt dazwischen.
    let h4 = senden(40149);
    tokio::time::sleep(Duration::from_millis(50)).await;
    g.engage_halt();
    let r4 = h4.await.expect("task");
    assert_ne!(r4.outcome, Outcome::Ok, "{r4:?}");
    let r5 = g.submit_legacy(intent("akku", "p", 1.0, "t"), call("akku", port, 40149), None).await;
    assert_ne!(r5.outcome, Outcome::Ok, "{r5:?}");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(w.lock().expect("lock").clone(), vec![40149, 802, 803], "nach dem Not-Halt kam noch ein Write an");
}
