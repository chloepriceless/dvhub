//! Der eine Eintrag je Vorgabe im Not-Halt: Absturz, Neustart, Zahl der Versuche, hängende Platte, Tagesbudget, Aufheben.
//! `n1`–`n9` aus der Nachprüfung vom 22.12.2026.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::bus::{Command, CommandOrigin, CommandReply};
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
    /// Hält die Dienste am Leben.
    _sup: Supervisor,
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
        state_path: dir.join("tor").is_dir().then(|| dir.join("tor/halt.json")),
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
    Anlage { ctx, dev, _sup: sup }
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
/// Die Handvorgabe endet: ab dem nächsten Takt gilt wieder der Netz-Standard.
async fn hand_ende(ctx: &Ctx) {
    let r = rufe(ctx, "control_write", json!({"target": "gridSetpointW", "clear": true})).await.unwrap().unwrap();
    assert_eq!(r["body"]["cleared"], true, "{r}");
}
async fn schlafe(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}
fn gespeichert(dir: &Path) -> Value {
    std::fs::read_to_string(dir.join("control_state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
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

/// Registerbild am Gerät: Adresse → Wörter; gelesen wird, was dort steht.
#[derive(Default)]
struct Bild(Mutex<std::collections::HashMap<u16, Vec<u16>>>);
#[async_trait]
impl dvhub_core::ports::RegisterRead for Bild {
    async fn read(&self, r: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        self.0.lock().unwrap().get(&r.address).cloned().ok_or(dvhub_core::PortError::Timeout)
    }
}
fn bild(a: &Anlage, regs: &[(u16, &[u16])]) -> Arc<Bild> {
    let b = Arc::new(Bild::default());
    for (k, v) in regs {
        b.0.lock().unwrap().insert(*k, v.to_vec());
    }
    a.ctx.ports.register_read.install(b.clone());
    b
}
fn rel(a: &Anlage) -> Value {
    es(a)["release"].clone()
}

struct KeinCapEnv;
impl dvhub_watch::feed_in_cap::FeedInCapEnv for KeinCapEnv {
    fn config(&self) -> Value {
        json!({})
    }
    fn transport_type(&self) -> Option<String> {
        Some("modbus".into())
    }
    fn grid_export_w(&self) -> Option<f64> {
        None
    }
    fn meter(&self) -> dvhub_watch::feed_in_cap::MeterView {
        Default::default()
    }
    fn set_warning(&self, _id: &str, _msg: Option<String>) {}
    fn push_log(&self, _event: &str, _data: Value, _level: Option<&str>) {}
    fn time_de(&self, _wall_ms: f64) -> String {
        String::new()
    }
}
/// Begrenzer am echten Tor; Aufträge laufen wie im Betrieb über den Kern (Port `feed_in_apply` gibt es im Test nicht: Kern aus dem Dienst).
fn begrenzer(a: &Anlage, kern: Arc<dvhub_kern::regeltakt::Kern>) -> Arc<dvhub_watch::feed_in_limit_arbiter::FeedInLimitArbiter> {
    let apply: dvhub_watch::feed_in_limit_arbiter::ApplyLimit = Arc::new(move |w, valid| {
        let k = kern.clone();
        Box::pin(async move { k.apply_dv_feed_in_limit_if(w, valid).await.map_err(|e| dvhub_core::PortError::from(e).into()) })
    });
    let arb = Arc::new(dvhub_watch::feed_in_limit_arbiter::FeedInLimitArbiter::new(apply, None, None));
    let cap = Arc::new(dvhub_watch::feed_in_cap::FeedInCap::new(Arc::new(KeinCapEnv), Some(arb.clone()), Arc::new(FakeClock::new(NOON))));
    a.ctx.ports.feed_in_limit.install(Arc::new(dvhub_watch::betrieb::CapHooks { cap, arbiter: arb.clone() }));
    arb
}

/// N3: DV-Grenze 3000 W auf 2706 steht; Absturz im ersten Durchgang, bevor sie zurückgenommen ist.
#[tokio::test(start_paused = true)]
async fn n3_absturz_vor_ruecknahme_der_einspeisegrenze() {
    let dir = ordner("n3");
    let mut c = cfg();
    c["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "fc": 6, "address": 2706, "scale": 100});
    let a = start_kern(c.clone(), &dir).await;
    bild(&a.0, &[(2706, &[90]), (2716, &[0xffff, 0xffd8])]);
    let arb = begrenzer(&a.0, a.1.clone());
    arb.set("dv", Some(3000.0)).await.expect("DV-Grenze");
    assert!(a.0.dev.writes().contains(&("dvFeedInLimitW".into(), 3000.0)), "Vorbedingung: {:?}", a.0.dev.writes());
    schlafe(6_000).await;
    a.0.dev.ms.store(5_000, SeqCst);
    let _s = {
        let k = a.1.clone();
        tokio::spawn(async move { k.set_emergency_stop(true, &Default::default()).await })
    };
    schlafe(1_000).await;
    let b = start_kern(c, &dir).await;
    bild(&b.0, &[(2706, &[30]), (2716, &[0, 0])]);
    let _arb = begrenzer(&b.0, b.1.clone());
    b.1.set_emergency_stop(true, &Default::default()).await;
    schlafe(300_000).await;
    assert!(
        rel(&b.0)["open"] == true || b.0.dev.writes().iter().any(|w| w.0 == "dvFeedInLimitW"),
        "N3: Grenze 3000 W steht noch am Gerät, nichts offen, nichts geschrieben"
    );
}
/// Kern ohne Supervisor (Zugriff auf `Kern`), Takt von Hand alle 5 s.
async fn start_kern(cfg: Value, dir: &Path) -> (Anlage, Arc<dvhub_kern::regeltakt::Kern>) {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg.clone();
    let clock = FakeClock::new(NOON);
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::Paths::for_tests(dir));
    let dev = Arc::new(Geraet { ms: 0.into(), stumm: false.into(), kaputt: Mutex::default(), generation: 0.into(), log: Mutex::default() });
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
    let kern = dvhub_kern::service::boot(&ctx).await;
    let sd = ctx.shutdown.clone();
    tokio::spawn(async move {
        while !sd.is_triggered() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            clock.advance(100);
        }
    });
    (Anlage { ctx, dev, _sup: Supervisor::new() }, kern)
}

fn pv(a: &Anlage) -> usize {
    a.dev.writes().iter().filter(|w| w.0 == "feedExcessDcPv").count()
}

/// N4: PV-Freigabe scheitert dauerhaft, die Akku-Rücknahme im ersten Durchgang dauert 100 s. Höchstens 6 Versuche.
#[tokio::test(start_paused = true)]
async fn n4_langsamer_akku_vermehrt_die_pv_versuche() {
    struct Lang;
    #[async_trait]
    impl BatteryActuator for Lang {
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
            schlafe(100_000).await;
            vec![("batteryActuators".into(), json!({"ok": true, "released": true}))]
        }
    }
    let a = start_mit(cfg_dv(json!({"enabled": true, "address": 2707, "fc": 6})), &ordner("n4"), 0, Some(Arc::new(Lang))).await;
    register(&a);
    schlafe(3_000).await;
    gesperrt(&a).await;
    schlafe(10_000).await;
    a.dev.kaputt.lock().unwrap().push("feedExcessDcPv".into());
    let n = pv(&a);
    drop(rufe(&a.ctx, "emergency_stop", json!({})));
    schlafe(600_000).await;
    assert!(pv(&a) - n <= 6, "N4: {} Versuche statt höchstens 6", pv(&a) - n);
}

fn folge() -> Value {
    json!({"enabled": true, "sequence": {
        "0": [{"point": "a", "value": 1, "saveBefore": true}, {"point": "b", "value": 2, "saveBefore": true}],
        "1": [{"point": "b", "restore": true}, {"point": "a", "restore": true}]}})
}

/// N1: Absturz mitten in der Freigabe einer gesicherten Schrittfolge (b zurück, a noch gesperrt); erneuter Druck.
#[tokio::test(start_paused = true)]
async fn n1_absturz_mitten_in_der_freigabe() {
    let dir = ordner("n1");
    let a = start_mit(cfg_dv(folge()), &dir, 0, None).await;
    bild(&a, &[(3001, &[7]), (3002, &[8]), (2716, &[0, 0])]);
    schlafe(3_000).await;
    gesperrt(&a).await;
    schlafe(10_000).await;
    a.dev.kaputt.lock().unwrap().push("a".into());
    let _ = halt(&a).await;
    schlafe(200_000).await;
    a.ctx.shutdown.trigger();
    let b = start_mit(cfg_dv(folge()), &dir, 0, None).await;
    bild(&b, &[(3001, &[1]), (3002, &[8]), (2716, &[0, 0])]);
    schlafe(5_000).await;
    halt(&b).await;
    schlafe(300_000).await;
    assert!(b.dev.writes().contains(&("a".into(), 7.0)), "N1: gesicherter Kundenwert von a nicht zurückgestellt");
}

/// N2: Schrittfolge ohne Sicherung (nur feste Werte), offen, Neustart, erneuter Druck: „zurückgesetzt“ nur mit Write.
#[tokio::test(start_paused = true)]
async fn n2_feste_werte_nach_neustart() {
    let sq = json!({"enabled": true, "sequence": {"0": [{"point": "a", "value": 1}], "1": [{"point": "a", "value": 0}]}});
    let dir = ordner("n2");
    let a = start_mit(cfg_dv(sq.clone()), &dir, 0, None).await;
    bild(&a, &[(3001, &[0]), (2716, &[0, 0])]);
    schlafe(3_000).await;
    gesperrt(&a).await;
    schlafe(10_000).await;
    a.dev.kaputt.lock().unwrap().push("a".into());
    halt(&a).await;
    schlafe(200_000).await;
    assert_eq!(rel(&a)["open"], true, "Vorbedingung {}", rel(&a));
    a.ctx.shutdown.trigger();
    let b = start_mit(cfg_dv(sq), &dir, 0, None).await;
    bild(&b, &[(3001, &[1]), (2716, &[0, 0])]);
    schlafe(5_000).await;
    halt(&b).await;
    schlafe(300_000).await;
    assert!(rel(&b)["open"] == true || !b.dev.writes().is_empty(), "N2: als zurückgesetzt gemeldet, kein Write, Gerät noch gesperrt");
}

/// N6: Tagesbudget der Schrittfolgen verbraucht, dann Not-Halt: geht die eigene Sperre trotzdem auf?
#[tokio::test(start_paused = true)]
async fn n6_tagesbudget_verbraucht() {
    let a = start_mit(cfg_dv(folge()), &ordner("n6"), 0, None).await;
    bild(&a, &[(3001, &[7]), (3002, &[8]), (2716, &[0, 0])]);
    schlafe(3_000).await;
    for _ in 0..12 {
        let bis = a.ctx.clock.now_ms() + 20_000;
        let cmd = Command::new("dv_forced_off", json!({"reason": "test", "until": bis}), CommandOrigin::Internal("test"));
        a.ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await.expect("DV");
        schlafe(40_000).await;
    }
    gesperrt(&a).await;
    schlafe(10_000).await;
    let n = a.dev.writes().len();
    halt(&a).await;
    schlafe(300_000).await;
    assert!(a.dev.writes()[n..].contains(&("a".into(), 7.0)), "N6: PV bleibt im Not-Halt gesperrt, weil das Tagesbudget leer ist");
}

/// N5: Absturz im ersten Durchgang, DVhub hat die Wallbox nie gesteuert; erneuter Druck.
#[tokio::test(start_paused = true)]
async fn n5_nie_gesteuerte_wallbox() {
    struct Frei;
    #[async_trait]
    impl dvhub_core::ports::EvccBridgePort for Frei {
        fn available(&self) -> bool {
            true
        }
        async fn emergency_stop(&self) -> Value {
            schlafe(5_000).await;
            json!({"ok": true, "skipped": "not_dvhub_state"})
        }
        async fn emergency_stop_retry(&self) -> Value {
            json!({"ok": true, "skipped": "not_dvhub_state"})
        }
    }
    let dir = ordner("n5");
    let a = start(&dir, 0, None).await;
    a.ctx.ports.evcc_bridge.install(Arc::new(Frei));
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(1_000).await;
    a.ctx.shutdown.trigger();
    let b = start(&dir, 0, None).await;
    b.ctx.ports.evcc_bridge.install(Arc::new(Frei));
    register(&b);
    halt(&b).await;
    schlafe(300_000).await;
    assert_eq!(rel(&b)["open"], false, "N5: Wallbox dauerhaft als nicht zurückgesetzt gemeldet, obwohl DVhub sie nie gesteuert hat");
}

/// N7: Druck, Neustart, dann Aufheben und erneuter Halt: alter Stand darf nichts mehr zurücknehmen.
#[tokio::test(start_paused = true)]
async fn n7_alter_stand_nach_dem_aufheben() {
    let dir = ordner("n7");
    let a = start(&dir, 0, Some(Arc::new(Leer))).await;
    let r = register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    r.lesbar.store(false, SeqCst);
    halt(&a).await;
    schlafe(200_000).await;
    a.ctx.shutdown.trigger();
    let b = start(&dir, 0, Some(Arc::new(Leer))).await;
    let r = register(&b);
    rufe(&b.ctx, "emergency_resume", json!({})).await.unwrap().unwrap();
    assert!(gespeichert(&dir)["releaseOpen"].is_null(), "{}", gespeichert(&dir));
    schlafe(20_000).await;
    *r.hand.lock().unwrap() = Some(-2000.0); // inzwischen von Hand
    let n = b.dev.writes().len();
    halt(&b).await;
    schlafe(300_000).await;
    assert_eq!(b.dev.writes().len(), n, "N7: fremder Wert mit altem Eigentumsnachweis genullt");
}

/// C-1: Gerät weg vom ersten Druck bis nach dem zweiten, dazwischen Fortsetzen. Der Netz-Standard kam nie an; der eigene Wert von
/// vorher steht noch dort und wird zurückgenommen.
#[tokio::test(start_paused = true)]
async fn offener_sollwert_uebersteht_fortsetzen_ohne_bestaetigten_write() {
    for (name, standard) in [("c1", -40), ("c1-null", 0)] {
        let mut c = cfg();
        c["schedule"]["defaultGridSetpointW"] = json!(standard);
        let a = start_mit(c, &ordner(name), 0, Some(Arc::new(Leer))).await;
        let r = register(&a);
        assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
        *r.hand.lock().unwrap() = Some(-2000.0); // was am Gerät steht, solange nichts ankommt
        r.lesbar.store(false, SeqCst);
        a.dev.stumm.store(true, SeqCst);
        hand_ende(&a.ctx).await;
        halt(&a).await;
        assert_eq!(rel(&a)["open"], true, "Vorbedingung");
        rufe(&a.ctx, "emergency_resume", json!({})).await.unwrap().unwrap();
        let n = a.dev.writes().len();
        schlafe(8_000).await;
        assert!(a.dev.writes()[n..].contains(&("gridSetpointW".into(), f64::from(standard))), "Vorbedingung: Standard versucht");
        halt(&a).await;
        r.lesbar.store(true, SeqCst);
        a.dev.stumm.store(false, SeqCst);
        let n = a.dev.writes().len();
        schlafe(300_000).await;
        assert_eq!(a.dev.writes()[n..], [("gridSetpointW".to_string(), 0.0)], "Standard {standard}: {}", rel(&a));
        assert_eq!(rel(&a)["open"], false);
    }
}

/// Gegenstück zu N7 ohne Neustart: Ist der Standard nach dem Fortsetzen angekommen, gilt der alte Nachweis nicht mehr.
#[tokio::test(start_paused = true)]
async fn bestaetigter_standard_beendet_den_alten_nachweis() {
    let a = start(&ordner("c1-n7"), 0, Some(Arc::new(Leer))).await;
    let r = register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    r.lesbar.store(false, SeqCst);
    hand_ende(&a.ctx).await;
    halt(&a).await;
    rufe(&a.ctx, "emergency_resume", json!({})).await.unwrap().unwrap();
    schlafe(8_000).await;
    assert_eq!(a.dev.writes().last(), Some(&("gridSetpointW".into(), -40.0)), "Vorbedingung: Standard angekommen");
    *r.hand.lock().unwrap() = Some(-2000.0); // inzwischen von Hand
    r.lesbar.store(true, SeqCst);
    let n = a.dev.writes().len();
    halt(&a).await;
    schlafe(300_000).await;
    assert_eq!(a.dev.writes()[n..], [], "fremder Wert mit altem Nachweis genullt");
}

/// Echte Zeit: ein hängender Schreib-Faden hielte die virtuelle Uhr an.
/// N8: Platte hängt beim Aufheben; danach erneut Not-Halt. Kommt die Rücknahme noch dran?
#[tokio::test(flavor = "multi_thread")]
async fn n8_aufheben_bei_haengender_platte() {
    let dir = ordner("n8");
    let (a, kern) = start_kern(cfg(), &dir).await;
    kern.set_emergency_stop(true, &Default::default()).await;
    let fifo = dir.join("control_state.json.tmp");
    // Der erste Halt schreibt zweimal (Druck, Ergebnis) und wartet nicht darauf: erst wenn eine Weile keine Hilfsdatei da ist, ist er fertig.
    let mut still = 0;
    while still < 30 {
        still = if dir.join("control_state.json").exists() && !fifo.exists() { still + 1 } else { 0 };
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let k = kern.clone();
    let auf = tokio::spawn(async move { k.set_emergency_stop(false, &Default::default()).await });
    // Der FIFO bleibt bis unten zu: Wer auf die Platte wartet, wird nie fertig. Die Grenze hängt deshalb nicht an der Rechnerlast.
    let grenze = Duration::from_secs(20);
    let auf = tokio::time::timeout(grenze, auf).await;
    assert!(!a.ctx.gate.is_halted() && auf.is_ok(), "Aufheben wartet auf die Platte");
    let k = kern.clone();
    let neu = tokio::spawn(async move { k.set_emergency_stop(true, &Default::default()).await });
    let neu = tokio::time::timeout(grenze, neu).await;
    let (tor, durch) = (a.ctx.gate.is_halted(), neu.is_ok());
    // Beide Enden offen lassen: kein Schreiber hängt mehr, auch nicht beim Ende der Laufzeit (`fsync` auf den FIFO scheitert, er bleibt).
    std::mem::forget(std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap());
    assert!(tor && durch, "N8: Platte hängt, zweiter Not-Halt nimmt nichts zurück");
}

/// N9: feste Einspeisegrenze offen, Neustart, Aufheben: Grenze steht weiter, wird sie noch gemeldet oder zurückgenommen?
#[tokio::test(start_paused = true)]
async fn n9_offene_grenze_nach_dem_aufheben() {
    let dir = ordner("n9");
    let mut c = cfg();
    c["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "fc": 6, "address": 2706, "scale": 100});
    let a = start_kern(c.clone(), &dir).await;
    bild(&a.0, &[(2706, &[90]), (2716, &[0, 0])]);
    let arb = begrenzer(&a.0, a.1.clone());
    arb.set("dv", Some(3000.0)).await.expect("DV-Grenze");
    a.0.dev.kaputt.lock().unwrap().push("dvFeedInLimitW".into());
    a.1.set_emergency_stop(true, &Default::default()).await;
    schlafe(200_000).await;
    a.0.ctx.shutdown.trigger();
    schlafe(3_000).await;
    let b = start_mit(c, &dir, 0, None).await;
    bild(&b, &[(2706, &[30]), (2716, &[0, 0])]);
    assert_eq!(rel(&b)["open"], true, "Vorbedingung");
    rufe(&b.ctx, "emergency_resume", json!({})).await.unwrap().unwrap();
    schlafe(600_000).await;
    assert!(
        b.dev.writes().iter().any(|w| w.0 == "dvFeedInLimitW") || b.ctx.state.warnings_json().to_string().contains("Einspeisegrenze"),
        "N9: Grenze steht weiter, weder zurückgenommen noch gemeldet"
    );
}

/// Dieselbe Grenze, aber das Gerät nimmt auch nach dem Aufheben nichts an: sie bleibt über einen weiteren Neustart angezeigt, bis
/// eine Rücknahme gelingt; danach steht sie auch nicht mehr in der Datei.
#[tokio::test(start_paused = true)]
async fn uebrige_grenze_bleibt_bis_zur_ruecknahme_angezeigt() {
    let dir = ordner("uebrig");
    let mut c = cfg();
    c["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "fc": 6, "address": 2706, "scale": 100});
    let a = start_kern(c.clone(), &dir).await;
    bild(&a.0, &[(2706, &[90]), (2716, &[0, 0])]);
    let arb = begrenzer(&a.0, a.1.clone());
    arb.set("dv", Some(3000.0)).await.expect("DV-Grenze");
    a.0.dev.kaputt.lock().unwrap().push("dvFeedInLimitW".into());
    a.1.set_emergency_stop(true, &Default::default()).await;
    schlafe(200_000).await;
    let b = start_kern(c.clone(), &dir).await;
    bild(&b.0, &[(2706, &[30]), (2716, &[0, 0])]);
    b.0.dev.kaputt.lock().unwrap().push("dvFeedInLimitW".into());
    b.1.set_emergency_stop(false, &Default::default()).await;
    schlafe(60_000).await;
    let gemeldet = |x: &Anlage| x.ctx.state.warnings_json().to_string().contains("Einspeisegrenze");
    assert!(gemeldet(&b.0), "nach dem Aufheben: {}", rel(&b.0));
    let d = start_kern(c, &dir).await;
    bild(&d.0, &[(2706, &[30]), (2716, &[0, 0])]);
    assert!(gemeldet(&d.0) && d.0.dev.writes().is_empty(), "nach dem zweiten Neustart: {}", rel(&d.0));
    d.1.apply_dv_feed_in_limit_if(None, Arc::new(|| true)).await.expect("Rücknahme");
    schlafe(1_000).await;
    assert!(!gemeldet(&d.0) && gespeichert(&dir)["releaseOpen"].is_null(), "{} {}", rel(&d.0), gespeichert(&dir));
}

/// Aufheben wartet auf einen laufenden Versuch: erst ist dessen Abschaltbefehl durch, dann öffnet das Tor.
#[tokio::test(start_paused = true)]
async fn aufheben_wartet_auf_den_laufenden_versuch() {
    let a = start(&ordner("versuch"), 0, None).await;
    let r = register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    r.lesbar.store(false, SeqCst);
    halt(&a).await;
    r.lesbar.store(true, SeqCst);
    a.dev.ms.store(4_000, SeqCst);
    let n = a.dev.writes().len();
    while a.dev.writes().len() == n {
        schlafe(50).await;
    }
    let t = Instant::now();
    let auf = rufe(&a.ctx, "emergency_resume", json!({}));
    schlafe(3_000).await;
    assert!(a.ctx.gate.is_halted(), "Tor offen, während der Abschaltbefehl noch läuft");
    assert_eq!(auf.await.unwrap().unwrap()["body"]["resumed"], true);
    assert!(t.elapsed() >= Duration::from_millis(3_900) && a.dev.writes()[n] == ("gridSetpointW".into(), 0.0), "{:?}", t.elapsed());
}

/// Das Tor kann das Aufheben nicht speichern: es bleibt zu, und die Antwort nennt den Grund statt eines jüngeren Not-Halts.
#[tokio::test(start_paused = true)]
async fn speicherfehler_beim_aufheben_heisst_auch_so() {
    let dir = ordner("torfehler");
    std::fs::create_dir(dir.join("tor")).unwrap();
    let a = start(&dir, 0, None).await;
    halt(&a).await;
    std::fs::remove_dir_all(dir.join("tor")).unwrap();
    std::fs::write(dir.join("tor"), "").unwrap();
    let r = rufe(&a.ctx, "emergency_resume", json!({})).await.unwrap().unwrap();
    assert_eq!((r["status"].clone(), r["body"]["error"].clone()), (json!(500), json!("resume_not_saved")), "{r}");
    assert!(a.ctx.gate.is_halted());
}

/// Eine Einspeisegrenze von vor dem Neustart (kein Not-Halt) kennt nur die Sicherungsdatei: beim Druck steht sie als offen da.
#[tokio::test(start_paused = true)]
async fn einspeisegrenze_aus_einem_frueheren_lauf() {
    for (am_geraet, offen) in [(30u16, true), (90, false)] {
        let dir = ordner(&format!("frueher{am_geraet}"));
        let mut c = cfg();
        c["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "fc": 6, "address": 2706, "scale": 100});
        let a = start_kern(c.clone(), &dir).await;
        bild(&a.0, &[(2706, &[90]), (2716, &[0, 0])]);
        begrenzer(&a.0, a.1.clone()).set("dv", Some(3000.0)).await.unwrap();
        let b = start_kern(c, &dir).await;
        bild(&b.0, &[(2706, &[am_geraet]), (2716, &[0, 0])]);
        let _arb = begrenzer(&b.0, b.1.clone());
        assert_eq!(rel(&b.0)["devices"], json!([]), "ohne Not-Halt nichts zu zeigen");
        b.1.set_emergency_stop(true, &Default::default()).await;
        assert_eq!((rel(&b.0)["open"].clone(), b.0.dev.writes()), (json!(offen), vec![]), "2706 = {am_geraet}: {}", rel(&b.0));
    }
}
