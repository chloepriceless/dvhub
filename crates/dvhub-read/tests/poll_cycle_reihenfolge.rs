//! Befunde 18-lesen-sungrow am laufenden Poll-Dienst gegen eine Modbus-Attrappe auf 127.0.0.1: Reihenfolge Wächter →
//! Zähler, zweiter GX-Akku in der Flussaufteilung, Konfig-Wechsel während des Aufbaus.

use async_trait::async_trait;
use dvhub_core::ports::{GridHooks, PollCycle, PollCycleListener, StatePatch};
use dvhub_core::{Clock, Ctx, Service, Slice};
use dvhub_read::poller_service::{MONO_MARKS, PollerService};
use dvhub_read::victron_gx_devices::SharedReader;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Modbus-TCP-Gerät: nicht belegte Register sind 0. Liefert Port und Zahl der Verbindungen.
async fn geraet(regs: BTreeMap<u16, u16>) -> (u16, Arc<AtomicUsize>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let n = Arc::new(AtomicUsize::new(0));
    let (n2, regs) = (n.clone(), Arc::new(regs));
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            n2.fetch_add(1, Ordering::SeqCst);
            let regs = regs.clone();
            tokio::spawn(async move {
                let mut r = [0u8; 12];
                while s.read_exact(&mut r).await.is_ok() {
                    let (a, q) = (u16::from_be_bytes([r[8], r[9]]), u16::from_be_bytes([r[10], r[11]]));
                    let mut out = vec![r[0], r[1], 0, 0];
                    out.extend_from_slice(&(3 + 2 * q).to_be_bytes());
                    out.extend_from_slice(&[r[6], r[7], (2 * q) as u8]);
                    (0..q).for_each(|i| out.extend_from_slice(&regs.get(&(a + i)).copied().unwrap_or(0).to_be_bytes()));
                    if s.write_all(&out).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, n)
}

/// Wirksame Konfig mit den Lesepunkten des Victron-Profils.
fn cfg(port: u16) -> Value {
    let p = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/hersteller/victron.json")).expect("Profil");
    let mut c: Value = serde_json::from_str(&p).expect("JSON");
    c["manufacturer"] = json!("victron");
    c["gridPositiveMeans"] = json!("grid_import");
    c["victron"] = json!({ "host": "127.0.0.1", "port": port, "unitId": 100, "timeoutMs": 1000 });
    c["meterPollMs"] = json!(500);
    let ziel = |p: &mut Value| {
        p["host"] = json!("127.0.0.1");
        p["port"] = json!(port);
        p["unitId"] = json!(100);
        p["timeoutMs"] = json!(1000);
    };
    c["points"].as_object_mut().expect("Punkte").values_mut().for_each(ziel);
    ziel(&mut c["meter"]);
    c
}

fn ctx(port: u16, clock: Arc<dyn Clock>) -> Ctx {
    let mut l = dvhub_core::empty_config("/nicht/da/config.json");
    l.effective_config = cfg(port);
    Ctx::for_tests(l, clock, dvhub_core::paths::Paths::for_tests("/tmp/p05-reihenfolge"))
}

async fn bis(was: &str, ms: u64, f: impl Fn() -> bool) {
    let ende = Instant::now() + Duration::from_millis(ms);
    while !f() {
        assert!(Instant::now() < ende, "Zeit abgelaufen: {was}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Wie der Einfrier-Wächter: Flag und zurückdatierter Stempel.
struct Waechter;
#[async_trait]
impl PollCycleListener for Waechter {
    async fn after_poll(&self, _c: &PollCycle) {}
    fn state_patch(&self, c: &PollCycle) -> Option<StatePatch> {
        let mut stamps = c.victron["fieldUpdatedAt"].clone();
        stamps["batteryPowerW"] = json!(1000);
        let mut p = StatePatch::default();
        p.victron.insert("freeze".into(), json!({ "active": true }));
        p.victron.insert("fieldUpdatedAt".into(), stamps);
        Some(p)
    }
}

/// Wie der Netzstrom-Zähler: vor den Wächtern eingetragen, `order` 1.
#[derive(Default)]
struct Zaehler(Mutex<Vec<Value>>);
#[async_trait]
impl PollCycleListener for Zaehler {
    async fn after_poll(&self, c: &PollCycle) {
        self.0.lock().expect("l").push(c.victron.clone());
    }
    fn order(&self) -> u8 {
        1
    }
}

#[tokio::test]
async fn zaehler_sieht_den_stand_nach_den_waechtern() {
    let (port, _) = geraet(BTreeMap::from([(842, 2000)])).await;
    let c = ctx(port, Arc::new(dvhub_core::SystemClock));
    let z = Arc::new(Zaehler::default());
    c.ports.poll_cycle.add("grid_share", z.clone());
    c.ports.poll_cycle.add("waechter", Arc::new(Waechter));
    let svc = Arc::new(PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    bis("erster Takt", 10_000, || !z.0.lock().expect("l").is_empty()).await;
    svc.stop().await;
    let v = z.0.lock().expect("l")[0].clone();
    assert_eq!(v["batteryPowerW"], json!(2000.0), "{v}");
    assert_eq!(v["freeze"]["active"], json!(true), "Wächterfeld schon beim Zählen");
    let stamps = &v["fieldUpdatedAt"];
    assert_eq!(stamps["batteryPowerW"], json!(1000));
    assert_eq!(stamps[MONO_MARKS].get("batteryPowerW"), None, "monotone Marke des alten Stempels");
    assert!(stamps[MONO_MARKS]["soc"].is_number(), "{stamps}");
}

struct ZweiteGx;
impl GridHooks for ZweiteGx {
    fn follower_battery(&self) -> Option<(f64, f64)> {
        Some((2000.0, 55.0))
    }
}

/// Hauptakku steht, keine PV, der zweite Akku lädt 2 kW aus dem Netz.
#[tokio::test]
async fn netzladung_des_zweiten_gx_akkus_steht_in_den_fluessen() {
    let (port, _) = geraet(BTreeMap::from([(820, 2500), (817, 2500)])).await;
    let c = ctx(port, Arc::new(dvhub_core::SystemClock));
    c.ports.grid_hooks.install(Arc::new(ZweiteGx));
    let svc = Arc::new(PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    bis("zwei Takte", 10_000, || c.state.get(Slice::Victron)["updatedAt"].as_i64() > Some(0)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    svc.stop().await;
    let v = c.state.get(Slice::Victron);
    let w = |k: &str| v[k].as_f64().unwrap_or_else(|| panic!("{k}: {v}"));
    assert_eq!((w("secondGridToBatteryW"), w("secondBatteryChargeW"), w("secondBatterySocPct")), (2000.0, 2000.0, 55.0));
    assert_eq!((w("gridToBatteryW"), w("gridImportW"), w("gridDirectUseW")), (0.0, 2500.0, 500.0));
    assert_eq!((w("selfConsumptionMeasuredW"), w("selfConsumptionW")), (2500.0, 500.0), "Laden ist kein Hausverbrauch");
}

/// Uhr, die beim n-ten `mono()` einen neuen Konfig-Stand veröffentlicht (mitten im Aufbau des Pollers).
struct Stoeruhr {
    n: usize,
    calls: AtomicUsize,
    ctx: Mutex<Option<(Ctx, u16)>>,
}
impl Clock for Stoeruhr {
    fn now_ms(&self) -> i64 {
        dvhub_core::SystemClock.now_ms()
    }
    fn mono(&self) -> Instant {
        let g = self.ctx.lock().expect("l");
        if let Some((c, port)) = g.as_ref()
            && self.calls.fetch_add(1, Ordering::SeqCst) + 1 == self.n
        {
            let mut next = (*c.config.current()).clone();
            next.effective_config = cfg(*port);
            c.config.publish(next);
        }
        Instant::now()
    }
}

#[tokio::test]
async fn konfig_wechsel_waehrend_des_aufbaus_geht_nicht_verloren() {
    for n in 1..=12 {
        let (alt, _) = geraet(BTreeMap::new()).await;
        let (neu, verbindungen) = geraet(BTreeMap::new()).await;
        let uhr = Arc::new(Stoeruhr { n, calls: AtomicUsize::new(0), ctx: Mutex::new(None) });
        let c = ctx(alt, uhr.clone());
        *uhr.ctx.lock().expect("l") = Some((c.clone(), neu));
        let svc = Arc::new(PollerService::new(SharedReader::default()));
        svc.clone().start(c.clone()).await.expect("start");
        bis(&format!("Poller liest nach Wechsel bei Aufruf {n} das neue Gerät"), 8000, || verbindungen.load(Ordering::SeqCst) > 0).await;
        svc.stop().await;
    }
}

#[derive(Default)]
struct Kennzahlen {
    dauer: Mutex<Vec<f64>>,
    fehler: AtomicUsize,
    frost: Mutex<Vec<bool>>,
}
impl dvhub_core::ports::PollMetricsSink for Kennzahlen {
    fn meter_poll_duration(&self, s: f64) {
        self.dauer.lock().expect("l").push(s);
    }
    fn meter_poll_error(&self) {
        self.fehler.fetch_add(1, Ordering::SeqCst);
    }
    fn telemetry_freeze_active(&self, a: bool) {
        self.frost.lock().expect("l").push(a);
    }
}

/// Dauer, Zählerfehler und Einfrier-Zustand erreichen die Kennzahlen (`/api/metrics`).
#[tokio::test]
async fn kennzahlen_des_poll_takts_werden_gemeldet() {
    let (port, _) = geraet(BTreeMap::from([(842, 2000)])).await;
    let c = ctx(port, Arc::new(dvhub_core::SystemClock));
    let k = Arc::new(Kennzahlen::default());
    c.ports.poll_metrics.install(k.clone());
    c.ports.poll_cycle.add("waechter", Arc::new(Waechter));
    let svc = Arc::new(PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    bis("Dauer und Einfrier-Zustand", 10_000, || !k.dauer.lock().expect("l").is_empty() && !k.frost.lock().expect("l").is_empty()).await;
    svc.stop().await;
    assert!(k.dauer.lock().expect("l").iter().all(|d| *d >= 0.0 && *d < 10.0));
    assert!(k.frost.lock().expect("l")[0], "Wächter meldet eingefroren");
    assert_eq!(k.fehler.load(Ordering::SeqCst), 0);

    // Gerät nicht erreichbar: Fehler gezählt, keine Dauer.
    let zu = std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
    let c = ctx(zu, Arc::new(dvhub_core::SystemClock));
    let k = Arc::new(Kennzahlen::default());
    c.ports.poll_metrics.install(k.clone());
    let svc = Arc::new(PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    bis("Zählerfehler", 15_000, || k.fehler.load(Ordering::SeqCst) > 0).await;
    svc.stop().await;
    assert!(k.dauer.lock().expect("l").is_empty(), "Dauer trotz Fehler");
    assert_eq!(k.frost.lock().expect("l").first(), Some(&false));
}
