//! Zustand der Rücknahmen beim Not-Halt: Aufheben während langer Wiederholungen, Absturz und Neustart, PV-Abregelung, laufende
//! Schrittfolgen, Speichern neben der Antwort. `g1`–`g5` aus der Gegenprüfung vom 22.12.2026.
#![allow(clippy::unwrap_used, dead_code)]

use async_trait::async_trait;
use dvhub_core::bus::{Command, CommandError, CommandOrigin, CommandReply};
use dvhub_core::ports::actuators::{ActuatorApply, ActuatorStatus, ApplyOptions, BatteryActuator, BatteryTarget, Revoke};
use dvhub_core::service::Supervisor;
use dvhub_core::{Ctx, Slice};
use dvhub_gate::{ReadBack, Sink, SinkError, WireOp};
use dvhub_record::write::EngValue;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const NOON: i64 = 1_796_727_600_000;
/// So schnell muss die Sperre stehen (virtuelle Zeit; der Bus wartet davor auf nichts).
const SOFORT: Duration = Duration::from_millis(20);

/// Gerät am echten Tor: `ms` je Write; `stumm` = Zeitüberschreitung.
struct Geraet {
    ms: AtomicU64,
    stumm: AtomicBool,
    kaputt: Mutex<Vec<String>>,
    generation: AtomicU64,
    log: Mutex<Vec<(String, f64)>>,
}
impl Sink for Geraet {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        if op.generation.is_some_and(|g| g != self.generation.load(SeqCst)) {
            return Err(SinkError::NotSent("verworfen (Sperrmarke)".into()));
        }
        let v = if let EngValue::Number(x) = op.value { x } else { f64::NAN };
        self.log.lock().expect("Sperre").push((op.point.clone(), v));
        tokio::time::sleep(Duration::from_millis(self.ms.load(SeqCst))).await;
        if self.stumm.load(SeqCst) || self.kaputt.lock().unwrap().contains(&op.point) {
            Err(SinkError::Unknown("modbus timeout".into()))
        } else {
            Ok(())
        }
    }
    async fn read_back(&self, _d: &str, _p: &str) -> ReadBack {
        ReadBack::Unsupported
    }
    fn fence(&self) {
        self.generation.fetch_add(1, SeqCst);
    }
    fn generation(&self) -> Option<u64> {
        Some(self.generation.load(SeqCst))
    }
    fn legacy_offered(&self, _s: &str, _f: dvhub_gate::LegacyFn) -> bool {
        true
    }
}
impl Geraet {
    fn writes(&self) -> Vec<(String, f64)> {
        self.log.lock().expect("Sperre").clone()
    }
}
struct Still;
impl dvhub_gate::EventOut for Still {
    fn emit(&self, _e: &dvhub_record::write::WriteEvent) {}
}

fn cfg() -> Value {
    json!({
        "victron": {"transport": "modbus", "host": "127.0.0.1", "port": 1, "unitId": 100},
        "controlWrite": {"gridSetpointW": {"enabled": true, "fc": 16, "address": 2716, "writeType": "int32", "signed": true,
            "host": "127.0.0.1", "port": 1, "unitId": 100}},
        "schedule": {"rules": [], "evaluateMs": 5000, "controlKeepaliveMs": 5000, "defaultGridSetpointW": -40},
        "optimizer": {"allowGridCharge": true, "allowGridDischarge": true},
        "dvControl": {"enabled": false}
    })
}

struct Anlage {
    ctx: Ctx,
    dev: Arc<Geraet>,
    sup: Supervisor,
}

fn ordner(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dvhub-vorrang-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    dir
}

/// Echtes Tor, echter Ablauf der Dienste; im bestehenden Ordner = Neustart.
async fn start(dir: &Path, ms: u64, akku: Option<Arc<dyn BatteryActuator>>) -> Anlage {
    start_mit(cfg(), dir, ms, akku).await
}
async fn start_mit(cfg: Value, dir: &Path, ms: u64, akku: Option<Arc<dyn BatteryActuator>>) -> Anlage {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg.clone();
    let clock = FakeClock::new(NOON);
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::Paths::for_tests(dir));
    let dev =
        Arc::new(Geraet { ms: ms.into(), stumm: (ms > 0).into(), kaputt: Mutex::default(), generation: 0.into(), log: Mutex::default() });
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::BatteryGrid, dvhub_gate::TargetClass::DvCurtail].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let pol = dvhub_gate::Policies::from_config(&dvhub_config::EffectiveConfig::new(cfg)).expect("Richtlinien");
    ctx.gate = Arc::new(dvhub_gate::Gate::new(dev.clone(), clock.clone(), Arc::new(Still), settings, pol));
    ctx.state.writer(Slice::Victron).expect("Scheibe").set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON + 86_400_000}}));
    if let Some(a) = akku {
        ctx.ports.battery.install(a);
    }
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
    Anlage { ctx, dev, sup }
}

fn rufe(ctx: &Ctx, name: &str, body: Value) -> tokio::task::JoinHandle<CommandReply> {
    let (c, name) = (ctx.clone(), name.to_string());
    tokio::spawn(async move {
        let cmd = Command::new(name, json!({"body": body, "actor": {}}), CommandOrigin::Internal("test"));
        c.bus.call("scheduler", cmd, Duration::from_secs(30)).await
    })
}
fn hand(ctx: &Ctx, v: i64) -> tokio::task::JoinHandle<CommandReply> {
    rufe(ctx, "control_write", json!({"target": "gridSetpointW", "value": v}))
}
async fn schlafe(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}
/// Zeit bis das Tor zu ist, höchstens 120 s.
async fn bis_zu(ctx: &Ctx) -> Duration {
    let t = Instant::now();
    while !ctx.gate.is_halted() && t.elapsed() < Duration::from_secs(120) {
        schlafe(1).await;
    }
    t.elapsed()
}
fn gespeichert(dir: &Path) -> Value {
    std::fs::read_to_string(dir.join("control_state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

/// Akku, dessen Rücknahme so viele Sekunden dauert.
struct Langsam(u64);
#[async_trait]
impl BatteryActuator for Langsam {
    fn supports(&self, _n: &str) -> bool {
        false
    }
    fn accept_seq(&self, _n: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply::default()
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {}
    async fn release_all(&self, _r: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        tokio::time::sleep(Duration::from_secs(self.0)).await;
        Vec::new()
    }
}

/// Register 2716 am Gerät: zuletzt geschriebener Wert, außer `hand` hat ihn überschrieben. `lesbar` = false: stumm.
struct Register {
    dev: Arc<Geraet>,
    hand: Mutex<Option<f64>>,
    lesbar: AtomicBool,
}
#[async_trait]
impl dvhub_core::ports::RegisterRead for Register {
    async fn read(&self, r: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        if !self.lesbar.load(SeqCst) || r.address != 2716 {
            return Err(dvhub_core::PortError::Timeout);
        }
        let v = self.hand.lock().unwrap().unwrap_or_else(|| self.dev.writes().last().map_or(0.0, |w| w.1)) as i32;
        Ok(vec![(v >> 16) as u16, v as u16])
    }
}
fn register(a: &Anlage) -> Arc<Register> {
    let r = Arc::new(Register { dev: a.dev.clone(), hand: Mutex::default(), lesbar: true.into() });
    a.ctx.ports.register_read.install(r.clone());
    r
}

fn es(a: &Anlage) -> Value {
    a.ctx.state.get(Slice::EmergencyStop).as_ref().clone()
}
fn ev(a: &Anlage, teil: &str) -> Vec<String> {
    a.ctx.events.recent(1000).into_iter().filter(|e| e.event.contains(teil)).map(|e| format!("{} {}", e.event, e.details)).collect()
}

/// Rücknahme scheitert sofort, jede Wiederholung dauert `0` Sekunden und scheitert.
struct Zaeh(u64, AtomicU64);
#[async_trait]
impl BatteryActuator for Zaeh {
    fn supports(&self, _n: &str) -> bool {
        false
    }
    fn accept_seq(&self, _n: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply::default()
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {}
    async fn release_all(&self, _r: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        vec![("batteryActuators".into(), json!({"ok": false, "actuators": {"x": {"ok": false, "error": "timeout"}}}))]
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        self.1.fetch_add(1, SeqCst);
        tokio::time::sleep(Duration::from_secs(self.0)).await;
        self.emergency_stop().await
    }
}

/// G1: Freigabe während einer langen Wiederholung; der Aufrufer bekommt „antwortet nicht“, wirkt sie trotzdem?
#[tokio::test(start_paused = true)]
async fn g1_freigabe_waehrend_langer_wiederholung() {
    let akku = Arc::new(Zaeh(40, 0.into()));
    let a = start(&ordner("g1"), 0, Some(akku.clone())).await;
    let _ = rufe(&a.ctx, "emergency_stop", json!({})).await;
    schlafe(6_000).await;
    assert_eq!(akku.1.load(SeqCst), 1, "Vorbedingung: Wiederholung läuft");
    let f = rufe(&a.ctx, "emergency_resume", json!({})).await.unwrap();
    println!("G1 Antwort an den Aufrufer: {f:?}; halt={}", a.ctx.gate.is_halted());
    schlafe(60_000).await;
    if matches!(f, Err(CommandError::Timeout(_))) {
        assert!(a.ctx.gate.is_halted(), "G1: Freigabe wirkte nach der Fehlermeldung");
    }
}

async fn halt(a: &Anlage) -> Value {
    rufe(&a.ctx, "emergency_stop", json!({})).await.unwrap().unwrap()["body"].clone()
}
fn cfg_dv(dc: Value) -> Value {
    let mut c = cfg();
    c["manufacturer"] = json!("victron");
    c["controlWrite"]["a"] = json!({"enabled": true, "fc": 6, "address": 3001});
    c["controlWrite"]["b"] = json!({"enabled": true, "fc": 6, "address": 3002});
    c["controlWrite"]["c"] = json!({"enabled": true, "fc": 6, "address": 3003});
    c["controlWrite"]["feedExcessDcPv"] = json!({"enabled": true, "address": 2707, "fc": 6});
    c["dvControl"] = json!({"enabled": true, "feedExcessDcPv": dc});
    c
}
async fn gesperrt(a: &Anlage) {
    let bis = a.ctx.clock.now_ms() + 3_600_000;
    let cmd = Command::new("dv_forced_off", json!({"reason": "test", "until": bis}), CommandOrigin::Internal("test"));
    a.ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await.expect("DV-Vorgabe");
}

/// G4: PV-Sperre (2707) steht, die Rücknahme im Not-Halt scheitert einmal.
#[tokio::test(start_paused = true)]
async fn g4_dv_sperre_ruecknahme_scheitert() {
    let a = start_mit(cfg_dv(json!({"enabled": true, "address": 2707, "fc": 6})), &ordner("g4"), 0, None).await;
    register(&a);
    schlafe(3_000).await;
    gesperrt(&a).await;
    schlafe(10_000).await;
    assert_eq!(a.dev.writes().iter().rev().find(|w| w.0 == "feedExcessDcPv").map(|w| w.1), Some(0.0), "Vorbedingung: PV gesperrt");
    a.dev.kaputt.lock().unwrap().push("feedExcessDcPv".into());
    let n = a.dev.writes().len();
    rufe(&a.ctx, "emergency_stop", json!({})).await.unwrap().unwrap();
    schlafe(20_000).await;
    a.dev.kaputt.lock().unwrap().clear();
    schlafe(300_000).await;
    let v = a.dev.writes()[n..].iter().filter(|w| w.0 == "feedExcessDcPv").count();
    assert!(v > 1 || es(&a)["release"]["open"] == true, "G4: PV-Sperre steht noch, {v} Versuch(e), Anzeige nicht offen");
}

/// G5: Druck mitten in einer dreischrittigen Sperr-Sequenz (je Write 2 s).
#[tokio::test(start_paused = true)]
async fn g5_laufende_sequenz() {
    let sq = json!({"enabled": true, "sequence": {
        "0": [{"point": "a", "value": 1}, {"point": "b", "value": 2}, {"point": "c", "value": 3}],
        "1": [{"point": "a", "value": 0}, {"point": "b", "value": 0}, {"point": "c", "value": 0}]}});
    let a = start_mit(cfg_dv(sq), &ordner("g5"), 0, None).await;
    schlafe(3_000).await;
    a.dev.ms.store(2_000, SeqCst);
    let c = a.ctx.clone();
    tokio::spawn(async move {
        let cmd = Command::new("dv_forced_off", json!({"reason": "test", "until": NOON + 3_600_000}), CommandOrigin::Internal("test"));
        c.bus.call("scheduler", cmd, Duration::from_secs(30)).await
    });
    for _ in 0..30_000 {
        if a.dev.writes().iter().any(|w| w.0 == "a") {
            break;
        }
        schlafe(1).await;
    }
    let n = a.dev.writes().len();
    assert_eq!(a.dev.writes().last().map(|w| w.0.clone()), Some("a".into()), "Vorbedingung: erster Schritt läuft");
    schlafe(500).await;
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    let zu = bis_zu(&a.ctx).await;
    schlafe(60_000).await;
    println!("G5 Tor zu nach {zu:?}; Writes nach dem Druck: {:?}\nG5 {}", &a.dev.writes()[n..], es(&a));
    let sperr: Vec<_> = a.dev.writes()[n..].iter().filter(|w| w.1 == 2.0 || w.1 == 3.0).cloned().collect();
    assert!(sperr.is_empty(), "G5: nach dem Druck neue Sperr-Schritte: {sperr:?}");
}

/// Akku-Rahmen, der nichts besitzt (Victron-Anlage: Sungrow-EMS untätig, kein Hersteller-Treiber).
struct Leer;
#[async_trait]
impl BatteryActuator for Leer {
    fn supports(&self, _n: &str) -> bool {
        false
    }
    fn accept_seq(&self, _n: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply::default()
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {}
    async fn release_all(&self, _r: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        self.emergency_stop_retry().await
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        vec![
            ("batteryEms".into(), json!({"ok": true, "idle": true})),
            ("batteryActuators".into(), json!({"ok": true, "skipped": true, "reason": "none"})),
        ]
    }
}
/// G2b: wie G2, aber mit eingesetztem Akku-Rahmen wie im Betrieb.
#[tokio::test(start_paused = true)]
async fn g2b_absturz_mit_akku_rahmen() {
    let dir = ordner("g2b");
    let a = start(&dir, 0, Some(Arc::new(Leer))).await;
    register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    a.dev.ms.store(20_000, SeqCst);
    let _w = hand(&a.ctx, -2500);
    schlafe(50).await;
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(20).await;
    a.ctx.shutdown.trigger();
    let b = start(&dir, 0, Some(Arc::new(Leer))).await;
    let r = register(&b);
    *r.hand.lock().unwrap() = Some(-2500.0);
    schlafe(300_000).await;
    // Der Mensch drückt noch einmal, wie es die Anzeige verlangt.
    rufe(&b.ctx, "emergency_stop", json!({})).await.unwrap().unwrap();
    schlafe(300_000).await;
    let rel = es(&b)["release"].clone();
    assert!(rel["open"] == true || !b.dev.writes().is_empty(), "G2b: eigener Sollwert steht noch, Anzeige: {rel}");
}

/// G2c: Rücknahme des Netz-Sollwerts scheitert, Neustart, Gerät wieder da, erneuter Druck.
#[tokio::test(start_paused = true)]
async fn g2c_offener_sollwert_nach_neustart_und_neuem_druck() {
    let dir = ordner("g2c");
    let a = start(&dir, 0, Some(Arc::new(Leer))).await;
    let r = register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    r.lesbar.store(false, SeqCst);
    halt(&a).await;
    schlafe(200_000).await;
    a.ctx.shutdown.trigger();
    let b = start(&dir, 0, Some(Arc::new(Leer))).await;
    let r = register(&b);
    *r.hand.lock().unwrap() = Some(-2000.0);
    halt(&b).await;
    schlafe(300_000).await;
    assert_eq!(b.dev.writes(), [("gridSetpointW".to_string(), 0.0)], "G2c: der erneute Druck setzt nicht zurück");
}

fn ruecknahme(a: &Anlage) -> Value {
    es(a)["release"].clone()
}
fn geraet(a: &Anlage, label: &str) -> Value {
    let r = ruecknahme(a);
    r["devices"].as_array().unwrap().iter().find(|d| d["label"].as_str().unwrap().contains(label)).cloned().unwrap_or(Value::Null)
}
/// 2707 am Gerät (`Some` = lesbar), sonst wie [`Register`].
struct Pv(Mutex<Option<u16>>);
#[async_trait]
impl dvhub_core::ports::RegisterRead for Pv {
    async fn read(&self, r: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        match *self.0.lock().unwrap() {
            Some(v) if r.address == 2707 => Ok(vec![v]),
            Some(_) if r.address == 2716 => Ok(vec![0, 0]),
            _ => Err(dvhub_core::PortError::Timeout),
        }
    }
}
async fn pv_gesperrt(name: &str) -> (PathBuf, Anlage) {
    let dir = ordner(name);
    let a = start_mit(cfg_dv(json!({"enabled": true, "address": 2707, "fc": 6})), &dir, 0, None).await;
    register(&a);
    schlafe(3_000).await;
    gesperrt(&a).await;
    schlafe(10_000).await;
    assert_eq!(pv(&a).last(), Some(&0.0), "Vorbedingung: PV gesperrt");
    (dir, a)
}
fn pv(a: &Anlage) -> Vec<f64> {
    a.dev.writes().iter().filter(|w| w.0 == "feedExcessDcPv").map(|w| w.1).collect()
}

/// PV-Freigabe scheitert dauerhaft: ein Versuch und fünf Wiederholungen, danach deutlich offen; erneuter Druck beginnt neu.
#[tokio::test(start_paused = true)]
async fn pv_sperre_wird_begrenzt_wiederholt_und_bleibt_sichtbar() {
    let (_dir, a) = pv_gesperrt("pv-dauer").await;
    a.dev.kaputt.lock().unwrap().push("feedExcessDcPv".into());
    let n = pv(&a).len();
    halt(&a).await;
    schlafe(400_000).await;
    let g = geraet(&a, "PV-Abregelung");
    assert_eq!((pv(&a).len() - n, g["state"].clone(), g["attempts"].clone()), (6, json!("failed"), json!(6)), "{g}");
    assert!(a.ctx.state.warnings_json().to_string().contains("PV-Abregelung nicht zurückgesetzt"));
    a.dev.kaputt.lock().unwrap().clear();
    let r = halt(&a).await;
    assert_eq!((r["release"]["open"].clone(), pv(&a).last().copied()), (json!(false), Some(1.0)), "{r}");
    let n = pv(&a).len();
    schlafe(300_000).await;
    assert_eq!(pv(&a).len(), n, "nach dem Erfolg kein weiterer Write");
}

/// PV-Freigabe gelingt: genau ein Write, nichts offen.
#[tokio::test(start_paused = true)]
async fn pv_sperre_geht_genau_einmal_auf() {
    let (_dir, a) = pv_gesperrt("pv-einmal").await;
    let n = pv(&a).len();
    halt(&a).await;
    schlafe(300_000).await;
    assert_eq!((pv(&a)[n..].to_vec(), ruecknahme(&a)["open"].clone()), (vec![1.0], json!(false)));
}

/// Offene PV-Abregelung nach einem Neustart: kein Write von selbst; erneuter Druck nur, wenn 2707 noch auf 0 steht.
#[tokio::test(start_paused = true)]
async fn offene_pv_sperre_uebersteht_den_neustart() {
    for (steht, writes) in [(0u16, vec![1.0]), (1, vec![])] {
        let (dir, a) = pv_gesperrt(&format!("pv-neustart{steht}")).await;
        a.dev.kaputt.lock().unwrap().push("feedExcessDcPv".into());
        halt(&a).await;
        schlafe(200_000).await;
        a.ctx.shutdown.trigger();
        let b = start_mit(cfg_dv(json!({"enabled": true, "address": 2707, "fc": 6})), &dir, 0, None).await;
        b.ctx.ports.register_read.install(Arc::new(Pv(Mutex::new(Some(steht)))));
        schlafe(300_000).await;
        assert_eq!((b.dev.writes(), geraet(&b, "PV-Abregelung")["state"].clone()), (vec![], json!("failed")), "nichts von selbst");
        halt(&b).await;
        schlafe(300_000).await;
        assert_eq!((pv(&b), ruecknahme(&b)["open"].clone()), (writes, json!(false)), "2707 = {steht}");
    }
}

/// Nach dem Neustart steht am Gerät ein fremder Netz-Sollwert: kein Write, nicht mehr offen, aber auch nicht „zurückgesetzt“.
#[tokio::test(start_paused = true)]
async fn fremder_sollwert_nach_neustart_bleibt() {
    let dir = ordner("fremd-neustart");
    let a = start(&dir, 0, Some(Arc::new(Leer))).await;
    let r = register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    r.lesbar.store(false, SeqCst);
    halt(&a).await;
    schlafe(200_000).await;
    a.ctx.shutdown.trigger();
    let b = start(&dir, 0, Some(Arc::new(Leer))).await;
    *register(&b).hand.lock().unwrap() = Some(-700.0);
    halt(&b).await;
    schlafe(300_000).await;
    assert_eq!((b.dev.writes(), ruecknahme(&b)["open"].clone(), geraet(&b, "Netz-Sollwert")), (vec![], json!(false), Value::Null));
}

/// Akku-Treiber: erst „unbestätigt“, nach dem Neustart weiß er nichts mehr (`not_owned`).
struct Vergesslich(Value);
#[async_trait]
impl BatteryActuator for Vergesslich {
    fn supports(&self, _n: &str) -> bool {
        false
    }
    fn accept_seq(&self, _n: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply::default()
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {}
    async fn release_all(&self, _r: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        self.emergency_stop_retry().await
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        vec![("batteryActuators".into(), json!({"ok": true, "actuators": {"sma-speedwire": self.0}}))]
    }
}
#[tokio::test(start_paused = true)]
async fn unbestaetigt_uebersteht_den_neustart_und_gilt_nie_als_zurueckgesetzt() {
    let dir = ordner("vergesslich");
    let a = start(&dir, 0, Some(Arc::new(Vergesslich(json!({"ok": true, "release": "unconfirmed"}))))).await;
    halt(&a).await;
    schlafe(200_000).await;
    a.ctx.shutdown.trigger();
    let b = start(&dir, 0, Some(Arc::new(Vergesslich(json!({"ok": true, "skipped": true, "reason": "not_owned"}))))).await;
    assert!(geraet(&b, "sma-speedwire")["error"].as_str().unwrap().contains("noch nicht bestätigt"), "{}", ruecknahme(&b));
    let r = halt(&b).await;
    let g = geraet(&b, "sma-speedwire");
    assert_eq!((g["state"].clone(), r["neutralize"]["ok"].clone()), (json!("failed"), json!(false)), "{g}");
    assert!(g["error"].as_str().unwrap().contains("Neustart"), "{g}");
}

/// Gerät mit nur `emergency_stop`/`_retry`: `n` Fehlschläge, dann Erfolg.
struct Zaehl(AtomicU64, u64);
impl Zaehl {
    fn neu(n: u64) -> Arc<Self> {
        Arc::new(Self(0.into(), n))
    }
    fn einmal(&self) -> Value {
        if self.0.fetch_add(1, SeqCst) < self.1 { json!({"ok": false, "error": "timeout"}) } else { json!({"ok": true, "released": 1}) }
    }
}
#[async_trait]
impl dvhub_core::ports::HeaterHalt for Zaehl {
    async fn emergency_stop(&self) -> Value {
        self.einmal()
    }
    async fn emergency_stop_retry(&self) -> Value {
        self.einmal()
    }
}
#[async_trait]
impl dvhub_core::ports::DeviceBridgeView for Zaehl {
    async fn emergency_stop(&self) -> Value {
        self.einmal()
    }
    async fn emergency_stop_retry(&self) -> Value {
        self.einmal()
    }
}
#[async_trait]
impl dvhub_core::ports::EebusPort for Zaehl {
    fn limits(&self) -> dvhub_core::ports::EebusLimits {
        Default::default()
    }
    fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _s: &str, _w: Option<f64>) -> Result<(), dvhub_core::PortError> {
        Ok(())
    }
    async fn emergency_stop(&self) -> Value {
        self.einmal()
    }
    async fn emergency_stop_retry(&self) -> Value {
        self.einmal()
    }
}
#[async_trait]
impl dvhub_core::ports::EvccBridgePort for Zaehl {
    async fn emergency_stop(&self) -> Value {
        self.einmal()
    }
    async fn emergency_stop_retry(&self) -> Value {
        self.einmal()
    }
}
#[async_trait]
impl dvhub_core::ports::GridHalt for Zaehl {
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        vec![("gx2".into(), self.einmal())]
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        vec![("gx2".into(), self.einmal())]
    }
}

/// Eine Regel für alle: jedes Gerät bekommt fünf Wiederholungen und steht so lange als offen da; nach Erfolg kommt keine mehr.
#[tokio::test(start_paused = true)]
async fn alle_geraete_werden_gleich_oft_wiederholt() {
    for (scheitert, versuche, offen) in [(99, 6, true), (2, 3, false), (0, 1, false)] {
        let a = start(&ordner(&format!("alle{scheitert}")), 0, None).await;
        register(&a);
        let (h, d, e, w, g) =
            (Zaehl::neu(scheitert), Zaehl::neu(scheitert), Zaehl::neu(scheitert), Zaehl::neu(scheitert), Zaehl::neu(scheitert));
        a.ctx.ports.heater_halt.install(h.clone());
        a.ctx.ports.device_bridge.install(d.clone());
        a.ctx.ports.eebus.install(e.clone());
        a.ctx.ports.evcc_bridge.install(w.clone());
        a.ctx.ports.grid_halt.install(g.clone());
        halt(&a).await;
        schlafe(400_000).await;
        let n = [&h, &d, &e, &w, &g].map(|x| x.0.load(SeqCst));
        let r = ruecknahme(&a);
        assert_eq!((n, r["open"].clone()), ([versuche; 5], json!(offen)), "{r}");
        let zahl = |s: &str| r["devices"].as_array().unwrap().iter().filter(|x| x["state"] == s).count();
        assert_eq!((zahl("failed"), zahl("retrying")), if offen { (5, 0) } else { (0, 0) }, "{r}");
    }
}

/// Ältere Apps lesen nur `neutralize`: bei offener Wallbox dürfen sie nicht „Erledigt“ zeigen.
#[tokio::test(start_paused = true)]
async fn offene_wallbox_steht_auch_im_alten_feld() {
    let a = start(&ordner("alte-app"), 0, None).await;
    register(&a);
    a.ctx.ports.evcc_bridge.install(Zaehl::neu(99));
    let r = halt(&a).await;
    assert_eq!((r["ok"].clone(), r["neutralize"]["ok"].clone()), (json!(true), json!(false)), "{r}");
    assert!(r["neutralize"]["error"].as_str().unwrap().contains("Wallbox"), "{r}");
}

/// Die Datei lässt sich lange nicht schreiben (Schreibende eines FIFO ohne Leser): Sperre und Antwort kommen trotzdem sofort.
#[tokio::test(flavor = "multi_thread")]
async fn antwort_wartet_nicht_auf_die_platte() {
    let dir = ordner("platte");
    let a = start(&dir, 0, None).await;
    let fifo = dir.join("control_state.json.tmp");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    // Der FIFO bleibt bis unten zu: Wer auf die Platte wartet, wird nie fertig. Die Grenze hängt deshalb nicht an der Rechnerlast.
    let r = tokio::time::timeout(Duration::from_secs(20), halt(&a)).await;
    let halted = a.ctx.gate.is_halted();
    // Beide Enden öffnen, damit jeder Schreibversuch und das Beenden durchkommen (`fsync` auf den FIFO scheitert, er bleibt liegen).
    let mut leser = std::fs::OpenOptions::new().read(true).write(true).open(fifo).unwrap();
    let mut a = a;
    a.sup.shutdown(&a.ctx).await;
    let mut puffer = vec![0; 65536];
    let n = std::io::Read::read(&mut leser, &mut puffer).unwrap();
    let text = String::from_utf8_lossy(&puffer[..n]).into_owned();
    let r = r.expect("Antwort wartet auf die Platte");
    assert!(halted);
    assert_eq!((r["ok"].clone(), r["persisted"].clone()), (json!(true), Value::Null), "{r}");
    assert!(text.contains("\"discretionaryWritesPaused\":true"), "vor dem Ende geschrieben: {text}");
}

/// Beim Beenden ist der Halt auf der Platte.
#[tokio::test(start_paused = true)]
async fn vor_dem_ende_ist_alles_gespeichert() {
    let dir = ordner("ende");
    let mut a = start(&dir, 0, None).await;
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    bis_zu(&a.ctx).await;
    a.sup.shutdown(&a.ctx).await;
    assert_eq!(gespeichert(&dir)["discretionaryWritesPaused"], true);
}

/// Weder Halt noch Aufheben speicherbar: jeder bekommt seinen eigenen Hinweis.
#[tokio::test(start_paused = true)]
async fn hinweis_passt_zu_dem_was_nicht_gespeichert_wurde() {
    let dir = ordner("hinweis");
    let a = start(&dir, 0, None).await;
    std::fs::create_dir(dir.join("control_state.json.tmp")).unwrap();
    let r = halt(&a).await;
    let w = a.ctx.state.warnings_json().to_string();
    assert!(r["persisted"] == false && w.contains("Not-Halt-Zustand nicht gespeichert"), "{r} {w}");
    let r = rufe(&a.ctx, "emergency_resume", json!({})).await.unwrap().unwrap()["body"].clone();
    let w = a.ctx.state.warnings_json().to_string();
    assert!(r["persisted"] == false && w.contains("Aufheben des Not-Halts nicht gespeichert"), "{r} {w}");
}
