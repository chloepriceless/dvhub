//! Not-Halt mit Vorrang (`docs/entwurf/NOT-HALT-VORRANG.md`): das Tor ist beim Eintreffen zu – auch bei vollem Posteingang
//! und hängendem Gerät –, ältere Freigaben und wartende Sollwerte wirken danach nicht mehr.
//! Aus den Nachstellungen T1-1, T1-2, T1-3, ST-1 und QUER-01 der Durchsicht vom 21.12.2026.
#![allow(clippy::unwrap_used)]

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
}
impl Sink for Geraet {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        if op.generation.is_some_and(|g| g != self.generation.load(SeqCst)) {
            return Err(SinkError::NotSent("verworfen (Sperrmarke)".into()));
        }
        let v = if let EngValue::Number(x) = op.value { x } else { f64::NAN };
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
    let dev = Arc::new(Geraet { ms: ms.into(), stumm: (ms > 0).into(), generation: 0.into(), log: Mutex::default() });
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

/// ST-1/T1-1/T1-2: Posteingang (64) übervoll, das Gerät antwortet nicht. Das Tor ist sofort zu, der Halt gespeichert, und
/// kein weiterer der wartenden Sollwerte geht hinaus.
#[tokio::test(start_paused = true)]
async fn voller_posteingang_und_stummes_geraet() {
    let dir = ordner("voll");
    let mut a = start(&dir, 1000, None).await;
    schlafe(500).await;
    let warten: Vec<_> = (0..100).map(|i| hand(&a.ctx, -1000 - i)).collect();
    schlafe(50).await;
    let vor = a.dev.writes().len();
    let stopp = rufe(&a.ctx, "emergency_stop", json!({}));
    let zu = bis_zu(&a.ctx).await;
    println!("voller Posteingang, stummes Gerät: Tor zu nach {zu:?}");
    assert!(zu <= SOFORT, "Tor erst nach {zu:?} zu");
    assert_eq!(gespeichert(&dir)["discretionaryWritesPaused"], true, "sofort gespeichert");
    let es = a.ctx.state.get(Slice::EmergencyStop);
    assert_eq!((es["active"].clone(), es["release"]["pending"].clone()), (json!(true), json!(true)), "sofort angezeigt: {es}");
    let r = stopp.await.expect("Aufgabe").expect("Antwort");
    assert_eq!((r["status"].clone(), r["body"]["paused"].clone()), (json!(200), json!(true)), "{r}");
    for w in warten {
        let _ = w.await;
    }
    schlafe(60_000).await;
    assert_eq!(a.dev.writes().len(), vor, "nach dem Druck kein weiterer Sollwert: {:?}", a.dev.writes());
    a.sup.shutdown(&a.ctx).await;
}

/// Ein einzelner Write hängt 20 s: Tor trotzdem sofort zu; die Antwort kommt innerhalb ihrer Frist.
#[tokio::test(start_paused = true)]
async fn geraet_antwortet_zwanzig_sekunden_nicht() {
    let dir = ordner("haengt");
    let mut a = start(&dir, 20_000, None).await;
    let _w = hand(&a.ctx, -2000);
    schlafe(50).await;
    let stopp = rufe(&a.ctx, "emergency_stop", json!({}));
    let zu = bis_zu(&a.ctx).await;
    println!("Write hängt 20 s: Tor zu nach {zu:?}");
    assert!(zu <= SOFORT, "Tor erst nach {zu:?} zu");
    assert_eq!(stopp.await.expect("Aufgabe").expect("Antwort")["body"]["ok"], true);
    a.sup.shutdown(&a.ctx).await;
}

/// QUER-01: eine Freigabe, die vor dem jüngeren Stopp eintraf und noch wartet, hebt ihn nicht auf.
#[tokio::test(start_paused = true)]
async fn aeltere_wartende_freigabe_hebt_den_juengeren_stopp_nicht_auf() {
    let dir = ordner("freigabe");
    let mut a = start(&dir, 0, Some(Arc::new(Langsam(8)))).await;
    let s1 = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(1000).await;
    let frei = rufe(&a.ctx, "emergency_resume", json!({}));
    schlafe(1000).await;
    let s2 = rufe(&a.ctx, "emergency_stop", json!({}));
    assert_eq!(s1.await.expect("Aufgabe").expect("Antwort")["status"], 200);
    let f = frei.await.expect("Aufgabe").expect("Antwort");
    assert_eq!((f["status"].clone(), f["body"]["error"].clone()), (json!(409), json!("newer_emergency_stop")), "{f}");
    assert_eq!(s2.await.expect("Aufgabe").expect("Antwort")["status"], 200);
    assert!(a.ctx.gate.is_halted());
    // Eine neue Freigabe gilt.
    let f = rufe(&a.ctx, "emergency_resume", json!({})).await.expect("Aufgabe").expect("Antwort");
    assert_eq!(f["body"]["resumed"], true, "{f}");
    assert!(!a.ctx.gate.is_halted());
    assert_eq!(gespeichert(&dir)["discretionaryWritesPaused"], false);
    a.sup.shutdown(&a.ctx).await;
}

/// QUER-01, zweiter Teil: die Freigabe wurde mit „antwortet nicht“ beantwortet – sie wirkt später nicht doch noch.
#[tokio::test(start_paused = true)]
async fn abgelaufene_freigabe_wirkt_nicht_nachtraeglich() {
    let dir = ordner("abgelaufen");
    let mut a = start(&dir, 0, Some(Arc::new(Langsam(40)))).await;
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(1000).await;
    let frei = rufe(&a.ctx, "emergency_resume", json!({})).await.expect("Aufgabe");
    assert!(matches!(frei, Err(CommandError::Timeout(_))), "{frei:?}");
    schlafe(60_000).await;
    assert!(a.ctx.gate.is_halted(), "Freigabe wirkte nach der Fehlermeldung");
    assert_eq!(gespeichert(&dir)["discretionaryWritesPaused"], true);
    a.sup.shutdown(&a.ctx).await;
}

/// T1-3 mit Not-Halt: vor dem Stopp eingereihte Sollwerte gehen auch nach dem Aufheben nicht hinaus.
#[tokio::test(start_paused = true)]
async fn wartende_sollwerte_verfallen_auch_nach_dem_aufheben() {
    let dir = ordner("wartend");
    let mut a = start(&dir, 4000, None).await;
    schlafe(100).await;
    let alt: Vec<_> = (0..6).map(|i| hand(&a.ctx, -1000 - i)).collect();
    schlafe(100).await;
    let vor = a.dev.writes().len();
    let stopp = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(5).await;
    let frei = rufe(&a.ctx, "emergency_resume", json!({}));
    assert_eq!(stopp.await.expect("Aufgabe").expect("Antwort")["status"], 200);
    assert_eq!(frei.await.expect("Aufgabe").expect("Antwort")["body"]["resumed"], true);
    a.dev.ms.store(10, SeqCst);
    a.dev.stumm.store(false, SeqCst);
    let mut verfallen = 0;
    for w in alt {
        if let Ok(v) = w.await.expect("Aufgabe") {
            verfallen += i32::from(v["status"] == 409);
        }
    }
    schlafe(60_000).await;
    let danach: Vec<_> = a.dev.writes()[vor..].iter().filter(|w| w.1 <= -1000.0).cloned().collect();
    assert_eq!(danach, vec![], "alte Sollwerte nach dem Aufheben geschrieben");
    assert!(verfallen >= 5, "die Aufrufer erfahren es: {verfallen}");
    // Neue Befehle gelten wieder.
    assert_eq!(hand(&a.ctx, -500).await.expect("Aufgabe").expect("Antwort")["status"], 200);
    a.sup.shutdown(&a.ctx).await;
}

/// T1-3: ein noch wartender Sollwert, dessen Aufrufer schon „antwortet nicht“ bekommen hat, wird nicht später doch geschrieben.
#[tokio::test(start_paused = true)]
async fn mit_fehler_beantworteter_sollwert_wird_nicht_spaeter_geschrieben() {
    let dir = ordner("spaeter");
    let mut a = start(&dir, 1000, None).await;
    schlafe(1000).await;
    for i in 0..35 {
        drop(hand(&a.ctx, -1000 - i));
    }
    let r = hand(&a.ctx, -7777).await.expect("Aufgabe");
    assert!(matches!(r, Err(CommandError::Timeout(_))), "{r:?}");
    a.dev.stumm.store(false, SeqCst);
    a.dev.ms.store(10, SeqCst);
    schlafe(60_000).await;
    assert!(!a.dev.writes().iter().any(|w| w.1 == -7777.0), "nach der Fehlermeldung geschrieben");
    a.sup.shutdown(&a.ctx).await;
}

/// Neustart im Not-Halt: auch wenn der Prozess endet, bevor der Kern an der Reihe war, startet DVhub im Halt.
#[tokio::test(start_paused = true)]
async fn neustart_im_not_halt_bleibt_gestoppt() {
    let dir = ordner("neustart");
    let a = start(&dir, 20_000, None).await;
    let _w = hand(&a.ctx, -2000);
    schlafe(50).await;
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(20).await;
    // Kein geordnetes Ende: der Prozess ist einfach weg.
    a.ctx.shutdown.trigger();
    let mut b = start(&dir, 0, None).await;
    assert!(b.ctx.gate.is_halted());
    schlafe(30_000).await;
    assert_eq!(b.dev.writes(), vec![], "im Not-Halt gestartet: keine Writes");
    assert_eq!(b.ctx.state.get(Slice::EmergencyStop)["active"], true);
    b.sup.shutdown(&b.ctx).await;
    drop(a);
}

/// Treiber ohne Besitz nach der Annahme: `antworten` der Reihe nach, danach die letzte.
struct Annahme(Mutex<Vec<Value>>, AtomicU64);
#[async_trait]
impl BatteryActuator for Annahme {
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
        self.1.fetch_add(1, SeqCst);
        let mut a = self.0.lock().expect("Sperre");
        let r = if a.len() > 1 { a.remove(0) } else { a[0].clone() };
        vec![("batteryActuators".into(), json!({"ok": true, "actuators": {"annahme": r}}))]
    }
}

/// „Angenommen, aber nicht übernommen“ zählt als offen, obwohl der Treiber `ok:true` meldet und nichts mehr besitzt; auch
/// dafür gilt allein die gemeinsame Obergrenze.
#[tokio::test(start_paused = true)]
async fn unbestaetigte_ruecknahme_wird_verfolgt_und_begrenzt() {
    let offen = |r: &str| json!({"ok": true, "release": r});
    let akku = Arc::new(Annahme(Mutex::new(vec![offen("unconfirmed"), offen("not_applied"), json!({"ok": true})]), 0.into()));
    let mut a = start(&ordner("annahme"), 0, Some(akku.clone())).await;
    register(&a);
    let r = rufe(&a.ctx, "emergency_stop", json!({})).await.expect("Aufgabe").expect("Antwort");
    assert_eq!(r["body"]["releasePending"], true, "{r}");
    let geraet = |c: &Ctx| c.state.get(Slice::EmergencyStop)["release"]["devices"][0].clone();
    assert!(geraet(&a.ctx)["error"].as_str().is_some_and(|e| e.contains("nicht bestätigt")), "{}", geraet(&a.ctx));
    schlafe(6000).await;
    assert!(geraet(&a.ctx)["error"].as_str().is_some_and(|e| e.contains("nicht übernommen")), "{}", geraet(&a.ctx));
    schlafe(600_000).await;
    assert_eq!((a.ctx.state.get(Slice::EmergencyStop)["release"]["open"].clone(), akku.1.load(SeqCst)), (json!(false), 3));
    a.sup.shutdown(&a.ctx).await;

    let akku = Arc::new(Annahme(Mutex::new(vec![offen("not_applied")]), 0.into()));
    let mut a = start(&ordner("annahme2"), 0, Some(akku.clone())).await;
    let _ = rufe(&a.ctx, "emergency_stop", json!({})).await;
    schlafe(600_000).await;
    assert_eq!((geraet(&a.ctx)["state"].clone(), akku.1.load(SeqCst)), (json!("failed"), 6), "ein Versuch und fünf Wiederholungen");
    a.sup.shutdown(&a.ctx).await;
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
async fn halt(a: &Anlage) -> Value {
    rufe(&a.ctx, "emergency_stop", json!({})).await.unwrap().unwrap()["body"].clone()
}
/// Läuft mit eigenem Sollwert −2000 W; Anzahl der Writes davor.
async fn mit_sollwert(name: &str) -> (Anlage, Arc<Register>, usize) {
    let a = start(&ordner(name), 0, None).await;
    let r = register(&a);
    assert_eq!(hand(&a.ctx, -2000).await.unwrap().unwrap()["status"], 200);
    let n = a.dev.writes().len();
    (a, r, n)
}

/// NH1 b: der eigene Sollwert geht genau einmal auf 0 W.
#[tokio::test(start_paused = true)]
async fn eigener_sollwert_geht_genau_einmal_auf_null() {
    let (mut a, _r, n) = mit_sollwert("null").await;
    let b = halt(&a).await;
    assert_eq!(b["neutralize"], json!({"ok": true, "value": 0}), "{b}");
    assert_eq!(b["release"]["open"], json!(false), "{b}");
    schlafe(300_000).await;
    halt(&a).await;
    assert_eq!(a.dev.writes()[n..], [("gridSetpointW".to_string(), 0.0)], "genau eine Rücknahme");
    a.sup.shutdown(&a.ctx).await;
}

/// Am Gerät steht etwas anderes (GX, von Hand): nichts schreiben.
#[tokio::test(start_paused = true)]
async fn fremder_sollwert_bleibt_stehen() {
    let (mut a, r, n) = mit_sollwert("fremd").await;
    *r.hand.lock().unwrap() = Some(1500.0);
    let b = halt(&a).await;
    assert_eq!(b["neutralize"]["reason"], "foreign_setpoint", "{b}");
    schlafe(300_000).await;
    assert_eq!(a.dev.writes().len(), n);
    a.sup.shutdown(&a.ctx).await;
}

/// Erst stumm, dann erreichbar: wiederholt wird nur, bis die 0 angekommen ist.
#[tokio::test(start_paused = true)]
async fn sollwert_ruecknahme_wird_wiederholt_bis_sie_ankommt() {
    let (mut a, r, n) = mit_sollwert("wieder").await;
    r.lesbar.store(false, SeqCst);
    let b = halt(&a).await;
    assert_eq!((b["neutralize"]["ok"].clone(), b["release"]["open"].clone()), (json!(false), json!(true)), "{b}");
    assert_eq!(b["release"]["devices"][0]["kind"], "Akku");
    schlafe(7_000).await;
    assert_eq!(a.dev.writes().len(), n, "nicht lesbar: kein Write");
    r.lesbar.store(true, SeqCst);
    schlafe(300_000).await;
    assert_eq!(a.dev.writes()[n..], [("gridSetpointW".to_string(), 0.0)]);
    assert_eq!(a.ctx.state.get(Slice::EmergencyStop)["release"]["open"], false);
    a.sup.shutdown(&a.ctx).await;
}

/// Unklarer Write (Zeitüberschreitung, kam aber an): zählt als eigener Wert und wird zurückgenommen.
#[tokio::test(start_paused = true)]
async fn unklar_beantworteter_sollwert_wird_zurueckgenommen() {
    let (mut a, _r, _) = mit_sollwert("unklar").await;
    a.dev.stumm.store(true, SeqCst);
    let w = hand(&a.ctx, -3000).await.unwrap().unwrap();
    assert_ne!(w["status"], 200, "{w}");
    a.dev.stumm.store(false, SeqCst);
    let n = a.dev.writes().len();
    let b = halt(&a).await;
    assert_eq!(b["neutralize"], json!({"ok": true, "value": 0}), "{b}");
    assert_eq!(a.dev.writes()[n..], [("gridSetpointW".to_string(), 0.0)]);
    a.sup.shutdown(&a.ctx).await;
}

/// Akku-Port: `apply_setpoint` und Rücknahme dauern so lange; zählt gleichzeitige und alle Rücknahmen.
struct Traege {
    apply: Duration,
    release: Duration,
    /// So lange dauert ein Takt des Treibers (ms).
    takt: AtomicU64,
    rein: AtomicBool,
    laufend: AtomicU64,
    hoechstens: AtomicU64,
    rufe: AtomicU64,
}
impl Traege {
    fn neu(apply: u64, release: u64) -> Arc<Self> {
        Arc::new(Self {
            apply: Duration::from_secs(apply),
            release: Duration::from_secs(release),
            takt: 0.into(),
            rein: false.into(),
            laufend: 0.into(),
            hoechstens: 0.into(),
            rufe: 0.into(),
        })
    }
}
#[async_trait]
impl BatteryActuator for Traege {
    fn supports(&self, n: &str) -> bool {
        n == "sma-speedwire"
    }
    fn accept_seq(&self, _n: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        self.rein.store(true, SeqCst);
        tokio::time::sleep(self.apply).await;
        ActuatorApply { ok: true, ..Default::default() }
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke::default()
    }
    async fn tick(&self) {
        tokio::time::sleep(Duration::from_millis(self.takt.load(SeqCst))).await;
    }
    async fn release_all(&self, _r: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        self.rufe.fetch_add(1, SeqCst);
        self.hoechstens.fetch_max(self.laufend.fetch_add(1, SeqCst) + 1, SeqCst);
        tokio::time::sleep(self.release).await;
        self.laufend.fetch_sub(1, SeqCst);
        vec![("batteryActuators".into(), json!({"ok": true, "actuators": {"sma-speedwire": {"ok": true}}}))]
    }
}
/// Wallbox wie `dvhub-ev`: Rücknahme nur im Lauf `halt_release::run_once`.
struct Box1(Ctx, Mutex<Option<Instant>>);
#[async_trait]
impl dvhub_core::ports::EvccBridgePort for Box1 {
    async fn emergency_stop(&self) -> Value {
        dvhub_core::halt_release::run_once(&self.0, "wallbox", "evccEmergencyStop", async {
            *self.1.lock().unwrap() = Some(Instant::now());
            json!({"ok": true, "stopped": true})
        })
        .await
    }
}

/// Kein Gerät wartet auf ein anderes: der Akku-Transfer im Regeltakt dauert 180 s, seine Rücknahme noch einmal so lange.
#[tokio::test(start_paused = true)]
async fn langsamer_akku_haelt_die_wallbox_nicht_auf() {
    let akku = Traege::neu(180, 180);
    let mut c = cfg();
    c["controlWrite"]["gridSetpointW"] = json!({"enabled": true, "emulate": "sma-speedwire"});
    let mut a = start_mit(c, &ordner("parallel"), 0, Some(akku.clone())).await;
    let wb = Arc::new(Box1(a.ctx.clone(), Mutex::default()));
    a.ctx.ports.evcc_bridge.install(wb.clone());
    let _w = hand(&a.ctx, -2000);
    schlafe(100).await;
    assert!(akku.rein.load(SeqCst), "Vorbedingung: der Kern wartet im Akku-Treiber");
    let t = Instant::now();
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(5_000).await;
    let dt = wb.1.lock().unwrap().map(|x| x.duration_since(t));
    println!("Akku-Transfer 180 s: Wallbox zurückgenommen nach {dt:?}");
    assert!(dt.is_some_and(|d| d <= SOFORT), "Wallbox erst nach {dt:?}");
    assert_eq!(akku.rufe.load(SeqCst), 1, "auch die Akku-Rücknahme ist schon unterwegs");
    a.sup.shutdown(&a.ctx).await;
}

/// Dasselbe, wenn ein Write durchs Tor am Wechselrichter hängt.
#[tokio::test(start_paused = true)]
async fn haengender_wechselrichter_haelt_die_wallbox_nicht_auf() {
    let mut a = start(&ordner("parallel-tor"), 20_000, None).await;
    let wb = Arc::new(Box1(a.ctx.clone(), Mutex::default()));
    a.ctx.ports.evcc_bridge.install(wb.clone());
    let _w = hand(&a.ctx, -2000);
    schlafe(100).await;
    let t = Instant::now();
    let _s = rufe(&a.ctx, "emergency_stop", json!({}));
    schlafe(30_000).await;
    let dt = wb.1.lock().unwrap().map(|x| x.duration_since(t));
    println!("Write am Wechselrichter hängt 20 s: Wallbox zurückgenommen nach {dt:?}");
    assert!(dt.is_some_and(|d| d <= SOFORT), "Wallbox erst nach {dt:?}");
    a.sup.shutdown(&a.ctx).await;
}

/// Die Antwort kommt, sobald gesperrt ist; die Rücknahme steht je Gerät als „läuft“, danach „zurückgesetzt“. Ein zweiter
/// Druck währenddessen startet keine zweite.
#[tokio::test(start_paused = true)]
async fn antwort_kommt_sofort_und_die_ruecknahme_laeuft_weiter() {
    let akku = Traege::neu(0, 60);
    let mut a = start(&ordner("antwort"), 0, Some(akku.clone())).await;
    register(&a);
    let stopp = |ctx: Ctx| async move {
        let t = Instant::now();
        let (code, b) = dvhub_kern::routes::emergency_stop(&ctx, json!({"body": {}, "actor": {}}), CommandOrigin::Mqtt).await;
        println!("Antwort auf Not-Halt nach {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(1), "Antwort erst nach {:?}", t.elapsed());
        assert_eq!((code, b["ok"].clone(), b["paused"].clone(), b["releasePending"].clone()), (200, json!(true), json!(true), json!(true)));
        b
    };
    let b = stopp(a.ctx.clone()).await;
    let laeuft = json!({"device": "batteryActuators", "label": "Akku", "kind": "Akku", "state": "running"});
    assert_eq!(b["release"]["devices"][0], laeuft, "{b}");
    assert_eq!(b["neutralize"]["ok"], false, "ältere Apps melden sonst „Erledigt“: {b}");
    assert!(b["pausedAt"].as_i64().is_some_and(|t| t >= NOON), "{b}");
    schlafe(10_000).await;
    stopp(a.ctx.clone()).await;
    schlafe(120_000).await;
    assert_eq!((akku.hoechstens.load(SeqCst), akku.rufe.load(SeqCst)), (1, 1), "nie zwei Rücknahmen, und genau eine");
    let r = a.ctx.state.get(Slice::EmergencyStop)["release"].clone();
    let alle = r["devices"].as_array().unwrap();
    assert!(alle.len() == 2 && alle.iter().all(|d| d["state"] == "released"), "{r}");
    assert_eq!((r["open"].clone(), r["pending"].clone()), (json!(false), Value::Null), "{r}");
    a.sup.shutdown(&a.ctx).await;
}

/// P1-2: ein langsamer Takt des Akku-Treibers hält den Ablauf der DV-Vorgabe nicht auf.
#[tokio::test(start_paused = true)]
async fn langsamer_akku_takt_haelt_die_dv_vorgabe_nicht_auf() {
    let akku = Traege::neu(0, 0);
    akku.takt.store(180_000, SeqCst);
    let mut a = start(&ordner("lease"), 0, Some(akku)).await;
    schlafe(3_000).await;
    let bis = a.ctx.clock.now_ms() + 5_000;
    let cmd = Command::new("dv_forced_off", json!({"reason": "test", "until": bis}), CommandOrigin::Internal("test"));
    a.ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await.expect("DV-Vorgabe");
    let aus = |c: &Ctx| c.state.get(Slice::Ctrl)["forcedOff"].clone();
    assert_eq!(aus(&a.ctx), true);
    schlafe(8_000).await;
    assert_eq!(aus(&a.ctx), false, "die Vorgabe läuft nach 5 s ab, nicht erst nach dem Akku-Transfer");
    a.sup.shutdown(&a.ctx).await;
}
