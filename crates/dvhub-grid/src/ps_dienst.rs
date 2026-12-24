//! Peak-Shaving-Dienst im laufenden Prozess: Umgebung aus `Ctx` für [`PsService`], Takt je Zählerabfrage (Node
//! polling.js `ctx.peakShaving.pollTick()` – hier: jede neue Scheibe `meter`), Spitzen alle 5 min, Deckel im Regeltakt
//! (`GridHooks::peak_shaving_clamp`, Node schedule-eval `peakShavingControl` + `clampGridSetpoint`) und die Scheibe
//! `peakShaving` (`/api/status`, Node `ctx.peakShaving.summary()`).
//!
//! Zustand wie Node `ctx.state` aus den Scheiben (`victron`, `meter`, `ctrl`, `schedule`, `sungrowSecond`). Den Merker
//! der Akku-Hilfe (`state.ctrl._peakShaving.assist`) hält dieser Dienst selbst (die Scheibe `ctrl` schreibt nur `dvhub-kern`)
//! und legt ihn beim Lesen darüber. Datenbank (`telemetryStore`) und EOS-Abgleich (`eosConfigSync`) kommen über die
//! Ports `peak_store` (`dvhub-store`) und `eos_config_sync`: ohne verdrahteten Port rechnet der Dienst wie Node ohne
//! diese Teile (`peaks.error = 'no_database'`, kein Neuabgleich).

use crate::netz::{AssistProvider, node_state};
use crate::peak_shaving_peak_shaving::{Ctl, PEAK_REFRESH_MS, PeakStore, PsCap, PsEnv, PsService};
use dvhub_control::peak_shaving::{Lever, TelemetryInputs, clamp_grid_setpoint, peak_shaving_telemetry};
use dvhub_core::ports::PeakClamp;
use dvhub_core::{Ctx, Service, Slice, SliceWriter};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Dienst + gemeinsamer Zustand (Regeltakt und Anzeige lesen ihn).
pub struct PsRuntime {
    svc: Mutex<PsService>,
    /// `state.ctrl._peakShaving.assist` (`None` = nie gesetzt: dann gilt, was in der Scheibe steht).
    assist: Mutex<Option<Value>>,
    slice: Option<SliceWriter>,
    base: Instant,
    /// Akku-Hilfe des Netzanschluss-Wächters (Node `ctx.batteryAssist`).
    pub(crate) assist_provider: OnceLock<Arc<dyn AssistProvider>>,
    /// Ersatz-Ablage für Tests (sonst `ctx.ports.peak_store`).
    store: OnceLock<Arc<dyn PeakStore>>,
    /// Für den EOS-Abgleich im Hintergrund (Node `Promise.resolve(ctx.eosConfigSync.sync())`).
    me: std::sync::Weak<PsRuntime>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl PsRuntime {
    pub fn new(ctx: &Ctx) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            svc: Mutex::new(PsService::new()),
            assist: Mutex::new(None),
            slice: ctx.state.writer(Slice::PeakShaving).ok(),
            base: Instant::now(),
            assist_provider: OnceLock::new(),
            store: OnceLock::new(),
        })
    }

    /// Ablage ersetzen (Tests); sonst gilt `ctx.ports.peak_store` (`dvhub-store`).
    pub fn set_store(&self, store: Arc<dyn PeakStore>) {
        let _ = self.store.set(store);
    }

    fn with<R>(&self, ctx: &Ctx, f: impl FnOnce(&mut PsService, &mut CtxEnv<'_>) -> R) -> R {
        let mut svc = lock(&self.svc);
        let mut env = CtxEnv { ctx, rt: self, cfg: None };
        f(&mut svc, &mut env)
    }

    /// Node `pollTick()` und danach die Scheibe neu.
    pub fn poll_tick(&self, ctx: &Ctx) -> Option<Ctl> {
        let r = self.with(ctx, |s, e| s.poll_tick(e));
        self.publish(ctx);
        r
    }

    /// Node `summary()`.
    pub fn summary(&self, ctx: &Ctx) -> Value {
        self.with(ctx, |s, e| s.summary(e))
    }

    fn publish(&self, ctx: &Ctx) {
        if let Some(w) = &self.slice {
            w.set(self.summary(ctx));
        }
    }

    /// Node `refreshPeaks()`.
    pub async fn refresh_peaks(&self, ctx: &Ctx) {
        let Some(job) = self.with(ctx, |s, e| s.refresh_begin(e, None)) else { return };
        let store = self.store.get().cloned().unwrap_or_else(|| ctx.ports.peak_store.get());
        let res = if store.available() { job.run(store.as_ref()).await } else { Err("no_database".into()) };
        lock(&self.svc).refresh_end(res);
        self.publish(ctx);
    }

    /// Node schedule-eval `peakShavingControl(cfg)` vor der Hebel-Prüfung: Ergebnis von `ctx.peakShaving.control(cfg)`.
    pub fn control_r(&self, ctx: &Ctx, cfg: &Value) -> dvhub_control::peak_shaving::PeakShaving {
        self.with(ctx, |s, e| s.control(e, Some(cfg.clone().into()), None)).r
    }

    /// Node `eosTargetW(cfg)`: eingestelltes bzw. an die Spitze angepasstes Ziel (`None` = aus).
    pub fn eos_target_w(&self, ctx: &Ctx, cfg: &Value) -> Option<f64> {
        self.with(ctx, |s, e| s.eos_target_w(e, Some(cfg.clone().into())))
    }

    /// Deckel des Netz-Sollwerts im Regeltakt (Node schedule-eval: `peakShavingControl(cfg)` – nur der Victron-Hebel
    /// regelt dort – und `clampGridSetpoint(value, ps, peakShavingTelemetry(state, cfg, ps))`). `None` = nicht aktiv.
    pub fn clamp(&self, ctx: &Ctx, cfg: &Value, value: f64) -> Option<PeakClamp> {
        let ps = self.with(ctx, |s, e| s.control(e, Some(cfg.clone().into()), None));
        if !ps.r.active || ps.r.lever != Lever::Victron {
            return None;
        }
        let state = node_state(ctx);
        let now = ctx.clock.now_ms() as f64;
        let tel = peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&state), Some(cfg)), Some(&ps.r), now);
        let res = clamp_grid_setpoint(value, &ps.r, Some(&tel));
        Some(PeakClamp {
            value: res.value,
            clamped: res.clamped,
            mode: res.mode.map(|m| m.as_str().to_string()),
            reason: res.reason.map_or_else(String::new, |r| r.as_str().to_string()),
            limit_w: ps.r.limit_w,
            target_w: ps.r.target_w,
            budget_mode: ps.budget.as_ref().map(|b| b.mode.as_str().to_string()),
        })
    }

    /// Node `stop()`: Akku-Hilfe zurück.
    pub fn stop(&self, ctx: &Ctx) {
        self.with(ctx, |s, e| s.stop(e));
    }
}

struct CtxEnv<'a> {
    ctx: &'a Ctx,
    rt: &'a PsRuntime,
    cfg: Option<dvhub_core::SharedConfig>,
}

impl PsEnv for CtxEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono(&mut self) -> f64 {
        self.rt.base.elapsed().as_secs_f64() * 1000.0
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.get_or_insert_with(|| self.ctx.config.effective()).clone()
    }
    fn state(&mut self) -> Value {
        let mut s = node_state(self.ctx);
        if let Some(a) = lock(&self.rt.assist).clone() {
            let ctrl = s.as_object_mut().and_then(|o| o.get_mut("ctrl")).filter(|c| c.is_object());
            if let Some(c) = ctrl {
                let ps = c.as_object_mut().expect("Objekt").entry("_peakShaving").or_insert_with(|| json!({}));
                if !ps.is_object() {
                    *ps = json!({});
                }
                ps["assist"] = a;
            }
        }
        s
    }
    fn has(&self, cap: PsCap) -> bool {
        match cap {
            PsCap::AssistRequest | PsCap::AssistRelease | PsCap::AssistStatus => self.rt.assist_provider.get().is_some(),
            PsCap::GridImportPeak | PsCap::PeakBillingMonths => {
                self.rt.store.get().is_some() || self.ctx.ports.peak_store.get().available()
            }
            PsCap::EosConfigSync => self.ctx.ports.eos_config_sync.get().available(),
        }
    }
    fn assist_request(&mut self, req: Value) -> Value {
        self.rt.assist_provider.get().map_or(Value::Null, |a| a.request(&req))
    }
    fn assist_release(&mut self, source: &str) {
        if let Some(a) = self.rt.assist_provider.get() {
            a.release(source);
        }
    }
    fn assist_status(&mut self, source: &str) -> Result<Value, String> {
        Ok(self.rt.assist_provider.get().map_or(Value::Null, |a| a.status(source)))
    }
    /// Node `Promise.resolve(ctx.eosConfigSync.sync()).then(…).catch(…).finally(…)`: im Hintergrund.
    fn eos_sync(&mut self) -> Result<(), String> {
        let (Some(rt), Ok(h)) = (self.rt.me.upgrade(), tokio::runtime::Handle::try_current()) else {
            return Err("kein Laufzeit-Kontext".into());
        };
        let port = self.ctx.ports.eos_config_sync.get();
        h.spawn(async move {
            let res = port.sync().await;
            let mut svc = lock(&rt.svc);
            svc.eos_sync_done(&res);
            svc.eos_sync_end();
        });
        Ok(())
    }
    fn log(&mut self, event: &str, details: Value, level: Option<&str>) {
        self.ctx.events.push(event, details, dvhub_core::events::severity_error_warn(level));
    }
    fn set_assist(&mut self, v: Value) {
        *lock(&self.rt.assist) = Some(v);
    }
}

/// Takt: je neue Zählerscheibe `pollTick`, alle 5 min die Spitzen (Node `start()`).
pub struct PsTakt {
    rt: Arc<PsRuntime>,
}

impl PsTakt {
    pub fn new(rt: Arc<PsRuntime>) -> Arc<Self> {
        Arc::new(Self { rt })
    }
}

#[async_trait::async_trait]
impl Service for PsTakt {
    fn name(&self) -> &'static str {
        "peak_shaving"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let rt = Arc::clone(&self.rt);
        if !lock(&rt.svc).start() {
            return Ok(());
        }
        let stop = ctx.shutdown.clone();
        let mut meter = ctx.state.subscribe(Slice::Meter);
        tokio::spawn(async move {
            rt.refresh_peaks(&ctx).await;
            rt.publish(&ctx);
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(PEAK_REFRESH_MS));
            iv.tick().await;
            loop {
                tokio::select! {
                    _ = iv.tick() => rt.refresh_peaks(&ctx).await,
                    r = meter.changed() => {
                        if r.is_err() { break; }
                        let _ = rt.poll_tick(&ctx);
                    }
                    () = stop.wait() => break,
                }
            }
            rt.stop(&ctx);
        });
        Ok(())
    }
    async fn stop(&self) {}
}
