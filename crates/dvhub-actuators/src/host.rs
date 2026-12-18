//! `services/inverter/battery-actuator-host.js` @84694cce — Rahmen der Akku-Aktuatoren: je emulate-Name eine Instanz
//! (Kern + Treiber bzw. gemeinsamer Regler) an genau einer Verbindung, der eine Schreibweg ans Tor (Gerät
//! `battery-<name>`), Sicherungsdatei je Aktuator (an die Verbindung gebunden), Abgleich mit der Config, verwaiste
//! Sicherungen, Not-Halt (genau eine Rücknahme), geordnetes Beenden.
//!
//! **Grenze zur Schale** ([`HostEnv`]): Config, Uhr, Not-Halt-Flagge, Messwerte (`batteryTelemetry`), Einspeise-/
//! Ladesperre, Meldungen, Modbus-Lesen und das Tor. Das Tor bekommt die Node-Form der Absicht (`device`, `point`,
//! `value`, `kind`, `action`, `tick`, `legacy: { fn, args }`); Richtlinie und Freigabe reisen als
//! `x-devicePolicies`/`x-release` mit. [`CtxEnv`] setzt das am echten `Ctx` um: `GatePort::set_device_policies`,
//! `set_release`, `admit_legacy_run` (Not-Halt-Rücknahme) und `submit_legacy` (A-P06-1); Lesen über
//! `ctx.ports.register_read` (`dvhub-read`), Messwerte aus den Scheiben `victron`/`meter`, Sperren aus `ctx.ports.control_state`.

use crate::battery_actuators::{BUILTIN_EMULATE, KNOWN, RegulatedActuator, configured_battery_actuators, list_battery_actuators};
use crate::battery_core::{BatteryCore, CoreDeps, Dep, Driver, Lv};
use crate::deye_lp1::DeyeLp1;
use crate::js::{JsError, JsResult, get, is_true, js_num, num, obj, path, to_js_string};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Gerätename im Tor je Aktuator.
pub fn gate_device(name: &str) -> String {
    format!("battery-{name}")
}

/// Richtlinie eines Aktuator-Punkts (`batteryActuatorPolicy`).
pub fn policy(device: &str) -> Value {
    json!({"class": "battery_grid", "resource": "batteryControl", "sink": device, "targetKind": "modbus", "neutral": {"kind": "restoreBefore"}})
}

/// `endpointKeyOf(cfg.victron)`.
pub fn endpoint_key(cfg: &Value) -> String {
    let v = get(cfg, "victron").cloned().unwrap_or(Value::Null);
    let s = |k| match get(&v, k) {
        None | Some(Value::Null) => String::new(),
        x => to_js_string(x),
    };
    format!("{}:{}:{}", s("host"), s("port"), s("unitId"))
}

/// `inverterReleaseState(cfg)`.
pub fn inverter_release_state(cfg: &Value) -> &'static str {
    match path(cfg, "writeSafety.ok") {
        Some(Value::Bool(false)) => {
            if path(cfg, "writeSafety.reason").and_then(Value::as_str) == Some("manufacturer_profile_error") {
                "profileInvalid"
            } else {
                "setupIncomplete"
            }
        }
        _ => "open",
    }
}

const SUNGROW_FORBIDDEN_WIRE: [u32; 2] = [13057, 13058];

/// Was die Schale dem Rahmen liefert.
#[async_trait]
pub trait HostEnv: Send + Sync {
    fn cfg(&self) -> Value;
    fn now(&self) -> f64;
    fn mono_now(&self) -> f64;
    /// `state.ctrl.discretionaryWritesPaused === true`.
    fn halted(&self) -> bool;
    /// `state.ctrl.pausedAt`.
    fn paused_at(&self) -> f64;
    /// `batteryTelemetry(state, cfg, { now, maxAgeMs })`.
    fn telemetry(&self, max_age_ms: Option<f64>) -> Value;
    /// `feedInBlockedNow(state)`.
    fn feed_in_blocked(&self) -> bool;
    /// `curtailmentChargeBlocked(state, now)`.
    fn charge_blocked(&self) -> bool;
    fn push_log(&self, event: &str, data: Value, level: Lv);
    /// Gerät nicht (sicher) erkannt → Fehlertext, dann schreibt kein Aktuator.
    fn device_gate(&self) -> Option<String> {
        None
    }
    /// Sicherungsdatei je Aktuator (`<DATA_DIR>/battery_actuator_<name>.json`); `None` = nur im Speicher.
    fn state_path_for(&self, _name: &str) -> Option<PathBuf> {
        None
    }
    /// Modbus lesen (`transport.mbRequest`) an der eingestellten Verbindung.
    async fn read(&self, fc: u8, address: u32, count: u32, unit_id: Option<u16>) -> JsResult<Vec<u16>>;
    /// Schreibabsicht ans Tor (Node-Form, siehe Moduldoku). `run_in_halt` = der Write gehört zu einer Freigabe, für
    /// die im Not-Halt ein Lauf zugelassen wurde (Node `gate.submit(op, { run })`). Antwort in Node-Form
    /// (`SubmitResult` mit `result` bzw. `error`, wie `unwrapLegacyWrite` sie liest).
    async fn gate_submit(&self, op: Value, run_in_halt: bool) -> JsResult<Value>;
    /// Beginn einer Freigabe (`releaseWith`): im Not-Halt lässt Node hier den Lauf zu
    /// (`gate.admitLegacyRun(device, { inHalt: 'battery_actuator_release' })`).
    fn release_begin(&self, _device: &str, _halted: bool) {}
    /// Ende der Freigabe: der Lauf gilt nicht mehr.
    fn release_end(&self, _device: &str) {}
    /// Node `publish()` (`services/inverter/battery-actuator-host.js:206–213`): Stand der Aktuatoren
    /// veröffentlichen (`state.ctrl.batteryActuators = instances.size ? {name: act.status()} : null`). Vorgabe:
    /// nichts tun — Umgebungen ohne Scheiben-Schreiber bleiben unverändert.
    fn publish_status(&self, _v: Value) {}
}

// ----------------------------------------------------------------------------------------------- Sicherungsdatei --

struct Store {
    file: Option<PathBuf>,
    bound_key: String,
    mem: Mutex<Value>,
}

impl Store {
    fn load(&self, env: &dyn HostEnv, name: &str) -> Value {
        let Some(f) = &self.file else { return self.mem.lock().unwrap_or_else(PoisonError::into_inner).clone() };
        let text = match std::fs::read_to_string(f) {
            Ok(t) => t,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    env.push_log(
                        "battery_actuator_store_unreadable",
                        obj([("actuator", name.to_string().into()), ("error", e.to_string().into())]),
                        Lv::Error,
                    );
                }
                return Value::Null;
            }
        };
        let v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                env.push_log(
                    "battery_actuator_store_unreadable",
                    obj([("actuator", name.to_string().into()), ("error", e.to_string().into())]),
                    Lv::Error,
                );
                return Value::Null;
            }
        };
        if !v.is_object() {
            return Value::Null;
        }
        if let Some(k) = get(&v, "endpointKey").filter(|k| crate::js::js_truthy(Some(k)))
            && k.as_str() != Some(self.bound_key.as_str())
        {
            return Value::Null;
        }
        v
    }
    fn save(&self, v: Value) -> JsResult<()> {
        let Some(f) = &self.file else {
            *self.mem.lock().unwrap_or_else(PoisonError::into_inner) = v;
            return Ok(());
        };
        let mut m = v.as_object().cloned().unwrap_or_default();
        m.insert("endpointKey".into(), self.bound_key.clone().into());
        atomic_write(f, &Value::Object(m)).map_err(|e| JsError::new(e.to_string()))
    }
}

/// `atomicWriteControlState`: erst Hilfsdatei, dann umbenennen.
fn atomic_write(f: &std::path::Path, v: &Value) -> std::io::Result<()> {
    let tmp = f.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(v).unwrap_or_default())?;
    std::fs::rename(&tmp, f)
}

// ----------------------------------------------------------------------------------------------------- Instanzen --

enum Act {
    Core(BatteryCore),
    Reg(Box<RegulatedActuator>),
    Lp1(DeyeLp1),
}

impl Act {
    async fn apply_setpoint(&self, target: &str, value: f64, source: &str, opts: &Value) -> Value {
        match self {
            Self::Core(c) => c.apply_setpoint(target, &num(value), &source.into(), opts).await,
            Self::Reg(r) => r.apply_setpoint(target, &num(value), &source.into(), opts).await,
            Self::Lp1(l) => l.apply_setpoint(target),
        }
    }
    async fn tick(&self) {
        match self {
            Self::Core(c) => {
                c.tick().await;
            }
            Self::Reg(r) => {
                r.tick().await;
            }
            Self::Lp1(l) => {
                l.tick();
            }
        }
    }
    async fn release(&self, reason: &str) -> Value {
        match self {
            Self::Core(c) => c.release(reason).await,
            Self::Reg(r) => r.release(reason).await,
            Self::Lp1(l) => l.release(),
        }
    }
    fn abandon(&self, reason: &str) {
        match self {
            Self::Core(c) => c.abandon(Some(reason)),
            Self::Reg(r) => r.abandon(reason),
            Self::Lp1(_) => {}
        }
    }
    fn status(&self) -> Value {
        match self {
            Self::Core(c) => c.status(),
            Self::Reg(r) => r.status(),
            Self::Lp1(l) => l.status(),
        }
    }
}

struct Releasing {
    in_halt: bool,
}

struct InstState {
    points: BTreeSet<String>,
    seq: u64,
    op_seq: u64,
    releasing: Option<Releasing>,
    retired: bool,
}

struct Inst {
    name: String,
    device: String,
    endpoint_key: String,
    st: Mutex<InstState>,
    chain: tokio::sync::Mutex<()>,
    act: Mutex<Option<Arc<Act>>>,
}

impl Inst {
    fn s(&self) -> MutexGuard<'_, InstState> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn act(&self) -> Arc<Act> {
        #[allow(clippy::expect_used)]
        self.act.lock().unwrap_or_else(PoisonError::into_inner).clone().expect("Instanz ohne Aktuator")
    }
}

/// `deps` einer Instanz (Node `deps` in `instance(name)`).
struct InstDeps {
    env: Arc<dyn HostEnv>,
    inst: std::sync::Weak<Inst>,
    store: Store,
}

impl InstDeps {
    fn inst(&self) -> JsResult<Arc<Inst>> {
        self.inst.upgrade().ok_or_else(|| JsError::new("Instanz verworfen"))
    }
}

#[async_trait]
impl CoreDeps for InstDeps {
    fn has(&self, _d: Dep) -> bool {
        true
    }
    fn now(&self) -> f64 {
        self.env.now()
    }
    fn mono_now(&self) -> f64 {
        self.env.mono_now()
    }
    fn get_cfg(&self) -> Value {
        self.env.cfg()
    }
    fn is_halted(&self) -> JsResult<Value> {
        Ok(self.env.halted().into())
    }
    async fn telemetry(&self, opts: Value) -> JsResult<Value> {
        let m = get(&opts, "telemetryMaxAgeMs").map(|v| js_num(Some(v))).filter(|x| x.is_finite());
        Ok(self.env.telemetry(m))
    }
    fn feed_in_blocked(&self) -> JsResult<Value> {
        Ok(self.env.feed_in_blocked().into())
    }
    fn charge_blocked(&self) -> JsResult<Value> {
        Ok(self.env.charge_blocked().into())
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        self.env.push_log(event, data, level);
    }
    async fn read(&self, fc: Value, address: Value, count: Value, unit_id: Value) -> JsResult<Value> {
        let unit = match unit_id {
            Value::Number(n) => n.as_u64().map(|u| u as u16),
            _ => None,
        };
        let c = if count.is_null() || crate::battery_core::undef() == count { 1.0 } else { js_num(Some(&count)) };
        let r = self.env.read(js_num(Some(&fc)) as u8, js_num(Some(&address)) as u32, c as u32, unit).await?;
        Ok(crate::js::words_json(&r))
    }
    async fn submit(&self, op: Value) -> JsResult<Value> {
        let inst = self.inst()?;
        host_submit(&*self.env, &inst, &op).await
    }
    fn store_load(&self) -> JsResult<Value> {
        let name = self.inst.upgrade().map(|i| i.name.clone()).unwrap_or_default();
        Ok(self.store.load(&*self.env, &name))
    }
    fn store_save(&self, v: Value) -> JsResult<()> {
        self.store.save(v)
    }
    fn store_persistent(&self) -> bool {
        self.store.file.is_some()
    }
}

/// `submit({ point, value, source, fn, args, keepalive, restore })` des Hosts.
async fn host_submit(env: &dyn HostEnv, inst: &Inst, op: &Value) -> JsResult<Value> {
    let name = &inst.name;
    let cfg = env.cfg();
    let point = get(op, "point")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| JsError::new(format!("{name}: submit ohne point")))?;
    let f = get(op, "fn").and_then(Value::as_str).unwrap_or_default();
    if f != "mbWriteSingle" && f != "mbWriteMultiple" {
        return Err(JsError::new(format!("{name}: unbekannte Schreibfunktion {f}")));
    }
    let v = cfg.get("victron").cloned().unwrap_or(Value::Null);
    let mut a0 = Map::new();
    for k in ["host", "port", "unitId", "timeoutMs"] {
        a0.insert(k.into(), get(&v, k).cloned().unwrap_or(Value::Null));
    }
    if let Some(Value::Object(a)) = get(op, "args").and_then(|a| a.get(0)) {
        for (k, x) in a {
            a0.insert(k.clone(), x.clone());
        }
    }
    let address = js_num(a0.get("address"));
    if get(&cfg, "manufacturer").and_then(Value::as_str) == Some("sungrow") && SUNGROW_FORBIDDEN_WIRE.contains(&(address as u32)) {
        return Err(JsError::new(format!("{name}: Sungrow-Register {address} (Min-/Max-SoC) schreibt DVhub nie (H-8)")));
    }
    if endpoint_key(&cfg) != inst.endpoint_key {
        return Err(JsError::coded(
            "endpoint_changed",
            format!("{name}: Verbindung geändert — kein Write an das neue Gerät mit Werten des alten"),
        ));
    }
    let is_halted = env.halted();
    let (rel, rel_in_halt) = {
        let s = inst.s();
        (s.releasing.is_some(), s.releasing.as_ref().is_some_and(|r| r.in_halt))
    };
    if path(&cfg, "writeSafety.ok") == Some(&Value::Bool(false)) && !(rel && is_halted && inverter_release_state(&cfg) == "profileInvalid")
    {
        let r = path(&cfg, "writeSafety.reason")
            .filter(|r| crate::js::js_truthy(Some(r)))
            .map_or("config_invalid".to_string(), |r| to_js_string(Some(r)));
        return Err(JsError::coded("config_unsafe", format!("config_unsafe_{r}")));
    }
    if is_halted && !(rel && rel_in_halt) {
        return Err(JsError::coded("emergency_stop_active", "emergency_stop_active"));
    }
    let new_point = inst.s().points.insert(point.to_string());
    let restoring = rel || is_true(get(op, "restore"));
    let keepalive = is_true(get(op, "keepalive"));
    let (action, kind) = if restoring {
        if is_halted { ("haltNeutralize", "neutralize") } else { ("autoRestore", "restore") }
    } else if keepalive {
        ("keepalive", "keepalive")
    } else {
        ("command", "write")
    };
    let op_seq = {
        let mut s = inst.s();
        s.op_seq += 1;
        s.op_seq
    };
    let value = js_num(get(op, "value"));
    let source = get(op, "source").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(name);
    let mut gop = Map::new();
    gop.insert("device".into(), inst.device.clone().into());
    gop.insert("point".into(), point.into());
    gop.insert("value".into(), num(if value.is_finite() { value } else { 0.0 }));
    gop.insert("source".into(), source.into());
    gop.insert("kind".into(), kind.into());
    gop.insert("action".into(), action.into());
    gop.insert("lease".into(), Value::Null);
    gop.insert("constraints".into(), json!({"set": {}, "caps": {}, "enforcedBy": []}));
    gop.insert("validUntilMs".into(), Value::Null);
    gop.insert("tick".into(), json!({"loop": if rel && is_halted { "event" } else { "eval" }, "seq": op_seq}));
    gop.insert("step".into(), 0.into());
    gop.insert("legacy".into(), json!({"sink": inst.device, "fn": f, "args": [Value::Object(a0)]}));
    // Richtlinie und Freigabestand reisen mit, bis das Rust-Tor setDevicePolicies/setRelease hat.
    if new_point {
        let pts = inst.s().points.clone();
        let pol: Map<String, Value> = pts.into_iter().map(|p| (p, policy(&inst.device))).collect();
        gop.insert("x-devicePolicies".into(), Value::Object(pol));
    }
    gop.insert("x-release".into(), inverter_release_state(&cfg).into());
    // Node: `gate.submit(op, rel?.run ? { run: rel.run } : undefined)` – der Lauf wurde am Beginn der Freigabe im
    // Not-Halt zugelassen.
    let res = env.gate_submit(Value::Object(gop), rel && rel_in_halt).await?;
    unwrap_legacy_write(&res, &inst.device, point, f)
}

/// `unwrapLegacyWrite(res, op)` (`services/gate/legacy.js:224`): Senkenfehler → derselbe Fehler, Senken-Rückgabe →
/// Rückgabe; Lese-Modus → `ReadOnlyViolation` (`DVHUB_READ_ONLY`); jede andere Sperre oder Auslassung →
/// `GateBlockedError` (`gate_blocked`).
pub fn unwrap_legacy_write(res: &Value, device: &str, point: &str, f: &str) -> JsResult<Value> {
    let Some(o) = res.as_object() else { return Err(JsError::new("gate: keine Antwort")) };
    if let Some(e) = o.get("error") {
        let msg = e.get("message").map_or_else(|| to_js_string(Some(e)), |m| to_js_string(Some(m)));
        let mut err = JsError::new(msg);
        if let Some(c) = e.get("code").and_then(Value::as_str) {
            err.code = Some(c.to_string());
        }
        return Err(err);
    }
    if let Some(r) = o.get("result") {
        return Ok(r.clone());
    }
    let outcome = o.get("outcome").and_then(Value::as_str).unwrap_or("?");
    if outcome == "blocked_readonly" {
        let fc = if f == "mbWriteMultiple" { 16 } else { 6 };
        let mut e = JsError::coded("DVHUB_READ_ONLY", format!("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc={fc})"));
        e.name = "ReadOnlyViolation".into();
        return Err(e);
    }
    let detail = o.get("detail").and_then(Value::as_str).filter(|d| !d.is_empty());
    let mut e = JsError::coded(
        "gate_blocked",
        format!("Schreibtor: {outcome}{} {device}/{point}", detail.map_or(String::new(), |d| format!(" ({d})"))),
    )
    .with("outcome", outcome.into())
    .with("detail", detail.map_or(Value::Null, Into::into))
    .with("opId", o.get("opId").cloned().unwrap_or(Value::Null));
    e.name = "GateBlockedError".into();
    Err(e)
}

// ---------------------------------------------------------------------------------------------------------- Host --

/// `createBatteryActuatorHost(...)`.
pub struct BatteryActuatorHost {
    env: Arc<dyn HostEnv>,
    instances: Mutex<BTreeMap<String, Arc<Inst>>>,
    halt_done_for: Mutex<Option<f64>>,
    orphan_logged: Mutex<BTreeSet<String>>,
}

/// Hat das Verzeichnis diesen Namen (nicht `sungrow-ems`)?
pub fn supports(name: &str) -> bool {
    !BUILTIN_EMULATE.contains(&name) && KNOWN.contains(&name)
}

fn make_act(name: &str, deps: Arc<InstDeps>) -> Option<Act> {
    use crate::{
        alphaess_smile, deye_hp3, deye_lv, goodwe_et, growatt_sph, huawei_sun2000, kostal_plenticore, sofar, solaredge_storedge, solax_g4,
        solis,
    };
    let d: Arc<dyn CoreDeps> = deps.clone();
    let core = |drv: Driver| BatteryCore::new(Some(name), Arc::clone(&d), drv).ok().map(Act::Core);
    match name {
        "deye-hp3" => core(Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3()))),
        "deye-lv" => core(Driver::A(Arc::new(deye_lv::driver()))),
        "solax-g4" => core(Driver::A(Arc::new(solax_g4::SolaxG4::new()))),
        "growatt-sph" => core(Driver::A(Arc::new(growatt_sph::GrowattSph::new()))),
        "huawei-sun2000" => core(Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000))),
        "solaredge-storedge" => core(Driver::P(Arc::new(solaredge_storedge::SolaredgeStoredge))),
        "kostal-plenticore" => core(Driver::P(Arc::new(kostal_plenticore::KostalPlenticore))),
        "goodwe-et" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(goodwe_et::GoodweEt))))),
        "alphaess-smile" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(alphaess_smile::AlphaessSmile))))),
        "sofar" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(sofar::Sofar))))),
        "solis" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(solis::Solis))))),
        "deye-lp1" => {
            let env = Arc::clone(&deps.env);
            Some(Act::Lp1(DeyeLp1::new(Box::new(move |e, data, l| env.push_log(e, data, l)))))
        }
        _ => None,
    }
}

impl BatteryActuatorHost {
    pub fn new(env: Arc<dyn HostEnv>) -> Self {
        Self { env, instances: Mutex::new(BTreeMap::new()), halt_done_for: Mutex::new(None), orphan_logged: Mutex::new(BTreeSet::new()) }
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Inst>>> {
        self.instances.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn instance(&self, name: &str) -> Option<Arc<Inst>> {
        if let Some(i) = self.map().get(name) {
            return Some(Arc::clone(i));
        }
        if !supports(name) {
            return None;
        }
        let cfg = self.env.cfg();
        let key = endpoint_key(&cfg);
        let inst = Arc::new(Inst {
            name: name.to_string(),
            device: gate_device(name),
            endpoint_key: key.clone(),
            st: Mutex::new(InstState { points: BTreeSet::new(), seq: 0, op_seq: 0, releasing: None, retired: false }),
            chain: tokio::sync::Mutex::new(()),
            act: Mutex::new(None),
        });
        let deps = Arc::new(InstDeps {
            env: Arc::clone(&self.env),
            inst: Arc::downgrade(&inst),
            store: Store { file: self.env.state_path_for(name), bound_key: key, mem: Mutex::new(Value::Null) },
        });
        let act = make_act(name, deps)?;
        *inst.act.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(act));
        // Eintragen und Zurückgeben in einem Schritt unter der Sperre: Regeltakt und Sekundentakt dürfen nie zwei
        // Instanzen mit getrenntem Besitzstand erzeugen (Befund P1 03-aktoren; Node trägt synchron ein).
        let mut m = self.map();
        if let Some(i) = m.get(name) {
            return Some(Arc::clone(i));
        }
        m.insert(name.to_string(), Arc::clone(&inst));
        Some(inst)
    }

    /// Node `publish()` (`battery-actuator-host.js:206–213`): den Stand der Aktuatoren veröffentlichen (Node
    /// schreibt `state.ctrl.batteryActuators`, hier die eigene Scheibe `batteryActuators`); ohne Instanz `null`.
    fn publish(&self) {
        self.env.publish_status(self.status_value());
    }

    /// Instanzen mit der Config abgleichen: Verbindung gewechselt → ohne Write verwerfen; nicht mehr konfiguriert →
    /// `retired` (gibt im nächsten Takt frei).
    fn reconcile(&self) {
        let cfg = self.env.cfg();
        let key = endpoint_key(&cfg);
        let wanted: BTreeSet<String> = configured_battery_actuators(&cfg).into_iter().collect();
        {
            let mut m = self.map();
            let names: Vec<String> = m.keys().cloned().collect();
            for n in names {
                let Some(inst) = m.get(&n).cloned() else { continue };
                if inst.endpoint_key != key {
                    inst.act().abandon("endpoint_changed");
                    m.remove(&n);
                    continue;
                }
                inst.s().retired = !wanted.contains(&n);
            }
        }
        self.publish();
    }

    async fn release_with(&self, inst: &Arc<Inst>, reason: &str) -> Value {
        let _g = inst.chain.lock().await;
        let halted = self.env.halted();
        self.env.release_begin(&inst.device, halted);
        inst.s().releasing = Some(Releasing { in_halt: halted });
        let r = inst.act().release(reason).await;
        inst.s().releasing = None;
        self.env.release_end(&inst.device);
        r
    }

    /// `applySetpoint(name, target, value, source, opts)`.
    pub async fn apply_setpoint_raw(&self, name: &str, target: &str, value: f64, source: &str, opts: &Value) -> Value {
        self.reconcile();
        let Some(inst) = self.instance(name) else {
            self.publish();
            return obj([("ok", false.into()), ("error", format!("unsupported emulate: {name}").into())]);
        };
        inst.s().seq += 1;
        let _g = inst.chain.lock().await;
        if self.env.halted() {
            self.publish();
            return obj([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
        }
        let r = inst.act().apply_setpoint(target, value, source, opts).await;
        self.publish();
        r
    }

    /// Zähler angenommener Sollwerte (`acceptSeq`).
    pub fn accept_seq_of(&self, name: &str) -> u64 {
        self.map().get(name).map_or(0, |i| i.s().seq)
    }

    /// `revoke(name, reason, { unlessAcceptedAfter })`.
    pub async fn revoke_raw(&self, name: &str, reason: &str, unless_accepted_after: Option<u64>) -> Value {
        self.reconcile();
        let inst = self.map().get(name).cloned();
        let Some(inst) = inst else {
            self.publish();
            return obj([("ok", true.into()), ("skipped", true.into())]);
        };
        if self.env.halted() {
            self.publish();
            return obj([("ok", true.into()), ("skipped", true.into())]);
        }
        if let Some(u) = unless_accepted_after
            && inst.s().seq > u
        {
            self.publish();
            return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "newer_setpoint".into())]);
        }
        if let Some(e) = self.env.device_gate() {
            self.publish();
            return obj([("ok", false.into()), ("skipped", true.into()), ("error", e.into())]);
        }
        let r = self.release_with(&inst, &format!("rejected:{reason}")).await;
        let mut m = r.as_object().cloned().unwrap_or_default();
        m.insert("revoked".into(), true.into());
        self.publish();
        Value::Object(m)
    }

    /// Besitz aus einem früheren Lauf, dessen Aktuator nicht mehr konfiguriert ist.
    fn adopt_orphans(&self, cfg: &Value) {
        let wanted: BTreeSet<String> = configured_battery_actuators(cfg).into_iter().collect();
        let key = endpoint_key(cfg);
        for n in list_battery_actuators() {
            if wanted.contains(n) || self.map().contains_key(n) {
                continue;
            }
            let Some(file) = self.env.state_path_for(n) else { return };
            let v: Value = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            if !v.is_object() || !(is_true(get(&v, "owns")) || is_true(get(&v, "owned")) || crate::js::js_truthy(get(&v, "pendingRestore")))
            {
                continue;
            }
            let ek = get(&v, "endpointKey").and_then(Value::as_str).filter(|s| !s.is_empty());
            if get(cfg, "manufacturer").and_then(Value::as_str) == Some(n) && ek.is_none_or(|k| k == key) {
                self.instance(n);
                continue;
            }
            if !self.orphan_logged.lock().unwrap_or_else(PoisonError::into_inner).insert(n.to_string()) {
                continue;
            }
            self.env.push_log(
                "battery_actuator_orphan",
                obj([
                    ("actuator", n.into()),
                    ("endpointKey", ek.map_or(Value::Null, Value::from)),
                    (
                        "text",
                        format!("DVhub hatte den Akku über „{n}“ gesteuert, das Profil ist jetzt ein anderes. DVhub schreibt keine Register eines anderen Herstellers. Bitte am Gerät prüfen, ob es wieder selbst regelt (Hersteller-App).").into(),
                    ),
                ]),
                Lv::Warn,
            );
        }
    }

    /// Takt: Regeln, Lebenszeichen, Freigabe abgelaufener Sollwerte.
    pub async fn tick_all(&self) {
        if self.env.halted() {
            self.publish();
            return;
        }
        self.reconcile();
        for n in configured_battery_actuators(&self.env.cfg()) {
            self.instance(&n);
        }
        self.adopt_orphans(&self.env.cfg());
        self.reconcile();
        let gate_err = self.env.device_gate();
        let insts: Vec<Arc<Inst>> = self.map().values().cloned().collect();
        for inst in insts {
            if gate_err.is_some() {
                continue;
            }
            if inst.s().retired {
                let r = self.release_with(&inst, "deconfigured").await;
                if get(&r, "ok") != Some(&Value::Bool(false)) && !is_true(get(&inst.act().status(), "owns")) {
                    self.map().remove(&inst.name);
                }
                continue;
            }
            let _g = inst.chain.lock().await;
            if self.env.halted() {
                continue;
            }
            inst.act().tick().await;
        }
        self.publish();
    }

    /// Not-Halt-Eintritt: jeder Aktuator gibt EINMAL frei, danach schreibt keiner mehr.
    pub async fn emergency_stop(&self) -> Value {
        let paused_at = self.env.paused_at();
        {
            let mut d = self.halt_done_for.lock().unwrap_or_else(PoisonError::into_inner);
            if *d == Some(paused_at) {
                return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "already_done".into())]);
            }
            *d = Some(paused_at);
        }
        self.reconcile();
        for n in configured_battery_actuators(&self.env.cfg()) {
            self.instance(&n);
        }
        let insts: Vec<Arc<Inst>> = self.map().values().cloned().collect();
        if insts.is_empty() {
            self.publish();
            return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "none".into())]);
        }
        let gate_err = self.env.device_gate();
        let mut results = Map::new();
        let mut ok = true;
        for inst in insts {
            if let Some(e) = &gate_err {
                let owns = is_true(get(&inst.act().status(), "owns"));
                results.insert(
                    inst.name.clone(),
                    if owns {
                        obj([("ok", false.into()), ("sent", false.into()), ("error", e.clone().into())])
                    } else {
                        obj([("ok", true.into()), ("skipped", true.into()), ("reason", "not_owned".into())])
                    },
                );
                ok &= !owns;
                continue;
            }
            let r = self.release_with(&inst, "emergency_stop").await;
            ok &= get(&r, "ok") != Some(&Value::Bool(false));
            results.insert(inst.name.clone(), r);
        }
        // Node `services/inverter/battery-actuator-host.js:352`: `publish()` am Ende des Not-Halts — nach der
        // Release-Schleife, vor dem Rückgabezweig (Reihenfolge, Tor und Ergebnis bleiben unverändert).
        self.publish();
        if ok {
            return obj([("ok", true.into()), ("actuators", Value::Object(results))]);
        }
        let err: Vec<String> = results
            .iter()
            .filter(|(_, r)| get(r, "ok") == Some(&Value::Bool(false)))
            .map(|(n, r)| format!("{n}: {}", to_js_string(get(r, "error"))))
            .collect();
        obj([("ok", false.into()), ("error", err.join("; ").into()), ("actuators", Value::Object(results))])
    }

    /// Geordnetes Beenden: jeder Aktuator gibt frei, solange der Transport noch lebt.
    pub async fn release_all_raw(&self, reason: &str) -> Value {
        self.reconcile();
        let gate_err = self.env.device_gate();
        let insts: Vec<Arc<Inst>> = self.map().values().cloned().collect();
        let mut out = Map::new();
        for inst in insts {
            if self.env.halted() {
                out.insert(
                    inst.name.clone(),
                    obj([("ok", true.into()), ("skipped", true.into()), ("reason", "emergency_stop_active".into())]),
                );
                continue;
            }
            if let Some(e) = &gate_err {
                out.insert(inst.name.clone(), obj([("ok", false.into()), ("skipped", true.into()), ("error", e.clone().into())]));
                continue;
            }
            out.insert(inst.name.clone(), self.release_with(&inst, reason).await);
        }
        self.publish();
        Value::Object(out)
    }

    /// `state.ctrl.batteryActuators` (Node `publish`): je Instanz ihr Stand; ohne Instanz `null`.
    pub fn status_value(&self) -> Value {
        let m = self.map();
        if m.is_empty() {
            return Value::Null;
        }
        Value::Object(m.iter().map(|(n, i)| (n.clone(), i.act().status())).collect())
    }
}

/// `applySetpoint`-Ergebnis in Port-Form (analog `dvhub_sungrow::service::apply_out`): Node
/// `schedule-eval.js:2543` `emsFailure = r?.blocked !== true` — nur `blocked` ist eine Abweisung; `deferred`
/// (Deye LP1 ohne Quelle) hält den Sollwert und unterdrückt das `control_write_error` über das eigene Feld,
/// `releasePending`/`deferred` wertet der Kern (`dvhub-kern`) selbst aus, ohne
/// `readError: true` (nur `readError` ist ein Lesefehler).
pub fn apply_out(r: &Value, seq: u64) -> dvhub_core::ports::actuators::ActuatorApply {
    dvhub_core::ports::actuators::ActuatorApply {
        ok: is_true(get(r, "ok")),
        blocked: is_true(get(r, "blocked")),
        read_error: is_true(get(r, "readError")),
        error: get(r, "error").filter(|e| !e.is_null()).map(|e| to_js_string(Some(e))),
        seq: Some(seq),
        release_pending: is_true(get(r, "releasePending")),
        deferred: is_true(get(r, "deferred")),
    }
}

#[async_trait]
impl dvhub_core::ports::actuators::BatteryActuator for BatteryActuatorHost {
    fn supports(&self, name: &str) -> bool {
        supports(name)
    }
    fn accept_seq(&self, name: &str) -> Option<u64> {
        Some(self.accept_seq_of(name))
    }
    async fn apply_setpoint(
        &self,
        name: &str,
        target: dvhub_core::ports::actuators::BatteryTarget,
        value: f64,
        source: &str,
        opts: dvhub_core::ports::actuators::ApplyOptions,
    ) -> dvhub_core::ports::actuators::ActuatorApply {
        let t = serde_json::to_value(target).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        let o =
            json!({"noGridCharge": opts.no_grid_charge, "releaseForFloor": opts.release_for_floor, "eosGridCharge": opts.eos_grid_charge});
        let r = self.apply_setpoint_raw(name, &t, value, source, &o).await;
        apply_out(&r, self.accept_seq_of(name))
    }
    async fn revoke(&self, name: &str, reason: &str, unless_accepted_after: Option<u64>) -> dvhub_core::ports::actuators::Revoke {
        let r = self.revoke_raw(name, reason, unless_accepted_after).await;
        dvhub_core::ports::actuators::Revoke { revoked: is_true(get(&r, "revoked")), idle: is_true(get(&r, "idle")) }
    }
    async fn tick(&self) {
        self.tick_all().await;
    }
    async fn release_all(&self, reason: &str) {
        if reason == "emergency_stop" {
            self.emergency_stop().await;
        } else {
            self.release_all_raw(reason).await;
        }
    }
    /// Node `control-commands.js:239` `devices.batteryActuators = await ctx.batteryActuators?.emergencyStop?.()`: das
    /// Host-Ergebnis (auch `{ok:true, skipped:true, reason:'none'}` ohne Instanz); `ok:false` protokolliert der Kern.
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        vec![("batteryActuators".into(), BatteryActuatorHost::emergency_stop(self).await)]
    }
    fn status(&self) -> Vec<dvhub_core::ports::actuators::ActuatorStatus> {
        let v = self.status_value();
        let Some(m) = v.as_object() else { return Vec::new() };
        m.iter()
            .map(|(n, s)| {
                let mut detail = s.as_object().cloned().unwrap_or_default();
                detail.remove("actuator");
                let owns = detail.remove("owns").is_some_and(|o| o == Value::Bool(true));
                dvhub_core::ports::actuators::ActuatorStatus { actuator: n.clone(), owns, detail }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schluessel_und_freigabe() {
        assert_eq!(endpoint_key(&json!({"victron": {"host": "10.0.0.5", "port": 502, "unitId": 1}})), "10.0.0.5:502:1");
        assert_eq!(endpoint_key(&json!({})), "::");
        assert_eq!(
            inverter_release_state(&json!({"writeSafety": {"ok": false, "reason": "manufacturer_profile_error"}})),
            "profileInvalid"
        );
        assert_eq!(inverter_release_state(&json!({"writeSafety": {"ok": false}})), "setupIncomplete");
        assert_eq!(inverter_release_state(&json!({})), "open");
        assert!(supports("solis"));
        assert!(!supports("sungrow-ems"));
        assert_eq!(gate_device("solis"), "battery-solis");
    }

    /// Die Port-Abbildung liest `releasePending`/`deferred` nur über die
    /// eigenen Felder. Ein Ergebnis `{ok:true, blocked:false, releasePending:true, deferred:true}` darf deshalb
    /// weder `blocked` noch `read_error` tragen (der Kern wertet beide Felder selbst aus).
    #[test]
    fn deferred_und_release_pending_sind_kein_blocked() {
        let a = apply_out(&json!({ "ok": true, "blocked": false, "releasePending": true, "deferred": true }), 4);
        assert!(a.ok);
        assert!(!a.blocked);
        assert!(!a.read_error);
        assert!(a.release_pending);
        assert!(a.deferred);
        assert_eq!(a.seq, Some(4));
        assert_eq!(a.error, None);
    }
}

// ------------------------------------------------------------------------------------------------ Schale (Dienst) --

/// Richtlinie eines Aktuator-Punkts als Tor-Typ (`batteryActuatorPolicy`: Stufe `battery_grid`, Ressource
/// `batteryControl`, Modbus, Rücknahme auf den Wert vor DVhub ohne Ersatzwert). Die Draht-Kodierung bringt die
/// Roh-Register-Absicht selbst mit (`write: None`).
pub fn gate_policy() -> dvhub_gate::PointPolicy {
    use dvhub_gate::policy::{DEFAULT_ORDER, NeutralPolicy, RES_BATTERY, TargetClass};
    dvhub_gate::PointPolicy {
        class: TargetClass::BatteryGrid,
        resource: RES_BATTERY.to_string(),
        order: DEFAULT_ORDER,
        neutral: NeutralPolicy::RestoreBefore { fallback: None },
        tolerance: 0.0,
        unit: None,
        target_kind: dvhub_record::write::TargetKind::Modbus,
        write: None,
        floor: false,
    }
}

/// `inverterReleaseState(cfg)` als Tor-Typ.
pub fn release_state(s: &str) -> dvhub_gate::ReleaseState {
    use dvhub_gate::ReleaseState as R;
    match s {
        "open" => R::Open,
        "profileInvalid" => R::ProfileInvalid,
        "notIdentified" => R::NotIdentified,
        "identityMismatch" => R::IdentityMismatch,
        _ => R::SetupIncomplete,
    }
}

/// Node-Form der Absicht (wie `host_submit` sie baut) → Tor-Absicht + Draht-Teil. Fehler = Formfehler (Node
/// `validateOp` wirft TypeError).
pub fn legacy_parts(op: &Value) -> JsResult<(dvhub_gate::GateOp, dvhub_core::LegacyWire)> {
    use dvhub_core::{LegacyFn, LegacyWire};
    let mut o = op.as_object().cloned().unwrap_or_default();
    o.retain(|k, _| !k.starts_with("x-"));
    let legacy = o.remove("legacy").unwrap_or(Value::Null);
    let gop = dvhub_gate::GateOp::from_json(&Value::Object(o)).map_err(|f| JsError::new(format!("gate op: {f}")))?;
    let a0 = path(&legacy, "args").and_then(|a| a.get(0)).cloned().unwrap_or(Value::Null);
    let u16_of = |v: Option<&Value>| -> Option<u16> {
        let x = js_num(v);
        (x.is_finite() && x.fract() == 0.0 && (0.0..=65535.0).contains(&x)).then_some(x as u16)
    };
    let address = u16_of(get(&a0, "address")).ok_or_else(|| JsError::new("gate op: legacy.args.address"))?;
    let (func, words) = match get(&legacy, "fn").and_then(Value::as_str) {
        Some("mbWriteMultiple") => {
            let ws = get(&a0, "values").and_then(Value::as_array).ok_or_else(|| JsError::new("gate op: legacy.args.values"))?;
            let ws: Option<Vec<u16>> = ws.iter().map(|w| u16_of(Some(w))).collect();
            (LegacyFn::WriteRegisters, ws.ok_or_else(|| JsError::new("gate op: legacy.args.values"))?)
        }
        Some("mbWriteSingle") => {
            let w = u16_of(get(&a0, "value")).ok_or_else(|| JsError::new("gate op: legacy.args.value"))?;
            (LegacyFn::WriteSingle, vec![w])
        }
        f => return Err(JsError::new(format!("gate op: legacy.fn {}", f.unwrap_or("?")))),
    };
    let unit = {
        let x = js_num(get(&a0, "unitId"));
        (x.is_finite() && x.fract() == 0.0 && (0.0..=255.0).contains(&x)).then_some(x as u8)
    };
    // Verbindung aus demselben Konfig-Stand wie der Wert (`host_submit`), nicht die beim Senden gerade gültige.
    let target = dvhub_core::LegacyTarget::from_json(&a0);
    Ok((gop, LegacyWire { func, address: address.into(), words, unit, target }))
}

/// `SubmitResult` → Node-Form, wie `unwrapLegacyWrite` sie liest: `result` nach erfolgreicher Zustellung (Node:
/// Rückgabe der Senke), `error` bei Senkenfehler.
pub fn submit_result_json(r: &dvhub_gate::SubmitResult) -> Value {
    let mut v = r.node_json();
    if let Value::Object(m) = &mut v {
        if let Some(e) = &r.error {
            m.insert("error".into(), e.clone().into());
        } else if r.outcome == dvhub_record::write::Outcome::Ok {
            m.insert("result".into(), Value::Null);
        }
    }
    v
}

/// [`HostEnv`] über den Kontext der Schale (Node: `createBatteryActuatorHost({ state, getCfg, transport, gate, … })`
/// in `server.js`).
/// * Tor: `x-devicePolicies` → `GatePort::set_device_policies` (nur bei neuem Punkt), `x-release` →
///   `set_release`, die Absicht → `submit_legacy` (bis der Roh-Register-Weg am Tor nachgezogen ist: `legacy_not_ported`, nichts
///   auf dem Draht). Not-Halt-Rücknahme: Lauf über `admit_legacy_run` am Beginn der Freigabe.
/// * Modbus-Lesen: `ctx.ports.register_read` (`dvhub-read`, Ziel = konfiguriertes Gerät des Pollers).
/// * Messwerte: [`crate::battery_actuators::battery_telemetry`] über die Scheiben `victron` (`fieldUpdatedAt` je
///   Feld) und `meter` (`dvhub-read`).
/// * Einspeise-/Ladesperre, Pausenzeit: `ctx.ports.control_state` (`dvhub-kern`).
pub struct CtxEnv {
    ctx: dvhub_core::Ctx,
    start: std::time::Instant,
    runs: Mutex<BTreeMap<String, dvhub_core::LegacyRun>>,
    /// Scheibe `batteryActuators` für das Node-`publish` (`dvhub-actuators` ist der Besitzer); `None`, wenn die Scheibe schon
    /// einen Schreiber hat.
    statuses: Option<dvhub_core::SliceWriter>,
}

impl CtxEnv {
    pub fn new(ctx: dvhub_core::Ctx) -> Self {
        let start = ctx.clock.mono();
        let statuses = ctx.state.writer(dvhub_core::Slice::BatteryActuators).ok();
        Self { ctx, start, runs: Mutex::new(BTreeMap::new()), statuses }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn port_error(e: dvhub_core::PortError) -> JsError {
    use dvhub_core::PortError as P;
    match e {
        P::Rejected { message: Some(m), code } => JsError::coded(&code, m),
        P::Rejected { code, message: None } => JsError::coded(&code, code.clone()),
        P::Timeout => JsError::coded("ETIMEDOUT", "Modbus timeout"),
        e => JsError::new(e.to_string()),
    }
}

#[async_trait]
impl HostEnv for CtxEnv {
    fn cfg(&self) -> Value {
        self.ctx.config.current().effective_config.clone()
    }
    fn now(&self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono_now(&self) -> f64 {
        // Monotone Millisekunden seit dem Start des Dienstes (nur Abstände zählen).
        self.ctx.clock.mono().saturating_duration_since(self.start).as_secs_f64() * 1000.0
    }
    fn halted(&self) -> bool {
        self.ctx.gate.is_halted()
    }
    fn paused_at(&self) -> f64 {
        self.ctx.ports.control_state.get().flags().paused_at_ms.map_or(0.0, |t| t as f64)
    }
    fn telemetry(&self, max_age_ms: Option<f64>) -> Value {
        use dvhub_core::Slice;
        let v = self.ctx.state.get(Slice::Victron);
        let m = self.ctx.state.get(Slice::Meter);
        crate::battery_actuators::battery_telemetry(
            &v,
            &m,
            &self.cfg(),
            self.now(),
            max_age_ms.unwrap_or(crate::battery_actuators::TELEMETRY_MAX_AGE_MS),
        )
    }
    fn feed_in_blocked(&self) -> bool {
        self.ctx.ports.control_state.get().flags().feed_in_blocked
    }
    fn charge_blocked(&self) -> bool {
        self.ctx.ports.control_state.get().flags().charge_blocked
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        use dvhub_core::events::Severity;
        let sev = match level {
            Lv::Error => Severity::Error,
            Lv::Warn => Severity::Warn,
            _ => Severity::Info,
        };
        self.ctx.events.push(event, data, sev);
    }
    fn device_gate(&self) -> Option<String> {
        self.ctx.ports.control_state.get().device_gate(&self.cfg())
    }
    fn state_path_for(&self, name: &str) -> Option<PathBuf> {
        Some(self.ctx.paths.data_dir.join(format!("battery_actuator_{name}.json")))
    }
    async fn read(&self, fc: u8, address: u32, count: u32, unit: Option<u16>) -> JsResult<Vec<u16>> {
        use dvhub_core::ports::RegisterReadRequest;
        let address = u16::try_from(address).map_err(|_| JsError::new(format!("Register {address} außerhalb 0–65535")))?;
        let quantity = u16::try_from(count).map_err(|_| JsError::new(format!("{count} Register")))?;
        let unit_id = match unit {
            None => None,
            Some(u) => Some(u8::try_from(u).map_err(|_| JsError::new(format!("unitId {u}")))?),
        };
        let req = RegisterReadRequest { target: None, fc, address, quantity, unit_id, timeout_ms: None };
        self.ctx.ports.register_read.get().read(req).await.map_err(port_error)
    }
    async fn gate_submit(&self, op: Value, run_in_halt: bool) -> JsResult<Value> {
        let device = get(&op, "device").and_then(Value::as_str).unwrap_or_default().to_string();
        if let Some(Value::Object(pts)) = get(&op, "x-devicePolicies") {
            let pol = pts.keys().map(|p| (p.clone(), gate_policy())).collect();
            self.ctx.gate.set_device_policies(&device, pol).await.map_err(|e| JsError::new(format!("setDevicePolicies: {e:?}")))?;
        }
        if let Some(r) = get(&op, "x-release").and_then(Value::as_str) {
            self.ctx.gate.set_release(&device, release_state(r));
        }
        let (gop, wire) = legacy_parts(&op)?;
        let run = if run_in_halt { lock(&self.runs).get(&device).cloned() } else { None };
        let res = self.ctx.gate.submit_legacy(gop, wire, run.as_ref()).await;
        Ok(submit_result_json(&res))
    }
    fn release_begin(&self, device: &str, halted: bool) {
        if halted {
            let run = self.ctx.gate.admit_legacy_run(device, Some("battery_actuator_release"));
            lock(&self.runs).insert(device.to_string(), run);
        }
    }
    fn release_end(&self, device: &str) {
        lock(&self.runs).remove(device);
    }
    fn publish_status(&self, v: Value) {
        if let Some(w) = &self.statuses {
            w.set(v);
        }
    }
}

/// Dienst: setzt den Host in `ctx.ports.battery` ein; beim Herunterfahren (Stufe Release) gibt jeder Aktuator frei.
#[derive(Default)]
pub struct BatteryActuatorService {
    host: Mutex<Option<Arc<BatteryActuatorHost>>>,
}

#[async_trait]
impl dvhub_core::Service for BatteryActuatorService {
    fn name(&self) -> &'static str {
        "batteryActuators"
    }
    fn stop_stage(&self) -> dvhub_core::service::StopStage {
        dvhub_core::service::StopStage::Release
    }
    async fn start(self: Arc<Self>, ctx: dvhub_core::Ctx) -> anyhow::Result<()> {
        let host = Arc::new(BatteryActuatorHost::new(Arc::new(CtxEnv::new(ctx.clone()))));
        ctx.ports.battery.install(Arc::clone(&host) as Arc<dyn dvhub_core::ports::actuators::BatteryActuator>);
        *self.host.lock().unwrap_or_else(PoisonError::into_inner) = Some(host);
        Ok(())
    }
    async fn stop(&self) {
        let h = self.host.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(h) = h {
            h.release_all_raw("shutdown").await;
        }
    }
}

#[cfg(test)]
mod instanz_tests {
    use super::*;

    struct Leer;
    #[async_trait]
    impl HostEnv for Leer {
        fn cfg(&self) -> Value {
            json!({"victron": {"host": "127.0.0.1", "port": 502, "unitId": 1}})
        }
        fn now(&self) -> f64 {
            1.0
        }
        fn mono_now(&self) -> f64 {
            1.0
        }
        fn halted(&self) -> bool {
            false
        }
        fn paused_at(&self) -> f64 {
            0.0
        }
        fn telemetry(&self, _m: Option<f64>) -> Value {
            Value::Null
        }
        fn feed_in_blocked(&self) -> bool {
            false
        }
        fn charge_blocked(&self) -> bool {
            false
        }
        fn push_log(&self, _e: &str, _d: Value, _l: Lv) {}
        async fn read(&self, _fc: u8, _a: u32, _c: u32, _u: Option<u16>) -> JsResult<Vec<u16>> {
            Err(JsError::new("nicht da"))
        }
        async fn gate_submit(&self, _op: Value, _h: bool) -> JsResult<Value> {
            Err(JsError::new("nicht da"))
        }
    }

    /// Befund P1 03-aktoren: gleichzeitige Aufrufer bekommen genau eine Instanz je Name.
    #[test]
    fn gleichzeitige_aufrufer_teilen_eine_instanz() {
        for _ in 0..200 {
            let host = Arc::new(BatteryActuatorHost::new(Arc::new(Leer) as Arc<dyn HostEnv>));
            let barrier = Arc::new(std::sync::Barrier::new(8));
            let hs: Vec<_> = (0..8)
                .map(|_| {
                    let (h, b) = (Arc::clone(&host), Arc::clone(&barrier));
                    std::thread::spawn(move || {
                        b.wait();
                        h.instance("goodwe-et").expect("Instanz")
                    })
                })
                .collect();
            let got: Vec<Arc<Inst>> = hs.into_iter().map(|h| h.join().expect("join")).collect();
            assert!(got.iter().all(|i| Arc::ptr_eq(i, &got[0])), "mehrere Instanzen für denselben Namen");
            assert!(Arc::ptr_eq(&got[0], &host.instance("goodwe-et").expect("Instanz")));
        }
    }
}
