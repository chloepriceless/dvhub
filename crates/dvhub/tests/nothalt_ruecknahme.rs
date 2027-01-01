//! Gescheiterte Rücknahme beim Not-Halt (Entscheidung 21.12.2026, Befunde T2-1 und QUER-14): begrenzt wiederholen, nur mit
//! dem Abschaltbefehl, und je Gerät anzeigen. Echter Regeltakt und echter Akku-Rahmen (GoodWe), das Gerät ist ein
//! Registerbild im Speicher.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::{JsError, JsResult};
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::service::Supervisor;
use dvhub_core::{Ctx, FakeClock, Slice};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const NOON: i64 = 1_796_727_600_000;

/// GoodWe am Rahmen; Not-Halt-Stand kommt vom Kern.
struct Geraet {
    ctx: Ctx,
    t0: Instant,
    regs: Mutex<BTreeMap<u32, u16>>,
    writes: Mutex<Vec<(f64, u32, Vec<u16>)>>,
    /// Verbindung weg: Lesen und Schreiben scheitern.
    weg: AtomicBool,
    /// Der Write kommt an, die Antwort nicht.
    antwort_weg: AtomicBool,
    dir: PathBuf,
}
#[async_trait]
impl HostEnv for Geraet {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        json!({"manufacturer": "goodwe-et", "goodwe": {"controlEnabled": true},
            "victron": {"host": "127.0.0.1", "port": 1, "unitId": 247, "timeoutMs": 1000},
            "optimizer": {"maxChargeW": 8000, "maxDischargeW": 8000, "hardFloorSocPct": 10},
            "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "goodwe-et", "batteryActuator": {"maxPowerW": 10000}}}})
        .into()
    }
    fn now(&self) -> f64 {
        NOON as f64 + self.mono_now()
    }
    fn mono_now(&self) -> f64 {
        self.t0.elapsed().as_millis() as f64
    }
    fn halted(&self) -> bool {
        self.ctx.ports.ctrl_view.get().get("discretionaryWritesPaused") == Some(json!(true))
    }
    fn paused_at(&self) -> f64 {
        self.ctx.ports.ctrl_view.get().get("pausedAt").and_then(|v| v.as_f64()).unwrap_or(0.0)
    }
    fn telemetry(&self, _m: Option<f64>) -> Value {
        json!({"gridImportW": 1500, "batteryW": 0, "pvW": 0, "loadW": 3000, "socPct": 60})
    }
    fn feed_in_blocked(&self) -> bool {
        false
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn push_log(&self, _e: &str, _d: Value, _l: Lv) {}
    fn state_path_for(&self, name: &str) -> Option<PathBuf> {
        Some(self.dir.join(format!("battery_actuator_{name}.json")))
    }
    async fn read(&self, _fc: u8, a: u32, c: u32, _u: Option<u16>) -> JsResult<Vec<u16>> {
        if self.weg.load(SeqCst) {
            return Err(JsError::new("ETIMEDOUT"));
        }
        let m = self.regs.lock().unwrap();
        (0..c).map(|i| m.get(&(a + i)).copied().ok_or_else(|| JsError::new("modbus exception 2"))).collect()
    }
    async fn gate_submit(&self, op: Value, _h: bool) -> JsResult<Value> {
        let a = &op["legacy"]["args"][0];
        let adr = a["address"].as_u64().unwrap() as u32;
        let ws: Vec<u16> = match a.get("values") {
            Some(Value::Array(v)) => v.iter().map(|x| x.as_u64().unwrap() as u16).collect(),
            _ => vec![a["value"].as_u64().unwrap() as u16],
        };
        self.writes.lock().unwrap().push((self.t0.elapsed().as_secs_f64(), adr, ws.clone()));
        if self.weg.load(SeqCst) {
            return Ok(json!({"outcome": "error", "error": "ETIMEDOUT"}));
        }
        for (i, w) in ws.iter().enumerate() {
            self.regs.lock().unwrap().insert(adr + i as u32, *w);
        }
        if self.antwort_weg.load(SeqCst) {
            return Ok(json!({"outcome": "error", "error": "ETIMEDOUT"}));
        }
        Ok(json!({"outcome": "ok", "result": null}))
    }
}

struct Anlage {
    ctx: Ctx,
    dev: Arc<Geraet>,
    host: Arc<BatteryActuatorHost>,
    sup: Supervisor,
}

fn ordner(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dvhub-ruecknahme-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start(dir: &Path, regs: BTreeMap<u32, u16>) -> Anlage {
    let clock = FakeClock::new(NOON);
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(clock.clone()), dvhub_core::Paths::for_tests(dir));
    let dev = Arc::new(Geraet {
        ctx: ctx.clone(),
        t0: Instant::now(),
        regs: Mutex::new(regs),
        writes: Mutex::default(),
        weg: false.into(),
        antwort_weg: false.into(),
        dir: dir.to_path_buf(),
    });
    let host = Arc::new(BatteryActuatorHost::new(dev.clone() as Arc<dyn HostEnv>));
    ctx.ports.battery.install(host.clone());
    let mut sup = Supervisor::new();
    for s in dvhub_kern::services(&ctx) {
        sup.add(s);
    }
    sup.start_all(&ctx).await;
    let sd = ctx.shutdown.clone();
    tokio::spawn(async move {
        while !sd.is_triggered() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            clock.advance(100);
        }
    });
    Anlage { ctx, dev, host, sup }
}

fn goodwe() -> BTreeMap<u32, u16> {
    [(47505, 10), (47511, 1), (47512, 0)].into()
}

/// Anlage, deren Akku DVhub gerade steuert.
async fn gesteuert(name: &str) -> (Anlage, PathBuf) {
    let dir = ordner(name);
    let a = start(&dir, goodwe()).await;
    let r = a.host.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_ne!(*a.dev.regs.lock().unwrap(), goodwe(), "DVhub steuert");
    a.dev.writes.lock().unwrap().clear();
    (a, dir)
}

async fn befehl(ctx: &Ctx, name: &str) -> Value {
    let cmd = Command::new(name, json!({"body": {}, "actor": {}}), CommandOrigin::Internal("test"));
    ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await.expect("Antwort")["body"].clone()
}
fn stand(ctx: &Ctx) -> Value {
    ctx.state.get(Slice::EmergencyStop)["release"].clone()
}
fn hinweis(ctx: &Ctx) -> bool {
    ctx.state.warnings_json().to_string().contains("nicht zurückgesetzt")
}
async fn warte(s: u64) {
    tokio::time::sleep(Duration::from_secs(s)).await;
}
/// Die Antwort wartet nicht auf die Platte: vor einem nachgestellten Absturz warten, bis der offene Stand geschrieben ist (echte Zeit).
fn gespeichert(dir: &Path) {
    for _ in 0..500 {
        if std::fs::read_to_string(dir.join("control_state.json")).is_ok_and(|t| t.contains("releaseOpen")) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("offener Stand nicht gespeichert");
}
/// Nur der Abschaltbefehl des Treibers.
fn nur_abschalten(a: &Anlage) {
    for w in a.dev.writes.lock().unwrap().iter() {
        assert_eq!((w.1, &w.2), (47511, &vec![1, 0]), "etwas anderes als der Abschaltbefehl");
    }
}

#[tokio::test(start_paused = true)]
async fn gelingt_sofort_genau_ein_write() {
    let (mut a, _d) = gesteuert("sofort").await;
    let r = befehl(&a.ctx, "emergency_stop").await;
    assert_eq!((r["ok"].clone(), r["devices"]["batteryActuators"]["ok"].clone()), (json!(true), json!(true)), "{r}");
    warte(600).await;
    assert_eq!(a.dev.writes.lock().unwrap().len(), 1, "genau eine Rücknahme");
    nur_abschalten(&a);
    assert_eq!(
        stand(&a.ctx),
        json!({"open": false, "devices": [{"device": "goodwe-et", "label": "Akku (goodwe-et)", "kind": "Akku", "state": "released"}]})
    );
    assert!(!hinweis(&a.ctx));
    a.sup.shutdown(&a.ctx).await;
    assert_eq!(a.dev.writes.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn scheitert_einmal_dann_zurueckgesetzt() {
    let (mut a, _d) = gesteuert("einmal").await;
    a.dev.weg.store(true, SeqCst);
    let r = befehl(&a.ctx, "emergency_stop").await;
    assert_eq!(r["releasePending"], true, "{r}");
    let s = stand(&a.ctx);
    assert_eq!(
        (s["open"].clone(), s["devices"][0]["device"].clone(), s["devices"][0]["state"].clone()),
        (json!(true), json!("goodwe-et"), json!("retrying")),
        "{s}"
    );
    assert!(hinweis(&a.ctx));
    a.dev.weg.store(false, SeqCst);
    warte(6).await;
    assert_eq!(*a.dev.regs.lock().unwrap(), goodwe(), "Gerät wieder im Eigenbetrieb");
    assert_eq!(
        stand(&a.ctx),
        json!({"open": false, "devices": [{"device": "goodwe-et", "label": "Akku (goodwe-et)", "kind": "Akku", "state": "released"}]})
    );
    assert!(!hinweis(&a.ctx));
    let n = a.dev.writes.lock().unwrap().len();
    warte(600).await;
    assert_eq!(a.dev.writes.lock().unwrap().len(), n, "danach still");
    nur_abschalten(&a);
    a.sup.shutdown(&a.ctx).await;
    assert_eq!(a.dev.writes.lock().unwrap().len(), n);
}

/// Unklare Antwort: der Write kam an, die Antwort nicht. Die Wiederholung liest zuerst und schreibt nicht noch einmal.
#[tokio::test(start_paused = true)]
async fn unklare_antwort_wird_zurueckgelesen() {
    let (mut a, _d) = gesteuert("unklar").await;
    a.dev.antwort_weg.store(true, SeqCst);
    befehl(&a.ctx, "emergency_stop").await;
    a.dev.antwort_weg.store(false, SeqCst);
    warte(200).await;
    assert_eq!(a.dev.writes.lock().unwrap().len(), 1, "kein zweiter Write");
    assert_eq!(stand(&a.ctx)["open"], false, "{}", stand(&a.ctx));
    a.sup.shutdown(&a.ctx).await;
}

#[tokio::test(start_paused = true)]
async fn scheitert_dauerhaft_begrenzt_und_neuer_druck_beginnt_neu() {
    let (mut a, _d) = gesteuert("dauer").await;
    // Lesen geht, der Write scheitert: jeder Versuch ist am Draht sichtbar.
    a.dev.antwort_weg.store(false, SeqCst);
    let kaputt = a.dev.clone();
    kaputt.weg.store(true, SeqCst);
    let t0 = a.dev.t0.elapsed().as_secs_f64();
    befehl(&a.ctx, "emergency_stop").await;
    for (nach, versuche) in [(5, 2), (15, 3), (35, 4), (70, 5), (120, 6)] {
        let jetzt = a.dev.t0.elapsed().as_secs_f64() - t0;
        tokio::time::sleep(Duration::from_secs_f64((f64::from(nach) + 1.0 - jetzt).max(0.0))).await;
        assert_eq!(stand(&a.ctx)["devices"][0]["attempts"], versuche, "nach {nach} s: {}", stand(&a.ctx));
    }
    let s = stand(&a.ctx);
    assert_eq!((s["open"].clone(), s["devices"][0]["state"].clone()), (json!(true), json!("failed")), "{s}");
    assert!(s["devices"][0]["error"].as_str().is_some_and(|e| !e.is_empty()));
    warte(3600).await;
    assert_eq!(stand(&a.ctx)["devices"][0]["attempts"], 6, "begrenzt");
    assert!(hinweis(&a.ctx), "die Anzeige bleibt");
    nur_abschalten(&a);
    // Erneuter Druck: sofort ein Versuch, danach wieder bis zu fünf.
    a.dev.weg.store(false, SeqCst);
    let r = befehl(&a.ctx, "emergency_stop").await;
    assert_eq!(r["alreadyStopped"], true, "{r}");
    assert_eq!(*a.dev.regs.lock().unwrap(), goodwe());
    assert_eq!(stand(&a.ctx)["open"], false);
    assert!(!hinweis(&a.ctx));
    a.sup.shutdown(&a.ctx).await;
}

#[tokio::test(start_paused = true)]
async fn aufheben_beendet_die_wiederholung() {
    let (mut a, _d) = gesteuert("aufheben").await;
    a.dev.weg.store(true, SeqCst);
    befehl(&a.ctx, "emergency_stop").await;
    warte(7).await;
    let r = befehl(&a.ctx, "emergency_resume").await;
    assert_eq!(r["resumed"], true, "{r}");
    assert_eq!(stand(&a.ctx), json!({"open": false, "devices": []}));
    assert!(!hinweis(&a.ctx));
    a.sup.shutdown(&a.ctx).await;
}

/// Neustart im Not-Halt: DVhub schreibt nichts von selbst, die Anzeige bleibt; ein neuer Druck setzt zurück.
#[tokio::test(start_paused = true)]
async fn neustart_im_not_halt_zeigt_das_offene_geraet() {
    let (a, dir) = gesteuert("neustart").await;
    a.dev.weg.store(true, SeqCst);
    befehl(&a.ctx, "emergency_stop").await;
    gespeichert(&dir);
    a.ctx.shutdown.trigger();
    let regs = a.dev.regs.lock().unwrap().clone();
    drop(a);
    let mut b = start(&dir, regs).await;
    assert!(b.ctx.gate.is_halted());
    warte(300).await;
    assert_eq!(b.dev.writes.lock().unwrap().len(), 0, "von selbst kein Write");
    let s = stand(&b.ctx);
    assert_eq!(
        (s["open"].clone(), s["devices"][0]["device"].clone(), s["devices"][0]["state"].clone()),
        (json!(true), json!("goodwe-et"), json!("failed")),
        "{s}"
    );
    assert!(hinweis(&b.ctx));
    befehl(&b.ctx, "emergency_stop").await;
    assert_eq!(*b.dev.regs.lock().unwrap(), goodwe());
    assert_eq!(b.dev.writes.lock().unwrap().len(), 1);
    assert_eq!(stand(&b.ctx)["open"], false);
    b.sup.shutdown(&b.ctx).await;
}

/// Am Gerät von Hand Eingestelltes bleibt unberührt – auch wenn die Verbindung beim Druck fehlte.
#[tokio::test(start_paused = true)]
async fn von_hand_gestartetes_bleibt_unberuehrt() {
    let dir = ordner("hand");
    let hand: BTreeMap<u32, u16> = [(47511, 2), (47512, 3000)].into();
    let mut a = start(&dir, hand.clone()).await;
    let r = befehl(&a.ctx, "emergency_stop").await;
    assert_eq!(r["ok"], true);
    warte(300).await;
    assert_eq!((a.dev.writes.lock().unwrap().len(), a.dev.regs.lock().unwrap().clone()), (0, hand));
    assert_eq!(stand(&a.ctx)["open"], false);
    a.sup.shutdown(&a.ctx).await;
    // DVhub steuerte, dann stellt jemand am Gerät um, während die Verbindung weg ist.
    let (mut a, _d) = gesteuert("hand2").await;
    a.dev.weg.store(true, SeqCst);
    befehl(&a.ctx, "emergency_stop").await;
    let hand: BTreeMap<u32, u16> = [(47511, 4), (47512, 1234)].into();
    *a.dev.regs.lock().unwrap() = hand.clone();
    a.dev.writes.lock().unwrap().clear();
    a.dev.weg.store(false, SeqCst);
    warte(300).await;
    assert_eq!((a.dev.writes.lock().unwrap().len(), a.dev.regs.lock().unwrap().clone()), (0, hand));
    assert_eq!(stand(&a.ctx)["open"], false);
    a.sup.shutdown(&a.ctx).await;
}
