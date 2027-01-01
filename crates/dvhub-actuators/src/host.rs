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
use dvhub_core::ports::actuators::{RELEASE_OUTCOME_UNKNOWN, RELEASE_UNCONFIRMED};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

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

/// Schreibfunktion des LG-ESS-Aktuators in der Absicht (`fn`): kein Modbus, sondern HTTPS `PUT /v1/user/setting/batt`.
pub const LGESS_FN: &str = "lgessSetBatt";

/// Was die Schale dem Rahmen liefert.
#[async_trait]
pub trait HostEnv: Send + Sync {
    fn cfg(&self) -> dvhub_core::SharedConfig;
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
    /// Grid-Share-Sperre und Netzdecke (Rust-Zusatz).
    fn grid_guard(&self) -> crate::battery_core::GridGuard {
        crate::battery_core::GridGuard::default()
    }
    fn push_log(&self, event: &str, data: Value, level: Lv);
    /// Systemhinweis setzen (`Some`) oder entfernen.
    fn warning(&self, _id: &str, _message: Option<&str>) {}
    /// Gerät nicht (sicher) erkannt → Fehlertext, dann schreibt kein Aktuator.
    fn device_gate(&self) -> Option<String> {
        None
    }
    /// Frist, in der die gespeicherten Stände früherer Läufe gelesen sein müssen; sonst bleibt der Punkt offen und wird wiederholt.
    fn lookup_wait(&self) -> Duration {
        LOOKUP_WAIT
    }
    /// Sicherungsdatei je Aktuator (`<DATA_DIR>/battery_actuator_<name>.json`); `None` = nur im Speicher.
    fn state_path_for(&self, _name: &str) -> Option<PathBuf> {
        None
    }
    /// Modbus lesen (`transport.mbRequest`) an der eingestellten Verbindung.
    async fn read(&self, fc: u8, address: u32, count: u32, unit_id: Option<u16>) -> JsResult<Vec<u16>>;
    /// LG ESS über HTTPS lesen (`batt`: `{backupMode, backupSoc, autoCharge}`, `system`: `{pmsVersion, firmwarePatch}`) mit den
    /// Zugangsdaten der Config. Vorgabe: nicht angebunden.
    async fn lgess_read(&self, _what: &str) -> JsResult<Value> {
        Err(JsError::coded("lgess_unsupported", "LG-ESS-HTTPS ist an dieser Stelle nicht angebunden"))
    }
    /// Die drei Akku-Einstellungen über HTTPS setzen, **durchs Tor** (Vorprüfungen, Not-Halt, Lese-Modus, Ereignis) – Absicht in
    /// Node-Form wie bei [`Self::gate_submit`], aber ohne `legacy`; `settings` ist die geprüfte Nutzlast. Antwort in Node-Form.
    /// Vorgabe: nicht angebunden, nichts geht hinaus.
    async fn lgess_write(&self, _op: Value, _settings: (bool, u8, bool), _run_in_halt: bool) -> JsResult<Value> {
        Err(JsError::coded("lgess_unsupported", "LG-ESS-HTTPS ist an dieser Stelle nicht angebunden"))
    }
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
    /// Inhalt der Datei, den der Aufrufer schon gelesen hat (der Not-Halt liest mit Frist, bevor er den Aktuator anlegt). Gilt für das
    /// erste [`Store::load`].
    read: Mutex<Option<std::io::Result<Vec<u8>>>>,
}

impl Store {
    fn load(&self, env: &dyn HostEnv, name: &str) -> Value {
        // LG ESS fällt nie von selbst zurück: eine unlesbare Ablage darf nicht wie „keine Sicherung“ aussehen.
        let unreadable = || {
            if name == crate::lg_ess_http::NAME { json!({"actuator": name, "driverState": {"unreadable": true}}) } else { Value::Null }
        };
        let Some(f) = &self.file else { return self.mem.lock().unwrap_or_else(PoisonError::into_inner).clone() };
        let read = self.read.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_else(|| dvhub_core::durable::read(f));
        let text = match read.and_then(|b| String::from_utf8(b).map_err(std::io::Error::other)) {
            Ok(t) => t,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    env.push_log(
                        "battery_actuator_store_unreadable",
                        obj([("actuator", name.to_string().into()), ("error", e.to_string().into())]),
                        Lv::Error,
                    );
                    return unreadable();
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
                return unreadable();
            }
        };
        if !v.is_object() {
            return unreadable();
        }
        if let Some(k) = get(&v, "endpointKey").filter(|k| crate::js::js_truthy(Some(k)))
            && k.as_str() != Some(self.bound_key.as_str())
        {
            // Der Treiberzustand des LG bindet seine Sicherung selbst an das HTTPS-Gerät; er übersteht eine geänderte
            // Modbus-Verbindung (sonst sicherte DVhub danach seine eigenen Werte).
            if name == crate::lg_ess_http::NAME
                && let Some(ds) = get(&v, "driverState").filter(|d| d.is_object())
            {
                return json!({"actuator": name, "driverState": ds});
            }
            return Value::Null;
        }
        v
    }
    /// Hier liegen die Originalwerte des Akkus: Ein Schritt sendet erst, wenn sie sicher auf dem Datenträger sind. Kommt beim Warten der
    /// Not-Halt, scheitert der Schritt und gibt das Gerät frei. Die Rücknahme im Not-Halt (`releasing`) wartet nur kurz: das Gerät geht vor,
    /// der Stand wird nachgeholt. Fällt DVhub vorher aus, steht auf dem Datenträger noch der Besitz samt Sicherung, die Rückgabe wird
    /// also nur wiederholt.
    fn save(&self, v: Value, env: &dyn HostEnv, releasing: bool) -> JsResult<()> {
        let Some(f) = &self.file else {
            *self.mem.lock().unwrap_or_else(PoisonError::into_inner) = v;
            return Ok(());
        };
        match dvhub_core::durable::save(f, Some(self.text(v)), false, &|| env.halted().then_some(dvhub_core::durable::HALT_WAIT)) {
            Ok(dvhub_core::durable::Saved::Later) if !releasing => Err(JsError::new("Not-Halt, Zustand noch nicht gespeichert")),
            Ok(_) => Ok(()),
            Err(e) => Err(JsError::new(e.to_string())),
        }
    }
    fn later(&self, v: Value) {
        match &self.file {
            Some(f) => dvhub_core::durable::later(f, Some(self.text(v)), false, dvhub_core::durable::Flush::Full, |_| ()),
            None => *self.mem.lock().unwrap_or_else(PoisonError::into_inner) = v,
        }
    }
    fn text(&self, v: Value) -> Vec<u8> {
        let mut m = v.as_object().cloned().unwrap_or_default();
        m.insert("endpointKey".into(), self.bound_key.clone().into());
        serde_json::to_vec_pretty(&Value::Object(m)).unwrap_or_default()
    }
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
    /// Merkt Sollwerte und Rücknahmen nur vor (langsam getaktetes Gerät, `DriverP::deferred`)?
    fn deferred(&self) -> Option<&BatteryCore> {
        match self {
            Self::Core(c) if c.is_deferred() => Some(c),
            _ => None,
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
    /// Nacharbeit ohne Besitz (Rückgabe bestätigen, LG ESS); `true` = es steht noch etwas aus. Schreibt nie.
    async fn follow_up(&self) -> bool {
        match self {
            Self::Core(c) => c.follow_up().await,
            _ => false,
        }
    }
    async fn release(&self, reason: &str) -> Value {
        match self {
            Self::Core(c) => c.release(reason).await,
            Self::Reg(r) => r.release(reason).await,
            Self::Lp1(l) => l.release(),
        }
    }
    fn clear_warnings(&self) {
        if let Self::Reg(r) = self {
            r.clear_warnings();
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
    /// Letzte Rücknahme im Not-Halt noch offen (`release_is_open`), auch ohne Besitz.
    halt_open: bool,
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
    fn get_cfg(&self) -> dvhub_core::SharedConfig {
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
    fn grid_guard(&self) -> crate::battery_core::GridGuard {
        self.env.grid_guard()
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        self.env.push_log(event, data, level);
    }
    fn warning(&self, id: &str, message: Option<&str>) {
        self.env.warning(id, message);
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
    async fn lgess_read(&self, what: &str) -> JsResult<Value> {
        self.env.lgess_read(what).await
    }
    fn store_load(&self) -> JsResult<Value> {
        let name = self.inst.upgrade().map(|i| i.name.clone()).unwrap_or_default();
        Ok(self.store.load(&*self.env, &name))
    }
    fn store_save(&self, v: Value) -> JsResult<()> {
        let releasing = self.inst.upgrade().is_some_and(|i| i.s().releasing.as_ref().is_some_and(|r| r.in_halt));
        self.store.save(v, &*self.env, releasing)
    }
    fn store_reverted(&self, now: &dyn Fn() -> Value) {
        if self.env.halted() {
            self.store.later(now());
        }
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
    let lgess = f == LGESS_FN;
    if !lgess && f != "mbWriteSingle" && f != "mbWriteMultiple" {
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
    if !lgess && get(&cfg, "manufacturer").and_then(Value::as_str) == Some("sungrow") && SUNGROW_FORBIDDEN_WIRE.contains(&(address as u32))
    {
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
    let restoring = rel || is_true(get(op, "restore"));
    // LG ESS: beide Schalter des Betreibers am Tor-Eingang prüfen (sie können sich während der Probe geändert haben), bevor der
    // Punkt als angemeldet gilt. Die Rückgabe der Sicherung geht immer.
    if lgess && !restoring && !crate::lg_ess_http::authorized(&env.cfg()) {
        return Err(JsError::coded("lgess_control_disabled", format!("{name}: LG-Akku-Steuerung ist ausgeschaltet – nichts gesendet")));
    }
    let new_point = inst.s().points.insert(point.to_string());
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
    if !lgess {
        gop.insert("legacy".into(), json!({"sink": inst.device, "fn": f, "args": [Value::Object(a0)]}));
    }
    // Richtlinie und Freigabestand reisen mit, bis das Rust-Tor setDevicePolicies/setRelease hat.
    if new_point {
        let pts = inst.s().points.clone();
        let pol: Map<String, Value> = pts.into_iter().map(|p| (p, policy(&inst.device))).collect();
        gop.insert("x-devicePolicies".into(), Value::Object(pol));
    }
    gop.insert("x-release".into(), inverter_release_state(&cfg).into());
    // Node: `gate.submit(op, rel?.run ? { run: rel.run } : undefined)` – der Lauf wurde am Beginn der Freigabe im
    // Not-Halt zugelassen.
    if lgess {
        // Gebundenes Gerät und Zweck reisen bis zum Sendeaufruf (dort erneut gegen die lebende Config geprüft).
        gop.insert("x-lgessDevice".into(), get(op, "x-lgessDevice").cloned().unwrap_or(Value::Null));
        gop.insert("x-lgessRestore".into(), restoring.into());
        gop.insert("x-lgessQuick".into(), is_true(get(op, "x-lgessQuick")).into());
        // LG ESS: Nutzlast aus `args[0]`, genau die drei Einstellungen in gültigen Grenzen.
        let a = get(op, "args").and_then(|a| a.get(0)).cloned().unwrap_or(Value::Null);
        let Some(st) = crate::lg_ess_http::parse_settings(&a) else {
            return Err(JsError::new(format!("{name}: ungültige LG-Akku-Einstellungen {}", to_js_string(Some(&a)))));
        };
        // `Err` heißt hier immer: vor dem Tor gescheitert, nichts gesendet.
        let res = env.lgess_write(Value::Object(gop), st, rel && rel_in_halt).await.map_err(|e| e.with("delivery", "notSent".into()))?;
        return unwrap_legacy_write(&res, &inst.device, point, f);
    }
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
        // Ausgang laut Tor (`notSent`, `rejected`, `unknown`) – LG- und SMA-Treiber trennen danach „nichts gesendet“ von „unklar“.
        if let Some(d) = o.get("delivery").filter(|d| d.is_string()) {
            err = err.with("delivery", d.clone());
        }
        if let Some(c) = e.get("code").and_then(Value::as_str) {
            err.code = Some(c.to_string());
        }
        return Err(err);
    }
    if let Some(r) = o.get("result") {
        return Ok(r.clone());
    }
    let outcome = o.get("outcome").and_then(Value::as_str).unwrap_or("?");
    if outcome == "blocked_readonly" && f == LGESS_FN {
        let mut e = JsError::coded("DVHUB_READ_ONLY", "Schreibzugriff im Lese-Modus abgelehnt (LG ESS HTTPS PUT setting/batt)");
        e.name = "ReadOnlyViolation".into();
        return Err(e);
    }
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
    /// Ergebnis der letzten zu Ende gebrachten Suche nach Besitz aus einem früheren Lauf ([`Self::adopt_orphans`]).
    orphans: Mutex<Option<Orphans>>,
}

/// Suche nach Besitz aus einem früheren Lauf, dessen Aktuator nicht mehr eingestellt ist.
#[derive(Clone)]
struct Orphans {
    /// Die Einstellungen, für die gesucht wurde.
    sought: String,
    /// Besitz, den DVhub nicht zurückgeben kann, weil das Gerät nicht mehr eingetragen ist: Treiber und Hinweis für den Betreiber.
    lost: Vec<(String, String)>,
}

/// So lange sieht DVhub in einem Zug höchstens in der Ablage nach Besitz aus einem früheren Lauf (Takt und Not-Halt). Antwortet sie
/// nicht, geht es beim nächsten Takt oder bei der Wiederholung weiter.
const LOOKUP_WAIT: Duration = Duration::from_millis(100);
/// Ergebnis-Schlüssel für den Akku als Ganzes (kein einzelner Aktuator). So heißt das Ziel im Kern (`halt_retry`), der es als „Akku“ zeigt.
const WHOLE: &str = "batteryActuators";

/// Zustandsdatei lesen, höchstens bis `end` (`None` = die Ablage antwortet nicht).
fn read_until(file: &std::path::Path, end: Instant) -> Option<std::io::Result<Vec<u8>>> {
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() { None } else { dvhub_core::durable::read_within(file, left) }
}

/// Hat das Verzeichnis diesen Namen (nicht `sungrow-ems`)?
pub fn supports(name: &str) -> bool {
    !BUILTIN_EMULATE.contains(&name) && KNOWN.contains(&name)
}

fn make_act(name: &str, deps: Arc<InstDeps>) -> Option<Act> {
    use crate::{
        alphaess_smile, deye_hp3, deye_lv, foxess_h1, goodwe_et, growatt_sph, huawei_sun2000, kostal_plenticore, sma_speedwire, sofar,
        solaredge_storedge, solax_g4, solis,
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
        "sma-speedwire" => core(Driver::P(Arc::new(sma_speedwire::SmaSpeedwire))),
        "goodwe-et" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(goodwe_et::GoodweEt))))),
        "alphaess-smile" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(alphaess_smile::AlphaessSmile))))),
        "foxess-h1" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(foxess_h1::FoxessH1::default()))))),
        "sofar" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(sofar::Sofar))))),
        "solis" => Some(Act::Reg(Box::new(RegulatedActuator::new(d, Arc::new(solis::Solis))))),
        crate::lg_ess_http::NAME => core(Driver::A(Arc::new(crate::lg_ess_http::LgEssHttp::new()))),
        "deye-lp1" => {
            let env = Arc::clone(&deps.env);
            Some(Act::Lp1(DeyeLp1::new(Box::new(move |e, data, l| env.push_log(e, data, l)))))
        }
        _ => None,
    }
}

impl BatteryActuatorHost {
    pub fn new(env: Arc<dyn HostEnv>) -> Self {
        Self {
            env,
            instances: Mutex::new(BTreeMap::new()),
            halt_done_for: Mutex::new(None),
            orphan_logged: Mutex::new(BTreeSet::new()),
            orphans: Mutex::new(None),
        }
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Inst>>> {
        self.instances.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn instance(&self, name: &str) -> Option<Arc<Inst>> {
        self.instance_with(name, None)
    }

    /// `read`: Inhalt der Zustandsdatei, wenn der Aufrufer ihn schon (mit Frist) gelesen hat.
    fn instance_with(&self, name: &str, read: Option<std::io::Result<Vec<u8>>>) -> Option<Arc<Inst>> {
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
            st: Mutex::new(InstState { points: BTreeSet::new(), seq: 0, op_seq: 0, releasing: None, retired: false, halt_open: false }),
            chain: tokio::sync::Mutex::new(()),
            act: Mutex::new(None),
        });
        let deps = Arc::new(InstDeps {
            env: Arc::clone(&self.env),
            inst: Arc::downgrade(&inst),
            store: Store { file: self.env.state_path_for(name), bound_key: key, mem: Mutex::new(Value::Null), read: Mutex::new(read) },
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
        // Langsam getaktete Geräte (SMA) merken nur vor: nie auf einen laufenden Takt warten, dessen Transfer bis zu 90 s
        // in der Schlange steht (der Aufrufer hält die Kern-Sperre). Alle anderen schreiben hier und warten wie bisher.
        let _g = if inst.act().deferred().is_some() { None } else { Some(inst.chain.lock().await) };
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
        let r = match inst.act().deferred() {
            Some(c) => c.request_release(),
            None => self.release_with(&inst, &format!("rejected:{reason}")).await,
        };
        let mut m = r.as_object().cloned().unwrap_or_default();
        m.insert("revoked".into(), true.into());
        self.publish();
        Value::Object(m)
    }

    /// Besitz aus einem früheren Lauf, dessen Aktuator nicht mehr konfiguriert ist: übernimmt, was DVhub zurückgeben kann, und nennt
    /// den Rest (Treiber, Hinweis). `None` = die Suche ist nicht zu Ende, der nächste Aufruf setzt sie fort.
    ///
    /// Gesucht wird einmal je Einstellung, nicht in jedem Takt: Die Dateien ändert nur ein lebender Aktuator, und den führt die Liste.
    /// Gelesen wird mit Frist (`within` für alle Dateien zusammen): Eine Ablage, die nicht antwortet, hält weder den Takt noch den
    /// Not-Halt auf.
    fn adopt_orphans(&self, cfg: &Value, within: Duration) -> Option<Vec<(String, String)>> {
        let wanted: BTreeSet<String> = configured_battery_actuators(cfg).into_iter().collect();
        let key = endpoint_key(cfg);
        let manufacturer = get(cfg, "manufacturer").and_then(Value::as_str);
        let lg_endpoint = lgess_sig(cfg).ok().map(|s| s.endpoint());
        // Alles, wovon das Ergebnis abhängt (unten wird nichts anderes aus der Einstellung gelesen).
        let sought = format!("{wanted:?} {key} {manufacturer:?} {lg_endpoint:?}");
        let done = || self.orphans.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(o) = done().as_ref().filter(|o| o.sought == sought) {
            return Some(o.lost.clone());
        }
        let end = Instant::now() + within;
        let mut lost = Vec::new();
        for n in list_battery_actuators() {
            if wanted.contains(n) || self.map().contains_key(n) {
                continue;
            }
            let Some(file) = self.env.state_path_for(n) else { return Some(lost) };
            let read = read_until(&file, end)?;
            let v: Value = read.as_ref().ok().and_then(|t| serde_json::from_slice(t).ok()).unwrap_or(Value::Null);
            if !v.is_object()
                || !(is_true(get(&v, "owns"))
                    || is_true(get(&v, "owned"))
                    || crate::js::js_truthy(get(&v, "pendingRestore"))
                    || path(&v, "driverState.confirm").is_some_and(|c| !c.is_null()))
            {
                continue;
            }
            let ek = get(&v, "endpointKey").and_then(Value::as_str).filter(|s| !s.is_empty());
            // LG ESS: Die Sicherung nennt ihr Gerät selbst. Ist dessen Adresse noch eingetragen, geht die Rückgabe dorthin, gleich wie das
            // Profil heißt; der Schreibweg prüft vorher das Zertifikat. Das Gerät fällt von selbst nie zurück.
            let lg = (n == crate::lg_ess_http::NAME).then(|| get(&v, "driverState").and_then(crate::lg_ess_http::stored_backup)).flatten();
            let same_lg = lg.as_ref().is_some_and(|(e, _)| lg_endpoint.as_ref() == Some(e));
            if same_lg || (manufacturer == Some(n) && ek.is_none_or(|k| k == key)) {
                self.instance_with(n, Some(read));
                continue;
            }
            let text = match &lg {
                Some((_, values)) => format!(
                    "DVhub hatte den Akku über „{n}“ gesteuert, das LG ESS ist nicht mehr eingetragen. DVhub kann ihm nichts zurückgeben. Bitte in der LG-App einstellen: {values}."
                ),
                None => format!(
                    "DVhub hatte den Akku über „{n}“ gesteuert, das Profil ist jetzt ein anderes. DVhub schreibt keine Register eines anderen Herstellers. Bitte am Gerät prüfen, ob es wieder selbst regelt (Hersteller-App)."
                ),
            };
            // Ins Protokoll einmal je Lauf, auch wenn nach einer geänderten Einstellung neu gesucht wird.
            if self.orphan_logged.lock().unwrap_or_else(PoisonError::into_inner).insert(n.to_string()) {
                self.env.push_log(
                    "battery_actuator_orphan",
                    obj([("actuator", n.into()), ("endpointKey", ek.map_or(Value::Null, Value::from)), ("text", text.clone().into())]),
                    Lv::Warn,
                );
            }
            lost.push((n.to_string(), text));
        }
        *done() = Some(Orphans { sought, lost: lost.clone() });
        Some(lost)
    }

    /// Legt an, was DVhub kennen muss: jeden eingestellten Aktuator und Besitz aus einem früheren Lauf, dessen Aktuator nicht mehr
    /// eingestellt ist ([`Self::adopt_orphans`]). Schreibt nichts. Der Takt ruft das, auch im Not-Halt (dort liest und zeigt er nur). Die
    /// Rücknahme im Not-Halt sucht dasselbe, aber erst NACH dem, was sie schon kennt ([`Self::release_for_halt`]).
    fn ensure_instances(&self) {
        self.reconcile();
        let cfg = self.env.cfg();
        for n in configured_battery_actuators(&cfg) {
            self.instance(&n);
        }
        self.adopt_orphans(&cfg, self.env.lookup_wait());
        self.reconcile();
    }

    /// Takt: Regeln, Lebenszeichen, Freigabe abgelaufener Sollwerte.
    pub async fn tick_all(&self) {
        self.ensure_instances();
        if self.env.halted() {
            // Im Not-Halt schreibt niemand; eine Rückgabe ohne Bestätigung wird nur gelesen und gemeldet (LG ESS). Ausnahme: ein
            // Gerät mit Frist je Write (GoodWe ET) bekommt weiter „Auto“, sonst bliebe die Anlage stehen.
            let gate_err = self.env.device_gate();
            let insts: Vec<Arc<Inst>> = self.map().values().cloned().collect();
            for inst in insts {
                let _g = inst.chain.lock().await;
                let act = inst.act();
                act.follow_up().await;
                if gate_err.is_none()
                    && let Act::Reg(r) = &*act
                    && r.watch_due()
                {
                    self.env.release_begin(&inst.device, true);
                    inst.s().releasing = Some(Releasing { in_halt: true });
                    r.halt_watch().await;
                    inst.s().releasing = None;
                    self.env.release_end(&inst.device);
                }
            }
            self.publish();
            return;
        }
        let gate_err = self.env.device_gate();
        let insts: Vec<Arc<Inst>> = self.map().values().cloned().collect();
        for inst in insts {
            if gate_err.is_some() {
                continue;
            }
            if inst.s().retired {
                let pending = {
                    let _g = inst.chain.lock().await;
                    inst.act().follow_up().await
                };
                if pending {
                    continue;
                }
                let r = self.release_with(&inst, "deconfigured").await;
                if get(&r, "ok") != Some(&Value::Bool(false))
                    && !is_true(get(&inst.act().status(), "owns"))
                    && !inst.act().follow_up().await
                {
                    inst.act().clear_warnings();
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

    /// Wiederholung nach einer gescheiterten Rücknahme (Kern `halt_retry`): dieselbe Freigabe noch einmal, nur an Geräten, die
    /// DVhub noch besitzt oder deren Rückgabe unbestätigt ist. Alle anderen (`not_owned`) bleiben unberührt.
    pub async fn emergency_stop_retry(&self) -> Value {
        if !self.env.halted() {
            return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "not_halted".into())]);
        }
        self.release_for_halt(true).await
    }

    /// Not-Halt-Eintritt: jeder Aktuator gibt EINMAL frei, danach schreibt keiner mehr (außer [`Self::emergency_stop_retry`]).
    pub async fn emergency_stop(&self) -> Value {
        let paused_at = self.env.paused_at();
        {
            let mut d = self.halt_done_for.lock().unwrap_or_else(PoisonError::into_inner);
            if *d == Some(paused_at) {
                return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "already_done".into())]);
            }
            *d = Some(paused_at);
        }
        self.release_for_halt(false).await
    }

    /// Not-Halt-Rücknahme eines Aktuators; trägt sein Ergebnis ein. `false` = gescheitert.
    async fn halt_release(&self, inst: &Arc<Inst>, retry: bool, gate_err: Option<&str>, results: &mut Map<String, Value>) -> bool {
        if let Some(e) = gate_err {
            let owns = is_true(get(&inst.act().status(), "owns")) || (retry && inst.s().halt_open);
            results.insert(
                inst.name.clone(),
                if owns {
                    obj([("ok", false.into()), ("sent", false.into()), ("error", e.into())])
                } else {
                    obj([("ok", true.into()), ("skipped", true.into()), ("reason", "not_owned".into())])
                },
            );
            return !owns;
        }
        if retry && let Act::Core(c) = &*inst.act() {
            c.rearm_halt_release();
        }
        let r = self.release_with(inst, "emergency_stop").await;
        inst.s().halt_open = dvhub_core::ports::actuators::release_is_open(&r);
        let ok = get(&r, "ok") != Some(&Value::Bool(false));
        results.insert(inst.name.clone(), r);
        ok
    }

    /// Rücknahme im Not-Halt. Zuerst alles, was dieser Lauf schon kennt: Dafür braucht es die Ablage nicht. Erst danach Besitz aus einem
    /// früheren Lauf (eingestellter Aktuator, den dieser Lauf noch nicht angelegt hat, oder verwaister): Dafür muss die Ablage antworten.
    /// Tut sie es nicht in [`LOOKUP_WAIT`], bleibt der Punkt offen stehen und der Kern wiederholt (Gegenprüfung Runde 3, R3-1-1).
    async fn release_for_halt(&self, retry: bool) -> Value {
        self.reconcile();
        let gate_err = self.env.device_gate();
        let mut results = Map::new();
        let mut ok = true;
        let known: Vec<Arc<Inst>> = self.map().values().cloned().collect();
        for inst in &known {
            ok &= self.halt_release(inst, retry, gate_err.as_deref(), &mut results).await;
        }
        let cfg = self.env.cfg();
        let end = Instant::now() + self.env.lookup_wait();
        let mut unread = Vec::new();
        for n in configured_battery_actuators(&cfg) {
            if self.map().contains_key(&n) || !supports(&n) {
                continue;
            }
            match self.env.state_path_for(&n).map(|f| read_until(&f, end)) {
                None => drop(self.instance(&n)),
                Some(Some(read)) => drop(self.instance_with(&n, Some(read))),
                Some(None) => unread.push(n),
            }
        }
        let orphans = self.adopt_orphans(&cfg, end.saturating_duration_since(Instant::now()));
        self.reconcile();
        let late: Vec<Arc<Inst>> = self.map().values().filter(|i| !known.iter().any(|k| Arc::ptr_eq(k, i))).cloned().collect();
        for inst in &late {
            ok &= self.halt_release(inst, retry, gate_err.as_deref(), &mut results).await;
        }
        let hangs = dvhub_core::durable::HANGS;
        let open = |text: String| obj([("ok", false.into()), ("sent", false.into()), ("error", text.into())]);
        for n in unread {
            results.insert(n, open(format!("{hangs}, der gespeicherte Stand dieses Akkus ist nicht lesbar")));
            ok = false;
        }
        match orphans {
            None => {
                results.insert(
                    WHOLE.into(),
                    open(format!("{hangs}: Ob aus einem früheren Lauf noch ein Akku gesteuert wird, ließ sich nicht nachsehen")),
                );
                ok = false;
            }
            // Das Gerät ist nicht mehr eingetragen: DVhub schreibt dort nichts, und Wiederholen erreichte es nicht. Der Akku steht
            // als offen da, mit dem Hinweis, was am Gerät einzustellen ist (wie beim LG nach einem Gerätetausch).
            Some(lost) => {
                for (n, text) in lost {
                    results.entry(n).or_insert_with(|| {
                        obj([
                            ("ok", true.into()),
                            ("release", RELEASE_UNCONFIRMED.into()),
                            ("retry", false.into()),
                            ("outcome", RELEASE_OUTCOME_UNKNOWN.into()),
                            ("error", text.into()),
                        ])
                    });
                }
            }
        }
        if results.is_empty() {
            self.publish();
            return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "none".into())]);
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
        pending: is_true(get(r, "pending")),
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
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        vec![("batteryActuators".into(), BatteryActuatorHost::emergency_stop_retry(self).await)]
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

/// Zeitpunkt der Akku-Messung (`fieldUpdatedAt.batteryPowerW`, Wanduhr ms) an die Messwerte hängen, wenn sie einen
/// Akku-Wert tragen: Langsame Geräte (SMA) vergleichen für die Plausibilität nur Messungen nach dem Befehl. Rust-eigen,
/// `battery_telemetry` bleibt wie Node.
pub fn with_battery_at(t: &mut Value, victron: &Value) {
    let at = js_num(path(victron, "fieldUpdatedAt.batteryPowerW"));
    if let Value::Object(m) = t
        && m.get("batteryW").is_some_and(|b| !b.is_null())
        && at.is_finite()
        && at > 0.0
    {
        m.insert("batteryAt".into(), num(at));
    }
}

/// Zeitpunkt der Netz-Messung (`meter.updatedAt`, bei Quellen mit eigener Zeit die ältere von beiden) an die Messwerte
/// hängen. Rust-eigen wie [`with_battery_at`].
pub fn with_grid_at(t: &mut Value, meter: &Value) {
    let (polled, src) = (js_num(get(meter, "updatedAt")), js_num(get(meter, "sourceAt")));
    let at = if src > 0.0 { polled.min(src) } else { polled };
    if let Value::Object(o) = t
        && o.get("gridImportW").is_some_and(|g| !g.is_null())
        && at.is_finite()
        && at > 0.0
    {
        o.insert("gridAt".into(), num(at));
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
    /// HTTPS-Client zum LG ESS (einer, wie die Config ihn vorgibt).
    lgess: Mutex<Option<LgEssSlot>>,
    /// Scheibe `batteryActuators` für das Node-`publish` (`dvhub-actuators` ist der Besitzer); `None`, wenn die Scheibe schon
    /// einen Schreiber hat.
    statuses: Option<dvhub_core::SliceWriter>,
}

impl CtxEnv {
    pub fn new(ctx: dvhub_core::Ctx) -> Self {
        let start = ctx.clock.mono();
        let statuses = ctx.state.writer(dvhub_core::Slice::BatteryActuators).ok();
        Self { ctx, start, runs: Mutex::new(BTreeMap::new()), lgess: Mutex::new(None), statuses }
    }

    /// Der LG-ESS-Client zur aktuellen Config (neu, wenn sich Adresse, Port, Passwort oder Fingerabdruck geändert haben).
    fn lgess_client(&self) -> JsResult<Arc<dvhub_io::lgess::client::LgEssClient>> {
        self.lgess_client_sig().map(|(c, _)| c)
    }

    fn lgess_client_sig(&self) -> JsResult<(Arc<dvhub_io::lgess::client::LgEssClient>, LgEssSig)> {
        use dvhub_io::lgess::client::{LgEssClient, LgEssConfig, Secret};
        let sig = lgess_sig(&self.cfg()).map_err(|m| JsError::coded("lgess_config", m))?;
        let mut slot = lock(&self.lgess);
        if let Some(s) = slot.as_ref().filter(|s| s.sig == sig) {
            return Ok((Arc::clone(&s.client), sig));
        }
        let client = Arc::new(LgEssClient::new(LgEssConfig {
            host: sig.host.clone(),
            port: sig.port,
            password: Secret::new(sig.password.clone()),
            timeout: LGESS_REQUEST_TIMEOUT,
            pin: sig.pin.clone(),
            pin_store: Some(dvhub_io::lgess::pin::PinStore::new(self.ctx.paths.data_dir.join(LGESS_PIN_FILE))),
        }));
        *slot = Some(LgEssSlot { sig: sig.clone(), client: Arc::clone(&client) });
        Ok((client, sig))
    }
}

/// Gesamtfrist je Anfrage an das LG ESS. Kurz, weil der Regeltakt auf Befehle wartet: ein Schritt stellt höchstens zwei davon
/// hintereinander (Lesen oder Anmelden, dann ein PUT). Ob dem Gerät 2,5 s immer reichen, ist ungeprüft.
const LGESS_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2500);
/// Dieselbe Frist beim Beenden: Anmelden + PUT zusammen unter der Schrittfrist des Herunterfahrens (5 s).
const LGESS_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Ablage der gemerkten LG-Zertifikate im Datenordner.
pub const LGESS_PIN_FILE: &str = "lgess_tls_pins.json";

/// Zugang zum LG ESS aus der Config (`victron.host` + `lgEss.*`). Nur über Positivliste gelesen; `Debug` zeigt nichts.
#[derive(Clone, PartialEq, Eq)]
struct LgEssSig {
    host: String,
    port: u16,
    password: String,
    pin: Option<String>,
}

impl LgEssSig {
    fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

impl std::fmt::Debug for LgEssSig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LgEssSig(***)")
    }
}

struct LgEssSlot {
    sig: LgEssSig,
    client: Arc<dvhub_io::lgess::client::LgEssClient>,
}

/// LG-Zugang aus der Config; `Err` mit Klartext (ohne Werte), wenn etwas fehlt oder ungültig ist.
fn lgess_sig(cfg: &Value) -> Result<LgEssSig, String> {
    let text = |p: &str| path(cfg, p).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
    let host = text("victron.host");
    // Das Passwort wörtlich (Leerzeichen am Rand gehören dazu); nur Adresse und Fingerabdruck werden getrimmt.
    let password = path(cfg, "lgEss.password").and_then(Value::as_str).unwrap_or_default().to_string();
    if host.is_empty() {
        return Err("LG ESS: Adresse (victron.host) fehlt".into());
    }
    if password.is_empty() {
        return Err("LG ESS: Passwort (lgEss.password) fehlt".into());
    }
    let port =
        path(cfg, "lgEss.httpsPort").map(|v| js_num(Some(v))).filter(|p| p.is_finite() && *p >= 1.0 && *p <= 65535.0 && p.fract() == 0.0);
    let pin_raw = text("lgEss.certSha256");
    let pin = if pin_raw.is_empty() {
        None
    } else {
        Some(dvhub_io::lgess::pin::normalize(&pin_raw).ok_or("LG ESS: lgEss.certSha256 ist kein SHA-256-Fingerabdruck (64 Hex-Zeichen)")?)
    };
    Ok(LgEssSig { host, port: port.map_or(dvhub_io::lgess::client::DEFAULT_PORT, |p| p as u16), password, pin })
}

/// Gerät eines LG-Clients: Endpunkt und angenommener Zertifikats-Fingerabdruck (`null`, solange noch kein Kontakt war).
fn lgess_device(c: &dvhub_io::lgess::client::LgEssClient) -> Value {
    let cfg = c.config();
    obj([("endpoint", format!("{}:{}", cfg.host, cfg.port).into()), ("cert", c.pinned_fingerprint().map_or(Value::Null, Value::from))])
}

/// Fehlercode: das eingetragene LG-Gerät ist nicht das, zu dem die Sicherung gehört.
pub const OTHER_DEVICE: &str = "lgess_other_device";

/// Passt das gebundene Gerät (`{endpoint, cert}` aus der Sicherung) zu diesem Client ([`crate::lg_ess_http::same_device`])? Sonst Text
/// ohne Geheimnisse.
fn lgess_device_matches(c: &dvhub_io::lgess::client::LgEssClient, bound: &Value) -> Result<(), String> {
    if crate::lg_ess_http::same_device(bound, &lgess_device(c)) {
        Ok(())
    } else {
        Err("LG ESS: anderes Gerät als beim Sichern (Zertifikat) – nichts gesendet".into())
    }
}

/// Richtlinie des LG-Punkts: wie [`gate_policy`], Ziel-Art HTTP.
pub fn gate_policy_http() -> dvhub_gate::PointPolicy {
    dvhub_gate::PointPolicy { target_kind: dvhub_record::write::TargetKind::Http, ..gate_policy() }
}

/// LG-Fehler → Senkenfehler des Tors: nachweislich nichts gesendet / vom Gerät abgelehnt / Ausgang unbekannt.
fn lgess_sink_error(e: &dvhub_io::lgess::client::LgEssError) -> dvhub_gate::SinkError {
    use dvhub_gate::SinkError;
    use dvhub_io::lgess::client::ErrorKind as K;
    match (e.kind, e.maybe_sent) {
        (K::Device, _) => SinkError::Rejected(e.msg.clone()),
        (_, false) => SinkError::NotSent(e.msg.clone()),
        _ => SinkError::Unknown(e.msg.clone()),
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
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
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
        let mut t = crate::battery_actuators::battery_telemetry(
            &v,
            &m,
            &self.cfg(),
            self.now(),
            max_age_ms.unwrap_or(crate::battery_actuators::TELEMETRY_MAX_AGE_MS),
        );
        with_battery_at(&mut t, &v);
        with_grid_at(&mut t, &m);
        t
    }
    fn feed_in_blocked(&self) -> bool {
        self.ctx.ports.control_state.get().flags().feed_in_blocked
    }
    fn charge_blocked(&self) -> bool {
        self.ctx.ports.control_state.get().flags().charge_blocked
    }
    fn grid_guard(&self) -> crate::battery_core::GridGuard {
        let h = self.ctx.ports.grid_hooks.get();
        let mut ceiling = h.battery_ceiling_w().filter(|c| c.is_finite());
        // §14a: der Akku lädt höchstens mit seinem Anteil am Budget (wie `Kern::eval_p14a_cap` für den Netz-Sollwert).
        let p14a = self.ctx.state.get(dvhub_core::Slice::P14a);
        if is_true(get(&p14a, "active")) {
            let hold = js_num(path(&self.cfg(), "schedule.defaultGridSetpointW")).min(0.0);
            let hold = if hold.is_finite() { hold } else { 0.0 };
            let share = h.p14a_battery_grid_w().filter(|c| c.is_finite()).unwrap_or(0.0);
            let cap = hold.max(share);
            ceiling = Some(ceiling.map_or(cap, |c| c.min(cap)));
        }
        crate::battery_core::GridGuard { share_locked: h.grid_share_locked(), import_ceiling_w: ceiling }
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
    fn warning(&self, id: &str, message: Option<&str>) {
        match message {
            Some(m) => self.ctx.state.warn(id, m, true),
            None => self.ctx.state.clear_warning(id),
        }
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
    async fn lgess_read(&self, what: &str) -> JsResult<Value> {
        let client = self.lgess_client()?;
        let err = |e: dvhub_io::lgess::client::LgEssError| JsError::coded("lgess_error", e.msg);
        match what {
            "batt" => {
                let b = client.read_batt().await.map_err(err)?;
                let mut v = crate::lg_ess_http::settings(b.backup_mode, b.backup_soc, b.auto_charge);
                if let Value::Object(m) = &mut v {
                    m.insert("device".into(), lgess_device(&client));
                }
                Ok(v)
            }
            "system" => {
                let s = client.read_system_info().await.map_err(err)?;
                Ok(obj([
                    ("pmsVersion", s.pms_version.clone().map_or(Value::Null, Value::from)),
                    ("pmsBuild", s.pms_build.clone().map_or(Value::Null, Value::from)),
                    ("model", s.model.clone().map_or(Value::Null, Value::from)),
                    ("firmwarePatch", s.firmware_patch().map_or(Value::Null, Value::from)),
                    ("device", lgess_device(&client)),
                ]))
            }
            w => Err(JsError::new(format!("lgess_read: unbekannt {w}"))),
        }
    }
    async fn lgess_write(&self, op: Value, settings: (bool, u8, bool), run_in_halt: bool) -> JsResult<Value> {
        use dvhub_io::lgess::client::BattSettings;
        let device = get(&op, "device").and_then(Value::as_str).unwrap_or_default().to_string();
        let point = get(&op, "point").and_then(Value::as_str).unwrap_or_default().to_string();
        // Richtlinie und Freigabe zuerst – auch wenn die Config (noch) nicht reicht: der Host meldet die Richtlinie nur beim
        // ersten Write an, spätere Writes nach dem Nachtragen des Passworts brauchen sie.
        if get(&op, "x-devicePolicies").is_some() {
            let pol = [(point.clone(), gate_policy_http())].into_iter().collect();
            self.ctx.gate.set_device_policies(&device, pol).await.map_err(|e| JsError::new(format!("setDevicePolicies: {e:?}")))?;
        }
        if let Some(r) = get(&op, "x-release").and_then(Value::as_str) {
            self.ctx.gate.set_release(&device, release_state(r));
        }
        let (client, sig) = self.lgess_client_sig()?;
        let bound = get(&op, "x-lgessDevice").cloned().unwrap_or(Value::Null);
        let restore = is_true(get(&op, "x-lgessRestore"));
        let not_sent = |m: String| Ok(json!({"outcome": "error", "error": m, "delivery": "notSent"}));
        let other = |m: String| Ok(json!({"outcome": "error", "error": {"code": OTHER_DEVICE, "message": m}, "delivery": "notSent"}));
        // Schon vor der Anmeldung: ein anderes Gerät bekommt weder Passwort noch Sicherung. An einer neuen Adresse zeigt erst der
        // TLS-Handschlag, wer dort antwortet.
        let to = if is_true(get(&op, "x-lgessQuick")) { LGESS_SHUTDOWN_TIMEOUT } else { LGESS_REQUEST_TIMEOUT };
        let until = tokio::time::Instant::now() + to;
        if client.pinned_fingerprint().is_none()
            && let Err(e) = client.learn_certificate(to).await
        {
            return not_sent(e.msg);
        }
        if let Err(m) = lgess_device_matches(&client, &bound) {
            return other(m);
        }
        // Anmelden außerhalb des Tors (nur Lesen); im Tor geht dann genau ein PUT hinaus (keine Neuanmeldung mit zweitem PUT
        // im selben Sendeaufruf – ein Not-Halt dazwischen muss wirken).
        // Vor einer Rückgabe die Sitzung frisch bestätigen; das ist kein Schreibversuch.
        let session = async { if restore { client.refresh_session(to).await } else { client.ensure_session().await } };
        match tokio::time::timeout_at(until, session).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return not_sent(e.msg),
            Err(_) => return not_sent("LG ESS: Anmeldung: Zeitüberschreitung".into()),
        }
        // Gerät des Treibers (beim Sichern beobachtet) = Gerät dieses Clients, sonst nichts senden.
        if let Err(m) = lgess_device_matches(&client, &bound) {
            return other(m);
        }
        let mut o = op.as_object().cloned().unwrap_or_default();
        o.retain(|k, _| !k.starts_with("x-") && k != "args" && k != "fn" && k != "legacy");
        let gop = dvhub_gate::GateOp::from_json(&Value::Object(o)).map_err(|f| JsError::new(format!("gate op: {f}")))?;
        let run = if run_in_halt { lock(&self.runs).get(&device).cloned() } else { None };
        let b = BattSettings { backup_mode: settings.0, backup_soc: settings.1, auto_charge: settings.2 };
        let cfg = client.config();
        let wire = dvhub_record::write::Wire {
            host: Some(cfg.host.clone()),
            port: Some(cfg.port),
            url: Some(format!("https://{}:{}{}", cfg.host, cfg.port, dvhub_io::lgess::client::BATT_PATH)),
            method: Some("PUT".into()),
            cmd: Some(b.wire()),
            ..Default::default()
        };
        let live = self.ctx.config.clone();
        let send: dvhub_gate::RawSend = Box::new(move || {
            Box::pin(async move {
                // Direkt vor dem PUT, im Tor: lebende Config und Gerät noch einmal prüfen (Schalter/Profil/Adresse können sich
                // seit der Prüfung am Tor-Eingang geändert haben). Die Rücknahme braucht keinen Schalter.
                let cfg = live.effective();
                if lgess_sig(&cfg).ok() != Some(sig) {
                    return Err(dvhub_gate::SinkError::NotSent("LG ESS: Zugang in der Config geändert – nichts gesendet".into()));
                }
                if !restore && !crate::lg_ess_http::authorized(&cfg) {
                    return Err(dvhub_gate::SinkError::NotSent("LG ESS: Akku-Steuerung ausgeschaltet – nichts gesendet".into()));
                }
                if let Err(m) = lgess_device_matches(&client, &bound) {
                    return Err(dvhub_gate::SinkError::NotSent(m));
                }
                client.set_batt_within(&b, to).await.map(|()| dvhub_gate::SinkAck::acked()).map_err(|e| lgess_sink_error(&e))
            })
        });
        let res = self
            .ctx
            .gate
            .submit_raw(gop, dvhub_gate::RawCall { kind: dvhub_record::write::TargetKind::Http, wire, send }, run.as_ref())
            .await;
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
        fn cfg(&self) -> dvhub_core::SharedConfig {
            json!({"victron": {"host": "127.0.0.1", "port": 502, "unitId": 1}}).into()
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

    /// P1-2: Nur langsam getaktete Treiber (`deferred`, heute allein SMA) merken Sollwert und Rücknahme vor, ohne auf
    /// einen laufenden Takt zu warten. Alle anderen warten unverändert auf ihn (Reihenfolge der Writes).
    #[tokio::test(start_paused = true)]
    async fn nur_vorgemerkte_sollwerte_warten_nicht_auf_den_laufenden_takt() {
        let host = BatteryActuatorHost::new(Arc::new(Leer) as Arc<dyn HostEnv>);
        let mut frei = Vec::new();
        for n in list_battery_actuators() {
            let inst = host.instance(n).expect("Instanz");
            let g = inst.chain.lock().await;
            let s = std::time::Duration::from_secs(120);
            let opts = json!({});
            let a = tokio::time::timeout(s, host.apply_setpoint_raw(n, "gridSetpointW", 500.0, "x", &opts)).await.is_ok();
            let r = tokio::time::timeout(s, host.revoke_raw(n, "x", None)).await.is_ok();
            assert_eq!(a, r, "{n}: Sollwert und Rücknahme verschieden");
            if a {
                frei.push(n.to_string());
            }
            drop(g);
            assert!(tokio::time::timeout(s, host.apply_setpoint_raw(n, "gridSetpointW", 500.0, "x", &opts)).await.is_ok(), "{n}");
        }
        assert_eq!(frei, vec!["sma-speedwire".to_string()]);
        // Victron läuft nicht über diesen Rahmen: keine Instanz, gleiche Antwort wie bisher.
        let r = host.apply_setpoint_raw("victron", "gridSetpointW", 500.0, "x", &json!({})).await;
        assert_eq!(r, json!({"ok": false, "error": "unsupported emulate: victron"}));
    }
}
