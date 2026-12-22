#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Not-Halt-Tests für den my-PV-Regler:
//! [`MypvRegulator::emergency_stop_released`] ist der `heater_halt`-Port und trägt die
//! Rücknahme-Läufe selbst (`halt_release::run_once(ctx, "mypv-<id>", "mypv_emergency_stop", …)`).
//!
//! Nachbau der Regler-Tests in `src/device_mypv.rs` / `src/devices_hub.rs`: Heizstäbe kommen über die Konfiguration
//! (`{"devices": […]}`, planbares `modulating`-Gerät mit Endpunkt `mypv`) und einen [`MypvRegulator::tick`] in den
//! Regler; die Attrappen-`MypvClient` liest frische Messwerte und zählt jeden `write_power`-Aufruf
//! (`(id, watts)`). Not-Halt entsteht über `enter_halt` am `Ctx`-Tor ([`dvhub_core::ReadOnlyGate`]), damit
//! `halt_release::run_once` den Rücknahme-Lauf lässt.

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_devices::device_mypv::MypvClient;
use dvhub_devices::device_mypv_regulator::{MypvEnv, MypvRegulator};
use dvhub_record::write::{Loop, Tick};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const WRITE_ERROR: &str = "Modbus: Verbindung fehlgeschlagen";

/// Ein planbarer Heizstab (my-PV-Endpunkt) in der Konfig.
fn heizstab(id: &str, max_power_w: f64) -> Value {
    json!({
        "schedulable": true, "id": id, "name": id.to_uppercase(), "kind": "modulating",
        "plan": {"maxPowerW": max_power_w},
        "endpoint": {"type": "mypv", "host": "127.0.0.1", "port": 5020, "unit": 1},
    })
}

/// Attrappen-Anschluss: liest frische 0 W (`deviceOn`), zählt jeden `write_power`-Aufruf und kann nach Wunsch
/// scheitern (`write_power`-Fehler).
#[derive(Clone)]
struct Attrappe {
    id: String,
    writes: Arc<Mutex<Vec<(String, f64)>>>,
    fail: Arc<AtomicBool>,
}

#[async_trait]
impl MypvClient for Attrappe {
    async fn read(&self) -> Result<Value, String> {
        Ok(json!({"powerW": 0, "tempC": 21.0, "status": 9, "statusText": "Betrieb", "ctrlMode": 1, "deviceOn": true}))
    }
    async fn write_power(&self, watts: f64) -> Result<f64, String> {
        self.writes.lock().unwrap().push((self.id.clone(), watts));
        if self.fail.load(Ordering::SeqCst) { Err(WRITE_ERROR.to_string()) } else { Ok(watts) }
    }
}

/// Regler-Umgebung: feste Konfig, feste Live-Werte (5000 W Einspeisung, Reserve 1000 W → Überschuss 4000 W),
/// Zähler geteilt mit den Attrappen, Ereignisse nur mitgezählt.
struct Env {
    cfg: Value,
    clients: BTreeMap<String, Arc<dyn MypvClient>>,
    events: Arc<Mutex<Vec<String>>>,
}

impl MypvEnv for Env {
    fn cfg(&self) -> Value {
        self.cfg.clone()
    }
    fn live(&self) -> Value {
        json!({"exportW": 5000.0, "importW": 0.0, "dischargeW": 0.0, "socPct": Value::Null, "dataAgeMs": 100.0})
    }
    fn paused(&self) -> bool {
        false
    }
    fn read_only(&self) -> bool {
        false
    }
    fn charger(&self) -> Option<Value> {
        None
    }
    fn cap_w(&self, _: &str) -> Option<f64> {
        None
    }
    fn now_ms(&self) -> f64 {
        1_735_689_600_000.0
    }
    fn mono_ms(&self) -> f64 {
        1_000.0
    }
    fn log(&self, event: &str, _: Value, _: bool) {
        self.events.lock().unwrap().push(event.to_string());
    }
    fn client(&self, id: &str, _: &Value) -> Arc<dyn MypvClient> {
        self.clients.get(id).cloned().unwrap_or_else(|| {
            Arc::new(Attrappe { id: id.to_string(), writes: Arc::new(Mutex::new(Vec::new())), fail: Arc::new(AtomicBool::new(false)) })
        })
    }
}

struct Setup {
    ctx: Ctx,
    reg: Arc<MypvRegulator>,
    writes: Arc<Mutex<Vec<(String, f64)>>>,
    fail: Arc<AtomicBool>,
}

/// Zwei Heizstäbe in der Konfig („h1“ bis 3000 W, „h2“ nur 1 W → bleibt bei 0 W), je einmal getaktet.
/// Nach dem Takt: `h1` hat angewandte Leistung 900 W (steile Hochrampe: 0,3 · 3000 W), `h2` 0 W.
async fn setup() -> Setup {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let attrappe =
        |id: &str| -> Arc<dyn MypvClient> { Arc::new(Attrappe { id: id.to_string(), writes: writes.clone(), fail: fail.clone() }) };
    let mut clients = BTreeMap::new();
    clients.insert("h1".to_string(), attrappe("h1"));
    clients.insert("h2".to_string(), attrappe("h2"));
    let env = Arc::new(Env {
        cfg: json!({"devices": [heizstab("h1", 3000.0), heizstab("h2", 1.0)]}),
        clients,
        events: Arc::new(Mutex::new(Vec::new())),
    });
    let reg = MypvRegulator::new(env);
    let ctx =
        Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(FakeClock::new(1)), Paths::for_tests(std::env::temp_dir()));
    let s = Setup { ctx, reg, writes, fail };
    s.reg.tick().await;
    s
}

/// Not-Halt eintreten (das `Ctx`-Tor ist im Test das [`dvhub_core::ReadOnlyGate`] von `Ctx::for_tests`).
async fn enter_not_halt(ctx: &Ctx) {
    let report = ctx.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
    assert!(!report.already_halted);
    assert!(ctx.gate.is_halted());
}

/// Not-Halt schreibt GENAU EINMAL 0 W, und nur an den Heizstab mit angewandter Leistung > 0; Ergebnis `{ok:true}`;
/// Sollwert/angewandt sind danach 0.
#[tokio::test]
async fn not_halt_schreibt_genau_einmal_null_nur_an_den_aktiven_heizstab() {
    let s = setup().await;
    // Takt-Basis: h1 hat 900 W vorgeschrieben (> 0), h2 blieb bei 0 W.
    let nach_tick = s.writes.lock().unwrap().clone();
    assert_eq!(nach_tick.iter().filter(|(id, w)| id == "h1" && *w > 0.0).count(), 1, "h1 taktet mit Leistung > 0: {nach_tick:?}");
    assert_eq!(nach_tick.iter().filter(|(id, w)| id == "h2" && *w == 0.0).count(), 1, "h2 bleibt bei 0 W: {nach_tick:?}");

    enter_not_halt(&s.ctx).await;
    let res = s.reg.emergency_stop_released(&s.ctx).await;
    assert_eq!(res, json!({"ok": true}));

    let nach = s.writes.lock().unwrap().clone();
    let h1: Vec<f64> = nach.iter().filter(|(id, _)| id == "h1").map(|(_, w)| *w).collect();
    let h2: Vec<f64> = nach.iter().filter(|(id, _)| id == "h2").map(|(_, w)| *w).collect();
    assert_eq!(h1, vec![900.0, 0.0], "genau einmal 0 W, nur an den aktiven Heizstab");
    assert_eq!(h2, vec![0.0], "der 0-W-Heizstab bekommt keine Not-Halt-Schrift");

    // Sollwert und angewandt sind danach 0.
    assert_eq!(s.reg.status()["h1"]["setpointW"].as_f64(), Some(0.0));
    assert_eq!(s.reg.status()["h1"]["reason"].as_str(), Some("Not-Halt — DVhub steuert nicht"));
    assert_eq!(s.reg.heater_halt_status()["h1"]["setpointW"].as_f64(), Some(0.0));
}

/// Zweiter Aufruf von `emergency_stop_released` schreibt NICHTS mehr: der Rücknahme-Lauf je Heizstab ist mit dem
/// ersten Aufruf verbraucht (`halt_release::run_once`).
#[tokio::test]
async fn zweiter_not_halt_ruf_schreibt_nichts_mehr() {
    let s = setup().await;
    enter_not_halt(&s.ctx).await;
    assert_eq!(s.reg.emergency_stop_released(&s.ctx).await, json!({"ok": true}));
    let nach_erstem = s.writes.lock().unwrap().clone();
    assert_eq!(nach_erstem.iter().filter(|(id, w)| id == "h1" && *w == 0.0).count(), 1, "erster Aufruf schreibt das eine 0 W");

    // Zweiter Aufruf: kein weiterer Write, Ergebnis bleibt `{ok:true}`.
    assert_eq!(s.reg.emergency_stop_released(&s.ctx).await, json!({"ok": true}));
    assert_eq!(&*s.writes.lock().unwrap(), &nach_erstem, "zweiter Aufruf schreibt nichts");

    // Beleg für „verbraucht“: der Rücknahme-Lauf desselben Geräts ist im selben Not-Halt weg
    // (`halt_release::run_once` antwortet `halt_release_used`, das 0 W nicht mehr läuft).
    let r =
        dvhub_core::halt_release::run_once(&s.ctx, "mypv-h1", "mypv_emergency_stop", async { json!({"ok": true, "gelaufen": true}) }).await;
    assert_eq!(r, json!({"ok": true, "skipped": "halt_release_used"}));
}

/// Schlägt `write_power` fehl, ist das Ergebnis `{ok:false, error:"<id>: …"}`.
#[tokio::test]
async fn not_halt_write_power_fehler_ist_ein_fehler_mit_geraete_id() {
    let s = setup().await;
    enter_not_halt(&s.ctx).await;
    s.fail.store(true, Ordering::SeqCst);

    let res = s.reg.emergency_stop_released(&s.ctx).await;
    assert_eq!(res["ok"], json!(false));
    assert_eq!(res["error"].as_str(), Some("h1: Modbus: Verbindung fehlgeschlagen"));

    // Das fehlgeschlagene 0 W wurde an h1 versucht; h2 bleibt unberührt.
    let nach = s.writes.lock().unwrap().clone();
    assert_eq!(nach.iter().filter(|(id, w)| id == "h1" && *w == 0.0).count(), 1);
    assert_eq!(nach.iter().filter(|(id, _)| id == "h2").count(), 1);
    // Ohne gelungene Rücknahme bleibt der Sollwert stehen (kein Not-Halt-Zurücksetzen).
    assert_eq!(s.reg.status()["h1"]["setpointW"].as_f64(), Some(900.0));
}

/// Die 0 W kamen nicht an: die Wiederholung schreibt wieder nur an diesen Heizstab, nach dem Erfolg gar nicht mehr.
#[tokio::test]
async fn wiederholung_schreibt_nur_bis_zum_erfolg() {
    let s = setup().await;
    enter_not_halt(&s.ctx).await;
    let n = s.writes.lock().unwrap().len();
    s.fail.store(true, Ordering::SeqCst);
    assert_eq!(s.reg.emergency_stop_released(&s.ctx).await["ok"], false);
    assert_eq!(s.reg.emergency_stop_again(&s.ctx).await["ok"], false);
    s.fail.store(false, Ordering::SeqCst);
    assert_eq!(s.reg.emergency_stop_again(&s.ctx).await, json!({"ok": true, "released": 1}));
    assert_eq!(s.reg.emergency_stop_again(&s.ctx).await, json!({"ok": true, "skipped": "not_controlled"}));
    assert_eq!(s.writes.lock().unwrap()[n..], vec![("h1".to_string(), 0.0); 3]);
}
