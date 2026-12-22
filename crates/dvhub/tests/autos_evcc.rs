//! Mehrere Autos über den echten Weg: echtes Tor, echter Wallbox-Dienst (`dvhub-devices`, evcc-Treiber), echte Brücken (`dvhub-ev`) und echter
//! Not-Halt (`dvhub-kern`) gegen eine evcc-Attrappe auf 127.0.0.1. Die Attrappe rechnet mit, was die Ladepunkte zusammen ziehen.
//!
//! Maßstab (Node kennt nur ein Auto): die Summe bleibt unter dem gemeinsamen Deckel, ein Befehl für Auto 2 trifft nie Auto 1,
//! der Not-Halt erreicht jeden Ladepunkt.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::ports::{EosSolutionView, GridConstraints, GridHooks, GridLimits, LicenseStatus, LicenseView, P14aView};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ── evcc-Attrappe ─────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Lp {
    mode: String,
    max_a: f64,
    phases: f64,
    /// Befehle an diesen Ladepunkt scheitern (HTTP 500).
    fail: bool,
    /// evcc-Merkmal `chargerFeatureHeating`.
    heizung: bool,
}
impl Lp {
    fn power_w(&self) -> f64 {
        if self.mode == "now" { self.max_a * 230.0 * if self.phases == 1.0 { 1.0 } else { 3.0 } } else { 0.0 }
    }
}

#[derive(Default)]
struct Evcc {
    lps: Mutex<BTreeMap<u32, Lp>>,
    posts: Mutex<Vec<String>>,
    /// Höchste Summe seit dem letzten Zurücksetzen, gemessen nach jedem Befehl.
    peak_w: Mutex<f64>,
}
impl Evcc {
    fn lp(&self, i: u32) -> Lp {
        lk(&self.lps)[&i].clone()
    }
    fn set(&self, i: u32, f: impl FnOnce(&mut Lp)) {
        f(lk(&self.lps).get_mut(&i).unwrap());
    }
    fn sum_w(&self) -> f64 {
        lk(&self.lps).values().map(Lp::power_w).sum()
    }
    fn take_posts(&self) -> Vec<String> {
        std::mem::take(&mut *lk(&self.posts))
    }
    fn reset_peak(&self) {
        *lk(&self.peak_w) = self.sum_w();
    }
    fn peak(&self) -> f64 {
        *lk(&self.peak_w)
    }
    fn handle(&self, method: &str, path: &str) -> (u16, Value) {
        if path == "/api/state" {
            let lps: Vec<Value> = lk(&self.lps)
                .values()
                .map(|l| {
                    json!({"mode": l.mode, "connected": true, "charging": l.power_w() > 0.0, "chargePower": l.power_w(), "vehicleSoc": 40,
                        "minCurrent": 6, "maxCurrent": l.max_a, "phasesConfigured": l.phases, "chargerPhases1p3p": true, "chargerFeatureHeating": l.heizung})
                })
                .collect();
            return (200, json!({"loadpoints": lps}));
        }
        let parts: Vec<&str> = path.trim_start_matches("/api/loadpoints/").split('/').collect();
        let (Ok(id), true) = (parts[0].parse::<u32>(), method == "POST" && parts.len() == 3) else { return (404, Value::Null) };
        lk(&self.posts).push(format!("{id}/{}/{}", parts[1], parts[2]));
        let ok = {
            let mut g = lk(&self.lps);
            let Some(l) = g.get_mut(&id) else { return (404, Value::Null) };
            if !l.fail {
                match parts[1] {
                    "mode" => l.mode = parts[2].into(),
                    "maxcurrent" => l.max_a = parts[2].parse().unwrap(),
                    "phases" => l.phases = parts[2].parse().unwrap(),
                    _ => {}
                }
            }
            !l.fail
        };
        let s = self.sum_w();
        let mut p = lk(&self.peak_w);
        *p = p.max(s);
        (if ok { 200 } else { 500 }, json!({}))
    }
}

async fn start_evcc() -> (Arc<Evcc>, u16) {
    let e = Arc::new(Evcc::default());
    for i in 1..=2 {
        lk(&e.lps).insert(i, Lp { mode: "pv".into(), max_a: 16.0, phases: 3.0, fail: false, heizung: false });
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let e2 = e.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let e = e2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let mut w = head.split_whitespace();
                let (m, p) = (w.next().unwrap_or("").to_string(), w.next().unwrap_or("/").to_string());
                let (code, body) = e.handle(&m, &p);
                let b = body.to_string();
                let r = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                    b.len()
                );
                let _ = s.write_all(r.as_bytes()).await;
            });
        }
    });
    (e, port)
}

// ── Umgebung ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// Plan: Ladefaktor je Auto (`ev11`, `ev22`), live änderbar; gilt immer für „jetzt“.
#[derive(Default)]
struct Plan(Mutex<BTreeMap<String, f64>>, Mutex<Option<FakeClock>>);
#[async_trait]
impl EosSolutionView for Plan {
    async fn latest_solution(&self) -> Option<Value> {
        use dvhub_types::Clock;
        let now = lk(&self.1).as_ref().unwrap().now_ms();
        let f = lk(&self.0).clone();
        let start = now - now.rem_euclid(900_000);
        let rows: Vec<Value> = (0..4)
            .map(|i| {
                json!({"ts_utc": dvhub_types::jsdate::iso(start + i * 900_000), "evChargeFactor": f.get("ev11").copied().unwrap_or(0.0),
                    "evSocPct": 40, "evCars": {"ev22": {"chargeFactor": f.get("ev22").copied().unwrap_or(0.0), "socPct": 30}}})
            })
            .collect();
        Some(json!({"generatedAt": dvhub_types::jsdate::iso(now), "slotMinutes": 15, "rows": rows}))
    }
    fn is_up(&self) -> bool {
        true
    }
}
struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}
/// §14a-Anteil der Wallbox und Netzanschluss-Grenzen je Gerät, live änderbar.
#[derive(Default)]
struct Grenzen {
    p14a: Mutex<Option<f64>>,
    caps: Mutex<BTreeMap<String, f64>>,
}
impl GridHooks for Grenzen {
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        *lk(&self.p14a)
    }
}
impl GridConstraints for Grenzen {
    fn limits(&self) -> GridLimits {
        GridLimits::default()
    }
    fn cap_w(&self, id: &str) -> Option<f64> {
        lk(&self.caps).get(id).copied()
    }
}
impl P14aView for Grenzen {
    fn limits_known(&self) -> bool {
        true
    }
}
struct Still;
impl dvhub_gate::EventOut for Still {
    fn emit(&self, _ev: &dvhub_record::write::WriteEvent) {}
}

struct Rig {
    ctx: Ctx,
    evcc: Arc<Evcc>,
    plan: Arc<Plan>,
    grenzen: Arc<Grenzen>,
    clock: FakeClock,
    dir: std::path::PathBuf,
    url: String,
}

/// `cars = null`: Schlüssel `evCars` fehlt ganz (Anlage wie in Node).
fn cfg_json(url: &str, cars: &Value) -> Value {
    let mut c = json!({"evcc": {"url": url}, "wallbox": {"type": "evcc"},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11040, "evPhases": 3, "evCars": cars}});
    if cars.is_null() {
        c["optimizer"].as_object_mut().unwrap().remove("evCars");
    }
    c
}

impl Rig {
    /// `vorher`: schreibt Dateien in den Datenordner, bevor die Dienste starten (Neustart).
    async fn new(name: &str, cars: Value, vorher: impl FnOnce(&std::path::Path, &str)) -> Self {
        let (evcc, port) = start_evcc().await;
        let url = format!("http://127.0.0.1:{port}");
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("autos-evcc-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        vorher(&dir, &url);
        let mut cfg = empty_config(dir.join("config.json"));
        cfg.raw_config = cfg_json(&url, &cars);
        cfg.effective_config = cfg.raw_config.clone();
        // evcc-Abfragen stempeln mit der echten Uhr; die Wanduhr der Brücken läuft nur per Hand und bleibt davor, damit eine
        // Abfrage immer als jünger gilt als der Befehl davor.
        let now = {
            use dvhub_types::Clock;
            dvhub_types::SystemClock.now_ms() - 36 * 3_600_000
        };
        let clock = FakeClock::new(now);
        let mut ctx = Ctx::for_tests(cfg, Arc::new(clock.clone()), Paths::for_tests(&dir));
        ctx.license = Arc::new(Pro);
        let settings = dvhub_gate::Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: [dvhub_gate::TargetClass::Wallbox].into_iter().collect(),
            state_path: None,
            config_rev: None,
            license_pro: true,
        };
        ctx.gate = Arc::new(dvhub_gate::Gate::new(
            dvhub_gate::sinks::SinkRouter::new(),
            dvhub_core::SystemClock,
            Arc::new(Still),
            settings,
            dvhub_gate::Policies::default(),
        ));
        let plan = Arc::new(Plan::default());
        *lk(&plan.1) = Some(clock.clone());
        let grenzen = Arc::new(Grenzen::default());
        ctx.ports.eos_solution.install(plan.clone());
        ctx.ports.grid_hooks.install(grenzen.clone());
        ctx.ports.grid.install(grenzen.clone());
        ctx.ports.p14a_view.install(grenzen.clone());
        for s in dvhub_devices::services(&ctx) {
            s.start(ctx.clone()).await.unwrap();
        }
        let _ev = dvhub_ev::services(&ctx);
        let r = Self { ctx, evcc, plan, grenzen, clock, dir, url };
        r.poll().await;
        r
    }
    /// Wartet, bis DVhub den jetzigen Stand der Attrappe gelesen hat.
    async fn poll(&self) {
        for _ in 0..200 {
            let _ = self
                .ctx
                .ports
                .charger_adapters
                .get()
                .get(&self.ctx.config.effective(), &json!({"charger": "evcc", "loadpoint": 1, "stopMode": "off"}))
                .unwrap()
                .status(true)
                .await;
            let lps = self.ctx.ports.vehicle_view.get().evcc_loadpoints().unwrap_or_default();
            let want = lk(&self.evcc.lps).clone();
            let same = lps.as_array().is_some_and(|a| {
                a.len() == want.len()
                    && a.iter().zip(want.values()).all(|(l, w)| {
                        l["chargePowerW"].as_f64() == Some(w.power_w())
                            && l["maxCurrentA"].as_f64() == Some(w.max_a)
                            && l["mode"].as_str() == Some(w.mode.as_str())
                            && l["phasesConfigured"].as_f64() == Some(w.phases)
                    })
            });
            if same {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("evcc-Stand kam nicht an: {:?} {:?}", self.ctx.ports.vehicle_view.get().evcc_status(), self.evcc.lps);
    }
    fn plan(&self, ev11: f64, ev22: f64) {
        *lk(&self.plan.0) = [("ev11".to_string(), ev11), ("ev22".to_string(), ev22)].into();
    }
    /// Ein 30-s-Takt aller Autos, danach frisch abgefragt.
    async fn tick(&self) {
        self.clock.advance(30_000);
        self.ctx.ports.evcc_bridge.get().tick().await;
        self.poll().await;
    }
    fn publish(&self, cars: Value) {
        let mut next = (*self.ctx.config.current()).clone();
        next.raw_config = cfg_json(&self.url, &cars);
        next.effective_config = next.raw_config.clone();
        self.ctx.config.publish(next);
    }
    fn first(&self) -> Arc<dyn dvhub_ev::service::BridgeView> {
        dvhub_ev::service::lookup(&self.ctx).unwrap().bridge().unwrap()
    }
    async fn manual(&self, lp: i64, mode: &str) -> Value {
        let cmd = dvhub_core::Command::new("set_mode", json!({"mode": mode, "loadpoint": lp}), dvhub_core::CommandOrigin::Internal("app"));
        self.ctx.bus.call(dvhub_devices::wallbox_hub::BUS_TARGET, cmd, Duration::from_secs(10)).await.unwrap()
    }
}

fn zwei() -> Value {
    json!([{"loadpoint": 2}])
}
const W10A: f64 = 6_900.0;

// ── Gemeinsames Budget ────────────────────────────────────────────────────────────────────────────────────────────

/// „Sofort laden“ am ersten Auto, während das zweite das Budget nutzt: erst senkt Auto 2, dann steigt Auto 1.
#[tokio::test]
async fn sofortladen_verdoppelt_den_gemeinsamen_deckel_nicht() {
    let r = Rig::new("sofort", zwei(), |_, _| ()).await;
    *lk(&r.grenzen.p14a) = Some(W10A);
    r.plan(0.0, 1.0);
    for _ in 0..4 {
        r.tick().await;
    }
    assert_eq!((r.evcc.lp(1).power_w(), r.evcc.lp(2).power_w()), (0.0, W10A), "Ausgang: Auto 2 nutzt das Budget");
    r.evcc.reset_peak();
    let out = r.first().set_override("charge", &json!(W10A), None).await;
    assert_eq!(out["ok"], json!(true), "{out}");
    for _ in 0..4 {
        r.poll().await;
        r.tick().await;
    }
    assert!(r.evcc.peak() <= W10A, "Summe stieg auf {} W bei {W10A} W Deckel", r.evcc.peak());
    assert_eq!((r.evcc.lp(1).power_w(), r.evcc.lp(2).power_w()), (W10A, 0.0), "Auto 1 bekommt das Budget am Ende");
}

/// Auto 2 lässt sich nicht senken: Auto 1 bleibt stehen, und §14a bekommt keinen Nachweis „Wallbox ist unten“.
#[tokio::test]
async fn ohne_nachweis_des_zweiten_autos_keine_freigabe() {
    let r = Rig::new("nachweis", zwei(), |_, _| ()).await;
    *lk(&r.grenzen.p14a) = Some(W10A);
    r.plan(0.0, 1.0);
    for _ in 0..4 {
        r.tick().await;
    }
    assert_eq!(r.evcc.lp(2).power_w(), W10A);
    let port = r.ctx.ports.evcc_bridge.get();
    assert_eq!(port.grid_cap_bound_w(), Some(W10A), "Nachweis umfasst beide Ladepunkte");
    // §14a rechnet die Wallbox als Summe: es kennt den Bereich des zweiten Autos über den Wallbox-Port.
    let cars = r.ctx.ports.wallbox.get().extra_cars();
    assert_eq!(cars.iter().map(|c| c.loadpoint).collect::<Vec<_>>(), vec![2.0]);
    assert!(cars[0].max_w >= W10A && cars[0].start_w > 0.0 && cars[0].start_w < cars[0].max_w, "{cars:?}");
    r.evcc.set(2, |l| l.fail = true);
    r.evcc.reset_peak();
    r.plan(1.0, 0.0);
    *lk(&r.grenzen.p14a) = Some(4_200.0);
    let _ = port.limits_changed().await;
    for _ in 0..3 {
        r.tick().await;
    }
    assert!(r.evcc.peak() <= W10A, "Auto 1 ist trotz laufendem Auto 2 gestartet: {} W", r.evcc.peak());
    assert!(
        port.grid_cap_bound_w().is_none_or(|w| w >= W10A),
        "Nachweis {:?} W, obwohl Auto 2 noch {W10A} W zieht",
        port.grid_cap_bound_w()
    );
}

/// Netzanschluss-Grenze nur für Ladepunkt 2: die Brücke von Auto 2 hält sie ein und hebt sie nicht gleich wieder auf.
#[tokio::test]
async fn netzanschluss_grenze_am_eigenen_ladepunkt_bleibt_bestehen() {
    let r = Rig::new("wächter", zwei(), |_, _| ()).await;
    r.plan(0.0, 1.0);
    r.tick().await;
    assert!(r.evcc.lp(2).power_w() > 0.0, "Auto 2 lädt");
    r.evcc.take_posts();
    lk(&r.grenzen.caps).insert("wallbox:evcc:2".into(), 0.0);
    let out = r.ctx.ports.evcc_bridge.get().apply().await;
    r.poll().await;
    assert_eq!(r.evcc.lp(2).mode, "off", "{out}");
    for _ in 0..3 {
        r.tick().await;
    }
    let posts = r.evcc.take_posts();
    assert!(!posts.iter().any(|p| p == "2/mode/now"), "Schutzbefehl wieder aufgehoben: {posts:?}");
    assert_eq!(r.evcc.lp(2).mode, "off");
}

/// Handstart von Auto 2 („now“ aus der App) prüft das gemeinsame Budget.
#[tokio::test]
async fn handstart_des_zweiten_autos_umgeht_das_budget_nicht() {
    let r = Rig::new("hand", zwei(), |_, _| ()).await;
    *lk(&r.grenzen.p14a) = Some(W10A);
    r.plan(1.0, 0.0);
    for _ in 0..4 {
        r.tick().await;
    }
    assert_eq!(r.evcc.lp(1).power_w(), W10A, "Auto 1 nutzt das Budget");
    r.evcc.reset_peak();
    r.evcc.take_posts();
    let out = r.manual(2, "now").await;
    assert_eq!(out["error"], json!("power_limit_active"), "{out}");
    let posts = r.evcc.take_posts();
    assert!(posts.iter().all(|p| !p.starts_with("2/mode/now")), "{posts:?}");
    assert!(r.evcc.peak() <= W10A);
}

// ── Not-Halt ──────────────────────────────────────────────────────────────────────────────────────────────────────

fn laedt_schon(dir: &std::path::Path, url: &str) {
    let e = json!([{"charger": "evcc", "loadpoint": 2, "identity": format!("evcc|{url}"), "cmd": "charge", "currentA": 16, "confirmed": true,
        "dvhubStarted": true, "dvhubModes": ["now"]}]);
    std::fs::write(dir.join("ev_owned_ev22.json"), e.to_string()).unwrap();
}

/// Neustart, Auto 2 lädt noch mit dem DVhub-Befehl von vorher; Not-Halt, bevor der erste Takt lief.
#[tokio::test]
async fn not_halt_gleich_nach_neustart_stoppt_auch_das_zweite_auto() {
    let r = Rig::new("nothalt", zwei(), laedt_schon).await;
    r.evcc.set(2, |l| l.mode = "now".into());
    let victron = r.ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    victron.set(json!({"soc": 60}));
    let kern = dvhub_kern::service::boot(&r.ctx).await;
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("127.0.0.1".into()), ..Default::default() };
    let (_, out) = kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r.evcc.lp(2).mode, "off", "{out}");
    assert_eq!(out["devices"]["wallbox"]["ok"], json!(true), "{out}");
    assert!(r.evcc.take_posts().iter().all(|p| p.starts_with("2/")), "Ladepunkt 1 hat DVhub nicht gestartet");
}

/// Scheitert der Stopp von Auto 2, ist der Wallbox-Stopp insgesamt gescheitert (mit Ladepunkt).
#[tokio::test]
async fn gescheiterter_stopp_des_zweiten_autos_gilt_nicht_als_erfolg() {
    let r = Rig::new("nothalt-fehler", zwei(), laedt_schon).await;
    r.evcc.set(2, |l| {
        l.mode = "now".into();
        l.fail = true;
    });
    let kern = dvhub_kern::service::boot(&r.ctx).await;
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("127.0.0.1".into()), ..Default::default() };
    let (_, out) = kern.set_emergency_stop(true, &actor).await;
    let w = &out["devices"]["wallbox"];
    assert_eq!(w["ok"], json!(false), "{out}");
    assert!(w["error"].as_str().unwrap_or("").contains("Ladepunkt 2"), "{out}");
}

// ── Höchststrom und Rückgabe ──────────────────────────────────────────────────────────────────────────────────────

/// Halber Plan stellt den Ladepunkt auf 8 A; das darf nicht zum neuen Höchststrom des Autos werden.
#[tokio::test]
async fn eigener_kleiner_strom_wird_nicht_zum_neuen_maximum() {
    let r = Rig::new("max", zwei(), |_, _| ()).await;
    r.plan(0.0, 0.5);
    for _ in 0..3 {
        r.tick().await;
        assert_eq!(r.evcc.lp(2).max_a, 8.0);
    }
    r.plan(0.0, 1.0);
    r.tick().await;
    assert_eq!(r.evcc.lp(2).max_a, 16.0, "voller Plan = voller Ladepunkt");
    // In evcc von Hand umgestellt: der neue Wert gilt.
    r.evcc.set(2, |l| l.max_a = 10.0);
    r.poll().await;
    r.tick().await;
    assert_eq!(r.evcc.lp(2).max_a, 10.0);
}

/// Kleiner Plan schaltet Ladepunkt 2 einphasig. Entfällt das Auto, gehen Modus, Phasen und Höchststrom zurück.
#[tokio::test]
async fn entfernen_gibt_phasen_und_hoechststrom_zurueck() {
    let r = Rig::new("phasen", zwei(), |_, _| ()).await;
    r.plan(0.0, 0.2);
    for _ in 0..4 {
        r.tick().await;
    }
    let l = r.evcc.lp(2);
    assert_eq!((l.phases, l.mode.as_str()), (1.0, "now"), "Ausgang: einphasig geladen");
    assert!(l.max_a < 16.0, "Ausgang: {} A", l.max_a);
    r.publish(json!([]));
    for _ in 0..8 {
        r.tick().await;
    }
    let l = r.evcc.lp(2);
    assert_eq!((l.mode.as_str(), l.phases, l.max_a), ("off", 3.0, 16.0));
    dvhub_core::durable::settle(Duration::from_secs(10));
    for f in ["ev_owned_ev22.json", "ev_lpmax_ev22.json"] {
        assert!(!r.dir.join(f).exists(), "{f} blieb liegen");
    }
    r.evcc.take_posts();
    r.tick().await;
    assert!(r.evcc.take_posts().iter().all(|p| !p.starts_with("2/")), "danach fasst DVhub Ladepunkt 2 nicht mehr an");
}

// ── App ───────────────────────────────────────────────────────────────────────────────────────────────────────────

/// App-Dienste wie `AppFassade` (Programm): Stopp/Aufheben ohne Ladepunkt treffen das erste Auto.
struct App(Ctx);
#[async_trait]
impl dvhub_mobile::app_services::AppServices for App {
    fn ev_bridge(&self) -> bool {
        true
    }
    fn ev_override(&self) -> Option<Value> {
        Some(dvhub_ev::service::lookup(&self.0)?.bridge()?.status()["override"].clone())
    }
    async fn ev_set_stop(&self) -> Value {
        dvhub_ev::service::lookup(&self.0).unwrap().bridge().unwrap().set_override("stop", &Value::Null, None).await
    }
    async fn ev_clear_override(&self) -> Value {
        dvhub_ev::service::lookup(&self.0).unwrap().bridge().unwrap().clear_override().await
    }
    async fn wallbox_set_mode(&self, mode: &str, loadpoint: Value) -> Option<Value> {
        let cmd =
            dvhub_core::Command::new("set_mode", json!({"mode": mode, "loadpoint": loadpoint}), dvhub_core::CommandOrigin::Internal("app"));
        self.0.bus.call(dvhub_devices::wallbox_hub::BUS_TARGET, cmd, Duration::from_secs(10)).await.ok()
    }
}

async fn app_mode(r: &Rig, lp: u32, mode: &str) -> (u16, Value) {
    let routes = dvhub_mobile::routes(&r.ctx);
    let rt = routes.iter().find(|x| x.meta.path.as_str() == "/api/family/evcc/mode").unwrap();
    let body = json!({"loadpoint": lp, "mode": mode}).to_string();
    let req = http::Request::builder().method("POST").uri("/api/family/evcc/mode").body(axum::body::Body::from(body)).unwrap();
    let resp = rt.handler.call(req, r.ctx.clone()).await;
    let st = resp.status().as_u16();
    let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (st, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn app_aus_fuer_ladepunkt_zwei_trifft_nur_auto_zwei() {
    let r = Rig::new("app", zwei(), |_, _| ()).await;
    dvhub_mobile::app_services::set_app_services(Some(Arc::new(App(r.ctx.clone()))));
    r.plan(1.0, 1.0);
    r.tick().await;
    assert_eq!((r.evcc.lp(1).mode.as_str(), r.evcc.lp(2).mode.as_str()), ("now", "now"), "Ausgang: beide laden");
    r.evcc.take_posts();
    let (st, out) = app_mode(&r, 2, "off").await;
    assert_eq!((st, &out["ok"]), (200, &json!(true)), "{out}");
    r.tick().await;
    assert_eq!((r.evcc.lp(1).mode.as_str(), r.evcc.lp(2).mode.as_str()), ("now", "off"));
    assert!(r.evcc.take_posts().iter().all(|p| p.starts_with("2/")), "Auto 1 blieb unberührt");
    // Auto 1 stoppen; ein anderer Modus für Auto 2 hebt nur dessen Stopp auf.
    let (st, out) = app_mode(&r, 1, "off").await;
    assert_eq!(st, 200, "{out}");
    let (st, out) = app_mode(&r, 2, "now").await;
    assert_eq!(st, 200, "{out}");
    r.tick().await;
    assert_eq!((r.evcc.lp(1).mode.as_str(), r.evcc.lp(2).mode.as_str()), ("off", "now"));
}

// ── Summenregel unter wechselnden Bedingungen ─────────────────────────────────────────────────────────────────────

/// Drei Autos, zufällige Pläne, Sofortladen, Handbefehle und nicht antwortende Ladepunkte: solange der Deckel gleich bleibt,
/// überschreitet die Summe ihn nach keinem einzigen Befehl. Nach einer Senkung liegt sie darunter, sobald alle antworten.
#[tokio::test]
async fn summe_bleibt_bei_jeder_befehlsfolge_unter_dem_deckel() {
    let cars = json!([{"loadpoint": 2}, {"loadpoint": 3}]);
    let r = Rig::new("zufall", cars, |_, _| ()).await;
    lk(&r.evcc.lps).insert(3, Lp { mode: "off".into(), max_a: 16.0, phases: 1.0, fail: false, heizung: false });
    r.poll().await;
    let mut x: u64 = 0x9E37_79B9;
    let mut rnd = move |n: u64| {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % n
    };
    let mut laedt = 0;
    for runde in 0..25 {
        let cap = [4_200.0, 6_900.0, 9_000.0, 12_000.0, 16_000.0][rnd(5) as usize];
        *lk(&r.grenzen.p14a) = Some(cap);
        let _ = r.ctx.ports.evcc_bridge.get().limits_changed().await;
        r.poll().await;
        for _ in 0..2 {
            r.tick().await;
        }
        assert!(r.evcc.sum_w() <= cap + 1.0, "Runde {runde}: {} W nach Senkung auf {cap} W", r.evcc.sum_w());
        r.evcc.reset_peak();
        let mut folge = Vec::new();
        for _ in 0..8 {
            let was = rnd(9);
            folge.push(was);
            match was {
                0..=2 => {
                    let f = |k: u64| [0.0, 0.5, 0.7, 1.0][k as usize];
                    let p = [("ev11".to_string(), f(rnd(4))), ("ev22".to_string(), f(rnd(4)))];
                    *lk(&r.plan.0) = p.into();
                }
                3 => {
                    r.first().set_override("charge", &json!(4_140 + 690 * rnd(11)), None).await;
                }
                4 => {
                    r.first().clear_override().await;
                }
                5 | 6 => {
                    let mode = ["now", "pv", "off"][rnd(3) as usize];
                    r.manual(1 + rnd(3) as i64, mode).await;
                }
                _ => {
                    let (i, f) = (1 + rnd(3) as u32, rnd(2) == 0);
                    r.evcc.set(i, |l| l.fail = f);
                }
            }
            assert!(r.evcc.peak() <= cap + 1.0, "Runde {runde} nach {folge:?}: {} W bei {cap} W, {:?}", r.evcc.peak(), r.evcc.lps);
            r.poll().await;
            r.tick().await;
            assert!(r.evcc.peak() <= cap + 1.0, "Runde {runde} Takt nach {folge:?}: {} W bei {cap} W, {:?}", r.evcc.peak(), r.evcc.lps);
            laedt += usize::from(r.evcc.sum_w() > 0.0);
        }
        for i in 1..=3 {
            r.evcc.set(i, |l| l.fail = false);
        }
        // Wiederholsperre nach Fehlschlägen ablaufen lassen.
        for _ in 0..12 {
            r.tick().await;
        }
    }
    assert!(laedt > 60, "es wurde kaum geladen ({laedt} von 200 Takten) – der Test prüft dann nichts");
}

// ── Ein Auto: gleiche Writes, gleiche Reihenfolge (dvhub#34) ──────────────────────────────────────────────────────────

/// Ein fester Ablauf an einer Anlage mit einem Auto (Ladepunkt 2 ist in evcc vorhanden, aber ohne Auto): Plan voll/halb/aus,
/// §14a-Deckel hoch und runter, Netzanschluss-Grenze, Sofort laden, Aufheben, Not-Halt. Ergebnis: alle evcc-Befehle in
/// Reihenfolge, je Schritt mit Marke.
async fn ein_auto_ablauf(name: &str, cars: Value) -> Vec<String> {
    let r = Rig::new(name, cars, |_, _| ()).await;
    let mut log: Vec<String> = Vec::new();
    let mut step = |tag: &str, posts: Vec<String>| {
        log.push(format!("# {tag}"));
        log.extend(posts);
    };
    step("start", r.evcc.take_posts());
    r.plan(1.0, 1.0);
    r.tick().await;
    step("plan voll", r.evcc.take_posts());
    r.plan(0.5, 1.0);
    r.tick().await;
    r.tick().await;
    step("plan halb", r.evcc.take_posts());
    let port = r.ctx.ports.evcc_bridge.get();
    *lk(&r.grenzen.p14a) = Some(4_200.0);
    let _ = port.limits_changed().await;
    r.poll().await;
    r.tick().await;
    step("14a 4,2 kW", r.evcc.take_posts());
    *lk(&r.grenzen.p14a) = None;
    let _ = port.limits_changed().await;
    for _ in 0..4 {
        r.tick().await;
    }
    step("14a weg", r.evcc.take_posts());
    lk(&r.grenzen.caps).insert("wallbox".into(), 4_000.0);
    let _ = port.apply().await;
    r.poll().await;
    r.tick().await;
    step("netzanschluss 4 kW", r.evcc.take_posts());
    lk(&r.grenzen.caps).remove("wallbox");
    for _ in 0..4 {
        r.tick().await;
    }
    step("netzanschluss weg", r.evcc.take_posts());
    r.plan(0.0, 1.0);
    r.tick().await;
    r.tick().await;
    step("plan aus", r.evcc.take_posts());
    let out = r.first().set_override("charge", &json!(11_040), None).await;
    assert_eq!(out["ok"], json!(true), "{name}: {out}");
    r.poll().await;
    r.tick().await;
    step("sofort laden", r.evcc.take_posts());
    let _ = r.first().clear_override().await;
    r.poll().await;
    r.tick().await;
    step("aufheben", r.evcc.take_posts());
    r.plan(1.0, 1.0);
    r.tick().await;
    step("plan voll", r.evcc.take_posts());
    let victron = r.ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    victron.set(json!({"soc": 60}));
    let kern = dvhub_kern::service::boot(&r.ctx).await;
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("127.0.0.1".into()), ..Default::default() };
    let (_, out) = kern.set_emergency_stop(true, &actor).await;
    assert_eq!(out["devices"]["wallbox"]["ok"], json!(true), "{name}: {out}");
    step("not-halt", r.evcc.take_posts());
    r.poll().await;
    for _ in 0..3 {
        r.tick().await;
    }
    step("nach not-halt", r.evcc.take_posts());
    log
}

/// Erwartung, aufgenommen am Stand vor dvhub#34 (main dac1e732, nur dieser Test dazu): so verhält sich eine Anlage mit einem Auto.
const EIN_AUTO_GOLDEN: &[&str] = &[
    "# start",
    "# plan voll",
    "1/maxcurrent/16",
    "1/mode/now",
    "# plan halb",
    "1/maxcurrent/8",
    "1/mode/now",
    "# 14a 4,2 kW",
    "1/maxcurrent/6",
    "1/maxcurrent/6",
    "1/mode/now",
    "# 14a weg",
    "1/maxcurrent/8",
    "1/mode/now",
    "# netzanschluss 4 kW",
    "1/mode/off",
    "# netzanschluss weg",
    "1/maxcurrent/8",
    "1/mode/now",
    "# plan aus",
    "1/mode/off",
    "# sofort laden",
    "1/maxcurrent/16",
    "1/mode/now",
    "# aufheben",
    "1/mode/off",
    "# plan voll",
    "1/maxcurrent/16",
    "1/mode/now",
    "# not-halt",
    "1/mode/off",
    "# nach not-halt",
];

/// dvhub#34, Vorgabe Christin: eine Anlage mit einem Auto verhält sich exakt wie vorher, mit gleichen Writes in gleicher
/// Reihenfolge. Ohne `evCars`, mit leerer Liste und mit nur ungültigen Einträgen (Ladepunkt des ersten Autos, kein Ladepunkt).
#[tokio::test]
async fn ein_auto_gleiche_writes_in_gleicher_reihenfolge() {
    let golden: Vec<String> = EIN_AUTO_GOLDEN.iter().map(|s| (*s).to_string()).collect();
    for (name, cars) in [
        ("golden-ohne", Value::Null),
        ("golden-leer", json!([])),
        ("golden-ungueltig", json!([{"loadpoint": 1}, {"loadpoint": 0}, {"evMinSocPct": 50}])),
    ] {
        let got = ein_auto_ablauf(name, cars).await;
        if std::env::var("GOLDEN_DRUCKEN").is_ok() {
            println!("{name}: {got:#?}");
        }
        assert!(got.iter().all(|p| !p.starts_with("2/")), "{name}: Ladepunkt ohne Auto bekommt nie einen Befehl: {got:?}");
        assert_eq!(got, golden, "{name}: Writes oder Reihenfolge weichen ab");
    }
}

// ── §14a ohne EOS-Steuerung (T15-1) ───────────────────────────────────────────────────────────────────────────────

struct Steuerbox(Mutex<Value>);
impl dvhub_core::ports::CtrlView for Steuerbox {
    fn get(&self, k: &str) -> Option<Value> {
        lk(&self.0).get(k).cloned()
    }
}

/// Echter §14a-Dienst, EOS-Steuerung aus, zwei Ladepunkte laden an evcc von selbst: Bei Dimmung bleibt die Summe unter der
/// Vorgabe, „Sofort laden“ hält sie ein, und danach steht evcc wieder wie vorher.
#[tokio::test]
async fn paragraph14a_begrenzt_evcc_auch_ohne_eos_steuerung() {
    let r = Rig::new("p14a", Value::Null, |_, _| ()).await;
    let mut next = (*r.ctx.config.current()).clone();
    next.raw_config = json!({"evcc": {"url": r.url}, "wallbox": {"type": "evcc"},
        "paragraph14a": {"enabled": true, "autoDevices": true, "batteryAssist": false, "usePvSurplus": false},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11040, "evPhases": 3}});
    next.effective_config = next.raw_config.clone();
    r.ctx.config.publish(next);
    let _netz = dvhub_grid::services(&r.ctx);
    let p14a = Arc::clone(&dvhub_grid::netz::lookup(&r.ctx).unwrap().p14a);
    let box_ = Arc::new(Steuerbox(Mutex::new(json!({}))));
    r.ctx.ports.ctrl_view.install(box_.clone());
    for i in 1..=2 {
        r.evcc.set(i, |l| l.mode = "now".into());
    }
    r.poll().await;
    p14a.update(&r.ctx);
    r.tick().await;
    assert_eq!(r.evcc.sum_w(), 22_080.0, "ohne Dimmung greift DVhub nicht ein");
    assert!(r.evcc.take_posts().is_empty());

    *lk(&box_.0) = json!({"eebusConsumptionLimitW": 7560});
    for _ in 0..4 {
        p14a.update(&r.ctx);
        r.tick().await;
    }
    assert!(r.evcc.sum_w() <= 7560.0, "gedimmt auf 7560 W, geladen werden {} W: {:?}", r.evcc.sum_w(), r.evcc.take_posts());

    // „Sofort laden“ während der Dimmung.
    r.evcc.reset_peak();
    let a = r.first().set_override("charge", &json!(11_040), None).await;
    for _ in 0..3 {
        p14a.update(&r.ctx);
        r.tick().await;
    }
    assert!(r.evcc.peak() <= 7560.0, "Sofort laden: {} W, Antwort {a}, Befehle {:?}", r.evcc.peak(), r.evcc.take_posts());
    let _ = r.first().clear_override().await;

    *lk(&box_.0) = json!({});
    for _ in 0..6 {
        p14a.update(&r.ctx);
        r.tick().await;
    }
    for i in 1..=2 {
        assert_eq!(r.evcc.lp(i).max_a, 16.0, "Höchststrom zurück, Ladepunkt {i}: {:?}", r.evcc.take_posts());
    }
    assert_eq!(r.evcc.lp(2).mode, "now", "Modus zurück");
}

async fn p14a_rig(
    name: &str,
    limit: Value,
    vorher: impl FnOnce(&std::path::Path, &str),
) -> (Rig, Arc<Steuerbox>, Arc<dvhub_grid::p14a_dienst::P14aRuntime>) {
    let r = Rig::new(name, Value::Null, vorher).await;
    let mut next = (*r.ctx.config.current()).clone();
    next.raw_config = json!({"evcc": {"url": r.url}, "wallbox": {"type": "evcc"},
        "paragraph14a": {"enabled": true, "autoDevices": true, "batteryAssist": false, "usePvSurplus": false},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11040, "evPhases": 3}});
    next.effective_config = next.raw_config.clone();
    r.ctx.config.publish(next);
    let b = Arc::new(Steuerbox(Mutex::new(limit)));
    r.ctx.ports.ctrl_view.install(b.clone());
    let _ = dvhub_grid::services(&r.ctx);
    let p = Arc::clone(&dvhub_grid::netz::lookup(&r.ctx).unwrap().p14a);
    (r, b, p)
}
fn gedimmt() -> Value {
    json!({"eebusConsumptionLimitW": 4200})
}
fn halt() -> Value {
    json!({"eebusConsumptionLimitW": 4200, "discretionaryWritesPaused": true})
}
impl Rig {
    async fn takte(&self, p: &dvhub_grid::p14a_dienst::P14aRuntime, n: usize) {
        for _ in 0..n {
            p.update(&self.ctx);
            self.tick().await;
        }
    }
    fn stand(&self) -> [(String, f64); 2] {
        [1, 2].map(|i| (self.evcc.lp(i).mode, self.evcc.lp(i).max_a))
    }
}
fn frei() -> [(String, f64); 2] {
    [("now".into(), 16.0), ("now".into(), 16.0)]
}

/// Not-Halt über den echten Kern während der Dimmung: Beide Ladepunkte stehen wieder wie vor DVhub, danach kein Befehl mehr, nach
/// dem Aufheben gilt die Dimmung wieder.
#[tokio::test]
async fn not_halt_ueber_den_kern_gibt_gedimmte_ladepunkte_zurueck() {
    let (r, b, p) = p14a_rig("p14a-kern", gedimmt(), |_, _| ()).await;
    for i in 1..=2 {
        r.evcc.set(i, |l| l.mode = "now".into());
    }
    r.poll().await;
    r.takte(&p, 4).await;
    r.ctx.state.writer(dvhub_core::Slice::Victron).unwrap().set(json!({"soc": 60}));
    let kern = dvhub_kern::service::boot(&r.ctx).await;
    r.ctx.ports.ctrl_view.install(b.clone());
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("127.0.0.1".into()), ..Default::default() };
    let _ = kern.set_emergency_stop(true, &actor).await;
    *lk(&b.0) = halt();
    r.poll().await;
    assert_eq!(r.stand(), frei());
    r.evcc.take_posts();
    r.takte(&p, 3).await;
    assert_eq!(r.evcc.take_posts(), Vec::<String>::new());
    let _ = kern.set_emergency_stop(false, &actor).await;
    *lk(&b.0) = gedimmt();
    r.takte(&p, 4).await;
    assert_eq!(r.evcc.sum_w(), 4140.0);
}

/// Neustart während der Dimmung, evcc ist beim ersten Durchlauf noch nicht abgefragt: kein Ladepunkt wird zwischendurch frei. Ist die
/// Dimmung vorbei, steht evcc wieder wie vorher.
#[tokio::test]
async fn neustart_waehrend_der_dimmung_gibt_nichts_frei() {
    let (r, b, p) = p14a_rig("p14a-neustart", gedimmt(), |dir, url| {
        let id = format!("evcc|{url}");
        let e = json!([
            {"charger": "evcc", "loadpoint": 1, "identity": id, "cmd": "limit", "confirmed": true, "gridCap": true, "limitOff": true,
             "capSelected": true, "capOffTried": true, "origMaxCurrentA": 16, "dvhubModes": ["off"],
             "restore": {"mode": "now", "reason": "grid_cap", "at": "2026-12-21T10:00:00.000Z"}},
            {"charger": "evcc", "loadpoint": 2, "identity": id, "cmd": "limit", "confirmed": true, "gridCap": true, "limitA": 6,
             "limitTried": true, "limitOff": false, "origMaxCurrentA": 16}]);
        std::fs::write(dir.join("ev_owned.json"), e.to_string()).unwrap();
    })
    .await;
    r.evcc.set(1, |l| l.mode = "off".into());
    r.evcc.set(2, |l| {
        l.mode = "now".into();
        l.max_a = 6.0;
    });
    r.poll().await;
    r.evcc.reset_peak();
    // Erster Durchlauf ohne Antwort von evcc: ein Wallbox-Port, der noch keine Ladepunkte kennt.
    let echt = r.ctx.ports.wallbox.get();
    r.ctx.ports.wallbox.install(Arc::new(OhneLadepunkte(r.url.clone())));
    p.update(&r.ctx);
    r.ctx.ports.wallbox.install(echt);
    // Takt der Brücke vor dem nächsten Durchlauf von §14a.
    r.tick().await;
    assert!(r.evcc.peak() <= 4200.0, "{} W: {:?}", r.evcc.peak(), r.evcc.take_posts());
    r.takte(&p, 3).await;
    assert!(r.evcc.peak() <= 4200.0, "{} W: {:?}", r.evcc.peak(), r.evcc.take_posts());
    *lk(&b.0) = json!({});
    r.takte(&p, 4).await;
    assert_eq!(r.stand(), frei(), "{:?}", r.evcc.take_posts());
}
struct OhneLadepunkte(String);
#[async_trait]
impl dvhub_core::ports::WallboxPort for OhneLadepunkte {
    fn list(&self) -> Vec<dvhub_core::ports::WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _: &str, _: Option<f64>, _: &str) -> dvhub_core::ports::PortResult<dvhub_core::ports::AppliedLimit> {
        Err(dvhub_core::ports::PortError::NotYet("Test"))
    }
    fn has_evcc_bridge(&self) -> bool {
        true
    }
    fn status_json(&self) -> Value {
        json!({"evcc": {"url": self.0, "loadpoints": []}, "charger": null})
    }
}

/// evcc-Merkmal „Heizung“ kommt bis §14a an: Die Wärmepumpe läuft weiter, die Wallbox wird gedimmt.
#[tokio::test]
async fn waermepumpe_an_evcc_bleibt_beim_dimmen_an() {
    let (r, _b, p) = p14a_rig("p14a-wp", gedimmt(), |_, _| ()).await;
    for i in 1..=2 {
        r.evcc.set(i, |l| l.mode = "now".into());
    }
    r.evcc.set(2, |l| l.heizung = true);
    r.poll().await;
    r.takte(&p, 4).await;
    assert_eq!((r.evcc.lp(1).power_w(), r.stand()[1].clone()), (4140.0, ("now".into(), 16.0)));
}

/// Offene Frage „dieselbe Wallbox?“ (eine Box zusätzlich von Hand eingetragen): „Sofort laden“ hebt die Grenze nicht auf. Nach der
/// Antwort „dieselbe“ lädt sie im Rahmen der Vorgabe.
#[tokio::test]
async fn sofort_laden_bei_offener_wallbox_frage() {
    let (r, _b, p) = p14a_rig("p14a-frage", gedimmt(), |_, _| ()).await;
    let stelle = |k: &str, v: Value| {
        let mut c = (*r.ctx.config.current()).clone();
        c.raw_config["paragraph14a"][k] = v;
        c.effective_config = c.raw_config.clone();
        r.ctx.config.publish(c);
    };
    stelle("devices", json!([{"id": "g", "name": "Garage", "kind": "ladepunkt", "powerW": 11000, "control": "ems"}]));
    r.evcc.set(1, |l| l.mode = "now".into());
    r.poll().await;
    r.takte(&p, 4).await;
    r.evcc.reset_peak();
    let _ = r.first().set_override("charge", &json!(11_040), None).await;
    r.takte(&p, 4).await;
    assert!(r.evcc.peak() <= 4200.0, "offen: {} W", r.evcc.peak());
    let pair = p.summary(&r.ctx)["pairs"][0]["pair"].clone();
    stelle("wallboxPairs", json!([{"pair": pair, "same": true}]));
    r.takte(&p, 4).await;
    let _ = r.first().set_override("charge", &json!(11_040), None).await;
    r.takte(&p, 4).await;
    assert!(r.evcc.peak() <= 4200.0, "beantwortet: {} W", r.evcc.peak());
    assert_eq!(r.evcc.lp(1).power_w(), 4140.0, "lädt mit der Vorgabe");
}
