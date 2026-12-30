//! Dienst-Takt des EOS-Zweigs im Prozess (Teil 2, Node 84694cce):
//!
//! * Lauf je Anstoß wie Node (`eos-run-trigger.js` über [`RunDeps`]): Prognose-Push (`prepareRun` → `pushOnce`) →
//!   Abgleich mit Rücklesen (`verifyBeforeRun`) → Ladestand (`socForRun`) → `POST /v1/optimize` (OHMRAKEL42 im
//!   Prozess) → Prüfung danach (`verifyAfterRun`) → [`EosService::run_optimization`] (Lösung in `eos_solution`,
//!   Plan, Regelwerte, Regeln an den Regeltakt).
//! * `runOptimization` (index.js 610–1120, EOS-Zweig) mit Plan-Speicher (`keepLastEosPlan`, Datei
//!   `eos-last-plan.json`, Plan-Alter `plan-age.js`).
//! * Takte: Brücke (`bridge.start`: Abgleich + Push, server.js 3329), Start-Abgleich (bis 10 Versuche à 20 s),
//!   Optimierer (`startTimers`: 60-s-Abfrage der Prognoseversion, Rückfall-Takt `getOptInterval`), nachgeholter
//!   Prognose-Push (`schedulePendingPush`) und die Zeitgeber des Auslösers.
//!
//! Abweichungen: A-P09-18 (Erstplan-Wache und Monitor entfallen, interner Planer fehlt noch), A-P09-19 (Ladestand
//! `null`). Zeit: alle Fälligkeiten in Wanduhr-ms ([`dvhub_core::Clock::now_ms`]); [`EosService::tick`] arbeitet
//! alles Fällige ab (Tests treiben ihn mit `FakeClock`, im Betrieb die Schleife [`EosService::spawn_loop`]).

use crate::eos_config_sync::OhmConfigSync;
use crate::eos_ohmrakel::{EOS_FLAVOR_OHMRAKEL42, SolutionCheck, is_ohm_like_state, is_ohm_state, verify_ohm_solution};
use crate::eos_push::{BridgeMem, PushDeps, PushInput, push_once_as};
use crate::eos_run_trigger::{Fired, RunDeps, RunTrigger, dvhub_triggers_eos_runs};
use crate::genetic_engine::{EOS_FLAVOR_UPSTREAM_GENETIC, GeneticEngine, genetic_caps};
use crate::jsv::{at, to_number, truthy};
use crate::ohm_engine::{NATIVE_PATH, OhmEngine};
use crate::optimizer::{eos_interval_sec, eos_optimization_interval_sec};
use crate::plan_age::{eos_plan_keep_ms, stored_plan_mark, stored_plan_state};
use async_trait::async_trait;
use dvhub_core::{Ctx, Severity, Slice, SliceWriter};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// Node `RUN_PUSH_MIN_SPACING_MS`.
pub const RUN_PUSH_MIN_SPACING_MS: f64 = 15.0 * 60_000.0;
/// Node `RUN_PUSH_RETRY_MS`.
pub const RUN_PUSH_RETRY_MS: f64 = 2.0 * 60_000.0;
/// Node `STORED_PRICES_TIMEOUT_MS`.
pub const STORED_PRICES_TIMEOUT_MS: u64 = 10_000;
/// server.js: Brücke und Start-Abgleich 15 s nach dem Start.
pub const BOOT_DELAY_MS: f64 = 15_000.0;
/// server.js `EOS_BOOT_MAX_ATTEMPTS` / `EOS_BOOT_RETRY_MS` / `EOS_BOOT_CORE_PROVIDERS`.
pub const BOOT_MAX_ATTEMPTS: u32 = 10;
pub const BOOT_RETRY_MS: f64 = 20_000.0;
pub const BOOT_CORE_PROVIDERS: [&str; 3] = ["PVForecastImport", "LoadImport", "ElecPriceImport"];
/// `startTimers` `pollTimer`.
pub const POLL_MS: f64 = 60_000.0;
/// Takt, in dem die Tagesenergie der Heizstäbe in die Scheibe `optimizer` nachgeführt wird (Node: je Anfrage live).
pub const HEATER_ENERGY_REFRESH_MS: f64 = 5_000.0;
/// Node `verifyOhmSolution` `slackMs`.
pub const OHM_VERIFY_SLACK_MS: f64 = 120_000.0;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Node `getOptInterval(cfg)`: 5–10 Uhr Ortszeit `morningReoptIntervalMs` (5 min), sonst `intervalMs` (15 min).
pub fn get_opt_interval(cfg: &Value, now_ms: i64) -> f64 {
    let pick = |k: &str, d: f64| match cfg.pointer(&format!("/optimizer/{k}")) {
        None | Some(Value::Null) => d,
        v => to_number(v),
    };
    let tz = at(Some(cfg), &["schedule", "timezone"]).and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or("Europe/Berlin");
    let tz = if crate::tz::is_known_zone(tz) { tz } else { "Europe/Berlin" };
    let hour = crate::tz::local_minute_of_day(now_ms, tz) / 60;
    if (5..10).contains(&hour) { pick("morningReoptIntervalMs", 300_000.0) } else { pick("intervalMs", 900_000.0) }
}

/// So lange gilt eine Lösung des laufenden Kerns mindestens, auch wenn `eosPlanKeepHours` kleiner ist: Die Einstellung meint
/// das Weiterfahren ohne neuen Plan, zwischen zwei planmäßigen Läufen liegen bis zu zwei Stunden (`eosEmsIntervalSec`).
const FRESH_PLAN_MIN_MS: f64 = 3.0 * 3_600_000.0;

/// Node `keepLastEosPlan(last, nowMs, maxAgeMs)`.
pub fn keep_last_eos_plan(last: Option<&StoredPlan>, now_ms: f64, max_age_ms: f64) -> Option<StoredPlan> {
    let last = last?;
    if !last.at.is_finite() || now_ms - last.at > max_age_ms {
        return None;
    }
    let open = |s: &&Value| {
        let end = s.get("endTs").filter(|v| !v.is_null()).or_else(|| s.get("ts"));
        to_number(end) > now_ms
    };
    let schedule: Vec<Value> = last.schedule.iter().filter(open).cloned().collect();
    if schedule.is_empty() {
        return None;
    }
    let grid = last.grid_setpoints.iter().filter(open).cloned().collect();
    Some(StoredPlan { schedule, grid_setpoints: grid, at: last.at, ohm_verified: false })
}

/// Gemerkter EOS-Plan (Node `lastEosPlan`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredPlan {
    pub schedule: Vec<Value>,
    pub grid_setpoints: Vec<Value>,
    pub at: f64,
    pub ohm_verified: bool,
}

impl StoredPlan {
    fn to_json(&self) -> Value {
        let mut v = json!({"schedule": self.schedule, "gridSetpoints": self.grid_setpoints, "at": self.at});
        if self.ohm_verified {
            v["ohmVerified"] = json!(true);
        }
        v
    }
}

/// Node `lastEosPlanPath(dataDir)`.
pub fn last_eos_plan_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("eos-last-plan.json")
}

/// Node `readLastEosPlan(file)`.
pub fn read_last_eos_plan(file: &std::path::Path) -> Option<StoredPlan> {
    let plan: Value = serde_json::from_slice(&dvhub_core::durable::read(file).ok()?).ok()?;
    let at = plan.get("at").and_then(Value::as_f64).filter(|x| x.is_finite())?;
    let schedule = plan.get("schedule")?.as_array()?.clone();
    let grid = plan.get("gridSetpoints").and_then(Value::as_array).cloned().unwrap_or_default();
    Some(StoredPlan { schedule, grid_setpoints: grid, at, ohm_verified: plan.get("ohmVerified") == Some(&Value::Bool(true)) })
}

/// Node `writeLastEosPlan(file, plan)`; nur vormerken, der Aufrufer hält die Sperre des Plans.
fn write_last_eos_plan(ctx: &Ctx, file: &std::path::Path, plan: &StoredPlan) {
    let events = ctx.events.clone();
    dvhub_core::durable::later(file, Some(plan.to_json().to_string().into_bytes()), false, dvhub_core::durable::Flush::Skip, move |e| {
        events.push("eos_plan_store_error", json!({"error": e}), Severity::Warn);
    });
}

/// Node `mismatchText(list)`.
fn mismatch_text(list: &[Value]) -> String {
    let show = |v: Option<&Value>| v.map_or_else(|| "undefined".to_string(), Value::to_string);
    list.iter()
        .map(|m| format!("{} (Soll {}, Ist {})", crate::jsv::to_js_string(m.get("field")), show(m.get("want")), show(m.get("got"))))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Vorab geholte asynchrone Werte für [`CtxPushDeps`].
#[derive(Debug, Clone, Default)]
pub struct Prefetch {
    pub year: i32,
    pub applicable_ct: Option<f64>,
    pub market_ct_prev_year: Option<f64>,
}

/// [`PushDeps`] aus den Ports (`dvhub-ev`, `dvhub-prices`, `dvhub-grid`, Ports aus `dvhub-core` wie `SocHooks`).
pub struct CtxPushDeps<'a> {
    pub ctx: &'a Ctx,
    pub pre: Prefetch,
    pub victron: Value,
}

impl PushDeps for CtxPushDeps<'_> {
    // Node `eos-forecast-bridge.js:1569` (`const tz = cfg?.optimizer?.timezone || 'Europe/Berlin'`) und
    // `:1595–1598` (`resolveUserImportPriceCtKwhForSlot(…, { timeZone: tz })`): der Bezugspreis je Slot rechnet in der
    // eingestellten Zone (P09b-5).
    fn import_price_ct(&self, ts: &Value, ct_kwh: &Value, pricing: &Value, tz: &str) -> Option<f64> {
        let ts = crate::jsv::to_js_string(Some(ts));
        let ct = Some(to_number(Some(ct_kwh))).filter(|x| x.is_finite() && !ct_kwh.is_null());
        self.ctx.ports.tariff_model.get().resolve_user_import_price_ct_kwh_for_slot_with_tz(&ts, ct, tz, pricing)
    }
    fn fill_price_slots(&self, real: &[Value], outlook: &Value, until_ms: f64, now_ms: f64) -> Value {
        self.ctx.ports.price_outlook.get().fill_price_slots(real, outlook, until_ms, now_ms)
    }
    fn applicable_value_ct(&self, _cfg: &Value) -> Option<f64> {
        self.pre.applicable_ct
    }
    fn annual_market_value_ct(&self, year: i32) -> Option<f64> {
        (year == self.pre.year - 1).then_some(self.pre.market_ct_prev_year).flatten()
    }
    fn reserve_heater_load(&self, cfg: &Value, input: &Value) -> Option<Value> {
        self.ctx.ports.appliances.get().reserve_heater_load(cfg, input)
    }
    fn grid_storage_series(&self, cfg: &Value, price_slots: &[Value], now_ms: f64) -> Option<Value> {
        self.ctx.ports.grid_storage.get().grid_storage_series(cfg, price_slots, now_ms)
    }
    fn configured_max_soc_pct(&self, opt: &Value) -> Option<f64> {
        self.ctx.ports.ev_plan.get().configured_max_soc_pct(opt)
    }
    fn ev_value_inputs(
        &self,
        price_slots: &Value,
        import_ct_of: &dyn Fn(&Value) -> f64,
        feed_in_ct_of: &dyn Fn(&Value) -> f64,
        pv: &Value,
        load: &Value,
        now_ms: f64,
    ) -> Value {
        self.ctx.ports.ev_plan.get().value_inputs(price_slots, import_ct_of, feed_in_ct_of, pv, load, now_ms)
    }
    fn ev_departure(&self, cfg: &Value, now_ms: f64) -> Value {
        self.ctx.ports.ev_plan.get().departure(cfg, now_ms)
    }
    fn ev_car_departure(&self, car: &str, cfg: &Value, now_ms: f64) -> Value {
        let ev = self.ctx.ports.ev_plan.get();
        ev.car_cfg(car, cfg).and_then(|c| ev.car_view(car, &c).map(|v| v.departure(&c, now_ms))).unwrap_or(Value::Null)
    }
    fn appliance_deadlines(&self, cfg: &Value, cycles_today: &Value, now_ms: f64) -> Vec<(String, f64)> {
        self.ctx.ports.appliances.get().appliance_deadlines(cfg, cycles_today, now_ms)
    }
    fn planning_soc_pct(&self) -> Value {
        self.ctx.ports.soc_hooks.get().planning_soc_pct(&self.victron).unwrap_or(Value::Null)
    }
    fn ev_soc_for_eos(&self, now_ms: f64) -> Option<Value> {
        self.ctx.ports.ev_plan.get().soc_for_eos(now_ms)
    }
    fn ev_car_soc_for_eos(&self, car: &str, now_ms: f64) -> Option<Value> {
        let ev = self.ctx.ports.ev_plan.get();
        let cfg = ev.car_cfg(car, &self.ctx.config.effective())?;
        ev.car_view(car, &cfg)?.soc_for_eos(now_ms)
    }
    fn ev_extra_car_ids(&self, cfg: &Value) -> Vec<String> {
        self.ctx.ports.ev_plan.get().extra_car_ids(cfg)
    }
    fn ev_car_max_soc_pct(&self, car: &str, cfg: &Value) -> Option<f64> {
        let ev = self.ctx.ports.ev_plan.get();
        let c = ev.car_cfg(car, cfg)?;
        ev.configured_max_soc_pct(c.get("optimizer").unwrap_or(&Value::Null))
    }
}

/// Buchhaltung `pushForecastIfNew` (Node: `bridgePushedForecastVersion`, `lastRunPushAt`, `runPushFailures`).
#[derive(Debug, Default)]
struct PushBook {
    pushed_version: Option<u64>,
    last_run_push_at: Option<f64>,
    failures: u32,
}

impl PushBook {
    fn due_at(&self) -> f64 {
        self.last_run_push_at.unwrap_or(f64::NEG_INFINITY) + if self.failures == 1 { RUN_PUSH_RETRY_MS } else { RUN_PUSH_MIN_SPACING_MS }
    }
}

/// Plan-Speicher (Node `lastEosPlan`, `lastEosPlanMark`, `eosFirstPushAt`, `lastAppliedEosStamp`).
#[derive(Debug, Default)]
struct PlanBook {
    last: Option<StoredPlan>,
    mark: Option<Value>,
    /// Zeitstempel der Lösung, aus der `last` stammt (`generated_at`, ungekürzt).
    generated: Option<f64>,
    first_push_at: Option<f64>,
    applied_stamp: Option<String>,
}

/// Eigene Takte (Fälligkeiten in Wanduhr-ms).
#[derive(Debug, Default)]
struct Timers {
    bridge_at: Option<f64>,
    bridge_every_ms: f64,
    boot: Option<(u32, f64)>,
    poll_at: Option<f64>,
    fallback_at: Option<f64>,
    pending_push_at: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    Bridge,
    Boot(u32),
    Poll,
    Fallback,
    PendingPush,
}

/// Der Dienst.
pub struct EosService {
    pub ctx: Ctx,
    pub engine: Arc<OhmEngine>,
    /// Rust-GENETIC im Prozess: übernimmt, solange OHMRAKEL42 die Anlage nicht rechnen kann (A-P09-9/12).
    pub genetic: Arc<GeneticEngine>,
    pub sync: Arc<OhmConfigSync>,
    pub trigger: RunTrigger,
    /// Letzte Lösung (Inspektor-Form) mit Abholzeit – Port `eos_solution`.
    pub latest_solution: Arc<Mutex<Option<(Value, i64)>>>,
    /// Geteilter Geräte-Plan-Store der Geräte-Brücke (Q10/H1, A-P09-26): [`Self::mirror`] schreibt ihn
    /// als `devicePlan` in die Scheibe `optimizer` (Node `state.optimizer.devicePlan`,
    /// `eos-device-bridge.js:243`), damit der Mobile-Publisher den Plan auch dann liest, wenn dieser
    /// Dienst die Scheibe hält. `lib.rs` `services()` teilt ihn mit [`crate::eos_device_bridge::DeviceBridgeService`].
    pub device_plan: Arc<Mutex<Option<Value>>>,
    /// Geteilter Zähler-Store der Geräte-Brücke (M1, A-P09-26): [`Self::push`] legt den Stand je Push als
    /// `optimizer.applianceCyclesToday` in den Push-Zustand — `eos_push.rs` liest ihn für die Geräte-Fristen
    /// (`collect_planning_deadlines`) und den Messwert `<eosId>.cycles_completed`. Wie Node das gemeinsame
    /// `state`-Objekt teilt (`eos-device-bridge.js` :120–125 schreibt, `eos-push` liest dort).
    appliance_cycles: Arc<Mutex<Option<Value>>>,
    /// Geteilter Store der Tagesenergie je Heizstab der Geräte-Brücke (A-P09-26/N1): [`Self::push`] legt den
    /// Stand je Push als `optimizer.heaterEnergyToday` in den Push-Zustand — `eos_push.rs:409` liest ihn als
    /// `deliveredToday` für die Heizstab-Reservierung (Node `heater-load-reservation.js` über das gemeinsame
    /// `state`-Objekt, wie M1 für `applianceCyclesToday`).
    heater_energy: Arc<Mutex<Option<Value>>>,
    me: Weak<EosService>,
    /// Node `state.optimizer` (Brücke, Abgleich, Adapter und Auslöser teilen ihn), gespiegelt in Scheibe `optimizer`.
    opt: Mutex<Value>,
    run: Mutex<crate::eos_run::EosRunState>,
    mem: Mutex<BridgeMem>,
    push_lock: tokio::sync::Mutex<()>,
    push_book: Mutex<PushBook>,
    plans: Mutex<PlanBook>,
    plan_file: PathBuf,
    timers: Mutex<Timers>,
    running: AtomicBool,
    generation: AtomicU64,
    mono_base: Instant,
    writer: Mutex<Option<SliceWriter>>,
    wake: tokio::sync::Notify,
    /// Kern rechnet gerade (eigener Thread); bleibt nach einer Zeitüberschreitung gesetzt, bis der Kern fertig ist.
    kernel_busy: Arc<AtomicBool>,
    /// MiSpeL-Jahreszähler (Node `mispelTracker`, `state.optimizer.mispel`) und Zeitpunkt der letzten Erfassung.
    mispel: Mutex<(crate::internal_planner::MispelState, Option<f64>)>,
}

/// Node `httpRequest` bei `req.on('timeout')` (eos-adapter.js).
pub const EOS_RUN_TIMED_OUT: &str = "EOS request timed out";
/// Zusatz (A-P09-20): Lauf angestoßen, während der Kern nach einer Zeitüberschreitung noch rechnet.
pub const EOS_KERNEL_BUSY: &str = "EOS busy: previous optimization still running";

/// Setzt die Belegt-Marke beim Ende des Kern-Laufs zurück, auch wenn der Kern abbricht (Panik).
struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl EosService {
    pub fn new(ctx: Ctx, engine: Arc<OhmEngine>, sync: Arc<OhmConfigSync>, latest_solution: Arc<Mutex<Option<(Value, i64)>>>) -> Arc<Self> {
        Self::with_run_timeout(ctx, engine, sync, latest_solution, crate::eos_run_trigger::EOS_RUN_TIMEOUT_MS)
    }

    /// Wie [`Self::new`] mit eigener Zeitgrenze je Lauf (Node `createEosRunTrigger({timeoutMs})`, Standard 3 h).
    pub fn with_run_timeout(
        ctx: Ctx,
        engine: Arc<OhmEngine>,
        sync: Arc<OhmConfigSync>,
        latest_solution: Arc<Mutex<Option<(Value, i64)>>>,
        run_timeout_ms: f64,
    ) -> Arc<Self> {
        Self::with_run_timeout_and_device_plan(ctx, engine, sync, latest_solution, Arc::new(Mutex::new(None)), run_timeout_ms)
    }

    /// Wie [`Self::with_run_timeout`] mit geteiltem Geräte-Plan-Store (Q10/H1, A-P09-26): den Store teilt
    /// `lib.rs` `services()` zwischen der Geräte-Brücke (schreibt je Takt) und diesem Dienst; [`Self::mirror`]
    /// schreibt ihn als `devicePlan` in die Scheibe `optimizer`.
    pub fn with_run_timeout_and_device_plan(
        ctx: Ctx,
        engine: Arc<OhmEngine>,
        sync: Arc<OhmConfigSync>,
        latest_solution: Arc<Mutex<Option<(Value, i64)>>>,
        device_plan: Arc<Mutex<Option<Value>>>,
        run_timeout_ms: f64,
    ) -> Arc<Self> {
        Self::with_appliance_cycles(ctx, engine, sync, latest_solution, device_plan, Arc::new(Mutex::new(None)), run_timeout_ms)
    }

    /// Wie [`Self::with_run_timeout_and_device_plan`] mit zusätzlichem geteiltem Zähler-Store (M1, A-P09-26):
    /// `lib.rs` `services()` teilt ihn zwischen der Geräte-Brücke (`EosDeviceBridge::track_cycle` schreibt
    /// `applianceCyclesToday`) und diesem Dienst; [`Self::push`] legt ihn je Push in den Zustand, den
    /// `push_once` liest — sonst zählt die Brücke Läufe, die EOS nie sieht (Node teilt ein einziges
    /// `state`-Objekt). Produktiv-Aufrufer: `OptimizerHandle::start` (`crate::optimizer`).
    #[allow(clippy::too_many_arguments)]
    pub fn with_appliance_cycles(
        ctx: Ctx,
        engine: Arc<OhmEngine>,
        sync: Arc<OhmConfigSync>,
        latest_solution: Arc<Mutex<Option<(Value, i64)>>>,
        device_plan: Arc<Mutex<Option<Value>>>,
        appliance_cycles: Arc<Mutex<Option<Value>>>,
        run_timeout_ms: f64,
    ) -> Arc<Self> {
        Self::with_heater_energy(
            ctx,
            engine,
            sync,
            latest_solution,
            device_plan,
            appliance_cycles,
            Arc::new(Mutex::new(None)),
            run_timeout_ms,
        )
    }

    /// Wie [`Self::with_appliance_cycles`] mit zusätzlichem geteiltem Store der Tagesenergie je Heizstab
    /// (A-P09-26/N1): [`Self::push`] legt ihn je Push als `heaterEnergyToday` in den Push-Zustand, den
    /// `push_once` als `deliveredToday` liest — sonst zählt die Brücke Energie, die EOS nie sieht (Node teilt
    /// ein einziges `state`-Objekt). Produktiv-Aufrufer: `OptimizerHandle::start` (`crate::optimizer`).
    #[allow(clippy::too_many_arguments)]
    pub fn with_heater_energy(
        ctx: Ctx,
        engine: Arc<OhmEngine>,
        sync: Arc<OhmConfigSync>,
        latest_solution: Arc<Mutex<Option<(Value, i64)>>>,
        device_plan: Arc<Mutex<Option<Value>>>,
        appliance_cycles: Arc<Mutex<Option<Value>>>,
        heater_energy: Arc<Mutex<Option<Value>>>,
        run_timeout_ms: f64,
    ) -> Arc<Self> {
        let now = ctx.clock.now_ms();
        let plan_file = last_eos_plan_path(&ctx.paths.data_dir);
        let last = read_last_eos_plan(&plan_file);
        let mono_base = ctx.clock.mono();
        let mark = last.as_ref().map(|p| stored_plan_mark(p.at, now as f64, 0.0));
        let writer = ctx.state.writer(Slice::Optimizer).ok();
        let cfg = ctx.config.effective();
        // Node `createMispelTracker`: Zähler mit dem Modus beim Start, Jahr der Uhr in der Prozess-Zeitzone
        // (`system-timezone.js` setzt `optimizer.timezone`, Fallback `Europe/Berlin`; vorher A-P09-29: UTC).
        let year = mispel_year(now as f64, &cfg);
        let mode = mispel_mode(&cfg);
        if mode == json!("pauschal") {
            ctx.events.push(
                "mispel_pauschal_warning",
                json!({"message": "Pauschaloption aktiviert -- EU-beihilferechtliche Genehmigung steht noch aus (Stand April 2026)"}),
                Severity::Info,
            );
        }
        let mispel_json = crate::internal_planner::MispelState { last_reset_year: year, ..Default::default() }.to_json(&mode, None);
        let opt = json!({
            "mispel": mispel_json,
            "enabled": cfg.pointer("/optimizer/enabled").cloned().unwrap_or(json!(false)),
            "lastRunAt": null, "lastSchedule": null, "lastEosSchedule": null, "source": null, "rulesCount": 0,
            "error": null, "runCount": 0, "lastForecastVersion": -1,
        });
        Arc::new_cyclic(|me| Self {
            ctx,
            engine,
            genetic: Arc::new(GeneticEngine::new(now)),
            sync,
            trigger: RunTrigger::with_timeout(now as f64, run_timeout_ms),
            latest_solution,
            device_plan,
            appliance_cycles,
            heater_energy,
            me: me.clone(),
            opt: Mutex::new(opt),
            run: Mutex::default(),
            mem: Mutex::new(BridgeMem::new(now as f64)),
            push_lock: tokio::sync::Mutex::new(()),
            push_book: Mutex::default(),
            plans: Mutex::new(PlanBook { last, mark, ..PlanBook::default() }),
            plan_file,
            timers: Mutex::default(),
            running: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            mono_base,
            writer: Mutex::new(writer),
            wake: tokio::sync::Notify::new(),
            kernel_busy: Arc::new(AtomicBool::new(false)),
            mispel: Mutex::new((crate::internal_planner::MispelState { last_reset_year: year, ..Default::default() }, None)),
        })
    }

    fn now(&self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }

    fn mono_ms(&self) -> f64 {
        self.ctx.clock.mono().saturating_duration_since(self.mono_base).as_millis() as f64
    }

    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
    }

    /// Node `state.optimizer` (Kopie).
    pub fn optimizer_state(&self) -> Value {
        lock(&self.opt).clone()
    }

    /// Node `optimizerService.getStatus()` (`state.optimizer` als Ganzes): zusätzlich zum eigenen Stand der Geräte-Plan
    /// der Brücke (`devicePlan`, eos-device-bridge.js :243) und der Stand des Neustart-Bausteins (`eosRestart`,
    /// eos-restarter.js :133).
    pub fn status_state(&self) -> Value {
        let mut v = self.optimizer_state();
        if let Some(o) = v.as_object_mut() {
            if let Some(plan) = lock(&self.device_plan).clone() {
                o.insert("devicePlan".into(), plan);
            }
            let r = crate::eos_restart::status_or_null(&self.ctx);
            if !r.is_null() {
                o.insert("eosRestart".into(), r);
            }
        }
        v
    }

    /// Gemerkter Plan (Node `ctx.eosPlanStore.get()`).
    pub fn stored_plan(&self) -> Option<StoredPlan> {
        lock(&self.plans).last.clone()
    }

    /// Je Heizstab heute gelieferte Energie `{id: {date, wh}}` (Node `state.optimizer.heaterEnergyToday`): die Zählung
    /// der Geräte-Brücke (geteilter Store) und die des my-PV-Reglers (`dvhub-devices`, Bus-Befehl `heater_energy_today` an
    /// `devices`; dessen Heizstäbe regelt die Brücke nicht, die Kennungen überschneiden sich also nicht). `None`, wenn
    /// beide nichts zählen.
    async fn heater_energy_book(&self) -> Option<Value> {
        let mut book = lock(&self.heater_energy).clone();
        let cmd = dvhub_core::Command::new("heater_energy_today", json!({}), dvhub_core::CommandOrigin::Internal("optimizer"));
        if let Ok(Value::Object(mypv)) = self.ctx.bus.call("devices", cmd, Duration::from_secs(2)).await
            && !mypv.is_empty()
        {
            let merged = book.get_or_insert_with(|| json!({}));
            if let Some(m) = merged.as_object_mut() {
                m.extend(mypv);
            }
        }
        book
    }

    /// Node zeigt `heaterEnergyToday` im Status je Anfrage live, der Zähler der Brücke und der my-PV-Regler schreiben je
    /// Takt. Hier die Scheibe `optimizer` nachführen, sobald sich die Zählung geändert hat — ohne auf den nächsten
    /// Prognose-Push zu warten (der Dienst bleibt einziger Schreiber der Scheibe).
    pub async fn refresh_heater_energy(&self) {
        let Some(book) = self.heater_energy_book().await else { return };
        let changed = {
            let mut g = lock(&self.opt);
            if !g.is_object() {
                *g = json!({});
            }
            let o = g.as_object_mut().expect("optimizer ist ein Objekt");
            let changed = o.get("heaterEnergyToday") != Some(&book);
            if changed {
                o.insert("heaterEnergyToday".into(), book);
            }
            changed
        };
        if changed {
            self.mirror();
        }
    }

    fn mirror(&self) {
        let mut v = lock(&self.opt).clone();
        // Q10/H1 (A-P09-26): Geräte-Plan der Brücke aus dem geteilten Store als `devicePlan` in die
        // Scheibe (Node `state.optimizer.devicePlan`, eos-device-bridge.js :243); Store leer → unberührt.
        if let Some(plan) = lock(&self.device_plan).clone()
            && let Some(o) = v.as_object_mut()
        {
            o.insert("devicePlan".into(), plan);
        }
        if let Some(w) = lock(&self.writer).as_ref() {
            w.set(v);
        }
    }

    fn with_opt<R>(&self, f: impl FnOnce(&mut Map<String, Value>) -> R) -> R {
        let r = {
            let mut g = lock(&self.opt);
            if !g.is_object() {
                *g = json!({});
            }
            f(g.as_object_mut().expect("optimizer ist ein Objekt"))
        };
        self.mirror();
        r
    }

    fn log(&self, kind: &str, data: Value) {
        let sev = if kind.ends_with("_error") || kind.ends_with("_failed") { Severity::Warn } else { Severity::Info };
        self.ctx.events.push(kind, data, sev);
    }

    fn flush(&self, logs: Vec<(String, Value)>) {
        for (k, d) in logs {
            self.log(&k, d);
        }
    }

    fn is_ohm(&self) -> bool {
        is_ohm_state(Some(&json!({"optimizer": self.optimizer_state()})))
    }

    /// Rechnet gerade Rust-GENETIC (`optimizer.eos.engine.kind == "genetic"`, A-P09-9/12)?
    pub fn genetic_active(&self) -> bool {
        genetic_selected(&self.cfg())
    }

    /// Gewählte Fassung im Status nachziehen (Wechsel der Betriebsart zur Laufzeit): andere Ablage, also gelten die
    /// Merker der Brücke (Horizont-Pfade) und die gepushte Prognose-Version nicht mehr; Fassung und Fähigkeiten neu,
    /// `optimizer.eos.engine` = gewählter Kern. Rückgabe: gewählt ist GENETIC.
    fn follow_choice(&self) -> bool {
        let genetic = self.genetic_active();
        let want = if genetic { EOS_FLAVOR_UPSTREAM_GENETIC } else { EOS_FLAVOR_OHMRAKEL42 };
        let have = at(Some(&self.optimizer_state()), &["eos", "flavor"]).and_then(Value::as_str).map(str::to_string);
        if have.as_deref().is_some_and(|h| h != want) {
            {
                let mut m = lock(&self.mem);
                m.last_horizon_hours = None;
                m.last_prediction_hours = None;
                m.last_tail_hours = None;
            }
            lock(&self.push_book).pushed_version = None;
            self.publish_flavor(genetic);
            self.log("eos_engine_selected", json!({"engine": if genetic { "genetic" } else { "ohmrakel42" }, "previous": have}));
        }
        if genetic {
            self.with_opt(|o| {
                let mut eos = o.get("eos").and_then(Value::as_object).cloned().unwrap_or_default();
                if eos.get("engine").and_then(|e| e.get("kind")) != Some(&json!("genetic")) {
                    eos.insert(
                        "engine".into(),
                        json!({"kind": "genetic", "reason": "optimizer.eosProxy.mode = local-native",
                        "since": crate::jsv::iso(self.now() as i64), "ready": true, "hint": null}),
                    );
                    o.insert("eos".into(), Value::Object(eos));
                }
            });
        }
        genetic
    }

    /// Eine Anfrage an die gerade gewählte Fassung (OHMRAKEL42 oder GENETIC), wie Node an „das EOS“ hinter der Adresse.
    pub fn eos_call(&self, method: &str, path: &str, body: Option<Value>) -> crate::ohm_engine::Reply {
        let now = self.ctx.clock.now_ms();
        if self.genetic_active() { self.genetic.handle(method, path, body, now) } else { self.engine.handle(method, path, body, now) }
    }

    /// Node `publishCaps(caps)` für die gewählte Fassung (`state.optimizer.eos`); beim Wechsel auf GENETIC gelten
    /// Freigaben und Meldungen von OHMRAKEL42 nicht mehr (Node `delete state.optimizer.eosOhm`).
    fn publish_flavor(&self, genetic: bool) {
        let caps = if genetic {
            genetic_caps(&self.genetic.effective_config())
        } else {
            crate::eos_capabilities::ohm_caps(&self.engine.effective_config())
        };
        let now = self.now();
        self.with_opt(|o| {
            let mut eos = o.get("eos").and_then(Value::as_object).cloned().unwrap_or_default();
            eos.insert("flavor".into(), json!(if genetic { EOS_FLAVOR_UPSTREAM_GENETIC } else { EOS_FLAVOR_OHMRAKEL42 }));
            eos.extend(caps);
            if !eos.get("detectedAt").is_some_and(|v| !v.is_null()) {
                eos.insert("detectedAt".into(), json!(now));
            }
            o.insert("eos".into(), Value::Object(eos));
            if genetic {
                o.remove("eosOhm");
            }
        });
    }

    /// Node `publishOhm(patch)`.
    fn publish_ohm(&self, patch: Value) {
        self.with_opt(|o| {
            let mut cur = o.get("eosOhm").and_then(Value::as_object).cloned().unwrap_or_default();
            if let Some(p) = patch.as_object() {
                cur.extend(p.clone());
            }
            o.insert("eosOhm".into(), Value::Object(cur));
        });
    }

    /// Node `reportCheck(phase, mismatches)`.
    fn report_check(&self, phase: &str, mismatches: &[Value]) -> bool {
        let ok = mismatches.is_empty();
        self.publish_ohm(json!({"check": {"ok": ok, "phase": phase, "at": self.now(), "mismatches": mismatches, "error": null}}));
        if !ok {
            let fields: Vec<Value> = mismatches.iter().map(|m| m.get("field").cloned().unwrap_or(Value::Null)).collect();
            self.log("eos_ohm_check_failed", json!({"phase": phase, "fields": fields, "mismatches": mismatches}));
        }
        ok
    }

    /// Abgleich; nach dem ersten gelungenen steht die Fassung fest (im Prozess immer OHMRAKEL42, A-P09-15).
    /// Abgleich mit der gewählten Fassung: OHMRAKEL42 (Standard) oder GENETIC (Betriebsart `local-native`, Node `sync()`
    /// Zweig `!isOhm`).
    pub fn config_sync(&self) -> Value {
        let genetic = self.follow_choice();
        self.sync.set_real_price_end(self.optimizer_state().get("eosRealPriceEnd").cloned());
        let mut r = if genetic { self.sync.run_genetic(&self.genetic) } else { self.sync.run() };
        // S13-Planer P2: Einschränkungen von OHMRAKEL42 für die Statusanzeige veröffentlichen (Node `publishOhm`).
        if let Some(l) = r.as_object_mut().and_then(|o| o.remove("limitations")) {
            self.publish_ohm(json!({"limitations": l}));
        }
        self.mirror_ev();
        if r.get("ok") == Some(&Value::Bool(true)) && r.get("skipped").is_none() {
            // Node `publishCaps(caps)`: Merkmale wie eine Erkennung, Zeitpunkt der ersten (A-P09-21).
            self.publish_flavor(genetic);
        }
        r
    }

    /// Node schreibt `state.optimizer.eosEv`/`evTargets` im Abgleich direkt; hier spiegelt der Dienst sie aus dem
    /// Abgleich (der Push liest `eosEv.register` für die Fristen).
    fn mirror_ev(&self) {
        let (decision, targets) = self.sync.ev_state();
        let cars = self.sync.ev_cars_state();
        let appliance_map = self.sync.appliance_id_map();
        self.with_opt(|o| {
            // Node `state.optimizer.eosApplianceIdMap` (gesetzt im Abgleich, gelesen von der Geräte-Brücke).
            if let Some(m) = appliance_map {
                o.insert("eosApplianceIdMap".into(), m);
            }
            if let Some(d) = decision {
                o.insert("eosEv".into(), d);
            }
            if let Some(t) = targets {
                o.insert("evTargets".into(), t);
            }
            // Weitere Autos (nur mit `optimizer.evCars`; sonst bleibt der Schlüssel weg).
            if !cars.is_empty() {
                o.insert("eosEvCars".into(), Value::Object(cars));
            } else {
                o.remove("eosEvCars");
            }
        });
    }

    /// Anmeldung und Ziele der weiteren Autos gleich nach einem Abgleich in die Scheibe (dvhub#34): steckt Auto 2 an, sieht
    /// der danach angestoßene Lauf (Horizontwahl `collect_planning_deadlines`) es schon als angemeldet. Das erste Auto bleibt
    /// beim bisherigen Weg (`mirror_ev` zum Lauf).
    pub fn mirror_ev_cars(&self) {
        let cars = self.sync.ev_cars_state();
        self.with_opt(|o| {
            if !cars.is_empty() {
                o.insert("eosEvCars".into(), Value::Object(cars));
            } else {
                o.remove("eosEvCars");
            }
        });
    }

    /// Node `syncEvBeforeRun()` (eos-forecast-bridge.js): Wertstufen des Autos frisch zum Lauf, nur mit
    /// `optimizer.eosOptimizeEv === true`. Scheitert der Abgleich, läuft der Lauf trotzdem.
    fn sync_ev_before_run(&self) {
        if at(Some(&self.cfg()), &["optimizer", "eosOptimizeEv"]) != Some(&Value::Bool(true)) {
            return;
        }
        let r = self.sync.sync_ev();
        self.mirror_ev();
        if r.get("ok") == Some(&Value::Bool(false)) && !truthy(r.get("skipped")) {
            self.log(
                "eos_ev_sync_before_run_error",
                json!({"error": r.get("error").filter(|e| truthy(Some(e))).cloned().unwrap_or(Value::Null)}),
            );
        }
    }

    // ---------------------------------------------------------------- Prognose-Push (eos-forecast-bridge.js)

    async fn gather_input(&self, now: f64) -> PushInput {
        let fc = self.ctx.ports.forecast.get().forecast_response().await;
        let (forecast_service, forecast) = match fc {
            Some(v) => (true, Ok(v)),
            None => (false, Err("forecastService fehlt".to_string())),
        };
        let tq = self.ctx.ports.telemetry_query.get();
        let stored_rows = if tq.available() {
            let keys = ["price_ct_kwh".to_string()];
            let start = crate::jsv::iso((now - 3.0 * 3_600_000.0) as i64);
            let end = crate::jsv::iso((now + 3.0 * 86_400_000.0) as i64);
            let q = tq.query_series(&keys, &start, &end, Some(86_400), None);
            Some(match tokio::time::timeout(Duration::from_millis(STORED_PRICES_TIMEOUT_MS), q).await {
                Ok(Ok(rows)) => Ok(rows),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err(format!("Datenbank antwortet nicht innerhalb von {STORED_PRICES_TIMEOUT_MS} ms")),
            })
        } else {
            None
        };
        let outlook_current = self.ctx.ports.price_outlook.get().current(now).await;
        PushInput { now_ms: now, forecast_service, forecast, stored_rows, outlook_current }
    }

    async fn prefetch(&self, cfg: &Value, now: f64) -> Prefetch {
        let year = crate::jsv::iso(now as i64).get(..4).and_then(|y| y.parse::<i32>().ok()).unwrap_or(1970);
        let mut pre = Prefetch { year, ..Prefetch::default() };
        // Nur mit Marktprämie fragt die Brücke nach anzulegendem Wert und Jahresmarktwert.
        if at(Some(cfg), &["optimizer", "tariff", "feedInIncludeMarketPremium"]) == Some(&Value::Bool(true)) {
            let mv = self.ctx.ports.market_values.get();
            let uep = cfg.get("userEnergyPricing").cloned().unwrap_or_else(|| json!({}));
            pre.applicable_ct = mv.weighted_applicable_value_ct(year, &uep).await;
            let prev = year - 1;
            let values = mv.solar_market_values(prev).await;
            // Der amtliche Jahreswert erscheint erst im Lauf des Januars. Bis dahin gilt der laufende Wert desselben Jahres.
            pre.market_ct_prev_year = values
                .pointer(&format!("/annualCtKwhByYear/{prev}"))
                .and_then(Value::as_f64)
                .or_else(|| values.get("runningAnnualCtKwh").and_then(Value::as_f64));
        }
        pre
    }

    /// Node `bridge.push()` (eine Kette: ein laufender Push wird abgewartet).
    pub async fn push(&self) -> Value {
        let _chain = self.push_lock.lock().await;
        let cfg = self.cfg();
        let now = self.now();
        let inp = self.gather_input(now).await;
        let pre = self.prefetch(&cfg, now).await;
        let victron = (*self.ctx.state.get(Slice::Victron)).clone();
        // Tagesenergie der Heizstäbe: Brücke + my-PV-Regler (Node: beide schreiben ins gemeinsame `state`).
        let heater_energy = self.heater_energy_book().await;
        let deps = CtxPushDeps { ctx: &self.ctx, pre, victron: victron.clone() };
        let mut logs = Vec::new();
        let use_genetic = self.follow_choice();
        let res = {
            let mut opt = lock(&self.opt);
            // M1 (A-P09-26): Laufzählung der Geräte-Brücke aus dem geteilten Store in den Push-Zustand legen
            // (Node: gemeinsames `state`-Objekt — eos-device-bridge.js :120–125 schreibt, `eos-push` liest
            // `state.optimizer.applianceCyclesToday` für Fristen und `<eosId>.cycles_completed`); Store leer
            // (kein Brückenzähler) → unberührt. Der folgende `mirror()` trägt den Stand auch in die Scheibe.
            // S13-Planer P1 „Neustart“: den gespeicherten Stand der Brücke (Laufbeginne, Tageszähler) mit der gültigen
            // Zuordnung in den Store übertragen, bevor der erste Push ihn liest.
            if let Some(st) = lock(&self.appliance_cycles).as_mut() {
                crate::eos_device_bridge::merge_restored(st, opt.get("eosApplianceIdMap").unwrap_or(&Value::Null));
                // Ersetzte Geräte (A-P09-44): erst die Meldungen des alten im Planer löschen, dann den neuen Stand senden.
                if let Some(Value::Array(ids)) = st.as_object_mut().and_then(|m| m.remove(crate::eos_device_bridge::REPLACED_STORE_KEY)) {
                    ids.iter().filter_map(Value::as_str).for_each(|id| self.engine.forget_appliance(id));
                }
            }
            if let Some(mut c) = lock(&self.appliance_cycles).clone()
                && let Some(o) = opt.as_object_mut()
            {
                // Beginn der laufenden Geräte-Läufe (Messwert `<eosId>.run_started_at`) liegt im selben Store unter einem
                // reservierten Schlüssel; er gehört nicht in die Zählung.
                if let Some(runs) = c.as_object_mut().and_then(|m| m.remove(crate::eos_device_bridge::RUN_STARTED_STORE_KEY)) {
                    o.insert("applianceRunStartedAt".into(), runs);
                }
                o.insert("applianceCyclesToday".into(), c);
            }
            // A-P09-26/N1: Tagesenergie der Heizstäbe der Geräte-Brücke aus dem geteilten Store in den
            // Push-Zustand legen (Node: gemeinsames `state`-Objekt — `eos-device-bridge.js:78–107`
            // schreibt `heaterEnergyToday`, `eos-push` liest es als `deliveredToday` der Heizstab-
            // Reservierung, hier `eos_push.rs:409`); Store leer (keine Brückenzählung) → unberührt.
            if let Some(c) = heater_energy
                && let Some(o) = opt.as_object_mut()
            {
                o.insert("heaterEnergyToday".into(), c);
            }
            let mut state = json!({"optimizer": std::mem::take(&mut *opt), "victron": victron});
            let mut mem = lock(&self.mem);
            let (engine, genetic, clock) = (self.engine.clone(), self.genetic.clone(), self.ctx.clock.clone());
            let mut eos = |m: &str, p: &str, b: Option<Value>| {
                let r = if use_genetic { genetic.handle(m, p, b, clock.now_ms()) } else { engine.handle(m, p, b, clock.now_ms()) };
                (r.status, r.body.map(|b| b.to_string()).unwrap_or_default())
            };
            // Merker der Viertelstunden-Aufteilung je Planer schon vor der Erkennung: `eos` spricht diesen an.
            let flavor = if use_genetic { EOS_FLAVOR_UPSTREAM_GENETIC } else { EOS_FLAVOR_OHMRAKEL42 };
            let res = push_once_as(Some(flavor), &mut mem, &cfg, &mut state, &inp, &deps, &mut eos, &mut logs);
            *opt = state.get_mut("optimizer").map(std::mem::take).unwrap_or_else(|| json!({}));
            res
        };
        self.mirror();
        self.flush(logs);
        res
    }

    /// Node `prepareRun()` (Brücke) samt Buchhaltung im Optimierer.
    pub async fn prepare(&self) -> Value {
        let version = self.ctx.ports.forecast.get().version();
        let res = self.push().await;
        if res.get("skipped").is_some_and(|s| truthy(Some(s))) {
            return json!({"ok": true, "pushed": false});
        }
        if res.get("runReady") == Some(&Value::Bool(true)) {
            self.sync_ev_before_run();
            let ok = at(Some(&self.optimizer_state()), &["lastEosPush", "ok"]) == Some(&Value::Bool(true));
            if ok {
                let mut b = lock(&self.push_book);
                b.pushed_version = Some(version);
                b.last_run_push_at = Some(self.now());
                b.failures = 0;
            }
            return json!({"ok": true, "pushed": true});
        }
        let why = res
            .get("runBlockedBy")
            .filter(|x| truthy(Some(x)))
            .map(|x| crate::jsv::to_js_string(Some(x)))
            .or_else(|| {
                let e = res.get("errors")?.as_object()?;
                let t = e.iter().map(|(k, v)| format!("{k}: {}", crate::jsv::to_js_string(Some(v)))).collect::<Vec<_>>().join("; ");
                (!t.is_empty()).then_some(t)
            })
            .unwrap_or_else(|| "Push gescheitert".to_string());
        json!({"ok": false, "pushed": true, "error": format!("Lauf ohne sichere Preisgrundlage: {why}")})
    }

    /// Node `pushForecastIfNew()`.
    pub async fn push_forecast_if_new(&self) {
        let version = self.ctx.ports.forecast.get().version();
        {
            let mut b = lock(&self.push_book);
            if b.pushed_version == Some(version) {
                return;
            }
            if self.now() < b.due_at() {
                drop(b);
                self.schedule_pending_push();
                return;
            }
            b.last_run_push_at = Some(self.now());
        }
        let res = self.push().await;
        let mut b = lock(&self.push_book);
        if res.get("ok") == Some(&Value::Bool(true)) {
            b.pushed_version = Some(version);
            b.failures = 0;
        } else {
            b.failures += 1;
            drop(b);
            self.schedule_pending_push();
        }
    }

    /// Node `schedulePendingPush()`.
    fn schedule_pending_push(&self) {
        let due = lock(&self.push_book).due_at().max(self.now());
        let mut t = lock(&self.timers);
        if t.pending_push_at.is_none() {
            t.pending_push_at = Some(due);
            drop(t);
            self.wake.notify_one();
        }
    }

    /// A-P09-9/12: OHMRAKEL42 im Prozess rechnet nur elektrisch; meldet er „nicht unterstützt“ (Haushaltsgeräte,
    /// Wärmequellen, Profile außerhalb der Teilmenge), gibt es **keinen** Wechsel auf einen anderen Kern (Entscheidung
    /// Christin 09.12.): Fehlerstatus `optimizer.eos.engine {kind:"ohmrakel42", ready:false, reason, since, hint}`,
    /// Meldung `eos_engine_unsupported` einmal je Grund, kein EOS-Plan (Rückfallsteuerung). Rechnet OHMRAKEL42 wieder,
    /// steht `ready:true` und `eos_engine_ohmrakel42` im Protokoll. GENETIC rechnet nur mit der Betriebsart `local-native`.
    fn note_engine(&self, unsupported: Option<&str>) {
        let now = crate::jsv::iso(self.now() as i64);
        let prev = at(Some(&self.optimizer_state()), &["eos", "engine"]).cloned();
        let was_failing = prev.as_ref().and_then(|p| p.get("ready")) == Some(&Value::Bool(false));
        let prev_reason = prev.as_ref().and_then(|p| p.get("reason")).cloned();
        let engine = match unsupported {
            Some(why) => json!({"kind": "ohmrakel42", "reason": why, "ready": false,
                "since": if was_failing { prev.as_ref().and_then(|p| p.get("since")).cloned().unwrap_or(json!(now)) } else { json!(now) },
                "hint": format!("OHMRAKEL42 kann diese Anlage nicht rechnen ({why}) – kein EOS-Plan, DVhub steuert mit der Rückfallsteuerung.")}),
            // S13-Planer P2: nach dem Rückwechsel von GENETIC steht dessen Kennung noch im Status; ein gelungener Lauf der
            // laufenden Fassung stellt sie richtig (Node liest die Fassung bei jeder Zustandsabfrage neu). Abweichung S13-P2d.
            None if was_failing || prev.as_ref().and_then(|p| p.get("kind")) == Some(&json!("genetic")) => {
                json!({"kind": "ohmrakel42", "reason": null, "since": now, "ready": true, "hint": null})
            }
            None => return,
        };
        self.with_opt(|o| {
            let mut eos = o.get("eos").and_then(Value::as_object).cloned().unwrap_or_default();
            eos.insert("engine".into(), engine.clone());
            o.insert("eos".into(), Value::Object(eos));
        });
        match unsupported {
            Some(why) if !was_failing || prev_reason.as_ref() != Some(&json!(why)) => {
                self.ctx.events.push("eos_engine_unsupported", json!({"reason": why}), Severity::Warn);
            }
            None => self.log("eos_engine_ohmrakel42", json!({"previous": prev_reason})),
            _ => {}
        }
    }

    /// Kern rechnet gerade (auch ein nach Zeitüberschreitung weiterlaufender Lauf).
    pub fn kernel_busy(&self) -> bool {
        self.kernel_busy.load(Ordering::SeqCst)
    }

    /// Node `socForRun()`.
    pub fn soc_for_run(&self) -> Value {
        let victron = (*self.ctx.state.get(Slice::Victron)).clone();
        let raw = self.ctx.ports.soc_hooks.get().planning_soc_pct(&victron);
        // A-P09-19: `null` heißt „kein Ladestand“ (Node rechnete `Number(null)` = 0 %).
        let soc_pct = match raw.as_ref() {
            None | Some(Value::Null) => f64::NAN,
            v => to_number(v),
        };
        if !soc_pct.is_finite() {
            return json!({"skipped": "no live battery soc in state"});
        }
        let ev = self.ctx.ports.ev_plan.get().soc_for_eos(self.now());
        let ev_pct = match &ev {
            Some(e) => to_number(e.get("pct")),
            None => to_number(victron.get("evSocPct")),
        };
        let keys = self.eos_call("GET", "/v1/measurement/keys", None);
        let Some(list) = keys.body.as_ref().and_then(Value::as_array).filter(|_| (200..300).contains(&keys.status)) else {
            return json!({"error": "could not read measurement keys: unexpected shape"});
        };
        let whole = |p: f64| crate::jsv::round(p).clamp(0.0, 100.0);
        let whole_down = |p: f64| (p + 1e-9).floor().clamp(0.0, 100.0);
        let mut soc = Map::new();
        let evp = self.ctx.ports.ev_plan.get();
        let cfg_now = self.ctx.config.effective();
        let extra_cars = evp.extra_car_ids(&cfg_now);
        for key in list.iter().map(|k| crate::jsv::to_js_string(Some(k))) {
            let Some(device) = key.strip_suffix("-soc-factor") else { continue };
            if is_ev_soc_key(&key) {
                if extra_cars.iter().any(|c| c == device) {
                    let own = evp.car_cfg(device, &cfg_now).and_then(|c| evp.car_view(device, &c)).and_then(|v| v.soc_for_eos(self.now()));
                    if let Some(p) = own.and_then(|e| e.get("pct").and_then(Value::as_f64)).filter(|p| p.is_finite()) {
                        soc.insert(device.to_string(), json!(whole_down(p)));
                    }
                } else if ev_pct.is_finite() {
                    soc.insert(device.to_string(), json!(whole_down(ev_pct)));
                }
            } else {
                soc.insert(device.to_string(), json!(whole(soc_pct)));
            }
        }
        if soc.is_empty() {
            return json!({"skipped": "no battery registered in EOS"});
        }
        json!({"soc": soc})
    }

    /// Ein Brücken-Takt (`bridge.start` tick: `beforePush` = Abgleich, dann Push).
    pub async fn bridge_tick(&self) {
        self.config_sync();
        self.push().await;
    }

    /// Ein Versuch des Start-Abgleichs (server.js 3388–3418). `true` = Kern hat PV, Last und Preise.
    pub async fn boot_attempt(&self, attempt: u32) -> bool {
        self.config_sync();
        let res = self.push().await;
        let delivered: Vec<String> = res
            .get("pushed")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|p| crate::jsv::to_js_string(Some(p)).split('(').next().unwrap_or_default().to_string()).collect())
            .unwrap_or_default();
        let ok = BOOT_CORE_PROVIDERS.iter().all(|k| delivered.iter().any(|d| d == k));
        self.log("eos_boot_reconcile", json!({"ok": ok, "attempt": attempt, "delivered": delivered, "errors": res.get("errors").cloned().unwrap_or_else(|| json!({}))}));
        ok
    }

    /// Node `recoverEosState(reason)`: Merker leeren, voller Abgleich + Push, genau ein neuer Lauf.
    pub async fn recover_state(&self, _reason: &str) {
        self.sync.invalidate_sent_config();
        self.bridge_tick().await;
        self.trigger.trigger("recover:data_gap", self).await;
    }

    // ---------------------------------------------------------------- Optimierer (index.js)

    /// Node `requestEosReplan(reason)`: Frische zurücksetzen, Lauf anstoßen, Optimierer anstoßen.
    pub async fn request_replan(&self, reason: &str) {
        // S13-Planer P1: wurde EOS im Betrieb erst eingeschaltet, kennt der Dienst `eos.supported` noch nicht (es kommt aus
        // dem Konfigurationsabgleich); der Lauf-Auslöser antwortete dann `inactive` und es dauerte bis zum nächsten
        // Brückentakt. Node gleicht nach dem Speichern ab und wartet darauf (`eos-replan-after-save.js`).
        if eos_proxy_enabled(&self.cfg()) && at(Some(&self.optimizer_state()), &["eos", "supported"]) != Some(&Value::Bool(true)) {
            self.config_sync();
        }
        lock(&self.plans).first_push_at = None;
        let runs = |me: &Self| me.optimizer_state().get("runCount").and_then(Value::as_u64).unwrap_or(0);
        let before = runs(self);
        self.trigger.kick(&format!("replan:{reason}"), self).await;
        // S13-Planer P2: hat der Lauf seine Lösung schon über `on_solution` in einen Optimierer-Lauf übernommen, nicht ein
        // zweites Mal verarbeiten (doppelte Regeln, doppelter Laufzähler, zwei Datensätze). Abweichung S13-P2b.
        if runs(self) == before {
            self.run_optimization().await;
        }
    }

    /// Lösung, Plan und Regelwerte aus dem Kern (Node `getOptimizationSolution` → `pullSchedule` →
    /// `pullGridSetpoints`).
    fn adapter_pass(&self, cfg: &Value, now: f64) -> (Option<Value>, Option<Vec<Value>>, Option<Vec<Value>>) {
        let plan_cfg = crate::eos_config_sync::planning_cfg(&self.ctx, cfg);
        let ok_body = |r: crate::ohm_engine::Reply| (200..300).contains(&r.status).then(|| r.body.unwrap_or(Value::Null));
        let sol_body = ok_body(self.eos_call("GET", "/v1/energy-management/optimization/solution", None));
        let plan_body = ok_body(self.eos_call("GET", "/v1/energy-management/plan", None));
        let peak = crate::eos_config_sync::peak_shaving_eos_target(&self.ctx, &plan_cfg);
        let ev = self.ctx.ports.ev_plan.get();
        let locked = self.ctx.ports.grid_hooks.get().grid_share_locked();
        let mut logs = Vec::new();
        let out = {
            let mut opt = lock(&self.opt);
            let mut run = lock(&self.run);
            let run = &mut *run;
            let mut state = json!({"optimizer": std::mem::take(&mut *opt), "victron": (*self.ctx.state.get(Slice::Victron)).clone()});
            let (solution, schedule) = {
                let mut io = crate::eos_adapter::AdapterIo {
                    state: &mut state,
                    cfg,
                    plan_cfg: &plan_cfg,
                    now_ms: now,
                    locked,
                    peak_target: Some(Ok(peak)),
                    held: &mut run.held,
                    ev: &*ev,
                    logs: &mut logs,
                };
                let solution = run.adapter.get_optimization_solution(&mut io, sol_body.as_ref(), 8 * 24 * 4);
                let schedule = run.adapter.pull_schedule(&mut io, plan_body.as_ref(), solution.as_ref());
                (solution, schedule)
            };
            let mut o = state.get_mut("optimizer").map(std::mem::take).unwrap_or_else(|| json!({}));
            let setpoints = crate::eos_adapter::pull_grid_setpoints(
                solution.as_ref(),
                schedule.as_deref(),
                crate::eos_adapter::DEFAULT_BAND_W,
                cfg,
                &mut o,
                now,
            );
            *opt = o;
            (solution, schedule, setpoints)
        };
        self.mirror();
        self.flush(logs);
        out
    }

    /// Node `runOptimization()`, EOS-Zweig (interner Planer: A-P09-18).
    pub async fn run_optimization(&self) {
        let cfg = self.cfg();
        let enabled = cfg.pointer("/optimizer/enabled").cloned().unwrap_or(json!(false));
        self.with_opt(|o| {
            o.insert("enabled".into(), enabled.clone());
        });
        if !truthy(Some(&enabled)) {
            return;
        }
        if !self.ctx.license.status().pro {
            let changed = self.with_opt(|o| {
                let was = o.get("source") == Some(&json!("gated_no_license"));
                o.insert("source".into(), json!("gated_no_license"));
                !was
            });
            if changed {
                self.log("optimizer_gated_no_license", json!({"fallback": "stage1_2"}));
            }
            return;
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Err(e) = self.run_optimization_inner(&cfg, generation).await {
            self.with_opt(|o| {
                o.insert("error".into(), json!(e));
            });
            self.log("optimizer_error", json!({"error": e}));
        }
        self.running.store(false, Ordering::SeqCst);
    }

    async fn run_optimization_inner(&self, cfg: &Value, generation: u64) -> Result<(), String> {
        let forecast = self.ctx.ports.forecast.get();
        let fc = forecast.forecast_response().await.ok_or("forecastService fehlt")?;
        if count_price_slots(&fc) == 0 {
            self.with_opt(|o| {
                o.insert("error".into(), json!("No price data available"));
            });
            return Ok(());
        }
        // Interner Planer – Node rechnet ihn in jedem Lauf vor dem EOS-Block (Schritte 2–7, Protokoll dabei).
        let mispel_now = lock(&self.mispel).0.clone();
        let internal = crate::internal_planner::plan_for_ctx_with(&self.ctx, cfg, &fc, self.now(), &mispel_now)?;
        for (kind, data) in &internal.logs {
            self.log(kind, data.clone());
        }
        let internal_schedule = crate::internal_planner::schedule_json(&internal);
        let internal_list = internal_schedule.as_array().cloned().unwrap_or_default();
        let mut eos_schedule: Option<Vec<Value>> = None;
        let mut eos_grid: Option<Vec<Value>> = None;
        let mut ohm_verified = false;
        let mut generated_at = None;
        if eos_proxy_enabled(cfg) {
            (eos_schedule, eos_grid, ohm_verified, generated_at) = self.eos_pass_and_triggers(cfg).await;
        }
        if generation != self.generation.load(Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.now();
        let primary = cfg.pointer("/optimizer/primarySource").and_then(Value::as_str).unwrap_or("internal").to_string();
        let mut eos_waiting = false;
        // Alter des Plans ab seinem Lauf, nicht ab diesem Abruf (T7-1): Der Kern behält die letzte Lösung auch dann, wenn alle
        // neuen Läufe scheitern. Zu alt oder ohne offenen Slot gilt sie nicht mehr als Plan.
        let generated_at = generated_at.filter(|t| t.is_finite());
        // Dieselbe Lösung behält ihren Zeitpunkt. Nach einem Rückwärtssprung der Wanduhr läge er in der Zukunft; neu auf jetzt
        // gekürzt, bekäme der Plan bei jedem Durchgang das Alter 0.
        let known = {
            let p = lock(&self.plans);
            p.last.as_ref().filter(|_| generated_at.is_some() && p.generated == generated_at).map(|l| l.at)
        };
        let mut plan_at = known.or(generated_at.map(|t| t.min(now))).unwrap_or(now);
        if eos_schedule.is_some() && self.eos_plan_outdated(plan_at, eos_schedule.as_deref().unwrap_or_default(), cfg, now) {
            (eos_schedule, eos_grid) = (None, None);
        }
        let mut stored_mark: Option<Value> = None;
        let (winning, source) = match primary.as_str() {
            "eos" => {
                let fresh = eos_schedule.as_ref().is_some_and(|s| !s.is_empty());
                let keep = eos_plan_keep_ms(cfg);
                let mut p = lock(&self.plans);
                let stored_gone = p.mark.is_some()
                    && stored_plan_state(p.last.as_ref().map_or(f64::NAN, |l| l.at), p.mark.as_ref(), keep, now, self.mono_ms())
                        == "expired";
                let ohm_like = is_ohm_like_state(Some(&json!({"optimizer": self.optimizer_state()})));
                let kept = if (fresh && eos_grid.is_some()) || stored_gone || (ohm_like && !p.last.as_ref().is_some_and(|l| l.ohm_verified))
                {
                    None
                } else {
                    keep_last_eos_plan(p.last.as_ref(), now, keep)
                };
                if fresh && eos_grid.is_some() {
                    let plan = StoredPlan {
                        schedule: eos_schedule.clone().unwrap_or_default(),
                        grid_setpoints: eos_grid.clone().unwrap_or_default(),
                        at: plan_at,
                        ohm_verified,
                    };
                    // Die Marke zählt das Alter mit der monotonen Uhr weiter, unabhängig von Sprüngen der Wanduhr; dieselbe Lösung
                    // behält ihre.
                    if p.mark.is_none() || p.last.as_ref().is_none_or(|l| l.at != plan_at) {
                        p.mark = Some(stored_plan_mark(plan_at, now, self.mono_ms()));
                    }
                    if p.last.as_ref() != Some(&plan) {
                        write_last_eos_plan(&self.ctx, &self.plan_file, &plan);
                    }
                    p.last = Some(plan);
                    p.generated = generated_at;
                    drop(p);
                    (eos_schedule.clone().unwrap_or_default(), "eos")
                } else if let Some(k) = kept {
                    eos_grid = Some(k.grid_setpoints.clone());
                    plan_at = k.at;
                    stored_mark.clone_from(&p.mark);
                    drop(p);
                    self.log(
                        "eos_plan_kept",
                        json!({"planAt": crate::jsv::iso(k.at as i64), "openSlots": k.schedule.len(), "reason": if fresh { "no_solution" } else { "no_plan" }}),
                    );
                    (k.schedule, "eos")
                } else if fresh {
                    (eos_schedule.clone().unwrap_or_default(), "eos")
                } else {
                    eos_grid = Some(Vec::new());
                    eos_waiting = true;
                    (Vec::new(), "eos")
                }
            }
            // „best“ – EOS nur mit kleineren geschätzten Netzkosten (estimateNetCost), sonst intern.
            "best"
                if eos_schedule
                    .as_ref()
                    .is_some_and(|s| !s.is_empty() && crate::internal_planner::eos_wins(&internal_list, s, &internal)) =>
            {
                (eos_schedule.clone().unwrap_or_default(), "eos")
            }
            _ => (internal_list.clone(), "internal"),
        };
        let grid_slots = if source == "eos" {
            let cfg_now = self.cfg();
            crate::eos_adapter::clamp_eos_export(
                crate::eos_adapter::released_eos_grid_slots(eos_grid.as_deref().unwrap_or(&[]), &cfg_now),
                &cfg_now,
            )
        } else {
            crate::internal_planner::internal_grid_slots(&internal, &json!(winning), now)
        };
        if generation != self.generation.load(Ordering::SeqCst) {
            return Ok(());
        }
        let reply = crate::optimizer::publish_plan_rules_marked(&self.ctx, &grid_slots, source, Some(plan_at), stored_mark.as_ref())
            .await
            .map_err(|e| e.to_string())?;
        let rules_count = reply.get("count").cloned().unwrap_or_else(|| json!(grid_slots.len()));
        let version = forecast.version();
        let waiting_changed = self.with_opt(|o| {
            o.insert("lastRunAt".into(), json!(crate::jsv::iso(self.now() as i64)));
            o.insert("lastSchedule".into(), json!(winning));
            o.insert("lastEosSchedule".into(), eos_schedule.as_ref().map_or(Value::Null, |s| json!(s)));
            o.insert("source".into(), json!(source));
            let changed = (o.get("eosWaiting") == Some(&Value::Bool(true))) != eos_waiting;
            o.insert("eosWaiting".into(), json!(eos_waiting));
            o.insert("rulesCount".into(), rules_count.clone());
            o.insert("error".into(), Value::Null);
            let n = o.get("runCount").and_then(Value::as_u64).unwrap_or(0) + 1;
            o.insert("runCount".into(), json!(n));
            o.insert("lastForecastVersion".into(), json!(version));
            changed
        });
        if waiting_changed {
            self.log_eos_waiting_change(cfg, eos_waiting);
        }
        // 14b. MiSpeL-Jahreszähler aus der momentanen Netzleistung (Node `mispelIntervalWh` + `mispelTracker.update`).
        self.update_mispel_tracker(cfg);
        // 14c. Lauf mit Kurven in die Datenbank (Node `telemetryStore.writeOptimizerRun`), Fehler nur ins Protokoll.
        if let Some(db) = self.ctx.db.clone() {
            let now = self.now();
            let run = build_run_record(source, &winning, &internal, &rules_count, now);
            if let Err(e) = crate::optimizer::write_optimizer_run(&db, &run, now as i64).await {
                self.log("optimizer_persist_error", json!({"error": e}));
            }
        }
        let run_count = self.optimizer_state().get("runCount").cloned().unwrap_or(Value::Null);
        self.log(
            "optimizer_run",
            json!({"source": source, "rulesCount": rules_count, "confidence": crate::jsv::num(internal.confidence), "runCount": run_count, "forecastVersion": version}),
        );
        Ok(())
    }

    /// EOS-Anteil eines Optimierer-Laufs: Vorhersagen schieben, Lösung/Plan des Adapters holen, bei Ladestand-Drift oder
    /// fehlendem Plan einen Neuplan anstoßen. Liefert (EOS-Plan, Netzsollwerte, ohmrakel-geprüft, Zeitpunkt des Laufs [ms]).
    async fn eos_pass_and_triggers(&self, cfg: &Value) -> (Option<Vec<Value>>, Option<Vec<Value>>, bool, Option<f64>) {
        self.push_forecast_if_new().await;
        let now = self.now();
        lock(&self.plans).first_push_at.get_or_insert(now);
        let (solution, schedule, setpoints) = self.adapter_pass(cfg, now);
        if let Some(s) = &solution {
            *lock(&self.latest_solution) = Some((s.clone(), now as i64));
        }
        if dvhub_triggers_eos_runs(cfg) && !self.trigger.is_running() {
            let victron = (*self.ctx.state.get(Slice::Victron)).clone();
            let live = self.ctx.ports.soc_hooks.get().planning_soc_pct(&victron).unwrap_or(Value::Null);
            let live = json!(to_number(Some(&live)));
            let drift = crate::eos_replan_triggers::soc_drift_replan(
                solution.as_ref(),
                Some(&live),
                now,
                Some(&json!(eos_interval_sec(cfg))),
                crate::eos_replan_triggers::SOC_DRIFT_THRESHOLD_PCT,
                crate::eos_replan_triggers::SOC_DRIFT_MIN_PLAN_AGE_MS,
            );
            if drift.get("replan") == Some(&Value::Bool(true)) {
                self.log(
                    "eos_soc_drift",
                    json!({"expectedPct": drift["expectedPct"], "livePct": drift["livePct"], "deltaPct": drift["deltaPct"]}),
                );
                self.spawn_replan("soc_drift");
            }
        }
        let stamp = solution.as_ref().and_then(|s| s.get("generatedAt")).and_then(Value::as_str).map(str::to_string);
        let ohm_verified = solution.as_ref().and_then(|s| s.get("planner")) == Some(&json!("ohmrakel42"));
        let (first_push_at, nothing) = {
            let mut p = lock(&self.plans);
            if stamp.is_some() {
                p.applied_stamp.clone_from(&stamp);
            }
            (p.first_push_at, setpoints.as_ref().is_none_or(Vec::is_empty))
        };
        let nothing = nothing && !crate::eos_first_plan::is_fresh_eos_solution(solution.as_ref(), first_push_at);
        if dvhub_triggers_eos_runs(cfg) && nothing {
            self.spawn_kick("no_plan");
        }
        let generated_at = stamp.as_deref().and_then(crate::jsdate::date_parse).map(|t| t as f64);
        (schedule, setpoints, ohm_verified, generated_at)
    }

    /// Ist die Lösung zu alt (`eosPlanKeepHours`, mindestens [`FRESH_PLAN_MIN_MS`]) oder ganz abgelaufen?
    fn eos_plan_outdated(&self, plan_at: f64, schedule: &[Value], cfg: &Value, now: f64) -> bool {
        let limit = crate::jsv::max(eos_plan_keep_ms(cfg), FRESH_PLAN_MIN_MS);
        let mark = {
            let p = lock(&self.plans);
            p.mark.clone().filter(|_| p.last.as_ref().is_some_and(|l| l.at == plan_at))
        };
        let open = |s: &Value| to_number(s.get("endTs").filter(|v| !v.is_null()).or_else(|| s.get("ts"))) > now;
        !schedule.iter().any(open) || stored_plan_state(plan_at, mark.as_ref(), limit, now, self.mono_ms()) == "expired"
    }

    /// Wechsel zwischen „EOS-Plan wartet“ und „EOS-Plan wieder da“ ins Protokoll und die Börsenautomatik neu erzeugen.
    fn log_eos_waiting_change(&self, cfg: &Value, eos_waiting: bool) {
        if eos_waiting {
            let fallback = if cfg.pointer("/optimizer/eosFallbackSma") == Some(&Value::Bool(false)) {
                "keiner (nur Regeln von Hand)"
            } else {
                "Kleine Börsenautomatik"
            };
            self.log("eos_plan_waiting", json!({"reason": "kein gueltiger EOS-Plan", "fallback": fallback}));
        } else {
            self.log("eos_plan_back", json!({}));
        }
        self.ctx.ports.market_automation.get().regenerate_forced();
    }

    /// MiSpeL-Jahreszähler fortschreiben (nur wenn ein MiSpeL-Modus gesetzt ist).
    fn update_mispel_tracker(&self, cfg: &Value) {
        let mode = mispel_mode(cfg);
        if mode != json!("none") {
            let victron = self.ctx.state.get(Slice::Victron);
            let now = self.now();
            let pv_kwp = crate::internal_planner::mispel_pv_kwp(cfg);
            let state = {
                let mut m = lock(&self.mispel);
                // S13-Planer P2: der Messpfad liefert `gridImportW`/`gridExportW`, kein `gridPower` (Node-Feldname, der hier nie
                // gesetzt ist; der Zähler blieb auf 0). `gridPower` gilt weiter zuerst, sonst Bezug − Einspeisung.
                let split = {
                    let (i, e) = (to_number(victron.get("gridImportW")), to_number(victron.get("gridExportW")));
                    (i.is_finite() || e.is_finite())
                        .then(|| json!(if i.is_finite() { i } else { 0.0 } - if e.is_finite() { e } else { 0.0 }))
                };
                let grid_power = victron.get("gridPower").filter(|v| !v.is_null()).cloned().or(split);
                let (feed, draw) = crate::internal_planner::mispel_interval_wh(grid_power.as_ref(), now, m.1);
                m.1 = Some(now);
                m.0.update(feed, draw, mispel_year(now, cfg), pv_kwp);
                m.0.clone()
            };
            let at = crate::jsv::iso(now as i64);
            self.with_opt(|o| {
                o.insert("mispel".into(), state.to_json(&mode, Some(&at)));
            });
        }
    }

    /// Node `onNewEosPlan(eosSolutionStamp())` aus der 60-s-Abfrage: eine neue Lösung des Kerns sofort übernehmen
    /// (der Lauf meldet sie über `on_solution`; lief da gerade ein Optimierer-Lauf, holt die Abfrage sie nach).
    pub async fn on_new_eos_plan(&self) {
        let cfg = self.cfg();
        let primary = cfg.pointer("/optimizer/primarySource").and_then(Value::as_str).unwrap_or("internal");
        if self.running.load(Ordering::SeqCst)
            || !truthy(cfg.pointer("/optimizer/enabled"))
            || primary == "internal"
            || !eos_proxy_enabled(&cfg)
        {
            return;
        }
        let doc = self.eos_call("GET", "/v1/energy-management/optimization/solution", None);
        let stamp = doc
            .body
            .filter(|_| (200..300).contains(&doc.status))
            .and_then(|b| b.get("generated_at").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string));
        let Some(stamp) = stamp else { return };
        let previous = {
            let mut p = lock(&self.plans);
            if p.applied_stamp.as_deref() == Some(stamp.as_str()) {
                return;
            }
            p.applied_stamp.replace(stamp.clone())
        };
        self.log("eos_new_plan_detected", json!({"generatedAt": stamp, "previous": previous}));
        self.run_optimization().await;
    }

    fn spawn_kick(&self, reason: &'static str) {
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(async move {
                me.trigger.kick(reason, &*me).await;
            });
        }
    }

    fn spawn_replan(&self, reason: &'static str) {
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(async move {
                me.request_replan(reason).await;
            });
        }
    }

    // ---------------------------------------------------------------- Takte

    /// Node `optimizer.start()` + server.js (Brücke und Start-Abgleich nach 15 s).
    pub fn start(&self) {
        let now = self.now();
        let cfg = self.cfg();
        let push_sec = [cfg.pointer("/optimizer/eosForecastPushIntervalSec"), cfg.pointer("/optimizer/eosEmsIntervalSec")]
            .into_iter()
            .map(to_number)
            .find(|x| x.is_finite() && *x != 0.0)
            .unwrap_or(3600.0);
        {
            let mut t = lock(&self.timers);
            t.bridge_every_ms = push_sec.clamp(300.0, 7200.0) * 1000.0;
            t.bridge_at = Some(now + BOOT_DELAY_MS + t.bridge_every_ms);
            t.boot = Some((1, now + BOOT_DELAY_MS));
            t.poll_at = Some(now + POLL_MS);
            t.fallback_at = Some(now + get_opt_interval(&cfg, now as i64));
        }
        self.trigger.start(self);
        self.wake.notify_one();
    }

    /// Node `close()`.
    pub fn stop(&self) {
        *lock(&self.timers) = Timers::default();
        self.trigger.stop(self);
    }

    /// Nächste Fälligkeit (eigene Takte und Auslöser).
    pub fn next_due(&self) -> Option<f64> {
        let t = lock(&self.timers);
        [t.bridge_at, t.boot.map(|b| b.1), t.poll_at, t.fallback_at, t.pending_push_at, self.trigger.next_due()]
            .into_iter()
            .flatten()
            .reduce(f64::min)
    }

    fn take_due(&self, now: f64) -> Vec<Job> {
        let mut t = lock(&self.timers);
        let mut jobs = Vec::new();
        if t.boot.is_some_and(|b| b.1 <= now) {
            jobs.push(Job::Boot(t.boot.map_or(1, |b| b.0)));
            t.boot = None;
        }
        if t.bridge_at.is_some_and(|x| x <= now) {
            jobs.push(Job::Bridge);
            t.bridge_at = Some(now + t.bridge_every_ms);
        }
        if t.pending_push_at.is_some_and(|x| x <= now) {
            jobs.push(Job::PendingPush);
            t.pending_push_at = None;
        }
        if t.poll_at.is_some_and(|x| x <= now) {
            jobs.push(Job::Poll);
            t.poll_at = Some(now + POLL_MS);
        }
        if t.fallback_at.is_some_and(|x| x <= now) {
            jobs.push(Job::Fallback);
            t.fallback_at = None;
        }
        jobs
    }

    /// Alles Fällige abarbeiten und abwarten (Tests: nach `FakeClock::advance`).
    pub async fn tick(&self) {
        let now = self.now();
        for job in self.take_due(now) {
            match job {
                Job::Boot(attempt) => {
                    if self.boot_attempt(attempt).await {
                        // Node `eosConfigSync.persist()`: die Konfig liegt im Prozess, nichts zu sichern.
                    } else if attempt < BOOT_MAX_ATTEMPTS {
                        lock(&self.timers).boot = Some((attempt + 1, self.now() + BOOT_RETRY_MS));
                    }
                }
                Job::Bridge => self.bridge_tick().await,
                Job::PendingPush => {
                    let cfg = self.cfg();
                    if truthy(cfg.pointer("/optimizer/enabled")) && eos_proxy_enabled(&cfg) {
                        self.push_forecast_if_new().await;
                    }
                }
                Job::Poll => {
                    let version = self.ctx.ports.forecast.get().version();
                    if Some(&json!(version)) != self.optimizer_state().get("lastForecastVersion") {
                        self.run_optimization().await;
                    } else {
                        self.on_new_eos_plan().await;
                    }
                }
                Job::Fallback => {
                    self.run_optimization().await;
                    let cfg = self.cfg();
                    lock(&self.timers).fallback_at = Some(self.now() + get_opt_interval(&cfg, self.ctx.clock.now_ms()));
                }
            }
        }
        for (id, at_ms, _) in self.trigger.timers() {
            if at_ms > self.now() {
                continue;
            }
            match self.trigger.fire(id, self) {
                Fired::Run { carried } => {
                    self.trigger.run_boundary(carried, self).await;
                }
                Fired::Kick(reason) => {
                    self.trigger.kick(&reason, self).await;
                }
                Fired::Nothing => {}
            }
        }
    }

    /// Takt-Schleife im Betrieb: schläft bis zur nächsten Fälligkeit (höchstens 60 s), dann [`Self::tick`].
    pub fn spawn_loop(self: &Arc<Self>) {
        let me = self.clone();
        let stop = self.ctx.shutdown.clone();
        tokio::spawn(async move {
            loop {
                let wait = me.next_due().map_or(POLL_MS, |d| (d - me.now()).clamp(0.0, POLL_MS)).min(HEATER_ENERGY_REFRESH_MS);
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(wait as u64)) => {}
                    () = me.wake.notified() => continue,
                    () = stop.wait() => return,
                }
                me.tick().await;
                me.refresh_heater_energy().await;
            }
        });
    }
}

/// Node `EV_SOC_KEY_RE = /(^|[^a-z])ev\d*-soc-factor$/`.
/// Node `cfg.optimizer?.mispel?.mode ?? 'none'`.
fn mispel_mode(cfg: &Value) -> Value {
    cfg.pointer("/optimizer/mispel/mode").filter(|v| !v.is_null()).cloned().unwrap_or(json!("none"))
}

/// Jahr für den MiSpeL-Zähler: Node `new Date().getFullYear()` rechnet in der Zeitzone des Prozesses, die
/// `services/system-timezone.js` über `optimizer.timezone` setzt (Fallback `Europe/Berlin`, wie [`crate::cost_model`]);
/// hier das Ortsjahr über [`crate::tz::local_date`] statt wie bisher in UTC.
fn mispel_year(now_ms: f64, cfg: &Value) -> i32 {
    let tz_v = cfg.pointer("/optimizer/timezone").filter(|v| truthy(Some(v)));
    let tz = tz_v.map_or_else(|| crate::tz::BERLIN.to_string(), |v| crate::jsv::to_js_string(Some(v)));
    crate::tz::local_date(now_ms as i64, &tz).get(..4).and_then(|y| y.parse().ok()).unwrap_or(1970)
}

/// Node `runOptimization` Schritt 14c: `{optimizer, runStartedAt, runFinishedAt, status, source, inputJson,
/// resultJson, series}` – stündliche Reihen über 48 h ab der vollen Stunde: Plan-Leistung (`battery_power_w`, aus dem
/// Gewinner-Plan, 0 ohne Slot) und die 1-h-Mittel von Bezugspreis, PV und Last.
pub fn build_run_record(
    source: &str,
    winning: &[Value],
    internal: &crate::internal_planner::InternalPlan,
    rules_count: &Value,
    now_ms: f64,
) -> Value {
    use crate::forecast_normalizer::{ValueKey, aggregate_to_1h};
    let pv = aggregate_to_1h(&internal.normalized.pv.slots, ValueKey::PowerW);
    let load = aggregate_to_1h(&internal.normalized.load.slots, ValueKey::PowerW);
    let price = aggregate_to_1h(&internal.price_slots, ValueKey::ImportCtKwh);
    let hour_start = (now_ms / 3_600_000.0).floor() * 3_600_000.0;
    let point = |key: &str, scope: &str, ts: f64, v: f64, unit: &str| {
        json!({"seriesKey": key, "scope": scope, "ts": crate::jsv::iso(ts as i64), "resolutionSeconds": 3600,
               "value": crate::jsv::num(v), "unit": unit})
    };
    let mut series = Vec::new();
    for h in 0..48 {
        let start = hour_start + f64::from(h) * 3_600_000.0;
        let end = start + 3_600_000.0;
        // S13-Planer P2: mittlere Leistung der Stunde (zeitgewichtet über alle überlappenden Slots), nicht der erste Slot —
        // sonst steht bei vier Viertelstunden (4000, 0, 0, 0 W) die ganze Stunde mit 4000 W in der Datenbank. Lücken zählen 0.
        // Abweichung von Node (nimmt den ersten Slot): S13-P2c.
        let w = winning.iter().fold(0.0, |acc, s| {
            let ts = to_number(s.get("ts"));
            let e = s.get("endTs").filter(|v| truthy(Some(v))).map_or(ts + 3_600_000.0, |v| to_number(Some(v)));
            let p = to_number(s.get("powerW"));
            let overlap = (e.min(end) - ts.max(start)).max(0.0);
            if p.is_finite() && overlap.is_finite() { acc + p * overlap / 3_600_000.0 } else { acc }
        });
        series.push(point("battery_power_w", "plan", start, w, "W"));
        if let Some(v) = price.iter().find(|p| p.ts == start).and_then(|p| p.import_ct_kwh) {
            series.push(point("price_import_ct_kwh", "input", start, v, "ct/kWh"));
        }
        if let Some(v) = pv.iter().find(|p| p.ts == start).and_then(|p| p.power_w) {
            series.push(point("pv_power_w", "input", start, v, "W"));
        }
        if let Some(v) = load.iter().find(|p| p.ts == start).and_then(|p| p.power_w) {
            series.push(point("load_power_w", "input", start, v, "W"));
        }
    }
    json!({
        "optimizer": source,
        "runStartedAt": crate::jsv::iso(now_ms as i64),
        "runFinishedAt": crate::jsv::iso(now_ms as i64),
        "status": "applied",
        "source": "dvhub_optimizer",
        "inputJson": {"confidence": crate::jsv::num(internal.confidence), "rulesCount": rules_count},
        "resultJson": {"slots": winning.iter().take(50).collect::<Vec<_>>()},
        "series": series,
    })
}

/// GENETIC rechnet nur, wenn es ausdrücklich gewählt ist: Betriebsart `optimizer.eosProxy.mode = "local-native"` (Node:
/// der reine Rust-Dienst `dvhub-optimize` = GENETIC als EOS). Alles andere = OHMRAKEL42 im Prozess.
pub fn genetic_selected(cfg: &Value) -> bool {
    cfg.pointer("/optimizer/eosProxy/mode").and_then(Value::as_str) == Some("local-native")
}

pub fn is_ev_soc_key(key: &str) -> bool {
    let Some(head) = key.strip_suffix("-soc-factor") else { return false };
    let digits = head.trim_end_matches(|c: char| c.is_ascii_digit());
    let Some(before) = digits.strip_suffix("ev") else { return false };
    before.chars().last().is_none_or(|c| !c.is_ascii_lowercase())
}

/// Node `resolveEosProxy(cfg).enabled` (Kern im Prozess: nur der Schalter).
pub fn eos_proxy_enabled(cfg: &Value) -> bool {
    cfg.pointer("/optimizer/eosProxy/enabled") == Some(&Value::Bool(true))
}

/// Node `normalizeForecast(r).price.slots.length` (gültige Zeit und Preis).
pub fn count_price_slots(fc: &Value) -> usize {
    at(Some(fc), &["price", "slots"]).and_then(Value::as_array).map_or(0, |a| {
        a.iter()
            .filter(|s| {
                crate::jsv::date_parse(s.get("start")).is_some()
                    && to_number(s.get("ctKwh")).is_finite()
                    && !s.get("ctKwh").is_none_or(Value::is_null)
            })
            .count()
    })
}

#[async_trait]
impl RunDeps for EosService {
    fn now(&self) -> f64 {
        EosService::now(self)
    }
    fn is_active(&self) -> bool {
        let cfg = self.cfg();
        eos_proxy_enabled(&cfg)
            && dvhub_triggers_eos_runs(&cfg)
            && at(Some(&self.optimizer_state()), &["eos", "supported"]) == Some(&Value::Bool(true))
    }
    fn interval_sec(&self) -> Value {
        json!(eos_interval_sec(&self.cfg()))
    }
    fn slot_sec(&self) -> Value {
        json!(eos_optimization_interval_sec(&self.cfg()))
    }
    fn horizon_hours(&self) -> Value {
        self.optimizer_state().get("eosControlHorizonH").cloned().unwrap_or(Value::Null)
    }
    fn control_info(&self) -> Result<Value, String> {
        Ok(self.optimizer_state().get("eosControl").cloned().unwrap_or(Value::Null))
    }
    async fn prepare_run(&self) -> Result<Value, String> {
        Ok(self.prepare().await)
    }
    async fn verify_before_run(&self) -> Result<Value, String> {
        if self.genetic_active() {
            // A-P09-27: GENETIC im Prozess wird vor jedem Lauf abgeglichen (Node: nur im Brücken-Takt); ohne vollständigen
            // Abgleich kein Lauf – sonst rechnete GENETIC mit Vorgaben der Fassade (z. B. ohne Netzlade-Sperre).
            let r = self.config_sync();
            if r.get("ok") != Some(&Value::Bool(true)) {
                let why = r.get("skipped").filter(|x| truthy(Some(x))).or_else(|| r.get("errors")).cloned().unwrap_or(Value::Null);
                return Ok(
                    json!({"ok": false, "applies": false, "error": format!("GENETIC: kein Lauf, Abgleich nicht vollständig ({why})")}),
                );
            }
            return Ok(json!({"ok": true, "applies": false}));
        }
        if !self.is_ohm() {
            return Ok(json!({"ok": true, "applies": false}));
        }
        let first = self.config_sync();
        if let Some(skipped) = first.get("skipped").filter(|s| truthy(Some(s))) {
            self.report_check("vor_lauf", &[json!({"field": "abgleich", "want": "abgeschlossen", "got": skipped})]);
            let why = crate::jsv::to_js_string(Some(skipped));
            return Ok(json!({"ok": false, "applies": true, "error": format!("OHMRAKEL42: kein Lauf, Abgleich nicht möglich ({why})")}));
        }
        let horizon = self.horizon_hours();
        let mut mismatches = self.sync.read_back(Some(&horizon));
        if !mismatches.is_empty() {
            self.sync.invalidate_sent_config();
            let again = self.config_sync();
            if !again.get("skipped").is_some_and(|s| truthy(Some(s))) {
                mismatches = self.sync.read_back(Some(&horizon));
            }
        }
        if !self.report_check("vor_lauf", &mismatches) {
            return Ok(
                json!({"ok": false, "applies": true, "error": format!("OHMRAKEL42: kein Lauf, Werte in EOS stimmen nicht: {}", mismatch_text(&mismatches))}),
            );
        }
        Ok(
            json!({"ok": true, "applies": true, "token": {"rev": self.sync.rev(), "expectation": self.sync.expectation(), "horizonHours": horizon}}),
        )
    }
    async fn collect_soc(&self) -> Result<Value, String> {
        Ok(self.soc_for_run())
    }
    /// Node `eosAdapter.triggerOptimization(body, runTimeoutMs)`: nach `timeout_ms` ohne Antwort
    /// `{ok:false, error:"EOS request timed out"}`. Der Kern läuft im Hintergrund zu Ende (nicht abbrechbar); seine Lösung
    /// ist dann nicht freigegeben (`not_verified`), und bis dahin startet kein zweiter Kern-Lauf (A-P09-20).
    async fn post_optimize(&self, body: Value, timeout_ms: f64) -> Result<Value, String> {
        let genetic = self.follow_choice();
        if self.kernel_busy.swap(true, Ordering::SeqCst) {
            return Ok(json!({"ok": false, "error": EOS_KERNEL_BUSY}));
        }
        let guard = BusyGuard(self.kernel_busy.clone());
        let (engine, gen_engine) = (self.engine.clone(), self.genetic.clone());
        let now = self.ctx.clock.now_ms();
        // Abbruchmarke für GENETIC: nach der Frist (Lauf gilt als gescheitert) legt der Kern sein Ergebnis nicht mehr ab.
        let abandoned = Arc::new(AtomicBool::new(false));
        let abandoned_job = abandoned.clone();
        // Eigener Thread mit niedriger Priorität, damit Regelung und Gerätelesen auf schwachen Geräten vorgehen.
        let job = crate::plan_thread::spawn(move || {
            let _guard = guard;
            if genetic {
                gen_engine.optimize_abandonable(body, now, &abandoned_job)
            } else {
                engine.handle("POST", "/v1/optimize", Some(body), now)
            }
        });
        let r = if timeout_ms.is_finite() {
            match tokio::time::timeout(Duration::from_secs_f64(timeout_ms.max(0.0) / 1000.0), job).await {
                Ok(j) => j?,
                Err(_) => {
                    abandoned.store(true, Ordering::SeqCst);
                    return Ok(json!({"ok": false, "error": EOS_RUN_TIMED_OUT}));
                }
            }
        } else {
            job.await?
        };
        if (200..300).contains(&r.status) {
            if !genetic {
                self.note_engine(None);
            }
            return Ok(json!({"ok": true, "data": r.body.unwrap_or(Value::Null)}));
        }
        let detail = r.body.as_ref().and_then(|b| b.get("detail")).and_then(Value::as_str).map(str::to_string);
        if !genetic && r.status == 501 && r.body.as_ref().and_then(|b| b.get("unsupported")) == Some(&Value::Bool(true)) {
            let why = self.engine.last_unsupported().or_else(|| detail.clone()).unwrap_or_default();
            self.note_engine(Some(&why));
        }
        let text = detail.clone().unwrap_or_else(|| r.body.as_ref().map(Value::to_string).unwrap_or_default());
        let text: String = text.chars().take(300).collect();
        let error =
            if text.is_empty() { format!("EOS returned HTTP {}", r.status) } else { format!("EOS returned HTTP {}: {text}", r.status) };
        Ok(json!({"ok": false, "error": error, "status": r.status, "detail": detail}))
    }
    async fn verify_after_run(&self, run: Value) -> Result<Value, String> {
        self.publish_ohm(json!({"approved": null}));
        let native = self.engine.handle("GET", NATIVE_PATH, None, self.ctx.clock.now_ms());
        let native = native.body.filter(|_| (200..300).contains(&native.status));
        let token = run.get("token").cloned().unwrap_or(Value::Null);
        let mut mismatches = self.sync.read_back(token.get("horizonHours"));
        if token.get("rev").and_then(Value::as_u64) != Some(self.sync.rev()) {
            mismatches.push(json!({"field": "abgleich", "want": "während des Laufs unverändert", "got": "geändert"}));
        }
        let expectation = token.get("expectation").and_then(Value::as_array).cloned().unwrap_or_default();
        let check = verify_ohm_solution(
            native.as_ref(),
            &SolutionCheck {
                expectation: &expectation,
                soc: run.get("soc"),
                started_at: to_number(run.get("startedAt")),
                done_at: to_number(run.get("doneAt")),
                slack_ms: OHM_VERIFY_SLACK_MS,
            },
        );
        mismatches.extend(check.get("mismatches").and_then(Value::as_array).cloned().unwrap_or_default());
        if !self.report_check("nach_lauf", &mismatches) {
            return Ok(json!({"ok": false, "error": format!("OHMRAKEL42: Plan nicht übernommen: {}", mismatch_text(&mismatches))}));
        }
        let approved = check.get("approved").cloned().unwrap_or(Value::Null);
        self.publish_ohm(json!({"approved": approved, "rejected": null}));
        self.log(
            "eos_ohm_plan_verified",
            json!({"solutionId": approved.get("solutionId"), "firstSlotFraction": approved.get("firstSlotFraction"),
                   "directMarketing": approved.get("directMarketing"), "warnings": approved.get("warnings")}),
        );
        Ok(json!({"ok": true}))
    }
    async fn on_solution(&self) -> Result<(), String> {
        // Node: Monitor meldet die Lösung → `onNewEosPlan` → `runOptimization`; im Prozess direkt.
        self.run_optimization().await;
        Ok(())
    }
    fn recover(&self, reason: &str) {
        if let Some(me) = self.me.upgrade() {
            let reason = reason.to_string();
            tokio::spawn(async move {
                me.recover_state(&reason).await;
            });
        }
    }
    fn publish(&self, patch: Map<String, Value>) {
        self.with_opt(|o| {
            let mut cur = o.get("eosRun").and_then(Value::as_object).cloned().unwrap_or_default();
            cur.extend(patch);
            o.insert("eosRun".into(), Value::Object(cur));
        });
    }
    fn log(&self, kind: &str, data: Value) {
        EosService::log(self, kind, data);
    }
    fn timer_set(&self, _id: u64, _ms: f64) {
        self.wake.notify_one();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ev_schluessel_wie_node() {
        for (k, ev) in [
            ("ev1-soc-factor", true),
            ("ev-soc-factor", true),
            ("my_ev2-soc-factor", true),
            ("battery1-soc-factor", false),
            ("prev1-soc-factor", false),
            ("ev1-soc", false),
        ] {
            assert_eq!(is_ev_soc_key(k), ev, "{k}");
        }
    }

    #[test]
    fn plan_behalten_nur_offene_slots() {
        let last = StoredPlan {
            schedule: vec![json!({"ts": 0, "endTs": 900_000}), json!({"ts": 900_000, "endTs": 1_800_000})],
            grid_setpoints: vec![json!({"ts": 0, "endTs": 900_000}), json!({"ts": 900_000})],
            at: 0.0,
            ohm_verified: true,
        };
        let k = keep_last_eos_plan(Some(&last), 1_000_000.0, 3_600_000.0).unwrap();
        assert_eq!(k.schedule.len(), 1);
        assert!(k.grid_setpoints.is_empty(), "ts ohne endTs zählt mit ts");
        assert!(keep_last_eos_plan(Some(&last), 1_000_000.0, 999_999.0).is_none());
        assert!(keep_last_eos_plan(Some(&last), 1_900_000.0, 3_600_000.0).is_none());
    }

    #[test]
    fn rueckfall_takt_morgens_kuerzer() {
        // 09.12.2026 06:07 Berlin
        assert_eq!(get_opt_interval(&json!({}), 1_796_792_833_000), 300_000.0);
        // 12:07 Berlin
        assert_eq!(get_opt_interval(&json!({}), 1_796_792_833_000 + 6 * 3_600_000), 900_000.0);
        assert_eq!(get_opt_interval(&json!({"optimizer": {"intervalMs": 60_000}}), 1_796_792_833_000 + 6 * 3_600_000), 60_000.0);
    }
}
