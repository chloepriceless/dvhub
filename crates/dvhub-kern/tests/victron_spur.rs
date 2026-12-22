//! Der Not-Halt ändert am Normalbetrieb nichts: Schreibspur eines Victron über 30 Minuten (Handwerte, Zeitplan, DV-Vorgabe mit Ablauf,
//! langsames und kurz ausfallendes GX) gegen den Stand a8d1e900. Aus der Gegenprüfung vom 22.12.2026.
#![allow(clippy::unwrap_used, dead_code, unused_imports)]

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
    generation: AtomicU64,
    log: Mutex<Vec<(String, f64)>>,
    t0: Instant,
    zeit: Mutex<Vec<(u128, String, f64)>>,
}
impl Sink for Geraet {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        if op.generation.is_some_and(|g| g != self.generation.load(SeqCst)) {
            return Err(SinkError::NotSent("verworfen (Sperrmarke)".into()));
        }
        let v = if let EngValue::Number(x) = op.value { x } else { f64::NAN };
        self.zeit.lock().unwrap().push((self.t0.elapsed().as_millis(), op.point.clone(), v));
        self.log.lock().expect("Sperre").push((op.point.clone(), v));
        tokio::time::sleep(Duration::from_millis(self.ms.load(SeqCst))).await;
        if self.stumm.load(SeqCst) { Err(SinkError::Unknown("modbus timeout".into())) } else { Ok(()) }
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
    let dev = Arc::new(Geraet {
        ms: ms.into(),
        stumm: false.into(),
        generation: 0.into(),
        log: Mutex::default(),
        t0: Instant::now(),
        zeit: Mutex::default(),
    });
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

async fn befehl(a: &Anlage, name: &str, args: Value) {
    let cmd = Command::new(name.to_string(), args, CommandOrigin::Internal("test"));
    let _ = a.ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await;
}
/// Normalbetrieb Victron, echte Dienste, 30 min virtuell: Handwerte, Zeitplan, DV-Vorgabe mit Ablauf, langsames und
/// kurz ausfallendes GX Je Write: Zeit, Punkt, Wert.
#[tokio::test(start_paused = true)]
async fn victron_spur() {
    let mut c = cfg();
    c["manufacturer"] = json!("victron");
    c["controlWrite"]["chargeCurrentA"] = json!({"enabled": true, "fc": 6, "address": 2705});
    c["controlWrite"]["minSocPct"] = json!({"enabled": true, "fc": 6, "address": 2901});
    c["controlWrite"]["feedExcessDcPv"] = json!({"enabled": true, "address": 2707, "fc": 6});
    c["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707, "fc": 6}});
    c["schedule"]["rules"] =
        json!([{"id": "r1", "enabled": true, "target": "gridSetpointW", "value": -3000, "start": "12:10", "end": "12:15"}]);
    let mut spur = String::new();
    for ms in [0u64, 60, 700] {
        let a = start_mit(c.clone(), &ordner(&format!("spur{ms}")), ms, None).await;
        schlafe(20_000).await;
        befehl(&a, "control_write", json!({"body": {"target": "gridSetpointW", "value": -1500}, "actor": {}})).await;
        schlafe(61_300).await;
        befehl(&a, "control_write", json!({"body": {"target": "chargeCurrentA", "value": 40}, "actor": {}})).await;
        schlafe(30_000).await;
        befehl(&a, "dv_forced_off", json!({"reason": "test", "until": a.ctx.clock.now_ms() + 47_000})).await;
        schlafe(120_000).await;
        a.dev.stumm.store(true, SeqCst);
        schlafe(25_000).await;
        a.dev.stumm.store(false, SeqCst);
        schlafe(1_500_000).await;
        for (t, p, v) in a.dev.zeit.lock().unwrap().iter() {
            spur.push_str(&format!("{ms} {t} {p} {v}\n"));
        }
        a.ctx.shutdown.trigger();
    }
    for (i, (neu, alt)) in spur.lines().zip(include_str!("data/victron-spur.txt").lines()).enumerate() {
        assert_eq!(neu, alt, "Zeile {}", i + 1);
    }
    assert_eq!(spur, include_str!("data/victron-spur.txt"));
}
