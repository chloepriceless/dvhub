//! Netzanschluss-Wächter im laufenden Prozess: Umgebung aus `Ctx` für [`GcService`], Takt je Zählerabfrage (Node
//! polling.js `ctx.gridConnection.pollTick()` – hier: jede neue Scheibe `meter`) plus Rückfalltakt alle 5 s, die
//! Haken des Regeltakts (`GridHooks::battery_ceiling_w`, `discharge_floor_w`, `persisted_restore_w`), die Akku-Hilfe
//! für §14a und Peak Shaving ([`AssistProvider`], Node `ctx.batteryAssist`) und die Scheibe `gridConnection`
//! (Kachel, Node `ctx.gridConnection.summary()`).
//!
//! Geräte-Quellen kommen über die Kern-Ports (evcc-Status und Ladestand `vehicle_view`, Brücke `evcc_bridge`, Lizenz,
//! EEBUS-Verbraucher, EOS-Abgleich), das Protokoll der Steuerereignisse über den Telemetrie-Sink (P04-19). Was
//! `dvhub-core` (noch) nicht anbietet, fehlt wie in Node ohne den Teil (`has` = false): Brücken-Freigabe und -Anwenden,
//! my-PV. Die Entladegrenze der Akku-Hilfe und der neu gedeckelte Netz-Sollwert gehen als Befehl
//! `apply_control_target` an den Kern (`scheduler`); solange der Kern ihn nicht kennt, kommt `{ok:false}`
//! zurück und der Wächter meldet das wie Node.
//!
//! Asynchrones läuft nie unter der Sperre des Dienstes: die Umgebung sammelt Aufträge, die nach dem Aufruf starten
//! und ihre Fortsetzung (`assist_done`, `assist_end`, `reassert_fail`) wieder unter der Sperre abliefern.

use crate::grid_connection::{Cont, FALLBACK_TICK_MS, GcCap, GcEnv, GcService};
use crate::netz::{AssistProvider, node_state};
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::{Ctx, Service, Severity, Slice, SliceWriter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Merker der Akku-Hilfe (Node `GRID_CONNECTION_ASSIST_PATH`).
pub const ASSIST_FILE: &str = "grid_connection_assist.json";
/// Postfach des Kerns (dvhub-kern `BUS_TARGET`).
const KERN: &str = "scheduler";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Auftrag, der nach dem Aufruf (ohne Sperre) läuft.
enum Job {
    Apply(Box<Apply>),
    P14aUpdate,
    EosSync,
    /// Node `Promise.resolve(ctx.eosEvccBridge.apply()).then(wallboxDone, wallboxFail)` (1452): neuen Wallbox-Deckel
    /// sofort durchsetzen, nicht erst im nächsten Brücken-Takt (sicherheitsrelevant).
    BridgeApply,
}

struct Apply {
    target: String,
    value: Value,
    source: Value,
    opts: Option<Value>,
    cont: Cont,
}

/// Dienst + gemeinsamer Zustand.
pub struct GcRuntime {
    svc: Mutex<GcService>,
    data_dir: PathBuf,
    base: Instant,
    slice: Option<SliceWriter>,
    /// §14a neu rechnen (EEBUS-Grenzen geändert); gesetzt von `services()`.
    pub(crate) p14a: std::sync::OnceLock<Arc<crate::p14a_dienst::P14aRuntime>>,
}

impl GcRuntime {
    pub fn new(ctx: &Ctx) -> Arc<Self> {
        let data_dir = ctx.paths.data_dir.clone();
        let base = Instant::now();
        let mut jobs = Vec::new();
        let svc = {
            let mut env = CtxEnv { ctx, data_dir: &data_dir, base, cfg: None, state: None, jobs: &mut jobs, p14a: false };
            GcService::new(&mut env)
        };
        Arc::new(Self {
            svc: Mutex::new(svc),
            data_dir,
            base,
            slice: ctx.state.writer(Slice::GridConnection).ok(),
            p14a: std::sync::OnceLock::new(),
        })
    }

    fn with<R>(self: &Arc<Self>, ctx: &Ctx, f: impl FnOnce(&mut GcService, &mut dyn GcEnv) -> R) -> R {
        let mut jobs = Vec::new();
        let r = {
            let mut svc = lock(&self.svc);
            let mut env = CtxEnv {
                ctx,
                data_dir: &self.data_dir,
                base: self.base,
                cfg: None,
                state: None,
                jobs: &mut jobs,
                p14a: self.p14a.get().is_some(),
            };
            f(&mut svc, &mut env)
        };
        for j in jobs {
            self.spawn(ctx, j);
        }
        r
    }

    fn spawn(self: &Arc<Self>, ctx: &Ctx, job: Job) {
        match job {
            Job::P14aUpdate => {
                if let Some(p) = self.p14a.get() {
                    p.update(ctx);
                }
            }
            Job::BridgeApply => {
                let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
                let port = ctx.ports.evcc_bridge.get();
                let rt = Arc::clone(self);
                let ctx = ctx.clone();
                handle.spawn(async move {
                    let r = port.apply().await;
                    rt.with(&ctx, |s, e| s.wallbox_done(e, &r));
                    rt.publish(&ctx);
                });
            }
            Job::EosSync => {
                let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
                let port = ctx.ports.eos_config_sync.get();
                handle.spawn(async move {
                    port.sync().await;
                });
            }
            Job::Apply(a) => {
                let Apply { target, value, source, opts, cont } = *a;
                let rt = Arc::clone(self);
                let ctx = ctx.clone();
                let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
                handle.spawn(async move {
                    let payload = json!({"target": target, "value": value, "source": source, "origin": opts});
                    let cmd = Command::new("apply_control_target", payload, CommandOrigin::Internal("grid_connection"));
                    let reply = ctx.bus.call(KERN, cmd, Duration::from_secs(30)).await;
                    match cont {
                        Cont::Assist => {
                            let res = reply.unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}));
                            rt.with(&ctx, |s, e| s.assist_done(e, &res));
                            rt.with(&ctx, |s, e| s.assist_end(e));
                        }
                        Cont::Reassert => {
                            if let Err(err) = reply {
                                rt.with(&ctx, |s, e| s.reassert_fail(e, &err.to_string()));
                            }
                        }
                    }
                    rt.publish(&ctx);
                });
            }
        }
    }

    /// Node `pollTick()`; danach die Kachel neu.
    pub fn poll_tick(self: &Arc<Self>, ctx: &Ctx) -> Value {
        let r = self.with(ctx, |s, e| s.tick(e));
        self.publish(ctx);
        r
    }

    /// Rückfalltakt.
    pub fn interval(self: &Arc<Self>, ctx: &Ctx) {
        self.with(ctx, |s, e| s.interval(e));
        self.publish(ctx);
    }

    /// Node `summary()`.
    pub fn summary(self: &Arc<Self>, ctx: &Ctx) -> Value {
        self.with(ctx, |s, e| s.summary(e))
    }

    fn publish(self: &Arc<Self>, ctx: &Ctx) {
        if let Some(w) = &self.slice {
            w.set(self.summary(ctx));
        }
    }

    pub fn battery_ceiling_w(self: &Arc<Self>, ctx: &Ctx) -> Option<f64> {
        self.with(ctx, |s, e| s.battery_ceiling_w(e))
    }
    pub fn discharge_floor_w(self: &Arc<Self>, ctx: &Ctx) -> Option<f64> {
        self.with(ctx, |s, e| s.discharge_floor_w(e))
    }
    pub fn persisted_restore_w(&self) -> Option<f64> {
        lock(&self.svc).persisted_restore_w()
    }
    pub fn cap_w(self: &Arc<Self>, ctx: &Ctx, id: &str) -> Option<f64> {
        self.with(ctx, |s, e| s.cap_w(e, id))
    }
    pub fn eebus_caps(self: &Arc<Self>, ctx: &Ctx) -> Value {
        self.with(ctx, |s, e| s.eebus_caps(e))
    }
}

/// Akku-Hilfe für andere Quellen (Node `ctx.batteryAssist`, server.js).
pub struct GcAssist {
    pub rt: Arc<GcRuntime>,
    pub ctx: Ctx,
}

impl AssistProvider for GcAssist {
    fn request(&self, req: &Value) -> Value {
        self.rt.with(&self.ctx, |s, e| s.assist_request(e, req))
    }
    fn release(&self, source: &str) {
        lock(&self.rt.svc).assist_release(&json!(source));
    }
    fn status(&self, source: &str) -> Value {
        self.rt.with(&self.ctx, |s, e| s.assist_status(e, &json!(source)))
    }
    fn eebus_caps(&self) -> Value {
        self.rt.eebus_caps(&self.ctx)
    }
}

struct CtxEnv<'a> {
    ctx: &'a Ctx,
    data_dir: &'a PathBuf,
    base: Instant,
    cfg: Option<dvhub_core::SharedConfig>,
    state: Option<Value>,
    jobs: &'a mut Vec<Job>,
    p14a: bool,
}

impl CtxEnv<'_> {
    fn path(&self) -> PathBuf {
        self.data_dir.join(ASSIST_FILE)
    }
    /// Merker der Akku-Hilfe nur vormerken: hier ist der Wächter gesperrt.
    fn assist_later(&self, text: Option<String>) {
        let events = self.ctx.events.clone();
        dvhub_core::durable::later(&self.path(), text.map(String::into_bytes), false, dvhub_core::durable::Flush::Full, move |e| {
            events.push("grid_connection_error", json!({"phase": "assist_persist", "error": e}), Severity::Warn);
        });
    }
}

impl GcEnv for CtxEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono(&mut self) -> f64 {
        self.base.elapsed().as_secs_f64() * 1000.0
    }
    fn wall(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.get_or_insert_with(|| self.ctx.config.effective()).clone()
    }
    fn state(&mut self) -> Value {
        self.state.get_or_insert_with(|| node_state(self.ctx)).clone()
    }
    fn has(&self, cap: GcCap) -> bool {
        match cap {
            GcCap::AssistPath => true,
            GcCap::ApplyControlTarget => self.ctx.bus.targets().iter().any(|t| t == KERN),
            GcCap::P14aUpdate => self.p14a,
            // Quellen der Geräte (Node `devices(c)`) über die Kern-Ports; `None` = Dienst/Methode fehlt wie in Node.
            GcCap::EvccStatus => self.ctx.ports.vehicle_view.get().evcc_status().is_some(),
            GcCap::ChargerFresh => self.ctx.ports.vehicle_view.get().charger_fresh().is_some(),
            GcCap::Bridge => self.ctx.ports.evcc_bridge.get().available(),
            GcCap::LicensePro | GcCap::EebusDevices | GcCap::EosSync => true,
            // `eosEvccBridge.getOverride/apply` gehören zur Brücke, `mypvRegulator.getStatus` zum Regler.
            GcCap::BridgeOverride | GcCap::BridgeApply => self.ctx.ports.evcc_bridge.get().available(),
            GcCap::Mypv | GcCap::MypvStatus => self.ctx.ports.heater_halt.get().status().is_some(),
            // Protokoll in die Steuerereignisse (P04-19): `telemetrySafeWrite` schreibt über den Telemetrie-Sink.
            GcCap::TelemetrySafeWrite => true,
        }
    }
    /// Die Scheiben tragen keine Erzeuger-Marken (A24): Alter nach der Wanduhr wie Node ohne Marke.
    fn stamp_age(&mut self, _at: &str) -> Option<f64> {
        None
    }
    fn stamp_of(&mut self, _at: &str) -> Option<f64> {
        None
    }
    fn evcc_status(&mut self) -> Value {
        self.ctx.ports.vehicle_view.get().evcc_status().unwrap_or(Value::Null)
    }
    fn charger_fresh(&mut self) -> Value {
        self.ctx.ports.vehicle_view.get().charger_fresh().unwrap_or(Value::Null)
    }
    fn bridge_override(&mut self) -> Value {
        self.ctx.ports.evcc_bridge.get().get_override()
    }
    /// Nach dem Aufruf, ohne Warten (Node `Promise.resolve(...).then/.catch`).
    fn bridge_apply(&mut self) {
        self.jobs.push(Job::BridgeApply);
    }
    /// Node `licenseService.isProActive()`.
    fn license_pro_active(&mut self) -> Value {
        Value::Bool(self.ctx.license.status().pro)
    }
    fn mypv_status(&mut self) -> Value {
        self.ctx.ports.heater_halt.get().status().unwrap_or(Value::Null)
    }
    /// Node `ctx.eebus.consumptionDevices()`.
    fn eebus_devices(&mut self) -> Value {
        Value::Array(self.ctx.ports.eebus.get().consumption_devices())
    }
    fn p14a_update(&mut self) -> Result<(), String> {
        self.jobs.push(Job::P14aUpdate);
        Ok(())
    }
    /// Node `Promise.resolve(ctx.eosConfigSync?.sync?.()).catch(() => {})`: nach dem Aufruf, ohne Warten.
    fn eos_sync(&mut self) {
        self.jobs.push(Job::EosSync);
    }
    fn apply_control_target(&mut self, target: &str, value: Value, source: Value, opts: Option<Value>, cont: Cont) {
        self.jobs.push(Job::Apply(Box::new(Apply { target: target.into(), value, source, opts, cont })));
    }
    /// Node `services/grid-connection/index.js:1101–1107`: `protocol(eventType, meta, valueNum)` schreibt über
    /// `ctx.telemetrySafeWrite(() => telemetryStore.writeControlEvent({eventType, target:'grid_connection', valueNum,
    /// reason: eventType, source:'runtime', meta}))` ein Steuerereignis (Vorbild [`crate::grid_share::lock_change`]).
    /// Fehlende Felder werden zu `None`/`Value::Null`, nie ein Panic (Node: „Protokoll darf nie stören“).
    fn protocol(&mut self, event: Value) {
        let text = |k: &str| event.get(k).and_then(Value::as_str).map(str::to_owned);
        self.ctx.ports.telemetry_sink.get().push_event(dvhub_core::ports::ControlEvent {
            ts_ms: self.ctx.clock.now_ms(),
            event_type: text("eventType").unwrap_or_default(),
            target: text("target"),
            value_num: event.get("valueNum").and_then(Value::as_f64),
            value_text: None,
            reason: text("reason"),
            source: text("source"),
            actor: None,
            meta: event.get("meta").cloned().unwrap_or(Value::Null),
        });
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        let sev = match level {
            Some("warn") => Severity::Warn,
            Some("error") => Severity::Error,
            _ => Severity::Info,
        };
        self.ctx.events.push(event, data, sev);
    }
    fn assist_read(&mut self) -> Option<String> {
        crate::text_of(&self.path()).ok()
    }
    fn assist_write(&mut self, data: &Value) -> Result<(), String> {
        self.assist_later(Some(format!("{data}\n")));
        Ok(())
    }
    fn assist_rm(&mut self) -> Result<(), String> {
        self.assist_later(None);
        Ok(())
    }
}

/// Takt: je neue Zählerscheibe `pollTick`, Rückfalltakt alle 5 s (Node `start()`).
pub struct GcTakt {
    rt: Arc<GcRuntime>,
}

impl GcTakt {
    pub fn new(rt: Arc<GcRuntime>) -> Arc<Self> {
        Arc::new(Self { rt })
    }
}

#[async_trait::async_trait]
impl Service for GcTakt {
    fn name(&self) -> &'static str {
        "grid_connection"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let rt = Arc::clone(&self.rt);
        if !lock(&rt.svc).start() {
            return Ok(());
        }
        let stop = ctx.shutdown.clone();
        let mut meter = ctx.state.subscribe(Slice::Meter);
        tokio::spawn(async move {
            rt.publish(&ctx);
            let mut iv = tokio::time::interval(Duration::from_millis(FALLBACK_TICK_MS as u64));
            iv.tick().await;
            loop {
                tokio::select! {
                    _ = iv.tick() => rt.interval(&ctx),
                    r = meter.changed() => {
                        if r.is_err() { break; }
                        let _ = rt.poll_tick(&ctx);
                    }
                    () = stop.wait() => break,
                }
            }
            lock(&rt.svc).stop();
        });
        Ok(())
    }
    async fn stop(&self) {}
}
