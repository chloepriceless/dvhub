//! Optimierer-Dienst (Node `services/optimizer/index.js` @84694cce), **Teil 1**:
//!
//! * Bus-Ziel `optimizer`: nimmt `eos_forecast_push` `{reason, date}` an (Node
//!   `eosForecastBridge.push()` + `requestEosReplanIfSparse(reason)`) und `eos_replan` `{reason}`.
//! * Port [`dvhub_core::ports::EosReplan`] (`dvhub-api` nach dem Speichern, Node `requestEosReplanAfterSave`).
//! * Plan → Zeitplan-Regeln über den Bus-Befehl `plan_rules_replace` an den Regeltakt (`dvhub-kern`), [`publish_plan_rules`].
//!
//! * Dienst-Takt des EOS-Zweigs: [`crate::eos_service`] (Push, Abgleich mit Prüfung, Lauf, Plan, Regeln).
//!
//! Noch nicht portiert (siehe `.planning/pakete/P09.md`): interner Planer/MILP, GENETIC-Wahl, Routen.

use crate::eos_ohmrakel::{EOS_FLAVOR_OHMRAKEL42, is_ohm_state};
use crate::eos_replan_triggers::sparse_eos_cadence;
use crate::schedule_builder::{OPTIMIZER_RULE_SOURCE, RuleInput, build_schedule_rules, timezone_of};
use async_trait::async_trait;
use dvhub_core::bus::Envelope;
use dvhub_core::{Command, CommandError, CommandOrigin, Ctx, Service};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// Bus-Ziel des Optimierers (`dvhub-prices` sendet `eos_forecast_push` hierher).
pub const BUS_TARGET: &str = "optimizer";
/// Bus-Ziel des Regeltakts (`dvhub-kern`) für `plan_rules_replace`.
pub const SCHEDULER_TARGET: &str = "scheduler";

/// Node `buildEosOptimization(cfg).interval`: 900, 1800 oder 3600 s (sonst 3600).
pub fn eos_optimization_interval_sec(cfg: &Value) -> f64 {
    let s = dvhub_config::js::to_number(cfg.get("optimizer").and_then(|o| o.get("eosOptimizationIntervalSec")));
    if [900.0, 1800.0, 3600.0].contains(&s) { s } else { 3600.0 }
}

/// Node `pickEmsIntervalSec(interval, override)` (eos-config-sync.js).
pub fn pick_ems_interval_sec(interval_sec: f64, override_sec: Option<&Value>) -> f64 {
    let o = dvhub_config::js::to_number(override_sec);
    if o.is_finite() && o > 0.0 {
        return crate::jsv::round(o).clamp(300.0, 7200.0);
    }
    if interval_sec == 900.0 {
        3600.0
    } else if interval_sec == 1800.0 {
        1800.0
    } else {
        300.0
    }
}

/// Node `eosIntervalSec()` im Optimierer-Dienst: EMS-Takt aus der Konfig.
pub fn eos_interval_sec(cfg: &Value) -> f64 {
    pick_ems_interval_sec(eos_optimization_interval_sec(cfg), cfg.get("optimizer").and_then(|o| o.get("eosEmsIntervalSec")))
}

/// Eine angeforderte Neuplanung (für Protokoll, Status und Tests).
#[derive(Debug, Clone, PartialEq)]
pub struct ReplanRequest {
    pub reason: String,
    pub at_ms: i64,
}

/// Gemeinsamer Zustand des Dienstes.
#[derive(Default)]
pub struct OptimizerState {
    /// Angeforderte Neuplanungen in Reihenfolge (höchstens die letzten 50).
    pub replans: Mutex<Vec<ReplanRequest>>,
    /// Zähler aller Anstöße (Node `eosRunTrigger.kick`).
    pub kicks: AtomicU64,
    /// Zuletzt angekommene Preise (`eos_forecast_push`): `{reason, date, at}`.
    pub last_push: Mutex<Option<Value>>,
}

/// Der Optimierer-Dienst (Teil 1).
pub struct OptimizerService {
    pub state: Arc<OptimizerState>,
    kick_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// OHMRAKEL42 im Prozess (Teil 2), ab dem Start.
    pub engine: Mutex<Option<Arc<crate::ohm_engine::OhmEngine>>>,
    /// Konfig-Abgleich gegen [`Self::engine`] (Port `eos_config_sync`).
    pub config_sync: Mutex<Option<Arc<crate::eos_config_sync::OhmConfigSync>>>,
    /// Letzte Lösung in Inspektor-Form mit Abholzeit (Node `eosMonitor` `solution = {data, at}`).
    pub latest_solution: Arc<Mutex<Option<(Value, i64)>>>,
    /// Geteilter Geräte-Plan-Store der Geräte-Brücke (Q10/H1, A-P09-26): `lib.rs` `services()` teilt ihn
    /// zwischen [`crate::eos_device_bridge::DeviceBridgeService`] (schreibt je Takt) und
    /// [`crate::eos_service::EosService`] (liest ihn beim Spiegeln in die `optimizer`-Scheibe als `devicePlan`).
    pub device_plan: Arc<Mutex<Option<Value>>>,
    /// Geteilter Zähler-Store der Geräte-Brücke (M1, A-P09-26): `lib.rs` `services()` teilt ihn zwischen
    /// [`crate::eos_device_bridge::DeviceBridgeService`] (`track_cycle` schreibt `applianceCyclesToday`) und
    /// [`crate::eos_service::EosService`] (legt ihn je Push als `applianceCyclesToday` in den Push-Zustand,
    /// den `eos_push::push_once` liest — Fristen und Messwert `<eosId>.cycles_completed`).
    pub appliance_cycles: Arc<Mutex<Option<Value>>>,
    /// Geteilter Store der Tagesenergie je Heizstab der Geräte-Brücke (A-P09-26/N1): `lib.rs` `services()`
    /// teilt ihn zwischen [`crate::eos_device_bridge::DeviceBridgeService`] (`track_heater_energy` schreibt
    /// `heaterEnergyToday`) und [`crate::eos_service::EosService`] (legt ihn je Push als `heaterEnergyToday` in
    /// den Push-Zustand; `eos_push::push_once` liest ihn als `deliveredToday` der Heizstab-Reservierung).
    pub heater_energy: Arc<Mutex<Option<Value>>>,
    /// Dienst-Takt des EOS-Zweigs (ab dem Start).
    pub eos: Mutex<Option<Arc<crate::eos_service::EosService>>>,
    /// `false` = keine eigene Takt-Schleife (Tests treiben [`crate::eos_service::EosService::tick`] selbst).
    pub timer_loop: std::sync::atomic::AtomicBool,
    /// Zeitgrenze je EOS-Lauf in ms (Node `EOS_RUN_TIMEOUT_MS`, 3 h); Tests setzen sie vor dem Start kürzer.
    pub eos_run_timeout_ms: std::sync::atomic::AtomicU64,
}

impl Default for OptimizerService {
    fn default() -> Self {
        Self::new()
    }
}

impl OptimizerService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(OptimizerState::default()),
            kick_tx: Mutex::new(None),
            engine: Mutex::new(None),
            config_sync: Mutex::new(None),
            latest_solution: Arc::new(Mutex::new(None)),
            device_plan: Arc::new(Mutex::new(None)),
            appliance_cycles: Arc::new(Mutex::new(None)),
            heater_energy: Arc::new(Mutex::new(None)),
            eos: Mutex::new(None),
            timer_loop: std::sync::atomic::AtomicBool::new(true),
            eos_run_timeout_ms: std::sync::atomic::AtomicU64::new(crate::eos_run_trigger::EOS_RUN_TIMEOUT_MS as u64),
        }
    }

    /// Der Dienst-Takt (nach dem Start).
    pub fn eos_service(&self) -> Option<Arc<crate::eos_service::EosService>> {
        self.eos.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Node `requestEosReplan(reason)`: alte Lösung gilt nicht mehr als frisch, Lauf anstoßen.
    pub fn request_replan(&self, ctx: &Ctx, reason: &str) {
        let reason = if reason.is_empty() { "unknown" } else { reason };
        ctx.events.push("eos_replan_requested", json!({"reason": reason}), dvhub_core::Severity::Info);
        let mut list = self.state.replans.lock().unwrap_or_else(PoisonError::into_inner);
        list.push(ReplanRequest { reason: reason.to_string(), at_ms: ctx.clock.now_ms() });
        let n = list.len();
        if n > 50 {
            list.drain(..n - 50);
        }
        drop(list);
        self.state.kicks.fetch_add(1, Ordering::Relaxed);
        if let Some(tx) = self.kick_tx.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = tx.send(format!("replan:{reason}"));
        }
    }

    /// Node `requestEosReplanIfSparse(reason)`: nur bei EMS-Takt über 15 min.
    pub fn request_replan_if_sparse(&self, ctx: &Ctx, reason: &str) -> bool {
        let cfg = ctx.config.effective();
        if !sparse_eos_cadence(Some(&json!(eos_interval_sec(&cfg)))) {
            return false;
        }
        self.request_replan(ctx, reason);
        true
    }

    /// Ein Bus-Befehl an `optimizer`.
    pub fn handle_command(&self, ctx: &Ctx, cmd: &Command) -> Result<Value, CommandError> {
        match cmd.name.as_str() {
            // Neue Preise für morgen. Node: Prognose-Push an EOS, dann Neuplan nur bei seltenem Takt.
            "eos_forecast_push" => {
                let reason = cmd.payload.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
                let date = cmd.payload.get("date").cloned().unwrap_or(Value::Null);
                *self.state.last_push.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(json!({"reason": reason, "date": date, "at": ctx.clock.now_ms()}));
                // S13-Planer P2: der Befehl stößt den Prognose-Push wirklich an (Node `epex-fetch.js:249–258`); vorher
                // wurde nur `last_push` gemerkt, die neuen Preise kamen erst mit dem nächsten Takt zu EOS. Die
                // Taktprüfung gilt nur für die zusätzliche Neuplanung. Abweichung S13-P2e.
                if crate::eos_service::eos_proxy_enabled(&ctx.config.effective())
                    && let (Some(eos), Ok(rt)) = (self.eos_service(), tokio::runtime::Handle::try_current())
                {
                    rt.spawn(async move {
                        eos.push().await;
                    });
                }
                let replan = self.request_replan_if_sparse(ctx, &reason);
                Ok(json!({"ok": true, "replan": replan}))
            }
            "eos_replan" => {
                let reason = cmd.payload.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
                self.request_replan(ctx, &reason);
                Ok(json!({"ok": true}))
            }
            other => Err(CommandError::UnknownCommand(other.into())),
        }
    }
}

/// Port `EosReplan` (Node `requestEosReplanAfterSave` → `optimizerService.requestEosReplan`).
/// Port `eos_config_sync` nach dem Start: der Abgleich, danach Anmeldung und Ziele der weiteren Autos in die Scheibe.
struct MirroringSync {
    sync: Arc<crate::eos_config_sync::OhmConfigSync>,
    eos: Arc<crate::eos_service::EosService>,
}

#[async_trait::async_trait]
impl dvhub_core::ports::EosConfigSync for MirroringSync {
    async fn sync(&self) -> Value {
        let r = dvhub_core::ports::EosConfigSync::sync(self.sync.as_ref()).await;
        self.eos.mirror_ev_cars();
        r
    }
}

struct Replan {
    service: Arc<OptimizerService>,
    ctx: Ctx,
}

impl dvhub_core::ports::EosReplan for Replan {
    fn request_replan(&self, reason: &str) {
        self.service.request_replan(&self.ctx, reason);
    }
}

/// Ein Dienst-Griff, den [`crate::services`] einsetzt (Arc, damit der Port denselben Zustand sieht).
pub struct OptimizerHandle(pub Arc<OptimizerService>);

#[async_trait]
impl Service for OptimizerHandle {
    fn name(&self) -> &'static str {
        "optimizer"
    }

    fn phase(&self) -> dvhub_core::Phase {
        dvhub_core::Phase::Planning
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let service = self.0.clone();
        ctx.ports.eos_replan.install(Arc::new(Replan { service: service.clone(), ctx: ctx.clone() }));
        ctx.ports.eos_horizon_hint.install(Arc::new(HorizonHintProvider { ctx: ctx.clone() }));
        ctx.ports.eos_solution.install(Arc::new(SolutionView { ctx: ctx.clone(), latest: service.latest_solution.clone() }));
        // OHMRAKEL42 im Prozess: Port `eos` (REST-Grenze) und Konfig-Abgleich (Peak Shaving ruft ihn).
        let engine = Arc::new(crate::ohm_engine::OhmEngine::new(ctx.clock.now_ms()));
        engine.set_drop_unplannable_appliances(true);
        engine.set_mark_reserve(true);
        let sync = Arc::new(crate::eos_config_sync::OhmConfigSync::new(ctx.clone(), engine.clone()));
        ctx.ports.eos.install(Arc::new(crate::ohm_engine::port::EnginePort { engine: engine.clone(), ctx: ctx.clone() }));
        ctx.ports.eos_config_sync.install(sync.clone());
        let sync_port = sync.clone();
        *service.engine.lock().unwrap_or_else(PoisonError::into_inner) = Some(engine.clone());
        *service.config_sync.lock().unwrap_or_else(PoisonError::into_inner) = Some(sync.clone());
        let eos = crate::eos_service::EosService::with_heater_energy(
            ctx.clone(),
            engine,
            sync,
            service.latest_solution.clone(),
            // Q10/H1 (A-P09-26): geteilter Geräte-Plan-Store — der Dienst spiegelt den Geräte-Plan der
            // Brücke als `devicePlan` in die `optimizer`-Scheibe, auch wenn er die Scheibe hält.
            service.device_plan.clone(),
            // M1 (A-P09-26): geteilter Zähler-Store — `push` legt die Laufzählung der Brücke als
            // `applianceCyclesToday` in den Push-Zustand (`eos_push::push_once` liest ihn).
            service.appliance_cycles.clone(),
            // A-P09-26/N1: geteilter Store der Tagesenergie — `push` legt sie als `heaterEnergyToday` in den
            // Push-Zustand; `eos_push.rs:409` liest sie als `deliveredToday` der Heizstab-Reservierung.
            service.heater_energy.clone(),
            service.eos_run_timeout_ms.load(Ordering::SeqCst) as f64,
        );
        *service.eos.lock().unwrap_or_else(PoisonError::into_inner) = Some(eos.clone());
        // Abgleich über den Port (Wache, Peak Shaving): danach die weiteren Autos gleich spiegeln (dvhub#34).
        ctx.ports.eos_config_sync.install(Arc::new(MirroringSync { sync: sync_port, eos: eos.clone() }));
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        *service.kick_tx.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        let mut inbox = ctx.bus.register(BUS_TARGET, 32).map_err(|e| anyhow::anyhow!("{e}"))?;
        let s = service.clone();
        let c = ctx.clone();
        tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                let Envelope { cmd, reply, .. } = env;
                let r = s.handle_command(&c, &cmd);
                if let Some(tx) = reply {
                    let _ = tx.send(r);
                }
            }
        });
        // Anstöße (Node `requestEosReplan`): Lauf-Auslöser `kick('replan:…')` und Optimierer, nebenher.
        let stop = ctx.shutdown.clone();
        let kicked = eos.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    k = rx.recv() => match k {
                        None => return,
                        Some(k) => {
                            let e = kicked.clone();
                            let reason = k.strip_prefix("replan:").unwrap_or(&k).to_string();
                            tokio::spawn(async move { e.request_replan(&reason).await });
                        }
                    },
                    () = stop.wait() => return,
                }
            }
        });
        // Node `optimizer.start()` + server.js (Brücke, Start-Abgleich): Takte an, erster Lauf bei `enabled`.
        eos.start();
        if service.timer_loop.load(Ordering::SeqCst) {
            eos.spawn_loop();
            if dvhub_config::js::truthy(ctx.config.effective().pointer("/optimizer/enabled")) {
                let e = eos.clone();
                tokio::spawn(async move { e.run_optimization().await });
            }
        }
        Ok(())
    }

    async fn stop(&self) {
        *self.0.kick_tx.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if let Some(e) = self.0.eos_service() {
            e.stop();
        }
    }
}

/// Node `EOS_SOLUTION_MAX_AGE_MS`.
pub const EOS_SOLUTION_MAX_AGE_MS: i64 = 30 * 60_000;

/// Port `EosSolutionView` (Node `ctx.eosMonitor`): letzte Lösung des Laufs im Prozess
/// (`getOptimizationSolution`, Inspektor-Form), höchstens 30 min alt; „läuft“ = `optimizer.eosProxy.enabled === true`
/// (Node `resolveEosProxy(cfg).enabled`; der Kern im Prozess ist dann immer erreichbar).
pub struct SolutionView {
    pub ctx: Ctx,
    pub latest: Arc<Mutex<Option<(Value, i64)>>>,
}

impl SolutionView {
    fn enabled(&self) -> bool {
        let cfg = self.ctx.config.effective();
        cfg.pointer("/optimizer/eosProxy/enabled") == Some(&Value::Bool(true))
    }
}

#[async_trait]
impl dvhub_core::ports::EosSolutionView for SolutionView {
    async fn latest_solution(&self) -> Option<Value> {
        if !self.enabled() {
            return None;
        }
        let now = self.ctx.clock.now_ms();
        let guard = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().filter(|(_, at)| now - at <= EOS_SOLUTION_MAX_AGE_MS).map(|(v, _)| v.clone())
    }
    fn is_up(&self) -> bool {
        self.enabled()
    }
}

/// Plan-Slots als Regeln an den Regeltakt geben (Node `buildScheduleRules` + `insertOptimizerRules`). Rust:
/// `plan_rules_replace` an `dvhub-kern`. Der Kern ersetzt die alten Optimierer-Regeln, stellt die neuen wie Node vorn hin und
/// lässt vom Bediener abgeschaltete Plan-Slots (`enabled: false`, Schlüssel `slotTs|target`) unter seiner Sperre aus
/// (`dvhub-kern` e4c4422). Dieser Crate schickt deshalb nur die gebauten Regeln.
/// Rückgabe: Antwort des Regeltakts (`{ok, count}`) bzw. Fehler.
pub async fn publish_plan_rules(ctx: &Ctx, slots: &[Value], optimizer: &str, plan_at: Option<f64>) -> Result<Value, CommandError> {
    publish_plan_rules_marked(ctx, slots, optimizer, plan_at, None).await
}

/// Wie [`publish_plan_rules`], Regeln aus einem gemerkten Plan tragen die Marke `_stored` (Node
/// `newRules.map((r) => (eosPlanStored ? { ...r, _stored: eosPlanStored } : r))`, `plan-age.js`).
pub async fn publish_plan_rules_marked(
    ctx: &Ctx,
    slots: &[Value],
    optimizer: &str,
    plan_at: Option<f64>,
    stored: Option<&Value>,
) -> Result<Value, CommandError> {
    let cfg = ctx.config.effective();
    let tz = timezone_of(&cfg);
    let mut rules = build_schedule_rules(&RuleInput { slots, source: OPTIMIZER_RULE_SOURCE, optimizer, timezone: &tz, plan_at })
        .map_err(|error| CommandError::Rejected { status: 500, error, detail: None })?;
    if let Some(mark) = stored {
        for r in &mut rules {
            if let Some(m) = r.as_object_mut() {
                m.insert("_stored".into(), mark.clone());
            }
        }
    }
    replace_plan_rules(ctx, rules).await
}

/// Fertige Plan-Regeln an den Regeltakt geben (`plan_rules_replace`); auch für das Wiedereinsetzen nach dem Start
/// ([`crate::rule_store::restore_plan_rules`]).
pub async fn replace_plan_rules(ctx: &Ctx, rules: Vec<Value>) -> Result<Value, CommandError> {
    let cmd = Command::new("plan_rules_replace", json!({"body": {"rules": rules}}), CommandOrigin::Internal("optimizer"));
    let reply = ctx.bus.call(SCHEDULER_TARGET, cmd, Duration::from_secs(10)).await?;
    Ok(reply.get("body").cloned().unwrap_or(reply))
}

/// `horizonHint` für `GET /api/price/outlook`: Konfig und Scheibe `optimizer` aus dem `Ctx`, das Ende
/// der lückenlosen Preisprognose rechnet `dvhub-prices` (`real_price_coverage` + `outlook_contiguous_end_ms`). Steckt im Port
/// `ctx.ports.eos_horizon_hint` (Gerüst-Commit 1d536e5).
pub struct HorizonHintProvider {
    pub ctx: Ctx,
}

impl HorizonHintProvider {
    pub fn hint(&self, outlook_end_ms: Option<f64>, now_ms: f64) -> Value {
        let cfg = self.ctx.config.effective();
        let opt = self.ctx.state.get(dvhub_core::Slice::Optimizer);
        crate::eos_horizon_hint::horizon_hint_for(&cfg, Some(&opt), outlook_end_ms, now_ms)
    }
}

impl dvhub_core::ports::EosHorizonHint for HorizonHintProvider {
    fn horizon_hint(&self, outlook_end_ms: Option<f64>, now_ms: f64) -> Value {
        self.hint(outlook_end_ms, now_ms)
    }
}

/// Läuft ein OHMRAKEL42 (Scheibe `optimizer.eos.flavor`)? Für Anzeige/Status.
pub fn ohm_active(optimizer_state: &Value) -> bool {
    is_ohm_state(Some(&json!({"optimizer": optimizer_state})))
        || optimizer_state.get("eos").and_then(|e| e.get("flavor")).and_then(Value::as_str) == Some(EOS_FLAVOR_OHMRAKEL42)
}

// --- Telemetrie (Node `telemetry-runtime.js` `buildOptimizerRunPayload`, `telemetryStore.writeOptimizerRun`) ---------

/// Node `OPTIMIZER_TARGET_MAP`.
const OPTIMIZER_TARGET_MAP: [(&str, &str, &str); 3] =
    [("gridSetpointW", "grid_setpoint_w", "W"), ("chargeCurrentA", "charge_current_a", "A"), ("minSocPct", "min_soc_pct", "%")];

/// Node `buildOptimizerRunPayload({optimizer, body, source, ts})` (ts = jetzt).
pub fn build_optimizer_run_payload(optimizer: &str, body: &Value, source: &str, now_ms: i64) -> Value {
    let ts = crate::jsv::iso(now_ms);
    let series: Vec<Value> = OPTIMIZER_TARGET_MAP
        .iter()
        .filter_map(|(key, series_key, unit)| {
            // `Number(body?.[key])`: fehlt → NaN (übersprungen), null → 0.
            let v = body.get(*key).map_or(f64::NAN, |v| crate::jsv::to_number(Some(v)));
            v.is_finite()
                .then(|| json!({"seriesKey": series_key, "scope": "output", "ts": ts, "resolutionSeconds": 3600, "value": v, "unit": unit}))
        })
        .collect();
    let result = if crate::jsv::truthy(Some(body)) { body.clone() } else { json!({}) };
    json!({"optimizer": optimizer, "status": "applied", "source": source, "inputJson": null, "resultJson": result, "series": series})
}

/// Node `telemetryStore.writeOptimizerRun(run)` (SQL wie `telemetry-store-pg.js` / `dvhub-store`): Lauf und Reihen in
/// einer Transaktion. Zeiten fehlen → jetzt.
pub async fn write_optimizer_run(db: &dvhub_core::ports::Db, run: &Value, now_ms: i64) -> Result<i64, String> {
    let now = crate::jsv::iso(now_ms);
    let ts = |v: Option<&Value>| -> Option<String> {
        match v {
            Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map(|x| crate::jsv::iso(x as i64)),
            Some(Value::String(s)) => crate::jsdate::date_parse(s).map(crate::jsv::iso),
            _ => None,
        }
    };
    let txt = |k: &str, d: &str| run.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or(d).to_string();
    let js = |k: &str| match run.get(k) {
        None | Some(Value::Null) => None,
        // Node `JSON.stringify(run.inputJson)` (Reihenfolge und Schreibweise wie JS). Die Spalten sind auf neuen Anlagen
        // TEXT, auf alten JSONB: `::text::json` passt zu beiden und lässt den Text, wie er ist.
        Some(v) => Some(dvhub_config::js::stringify(Some(v))),
    };
    let mut c = db.conn().await.map_err(|e| e.to_string())?;
    let tx = c.transaction().await.map_err(|e| e.to_string())?;
    let started = ts(run.get("runStartedAt")).unwrap_or_else(|| now.clone());
    let finished = ts(run.get("runFinishedAt")).unwrap_or_else(|| now.clone());
    let optimizer = run.get("optimizer").and_then(Value::as_str).map(str::to_string);
    let external = run
        .get("externalRunId")
        .map(|v| crate::jsv::to_js_string(Some(v)))
        .filter(|_| run.get("externalRunId").is_some_and(|v| !v.is_null()));
    let row = tx
        .query_one(
            "INSERT INTO optimizer_runs (optimizer, run_started_at, run_finished_at, status, input_json, result_json, source, external_run_id) \
             VALUES ($1, $2::text::timestamptz, $3::text::timestamptz, $4, $5::text::json, $6::text::json, $7, $8) RETURNING id::float8",
            &[&optimizer, &started, &finished, &txt("status", "applied"), &js("inputJson"), &js("resultJson"), &txt("source", "runtime"), &external],
        )
        .await
        .map_err(|e| e.to_string())?;
    let id: f64 = row.try_get(0).map_err(|e| e.to_string())?;
    for s in run.get("series").and_then(Value::as_array).into_iter().flatten() {
        let res = s.get("resolutionSeconds").and_then(Value::as_f64).filter(|x| *x != 0.0).unwrap_or(3600.0);
        let key = s.get("seriesKey").and_then(Value::as_str).map(str::to_string);
        let scope = s.get("scope").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or("output").to_string();
        let value = s.get("value").and_then(Value::as_f64);
        let unit = s.get("unit").and_then(Value::as_str).map(str::to_string);
        tx.execute(
            "INSERT INTO optimizer_run_series (optimizer_run_id, series_key, scope, ts_utc, resolution_seconds, value_num, unit) \
             VALUES ($1::float8::bigint, $2, $3, $4::text::timestamptz, $5::float8::int, $6::float8, $7)",
            &[&id, &key, &scope, &ts(s.get("ts")).unwrap_or_default(), &res, &value, &unit],
        )
        .await
        .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(id as i64)
}

/// Node `telemetrySafeWrite(() => ctx.telemetryStore?.writeOptimizerRun(run))`: ohne Datenbank nichts, Fehler nur ins
/// Protokoll (nebenher, die Antwort wartet nicht).
pub fn write_optimizer_run_safe(ctx: &Ctx, run: Value) {
    let Some(db) = ctx.db.clone() else { return };
    let c = ctx.clone();
    tokio::spawn(async move {
        if let Err(e) = write_optimizer_run(&db, &run, c.clock.now_ms()).await {
            c.events.push("telemetry_store_error", json!({"error": e}), dvhub_core::Severity::Warn);
        }
    });
}
