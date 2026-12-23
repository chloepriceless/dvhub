//! Laufender Sungrow-Aktuator im Prozess (Node `schedule-eval.js:280–302`, `:4166–4170`, `server.js:1781`, `:3634`,
//! `control-commands.js:236`). Entscheidung Koordinator 08.12.2026: der Dienst liegt in dieser Crate, `dvhub` verdrahtet nur.
//!
//! * **Zwei Instanzen wie Node:** Slave (`isSlave`, Verbindung aus `sungrow.secondInverter`, Status `sungrowEmsSlave`,
//!   Merker `sungrow_ems_slave_state.json`) und Master (führt den Slave, Status `sungrowEms`, Merker
//!   `sungrow_ems_state.json`). Beide immer angelegt; ohne Profil `sungrow-ems` ruhen sie (Node: „ohne dieses Profil
//!   ruht er“).
//! * **Regeltakt:** Der Kern (`dvhub-kern`) spricht den Aktuator über den Port `ctx.ports.battery` unter dem Namen `sungrow-ems`
//!   an (`apply_setpoint`/`revoke`/`accept_seq`, Not-Halt `emergency_stop` → `batteryEms`). Der Dienst legt dafür
//!   [`SungrowBatteryPort`] **vor** den Rahmen der übrigen Hersteller (`dvhub-actuators`): `sungrow-ems` geht an den Master, alles
//!   andere unverändert an den vorher eingesetzten Anbieter.
//! * **Eigener Takt** wie Node `sungrowTickInterval` (`SUNGROW_TICK_MS`: 1 s, bei `sungrow.regulateEveryMs` < 1000
//!   `max(250, round(…))`), unabhängig vom 1-s-Takt des Kerns für die übrigen Hersteller.
//! * **Beenden** (Stufe `Release`, solange der Transport lebt): `releaseControl('shutdown')` – Slave 0xCC, Master
//!   Modus 0, nur was DVhub selbst gesetzt hat (Besitz-Merker).
//! * **Protokoll:** Meldungen ohne eigene Stufe (`Level::Info`) bekommen die Stufe aus dem Namen wie Node
//!   `inferLogLevel` (Abweichung P07-6 damit erledigt).
//! * **Lesen:** über `ctx.ports.register_read` (`dvhub-read`); Master auf der Poller-Verbindung (wie Node `transport`), Slave als
//!   fremdes Ziel (Node `sungrowSlaveTransport`). Schreiben nur durchs Tor (`ctx.gate`), im Lese-Modus (`DVHUB_READ_ONLY=1`)
//!   bleibt lesend.
//! * **Monotone Marken** (A24/A27): die Scheiben tragen keine `$mono`-Marken; der Dienst hört den Poll-Takt mit
//!   (`ctx.ports.poll_cycle`) und hängt die Marken des letzten Takts an, solange der Wanduhr-Stempel in der Scheibe
//!   derselbe ist (Node: „Marke gilt nur zum gestempelten Wert“).

use crate::log::Level;
use crate::routes;
use crate::sungrow::ems::{BusError, Conn, ConnOverride, EmsBus, EmsDeps, EmsEnv, SungrowEms};
use crate::sungrow::{resolve_second_inverter, sungrow_ems_conf};
use crate::write_day_mirror::FileWriteDayMirror;
use async_trait::async_trait;
use dvhub_config::js::to_number;
use dvhub_core::ports::actuators::{ActuatorApply, ActuatorStatus, ApplyOptions, BatteryActuator, BatteryTarget, Revoke};
use dvhub_core::ports::{PollCycle, PollCycleListener, PortError, RegisterReadRequest, RegisterTarget};
use dvhub_core::{Ctx, Service, Severity, Slice, SliceWriter};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

/// Name des Aktuators im Port (Node `controlWrite.gridSetpointW.emulate`).
pub const SUNGROW_EMS: &str = "sungrow-ems";

/// Node `SUNGROW_TICK_MS` (`schedule-eval.js:3573`).
pub fn sungrow_tick_ms(cfg: &Value) -> u64 {
    let ms = to_number(cfg.pointer("/sungrow/regulateEveryMs"));
    if ms.is_finite() && ms > 0.0 && ms < 1000.0 { dvhub_types::js::math_round(ms).max(250.0) as u64 } else { 1000 }
}

/// Node `inferLogLevel(event)` (`server-utils.js:147`).
pub fn infer_log_level(event: &str) -> Severity {
    let e = event.to_lowercase();
    let has = |words: &[&str]| e.split('_').any(|t| words.contains(&t));
    if has(&["error", "failed", "failure", "crash", "fatal"]) {
        Severity::Error
    } else if has(&["warn", "warning", "stale", "rejected", "skipped", "rollback"]) {
        Severity::Warn
    } else {
        Severity::Info
    }
}

fn lock<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn mono_between(origin: Instant, i: Instant) -> f64 {
    match i.checked_duration_since(origin) {
        Some(d) => d.as_secs_f64() * 1000.0,
        None => -(origin.duration_since(i).as_secs_f64() * 1000.0),
    }
}

/// Letzter Poll-Takt (Kopie mit `$mono`-Marken relativ zu `mono`).
#[derive(Clone)]
struct Cycle {
    mono: Instant,
    meter: Value,
    victron: Value,
}

/// Marken eines Behälters übernehmen, wo der Wanduhr-Stempel gleich ist. `rel` ist relativ zu `base` (≤ 0).
fn carry_marks(slice: &mut Value, cycle: &Value, base: f64) {
    let (Some(s), Some(c)) = (slice.as_object_mut(), cycle.as_object()) else { return };
    let Some(marks) = c.get("$mono").and_then(Value::as_object) else { return };
    let mut out = Map::new();
    for (k, rel) in marks {
        if let Some(rel) = rel.as_f64()
            && s.get(k).is_some()
            && s.get(k) == c.get(k)
        {
            out.insert(k.clone(), json!(base + rel));
        }
    }
    if !out.is_empty() {
        s.insert("$mono".into(), Value::Object(out));
    }
}

/// `$mono`-Marken des letzten Takts an `meter` und `victron.fieldUpdatedAt/fieldSourceAt` (Ursprung `origin`).
fn attach_marks(origin: Instant, cycle: &Cycle, meter: &mut Value, victron: &mut Value) {
    let base = mono_between(origin, cycle.mono);
    carry_marks(meter, &cycle.meter, base);
    for key in ["fieldUpdatedAt", "fieldSourceAt"] {
        if let (Some(s), Some(c)) = (victron.get_mut(key), cycle.victron.get(key)) {
            carry_marks(s, c, base);
        }
    }
}

/// Umgebung des Aktuators über den Kontext der Schale.
pub struct CtxEmsEnv {
    ctx: Ctx,
    /// Ursprung der monotonen Zeit (gleich `EmsDeps::mono_origin`).
    origin: Instant,
    master: Option<SliceWriter>,
    slave: Option<SliceWriter>,
    cycle: StdMutex<Option<Cycle>>,
    /// Not-Halt-Zeitpunkt des Tors, solange der Kern `ctrl.pausedAt` noch nicht veröffentlicht hat (P07-18).
    halt_at: StdMutex<Option<i64>>,
}

impl CtxEmsEnv {
    pub fn new(ctx: Ctx) -> Arc<Self> {
        let origin = ctx.clock.mono();
        let master = ctx.state.writer(Slice::SungrowEms).ok();
        let slave = ctx.state.writer(Slice::SungrowEmsSlave).ok();
        Arc::new(Self { ctx, origin, master, slave, cycle: StdMutex::new(None), halt_at: StdMutex::new(None) })
    }
    pub fn origin(&self) -> Instant {
        self.origin
    }
    /// Not-Halt-Eintritt: Zeitpunkt des Tors merken (Node liest `state.ctrl.pausedAt`, das der Kern vor den
    /// Geräte-Rücknahmen setzt; in Rust veröffentlicht der Kern die Scheibe erst danach).
    pub async fn note_halt(&self) {
        let at = self.ctx.gate.halt_info().await.map(|h| h.at_ms);
        *lock(&self.halt_at) = at;
    }
}

impl EmsEnv for CtxEmsEnv {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
    }
    fn state(&self) -> Value {
        let hub = &self.ctx.state;
        let mut meter = (*hub.get(Slice::Meter)).clone();
        let mut victron = (*hub.get(Slice::Victron)).clone();
        let mut ctrl = (*hub.get(Slice::Ctrl)).clone();
        if let Some(c) = lock(&self.cycle).as_ref() {
            attach_marks(self.origin, c, &mut meter, &mut victron);
        }
        if let Some(at) = *lock(&self.halt_at)
            && self.ctx.gate.is_halted()
        {
            if !ctrl.is_object() {
                ctrl = json!({});
            }
            if let Some(o) = ctrl.as_object_mut() {
                o.insert("pausedAt".into(), json!(at));
                o.insert("discretionaryWritesPaused".into(), json!(true));
            }
        }
        json!({ "victron": victron, "meter": meter, "ctrl": ctrl, "sungrowSecond": *hub.get(Slice::SungrowSecond) })
    }
    fn publish(&self, status_key: &str, status: Value) {
        let w = if status_key == "sungrowEmsSlave" { &self.slave } else { &self.master };
        if let Some(w) = w {
            w.set(status);
        }
    }
    fn push_log(&self, event: &str, data: Value, level: Level) {
        let sev = match level {
            Level::Info => infer_log_level(event),
            l => l.severity(),
        };
        self.ctx.events.push(event, data, sev);
    }
    fn read_only(&self) -> bool {
        self.ctx.gate.is_read_only()
    }
}

#[async_trait]
impl PollCycleListener for CtxEmsEnv {
    async fn after_poll(&self, cycle: &PollCycle) {
        *lock(&self.cycle) = Some(Cycle { mono: cycle.mono, meter: cycle.meter.clone(), victron: cycle.victron.clone() });
    }
}

/// Lesen über `ctx.ports.register_read` (`dvhub-read`).
pub struct CtxEmsBus {
    ctx: Ctx,
}

impl CtxEmsBus {
    pub fn new(ctx: Ctx) -> Arc<Self> {
        Arc::new(Self { ctx })
    }
}

/// Node-Fehlertexte des Modbus-Transports (`transport-modbus.js`), damit `classify_modbus_error` gleich einstuft.
pub fn bus_error(e: PortError) -> BusError {
    match e {
        PortError::Timeout => BusError::new("modbus timeout"),
        PortError::Rejected { code, message } if code == "modbus_exception" => BusError::new(message.unwrap_or(code)),
        PortError::Rejected { code, message } => BusError { message: message.unwrap_or_else(|| code.clone()), code: Some(code) },
        PortError::Unavailable(m) => BusError::new(m),
        e => BusError::new(e.to_string()),
    }
}

/// Anfrage für eine Verbindung: die Poller-Verbindung (`victron.host:port`) über den Poll-Griff, sonst fremdes Ziel.
pub fn read_request(cfg: &Value, conn: &Conn, fc: u8, address: u16, quantity: u16) -> RegisterReadRequest {
    let vh = cfg.pointer("/victron/host").and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
    let vp = to_number(cfg.pointer("/victron/port"));
    let vp = if vp.is_finite() && (1.0..=65535.0).contains(&vp) { vp as u16 } else { 502 };
    let host = conn.host.trim().to_lowercase();
    let poller = host.is_empty() || (host == vh && conn.port == vp);
    RegisterReadRequest {
        target: (!poller).then(|| RegisterTarget { host: conn.host.trim().to_string(), port: conn.port }),
        fc,
        address,
        quantity,
        unit_id: Some(conn.unit_id),
        timeout_ms: conn.timeout_ms.filter(|t| t.is_finite() && *t > 0.0).map(|t| t as u64),
    }
}

#[async_trait]
impl EmsBus for CtxEmsBus {
    async fn read(&self, conn: &Conn, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, BusError> {
        let req = read_request(&self.ctx.config.effective(), conn, fc, address, quantity);
        self.ctx.ports.register_read.get().read(req).await.map_err(bus_error)
    }
    /// Node `transport.type === 'modbus'` (Sungrow nur über Modbus; MQTT-Anlagen → kein Aktuator).
    fn is_modbus(&self) -> bool {
        self.ctx.config.effective().pointer("/victron/transport").and_then(Value::as_str) != Some("mqtt")
    }
}

/// Node `connOverride` des Slave (`schedule-eval.js:296`).
pub fn slave_conn_override(cfg: dvhub_core::ConfigHandle) -> ConnOverride {
    Arc::new(move || {
        let c = resolve_second_inverter(&cfg.effective());
        c.enabled.then(|| Conn {
            host: c.host.clone(),
            port: if c.port.is_finite() && (1.0..=65535.0).contains(&c.port) { c.port as u16 } else { 502 },
            unit_id: if c.unit_id.is_finite() && (0.0..=255.0).contains(&c.unit_id) { c.unit_id as u8 } else { 1 },
            timeout_ms: (c.timeout_ms.is_finite() && c.timeout_ms > 0.0).then_some(c.timeout_ms),
        })
    })
}

/// Master und Slave wie Node `schedule-eval.js:290–302`.
pub fn build_pair(ctx: &Ctx, env: Arc<CtxEmsEnv>, bus: Arc<dyn EmsBus>) -> (Arc<SungrowEms>, Arc<SungrowEms>) {
    let data = &ctx.paths.data_dir;
    let mut sd = EmsDeps::new(env.clone(), bus.clone(), ctx.gate.clone(), ctx.clock.clone());
    sd.mono_origin = env.origin();
    sd.is_slave = true;
    sd.status_key = Some("sungrowEmsSlave".into());
    sd.state_path = Some(data.join("sungrow_ems_slave_state.json"));
    sd.conn_override = Some(slave_conn_override(ctx.config.clone()));
    let slave = SungrowEms::new(sd);
    let mut md = EmsDeps::new(env.clone(), bus, ctx.gate.clone(), ctx.clock.clone());
    md.mono_origin = env.origin();
    md.status_key = Some("sungrowEms".into());
    md.state_path = Some(data.join("sungrow_ems_state.json"));
    md.slave = Some(slave.clone());
    // Node server.js:1582 (nur im Laufzeitprozess): der Master trägt die zweite Ablage des Tages-Schreibzählers in /run
    // (P07-10, `createWriteDayMirror`); der Slave bekommt keinen (ems/mod.rs erzwingt für ihn ohnehin `None`).
    md.write_day_mirror = Some(Arc::new(FileWriteDayMirror::new(data.to_path_buf())));
    (SungrowEms::new(md), slave)
}

/// Ergebnis von `applySetpoint` in Port-Form. `releasePending`/`deferred` (Node `schedule-eval.js:2543–2554`: kein
/// `control_write_error`, der Sollwert bleibt, `emsFailure`) gehen über die eigenen Felder, nicht
/// als `blocked` (der Kern nähme den Sollwert zurück) und nicht als `read_error` (sonst `readError: true`).
pub fn apply_out(r: &Value, seq: u64) -> ActuatorApply {
    let t = |k: &str| r.get(k) == Some(&Value::Bool(true));
    ActuatorApply {
        ok: t("ok"),
        blocked: t("blocked"),
        read_error: t("readError"),
        error: r.get("error").filter(|e| !e.is_null()).map(|e| dvhub_config::js::to_js_string(Some(e))),
        seq: Some(seq),
        release_pending: t("releasePending"),
        deferred: t("deferred"),
        pending: false,
    }
}

/// Port `BatteryActuator` mit dem Sungrow-EMS unter `sungrow-ems`; alles andere an den vorher eingesetzten Anbieter.
pub struct SungrowBatteryPort {
    ems: Arc<SungrowEms>,
    inner: Arc<dyn BatteryActuator>,
    env: Arc<CtxEmsEnv>,
    ctx: Ctx,
}

impl SungrowBatteryPort {
    pub fn new(ems: Arc<SungrowEms>, inner: Arc<dyn BatteryActuator>, env: Arc<CtxEmsEnv>, ctx: Ctx) -> Self {
        Self { ems, inner, env, ctx }
    }
    /// Sungrow-EMS im Spiel (Profil aktiv oder DVhub besitzt noch einen Betrieb).
    fn sungrow_present(&self) -> bool {
        sungrow_ems_conf(&self.ctx.config.effective()).is_some() || self.ems.owns_control() || self.ems.release_pending()
    }
}

#[async_trait]
impl BatteryActuator for SungrowBatteryPort {
    fn supports(&self, name: &str) -> bool {
        name == SUNGROW_EMS || self.inner.supports(name)
    }
    fn accept_seq(&self, name: &str) -> Option<u64> {
        if name == SUNGROW_EMS { Some(self.ems.accept_seq_now()) } else { self.inner.accept_seq(name) }
    }
    async fn apply_setpoint(&self, name: &str, target: BatteryTarget, value: f64, source: &str, opts: ApplyOptions) -> ActuatorApply {
        if name != SUNGROW_EMS {
            return self.inner.apply_setpoint(name, target, value, source, opts).await;
        }
        if target != BatteryTarget::GridSetpointW {
            return ActuatorApply { ok: false, error: Some(format!("unsupported emulate: {name}")), ..ActuatorApply::default() };
        }
        let r = self.ems.apply_setpoint(value, source, opts.no_grid_charge, opts.release_for_floor, opts.eos_grid_charge).await;
        apply_out(&r, self.ems.accept_seq_now())
    }
    async fn revoke(&self, name: &str, reason: &str, unless_accepted_after: Option<u64>) -> Revoke {
        if name != SUNGROW_EMS {
            return self.inner.revoke(name, reason, unless_accepted_after).await;
        }
        let r = self.ems.revoke(reason, unless_accepted_after).await;
        Revoke { revoked: r.get("revoked") == Some(&Value::Bool(true)), idle: r.get("idle") == Some(&Value::Bool(true)) }
    }
    /// Nur die übrigen Hersteller: der Sungrow-EMS hat seinen eigenen Takt (Node `sungrowTickInterval`).
    async fn tick(&self) {
        self.inner.tick().await;
    }
    /// Not-Halt: erst der Sungrow-EMS (Node `batteryEms`), dann die übrigen (Node `batteryActuators`). Das Protokoll
    /// `emergency_stop_neutralize_failed` schreibt der Kern aus `emergency_stop`, hier nicht.
    async fn release_all(&self, reason: &str) {
        if reason == "emergency_stop" {
            self.env.note_halt().await;
            let _ = self.ems.emergency_stop().await;
        } else {
            warn_failed(reason, &self.ems.release_control(reason).await);
        }
        self.inner.release_all(reason).await;
    }
    /// Node `control-commands.js:236–240`: `['batteryEms', sungrowEms.emergencyStop()]`, dann
    /// `['batteryActuators', batteryActuators.emergencyStop()]` (vom übrigen Anbieter). `ok:false` protokolliert der Kern.
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        self.env.note_halt().await;
        let mut out = vec![("batteryEms".to_string(), self.ems.emergency_stop().await)];
        out.extend(self.inner.emergency_stop().await);
        out
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        let mut out = vec![("batteryEms".to_string(), self.ems.emergency_stop_retry().await)];
        out.extend(self.inner.emergency_stop_retry().await);
        out
    }
    fn status(&self) -> Vec<ActuatorStatus> {
        let mut v = self.inner.status();
        if self.sungrow_present() {
            let detail = self.ems.last_status().as_object().cloned().unwrap_or_default();
            v.push(ActuatorStatus { actuator: SUNGROW_EMS.into(), owns: self.ems.owns_control(), detail });
        }
        v
    }
}

/// Der Dienst.
#[derive(Default)]
pub struct SungrowService {
    ems: StdMutex<Option<Arc<SungrowEms>>>,
    task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
}

impl SungrowService {
    /// Der laufende Master (Tests).
    pub fn master(&self) -> Option<Arc<SungrowEms>> {
        lock(&self.ems).clone()
    }
}

#[async_trait]
impl Service for SungrowService {
    fn name(&self) -> &'static str {
        "sungrowEms"
    }
    fn stop_stage(&self) -> dvhub_core::service::StopStage {
        dvhub_core::service::StopStage::Release
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let env = CtxEmsEnv::new(ctx.clone());
        ctx.ports.poll_cycle.add("sungrowEms", env.clone() as Arc<dyn PollCycleListener>);
        let (master, _slave) = build_pair(&ctx, env.clone(), CtxEmsBus::new(ctx.clone()));
        let inner = ctx.ports.battery.get();
        ctx.ports.battery.install(Arc::new(SungrowBatteryPort::new(master.clone(), inner, env, ctx.clone())));
        *routes::active().write().unwrap_or_else(PoisonError::into_inner) = Some(master.clone());
        *lock(&self.ems) = Some(master.clone());
        let c = ctx.clone();
        let task = tokio::spawn(async move {
            loop {
                let ms = sungrow_tick_ms(&c.config.effective());
                tokio::select! {
                    () = c.shutdown.wait() => break,
                    () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
                let _ = master.tick().await;
            }
        });
        *lock(&self.task) = Some(task);
        Ok(())
    }
    /// Node `safeAsync('sungrowEms.release', () => ctx.sungrowEms?.releaseControl?.('shutdown'))`.
    async fn stop(&self) {
        if let Some(t) = lock(&self.task).take() {
            t.abort();
        }
        let ems = lock(&self.ems).clone();
        if let Some(ems) = ems {
            warn_failed("shutdown", &ems.release_control("shutdown").await);
        }
    }
}

/// Eine gescheiterte Rücknahme bleibt nicht still.
fn warn_failed(reason: &str, out: &Value) {
    if out.get("ok") == Some(&Value::Bool(false)) {
        let error = out.get("error").and_then(Value::as_str).unwrap_or("unknown");
        tracing::warn!(reason, error, "Sungrow: Rücknahme gescheitert");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `apply_out` liest `releasePending`/`deferred` nur über die eigenen
    /// Felder. Ein Ergebnis `{ok:true, blocked:false, releasePending:true, deferred:true}` darf deshalb weder
    /// `blocked` (`dvhub-kern`: `emsFailure = r?.blocked !== true`) noch `read_error` tragen.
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
