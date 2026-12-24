//! Laufzeit von `dvhub-store` – Node `server.js` (createTelemetryStoreIfEnabled, telemetrySafeWrite, liveTelemetryBuffer,
//! controlEventBuffer, Datenstufen/Platz-Wache/Log-Aufbewahrung/Backup-Planer) @84694cce.
//!
//! Ein Dienst in [`Phase::Store`]: öffnet die Datenbank (mit Wiederholung), Schema + Migrationen, setzt den Port
//! `TelemetrySink` und startet die Zeitgeber wie Node:
//! * Live-Tabellen alle 10 min neu prüfen; Puffer alle 1 s anstoßen (schreibt nach `telemetry.writeBatchSec`).
//! * Datenstufen alle 5 min (erste nach 2 min), Platz-Wache alle 30 min (erste nach 5 min, Kompressions-Prüfung nach
//!   dem Timescale-Tuning), Log-Aufbewahrung 15 min nach dem Start und täglich 03:40 (Europe/Berlin), Backup-Planer
//!   jede Minute.
//!
//! Beim Herunterfahren ([`StopStage::Drain`]) leert der Dienst beide Puffer.

use crate::buffers::{BatchWriter, ControlEventBuffer, EventWriter, TelemetryWriteBuffer, WriteBufferCfg, telemetry_batch_ms};
use crate::db_backup::{PgRuntime, SysRunner};
use crate::db_backup_scheduler::{DbBackupScheduler, local_parts};
use crate::db_client::{DB_CONNECT_RETRY_DELAYS_MS, DbConfig, PgDb, connect_with_retry};
use crate::db_tuning::{db_budget_mb, db_pool_max, tune_timescale};
use crate::live_minutes::BrotliQ6;
use crate::log_retention::LogRetention;
use crate::rows::SampleRow;
use crate::sql::{Pool, iso};
use crate::storage_guard::{GuardHooks, StorageGuard};
use crate::storage_mounts::{SysStatfs, read_pg_data_directory};
use crate::storage_profile::startup_profile;
use crate::telemetry_store_pg::{AuditWrite, ControlEventRow, Store, WriteOpts, ensure_pg_schema, run_pending_migrations};
use crate::telemetry_tiers::TelemetryTiers;
use async_trait::async_trait;
use dvhub_core::ports::{ControlEvent, TelemetrySink};
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_core::state::SliceWriter;
use dvhub_core::{Ctx, Severity, Slice};
use dvhub_types::telemetry::LiveSample;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Node `DATA_DIR || '/var/lib/dvhub'` (Umgebung `DV_DATA_DIR`).
pub fn data_dir() -> PathBuf {
    std::env::var("DV_DATA_DIR").ok().filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/dvhub"))
}

pub fn is_container() -> bool {
    std::env::var("DVHUB_RUNTIME").ok().as_deref() == Some("container")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Gesamtspeicher (Linux `/proc/meminfo`), sonst unbekannt.
fn total_mem_bytes() -> Option<u64> {
    let t = std::fs::read_to_string("/proc/meminfo").ok()?;
    let l = t.lines().find(|l| l.starts_with("MemTotal:"))?;
    l.split_whitespace().nth(1)?.parse::<u64>().ok().map(|kb| kb * 1024)
}

/// Pool aus der Konfig (Node `createPool`): `telemetry.enabled` aus → `None`. Verbindet erst bei Bedarf.
pub fn open_db(effective: &Value) -> Option<Arc<PgDb>> {
    if effective.pointer("/telemetry/enabled") != Some(&json!(true)) {
        return None;
    }
    let cfg = DbConfig::from_config(effective);
    let budget = db_budget_mb(std::env::var("DVHUB_DB_MEM_LIMIT").ok().as_deref(), total_mem_bytes());
    let max = cfg.pool_max.unwrap_or_else(|| db_pool_max(budget));
    PgDb::new(cfg, max).ok().map(|db| {
        db.with_idle_close(crate::db_client::idle_close_for_budget(budget)).with_heavy_gate(crate::db_client::heavy_gate_for_budget(budget))
    })
}

/// Node `shouldAlarmTelemetryDown({throttleMs = 300000})`.
pub const TELEMETRY_DOWN_THROTTLE_MS: i64 = 300_000;

/// Gemeinsamer Zustand von Dienst und Routen.
pub struct StoreRuntime {
    pub db: Option<Arc<PgDb>>,
    pub store: OnceLock<Arc<Store>>,
    pub tiers: OnceLock<Arc<TelemetryTiers>>,
    pub guard: OnceLock<Arc<StorageGuard>>,
    pub log_retention: OnceLock<Arc<LogRetention>>,
    pub backup: OnceLock<Arc<DbBackupScheduler>>,
    /// Offene Download-Scheine (`/api/db/backup/ticket`).
    pub tickets: crate::db_routes::BackupTickets,
    buffer: OnceLock<Arc<TelemetryWriteBuffer>>,
    events: OnceLock<Arc<ControlEventBuffer>>,
    /// Node `state.timescaleTuning`.
    pub tuning: Mutex<Option<Value>>,
    telemetry: OnceLock<SliceWriter>,
    storage: OnceLock<SliceWriter>,
    last_down_alarm: AtomicI64,
    stopping: AtomicBool,
    /// Einrichtung beendet (Erfolg, Fehler oder abgeschaltet) – Node `telemetryReady`.
    init_done: tokio::sync::watch::Sender<bool>,
}

static SHARED: OnceLock<Arc<StoreRuntime>> = OnceLock::new();

/// Die eine Laufzeit des Prozesses (Routen und Dienst teilen sie).
pub fn shared(ctx: &Ctx) -> Arc<StoreRuntime> {
    SHARED.get_or_init(|| StoreRuntime::new(open_db(&ctx.config.effective()))).clone()
}

impl StoreRuntime {
    pub fn new(db: Option<Arc<PgDb>>) -> Arc<Self> {
        Arc::new(Self {
            db,
            store: OnceLock::new(),
            tiers: OnceLock::new(),
            guard: OnceLock::new(),
            log_retention: OnceLock::new(),
            backup: OnceLock::new(),
            tickets: crate::db_routes::BackupTickets::default(),
            buffer: OnceLock::new(),
            events: OnceLock::new(),
            tuning: Mutex::new(None),
            telemetry: OnceLock::new(),
            storage: OnceLock::new(),
            last_down_alarm: AtomicI64::new(0),
            stopping: AtomicBool::new(false),
            init_done: tokio::sync::watch::channel(false).0,
        })
    }

    /// Node `telemetryReady` abgeschlossen (mit oder ohne Speicher).
    pub fn mark_init_done(&self) {
        self.init_done.send_replace(true);
    }

    /// Bis zur abgeschlossenen Einrichtung warten (höchstens `max`); danach steht fest, ob es einen Speicher gibt.
    pub async fn wait_init(&self, max: Duration) {
        if self.store.get().is_some() {
            return;
        }
        let mut rx = self.init_done.subscribe();
        let _ = tokio::time::timeout(max, rx.wait_for(|d| *d)).await;
    }

    fn tel(&self, f: impl FnOnce(&mut Value)) {
        if let Some(w) = self.telemetry.get() {
            w.update(f);
        }
    }

    /// Scheibe `storage` (Node Runtime-Schnappschuss `storage`).
    pub fn publish_storage(&self) {
        let (Some(w), Some(g)) = (self.storage.get(), self.guard.get()) else { return };
        let tuning = self.tuning.lock().unwrap_or_else(|p| p.into_inner()).clone();
        w.set(json!({"status": g.status(), "compression": g.compression_status(), "timescaleTuning": tuning}));
    }

    /// Node `alarmTelemetryDownIfNeeded` (höchstens alle 5 min, wieder scharf nach Erfolg).
    fn alarm_down(&self, ctx: &Ctx, context: &str) {
        if ctx.config.effective().pointer("/telemetry/enabled") != Some(&json!(true)) {
            return;
        }
        // Node `shouldAlarmTelemetryDown`: nur ungesund (kein Store oder `ok !== true`), gedrosselt auf 5 min.
        let healthy = self.store.get().is_some() && ctx.state.get(Slice::Telemetry).get("ok") == Some(&json!(true));
        let now = now_ms();
        if healthy || now - self.last_down_alarm.load(Ordering::SeqCst) < TELEMETRY_DOWN_THROTTLE_MS {
            return;
        }
        self.last_down_alarm.store(now, Ordering::SeqCst);
        let st = ctx.state.get(Slice::Telemetry);
        ctx.events.push(
            "telemetry_store_down",
            json!({"context": context, "storePresent": self.store.get().is_some(), "lastError": st.get("lastError").cloned().unwrap_or(Value::Null)}),
            Severity::Critical,
        );
    }

    /// Node `tuneDatabase(dbConfig, storageProfile)` (server.js:858): WAL-Grenzen und Speicherprofil per `ALTER SYSTEM` über
    /// den Admin-Zugang des separaten Datenbank-Containers. Ohne Admin-Zugang (nativ: `pg-write-tuning.sh`) oder mit
    /// `selfTune: false` passiert nichts. Blockiert den Start nie.
    async fn tune_database(&self, ctx: &Ctx, profile: Option<crate::storage_profile::StorageProfile>) {
        let cfg = ctx.config.effective();
        let (user, pw) = (std::env::var("DVHUB_DB_ADMIN_USER").ok(), std::env::var("DVHUB_DB_ADMIN_PASSWORD").ok());
        let (Some(user), Some(pw)) = (user.filter(|s| !s.is_empty()), pw.filter(|s| !s.is_empty())) else { return };
        if cfg.pointer("/telemetry/database/selfTune") == Some(&json!(false)) {
            return;
        }
        let dbc = DbConfig { user, password: pw, name: "postgres".into(), pool_max: Some(1), ..DbConfig::from_config(&cfg) };
        let Ok(admin) = PgDb::new(dbc, 1) else { return };
        let budget = db_budget_mb(std::env::var("DVHUB_DB_MEM_LIMIT").ok().as_deref(), total_mem_bytes());
        let owner = crate::db_tuning::FileWalOwner::in_dir(&data_dir());
        let r = crate::db_tuning::apply_db_tuning(admin.as_ref(), budget, true, profile.as_ref(), Some(&owner)).await;
        admin.close();
        match r {
            Ok(mut v) => {
                v["budgetMb"] = json!(budget);
                v["storageProfile"] = json!(profile.as_ref().map(|p| p.name.clone()));
                v["at"] = json!(iso(now_ms()));
                let any = |k: &str| v.get(k).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                if any("changed") || any("pendingRestart") {
                    ctx.events.push("db_tuning", v, Severity::Info);
                }
            }
            Err(e) => ctx.events.push("db_tuning_error", json!({"error": e.message}), Severity::Warn),
        }
    }

    /// Node `telemetrySafeWrite` nach Erfolg/Fehler.
    fn wrote(&self, ok: Result<(), String>, ctx: &Ctx) {
        match ok {
            Ok(()) => {
                let enabled = ctx.config.effective().pointer("/telemetry/enabled") == Some(&json!(true));
                self.tel(|t| {
                    t["enabled"] = json!(enabled);
                    t["ok"] = json!(true);
                    t["lastWriteAt"] = json!(iso(now_ms()));
                });
                self.last_down_alarm.store(0, Ordering::SeqCst);
            }
            Err(e) => {
                self.tel(|t| {
                    t["ok"] = json!(false);
                    t["lastError"] = json!(e);
                });
                ctx.events.push("telemetry_store_error", json!({"error": e}), Severity::Error);
                self.alarm_down(ctx, "write_failed");
            }
        }
    }
}

/// Schreibziel des Messwert-Puffers (Node `writeTelemetryBatch`).
struct BufWriter {
    rt: Arc<StoreRuntime>,
    ctx: Ctx,
}

#[async_trait]
impl BatchWriter for BufWriter {
    async fn write(&self, rows: &[SampleRow], opts: Option<&mut WriteOpts>) -> bool {
        let Some(store) = self.rt.store.get() else {
            self.rt.alarm_down(&self.ctx, "store_absent");
            return false;
        };
        match store.write_samples(rows, opts).await {
            Ok(_) => {
                self.rt.wrote(Ok(()), &self.ctx);
                true
            }
            Err(e) => {
                let retry = e.retryable();
                self.rt.wrote(Err(e.message), &self.ctx);
                !retry
            }
        }
    }
}

#[async_trait]
impl EventWriter for BufWriter {
    async fn write_events(&self, events: Vec<ControlEventRow>) {
        let Some(store) = self.rt.store.get() else { return };
        let r = store.write_control_events(&events).await.map(|_| ()).map_err(|e| e.message);
        self.rt.wrote(r, &self.ctx);
    }
}

/// Port `TelemetrySink` (`dvhub-read`/`dvhub-kern` → `dvhub-store`).
pub struct StoreSink {
    rt: Arc<StoreRuntime>,
    ctx: Ctx,
}

/// Port `SchedulePersist` (`dvhub-kern` → `dvhub-store`): Schnappschuss der Hand-Regeln und Standardwerte nach jedem Speichern, das
/// etwas geändert hat (Node `persistConfig` → `telemetrySafeWrite(() => telemetryStore.writeScheduleSnapshot({…}))`,
/// server.js:837). Fehler nur ins Protokoll.
pub struct StoreSchedulePersist {
    store: Arc<Store>,
    ctx: Ctx,
}

impl StoreSchedulePersist {
    pub fn new(store: Arc<Store>, ctx: Ctx) -> Self {
        Self { store, ctx }
    }
}

impl dvhub_core::ports::SchedulePersist for StoreSchedulePersist {
    fn persist(&self, source: &str, rules: &[Value], schedule_config: &Value) {
        let (store, ctx) = (self.store.clone(), self.ctx.clone());
        let (source, rules) = (source.to_string(), Value::Array(rules.to_vec()));
        // Node `Number`-Werte wie sie im Zustand stehen; keine Zahl → NULL.
        let num = |k: &str| schedule_config.get(k).and_then(Value::as_f64);
        let (grid, charge) = (num("defaultGridSetpointW"), num("defaultChargeCurrentA"));
        let ts = ctx.clock.now_ms();
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            if let Err(e) = store.write_schedule_snapshot(ts, &rules, grid, charge, Some(&source)).await {
                ctx.events.push("telemetry_store_error", json!({"error": e.to_string()}), Severity::Warn);
            }
        });
    }
}

/// Live-Probe → Zeile (Node `buildLiveTelemetrySamples`: scope live, quality raw; Auflösung setzt der Puffer).
pub fn live_row(s: &LiveSample) -> SampleRow {
    SampleRow {
        series_key: s.series.clone(),
        scope: Some("live".into()),
        source: Some(s.source.node_name().to_string()),
        quality: Some("raw".into()),
        ts_ms: s.ts_ms,
        resolution_seconds: None,
        value: s.value,
        value_text: None,
        unit: s.unit.clone(),
        // Node `meta: liveSnapshotStale(...) ? {stale: true} : null`
        meta: s.stale.then(|| serde_json::json!({"stale": true})),
    }
}

impl TelemetrySink for StoreSink {
    fn push(&self, samples: &[LiveSample]) {
        let Some(b) = self.rt.buffer.get() else { return };
        b.capture(crate::buffers::Snapshot { rows: samples.iter().map(live_row).collect(), resolution_seconds: None });
        b.flush(false);
    }

    fn push_polled(&self, samples: &[LiveSample], resolution_seconds: f64) {
        let Some(b) = self.rt.buffer.get() else { return };
        b.capture(crate::buffers::Snapshot { rows: samples.iter().map(live_row).collect(), resolution_seconds: Some(resolution_seconds) });
        b.flush(false);
    }

    fn push_event(&self, ev: ControlEvent) {
        let row = ControlEventRow::from(ev);
        if let Some(b) = self.rt.events.get()
            && b.add(row.clone(), true)
        {
            return;
        }
        let (rt, ctx) = (self.rt.clone(), self.ctx.clone());
        tokio::spawn(async move {
            let Some(store) = rt.store.get() else {
                rt.alarm_down(&ctx, "store_absent");
                return;
            };
            let r = store.write_control_event(&row).await.map(|_| ()).map_err(|e| e.message);
            rt.wrote(r, &ctx);
        });
    }

    /// Node `ctx.enqueueTelemetry(rows)` → `liveTelemetryBuffer.enqueue(rows)` (MQTT-Kacheln, TeslaMate). Der Puffer
    /// steht vor dem Einsetzen dieses Ports (`init`), Node `store.writeSamples` ohne Puffer kommt hier nicht vor.
    /// Zeilen ohne lesbares `ts` fallen weg (`SampleRow::from_json`).
    fn enqueue_rows(&self, rows: Vec<Value>) {
        if let Some(b) = self.rt.buffer.get() {
            b.enqueue(rows.iter().filter_map(SampleRow::from_json).collect());
        }
    }
}

/// Telemetrie-Port für die Zeit, in der die Datenbank eingerichtet wird (V-DB P2, Node `pendingGridShareEvents`,
/// server.js:1641–1656): Steuerereignisse (z. B. Sperrwechsel des Netzstromzählers) werden bis zu 20 vorgemerkt und nach
/// der Einrichtung nachgetragen. Scheitert die Einrichtung, bleibt dieser Port eingesetzt und löst bei jedem weiteren
/// Ereignis den gedrosselten kritischen Alarm `telemetry_store_down` aus (Node `telemetrySafeWrite` ohne Store).
struct EarlySink {
    rt: Arc<StoreRuntime>,
    ctx: Ctx,
    pending: Mutex<Vec<ControlEvent>>,
    failed: AtomicBool,
}

const EARLY_EVENTS_MAX: usize = 20;

impl EarlySink {
    fn take(&self) -> Vec<ControlEvent> {
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

impl TelemetrySink for EarlySink {
    fn push(&self, _samples: &[LiveSample]) {}

    fn push_event(&self, ev: ControlEvent) {
        if self.failed.load(Ordering::SeqCst) {
            self.rt.alarm_down(&self.ctx, "store_absent");
            return;
        }
        let mut p = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if p.len() < EARLY_EVENTS_MAX {
            p.push(ev);
        }
    }
}

/// Haken der Platz-Wache (Node `createStorageGuard({...})` in `server.js`).
struct Hooks {
    rt: Arc<StoreRuntime>,
    ctx: Ctx,
    pg_dir: Mutex<(i64, Option<PathBuf>)>,
}

fn sev(level: &str) -> Severity {
    match level {
        "warn" => Severity::Warn,
        "error" => Severity::Error,
        "critical" => Severity::Critical,
        "debug" => Severity::Debug,
        _ => Severity::Info,
    }
}

#[async_trait]
impl GuardHooks for Hooks {
    fn db(&self) -> Option<Arc<dyn Pool>> {
        self.rt.store.get().and_then(|_| self.rt.db.clone().map(|d| d as Arc<dyn Pool>))
    }
    fn data_dir(&self) -> Option<PathBuf> {
        Some(data_dir())
    }
    fn now(&self) -> i64 {
        now_ms()
    }
    fn log(&self, event: &str, data: Value, level: &str) {
        self.ctx.events.push(event, data, sev(level));
    }
    fn set_warning(&self, id: &str, msg: Option<String>, severity: &str) {
        match msg {
            Some(m) => self.ctx.state.warn(id, &m, severity == "error"),
            None => self.ctx.state.clear_warning(id),
        }
    }
    fn tuning(&self) -> Option<Value> {
        self.rt.tuning.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    fn is_container(&self) -> bool {
        is_container()
    }
    async fn pg_data_dir(&self) -> Option<PathBuf> {
        {
            let g = self.pg_dir.lock().unwrap_or_else(|p| p.into_inner());
            if now_ms() - g.0 < 3_600_000 {
                return g.1.clone();
            }
        }
        let db = self.ctx.config.effective().pointer("/telemetry/database").cloned().unwrap_or(Value::Null);
        let host = db.get("host").and_then(Value::as_str).unwrap_or("");
        let local = host.is_empty() || ["localhost", "127.0.0.1", "::1"].contains(&host) || host.starts_with('/');
        let port = db.get("port").and_then(|p| p.as_u64().or_else(|| p.as_str()?.parse().ok())).unwrap_or(5432) as u16;
        let name = db.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("dvhub").to_string();
        let dir = if local { read_pg_data_directory(port, &name, host).await } else { None };
        *self.pg_dir.lock().unwrap_or_else(|p| p.into_inner()) = (now_ms(), dir.clone());
        dir
    }
    async fn on_profile_change(&self, profile: Value, _info: Value) -> Result<(), String> {
        if let Some(db) = self.rt.db.clone() {
            let p = crate::storage_profile::profile(profile.get("name").and_then(Value::as_str).unwrap_or(""));
            match tune_timescale(db.as_ref(), p.as_ref()).await {
                Ok(r) => {
                    let mut v = r.clone();
                    v["at"] = json!(iso(now_ms()));
                    *self.rt.tuning.lock().unwrap_or_else(|p| p.into_inner()) = Some(v);
                    self.ctx.events.push("timescale_tuning", r, Severity::Info);
                }
                Err(e) => {
                    *self.rt.tuning.lock().unwrap_or_else(|p| p.into_inner()) = Some(json!({"error": e.message, "at": iso(now_ms())}));
                    self.ctx.events.push("timescale_tuning_error", json!({"error": e.message}), Severity::Warn);
                }
            }
            self.rt.tune_database(&self.ctx, p).await;
        }
        Ok(())
    }
    fn has_profile_change(&self) -> bool {
        true
    }
    fn on_stage_change(&self, level: &str, _prev: Option<&str>, _out: &Value) {
        if (level == "wenig" || level == "kritisch")
            && let Some(lr) = self.rt.log_retention.get().cloned()
        {
            let ctx = self.ctx.clone();
            tokio::spawn(async move {
                let r = lr.run_once().await;
                if let Some(e) = r.get("error") {
                    ctx.events.push("log_retention_error", json!({"error": e}), Severity::Info);
                }
            });
        }
    }
    fn notify(&self, msg: Value) {
        let n = dvhub_core::ports::Notification {
            trigger: msg.get("event").and_then(Value::as_str).unwrap_or("storage_level").into(),
            title: msg.get("title").and_then(Value::as_str).unwrap_or_default().into(),
            message: msg.get("body").and_then(Value::as_str).unwrap_or_default().into(),
            severity: if msg.get("level").and_then(Value::as_str) == Some("critical") { Severity::Critical } else { Severity::Warn },
            detail: msg,
        };
        let notifier = self.ctx.notify.clone();
        tokio::spawn(async move { notifier.notify(n).await });
    }
    async fn aggregate_range(&self, from_ms: i64, to_ms: i64) -> Option<Result<(), String>> {
        let t = self.rt.tiers.get()?;
        Some(t.aggregate_range(from_ms, to_ms).await.map(|_| ()).map_err(|e| e.message))
    }
    fn raw_consumers_ready(&self) -> bool {
        // Node: coverageBackfill/pvAcBackfill/storageEfficiencyDaily fertig – `dvhub-history` über den Port `history_hooks`.
        self.ctx.ports.history_hooks.get().raw_consumers_ready()
    }
}

/// Der Dienst.
pub struct StoreService {
    rt: Arc<StoreRuntime>,
}

impl StoreService {
    pub fn new(rt: Arc<StoreRuntime>) -> Arc<Self> {
        Arc::new(Self { rt })
    }
}

fn every(ctx: &Ctx, first: Duration, period: Duration, f: impl Fn() + Send + Sync + 'static) {
    let sd = ctx.shutdown.clone();
    tokio::spawn(async move {
        tokio::select! { _ = tokio::time::sleep(first) => {}, _ = sd.wait() => return }
        loop {
            f();
            tokio::select! { _ = tokio::time::sleep(period) => {}, _ = sd.wait() => return }
        }
    });
}

/// Node `pushLog` → `writeAuditEntry` (server.js:1456–1467): jedes Ereignis außer `control_write` wird mit Inhalt,
/// Schweregrad und Absender in `audit_log` gespiegelt (V-DB P1). `control_write` steht vollständig in `control_events`.
pub(crate) fn audit_row(e: &dvhub_core::events::LogEntry) -> Option<(String, Value, [Option<String>; 3], String)> {
    if e.event == "control_write" {
        return None;
    }
    let a = e.actor.clone().unwrap_or_default();
    let sev = serde_json::to_value(e.severity).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "info".into());
    Some((e.event.clone(), e.details.clone(), [a.ip, a.ua, a.session], sev))
}

/// Dauerhafter Abonnent des Ereignisprotokolls für `audit_log`. Schreibt nacheinander; die Warteschlange ist der
/// Rundruf-Puffer des Ereignisprotokolls (fest begrenzt), bei Rückstand gehen die ältesten Meldungen verloren statt
/// Speicher zu füllen.
fn spawn_audit_mirror(ctx: &Ctx, store: Arc<Store>) {
    let mut rx = ctx.events.subscribe();
    let sd = ctx.shutdown.clone();
    tokio::spawn(async move {
        loop {
            let e = tokio::select! {
                r = rx.recv() => match r {
                    Ok(e) => e,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("[audit] {n} Meldungen übersprungen (Datenbank zu langsam)");
                        continue;
                    }
                    Err(_) => return,
                },
                _ = sd.wait() => return,
            };
            let Some((ev, payload, actor, sev)) = audit_row(&e) else { continue };
            let actor = [actor[0].as_deref(), actor[1].as_deref(), actor[2].as_deref()];
            // Keine freie Verbindung (lange Abfragen auf kleinen Geräten): warten statt verwerfen. Die Anweisung lief dann
            // noch nicht, doppelte Zeilen gibt es also nicht. Andere Fehler meldet und verwirft der Schreiber wie bisher.
            // Immer mit dem Zeitpunkt der Meldung: Auch wer nur hinter einer wartenden in der Schlange stand, wird spät
            // geschrieben, die Datenbankzeit wäre dann falsch.
            let mut wait_s = 0;
            loop {
                if store.write_audit_entry_at(Some(e.ts_ms), &ev, &payload, actor, Some(&sev)).await != AuditWrite::NoConnection {
                    break;
                }
                if wait_s == 0 {
                    tracing::warn!("[audit] keine freie Datenbankverbindung, die Meldungen warten");
                }
                wait_s = (wait_s * 2).clamp(1, 30);
                tokio::select! { _ = tokio::time::sleep(Duration::from_secs(wait_s)) => {}, _ = sd.wait() => return }
            }
        }
    });
}

/// Migration 014 (TimescaleDB) läuft nur bei ausdrücklichem `true` (Node `telemetry-store-pg.js:676`, D-09); fehlt der
/// Schalter, wird eine bestehende gewöhnliche Tabelle nicht ungefragt umgebaut (V-DB P1).
pub(crate) fn timescale_enabled(cfg: &Value) -> bool {
    cfg.pointer("/telemetry/database/timescaledb") == Some(&json!(true))
}

impl StoreRuntime {
    /// Node `createTelemetryStoreIfEnabled` + Anschluss der Zeitgeber. Läuft im Hintergrund.
    async fn init(self: Arc<Self>, ctx: Ctx) {
        let cfg = ctx.config.effective();
        let Some(db) = self.db.clone() else {
            self.tel(|t| {
                t["enabled"] = json!(true);
                t["ok"] = json!(false);
                t["lastError"] = json!("Datenbank-Konfiguration ungültig");
            });
            return;
        };
        let dbc = DbConfig::from_config(&cfg);
        if is_container() {
            self.upgrade_timescale_extension(&ctx, &dbc).await;
        }
        // Reste einer unterbrochenen Wiederherstellung (Strom weg): zurückbenennen bzw. aufräumen (nur mit Admin-Zugang).
        let dbj = cfg.pointer("/telemetry/database").cloned().unwrap_or(Value::Null);
        let cleanup = || async {
            let r = crate::db_backup::cleanup_restore_leftovers(&dbj, &PgRuntime::from_process(), &SysRunner).await;
            if r["restored"].is_string() || r["dropped"].as_array().is_some_and(|a| !a.is_empty()) {
                ctx.events.push("db_restore_leftovers_cleaned", r.clone(), Severity::Warn);
            }
            r["kept"].clone()
        };
        cleanup().await;
        let ev = ctx.events.clone();
        let res: Result<Value, String> = async {
            let attempts = connect_with_retry(
                db.as_ref(),
                &DB_CONNECT_RETRY_DELAYS_MS,
                |ms| tokio::time::sleep(Duration::from_millis(ms)),
                |attempt, error: &str, next| {
                    ev.push("telemetry_store_connect_retry", json!({"attempt": attempt, "error": error, "nextInMs": next}), Severity::Warn)
                },
            )
            .await
            .map_err(|e| e.message)?;
            if attempts > 1 {
                ev.push("telemetry_store_connected", json!({"attempts": attempts}), Severity::Info);
            }
            // Noch einmal jetzt, wo die Datenbank sicher antwortet – und VOR dem Schema: eine leere Hauptdatenbank neben einer
            // beiseite gelegten muss als leer erkennbar sein.
            let kept = cleanup().await;
            match crate::db_backup::leftover_warning(&kept) {
                Some(m) => ctx.state.warn("db_restore_leftovers", &m, false),
                None => ctx.state.clear_warning("db_restore_leftovers"),
            }
            ensure_pg_schema(db.as_ref()).await.map_err(|e| e.message)?;
            let timescale = timescale_enabled(&cfg);
            run_pending_migrations(db.as_ref(), timescale).await.map_err(|e| e.message)
        }
        .await;
        let m = match res {
            Ok(m) => m,
            Err(e) => {
                self.tel(|t| {
                    t["enabled"] = json!(true);
                    t["ok"] = json!(false);
                    t["lastError"] = json!(e);
                });
                ctx.events.push("telemetry_store_init_error", json!({"error": e}), Severity::Info);
                return;
            }
        };
        let failed = m["failed"].as_array().cloned().unwrap_or_default();
        let missing = m["missing"].as_array().cloned().unwrap_or_default();
        let mig = json!({"failed": failed, "missing": missing, "applied": m["applied"].as_array().map_or(0, Vec::len), "ok": failed.is_empty() && missing.is_empty()});
        if mig["ok"] != json!(true) {
            ctx.events.push(
                "telemetry_migrations_incomplete",
                json!({"failed": failed.iter().map(|x| x.get("file").cloned().unwrap_or(Value::Null)).collect::<Vec<_>>(), "missing": missing}),
                Severity::Warn,
            );
        }
        let raw_days = cfg.pointer("/telemetry/rawRetentionDays").and_then(Value::as_f64).filter(|d| *d > 0.0).unwrap_or(45.0);
        let mut st = Store::new(db.clone(), Arc::new(BrotliQ6), true, Arc::new(now_ms), raw_days);
        // Node `noteHistoryWrite(rows)` → `dvhub-history` (Port `history_hooks`).
        let hooks_ctx = ctx.clone();
        st.on_history_write = Some(Arc::new(move |rows: &[SampleRow]| {
            let h = hooks_ctx.ports.history_hooks.get();
            h.note_history_write(&rows.iter().map(SampleRow::to_json).collect::<Vec<_>>());
        }));
        let store = Arc::new(st);
        store.refresh_live_tables(true).await;
        let _ = self.store.set(store.clone());
        db.set_ready(true);
        let db_path = dbc.db_path(cfg.pointer("/telemetry/database").unwrap_or(&Value::Null));
        self.tel(|t| {
            t["enabled"] = json!(true);
            t["dbPath"] = json!(db_path);
            t["ok"] = json!(true);
            t["lastError"] = Value::Null;
            t["migrations"] = mig;
        });

        self.install_buffers_and_timers(&ctx, &cfg, &store);

        let guard = self.start_tuning_and_guard(&ctx, db);

        self.start_tiers_and_guard_timers(&ctx, guard);
        self.start_log_retention(&ctx);
        self.publish_storage();
    }

    /// Im Container: TimescaleDB-Erweiterung nach einem Image-Update angleichen, Ergebnis in die Telemetrie-Anzeige.
    async fn upgrade_timescale_extension(&self, ctx: &Ctx, dbc: &DbConfig) {
        let ev0 = ctx.events.clone();
        let r = crate::timescale_ext_auto::upgrade_timescale_if_pending(
            dbc,
            std::env::var("DVHUB_DB_ADMIN_USER").ok().as_deref(),
            std::env::var("DVHUB_DB_ADMIN_PASSWORD").ok().as_deref(),
            &|e, d, l| ctx.events.push(e, d, sev(l)),
            // Wie der Anwendungspool mit Wiederholungen (Node `connectWithRetry`): nach einem Image-Update ist die
            // Datenbank oft noch nicht erreichbar, ohne zweiten Versuch bliebe das Erweiterungs-Update aus.
            Some(&move |p: &PgDb| {
                let ev = ev0.clone();
                Box::pin(async move {
                    connect_with_retry(
                        p,
                        &DB_CONNECT_RETRY_DELAYS_MS,
                        |ms| tokio::time::sleep(Duration::from_millis(ms)),
                        |attempt, error: &str, next| {
                            ev.push(
                                "telemetry_store_connect_retry",
                                json!({"attempt": attempt, "error": error, "nextInMs": next}),
                                Severity::Warn,
                            )
                        },
                    )
                    .await
                    .map(|_| ())
                    .map_err(|e| e.message)
                })
            }),
        )
        .await;
        self.tel(|t| t["timescaleAutoUpgrade"] = r);
    }

    /// Schreibpuffer (Telemetrie, Steuerereignisse), Senke, Audit-Spiegel, Zeitgeber für Leeren und Live-Tabellen.
    fn install_buffers_and_timers(self: &Arc<Self>, ctx: &Ctx, cfg: &Value, store: &Arc<Store>) {
        // Puffer (Node liveTelemetryBuffer/controlEventBuffer).
        let batch = telemetry_batch_ms(cfg.pointer("/telemetry/writeBatchSec").and_then(Value::as_f64));
        let writer = Arc::new(BufWriter { rt: self.clone(), ctx: ctx.clone() });
        let t0 = std::time::Instant::now();
        let mono: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(move || t0.elapsed().as_secs_f64() * 1000.0);
        let wall: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| now_ms() as f64);
        let bcfg = WriteBufferCfg {
            batch_ms: batch,
            live_minutes: cfg.pointer("/telemetry/liveMinutes") != Some(&json!(false)),
            ..Default::default()
        };
        let _ = self.buffer.set(TelemetryWriteBuffer::new(bcfg, writer.clone(), wall.clone(), mono.clone()));
        let _ = self.events.set(Arc::new(ControlEventBuffer::new(batch, writer, wall, mono)));
        ctx.ports.telemetry_sink.install(Arc::new(StoreSink { rt: self.clone(), ctx: ctx.clone() }));
        spawn_audit_mirror(ctx, store.clone());
        ctx.ports.schedule_persist.install(Arc::new(StoreSchedulePersist::new(store.clone(), ctx.clone())));
        {
            let me = self.clone();
            every(ctx, Duration::from_secs(1), Duration::from_secs(1), move || {
                if let Some(b) = me.buffer.get() {
                    b.flush(false);
                }
                if let Some(e) = me.events.get() {
                    e.flush(false);
                }
            });
        }
        {
            let st = store.clone();
            every(ctx, Duration::from_secs(600), Duration::from_secs(600), move || {
                let st = st.clone();
                tokio::spawn(async move {
                    st.refresh_live_tables(false).await;
                });
            });
        }
    }

    /// Tuning (Node tuneTimescale beim Start, dann Kompressions-Prüfung der Wache); liefert die Platz-Wache.
    fn start_tuning_and_guard(self: &Arc<Self>, ctx: &Ctx, db: Arc<PgDb>) -> Arc<StorageGuard> {
        // Tuning (Node tuneTimescale beim Start, dann Kompressions-Prüfung der Wache).
        let dd = data_dir();
        let profile = startup_profile(&dd);
        let guard_initial = Some(profile.name.clone());
        let hooks = Arc::new(Hooks { rt: self.clone(), ctx: ctx.clone(), pg_dir: Mutex::new((0, None)) });
        let guard = StorageGuard::new(hooks, Arc::new(SysStatfs), guard_initial);
        let _ = self.guard.set(guard.clone());
        {
            let (me, ctx2, g) = (self.clone(), ctx.clone(), guard.clone());
            tokio::spawn(async move {
                match tune_timescale(db.as_ref(), Some(&profile)).await {
                    Ok(r) => {
                        let mut v = r.clone();
                        v["at"] = json!(iso(now_ms()));
                        *me.tuning.lock().unwrap_or_else(|p| p.into_inner()) = Some(v);
                        let changed = r.get("changed").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                        if changed
                            || r.get("deferred").is_some_and(|x| x != &json!(false) && !x.is_null())
                            || r.get("skipped").is_some_and(|x| !x.is_null() && x != &json!(false))
                        {
                            ctx2.events.push("timescale_tuning", r, Severity::Info);
                        }
                    }
                    Err(e) => {
                        *me.tuning.lock().unwrap_or_else(|p| p.into_inner()) = Some(json!({"error": e.message, "at": iso(now_ms())}));
                        ctx2.events.push("timescale_tuning_error", json!({"error": e.message}), Severity::Warn);
                    }
                }
                g.check_compression().await;
                me.publish_storage();
                me.tune_database(&ctx2, Some(startup_profile(&data_dir()))).await;
            });
        }
        guard
    }

    /// Datenstufen-Lauf alle 2 min, Platz-Wache alle 5 min, Speicheranzeige alle 30 s.
    fn start_tiers_and_guard_timers(self: &Arc<Self>, ctx: &Ctx, guard: Arc<StorageGuard>) {
        // Datenstufen.
        let me_t = self.clone();
        let paused: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || me_t.guard.get().is_some_and(|g| g.is_critical() || g.measured_level().as_deref() == Some("kritisch")));
        let tiers = Arc::new(TelemetryTiers::new(self.db.clone().map(|d| d as Arc<dyn Pool>).expect("db"), Arc::new(now_ms), paused));
        let _ = self.tiers.set(tiers.clone());
        {
            let (t, ctx2) = (tiers, ctx.clone());
            let running = Arc::new(AtomicBool::new(false));
            every(ctx, Duration::from_secs(120), Duration::from_secs(300), move || {
                if running.swap(true, Ordering::SeqCst) {
                    return;
                }
                let (t, ctx3, r) = (t.clone(), ctx2.clone(), running.clone());
                tokio::spawn(async move {
                    let log = move |e: &str, d: Value, l: &str| ctx3.events.push(e, d, sev(l));
                    t.run_once(&log).await;
                    r.store(false, Ordering::SeqCst);
                });
            });
        }
        // Platz-Wache.
        {
            let (g, me) = (guard, self.clone());
            every(ctx, Duration::from_secs(300), Duration::from_secs(1800), move || {
                let (g, me) = (g.clone(), me.clone());
                tokio::spawn(async move {
                    g.check().await;
                    me.publish_storage();
                });
            });
        }
        {
            let me = self.clone();
            every(ctx, Duration::from_secs(30), Duration::from_secs(60), move || me.publish_storage());
        }
    }

    /// Log-Aufbewahrung: erster Lauf nach 15 min, danach täglich um 03:40.
    fn start_log_retention(self: &Arc<Self>, ctx: &Ctx) {
        // Log-Aufbewahrung.
        let me_g = self.clone();
        let cfg_h = ctx.config.clone();
        let ev = ctx.events.clone();
        let db_f = self.db.clone();
        let ports = ctx.ports.clone();
        let lr = Arc::new(LogRetention::new(
            Arc::new(move || db_f.clone().map(|d| d as Arc<dyn Pool>)),
            Arc::new(move || cfg_h.effective().to_value()),
            Arc::new(move |e: &str, d: Value| ev.push(e, d, Severity::Info)),
            // Node `installerPortalClient?.errorAckId()` → `dvhub-ops` (Port `ops_control`).
            Arc::new(move || ports.ops_control.get().error_ack_id().and_then(|s| s.trim().parse::<f64>().ok())),
            Arc::new(now_ms),
            // Setzt „Vollständig“ aus und löscht dann alte Protokolle: nur bei gemessenem Mangel (A-P11-34).
            Arc::new(move || me_g.guard.get().and_then(|g| g.measured_level())),
        ));
        let _ = self.log_retention.set(lr.clone());
        {
            let (lr, ctx2) = (lr.clone(), ctx.clone());
            let run = Arc::new(move || {
                let (lr, ctx3) = (lr.clone(), ctx2.clone());
                tokio::spawn(async move {
                    let r = lr.run_once().await;
                    if let Some(e) = r.get("error") {
                        ctx3.events.push("log_retention_error", json!({"error": e}), Severity::Info);
                    }
                });
            });
            let r1 = run.clone();
            let sd = ctx.shutdown.clone();
            tokio::spawn(async move {
                tokio::select! { _ = tokio::time::sleep(Duration::from_secs(900)) => r1(), _ = sd.wait() => {} }
            });
            every(ctx, Duration::from_secs(60), Duration::from_secs(60), move || {
                let (_, h, m) = local_parts(now_ms());
                if h == 3 && m == 40 {
                    run();
                }
            });
        }
    }
}

#[async_trait]
impl Service for StoreService {
    fn name(&self) -> &'static str {
        "telemetry-store"
    }
    fn phase(&self) -> Phase {
        Phase::Store
    }
    fn stop_stage(&self) -> StopStage {
        StopStage::Drain
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let rt = self.rt.clone();
        let enabled = ctx.config.effective().pointer("/telemetry/enabled") == Some(&json!(true));
        if let Ok(w) = ctx.state.writer(Slice::Telemetry) {
            w.set(json!({"enabled": enabled, "dbPath": null, "ok": false, "lastWriteAt": null, "lastRollupAt": null, "lastCleanupAt": null, "lastError": null}));
            let _ = rt.telemetry.set(w);
        }
        if let Ok(w) = ctx.state.writer(Slice::Storage) {
            let _ = rt.storage.set(w);
        }
        // Geplantes Backup: in jedem Fall (Routen brauchen den Status), Zeitgeber jede Minute.
        let (cfg_h, ev, me) = (ctx.config.clone(), ctx.events.clone(), rt.clone());
        let storage: Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>> + Send>> + Send + Sync> =
            Arc::new(move || {
                let me = me.clone();
                Box::pin(async move {
                    let g = me.guard.get()?.clone();
                    match g.status() {
                        Some(s) => Some(s),
                        None => g.check().await,
                    }
                })
            });
        let sched = DbBackupScheduler::new(
            Arc::new(move || cfg_h.effective().to_value()),
            Arc::new(move |e: &str, d: Value, l: &str| ev.push(e, d, sev(l))),
            Arc::new(now_ms),
            Some(storage),
            Arc::new(SysStatfs),
            Arc::new(SysRunner),
            PgRuntime::from_process(),
            std::env::temp_dir(),
        );
        let _ = rt.backup.set(sched.clone());
        every(&ctx, Duration::from_secs(60), Duration::from_secs(60), move || sched.tick());
        if enabled {
            let early =
                Arc::new(EarlySink { rt: rt.clone(), ctx: ctx.clone(), pending: Mutex::new(Vec::new()), failed: AtomicBool::new(false) });
            ctx.ports.telemetry_sink.install(early.clone());
            let rt2 = rt.clone();
            let c2 = ctx.clone();
            tokio::spawn(async move {
                rt2.clone().init(c2.clone()).await;
                if rt2.store.get().is_some() {
                    // Eingerichtet: vorgemerkte Ereignisse über den echten Port nachtragen.
                    let sink = c2.ports.telemetry_sink.get();
                    for ev in early.take() {
                        sink.push_event(ev);
                    }
                } else {
                    early.failed.store(true, Ordering::SeqCst);
                    rt2.alarm_down(&c2, "init_failed");
                }
                rt2.mark_init_done();
            });
        } else {
            rt.mark_init_done();
        }
        Ok(())
    }
    async fn stop(&self) {
        if self.rt.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(b) = self.rt.buffer.get() {
            b.drain().await;
        }
        if let Some(e) = self.rt.events.get() {
            e.drain().await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::testutil::RecSql;
    use dvhub_core::ports::SchedulePersist;

    /// V-DB P1: Ereignisse mit Absender landen in `audit_log` (außer `control_write`).
    #[tokio::test]
    async fn audit_spiegel_schreibt_ereignisse_mit_absender() {
        let rec = Arc::new(RecSql::default());
        let store =
            Arc::new(Store::new(rec.clone(), Arc::new(crate::live_minutes::NoPackCodec), false, Arc::new(|| 1_796_724_000_000), 45.0));
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(1_796_724_000_000)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        spawn_audit_mirror(&ctx, store);
        let actor = dvhub_core::events::Actor { ip: Some("192.0.2.7".into()), ua: Some("App".into()), session: Some("s1".into()) };
        ctx.events.push_by("emergency_stop", json!({"why": "x"}), Severity::Critical, actor);
        ctx.events.push("control_write", json!({"t": 1}), Severity::Info);
        ctx.events.push("config_saved", json!({}), Severity::Warn);
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if rec.log.lock().unwrap().len() >= 2 {
                break;
            }
        }
        let log = rec.take();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].0.contains("INSERT INTO audit_log"));
        assert_eq!(log[0].1[0], json!("emergency_stop"));
        assert_eq!(log[0].1[2], json!("192.0.2.7"));
        assert_eq!(log[0].1[3], json!("App"));
        assert_eq!(log[0].1[4], json!("s1"));
        assert_eq!(log[0].1[5], json!("critical"));
        assert_eq!(log[1].1[0], json!("config_saved"));
        assert_eq!(log[1].1[5], json!("warn"));
    }

    /// Lange Historie-Abfragen belegen auf kleinen Geräten alle Verbindungen: Die Meldung wartet dann auf eine freie und
    /// behält Zeitpunkt und Reihenfolge. Andere Fehler (die Datenbank lehnt ab) werden nicht wiederholt.
    #[tokio::test(start_paused = true)]
    async fn audit_spiegel_wartet_auf_eine_freie_verbindung() {
        struct Besetzt(RecSql, std::sync::atomic::AtomicUsize);
        #[async_trait]
        impl crate::sql::Sql for Besetzt {
            async fn query(&self, sql: &str, params: &[Value]) -> crate::sql::DbResult<crate::sql::Rows> {
                if self.1.load(Ordering::SeqCst) > 0 {
                    self.1.fetch_sub(1, Ordering::SeqCst);
                    return Err(crate::sql::DbError::with_code(crate::db_client::NO_CONNECTION, "keine Datenbankverbindung: Timeout"));
                }
                self.0.query(sql, params).await
            }
            async fn batch(&self, sql: &str) -> crate::sql::DbResult<()> {
                self.0.batch(sql).await
            }
        }
        #[async_trait]
        impl Pool for Besetzt {
            async fn connect_sql<'a>(&'a self) -> crate::sql::DbResult<Box<dyn crate::sql::Sql + 'a>> {
                self.0.connect_sql().await
            }
        }
        let db = Arc::new(Besetzt(RecSql::default(), std::sync::atomic::AtomicUsize::new(3)));
        let store =
            Arc::new(Store::new(db.clone(), Arc::new(crate::live_minutes::NoPackCodec), false, Arc::new(|| 1_796_724_000_000), 45.0));
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(1_796_724_000_000)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        spawn_audit_mirror(&ctx, store);
        let vorher = now_ms();
        ctx.events.push("emergency_stop", json!({}), Severity::Critical);
        ctx.events.push("fail", json!({}), Severity::Info);
        // Entsteht, während die erste noch wartet; fester Zeitpunkt, damit die Prüfung eindeutig ist.
        ctx.events.push_at(1_796_724_180_000, "config_saved", json!({}), Severity::Warn);
        for _ in 0..600 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if db.0.log.lock().unwrap().len() >= 3 {
                break;
            }
        }
        let log = db.0.take();
        assert_eq!(log.iter().map(|l| l.1[0].clone()).collect::<Vec<_>>(), [json!("emergency_stop"), json!("fail"), json!("config_saved")]);
        let ts = log[0].1[6].as_i64().expect("Zeitpunkt der Meldung");
        assert!((vorher..=now_ms()).contains(&ts), "{ts}");
        assert_eq!(log[2].1[6], json!(1_796_724_180_000_i64), "auch wer nur dahinter stand, behält seinen Zeitpunkt");
    }

    /// V-DB P2: die erste Probe nach dem Start trägt den Pollabstand (Node `capture({resolutionSeconds})`), nicht eine Sekunde.
    #[tokio::test]
    async fn erste_probe_traegt_den_pollabstand() {
        struct Rec(Mutex<Vec<Option<f64>>>);
        #[async_trait]
        impl crate::buffers::BatchWriter for Rec {
            async fn write(&self, rows: &[SampleRow], _o: Option<&mut crate::telemetry_store_pg::WriteOpts>) -> bool {
                self.0.lock().unwrap().extend(rows.iter().map(|r| r.resolution_seconds));
                true
            }
        }
        let rec = Arc::new(Rec(Mutex::new(Vec::new())));
        let rt = StoreRuntime::new(None);
        let t0 = std::time::Instant::now();
        let buf = crate::buffers::TelemetryWriteBuffer::new(
            Default::default(),
            rec.clone(),
            Arc::new(|| 1_796_724_000_000.0),
            Arc::new(move || t0.elapsed().as_secs_f64() * 1000.0),
        );
        let _ = rt.buffer.set(buf.clone());
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(1_796_724_000_000)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        let sink = StoreSink { rt, ctx };
        let s = LiveSample {
            series: "grid_import_w".into(),
            ts_ms: 1_796_724_000_000,
            mono: t0,
            value: Some(3600.0),
            unit: Some("W".into()),
            source: dvhub_types::telemetry::SampleSource::LocalPoll,
            stale: false,
        };
        sink.push_polled(&[s], 5.0);
        buf.drain().await;
        assert_eq!(*rec.0.lock().unwrap(), vec![Some(5.0)]);
    }

    /// V-DB P2: Ereignisse vor der Einrichtung werden nachgetragen; scheitert sie, kommt der kritische Alarm.
    #[tokio::test]
    async fn fruehe_ereignisse_werden_nachgetragen_und_ausfall_alarmiert() {
        struct Spur(Mutex<Vec<String>>);
        impl TelemetrySink for Spur {
            fn push(&self, _s: &[LiveSample]) {}
            fn push_event(&self, ev: ControlEvent) {
                self.0.lock().unwrap().push(ev.event_type);
            }
        }
        let mut lc = dvhub_core::empty_config("/x/config.json");
        lc.effective_config = json!({"telemetry": {"enabled": true}});
        let ctx =
            Ctx::for_tests(lc, Arc::new(dvhub_core::FakeClock::new(1_796_724_000_000)), dvhub_core::Paths::for_tests(std::env::temp_dir()));
        let rt = StoreRuntime::new(None);
        let early =
            Arc::new(EarlySink { rt: rt.clone(), ctx: ctx.clone(), pending: Mutex::new(Vec::new()), failed: AtomicBool::new(false) });
        let ev = |t: &str| ControlEvent {
            ts_ms: 1,
            event_type: t.into(),
            target: None,
            value_num: None,
            value_text: None,
            reason: None,
            source: None,
            actor: None,
            meta: json!({}),
        };
        for i in 0..25 {
            early.push_event(ev(&format!("grid_share_lock_{i}")));
        }
        let pending = early.take();
        assert_eq!(pending.len(), 20, "höchstens 20 vorgemerkt");
        let spur = Spur(Mutex::new(Vec::new()));
        for e in pending {
            spur.push_event(e);
        }
        assert_eq!(spur.0.lock().unwrap().first().map(String::as_str), Some("grid_share_lock_0"));
        // Einrichtung gescheitert: jedes weitere Ereignis erreicht den gedrosselten kritischen Alarm.
        early.failed.store(true, Ordering::SeqCst);
        early.push_event(ev("x"));
        early.push_event(ev("y"));
        let down: Vec<_> = ctx.events.recent(10).into_iter().filter(|e| e.event == "telemetry_store_down").collect();
        assert_eq!(down.len(), 1, "gedrosselt auf einen Alarm");
        assert_eq!(down[0].severity, Severity::Critical);
    }

    /// V-DB P1: ohne ausdrückliches `true` läuft Migration 014 nicht (Node `!== true`).
    #[test]
    fn timescale_nur_bei_ausdruecklich_true() {
        for (v, want) in [
            (json!({}), false),
            (json!({"telemetry": {"database": {}}}), false),
            (json!({"telemetry": {"database": {"timescaledb": false}}}), false),
            (json!({"telemetry": {"database": {"timescaledb": "true"}}}), false),
            (json!({"telemetry": {"database": {"timescaledb": true}}}), true),
        ] {
            assert_eq!(timescale_enabled(&v), want, "{v}");
        }
    }

    /// Node `persistConfig` → `writeScheduleSnapshot({ts, rules, defaultGridSetpointW, defaultChargeCurrentA, source})`:
    /// eine Zeile in `schedule_snapshots` mit den Hand-Regeln als JSON-Text, den Standardwerten und der Quelle.
    #[tokio::test]
    async fn schedule_persist_schreibt_den_schnappschuss() {
        let rec = Arc::new(RecSql::default());
        let store =
            Arc::new(Store::new(rec.clone(), Arc::new(crate::live_minutes::NoPackCodec), false, Arc::new(|| 1_796_724_000_000), 45.0));
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(1_796_724_000_000)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        let p = StoreSchedulePersist::new(store, ctx);
        p.persist(
            "operator_manual",
            &[json!({"id": "a", "target": "gridSetpointW", "value": 5})],
            &json!({"defaultGridSetpointW": -50, "defaultChargeCurrentA": 12.5, "defaultFeedExcessDcPv": 1}),
        );
        let mut log = Vec::new();
        for _ in 0..100 {
            log = rec.take();
            if !log.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (sql, params) = log.first().expect("Anweisung");
        assert!(sql.contains("INSERT INTO schedule_snapshots"), "{sql}");
        assert_eq!(params[0], json!("2026-12-08T10:00:00.000Z"));
        assert_eq!(params[1], json!(r#"[{"id":"a","target":"gridSetpointW","value":5}]"#));
        assert_eq!(params[2], json!(-50));
        assert_eq!(params[3], json!(12.5));
        assert_eq!(params[4], json!("operator_manual"));
    }
}
