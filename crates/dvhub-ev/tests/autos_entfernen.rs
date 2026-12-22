//! Weitere Autos: Entfällt ein Eintrag in `optimizer.evCars` (oder liegt nach einem Neustart eine Zustandsdatei eines nicht
//! mehr konfigurierten Autos), gibt die Brücke zurück, was DVhub gesetzt hat – über denselben Weg wie `evEvccControl=false`
//! beim ersten Auto (Takt mit Steuerung aus, Schreiben nur über den Treiber/das Tor) –, wiederholt Fehlschläge und räumt erst
//! dann ihre Dateien weg. Attrappe statt echter evcc/Wallbox.
#![allow(clippy::unwrap_used)]
use async_trait::async_trait;
use dvhub_core::ports::{AdapterCaps, ChargerAdapter, ChargerAdapters, EosSolutionView, LicenseStatus, LicenseView, P14aView, StopOpts};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_ev::service::{ExtraBridges, runtime_for};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<String>>>;

struct Evcc {
    stop_mode: String,
    mode: Arc<Mutex<String>>,
    fail: Arc<Mutex<bool>>,
    log: Log,
}

#[async_trait]
impl ChargerAdapter for Evcc {
    fn kind(&self) -> String {
        "evcc".into()
    }
    fn caps(&self) -> AdapterCaps {
        AdapterCaps::BASIC
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn status(&self, _fresh: bool) -> Result<Value, String> {
        Ok(json!({"ok": true, "raw": {"mode": self.mode.lock().unwrap().clone()}}))
    }
    async fn stop(&self, _o: StopOpts) -> Result<Value, String> {
        self.log.lock().unwrap().push(format!("stop:{}", self.stop_mode));
        if *self.fail.lock().unwrap() {
            return Ok(json!({"ok": false, "error": "evcc nicht erreichbar"}));
        }
        *self.mode.lock().unwrap() = self.stop_mode.clone();
        Ok(json!({"ok": true}))
    }
    async fn release(&self) -> Result<Value, String> {
        Ok(json!({"ok": true}))
    }
}

struct Adapters {
    mode: Arc<Mutex<String>>,
    fail: Arc<Mutex<bool>>,
    log: Log,
}
impl ChargerAdapters for Adapters {
    fn get(&self, _cfg: &Value, bc: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        (bc["charger"] == json!("evcc")).then(|| {
            Arc::new(Evcc {
                stop_mode: bc["stopMode"].as_str().unwrap_or("").to_string(),
                mode: self.mode.clone(),
                fail: self.fail.clone(),
                log: self.log.clone(),
            }) as Arc<dyn ChargerAdapter>
        })
    }
}
struct NoSolution;
#[async_trait]
impl EosSolutionView for NoSolution {
    async fn latest_solution(&self) -> Option<Value> {
        None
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

struct Rig {
    ctx: Ctx,
    dir: std::path::PathBuf,
    mode: Arc<Mutex<String>>,
    fail: Arc<Mutex<bool>>,
    log: Log,
}

fn cfg_with(cars: Value) -> Value {
    json!({"evcc": {"url": "http://127.0.0.1:1"}, "wallbox": {"type": "evcc"},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evCars": cars}})
}

fn rig(name: &str, cars: Value) -> Rig {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("autos-entf-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = empty_config(dir.join("config.json"));
    cfg.raw_config = cfg_with(cars);
    cfg.effective_config = cfg.raw_config.clone();
    let mut ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(&dir));
    let (mode, fail, log): (Arc<Mutex<String>>, Arc<Mutex<bool>>, Log) =
        (Arc::new(Mutex::new("now".into())), Arc::default(), Arc::default());
    ctx.ports.charger_adapters.install(Arc::new(Adapters { mode: mode.clone(), fail: fail.clone(), log: log.clone() }));
    ctx.ports.eos_solution.install(Arc::new(NoSolution));
    ctx.ports.p14a_view.install(Arc::new(Known));
    ctx.license = Arc::new(Pro);
    Rig { ctx, dir, mode, fail, log }
}

/// Eigentum, wie es nach „Sofort laden“ am Ladepunkt 2 steht: evcc stand auf `pv`, DVhub hat `now` gesetzt.
fn write_owned(dir: &std::path::Path, id: &str) {
    let e = json!([{"key": "evcc:2", "charger": "evcc", "loadpoint": 2, "identity": "evcc|http://127.0.0.1:1", "cmd": "charge",
        "confirmed": true, "restore": {"mode": "pv", "reason": "plan"}, "dvhubModes": ["now"]}]);
    std::fs::write(dir.join(format!("ev_owned_{id}.json")), e.to_string()).unwrap();
}

#[tokio::test]
async fn rest_datei_nicht_mehr_konfigurierten_autos_wird_nach_neustart_freigegeben() {
    let r = rig("neustart", json!([]));
    write_owned(&r.dir, "ev22");
    let x = ExtraBridges::new(r.ctx.clone(), runtime_for(&r.ctx));
    x.tick_all().await;
    assert_eq!(r.log.lock().unwrap().as_slice(), ["stop:pv"], "evcc geht auf den vorherigen Modus zurück");
    assert_eq!(*r.mode.lock().unwrap(), "pv");
    assert!(x.is_empty(), "Brücke verschwindet erst nach dem Freigeben");
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    assert!(!r.dir.join("ev_owned_ev22.json").exists(), "Zustandsdatei weg, wenn nichts mehr zurückzugeben ist");
}

/// Die Platte hängt beim Löschen der Zustandsdatei: das freigegebene Auto lebt nicht im nächsten Takt wieder auf.
#[cfg(unix)]
#[tokio::test]
async fn freigegebenes_auto_kommt_nicht_wieder_solange_die_platte_haengt() {
    let r = rig("platte", json!([]));
    write_owned(&r.dir, "ev22");
    let (file, fifo) = (r.dir.join("ev_owned_ev22.json"), r.dir.join("ev_owned_ev22.json.tmp"));
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    // Ein früherer Schreibauftrag hängt, das Löschen wartet hinter ihm.
    let text = std::fs::read(&file).unwrap();
    dvhub_core::durable::later(&file, Some(text), false, dvhub_core::durable::Flush::Full, |_| ());
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    dvhub_core::durable::later(&file, None, false, dvhub_core::durable::Flush::Full, |_| ());
    assert!(file.exists(), "liegt noch auf der Platte");
    let x = ExtraBridges::new(r.ctx.clone(), runtime_for(&r.ctx));
    x.sync();
    let wieder = x.retiring_ids();
    let _frei = std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap();
    std::fs::remove_file(&fifo).unwrap();
    assert!(wieder.is_empty(), "{wieder:?}");
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)));
    assert!(!file.exists());
}

#[tokio::test]
async fn entfallenes_auto_gibt_frei_und_wiederholt_nach_fehlschlag() {
    let r = rig("wiederholen", json!([{"loadpoint": 2}]));
    write_owned(&r.dir, "ev22");
    let x = ExtraBridges::new(r.ctx.clone(), runtime_for(&r.ctx));
    // Auto 2 ist konfiguriert und wird geplant: Der Rückgabeeintrag gilt dann als überholt, nichts wird gesendet.
    x.sync();
    assert_eq!(x.all().len(), 1);
    // Eintrag aus der Config nehmen, evcc ist gerade nicht erreichbar: freigeben schlägt fehl, Brücke bleibt.
    write_owned(&r.dir, "ev22");
    *r.fail.lock().unwrap() = true;
    let mut next = (*r.ctx.config.current()).clone();
    next.raw_config = cfg_with(json!([]));
    next.effective_config = next.raw_config.clone();
    r.ctx.config.publish(next);
    x.tick_all().await;
    assert_eq!(x.retiring_ids(), vec!["ev22".to_string()], "Fehlschlag wird nicht vergessen");
    assert!(r.dir.join("ev_owned_ev22.json").exists());
    assert_eq!(*r.mode.lock().unwrap(), "now");
    // evcc wieder da: nächster Takt gibt frei.
    *r.fail.lock().unwrap() = false;
    x.tick_all().await;
    assert_eq!(*r.mode.lock().unwrap(), "pv");
    assert!(x.is_empty());
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    assert!(!r.dir.join("ev_owned_ev22.json").exists());
}

#[tokio::test]
async fn konfiguriertes_auto_wird_nicht_freigegeben() {
    let r = rig("bleibt", json!([{"loadpoint": 2}]));
    let x = ExtraBridges::new(r.ctx.clone(), runtime_for(&r.ctx));
    x.tick_all().await;
    assert!(x.retiring_ids().is_empty());
    assert_eq!(x.all().len(), 1);
}

/// Normalfall: Der Plan lädt gerade (kein gemerkter Vormodus). Ohne Rückgabe bliebe der Ladepunkt auf „sofort laden“ stehen.
#[tokio::test]
async fn vom_plan_ladendes_auto_hoert_beim_entfernen_auf() {
    let r = rig("plan-laedt", json!([]));
    let e = json!([{"key": "evcc:2", "charger": "evcc", "loadpoint": 2, "identity": "evcc|http://127.0.0.1:1", "cmd": "charge",
        "confirmed": true, "dvhubModes": ["now"]}]);
    std::fs::write(r.dir.join("ev_owned_ev22.json"), e.to_string()).unwrap();
    *r.fail.lock().unwrap() = true;
    let x = ExtraBridges::new(r.ctx.clone(), runtime_for(&r.ctx));
    x.tick_all().await;
    assert_eq!(x.retiring_ids(), vec!["ev22".to_string()], "evcc nicht erreichbar: wird wiederholt");
    *r.fail.lock().unwrap() = false;
    x.tick_all().await;
    assert_ne!(*r.mode.lock().unwrap(), "now", "Ladepunkt lädt nicht mit dem letzten Befehl weiter");
    assert!(x.is_empty());
}

/// Hat jemand inzwischen von Hand umgestellt, fasst DVhub den Ladepunkt nicht mehr an.
#[tokio::test]
async fn von_hand_umgestellter_ladepunkt_bleibt_beim_entfernen_unberuehrt() {
    let r = rig("von-hand", json!([]));
    let e = json!([{"key": "evcc:2", "charger": "evcc", "loadpoint": 2, "identity": "evcc|http://127.0.0.1:1", "cmd": "charge",
        "confirmed": true, "dvhubModes": ["now"]}]);
    std::fs::write(r.dir.join("ev_owned_ev22.json"), e.to_string()).unwrap();
    *r.mode.lock().unwrap() = "minpv".into();
    let x = ExtraBridges::new(r.ctx.clone(), runtime_for(&r.ctx));
    x.tick_all().await;
    assert!(r.log.lock().unwrap().is_empty());
    assert_eq!(*r.mode.lock().unwrap(), "minpv");
    assert!(x.is_empty());
}
