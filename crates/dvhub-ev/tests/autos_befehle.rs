//! Zwei Autos an zwei evcc-Ladepunkten, Treiber-Attrappen hinter dem Tor-Verhalten des Treibers (Writes im Not-Halt nur im
//! Rücknahme-Lauf): jedes Auto bekommt seinen eigenen Befehl am eigenen Ladepunkt; der Summen-Deckel (§14a/Netzanschluss) gilt
//! für die Summe; Not-Halt stoppt beide; ein abgestecktes Auto und ein evcc-Ladepunkt ohne Eintrag in `evCars` bekommen nie
//! einen Ladebefehl. Nie ein echtes Gerät.
#![allow(clippy::unwrap_used)]
use async_trait::async_trait;
use dvhub_core::ports::{
    AdapterCaps, ChargeOpts, ChargerAdapter, ChargerAdapters, CtrlView, EosSolutionView, GridHooks, LicenseStatus, LicenseView, LimitOpts,
    P14aView, StopOpts, VehicleView,
};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_record::write::{Loop, Tick};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const T0: i64 = 1_790_071_200_000; // 2026-09-22T10:00:00Z
const V3: f64 = 230.0 * 3.0;

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Default)]
struct LpState {
    connected: bool,
    amps: Option<f64>,
    /// Begrenzung des Ladepunkts (evcc `maxcurrent`), vom Treiber über `limit` gesetzt.
    max_a: Option<f64>,
    mode: String,
}

impl LpState {
    /// Ampere, mit denen der Ladepunkt tatsächlich lädt: Befehl, begrenzt durch `maxcurrent`.
    fn eff_a(&self) -> Option<f64> {
        self.amps.map(|a| self.max_a.map_or(a, |m| a.min(m)))
    }
}

/// Alle Ladepunkte der Attrappe-evcc und das Protokoll der Befehle (Ladepunkt, Art, Ampere, durchgelassen).
struct Site {
    ctx: Mutex<Option<Ctx>>,
    lps: Mutex<BTreeMap<u32, LpState>>,
    log: Mutex<Vec<(u32, String, Option<f64>, bool)>>,
    factors: Mutex<BTreeMap<String, f64>>,
    cap_w: Mutex<Option<f64>>,
}

impl Site {
    fn power_w(&self, lp: u32) -> f64 {
        lk(&self.lps).get(&lp).and_then(LpState::eff_a).map_or(0.0, |a| a * V3)
    }
    fn sum_w(&self) -> f64 {
        let ids: Vec<u32> = lk(&self.lps).keys().copied().collect();
        ids.into_iter().map(|l| self.power_w(l)).sum()
    }
    fn calls(&self) -> Vec<(u32, String, Option<f64>, bool)> {
        std::mem::take(&mut *lk(&self.log))
    }
    fn set_factor(&self, car: &str, f: f64) {
        lk(&self.factors).insert(car.to_string(), f);
    }
}

struct Lp {
    site: Arc<Site>,
    lp: u32,
}

impl Lp {
    fn pass(&self) -> bool {
        let ctx = lk(&self.site.ctx).clone().unwrap();
        !ctx.gate.is_halted() || dvhub_core::halt_release::current("wallbox").is_some()
    }
    fn note(&self, what: &str, amps: Option<f64>, pass: bool) {
        lk(&self.site.log).push((self.lp, what.to_string(), amps, pass));
    }
}

#[async_trait]
impl ChargerAdapter for Lp {
    fn kind(&self) -> String {
        "evcc".into()
    }
    fn caps(&self) -> AdapterCaps {
        AdapterCaps { limit: true, unlimit: true, limit_state: true, ..AdapterCaps::BASIC }
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn status(&self, _fresh: bool) -> Result<Value, String> {
        let s = lk(&self.site.lps).get(&self.lp).cloned().unwrap_or_default();
        Ok(json!({"ok": true, "raw": {"mode": s.mode}, "connected": s.connected, "charging": s.amps.is_some()}))
    }
    async fn charge(&self, amps: f64, _o: ChargeOpts) -> Result<Value, String> {
        let pass = self.pass();
        self.note("charge", Some(amps), pass);
        if !pass {
            return Ok(json!({"ok": false, "error": "not_halt"}));
        }
        let mut g = lk(&self.site.lps);
        let s = g.entry(self.lp).or_default();
        s.amps = Some(amps);
        s.mode = "now".into();
        Ok(json!({"ok": true}))
    }
    async fn stop(&self, o: StopOpts) -> Result<Value, String> {
        let _ = o;
        let pass = self.pass();
        self.note("stop", None, pass);
        if !pass {
            return Ok(json!({"ok": false, "error": "not_halt"}));
        }
        let mut g = lk(&self.site.lps);
        let s = g.entry(self.lp).or_default();
        s.amps = None;
        s.mode = "off".into();
        Ok(json!({"ok": true}))
    }
    async fn limit(&self, amps: f64, _o: Option<LimitOpts>) -> Result<Value, String> {
        let pass = self.pass();
        self.note("limit", Some(amps), pass);
        if pass {
            lk(&self.site.lps).entry(self.lp).or_default().max_a = Some(amps);
        }
        Ok(json!({"ok": pass}))
    }
    async fn unlimit(&self, _orig: Option<f64>) -> Result<Value, String> {
        let pass = self.pass();
        self.note("unlimit", None, pass);
        if pass {
            lk(&self.site.lps).entry(self.lp).or_default().max_a = None;
        }
        Ok(json!({"ok": pass}))
    }
    async fn limit_state(&self, limit_a: f64) -> Result<Value, String> {
        let m = lk(&self.site.lps).get(&self.lp).and_then(|s| s.max_a);
        Ok(json!({"known": true, "active": m == Some(limit_a)}))
    }
    async fn release(&self) -> Result<Value, String> {
        let pass = self.pass();
        self.note("release", None, pass);
        Ok(json!({"ok": pass}))
    }
}

struct Adapters(Arc<Site>);
impl ChargerAdapters for Adapters {
    fn get(&self, _cfg: &Value, bc: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        (bc["charger"] == json!("evcc")).then(|| {
            let lp = bc["loadpoint"].as_f64().unwrap_or(1.0) as u32;
            Arc::new(Lp { site: self.0.clone(), lp }) as Arc<dyn ChargerAdapter>
        })
    }
}

impl VehicleView for Site {
    fn evcc_loadpoints(&self) -> Option<Value> {
        let g = lk(&self.lps);
        Some(Value::Array(
            g.iter()
                .map(|(id, s)| {
                    json!({"id": id, "connected": s.connected, "vehicleSocPct": 40, "chargePowerW": s.eff_a().map_or(0.0, |a| a * V3),
                           "mode": s.mode, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3})
                })
                .collect(),
        ))
    }
}

struct Solution(Arc<Site>);
#[async_trait]
impl EosSolutionView for Solution {
    async fn latest_solution(&self) -> Option<Value> {
        let f = lk(&self.0.factors).clone();
        // Nur Autos mit gesetztem Faktor stehen im Plan (ein nicht angemeldetes Auto hat keine Spalte).
        let cars: serde_json::Map<String, Value> =
            ["ev22", "ev23"].iter().filter_map(|k| f.get(*k).map(|c| (k.to_string(), json!({"chargeFactor": c, "socPct": 30})))).collect();
        let first = f.get("ev11").copied().unwrap_or(0.0);
        let row = |ts: &str| json!({"ts_utc": ts, "evChargeFactor": first, "evSocPct": 40, "evCars": cars});
        Some(json!({"generatedAt": "2026-09-22T09:58:00Z", "slotMinutes": 15,
            "rows": [row("2026-09-22T10:00:00.000Z"), row("2026-09-22T10:15:00.000Z")]}))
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
struct Known;
impl P14aView for Known {
    fn limits_known(&self) -> bool {
        true
    }
}
/// §14a-Deckel der Wallbox, live vom §14a-Dienst (Attrappe).
struct Netz(Arc<Site>);
impl GridHooks for Netz {
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        *lk(&self.0.cap_w)
    }
}
/// Kern-Schnappschuss zwischen zwei Takten: zeigt noch den alten, höheren Deckel.
struct Ctrl;
impl CtrlView for Ctrl {
    fn get(&self, key: &str) -> Option<Value> {
        (key == "p14aWallboxCapW").then(|| json!(99_000))
    }
}

struct Rig {
    ctx: Ctx,
    site: Arc<Site>,
}

impl Rig {
    async fn tick(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(20), self.ctx.ports.evcc_bridge.get().tick()).await.expect("Takt hängt");
    }
    fn set_cap(&self, w: Option<f64>) {
        *lk(&self.site.cap_w) = w;
    }
    async fn halt(&self) {
        self.ctx.gate.enter_halt("befehle", Tick { loop_: Loop::Event, seq: 0 }).await;
    }
    fn lps(&self, lp: u32) -> Vec<(String, Option<f64>, bool)> {
        self.site.calls_for(lp)
    }
}

impl Site {
    /// Befehle an einen Ladepunkt (ohne `release`); die übrigen bleiben im Protokoll.
    fn calls_for(&self, lp: u32) -> Vec<(String, Option<f64>, bool)> {
        let mut g = lk(&self.log);
        let (mine, rest): (Vec<_>, Vec<_>) = g.drain(..).partition(|c| c.0 == lp);
        *g = rest;
        mine.into_iter().filter(|c| c.1 != "release").map(|c| (c.1, c.2, c.3)).collect()
    }
}

/// `connected`: Ladepunkte 1, 2, 3 (3 = evcc-Ladepunkt ohne Eintrag in `evCars`, Auto angesteckt).
async fn rig(name: &str, connected: [bool; 3]) -> Rig {
    ladepunkte(name, connected, 1, 2).await
}

async fn ladepunkte(name: &str, connected: [bool; 3], erster: u32, zweiter: u32) -> Rig {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("autos-befehle-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = empty_config(dir.join("config.json"));
    let c = json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": erster, "evMaxChargeW": 11000, "evPhases": 3,
            "evCars": [{"loadpoint": zweiter, "evMaxChargeW": 11000, "evPhases": 3}]}});
    cfg.raw_config = c.clone();
    cfg.effective_config = c;
    let mut ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(T0 + 60_000)), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    let site = Arc::new(Site {
        ctx: Mutex::new(None),
        lps: Mutex::new(
            (1..=3).map(|i| (i, LpState { connected: connected[(i - 1) as usize], amps: None, max_a: None, mode: "pv".into() })).collect(),
        ),
        log: Mutex::default(),
        factors: Mutex::default(),
        cap_w: Mutex::default(),
    });
    *lk(&site.ctx) = Some(ctx.clone());
    ctx.ports.charger_adapters.install(Arc::new(Adapters(site.clone())));
    ctx.ports.vehicle_view.install(site.clone());
    ctx.ports.eos_solution.install(Arc::new(Solution(site.clone())));
    ctx.ports.p14a_view.install(Arc::new(Known));
    ctx.ports.ctrl_view.install(Arc::new(Ctrl));
    ctx.ports.grid_hooks.install(Arc::new(Netz(site.clone())));
    let _services = dvhub_ev::services(&ctx);
    Rig { ctx, site }
}

fn amps_of(c: &[(String, Option<f64>, bool)]) -> Vec<f64> {
    c.iter().filter(|c| c.0 == "charge").filter_map(|c| c.1).collect()
}

/// Beide Autos laden: jedes bekommt seinen eigenen Befehl am eigenen Ladepunkt, Ladepunkt 3 (kein Eintrag) nie.
#[tokio::test]
async fn jedes_auto_bekommt_seinen_befehl_am_eigenen_ladepunkt() {
    let r = rig("eigen", [true, true, true]).await;
    r.site.set_factor("ev11", 0.5);
    r.site.set_factor("ev22", 1.0);
    r.site.set_factor("ev23", 1.0);
    r.tick().await;
    let (a, b) = (r.lps(1), r.lps(2));
    assert_eq!(amps_of(&a), vec![8.0], "Auto 1 am Ladepunkt 1: halber Plan = 8 A, {a:?}");
    assert_eq!(amps_of(&b), vec![16.0], "Auto 2 am Ladepunkt 2: voller Plan = 16 A, {b:?}");
    assert!(r.lps(3).is_empty(), "Ladepunkt 3 hat kein Auto in evCars: nie ein Befehl");
    assert_eq!(r.site.power_w(1), 8.0 * V3);
    assert_eq!(r.site.power_w(2), 16.0 * V3);
}

/// Abgestecktes zweites Auto: kein Ladebefehl an Ladepunkt 2, das erste Auto lädt weiter.
#[tokio::test]
async fn abgestecktes_zweites_auto_bekommt_keinen_ladebefehl() {
    let r = rig("abgesteckt", [true, false, true]).await;
    // Plan nur für das erste Auto und Ladepunkt 3 (das abgesteckte zweite Auto ist nicht angemeldet: keine Spalte).
    r.site.set_factor("ev11", 1.0);
    r.site.set_factor("ev23", 1.0);
    for _ in 0..3 {
        r.tick().await;
    }
    assert!(amps_of(&r.lps(2)).is_empty(), "Ladepunkt 2 ohne angestecktes Auto: kein Laden");
    assert!(amps_of(&r.lps(3)).is_empty());
    assert_eq!(r.site.power_w(2), 0.0);
    assert_eq!(r.site.power_w(1), 16.0 * V3, "das erste Auto lädt");
}

/// Der Summen-Deckel sinkt: nach `limits_changed` liegt die befohlene Summe darunter, beide Ladepunkte gleichzeitig bedient.
#[tokio::test]
async fn deckel_sinkt_dann_liegt_die_summe_darunter() {
    let r = rig("deckel", [true, true, true]).await;
    for k in ["ev11", "ev22", "ev23"] {
        r.site.set_factor(k, 1.0);
    }
    r.set_cap(Some(22_080.0));
    r.tick().await;
    assert_eq!(r.site.sum_w(), 2.0 * 16.0 * V3, "bei 22,08 kW laden beide mit 16 A");
    r.site.calls();
    let cap = 8_000.0;
    r.set_cap(Some(cap));
    tokio::time::timeout(std::time::Duration::from_secs(20), r.ctx.ports.evcc_bridge.get().limits_changed())
        .await
        .expect("limits_changed hängt")
        .unwrap();
    assert!(r.site.sum_w() <= cap, "Summe {} W über dem Deckel {cap} W", r.site.sum_w());
    assert!(r.site.sum_w() > 0.0, "unter dem Deckel wird weiter geladen");
    let calls = r.site.calls();
    assert!(calls.iter().all(|c| c.0 != 3), "Ladepunkt 3 nie, {calls:?}");
    // Der nächste Takt hält die Summe unter dem Deckel.
    r.tick().await;
    assert!(r.site.sum_w() <= cap, "Summe nach Takt {} W", r.site.sum_w());
}

/// Erhöht das erste Auto, wird das zweite im selben Durchgang (ein Takt) gekürzt.
#[tokio::test]
async fn erhoeht_das_erste_auto_wird_das_zweite_im_selben_durchgang_gekuerzt() {
    let r = rig("erhoeht", [true, true, true]).await;
    let cap = 12_000.0;
    r.set_cap(Some(cap));
    r.site.set_factor("ev11", 0.5);
    r.site.set_factor("ev22", 1.0);
    r.tick().await;
    let (p1, p2) = (r.site.power_w(1), r.site.power_w(2));
    assert_eq!(p1, 8.0 * V3, "Auto 1 halb");
    assert!(p2 > 0.0 && p1 + p2 <= cap, "Auto 2 füllt den Rest auf: {p1} + {p2} W");
    r.site.calls();
    r.site.set_factor("ev11", 1.0);
    r.tick().await;
    let (q1, q2) = (r.site.power_w(1), r.site.power_w(2));
    assert_eq!(q1, 16.0 * V3, "Auto 1 jetzt voll");
    assert!(q2 < p2, "Auto 2 wurde im selben Durchgang gekürzt: {p2} -> {q2} W");
    assert!(q1 + q2 <= cap, "Summe {} W über dem Deckel {cap} W", q1 + q2);
}

/// Not-Halt: beide Autos werden gestoppt (im Rücknahme-Lauf), danach geht nichts mehr raus; Ladepunkt 3 nie.
#[tokio::test]
async fn nothalt_stoppt_beide_autos() {
    let r = rig("nothalt", [true, true, true]).await;
    for k in ["ev11", "ev22", "ev23"] {
        r.site.set_factor(k, 1.0);
    }
    r.tick().await;
    assert!(r.site.power_w(1) > 0.0 && r.site.power_w(2) > 0.0, "beide laden vor dem Not-Halt");
    r.site.calls();
    r.halt().await;
    let out = r.ctx.ports.evcc_bridge.get().emergency_stop().await;
    let calls = r.site.calls();
    let stops = |lp: u32| calls.iter().filter(|c| c.0 == lp && c.1 == "stop" && c.3).count();
    assert_eq!((stops(1), stops(2)), (1, 1), "je Ladepunkt genau ein durchgelassener Stopp: {calls:?} {out}");
    assert!(calls.iter().all(|c| c.0 != 3), "Ladepunkt 3 nie, {calls:?}");
    assert_eq!((r.site.power_w(1), r.site.power_w(2)), (0.0, 0.0), "beide stehen");
    for _ in 0..3 {
        r.tick().await;
    }
    assert!(r.site.calls().iter().all(|c| !c.3), "im Not-Halt kein durchgelassener Befehl");
    assert_eq!((r.site.power_w(1), r.site.power_w(2)), (0.0, 0.0));
}

/// Ein abgestecktes zweites Auto meldet DVhub gar nicht erst an EOS an (kein Gerät, keine Plan-Spalte); angesteckt wird es angemeldet.
#[tokio::test]
async fn abgestecktes_auto_wird_nicht_angemeldet() {
    let reg = |connected: bool| async move {
        let r = rig(if connected { "reg-an" } else { "reg-ab" }, [true, connected, true]).await;
        let ev = r.ctx.ports.ev_plan.get();
        let cfg = r.ctx.config.current().effective_config.clone();
        let car = ev.car_cfg("ev22", &cfg).expect("Auto 2 in evCars");
        let view = ev.car_view("ev22", &car).expect("Sicht");
        view.registration(&car, true, None, (T0 + 60_000) as f64)
    };
    assert_eq!(reg(true).await["register"], json!(true), "angesteckt: angemeldet");
    assert_ne!(reg(false).await["register"], json!(true), "abgesteckt: nicht angemeldet");
}

/// Ziele im Zustand des Optimierers setzen (`eosEvCars.<id>.targets`, `evTargets` des ersten Autos), wie `dvhub-optimizer` sie spiegelt.
fn set_targets(r: &Rig, first: Value, cars: Value) {
    let w = r.ctx.state.writer(dvhub_core::state::Slice::Optimizer).expect("Scheibe optimizer frei");
    w.set(json!({"evTargets": first, "eosEvCars": cars}));
    std::mem::forget(w);
}

/// Höchst-Ladestand je Auto (dvhub#34): hat Auto 2 sein Höchstziel erreicht, beendet DVhub das Laden an Ladepunkt 2 (wie beim
/// ersten Auto, nicht auf die Ladegrenze im Auto verlassen); Auto 1 lädt nach Plan weiter.
#[tokio::test]
async fn hoechst_ladestand_stoppt_nur_das_eigene_auto() {
    let r = rig("maxstopp", [true, true, false]).await;
    r.site.set_factor("ev11", 1.0);
    r.site.set_factor("ev22", 1.0);
    // Ladestand beider Autos 40 % (Attrappe); nur Auto 2 hat 40 % als aktives Höchstziel.
    set_targets(&r, json!({"maxSocPct": 90, "maxActive": true}), json!({"ev22": {"targets": {"maxSocPct": 40, "maxActive": true}}}));
    r.tick().await;
    let (a, b) = (r.lps(1), r.lps(2));
    assert_eq!(amps_of(&a), vec![16.0], "Auto 1 unter seinem Höchstziel: lädt nach Plan, {a:?}");
    assert!(amps_of(&b).is_empty(), "Auto 2 hat sein Höchstziel erreicht: kein Laden, {b:?}");
    assert_eq!(r.site.power_w(2), 0.0);
    let st = r.ctx.ports.evcc_bridge.get().status();
    assert_eq!(st["cars"]["ev22"]["maxStop"]["maxSocPct"].as_f64(), Some(40.0), "Status von Auto 2 zeigt den Max-Stopp: {st}");
    assert_eq!(st["cars"]["ev22"]["maxStop"]["active"], json!(true));
}

/// GENETIC plant nur das erste Auto. Ein einzelner Faktor darf auch bei umgekehrter
/// Reihenfolge der Ladepunkte niemals zum zweiten Auto durchgereicht werden.
#[tokio::test]
async fn einzelner_genetic_faktor_geht_nur_an_den_ersten_konfigurierten_ladepunkt() {
    for (a, b) in [(1, 2), (2, 1), (3, 2)] {
        let r = ladepunkte(&format!("genetic-{a}-{b}"), [true; 3], a, b).await;
        r.site.set_factor("ev11", 0.5);
        r.tick().await;
        assert_eq!(amps_of(&r.lps(a)), vec![8.0]);
        for lp in 1..=3 {
            if lp != a {
                assert!(amps_of(&r.lps(lp)).is_empty(), "Falscher Ladepunkt {lp}");
                assert_eq!(r.site.power_w(lp), 0.0);
            }
        }
    }
}
