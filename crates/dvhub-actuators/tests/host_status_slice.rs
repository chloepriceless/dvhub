//! Beleg-Test: der Host veröffentlicht den Stand der Aktuatoren nach jeder Aktion — Node
//! `services/inverter/battery-actuator-host.js:206–213` `publish()` setzt
//! `state.ctrl.batteryActuators = instances.size ? {name: act.status()} : null`. In Rust geht der Wert über
//! [`dvhub_actuators::host::HostEnv::publish_status`] in die Scheibe `batteryActuators` (`Slice::BatteryActuators`,
//! Besitzer `dvhub-actuators`). Aufgerufen am Ende von `apply_setpoint_raw`, `revoke_raw`, `tick_all` (auch im Not-Halt-Zweig),
//! `release_all_raw`, `reconcile` und `emergency_stop` (Node `battery-actuator-host.js:352`: nach der
//! Release-Schleife, vor dem Rückgabezweig).
//!
//! War vor der Umsetzung rot: `publish_status` gab es nicht, der Host hat den Stand nie veröffentlicht.

use async_trait::async_trait;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::JsResult;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// Test-Umgebung ohne Tor und ohne Modbus: merkt jeden `publish_status`-Aufruf. `deye-lp1` ist der einzige
/// Aktuator ohne Gerätenamekennung und ohne Registerzugriff (Node lehnt ihn mit
/// `deye_lp1_no_official_source` ab) — der Test läuft damit ohne Hardware und ohne Datenbank.
struct Fake {
    cfg: Value,
    halt: bool,
    start: Instant,
    published: Mutex<Vec<Value>>,
}

impl Fake {
    fn new(cfg: Value) -> Arc<Self> {
        Arc::new(Self { cfg, halt: false, start: Instant::now(), published: Mutex::new(Vec::new()) })
    }
    fn in_halt(cfg: Value) -> Arc<Self> {
        Arc::new(Self { cfg, halt: true, start: Instant::now(), published: Mutex::new(Vec::new()) })
    }
    fn published(&self) -> Vec<Value> {
        lock(&self.published).clone()
    }
}

fn lock<'a, T>(m: &'a Mutex<T>) -> MutexGuard<'a, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl HostEnv for Fake {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn now(&self) -> f64 {
        1_700_000_000_000.0
    }
    fn mono_now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }
    fn halted(&self) -> bool {
        self.halt
    }
    fn paused_at(&self) -> f64 {
        if self.halt { 1_700_000_000_000.0 } else { 0.0 }
    }
    fn telemetry(&self, _max_age_ms: Option<f64>) -> Value {
        Value::Null
    }
    fn feed_in_blocked(&self) -> bool {
        false
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn push_log(&self, _event: &str, _data: Value, _level: Lv) {}
    fn state_path_for(&self, _name: &str) -> Option<PathBuf> {
        None
    }
    async fn read(&self, _fc: u8, _address: u32, _count: u32, _unit: Option<u16>) -> JsResult<Vec<u16>> {
        Ok(Vec::new())
    }
    async fn gate_submit(&self, _op: Value, _run_in_halt: bool) -> JsResult<Value> {
        Ok(json!({"outcome": "ok", "result": null}))
    }
    fn publish_status(&self, v: Value) {
        lock(&self.published).push(v);
    }
}

/// `{<name>: {...actuator...}}` — der Stand kommt in genau diesem Format (`status_value()`,
/// `crates/dvhub-actuators/src/host.rs:729`).
fn has_status(v: &Value, name: &str) -> bool {
    v.get(name).and_then(Value::as_object).is_some_and(|o| o.get("actuator").and_then(Value::as_str) == Some(name))
}

/// Der gemeldete Stand je Name (`{<name>: {...}}`); ohne Meldung `null`.
fn published_status(calls: &[Value], name: &str) -> Value {
    calls.iter().find(|v| v.get(name).is_some()).cloned().unwrap_or(Value::Null)
}

/// Nach `apply_setpoint_raw` und nach `tick_all` ist ein Aufruf mit `{<name>: {...actuator...}}` da.
#[tokio::test]
async fn apply_setpoint_und_tick_veroeffentlichen_den_stand() {
    let env = Fake::new(json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-lp1"}}}));
    let concrete: Arc<Fake> = Arc::clone(&env);
    let dyn_env: Arc<dyn HostEnv> = concrete;
    let host = BatteryActuatorHost::new(dyn_env);

    host.apply_setpoint_raw("deye-lp1", "gridSetpointW", 100.0, "test", &json!({})).await;
    let nach_apply = env.published();
    assert!(!nach_apply.is_empty(), "apply_setpoint_raw hat nichts veröffentlicht");
    let v = published_status(&nach_apply, "deye-lp1");
    assert!(has_status(&v, "deye-lp1"), "apply_setpoint_raw veröffentlicht {{<name>: {{...actuator...}}}}, war {nach_apply:?}");
    assert_eq!(v["deye-lp1"]["actuator"], json!("deye-lp1"));

    lock(&env.published).clear();
    host.tick_all().await;
    let nach_tick = env.published();
    assert!(!nach_tick.is_empty(), "tick_all hat nichts veröffentlicht");
    let v = published_status(&nach_tick, "deye-lp1");
    assert!(has_status(&v, "deye-lp1"), "tick_all veröffentlicht {{<name>: {{...actuator...}}}}, war {nach_tick:?}");
    assert_eq!(v["deye-lp1"]["actuator"], json!("deye-lp1"));
}

/// Ohne Instanz ist der veröffentlichte Stand `null` (Node: `instances.size ? … : null`).
#[tokio::test]
async fn ohne_instanz_ist_der_stand_null() {
    let env = Fake::new(json!({}));
    let concrete: Arc<Fake> = Arc::clone(&env);
    let dyn_env: Arc<dyn HostEnv> = concrete;
    let host = BatteryActuatorHost::new(dyn_env);
    // `sungrow-ems` ist ein eingebauter emulate-Name → keine Instanz dieses Rahmens.
    host.apply_setpoint_raw("sungrow-ems", "gridSetpointW", 100.0, "test", &json!({})).await;
    let calls = env.published();
    assert!(!calls.is_empty(), "apply_setpoint_raw hat nichts veröffentlicht");
    for c in &calls {
        assert!(c.is_null(), "ohne Instanz muss der Stand null sein, war {c}");
    }
}

/// Der Not-Halt-Zweig von `tick_all` veröffentlicht ebenfalls (Node: `publish` auch dort), ohne Instanz `null`.
#[tokio::test]
async fn tick_im_not_halt_veroeffentlicht() {
    let env = Fake::in_halt(json!({}));
    let concrete: Arc<Fake> = Arc::clone(&env);
    let dyn_env: Arc<dyn HostEnv> = concrete;
    let host = BatteryActuatorHost::new(dyn_env);
    host.tick_all().await;
    let calls = env.published();
    assert!(!calls.is_empty(), "tick_all im Not-Halt hat nichts veröffentlicht");
    for c in &calls {
        assert!(c.is_null(), "ohne Instanz muss der Stand null sein, war {c}");
    }
}

/// Wie [`Fake`], aber meldet eine Sicherungsdatei für `deye-hp3` und antwortet auf Modbus-Lesen mit lauter
/// Null-Registern (Remote mode aus → Deye-`verify` meldet `state: 'idle'`): die Freigabe nimmt in
/// `battery-core` den Idle-Zug und gibt den Besitz ohne Registerwrite auf. Nur `deye-hp3` bekommt eine
/// Datei, damit die übrigen Aktuatoren unverändert speicherlos bleiben.
struct FakeOwned {
    file: PathBuf,
    inner: Fake,
    /// Ersatz-Config, die ab dem Setzen die ursprüngliche ablöst (Config-Wechsel mitten im Lauf).
    neue_cfg: Mutex<Option<Value>>,
}

impl FakeOwned {
    fn new(file: PathBuf, cfg: Value) -> Arc<Self> {
        Arc::new(Self {
            file,
            inner: Fake { cfg, halt: false, start: Instant::now(), published: Mutex::new(Vec::new()) },
            neue_cfg: Mutex::new(None),
        })
    }
    fn published(&self) -> Vec<Value> {
        self.inner.published()
    }
}

#[async_trait]
impl HostEnv for FakeOwned {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        lock(&self.neue_cfg).clone().map_or_else(|| self.inner.cfg(), Into::into)
    }
    fn now(&self) -> f64 {
        self.inner.now()
    }
    fn mono_now(&self) -> f64 {
        self.inner.mono_now()
    }
    fn halted(&self) -> bool {
        self.inner.halted()
    }
    fn paused_at(&self) -> f64 {
        self.inner.paused_at()
    }
    fn telemetry(&self, max_age_ms: Option<f64>) -> Value {
        self.inner.telemetry(max_age_ms)
    }
    fn feed_in_blocked(&self) -> bool {
        self.inner.feed_in_blocked()
    }
    fn charge_blocked(&self) -> bool {
        self.inner.charge_blocked()
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        self.inner.push_log(event, data, level)
    }
    fn state_path_for(&self, name: &str) -> Option<PathBuf> {
        if name == "deye-hp3" { Some(self.file.clone()) } else { None }
    }
    async fn read(&self, _fc: u8, _address: u32, count: u32, _unit: Option<u16>) -> JsResult<Vec<u16>> {
        Ok(vec![0u16; count as usize])
    }
    async fn gate_submit(&self, op: Value, run_in_halt: bool) -> JsResult<Value> {
        self.inner.gate_submit(op, run_in_halt).await
    }
    fn publish_status(&self, v: Value) {
        self.inner.publish_status(v)
    }
}

/// Not-Halt: Node `services/inverter/battery-actuator-host.js:352` ruft `publish()` NACH der Release-Schleife
/// auf, vor dem Rückgabezweig. Der LETZTE veröffentlichte Wert muss der Stand nach den Releases sein — der
/// Besitz ist zurückgegeben, kein `owns: true` mehr. Die Sicherungsdatei lässt `deye-hp3` als besessen
/// starten (Resume aus dem Store), die Idle-Freigabe gibt den Besitz wieder frei. Ohne das `publish()` am
/// Ende von `emergency_stop` veröffentlicht nur `reconcile()` am Anfang (leere Instanzliste → `null`) —
/// dann ist dieser Test rot.
#[tokio::test]
async fn emergency_stop_veroeffentlicht_den_stand_nach_den_releases() {
    let file = std::env::temp_dir().join(format!("dvhub_halt_status_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, serde_json::to_vec(&json!({"actuator": "deye-hp3", "owns": true})).expect("json"))
        .expect("Sicherungsdatei schreiben");
    let concrete: Arc<FakeOwned> =
        FakeOwned::new(file.clone(), json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-hp3"}}}));
    let dyn_env: Arc<dyn HostEnv> = concrete.clone();
    let host = BatteryActuatorHost::new(dyn_env);

    let r = host.emergency_stop().await;
    let _ = std::fs::remove_file(&file);
    assert_eq!(r["ok"], json!(true), "emergency_stop muss ok sein, war {r}");

    let calls = concrete.published();
    assert!(!calls.is_empty(), "emergency_stop hat nichts veröffentlicht");
    let last = calls.last().cloned().unwrap_or(Value::Null);
    assert!(has_status(&last, "deye-hp3"), "der letzte veröffentlichte Wert muss {{<name>: {{...actuator...}}}} sein, war {last}");
    assert_eq!(
        last["deye-hp3"]["owns"],
        json!(false),
        "der letzte veröffentlichte Wert muss den Stand nach den Releases enthalten (kein Besitz mehr), war {last}"
    );
}

/// Eine Sicherungsdatei mit Besitz für `deye-hp3` schreiben (Resume aus dem Store).
fn besitz_datei(name: &str) -> PathBuf {
    let file = std::env::temp_dir().join(format!("dvhub_{name}_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, serde_json::to_vec(&json!({"actuator": "deye-hp3", "owns": true})).expect("json"))
        .expect("Sicherungsdatei schreiben");
    file
}

/// `tick_all`: Node ruft `publish()` am Ende des Takts. `deye-hp3` startet im Besitz und wird dann
/// ausgetragen: `reconcile()` veröffentlicht den Stand mit `owns: true` (nun „retired“), erst die Freigabe im
/// Takt („deconfigured“) gibt den Besitz zurück und entfernt die Instanz. Der LETZTE Wert muss deshalb `null`
/// sein. Ohne das `publish()` am Ende von `tick_all` bliebe der veraltete `owns: true`-Stand stehen — dann ist
/// dieser Test rot.
#[tokio::test]
async fn tick_veroeffentlicht_den_stand_nach_dem_takt() {
    let file = besitz_datei("tick_status");
    let concrete: Arc<FakeOwned> =
        FakeOwned::new(file.clone(), json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-hp3"}}}));
    let dyn_env: Arc<dyn HostEnv> = concrete.clone();
    let host = BatteryActuatorHost::new(dyn_env);

    // Instanz anlegen (Resume aus dem Store), dann aus der Config austragen.
    host.apply_setpoint_raw("deye-hp3", "gridSetpointW", 0.0, "test", &json!({})).await;
    assert_eq!(host.status_value()["deye-hp3"]["owns"], json!(true), "Voraussetzung: Besitz vor dem Takt");
    *lock(&concrete.neue_cfg) = Some(json!({}));
    lock(&concrete.inner.published).clear();

    host.tick_all().await;
    let _ = std::fs::remove_file(&file);

    let calls = concrete.published();
    assert!(
        calls.iter().any(|c| has_status(c, "deye-hp3") && c["deye-hp3"]["owns"] == json!(true)),
        "zwischendurch (reconcile) muss der besessene Stand veröffentlicht sein, war {calls:?}"
    );
    let last = calls.last().cloned().unwrap_or(Value::Null);
    assert!(last.is_null(), "der letzte Wert muss der Stand nach dem Takt sein (Instanz entfernt → null), war {last}");
}

/// `release_all_raw`: Node veröffentlicht nach der Freigabe aller Aktuatoren. Der letzte Wert zeigt den Stand
/// nach der Freigabe (`owns: false`); `reconcile()` am Anfang hat noch den besessenen Stand veröffentlicht.
/// Ohne das `publish()` am Ende von `release_all_raw` ist der Test rot.
#[tokio::test]
async fn release_all_veroeffentlicht_den_stand_nach_der_freigabe() {
    let file = besitz_datei("release_status");
    let concrete: Arc<FakeOwned> =
        FakeOwned::new(file.clone(), json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-hp3"}}}));
    let dyn_env: Arc<dyn HostEnv> = concrete.clone();
    let host = BatteryActuatorHost::new(dyn_env);

    // Instanz anlegen (Resume aus dem Store); der Takt ändert den Besitz nicht.
    host.apply_setpoint_raw("deye-hp3", "gridSetpointW", 0.0, "test", &json!({})).await;
    let vorher = host.status_value();
    assert_eq!(vorher["deye-hp3"]["owns"], json!(true), "Voraussetzung: Besitz vor der Freigabe, war {vorher}");

    let r = host.release_all_raw("test").await;
    let _ = std::fs::remove_file(&file);
    assert!(r.get("deye-hp3").is_some(), "Freigabe muss die Instanz erreichen, war {r}");

    let calls = concrete.published();
    let last = calls.last().cloned().unwrap_or(Value::Null);
    assert_eq!(
        last["deye-hp3"]["owns"],
        json!(false),
        "der letzte veröffentlichte Wert muss den Stand nach der Freigabe enthalten, war {last}"
    );
}

/// Echter `Ctx`: Nach einer Aktion steht der Stand in der Scheibe `batteryActuators`; ein zweiter `CtxEnv`
/// (Scheibe schon beansprucht) hat keinen Schreiber und darf weder panicken noch die Scheibe verändern.
#[tokio::test]
async fn ctx_env_schreibt_die_scheibe_und_ein_zweiter_panickt_nicht() {
    use dvhub_actuators::host::CtxEnv;
    use dvhub_core::{Ctx, FakeClock, Paths, Slice};

    let dir = std::env::temp_dir().join(format!("dvhub_ctxenv_slice_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    let cfg_file = dir.join("config.json");
    std::fs::write(&cfg_file, json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-lp1"}}}).to_string())
        .expect("config");
    let loaded = dvhub_config::load_config_file(&cfg_file).expect("laden");
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(0)), Paths::for_tests(&dir));
    assert!(ctx.state.get(Slice::BatteryActuators).is_null(), "Scheibe muss vorher leer sein");

    let host = BatteryActuatorHost::new(Arc::new(CtxEnv::new(ctx.clone())));
    host.apply_setpoint_raw("deye-lp1", "gridSetpointW", 100.0, "test", &json!({})).await;
    let stand = ctx.state.get(Slice::BatteryActuators);
    assert!(has_status(&stand, "deye-lp1"), "die Scheibe muss {{deye-lp1: {{...actuator...}}}} tragen, war {stand}");

    // Zweiter Host auf demselben Ctx: der Schreiber ist vergeben → kein Panic, Scheibe bleibt unverändert.
    let zweiter = BatteryActuatorHost::new(Arc::new(CtxEnv::new(ctx.clone())));
    zweiter.tick_all().await;
    zweiter.apply_setpoint_raw("deye-lp1", "gridSetpointW", 100.0, "test", &json!({})).await;
    assert_eq!(*ctx.state.get(Slice::BatteryActuators), *stand, "der zweite Host darf die Scheibe nicht verändern");
    let _ = std::fs::remove_dir_all(&dir);
}
