//! Wache je weiterem Auto (dvhub#34): Anstecken/Abstecken von Auto 2 löst sofort Abgleich und Neuplan aus (wie beim ersten
//! Auto), ein eigenes Einmal-Ziel im `evCars`-Eintrag räumt sich ab, die Planzeit aus evcc wird nie in die Config geschrieben.
//! Ohne `optimizer.evCars` läuft keine zusätzliche Wache. Attrappen für Abgleich, Neuplan, Speichern und evcc; nie ein Gerät.
#![allow(clippy::unwrap_used)]
use async_trait::async_trait;
use dvhub_core::ports::{ConfigWriter, EosConfigSync, EosReplan, VehicleView};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const T0: i64 = 1_790_071_200_000; // 2026-09-22T10:00:00Z

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Site {
    ctx: Mutex<Option<Ctx>>,
    /// Ladepunkte 1 und 2: angesteckt?
    plugged: Mutex<[bool; 2]>,
    /// Planzeit, die evcc an Ladepunkt 2 meldet.
    plan_time_2: Mutex<Option<String>>,
    /// evcc nicht erreichbar (keine Ladepunkte).
    evcc_down: Mutex<bool>,
    /// Letzte evcc-Abfrage gescheitert; die Ladepunkte sind die zwischengespeicherten.
    evcc_error: Mutex<bool>,
    /// Planzeit an Ladepunkt 2 nur im Status (eine spätere Abfrage als die getrennt gelesenen Ladepunkte).
    status_plan_2: Mutex<Option<String>>,
    syncs: Mutex<u32>,
    sync_evs: Mutex<u32>,
    replans: Mutex<Vec<String>>,
    saved: Mutex<Vec<Value>>,
}

impl VehicleView for Site {
    fn evcc_loadpoints(&self) -> Option<Value> {
        if *lk(&self.evcc_down) {
            return None;
        }
        let p = *lk(&self.plugged);
        let mut lp2 = json!({"id": 2, "connected": p[1], "vehicleSocPct": 30, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3,
                             "limitSocPct": 90});
        if let Some(t) = lk(&self.plan_time_2).clone() {
            lp2["planTimeAt"] = json!(t);
        }
        Some(json!([
            {"id": 1, "connected": p[0], "vehicleSocPct": 40, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3},
            lp2
        ]))
    }
    fn evcc_status(&self) -> Option<Value> {
        let err = if *lk(&self.evcc_error) { json!("connect timeout") } else { Value::Null };
        let mut lps = self.evcc_loadpoints().unwrap_or_else(|| json!([]));
        if let Some(t) = lk(&self.status_plan_2).clone() {
            lps[1]["planTimeAt"] = json!(t);
        }
        Some(json!({"lastError": err, "loadpoints": lps}))
    }
}

#[async_trait]
impl EosConfigSync for Site {
    async fn sync(&self) -> Value {
        *lk(&self.syncs) += 1;
        json!({"ok": true})
    }
    async fn sync_ev(&self) -> Value {
        *lk(&self.sync_evs) += 1;
        json!({"ok": true})
    }
}

impl EosReplan for Site {
    fn request_replan(&self, reason: &str) {
        lk(&self.replans).push(reason.to_string());
    }
}

/// Speichern wie `dvhub-api`: die neue Rohfassung gilt sofort (roh = wirksam).
struct Writer(Arc<Site>);
#[async_trait]
impl ConfigWriter for Writer {
    async fn save_and_apply(&self, _ctx: &Ctx, next_raw: Value) -> Result<Value, String> {
        lk(&self.0.saved).push(next_raw.clone());
        let ctx = lk(&self.0.ctx).clone().unwrap();
        let mut next = (*ctx.config.current()).clone();
        next.raw_config = next_raw.clone();
        next.effective_config = next_raw;
        ctx.config.publish(next);
        Ok(json!({"ok": true}))
    }
}

struct Rig {
    ctx: Ctx,
    site: Arc<Site>,
    clock: FakeClock,
}

impl Rig {
    async fn new(name: &str, cars: Option<Value>, plugged: [bool; 2]) -> Self {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("autos-wache-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut opt = json!({"eosOptimizeEv": true, "eosProxy": {"enabled": true}, "evEvccControl": true, "evEvccLoadpoint": 1,
                             "evMaxChargeW": 11000, "evSocSource": "evcc"});
        if let Some(c) = cars {
            opt["evCars"] = c;
        }
        let c = json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"}, "optimizer": opt});
        let mut cfg = empty_config(dir.join("config.json"));
        cfg.raw_config = c.clone();
        cfg.effective_config = c;
        let clock = FakeClock::new(T0);
        let ctx = Ctx::for_tests(cfg, Arc::new(clock.clone()), Paths::for_tests(dir));
        let site = Arc::new(Site { plugged: Mutex::new(plugged), ..Site::default() });
        *lk(&site.ctx) = Some(ctx.clone());
        ctx.ports.vehicle_view.install(site.clone());
        ctx.ports.eos_config_sync.install(site.clone());
        ctx.ports.eos_replan.install(site.clone());
        ctx.ports.config_writer.install(Arc::new(Writer(site.clone())));
        let _services = dvhub_ev::services(&ctx);
        Self { ctx, site, clock }
    }
    /// Ein Minutentakt der Wachen der weiteren Autos.
    async fn tick(&self) {
        use dvhub_types::Clock;
        self.clock.advance(60_000);
        let rt = dvhub_ev::service::runtime_for(&self.ctx);
        dvhub_ev::service::tick_car_watches(&self.ctx, &rt, self.clock.now_ms() as f64).await;
    }
    fn counts(&self) -> (u32, u32, Vec<String>) {
        (*lk(&self.site.syncs), *lk(&self.site.sync_evs), lk(&self.site.replans).clone())
    }
    fn entry(&self) -> Value {
        self.ctx.config.current().raw_config["optimizer"]["evCars"][0].clone()
    }
}

fn iso(ms: i64) -> String {
    dvhub_types::jsdate::iso(ms)
}

/// Auto 2 wird angesteckt: nach dem Entprellen voller Abgleich und Neuplan „ev_plugged“ (vorher erst beim nächsten Lauf).
#[tokio::test]
async fn anstecken_von_auto_zwei_loest_abgleich_und_neuplan_aus() {
    let r = Rig::new("anstecken", Some(json!([{"loadpoint": 2}])), [true, false]).await;
    for _ in 0..3 {
        r.tick().await;
    }
    let (syncs, _, replans) = r.counts();
    assert_eq!((syncs, replans.len()), (0, 0), "ohne Wechsel kein voller Abgleich, kein Neuplan");
    lk(&r.site.plugged)[1] = true;
    for _ in 0..3 {
        r.tick().await;
    }
    let (syncs, _, replans) = r.counts();
    assert_eq!(syncs, 1, "Anstecken von Auto 2: genau ein voller Abgleich");
    assert_eq!(replans, vec!["ev_plugged".to_string()], "und ein Neuplan");
    lk(&r.site.plugged)[1] = false;
    for _ in 0..3 {
        r.tick().await;
    }
    let (syncs, _, replans) = r.counts();
    assert_eq!((syncs, replans.last().map(String::as_str)), (2, Some("ev_unplugged")), "Abstecken ebenso");
    assert!(lk(&r.site.saved).is_empty(), "nichts gespeichert");
}

/// Ohne `optimizer.evCars` läuft keine zusätzliche Wache: kein Abgleich, kein Neuplan, auch wenn Ladepunkt 2 wechselt.
#[tokio::test]
async fn ohne_weitere_autos_keine_weitere_wache() {
    let r = Rig::new("ohne", None, [true, false]).await;
    for i in 0..6 {
        if i == 3 {
            lk(&r.site.plugged)[1] = true;
        }
        r.tick().await;
    }
    assert_eq!(r.counts(), (0, 0, vec![]), "kein Aufruf");
    assert!(dvhub_ev::service::runtime_for(&r.ctx).car_watches.lock().await.is_empty());
}

/// Eigenes Einmal-Ziel von Auto 2 ist abgelaufen: die Wache entfernt es aus dem eigenen Eintrag (andere Felder und das erste
/// Auto bleiben unberührt); ein geleertes Feld bleibt nicht als "" stehen.
#[tokio::test]
async fn eigenes_einmal_ziel_wird_abgeraeumt() {
    let past = iso(T0 - 3 * 3_600_000);
    let cars = json!([{"loadpoint": 2, "evMinSocPct": 30, "evDepartureOnce": past, "evDepartureOnceMinSocPct": 80}]);
    let r = Rig::new("abraeumen", Some(cars), [true, true]).await;
    let first_before = r.ctx.config.current().raw_config["optimizer"].clone();
    r.tick().await;
    assert_eq!(r.entry(), json!({"loadpoint": 2, "evMinSocPct": 30}), "nur das Einmal-Ziel ist weg");
    let mut first_after = r.ctx.config.current().raw_config["optimizer"].clone();
    let mut first_before = first_before;
    first_after.as_object_mut().unwrap().remove("evCars");
    first_before.as_object_mut().unwrap().remove("evCars");
    assert_eq!(first_after, first_before, "Felder des ersten Autos unverändert");
    let n = lk(&r.site.saved).len();
    for _ in 0..3 {
        r.tick().await;
    }
    assert_eq!(lk(&r.site.saved).len(), n, "danach nichts mehr zu speichern");
}

/// Die Planzeit kommt aus evcc (auch vergangen): die Wache schreibt sie nie in die Config und räumt sie nicht ab.
#[tokio::test]
async fn planzeit_aus_evcc_wird_nie_gespeichert() {
    let r = Rig::new("evcc-plan", Some(json!([{"loadpoint": 2}])), [true, true]).await;
    *lk(&r.site.plan_time_2) = Some(iso(T0 - 3_600_000));
    for _ in 0..3 {
        r.tick().await;
    }
    *lk(&r.site.plan_time_2) = Some(iso(T0 + 20 * 60_000));
    lk(&r.site.plugged)[1] = false;
    for _ in 0..3 {
        r.tick().await;
    }
    assert!(lk(&r.site.saved).is_empty(), "kein Speichern: {:?}", lk(&r.site.saved));
    assert_eq!(r.entry(), json!({"loadpoint": 2}));
}

/// Abstecken kurz vor der eigenen Einmal-Abfahrt zählt als Abfahrt (`evDepartureOnceLeftAt` im eigenen Eintrag); danach ist das
/// Einmal-Ziel erledigt und wird abgeräumt (wie beim ersten Auto).
#[tokio::test]
async fn abstecken_vor_eigener_einmal_abfahrt_gilt_als_abfahrt() {
    let dep = iso(T0 + 25 * 60_000);
    let cars = json!([{"loadpoint": 2, "evDepartureOnce": dep, "evDepartureOnceMinSocPct": 80}]);
    let r = Rig::new("abfahrt", Some(cars), [true, true]).await;
    for _ in 0..2 {
        r.tick().await;
    }
    assert!(lk(&r.site.saved).is_empty(), "vor dem Abstecken nichts zu speichern");
    lk(&r.site.plugged)[1] = false;
    for _ in 0..3 {
        r.tick().await;
    }
    let saved = lk(&r.site.saved).clone();
    let entries: Vec<Value> = saved.iter().map(|c| c["optimizer"]["evCars"][0].clone()).collect();
    assert!(
        entries
            .first()
            .is_some_and(|e| e["evDepartureOnceLeftAt"].as_str().is_some_and(|s| !s.is_empty()) && e["evDepartureOnce"] == json!(dep)),
        "erst die Abfahrt vermerkt: {entries:?}"
    );
    assert_eq!(r.entry(), json!({"loadpoint": 2}), "dann das erledigte Einmal-Ziel abgeräumt");
    assert!(saved.iter().all(|c| c["optimizer"].get("evDepartureOnceLeftAt").is_none()), "nie beim ersten Auto");
}

/// Codex Runde 3: eigener Einmal-Ladestand zur Planzeit aus evcc bleibt stehen; ohne Planzeit ist er ein Rest und wird abgeräumt.
#[tokio::test]
async fn eigener_ladestand_zur_evcc_planzeit_bleibt() {
    let cars = json!([{"loadpoint": 2, "evDepartureOnceMinSocPct": 70}]);
    let r = Rig::new("evcc-plan-eigen", Some(cars.clone()), [true, true]).await;
    *lk(&r.site.plan_time_2) = Some(iso(T0 + 5 * 3_600_000));
    for _ in 0..3 {
        r.tick().await;
    }
    assert!(lk(&r.site.saved).is_empty(), "kein Speichern: {:?}", lk(&r.site.saved));
    assert_eq!(r.entry()["evDepartureOnceMinSocPct"], json!(70));

    let r = Rig::new("eigen-rest", Some(cars), [true, true]).await;
    for _ in 0..2 {
        r.tick().await;
    }
    assert!(r.entry().get("evDepartureOnceMinSocPct").is_none(), "Rest ohne Planzeit wird abgeräumt: {}", r.entry());
}

/// Codex dev/1.1 (P2): evcc ist nicht erreichbar (z. B. nach einem Neustart). Der eigene Ladestand zur evcc-Planzeit ist
/// dann kein Rest: die Planzeit ist nur unbekannt. Er bleibt, bis evcc erfolgreich ohne Planzeit antwortet.
#[tokio::test]
async fn eigener_ladestand_bleibt_solange_evcc_fehlt() {
    let cars = json!([{"loadpoint": 2, "evDepartureOnceMinSocPct": 70}]);
    let r = Rig::new("evcc-weg", Some(cars), [true, true]).await;
    *lk(&r.site.evcc_down) = true;
    for _ in 0..3 {
        r.tick().await;
    }
    assert!(lk(&r.site.saved).is_empty(), "nichts gespeichert: {:?}", lk(&r.site.saved));
    assert_eq!(r.entry()["evDepartureOnceMinSocPct"], json!(70), "evcc nicht erreichbar ist kein Beleg für keinen Plan");
    *lk(&r.site.evcc_down) = false;
    for _ in 0..2 {
        r.tick().await;
    }
    assert!(r.entry().get("evDepartureOnceMinSocPct").is_none(), "evcc antwortet ohne Planzeit: Rest abgeräumt: {}", r.entry());
}

/// Codex dev/1.1 Runde 2 (P2): Die letzte evcc-Abfrage ist gescheitert, die Ladepunkte stammen aus dem Zwischenspeicher
/// (ohne Planzeit). Auch das belegt nicht, dass evcc keinen Plan mehr hat: der eigene Ladestand bleibt.
#[tokio::test]
async fn eigener_ladestand_bleibt_bei_gescheiterter_evcc_abfrage() {
    let cars = json!([{"loadpoint": 2, "evDepartureOnceMinSocPct": 70}]);
    let r = Rig::new("evcc-fehler", Some(cars), [true, true]).await;
    *lk(&r.site.evcc_error) = true;
    for _ in 0..3 {
        r.tick().await;
    }
    assert_eq!(r.entry()["evDepartureOnceMinSocPct"], json!(70), "Abfrage gescheitert, Zwischenspeicher ist kein Beleg");
    *lk(&r.site.evcc_error) = false;
    for _ in 0..2 {
        r.tick().await;
    }
    assert!(r.entry().get("evDepartureOnceMinSocPct").is_none(), "erfolgreiche Abfrage ohne Planzeit: abgeräumt: {}", r.entry());
}

/// Codex dev/1.1 Runde 3 (P2): Abfrageerfolg und Planzeit aus einer Lesung. Die getrennt gelesenen Ladepunkte sind noch die
/// alten ohne Planzeit, der Status (erfolgreich) meldet sie schon: der eigene Ladestand bleibt.
#[tokio::test]
async fn abfrage_und_planzeit_aus_einer_lesung() {
    let cars = json!([{"loadpoint": 2, "evDepartureOnceMinSocPct": 70}]);
    let r = Rig::new("evcc-lesung", Some(cars), [true, true]).await;
    *lk(&r.site.status_plan_2) = Some(iso(T0 + 5 * 3_600_000));
    for _ in 0..3 {
        r.tick().await;
    }
    assert_eq!(r.entry()["evDepartureOnceMinSocPct"], json!(70), "Planzeit der Lesung mit dem Abfrageerfolg zählt");
}
