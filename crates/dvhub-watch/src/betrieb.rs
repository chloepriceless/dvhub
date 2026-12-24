//! Betrieb: Begrenzer 2706 und feste Einspeisegrenze als Dienst im Gerüst (Node `server.js` 1787–1833 @84694cce).
//!
//! * Der Begrenzer (`ctx.feedInLimit`) ist prozessweit einer; andere Pakete (DV-Teilvorgabe `dvhub-sungrow`, EEBUS-LPP `dvhub-devices`) holen
//!   ihn mit [`feed_in_limit_arbiter`] und setzen ihre Quelle.
//! * Der Schreibweg `applyLimit` ist Node `scheduler.applyDvFeedInLimit` (`schedule-eval.js:1154`, Sequenz mit
//!   Sicherung/Rückstellung über das Tor) – er gehört dem Regeltakt (`dvhub-kern`). Er wird mit [`set_apply_limit`] eingesetzt;
//!   bis dahin wird nichts geschrieben und einmal `feed_in_limit_unwired` protokolliert (1.1-dev startet ohnehin nur
//!   lesend).
//! * `isPaused` = Not-Halt am Tor (Node `state.ctrl.discretionaryWritesPaused`).
//! * Die feste Einspeisegrenze taktet alle 5 s, der erste Takt sofort (Node `start`).
//!
//! Der Entlade-Wächter und der Einfrier-Wächter laufen im Poll-Takt (Node `polling.js:1777/1781`), also beim Poller
//! (`dvhub-read`), die Kreuzprobe braucht den MQTT-Client (`dvhub-read`) – beide Pakete binden die Typen aus diesem Crate ein.

use crate::feed_in_cap::{FeedInCap, FeedInCapEnv, LoopState, MeterView};
use crate::feed_in_limit_arbiter::{ApplyError, ApplyLimit, FeedInLimitArbiter};
use crate::js::MonoMs;
use async_trait::async_trait;
use dvhub_core::service::{Phase, Service};
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, Severity};
use serde_json::Value as J;
use std::sync::{Arc, OnceLock, RwLock};

/// Takt der festen Einspeisegrenze.
pub const FEED_IN_CAP_TICK_MS: u64 = 5000;

static CAP: RwLock<Option<Arc<FeedInCap>>> = RwLock::new(None);
static ARBITER: RwLock<Option<Arc<FeedInLimitArbiter>>> = RwLock::new(None);
static APPLY: RwLock<Option<ApplyLimit>> = RwLock::new(None);

fn read<T: Clone>(l: &RwLock<Option<T>>) -> Option<T> {
    l.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn write<T>(l: &RwLock<Option<T>>, v: Option<T>) {
    *l.write().unwrap_or_else(|e| e.into_inner()) = v;
}

/// Die laufende feste Einspeisegrenze (Route `/api/feed-in-cap/status`).
pub fn feed_in_cap() -> Option<Arc<FeedInCap>> {
    read(&CAP)
}

/// Der Begrenzer 2706 (Node `ctx.feedInLimit`).
pub fn feed_in_limit_arbiter() -> Option<Arc<FeedInLimitArbiter>> {
    read(&ARBITER)
}

/// Schreibweg des Begrenzers einsetzen (Regeltakt, Node `scheduler.applyDvFeedInLimit`).
pub fn set_apply_limit(f: ApplyLimit) {
    write(&APPLY, Some(f));
}

pub(crate) use dvhub_core::events::severity_all_levels as severity;

/// Umgebung aus dem Gerüst: Config, Live-Werte (Zustands-Scheiben wie Node `state.victron.gridExportW` / `state.meter`),
/// Systemhinweise, Protokoll.
pub struct CtxCapEnv {
    ctx: Ctx,
    mono: OnceLock<MonoMs>,
}

impl CtxCapEnv {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx, mono: OnceLock::new() }
    }
}

impl FeedInCapEnv for CtxCapEnv {
    fn config(&self) -> J {
        // Mit den am Gerät gefundenen Schreibadressen, wie der Schreibweg sie nimmt.
        self.ctx.config.effective_resolved().to_value()
    }
    fn transport_type(&self) -> Option<String> {
        // Node `transport.type`; der Transport (`dvhub-read`) richtet sich nach `victron.transport`, Vorgabe Modbus.
        let c = self.config();
        Some(crate::js::path(&c, &["victron", "transport"]).and_then(J::as_str).unwrap_or("modbus").to_string())
    }
    /// Node `transport.mbRequest({fc: 3, host, port, unitId, address, quantity: 1, timeoutMs})` am Schreibpunkt, über den
    /// Lese-Port des Pollers.
    fn read_holding(&self, point: &J) -> Option<dvhub_gate::sinks::BoxFut<'static, Result<Vec<u16>, String>>> {
        if self.transport_type().as_deref() == Some("mqtt") {
            return None;
        }
        let uint = |k: &str| crate::js::present(point.get(k)).map(|v| crate::js::number(Some(v))).filter(|x| *x >= 0.0 && x.fract() == 0.0);
        let host = point.get("host").and_then(J::as_str).map(str::trim).filter(|h| !h.is_empty());
        let port = uint("port").filter(|p| *p <= 65535.0).map_or(502, |p| p as u16);
        let req = dvhub_core::ports::RegisterReadRequest {
            target: host.map(|h| dvhub_core::ports::RegisterTarget { host: h.to_string(), port }),
            fc: 3,
            address: uint("address").filter(|a| *a <= 65535.0)? as u16,
            quantity: 1,
            unit_id: uint("unitId").filter(|u| *u <= 255.0).map(|u| u as u8),
            timeout_ms: uint("timeoutMs").map(|t| t as u64),
        };
        let reader = self.ctx.ports.register_read.get();
        Some(Box::pin(async move {
            reader.read(req).await.map_err(|e| match e {
                dvhub_core::PortError::NotYet(_) => crate::feed_in_limit_arbiter::UNWIRED.to_string(),
                e => e.to_string(),
            })
        }))
    }
    fn grid_export_w(&self) -> Option<f64> {
        self.ctx.state.get(Slice::Victron).get("gridExportW").and_then(J::as_f64)
    }
    /// `state.meter`: bei Lesefehlern behält der Poller den letzten Wert und setzt `ok = false` mit neuem Stempel – nur
    /// `ok === true` zählt (Node `meterFresh`), sonst regelte die Schleife auf einen stehenden Wert.
    fn meter(&self) -> MeterView {
        let m = self.ctx.state.get(Slice::Meter);
        let updated_at = m.get("updatedAt").and_then(J::as_f64);
        // Die Scheibe trägt keine monotone Marke; die Probe desselben Stempels schon (Node `monoStampOf`).
        let snap = self.ctx.ports.telemetry.get().snapshot();
        let sample = snap.values.get("grid_total_w").filter(|s| Some(s.ts_ms as f64) == updated_at);
        MeterView {
            ok: m.get("ok") == Some(&J::Bool(true)),
            updated_at,
            updated_at_mono: self.mono.get().zip(sample).map(|(m, s)| m.at(s.mono)),
        }
    }
    /// Node `ctx.state?.ctrl?._fic ? { active: Boolean(capActive), limitPct: limitPct ?? null } : null`
    /// (`services/feed-in-cap/index.js:304`); `_fic` legt der Regeltakt (`feedInCapTick`) in der Ctrl-Scheibe an.
    fn loop_state(&self) -> Option<LoopState> {
        let ctrl = self.ctx.state.get(Slice::Ctrl);
        let f = ctrl.get("_fic").filter(|f| f.is_object())?;
        Some(LoopState {
            cap_active: dvhub_config::js::truthy(f.get("capActive")),
            limit_pct: f.get("limitPct").and_then(J::as_f64),
            below: f.get("below").and_then(J::as_u64).unwrap_or(0) as u32,
        })
    }
    fn set_warning(&self, id: &str, msg: Option<String>) {
        match msg {
            Some(m) => self.ctx.state.warn(id, &m, false),
            None => self.ctx.state.clear_warning(id),
        }
    }
    fn push_log(&self, event: &str, data: J, level: Option<&str>) {
        self.ctx.events.push(event, data, severity(level));
    }
    fn time_de(&self, wall_ms: f64) -> String {
        // Node `toLocaleTimeString('de-DE')` in der Zeitzone des Prozesses (Abweichung P03-8 erledigt).
        dvhub_core::time::local_hms_process((wall_ms / 1000.0).floor() as i64 * 1000)
    }
}

/// Feste Einspeisegrenze und Begrenzer → Regeltakt des Kerns (Port `FeedInLimitHooks`).
pub struct CapHooks {
    pub cap: Arc<FeedInCap>,
    pub arbiter: Arc<FeedInLimitArbiter>,
}

impl dvhub_core::ports::FeedInLimitHooks for CapHooks {
    fn feed_in_cap_limit_w(&self) -> Option<f64> {
        self.cap.limit_for_loop()
    }
    fn feed_in_cap_meter_fresh(&self) -> Option<bool> {
        Some(self.cap.meter_fresh())
    }
    fn emergency_stop_feed_in_limit(&self) -> dvhub_core::ports::FeedInStop {
        // Node `emergencyStop()`: gilt die verbleibende Grenze schon → `{ ok: true, skipped: 'unchanged' }` (P03-18).
        match self.arbiter.emergency_stop_limit() {
            Some(limit) => dvhub_core::ports::FeedInStop::Write(limit),
            None => dvhub_core::ports::FeedInStop::Skip(serde_json::json!({ "ok": true, "skipped": "unchanged" })),
        }
    }
    fn emergency_stop_feed_in_limit_done(&self, result: Result<(), String>) -> Option<J> {
        self.arbiter.emergency_stop_written(result)
    }
    // Node `ctx.feedInLimit.effective()/sources()/set()`: Handy-App, Installateurs-Portal, EEBUS (`eebus_lpp`) und
    // LUOX (`dv`) gehen über denselben Schiedsrichter wie die feste Grenze.
    fn effective_limit_w(&self) -> Option<f64> {
        self.arbiter.effective()
    }
    fn limit_sources(&self) -> J {
        self.arbiter.sources()
    }
    fn has_source_limit(&self) -> bool {
        true
    }
    fn set_source_limit(
        &self,
        source: &str,
        w: Option<f64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        let run = self.arbiter.set(source, w);
        Box::pin(async move { run.await.map(|_| ()) })
    }
}

/// Dienst: Begrenzer anlegen, feste Einspeisegrenze takten.
#[derive(Default)]
pub struct FeedInCapService;

#[async_trait]
impl Service for FeedInCapService {
    fn name(&self) -> &'static str {
        "feedInCap"
    }
    fn phase(&self) -> Phase {
        Phase::Safety
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let ev = ctx.events.clone();
        let told = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ev_apply = ev.clone();
        let ports = ctx.ports.clone();
        let apply: ApplyLimit = Arc::new(move |limit, valid| {
            let (ev, told, ports) = (ev_apply.clone(), told.clone(), ports.clone());
            Box::pin(async move {
                // Schreibweg: ausdrücklich gesetzt (Tests) oder der Port des Regeltakts (`dvhub-kern`).
                let port = match read(&APPLY) {
                    Some(f) => return f(limit, valid).await,
                    None => ports.dv_feed_in_limit.get().apply(limit, valid).await,
                };
                match port {
                    Ok(()) => Ok(()),
                    Err(e) if !matches!(e, dvhub_core::PortError::NotYet(_)) => Err(e.into()),
                    Err(e) => {
                        // Wie ein gesperrter Write im Nur-Lese-Betrieb: nichts geschrieben, einmal protokolliert (kein
                        // Fehler alle 5 s). Abweichung P03-10.
                        if !told.swap(true, std::sync::atomic::Ordering::Relaxed) {
                            let limit_w = limit.map_or(J::Null, crate::js::num);
                            ev.push("feed_in_limit_unwired", serde_json::json!({ "limitW": limit_w }), Severity::Warn);
                        }
                        // Nicht „geschrieben“ melden: der Begrenzer merkte sich die Grenze sonst als gesetzt und
                        // schriebe sie nach dem Einsetzen des Schreibwegs nie (gleicher Wert = nichts zu tun).
                        Err(ApplyError { message: crate::feed_in_limit_arbiter::UNWIRED.to_string(), ..e.into() })
                    }
                }
            })
        });
        let log: crate::feed_in_limit_arbiter::PushLog = Arc::new(move |e, d, l| ev.push(e, d, severity(l)));
        let gate = ctx.gate.clone();
        let paused: crate::feed_in_limit_arbiter::IsPaused = Arc::new(move || gate.is_halted());
        let arbiter = Arc::new(FeedInLimitArbiter::new(apply, Some(log), Some(paused)));
        let env = Arc::new(CtxCapEnv::new(ctx.clone()));
        let cap = Arc::new(FeedInCap::new(env.clone(), Some(arbiter.clone()), ctx.clock.clone()));
        let _ = env.mono.set(cap.mono_base());
        ctx.ports.feed_in_limit.install(Arc::new(CapHooks { cap: cap.clone(), arbiter: arbiter.clone() }));
        crate::poll_takt::install(&ctx);
        write(&ARBITER, Some(arbiter));
        write(&CAP, Some(cap.clone()));
        let shutdown = ctx.shutdown.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(std::time::Duration::from_millis(FEED_IN_CAP_TICK_MS));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = every.tick() => cap.tick().await,
                    () = shutdown.wait() => break,
                }
            }
        });
        Ok(())
    }
    async fn stop(&self) {
        // Node `stop()`: nur den Takt anhalten; die Schleife endet am Ende-Signal. Der Zustand bleibt lesbar.
    }
}

#[cfg(test)]
mod loop_state_tests {
    use super::*;

    /// Node `feed-in-cap/index.js:304`: ohne `_fic` in der Ctrl-Scheibe `null`, mit `_fic` `{active, limitPct}`.
    #[test]
    fn schleifenstand_kommt_aus_der_ctrl_scheibe() {
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)),
            dvhub_core::Paths::for_tests(std::env::temp_dir().join("dvhub-watch-loop-state")),
        );
        let env = CtxCapEnv::new(ctx.clone());
        assert!(env.loop_state().is_none());
        let w = ctx.state.writer(Slice::Ctrl).expect("Besitzer");
        w.set(serde_json::json!({"_fic": {"capActive": true, "limitPct": 55.0, "below": 2, "lastErrLogAt": 0}}));
        let l = env.loop_state().expect("Stand");
        assert!(l.cap_active);
        assert_eq!(l.limit_pct, Some(55.0));
    }
}
