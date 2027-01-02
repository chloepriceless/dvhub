//! Aktuator für den nachgebildeten Netz-Sollwert: Node `createSungrowEms` (`sungrow.js:861–3650` @84694cce).
//!
//! Alle Writes nur über die Holding-Register 13050–13052 und den Herzschlag 13080, jede Änderung mit Rücklesen, jeder
//! Write durch das Schreibtor (`GatePort::submit`, SG-1 a). Steuermodus nach `cfg.sungrow`: External EMS (Modus 3, mit
//! Herzschlag) oder Forced mode (Modus 2, Dauer-Forced-Split). Master und Slave sind je eine Instanz; der Master führt
//! den Slave ([`SungrowEms::apply_direct_command`]).
//!
//! Aufbau wie Node: ein Zustand je Instanz (`St`), jede öffentliche Operation läuft seriell (Node `serial`, hier ein
//! `tokio::sync::Mutex` über den ganzen Ablauf). Die Teile stehen in `step.rs` (Takt, Forced/External, Eintritt,
//! Frist „Master allein“), `split.rs` (zwei WR, M28) und `release.rs` (Freigabe H-7, Option A).

mod hold;
mod release;
mod split;
mod step;

use crate::log::{Level, PushLog};
use crate::modbus_health::{HealthClock, ModbusHealth, RequestInfo, classify_modbus_error};
use crate::sungrow::util::{at, fin_loose, is_true, num, opt};
use crate::sungrow::{
    Control, Decision, Dev, EMS_BLOCK_ADDRESS, EMS_CMD_ADDR, EMS_MODE_ADDR, EMS_POWER_ADDR, HEARTBEAT_ADDR, cmd_by_name, describe, ems_cmd,
    ems_matches, ems_mode, endpoint_key_of, gate_point, resolve_sungrow_control, resolve_sungrow_ems_options,
    sungrow_configured_regulate_ms, sungrow_ems_conf, sungrow_master_alone_after_ms, sungrow_soc_floor_buffer_pct, wire,
};
use async_trait::async_trait;
use dvhub_core::{Clock, GateHandle, LegacyFn, LegacyWire};
use dvhub_gate::{Action, ConstraintSet, GateOp};
use dvhub_record::write::{EngValue, Kind, Loop, Outcome, Tick};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;
use tokio::sync::Mutex;

pub use release::ReleaseOut;
pub use step::{Out, SecondTel, second_telemetry};

/// Gerätename des Führungs- bzw. Folgegeräts im Tor (Node `SUNGROW_GATE_DEVICES`).
pub use dvhub_gate::{SUNGROW_MASTER, SUNGROW_SLAVE};

/// Verbindung (Node `endpoint(conf)`).
#[derive(Debug, Clone, PartialEq)]
pub struct Conn {
    pub host: String,
    pub port: u16,
    pub unit_id: u8,
    pub timeout_ms: Option<f64>,
}

/// Lesefehler des Busses (Node `Error` mit `message`, `code`).
#[derive(Debug, Clone, PartialEq)]
pub struct BusError {
    pub message: String,
    pub code: Option<String>,
}

impl BusError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }
}

/// Lesender Modbus-Zugang (FC 3/4). Schreiben geht nie hierüber, nur durch das Tor.
#[async_trait]
pub trait EmsBus: Send + Sync {
    async fn read(&self, conn: &Conn, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, BusError>;
    /// Ist der Transport Modbus (Node `transport.type === 'modbus'`)?
    fn is_modbus(&self) -> bool {
        true
    }
}

/// Umgebung des Aktuators: Konfig, Live-Zustand (`{ victron, meter, ctrl, sungrowSecond }` wie Node `state`),
/// Status-Ausgabe (`state.ctrl[statusKey]`), Protokoll, Nur-Lese-Modus.
pub trait EmsEnv: Send + Sync {
    fn cfg(&self) -> dvhub_core::SharedConfig;
    fn state(&self) -> Value;
    /// `state.ctrl[statusKey] = status`.
    fn publish(&self, status_key: &str, status: Value);
    fn push_log(&self, event: &str, data: Value, level: Level);
    /// Node `isReadOnlyMode()`.
    fn read_only(&self) -> bool {
        false
    }
}

/// Zweite Ablage des Tages-Schreibzählers (Node `createWriteDayMirror`, E4 b).
pub trait WriteDayMirror: Send + Sync {
    fn load(&self, endpoint_key: &str, key: &str) -> BTreeMap<String, u64>;
    fn save(&self, endpoint_key: &str, key: &str, regs: &BTreeMap<String, u64>) -> bool;
}

pub type Sleep = Arc<dyn Fn(u64) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
pub type ConnOverride = Arc<dyn Fn() -> Option<Conn> + Send + Sync>;
/// Tag der Wanduhr (Node `new Date(now()).toDateString()`, lokaler Tag). Vorgabe: UTC-Tag (Abweichung P07-5).
pub type DayKey = Arc<dyn Fn(i64) -> String + Send + Sync>;

/// Bausteine einer Instanz (Node-Optionen von `createSungrowEms`).
pub struct EmsDeps {
    pub env: Arc<dyn EmsEnv>,
    pub bus: Arc<dyn EmsBus>,
    pub gate: GateHandle,
    pub clock: Arc<dyn Clock>,
    /// Ursprung der monotonen Zeit (gleich dem der Erzeuger-Marken `$mono`, Abweichung P03-6).
    pub mono_origin: Instant,
    pub state_path: Option<PathBuf>,
    pub is_slave: bool,
    pub conn_override: Option<ConnOverride>,
    pub slave: Option<Arc<SungrowEms>>,
    pub write_day_mirror: Option<Arc<dyn WriteDayMirror>>,
    /// Geteilter Gesundheitszähler (Master: Poll + EMS); ohne eigener.
    pub modbus_health: Option<Arc<ModbusHealth>>,
    pub sleep: Sleep,
    pub day_key: DayKey,
    /// Schlüssel des Status (`state.ctrl[statusKey]`, Node-Option `statusKey`); ohne: nach Rolle.
    pub status_key: Option<String>,
    /// Schreibschutz der Leistungsvorgabe (Haltezeit vor Erhöhungen, Abgleich nach einem Write; `hold.rs`, P07-27).
    /// Vorgabe an; nur die Vergleiche mit den Node-Aufzeichnungen schalten ihn ab (Node hat ihn nicht).
    pub write_guard: bool,
}

impl EmsDeps {
    /// Vorgaben: kein Merker, kein Slave, echtes Warten, lokaler Tag des Prozesses.
    pub fn new(env: Arc<dyn EmsEnv>, bus: Arc<dyn EmsBus>, gate: GateHandle, clock: Arc<dyn Clock>) -> Self {
        let mono_origin = clock.mono();
        Self {
            env,
            bus,
            gate,
            clock,
            mono_origin,
            state_path: None,
            is_slave: false,
            conn_override: None,
            slave: None,
            write_day_mirror: None,
            modbus_health: None,
            sleep: Arc::new(|ms| Box::pin(tokio::time::sleep(std::time::Duration::from_millis(ms)))),
            day_key: Arc::new(local_day_key),
            status_key: None,
            write_guard: true,
        }
    }
}

/// Lokaler Tag der Prozess-Zeitzone (`TZ`, Standard Europe/Berlin) als Schlüssel wie Node `new Date(ms).toDateString()`
/// (`Mon Dec 14 2026`): der Tages-Schreibzähler wechselt um Mitternacht Ortszeit (sungrow.js:1769; Node nimmt die Zone
/// des Prozesses, nicht `schedule.timezone`).
pub fn local_day_key(ms: i64) -> String {
    local_day_key_in(ms, dvhub_core::time::LocalZone::process())
}

/// [`local_day_key`] in einer vorgegebenen Zone.
pub fn local_day_key_in(ms: i64, zone: dvhub_core::time::LocalZone) -> String {
    const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let days = (ms + zone.offset_ms(ms)).div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    // 1970-01-01 war ein Donnerstag.
    let wd = WD[(days + 4).rem_euclid(7) as usize];
    let y = if y < 0 { format!("-{:06}", -y) } else { format!("{y:04}") };
    format!("{wd} {} {d:02} {y}", MON[(m - 1) as usize])
}

/// UTC-Tag als Schlüssel (`YYYY-MM-DD`).
pub fn utc_day_key(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

use dvhub_types::tz::civil_from_days;

// ---------------------------------------------------------------------------------------------------------------------
// Fehler (Node `Error` mit `code`, `mode`, `emsAddress`, `emsValue`, `slaveEmergency`)

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EmsErr {
    pub code: &'static str,
    pub message: String,
    pub mode: Option<u16>,
    pub ems_address: Option<u16>,
    pub ems_value: Option<u16>,
    pub slave_emergency: bool,
    /// Ursprüngliche Fehlerkennung der Senke/des Busses (für die Fehlerart).
    pub cause_code: Option<String>,
}

impl EmsErr {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), mode: None, ems_address: None, ems_value: None, slave_emergency: false, cause_code: None }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Zustand

const TICK_JITTER_MS: f64 = 250.0;
const REENTRY_AFTER_FALLBACK_MS: f64 = 10000.0;
const FALLBACK_COOLDOWN_MS: f64 = 60000.0;
const SELF_RELEASE_MS: f64 = 15.0 * 60.0 * 1000.0;
pub const MODE_WRITES_PER_DAY: i64 = 20;
const FORCED_REENTRY_MAX_PER_HOUR: usize = 6;
const REGULATE_MIN_MS: f64 = 1000.0;
const REGULATE_MAX_MS: f64 = 5000.0;
const REGULATE_FIXED_MIN_MS: f64 = 250.0;
const EMS_READ_RETRIES: u32 = 2;
const ENTRY_DEFERRED_LOG_REPEAT_MS: f64 = 15.0 * 60.0 * 1000.0;
const ENTRY_DEFERRED_EPISODE_GAP_MS: f64 = 5.0 * 60.0 * 1000.0;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Target {
    pub setpoint_w: f64,
    pub source: String,
    pub at: i64,
    pub mono_at: f64,
    pub no_grid_charge: bool,
    pub release_for_floor: bool,
    pub eos_grid_charge: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Hb {
    pub key: Option<String>,
    pub supported: Option<bool>,
    pub working_fc: Option<u8>,
    /// Node: Schlüssel `workingFc` vorhanden (`null`/Zahl) oder fehlt (`st.hb = { key, supported }` → `undefined`, im
    /// Status-JSON dann ohne `heartbeatWorkingFc`).
    pub working_fc_set: bool,
    pub device_managed: bool,
}

impl Hb {
    /// Node `{ key: null, supported: null, workingFc: null, deviceManaged: false }` (Anfang, `sungrow.js:889`/`:2802`).
    pub(crate) fn fresh() -> Self {
        Self { working_fc_set: true, ..Self::default() }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WriteDay {
    pub key: Option<String>,
    pub regs: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MasterAlone {
    pub since: Option<f64>,
    pub since_wall: Option<i64>,
    pub last_at: Option<f64>,
    pub slave_key: Option<String>,
    pub active: bool,
    pub alone_since: Option<f64>,
    pub alone_since_wall: Option<i64>,
    pub at: Option<i64>,
    pub log_at: f64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EntryDeferred {
    pub since: i64,
    pub since_mono: Option<f64>,
    pub last_at: f64,
    pub log_key: Option<String>,
    pub log_at: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SlaveCheck {
    pub failed_at: f64,
    pub error: Option<String>,
    pub foreign: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleasePending {
    pub reason: String,
    pub confirmed_by: String,
    pub requested_at: Option<i64>,
    pub since: i64,
    pub attempts: u32,
    pub next_at: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum ReleaseInfo {
    Done { requested_at: Option<i64>, at: i64, attempts: u32, via: String },
    Abandoned { requested_at: Option<i64>, at: i64, attempts: u32, reason: String, mode: Option<u16> },
    Failed { requested_at: Option<i64>, at: i64, sent: Option<bool>, error: Option<String> },
}

#[derive(Debug, Clone)]
pub(crate) struct ReentryPending {
    pub count: usize,
    pub cause: String,
}

/// Status-Entscheidung (`st.decision`): Regler-Entscheidung + Zusatzfelder.
#[derive(Debug, Clone)]
pub(crate) struct StDecision {
    pub d: Decision,
    pub at: i64,
    pub extra: Map<String, Value>,
}

impl StDecision {
    pub fn new(d: Decision, at: i64) -> Self {
        Self { d, at, extra: Map::new() }
    }
    pub fn with(mut self, k: &str, v: Value) -> Self {
        self.extra.insert(k.into(), v);
        self
    }
    pub fn to_json(&self) -> Value {
        let mut m = match self.d.to_json() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        m.insert("at".into(), Value::from(self.at));
        for (k, v) in &self.extra {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m)
    }
}

pub(crate) struct St {
    pub target: Option<Target>,
    pub dev: Option<Dev>,
    pub dev_mono_at: f64,
    pub owns: bool,
    pub own_mode: Option<u16>,
    pub last_master_write: Option<Dev>,
    /// Slave-Ziel des laufenden Ablaufs (`sync_endpoint`): Lesen, Prüfen und Schreiben treffen dasselbe Gerät.
    pub conn: Option<Conn>,
    pub endpoint_key: Option<String>,
    pub hb: Hb,
    pub hb_cfg_sig: Option<String>,
    pub last_heartbeat_at: i64,
    pub last_heartbeat_mono: f64,
    pub external_entered_at: f64,
    pub last_keepalive_at: f64,
    pub last_fallback_after_s: f64,
    pub last_fallback_at: f64,
    pub self_bridge_since: f64,
    pub fallback_cooldown_until: f64,
    pub fallback_times: Vec<f64>,
    pub sent_timeout_s: Option<u16>,
    pub last_step_at: Option<f64>,
    pub last_takt_cfg: Option<f64>,
    pub write_day: WriteDay,
    pub response_ms: Option<f64>,
    pub decision: Option<StDecision>,
    pub error: Option<String>,
    pub neutralized_at: Option<f64>,
    pub revoked_reason: Option<String>,
    pub accept_seq: u64,
    pub release: Option<ReleasePending>,
    pub release_info: Option<ReleaseInfo>,
    pub deliver: BTreeMap<String, split::DeliverEntry>,
    pub limit: BTreeMap<String, split::LimitEntry>,
    pub split_last: Option<split::SplitLast>,
    pub driven_regulate_ms: Option<f64>,
    pub stop_confirmed: bool,
    pub stop_confirmed_at: f64,
    pub slave_check: SlaveCheck,
    pub slave_neutralize_tick: Option<i64>,
    pub slave_foreign_notified: bool,
    pub slave_recheck_at: f64,
    pub entry_deferred: EntryDeferred,
    pub reentry_log_pending: Option<ReentryPending>,
    pub master_alone: MasterAlone,
    pub log_keys: BTreeMap<String, String>,
    pub startup_reset_pending: bool,
    pub read_reset_streak: u32,
    pub forced_reentry_times: Vec<f64>,
    pub forced_reentry_causes: Vec<(f64, String)>,
    pub forced_reentry_tick: Option<i64>,
    pub reentry_cause_carry: Option<String>,
    pub last_fallback_cause: Option<(String, i64)>,
    pub write_unsafe_alarm: Option<String>,
    pub write_day_merged: bool,
    pub write_day_unsaved_mono: Option<f64>,
    pub marker_missing: bool,
    pub marker_retry_mono: Option<f64>,
    pub portal_marks: BTreeMap<String, (Option<f64>, u64)>,
    pub gate_seq: u64,
    /// Zuletzt beim Tor angemeldete Verbindung (`sync_gate_policies`).
    pub gate_conn_key: Option<String>,
    /// Zuletzt umgesetzte Lade-/Entladevorgabe für den Schreibschutz (`hold.rs`).
    pub applied: Option<hold::Applied>,
}

/// Ein Sungrow-EMS-Aktuator (Master oder Slave).
pub struct SungrowEms {
    pub(crate) deps: EmsDeps,
    pub(crate) status_key: String,
    pub(crate) st: Mutex<St>,
    pub(crate) health: Arc<ModbusHealth>,
    /// Zuletzt veröffentlichter Status (für den synchronen Status-Abruf).
    pub(crate) published: StdMutex<Value>,
    /// Kurzer Spiegel für den Master (ohne den Slave-Lock zu nehmen): besitzt / Stopp bestätigt / Freigabe aus.
    pub(crate) mirror: StdMutex<Mirror>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Mirror {
    pub owns: bool,
    pub stop_confirmed: bool,
    pub stop_confirmed_at: f64,
    pub release_pending: bool,
    pub release_next_at: i64,
    /// Node `st.acceptSeq`: zählt angenommene Sollwerte zum Aufrufzeitpunkt (vor dem seriellen Ablauf).
    pub accept_seq: u64,
}

struct HealthClk {
    clock: Arc<dyn Clock>,
    origin: Instant,
}

impl HealthClock for HealthClk {
    fn wall_ms(&self) -> i64 {
        self.clock.now_ms()
    }
    fn mono_ms(&self) -> f64 {
        mono_between(self.origin, self.clock.mono())
    }
}

use crate::service::mono_between;

impl SungrowEms {
    /// Node `createSungrowEms(...)`. Liest den Besitz-Merker und (am Master) den Tages-Schreibzähler von der Platte.
    pub fn new(deps: EmsDeps) -> Arc<Self> {
        let status_key =
            deps.status_key.clone().unwrap_or_else(|| if deps.is_slave { "sungrowEmsSlave" } else { "sungrowEms" }.to_string());
        let health = deps.modbus_health.clone().unwrap_or_else(|| {
            let env = deps.env.clone();
            let log: PushLog = Arc::new(move |e: &str, d: Value, l: Level| env.push_log(e, d, l));
            Arc::new(ModbusHealth::new(
                Arc::new(HealthClk { clock: deps.clock.clone(), origin: deps.mono_origin }),
                Some(log),
                Some(if deps.is_slave { "slave" } else { "master" }),
                Some("ems"),
            ))
        });
        let mut st = St {
            target: None,
            dev: None,
            dev_mono_at: 0.0,
            owns: false,
            own_mode: None,
            last_master_write: None,
            conn: None,
            endpoint_key: None,
            hb: Hb::fresh(),
            hb_cfg_sig: None,
            last_heartbeat_at: 0,
            last_heartbeat_mono: 0.0,
            external_entered_at: 0.0,
            last_keepalive_at: 0.0,
            last_fallback_after_s: 0.0,
            last_fallback_at: 0.0,
            self_bridge_since: 0.0,
            fallback_cooldown_until: 0.0,
            fallback_times: Vec::new(),
            sent_timeout_s: None,
            last_step_at: None,
            last_takt_cfg: None,
            write_day: WriteDay::default(),
            response_ms: None,
            decision: None,
            error: None,
            neutralized_at: None,
            revoked_reason: None,
            accept_seq: 0,
            release: None,
            release_info: None,
            deliver: BTreeMap::new(),
            limit: BTreeMap::new(),
            split_last: None,
            driven_regulate_ms: None,
            stop_confirmed: false,
            stop_confirmed_at: 0.0,
            slave_check: SlaveCheck::default(),
            slave_neutralize_tick: None,
            slave_foreign_notified: false,
            slave_recheck_at: 0.0,
            entry_deferred: EntryDeferred::default(),
            reentry_log_pending: None,
            master_alone: MasterAlone::default(),
            log_keys: BTreeMap::new(),
            startup_reset_pending: false,
            read_reset_streak: 0,
            forced_reentry_times: Vec::new(),
            forced_reentry_causes: Vec::new(),
            forced_reentry_tick: None,
            reentry_cause_carry: None,
            last_fallback_cause: None,
            write_unsafe_alarm: None,
            write_day_merged: true,
            write_day_unsaved_mono: None,
            marker_missing: false,
            marker_retry_mono: None,
            portal_marks: BTreeMap::new(),
            gate_seq: 0,
            gate_conn_key: None,
            applied: None,
        };
        // Besitz-Merker (wie dv_seq_saved.json): nach einem Neustart den eigenen Modus wiedererkennen.
        if let Some(p) = &deps.state_path
            && let Ok(m) = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).ok_or(())
        {
            let mode = m.get("ownMode").and_then(Value::as_u64).and_then(|x| u16::try_from(x).ok());
            if let (Some(mode @ (ems_mode::FORCED | ems_mode::EXTERNAL)), Some(key)) = (mode, m.get("endpointKey").and_then(Value::as_str))
            {
                st.owns = true;
                st.own_mode = Some(mode);
                st.endpoint_key = Some(key.to_string());
                // C3: den ersten Forced-Takt mit 0xCC beginnen.
                if mode == ems_mode::FORCED {
                    st.startup_reset_pending = true;
                }
            }
        }
        // A2: Tages-Schreibzähler nur am Master auf der Platte (Feld 02.12., M37 Punkt 3).
        let deps = EmsDeps { write_day_mirror: if deps.is_slave { None } else { deps.write_day_mirror }, ..deps };
        if let Some(p) = write_day_path(&deps)
            && let Some(w) = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
            && let (Some(key), Some(regs)) = (w.get("key").and_then(Value::as_str), w.get("regs").and_then(Value::as_object))
        {
            st.write_day = WriteDay {
                key: Some(key.to_string()),
                regs: regs.iter().filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n))).collect(),
            };
        }
        st.write_day_merged = !(write_day_path(&deps).is_some() && deps.write_day_mirror.is_some());
        let mirror = Mirror { owns: st.owns, ..Mirror::default() };
        Arc::new(Self {
            deps,
            status_key,
            st: Mutex::new(st),
            health,
            published: StdMutex::new(Value::Null),
            mirror: StdMutex::new(mirror),
        })
    }

    pub fn is_slave(&self) -> bool {
        self.deps.is_slave
    }

    /// Modbus-Gesundheit dieser Verbindung.
    pub fn health(&self) -> &Arc<ModbusHealth> {
        &self.health
    }

    /// Besitzt DVhub den Betrieb (Node `ownsControl()`)?
    pub fn owns_control(&self) -> bool {
        self.mirror.lock().map(|m| m.owns).unwrap_or(false)
    }
    /// Stopp seit der letzten eigenen Rücknahme bestätigt (Node `stopConfirmed()`).
    pub fn stop_confirmed(&self) -> bool {
        self.mirror.lock().map(|m| m.stop_confirmed).unwrap_or(false)
    }
    pub fn stop_confirmed_at(&self) -> f64 {
        self.mirror.lock().map(|m| m.stop_confirmed_at).unwrap_or(0.0)
    }
    /// Steht eine Freigabe aus (Node `releasePending()`)?
    pub fn release_pending(&self) -> bool {
        self.mirror.lock().map(|m| m.release_pending).unwrap_or(false)
    }
    /// Ist der nächste automatische Freigabe-Versuch fällig (Node `releaseDue()`)?
    pub fn release_due(&self) -> bool {
        let now = self.deps.clock.now_ms();
        self.mirror.lock().map(|m| m.release_pending && now >= m.release_next_at).unwrap_or(false)
    }

    /// Status (Node `status()`: veröffentlichen und lesen).
    pub async fn status(&self) -> Value {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        r.publish();
        self.published.lock().map(|v| v.clone()).unwrap_or(Value::Null)
    }

    /// Zuletzt veröffentlichter Status, ohne den Ablauf-Lock (Node `state.ctrl[statusKey]`).
    pub fn last_status(&self) -> Value {
        self.published.lock().map(|v| v.clone()).unwrap_or(Value::Null)
    }

    /// Zähler angenommener Sollwerte (Node `acceptSeq()`).
    pub async fn accept_seq(&self) -> u64 {
        self.accept_seq_now()
    }

    /// Wie [`Self::accept_seq`], ohne auf den Ablauf zu warten (Node `acceptSeq()` ist synchron und zählt auch
    /// Sollwerte, die noch in der Warteschlange stehen).
    pub fn accept_seq_now(&self) -> u64 {
        self.mirror.lock().map(|m| m.accept_seq).unwrap_or(0)
    }

    /// Node `st.acceptSeq += 1` beim Aufruf von `applySetpoint` (vor `serial`).
    pub(crate) fn bump_accept_seq(&self) -> u64 {
        self.mirror
            .lock()
            .map(|mut m| {
                m.accept_seq += 1;
                m.accept_seq
            })
            .unwrap_or(0)
    }

    /// Nur für Tests: Besitz-/Zustandsblick.
    #[doc(hidden)]
    pub async fn debug_state(&self) -> Value {
        let st = self.st.lock().await;
        json!({
            "owns": st.owns, "ownMode": st.own_mode, "endpointKey": st.endpoint_key,
            "writeDay": { "key": st.write_day.key, "regs": st.write_day.regs },
            "startupResetPending": st.startup_reset_pending,
            "lastMasterWrite": st.last_master_write.map(|d| json!({"mode": d.mode, "cmd": d.cmd, "powerW": d.power_w})),
            "target": st.target.as_ref().map(|t| json!({"setpointW": t.setpoint_w, "source": t.source})),
        })
    }

    /// Nur für Tests: ist eine umgesetzte Vorgabe für den Schreibschutz gemerkt?
    #[doc(hidden)]
    pub async fn debug_hold_applied(&self) -> bool {
        self.st.lock().await.applied.is_some()
    }

    /// Nur für Tests (Node-Spur-Vergleich): ausgewählte Felder von Node `_st` in Node-Form.
    #[doc(hidden)]
    pub async fn debug_st(&self) -> Value {
        let st = self.st.lock().await;
        let dev = |d: &Dev| json!({ "mode": d.mode, "cmd": d.cmd, "powerW": d.power_w, "at": d.at });
        let limit: Map<String, Value> = st
            .limit
            .iter()
            .map(|(k, l)| {
                (
                    k.clone(),
                    json!({ "limited": l.limited, "limitW": opt(l.limit_w), "underSince": opt(l.under_since), "cmdW": num(l.cmd_w),
                            "cmdRaisedAt": opt(l.cmd_raised_at), "lastSampleAt": num(l.last_sample_at), "judgedAt": opt(l.judged_at) }),
                )
            })
            .collect();
        json!({
            "owns": st.owns,
            "ownMode": st.own_mode,
            "target": st.target.as_ref().map(|t| json!({ "setpointW": num(t.setpoint_w), "source": t.source, "at": t.at, "monoAt": num(t.mono_at),
                "noGridCharge": t.no_grid_charge, "releaseForFloor": t.release_for_floor, "eosGridCharge": t.eos_grid_charge })),
            "responseMs": opt(st.response_ms),
            "lastMasterWrite": st.last_master_write.as_ref().map(dev),
            "stopConfirmed": st.stop_confirmed,
            "stopConfirmedAt": num(st.stop_confirmed_at),
            "dev": st.dev.as_ref().map(dev),
            "limit": limit,
            "writeDay": { "key": st.write_day.key, "regs": st.write_day.regs },
            "startupResetPending": st.startup_reset_pending,
            "decision": st.decision.as_ref().map(StDecision::to_json),
            "endpointKey": st.endpoint_key,
        })
    }

    /// Nur für Tests (Node-Spur-Vergleich): Eingriffe eines Node-Tests in `_st` nachstellen. Bekannt sind `target`
    /// (nur `null`), `responseMs`, `writeDay`, `owns`, `ownMode`, `dev` (nur `null`), `stopConfirmed`, `stopConfirmedAt`.
    /// Gibt die Felder zurück, die nicht nachgestellt werden konnten.
    #[doc(hidden)]
    pub async fn debug_set(&self, patch: &Value) -> Vec<String> {
        let mut st = self.st.lock().await;
        let mut rest = Vec::new();
        let Some(m) = patch.as_object() else { return rest };
        for (k, v) in m {
            match (k.as_str(), v) {
                ("target", Value::Null) => st.target = None,
                ("dev", Value::Null) => st.dev = None,
                ("responseMs", v) => st.response_ms = v.as_f64(),
                ("owns", Value::Bool(b)) => st.owns = *b,
                ("ownMode", v) => st.own_mode = v.as_u64().and_then(|x| u16::try_from(x).ok()),
                ("stopConfirmed", Value::Bool(b)) => st.stop_confirmed = *b,
                ("stopConfirmedAt", v) => st.stop_confirmed_at = v.as_f64().unwrap_or(0.0),
                ("limit", Value::Object(m)) => {
                    st.limit = m
                        .iter()
                        .map(|(k, l)| {
                            let f = |n: &str| l.get(n).and_then(Value::as_f64);
                            (
                                k.clone(),
                                split::LimitEntry {
                                    limited: l.get("limited") == Some(&Value::Bool(true)),
                                    limit_w: f("limitW"),
                                    under_since: f("underSince"),
                                    cmd_w: f("cmdW").unwrap_or(0.0),
                                    cmd_raised_at: f("cmdRaisedAt"),
                                    last_sample_at: f("lastSampleAt").unwrap_or(0.0),
                                    judged_at: f("judgedAt"),
                                },
                            )
                        })
                        .collect();
                }
                ("writeDay", v) => {
                    st.write_day = WriteDay {
                        key: v.get("key").and_then(Value::as_str).map(str::to_string),
                        regs: v
                            .get("regs")
                            .and_then(Value::as_object)
                            .map(|r| r.iter().filter_map(|(k, n)| n.as_u64().map(|n| (k.clone(), n))).collect())
                            .unwrap_or_default(),
                    }
                }
                _ => rest.push(k.clone()),
            }
        }
        if let Ok(mut mi) = self.mirror.lock() {
            mi.owns = st.owns;
            mi.stop_confirmed = st.stop_confirmed;
            mi.stop_confirmed_at = st.stop_confirmed_at;
        }
        rest
    }
}

fn write_day_path(deps: &EmsDeps) -> Option<PathBuf> {
    if deps.is_slave {
        return None;
    }
    deps.state_path.as_ref().map(|p| p.with_file_name("sungrow_ems_writeday.json"))
}

/// Ein laufender Ablauf mit gehaltenem Zustand (Node: der Körper eines `serial(...)`).
pub(crate) struct Run<'a> {
    pub e: &'a SungrowEms,
    pub st: &'a mut St,
}

impl Run<'_> {
    pub fn now(&self) -> i64 {
        self.e.deps.clock.now_ms()
    }
    pub fn mono(&self) -> f64 {
        mono_between(self.e.deps.mono_origin, self.e.deps.clock.mono())
    }
    pub fn cfg(&self) -> dvhub_core::SharedConfig {
        self.e.deps.env.cfg()
    }
    pub fn state(&self) -> Value {
        self.e.deps.env.state()
    }
    pub fn is_slave(&self) -> bool {
        self.e.deps.is_slave
    }
    pub fn slave(&self) -> Option<Arc<SungrowEms>> {
        self.e.deps.slave.clone()
    }
    pub fn push_log(&self, event: &str, data: Value, level: Level) {
        self.e.deps.env.push_log(event, data, level);
    }
    /// Not-Halt aktiv (Node `state.ctrl.discretionaryWritesPaused`); das Tor zählt mit.
    pub fn paused(&self) -> bool {
        is_true(at(&self.state(), &["ctrl", "discretionaryWritesPaused"])) || self.e.deps.gate.is_halted()
    }

    pub fn log_once(&mut self, key: &str, event: &str, data: Value, level: Level) {
        if self.st.log_keys.get(event).map(String::as_str) == Some(key) {
            return;
        }
        self.st.log_keys.insert(event.to_string(), key.to_string());
        self.push_log(event, data, level);
    }

    /// M30 E8: Wiedereintritte ins Portal – erste Meldung sofort, dann höchstens alle 15 min je Ereignis.
    pub fn log_reentry(&mut self, key: &str, event: &str, data: Value) {
        if self.st.log_keys.get(event).map(String::as_str) == Some(key) {
            return;
        }
        let m = self.mono();
        let pm = self.st.portal_marks.entry(event.to_string()).or_insert((None, 0));
        let mut data = data;
        if pm.0.is_none_or(|l| m - l >= 15.0 * 60000.0) {
            if let Value::Object(o) = &mut data {
                o.insert("portal".into(), Value::from(1));
                o.insert("suppressedBefore".into(), Value::from(pm.1));
            }
            *pm = (Some(m), 0);
        } else {
            pm.1 += 1;
        }
        self.log_once(key, event, data, Level::Warn);
    }

    pub fn mark_heartbeat(&mut self) {
        self.st.last_heartbeat_at = self.now();
        self.st.last_heartbeat_mono = self.mono();
    }

    pub fn set_stop_confirmed(&mut self, v: bool) {
        self.st.stop_confirmed = v;
        self.st.stop_confirmed_at = if v { self.mono() } else { 0.0 };
        self.sync_mirror();
    }

    pub fn sync_mirror(&self) {
        if let Ok(mut m) = self.e.mirror.lock() {
            m.owns = self.st.owns;
            m.stop_confirmed = self.st.stop_confirmed;
            m.stop_confirmed_at = self.st.stop_confirmed_at;
            m.release_pending = self.st.release.is_some();
            m.release_next_at = self.st.release.as_ref().map_or(0, |r| r.next_at);
        }
    }

    pub fn set_owns(&mut self, mode: Option<u16>) {
        let owns = mode.is_some();
        if self.st.owns == owns && self.st.own_mode == mode {
            return;
        }
        self.st.owns = owns;
        self.st.own_mode = mode;
        // Neue oder beendete Übernahme (auch Freigabe, Not-Halt, Endpunktwechsel): der Schreibschutz beginnt neu
        // (Codex dev/1.1 P2).
        self.st.applied = None;
        if !owns {
            self.st.last_heartbeat_at = 0;
            self.st.last_heartbeat_mono = 0.0;
            self.st.sent_timeout_s = None;
        }
        self.persist_own_marker();
        self.sync_mirror();
    }

    /// Besitz-Merker auf die Platte (M30 E3 a: Scheitern merken).
    pub fn persist_own_marker(&mut self) {
        let Some(p) = self.e.deps.state_path.clone() else { return };
        let own = self.st.owns.then(|| json!({ "ownMode": self.st.own_mode, "endpointKey": self.st.endpoint_key, "at": self.now() }));
        match self.save_file(&p, own) {
            Ok(()) => self.st.marker_missing = false,
            Err(e) => {
                self.st.marker_missing = self.st.owns;
                self.st.marker_retry_mono = Some(self.mono());
                self.log_once(&e.clone(), "sungrow_ems_state_persist_error", json!({ "error": e }), Level::Warn);
            }
        }
    }

    /// Zustandsdatei atomar ersetzen bzw. löschen (Node `atomicWriteControlState`, 0600). Im Not-Halt nur kurz warten, der Rest im
    /// Hintergrund: die Rücknahme am Gerät geht vor.
    fn save_file(&self, p: &std::path::Path, v: Option<Value>) -> Result<(), String> {
        let gate = &self.e.deps.gate;
        dvhub_core::durable::save(p, v.map(|v| v.to_string().into_bytes()), true, &|| {
            gate.is_halted().then_some(dvhub_core::durable::HALT_WAIT)
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// Node `retryOwnMarker` (ohne /run-Eintrag, SG-1 a): nur die Datei, alle 60 s.
    pub fn retry_own_marker(&mut self, cfg: &Value) {
        if !self.st.marker_missing || !self.st.owns || self.st.own_mode != Some(ems_mode::FORCED) || !self.regular_writes_allowed(cfg) {
            return;
        }
        if self.st.marker_retry_mono.is_some_and(|r| self.mono() - r < 60000.0) {
            return;
        }
        self.persist_own_marker();
    }

    /// Dieselben Sperren wie Tor und Transport: Lese-Modus, Not-Halt, Freigabezustand.
    pub fn regular_writes_allowed(&self, cfg: &Value) -> bool {
        !self.e.deps.env.read_only() && !self.paused() && inverter_release_state(cfg) == "open"
    }

    // --- Fremd/Eigen (M2, H-9) ---------------------------------------------------------------------------------

    pub fn own_wrote_mode(&self, mode: u16, dev: Option<&Dev>) -> bool {
        let (Some(lw), Some(dev)) = (self.st.last_master_write.as_ref(), dev) else { return false };
        if self.is_slave() || lw.mode != mode || dev.mode != mode || lw.cmd != dev.cmd {
            return false;
        }
        !(dev.cmd != ems_cmd::STOP && (f64::from(lw.power_w) - f64::from(dev.power_w)).abs() > 10.0)
    }

    pub fn is_foreign_mode(&self, mode: u16, dev: Option<&Dev>) -> bool {
        if mode == ems_mode::VPP {
            return true;
        }
        if mode == ems_mode::EXTERNAL {
            return !(self.st.owns && self.st.own_mode == Some(ems_mode::EXTERNAL)) && !self.own_wrote_mode(ems_mode::EXTERNAL, dev);
        }
        false
    }

    pub fn needs_adoption(&self, dev: Option<&Dev>, d: &Decision, mode_value: u16) -> bool {
        let Some(dev) = dev else { return false };
        if d.mode != "forced" || (self.st.owns && self.st.own_mode == Some(mode_value)) {
            return false;
        }
        if self.is_slave() {
            return true;
        }
        mode_value == ems_mode::FORCED && dev.mode == ems_mode::FORCED
    }

    pub fn adoption_found(&self, dev: &Dev) -> (Dev, bool) {
        (*dev, !self.is_slave() && self.own_wrote_mode(ems_mode::FORCED, Some(dev)))
    }

    pub fn log_adoption(&self, found: &(Dev, bool), d: &Decision) {
        let (dev, own_last) = found;
        if self.is_slave() && dev.cmd == ems_cmd::STOP {
            return;
        }
        let side = if self.is_slave() { "slave" } else { "master" };
        let power_w = if d.command == Some("stop") { 0.0 } else { d.power_w.unwrap_or(f64::NAN) };
        let who = if self.is_slave() { "Slave" } else { "Master" };
        let what = if self.is_slave() { "Befehl" } else { "Modus 2" };
        self.push_log(
            "sungrow_ems_forced_adopted",
            json!({
                "side": side,
                "found": { "mode": dev.mode, "cmd": dev.cmd, "powerW": dev.power_w },
                "written": { "command": d.command, "powerW": num(power_w) },
                "ownLastWrite": own_last,
                "text": format!("Sungrow {who}: {what} ohne DVhub-Besitz gefunden (Befehl 0x{:x}, {} W) — DVhub übernimmt (H-9) mit eigenem Befehl: {}. Ungewollt? „Sungrow freigeben\" (auch im Not-Halt).", dev.cmd, dev.power_w, describe(d, ems_mode::FORCED)),
            }),
            Level::Warn,
        );
    }

    pub fn foreign_mode_error(&mut self, mode: u16) -> EmsErr {
        self.set_owns(None);
        if self.st.release.is_some() {
            self.release_abandon("foreign_mode", Some(mode));
        }
        let mut e = EmsErr::new("foreign_ems_mode", "sungrow_foreign_ems_mode");
        e.mode = Some(mode);
        e
    }

    // --- Verbindung -------------------------------------------------------------------------------------------

    fn resolve_override(&self) -> Option<Conn> {
        self.e.deps.conn_override.as_ref().and_then(|f| f()).filter(|c| !c.host.is_empty())
    }

    pub fn has_override(&self) -> bool {
        self.resolve_override().is_some()
    }

    pub fn endpoint(&self, conf: &Value) -> Conn {
        if let Some(o) = self.st.conn.clone().or_else(|| self.resolve_override()) {
            let timeout = o.timeout_ms.or_else(|| conf.get("timeoutMs").and_then(Value::as_f64));
            return Conn { timeout_ms: timeout, ..o };
        }
        let port = conf.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(502);
        let unit = conf.get("unitId").and_then(Value::as_u64).and_then(|u| u8::try_from(u).ok()).unwrap_or(1);
        Conn {
            host: conf.get("host").and_then(Value::as_str).unwrap_or("").to_string(),
            port,
            unit_id: unit,
            timeout_ms: conf.get("timeoutMs").and_then(Value::as_f64),
        }
    }

    /// Schlüssel der jetzt konfigurierten Verbindung (Slave: zweiter WR, sonst `victron`).
    fn endpoint_key_now(&self, conn: Option<&Conn>, cfg: &Value) -> String {
        match conn {
            Some(o) => format!("{}:{}:{}", o.host, o.port, o.unit_id),
            None => endpoint_key_of(at(cfg, &["victron"]).unwrap_or(&Value::Null)),
        }
    }

    /// Darf der laufende Ablauf noch regulär schreiben? Node löst das Ziel je Zugriff neu auf; wechselt es mittendrin,
    /// ginge der Befehl an ein Gerät, dessen EMS-Modus nie geprüft wurde. Rücknahmen laufen am festgehaltenen Ziel zu Ende.
    fn check_endpoint(&self, cfg: &Value, neutralize: bool) -> Result<(), EmsErr> {
        // Slave-Instanz ohne zweiten WR: `endpoint` fiele auf den Master zurück.
        if self.is_slave() && self.e.deps.conn_override.is_some() && self.st.conn.is_none() {
            return Err(EmsErr::new("no_second_inverter", "sungrow_no_second_inverter"));
        }
        if !neutralize && self.st.endpoint_key.as_ref().is_some_and(|k| *k != self.endpoint_key_now(self.resolve_override().as_ref(), cfg))
        {
            return Err(EmsErr::new("endpoint_changed", "sungrow_endpoint_changed"));
        }
        Ok(())
    }

    /// Verbindung gewechselt: alles Gemerkte gehört zum alten Gerät.
    pub fn sync_endpoint(&mut self, cfg: &Value) {
        self.st.conn = self.resolve_override();
        let key = self.endpoint_key_now(self.st.conn.as_ref(), cfg);
        if self.st.endpoint_key.as_deref() == Some(key.as_str()) {
            return;
        }
        if self.st.endpoint_key.is_some() && (self.st.owns || self.st.target.is_some()) {
            self.push_log(
                "sungrow_ems_endpoint_changed",
                json!({ "from": self.st.endpoint_key, "to": key, "ownedForced": self.st.owns }),
                if self.st.owns { Level::Warn } else { Level::Info },
            );
        }
        self.st.endpoint_key = Some(key);
        self.st.target = None;
        self.st.dev = None;
        self.set_stop_confirmed(false);
        self.st.slave_check = SlaveCheck::default();
        self.st.master_alone = MasterAlone::default();
        self.st.hb = Hb::default();
        self.st.release = None;
        self.set_owns(None);
        self.sync_mirror();
    }

    // --- Lesen ------------------------------------------------------------------------------------------------

    async fn bus_read(&self, conn: &Conn, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, BusError> {
        let start = self.mono();
        let r = self.e.deps.bus.read(conn, fc, address, quantity).await;
        match &r {
            Ok(_) => self.e.health.record(true, self.mono() - start, "", None),
            Err(err) => self.e.health.record(
                false,
                self.mono() - start,
                &err.message,
                Some(&RequestInfo::read(fc, address, quantity, err.code.clone())),
            ),
        }
        r
    }

    pub fn dev_cached(&self, recheck_ms: f64) -> Option<Dev> {
        let dev = self.st.dev?;
        let age = self.mono() - self.st.dev_mono_at;
        (age >= 0.0 && age < recheck_ms).then_some(dev)
    }

    fn retryable(msg: &str) -> bool {
        let l = msg.to_ascii_lowercase();
        let ex4 =
            l.match_indices("modbus exception 4").any(|(i, _)| !l[i + 18..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
        ex4 || msg.contains("ECONNRESET")
            || l.contains("modbus timeout")
            || msg.contains("ETIMEDOUT")
            || l.contains("econnreset")
            || l.contains("etimedout")
    }

    /// Kontroll-Register 13050–13052 lesen (N2: bis zu 2 Wiederholungen bei transienten Fehlern).
    pub async fn read_device(&mut self, conf: &Value) -> Result<Dev, EmsErr> {
        let mut last: Option<BusError> = None;
        let conn = self.endpoint(conf);
        for attempt in 0..=EMS_READ_RETRIES {
            let r = self.bus_read(&conn, 3, EMS_BLOCK_ADDRESS, 3).await;
            let r = r.and_then(|regs| if regs.len() < 3 { Err(BusError::new("EMS-Register: unvollständige Antwort")) } else { Ok(regs) });
            match r {
                Ok(regs) => {
                    let dev = Dev { mode: regs[0], cmd: regs[1], power_w: regs[2], at: self.now() };
                    self.st.dev = Some(dev);
                    self.st.dev_mono_at = self.mono();
                    self.st.read_reset_streak = 0;
                    return Ok(dev);
                }
                Err(e) => {
                    let retry = attempt < EMS_READ_RETRIES && Self::retryable(&e.message);
                    last = Some(e);
                    if retry {
                        self.st.read_reset_streak += 1;
                        if self.st.read_reset_streak >= 3 {
                            let streak = self.st.read_reset_streak;
                            self.log_once(
                                "reset-hint",
                                "sungrow_ems_read_reset_streak",
                                json!({ "streak": streak, "text": "Mehrfach abgebrochene Modbus-Lesevorgänge am Sungrow — steht ein anderer Modbus-Client auf dem Gerät? (WiNet-S/Logger erlaubt meist nur einen.)" }),
                                Level::Warn,
                            );
                        }
                        (self.e.deps.sleep)(250).await;
                        continue;
                    }
                    break;
                }
            }
        }
        let msg = last.map_or_else(|| "undefined".to_string(), |e| e.message);
        Err(EmsErr::new("ems_read_error", format!("EMS-Register (13050–13052) lesen fehlgeschlagen: {msg}")))
    }

    /// Betriebszustand (Doku 13000, FC 4) mit derselben Wiederholung.
    pub async fn read_running_state(&mut self, conf: &Value) -> Result<u16, EmsErr> {
        let mut last: Option<BusError> = None;
        let conn = self.endpoint(conf);
        for attempt in 0..=EMS_READ_RETRIES {
            let r = self.bus_read(&conn, 4, wire(13000), 1).await;
            match r.and_then(|rs| rs.first().copied().ok_or_else(|| BusError::new("Betriebszustand 13000: unvollständige Antwort"))) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    let retry = attempt < EMS_READ_RETRIES && Self::retryable(&e.message);
                    last = Some(e);
                    if retry {
                        (self.e.deps.sleep)(250).await;
                        continue;
                    }
                    break;
                }
            }
        }
        let msg = last.map_or_else(|| "undefined".to_string(), |e| e.message);
        Err(EmsErr::new("ems_read_error", format!("Betriebszustand 13000 lesen fehlgeschlagen: {msg}")))
    }

    /// Herzschlag-Register vorhanden? Einmal je Verbindung (Feld #3: immer Menge 2).
    pub async fn heartbeat_supported(&mut self, conf: &Value) -> Result<bool, EmsErr> {
        if self.st.hb.key == self.st.endpoint_key
            && self.st.hb.key.is_some()
            && let Some(s) = self.st.hb.supported
        {
            return Ok(s);
        }
        let conn = self.endpoint(conf);
        let supported = match self.bus_read(&conn, 3, HEARTBEAT_ADDR, 2).await {
            Ok(regs) => regs.first().is_some_and(|w| *w != 0xffff),
            Err(e) => {
                if !(e.message.starts_with("modbus exception 1") || e.message.starts_with("modbus exception 2"))
                    || e.message.chars().nth(18).is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    return Err(EmsErr::new("bus_error", e.message));
                }
                false
            }
        };
        self.st.hb = Hb {
            key: self.st.endpoint_key.clone(),
            supported: Some(supported),
            working_fc: None,
            working_fc_set: false,
            device_managed: false,
        };
        if !supported {
            self.push_log(
                "sungrow_ems_heartbeat_unsupported",
                json!({ "text": "Sungrow kennt das Herzschlag-Register 13080 nicht (Firmware zu alt) — External EMS nicht möglich, DVhub steuert den Akku nicht. Firmware aktualisieren oder bewusst „Forced mode“ wählen." }),
                Level::Warn,
            );
        }
        Ok(supported)
    }

    // --- Schreiben (nur durchs Tor) ---------------------------------------------------------------------------

    /// Verbindung dieses WR als Richtlinie beim Tor anmelden (Punkte aus `sungrow_policies()`, `write.conn` = Ziel),
    /// nur wenn sie sich geändert hat. Master und Slave haben verschiedene Hosts; der Roh-Register-Weg des Tors nimmt
    /// Host/Port/Unit aus `write.conn` (Abweichung P07-1).
    async fn sync_gate_policies(&mut self, device: &str, conn: &Conn) {
        let key = format!("{}:{}:{}:{:?}", conn.host, conn.port, conn.unit_id, conn.timeout_ms);
        if self.st.gate_conn_key.as_deref() == Some(key.as_str()) {
            return;
        }
        let all = dvhub_gate::sungrow_policies();
        let mut points = BTreeMap::new();
        for (d, p) in all.keys() {
            let Some(pol) = all.get(&d, &p).filter(|_| d == device) else { continue };
            let mut pol = pol.clone();
            pol.write = Some(dvhub_config::profile::WriteConf {
                conn: dvhub_config::profile::Conn {
                    host: Some(conn.host.clone()).filter(|h| !h.is_empty()),
                    port: Some(conn.port),
                    unit_id: Some(conn.unit_id),
                    timeout_ms: conn.timeout_ms.filter(|t| t.is_finite() && *t > 0.0).map(|t| t as u64),
                },
                ..Default::default()
            });
            points.insert(p, pol);
        }
        if self.e.deps.gate.set_device_policies(device, points).await.is_ok() {
            self.st.gate_conn_key = Some(key);
        }
    }

    /// Ein Register schreiben – über das Schreibtor (Node `submitReg`).
    pub async fn submit_reg(&mut self, conf: &Value, address: u16, value: u16, o: SubmitOpts) -> Result<(), EmsErr> {
        let cfg = self.cfg();
        let ws_ok = at(&cfg, &["writeSafety", "ok"]).and_then(Value::as_bool);
        let ws_reason =
            at(&cfg, &["writeSafety", "reason"]).and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("config_invalid").to_string();
        let manual = o.manual_release.as_deref().is_some_and(|s| !s.is_empty());
        // Schreibfreigabe des Tors aus derselben Quelle, vor jeder Einreichung neu gesetzt (Node `gate.setRelease`).
        let device = if self.is_slave() { SUNGROW_SLAVE } else { SUNGROW_MASTER };
        self.e.deps.gate.set_release(
            device,
            dvhub_gate::ReleaseState::from_write_safety(ws_ok, at(&cfg, &["writeSafety", "reason"]).and_then(Value::as_str)),
        );
        if ws_ok == Some(false) {
            let halt_pass = o.neutralize && self.paused();
            if !(inverter_release_state(&cfg) == "profileInvalid" && (manual || halt_pass)) {
                if self.st.write_unsafe_alarm.as_deref() != Some(ws_reason.as_str()) {
                    self.st.write_unsafe_alarm = Some(ws_reason.clone());
                    self.push_log(
                        "sungrow_write_blocked_config_unsafe",
                        json!({ "reason": ws_reason, "manufacturer": at(&cfg, &["writeSafety", "manufacturer"]).cloned().unwrap_or(Value::Null) }),
                        Level::Error,
                    );
                }
                return Err(EmsErr::new("config_unsafe", format!("config_unsafe_{ws_reason}")));
            }
        } else if self.st.write_unsafe_alarm.is_some() {
            self.st.write_unsafe_alarm = None;
        }
        if self.paused() && !o.neutralize {
            return Err(EmsErr::new("emergency_stop_active", "emergency_stop_active"));
        }
        self.check_endpoint(&cfg, manual || o.neutralize)?;
        let own_before = if self.st.owns { self.st.own_mode } else { None };
        if let Some(m) = o.claim_mode {
            self.set_owns(Some(m));
        }
        // Node: `GATE_POINT[address] ?? reg${address}` – auch der Herzschlag mit FC 16 ist der Punkt `heartbeat`.
        let point = gate_point(address).map_or_else(|| format!("reg{address}"), str::to_string);
        self.st.gate_seq += 1;
        let kind = if manual || o.neutralize {
            Kind::Neutralize
        } else if address == HEARTBEAT_ADDR {
            Kind::Heartbeat
        } else if o.keepalive {
            Kind::Keepalive
        } else {
            Kind::Write
        };
        let action = if manual {
            Action::ManualForceRelease
        } else if o.neutralize {
            Action::HaltNeutralize
        } else if o.keepalive {
            Action::Keepalive
        } else {
            Action::Command
        };
        let op = GateOp {
            device: device.to_string(),
            point,
            value: EngValue::Number(f64::from(value)),
            requested: None,
            source: "sungrow-ems".into(),
            kind,
            action,
            lease: None,
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: if manual { Loop::Event } else { Loop::Eval }, seq: self.st.gate_seq },
            step: 0,
            rule_id: None,
            confirmed_by: if manual { o.manual_release.clone() } else { None },
        };
        // Roh-Register-Weg wie Node (`op.legacy = { sink: gateDevice, fn, args: [{ ...endpoint(conf), address, value }] }`):
        // die Verbindung meldet `sync_gate_policies` als Richtlinie an, das Tor nimmt sie von dort (P07-1).
        let conn = self.endpoint(conf);
        self.sync_gate_policies(device, &conn).await;
        let wire = LegacyWire {
            func: if o.fc == 16 { LegacyFn::WriteRegisters } else { LegacyFn::WriteSingle },
            address: address.into(),
            words: vec![value],
            unit: Some(conn.unit_id),
            target: Some(dvhub_core::LegacyTarget {
                host: conn.host.clone(),
                port: Some(conn.port),
                timeout_ms: conn.timeout_ms.filter(|t| t.is_finite() && *t > 0.0).map(|t| t as u64),
            }),
        };
        let start = self.mono();
        let res = self.e.deps.gate.submit_legacy(op, wire, None).await;
        let elapsed = self.mono() - start;
        let fc = o.fc;
        let err = match res.outcome {
            Outcome::Ok => None,
            Outcome::BlockedReadonly => {
                let msg = format!("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc={fc})");
                self.e.health.record(false, 0.0, &msg, Some(&RequestInfo::write(fc, address, value, Some("DVHUB_READ_ONLY".into()))));
                let mut e = EmsErr::new("DVHUB_READ_ONLY", msg);
                e.cause_code = Some("DVHUB_READ_ONLY".into());
                Some(e)
            }
            Outcome::Error => {
                let msg = match res.exception_code {
                    Some(c) => format!("modbus exception {c}"),
                    None => res.error.clone().unwrap_or_else(|| "modbus error".into()),
                };
                self.e.health.record(false, elapsed, &msg, Some(&RequestInfo::write(fc, address, value, None)));
                Some(EmsErr::new("write_error", msg))
            }
            other => {
                let detail = res.detail.clone().or(res.reason.clone()).unwrap_or_default();
                Some(EmsErr::new(
                    "gate_blocked",
                    format!("gate_blocked: {} {} {}", outcome_name(other), res.blocked_by.unwrap_or(""), detail).trim().to_string(),
                ))
            }
        };
        if let Some(mut e) = err {
            if let Some(claim) = o.claim_mode
                && own_before != Some(claim)
                && (e.code == "DVHUB_READ_ONLY" || e.code == "gate_blocked")
            {
                self.set_owns(own_before);
            }
            e.ems_address.get_or_insert(address);
            e.ems_value.get_or_insert(value);
            return Err(e);
        }
        self.e.health.record(true, elapsed, "", None);
        self.count_write(address);
        Ok(())
    }

    // --- Tages-Schreibzähler (Punkt 2, A2, E4 b) --------------------------------------------------------------

    pub fn write_day_bucket(&mut self) -> &WriteDay {
        let key = (self.e.deps.day_key)(self.now());
        if self.st.write_day.key.as_deref() != Some(key.as_str()) {
            self.st.write_day = WriteDay { key: Some(key.clone()), regs: BTreeMap::new() };
            self.st.write_day_unsaved_mono = None;
        }
        if !self.st.write_day_merged {
            let cfg = self.cfg();
            if at(&cfg, &["victron", "host"]).is_some_and(|h| dvhub_config::js::truthy(Some(h))) {
                self.st.write_day_merged = true;
                if let Some(m) = self.e.deps.write_day_mirror.clone() {
                    let ek = endpoint_key_of(at(&cfg, &["victron"]).unwrap_or(&Value::Null));
                    for (a, n) in m.load(&ek, &key) {
                        if n <= self.st.write_day.regs.get(&a).copied().unwrap_or(0) {
                            continue;
                        }
                        self.st.write_day.regs.insert(a, n);
                        self.st.write_day_unsaved_mono = Some(self.mono());
                    }
                }
            }
        }
        &self.st.write_day
    }

    fn save_write_day(&mut self) {
        let Some(p) = write_day_path(&self.e.deps) else { return };
        let b = &self.st.write_day;
        match self.save_file(&p, Some(json!({ "key": b.key, "regs": b.regs }))) {
            Ok(()) => self.st.write_day_unsaved_mono = None,
            Err(e) => {
                self.st.write_day_unsaved_mono = Some(self.mono());
                self.log_once(&e.clone(), "sungrow_ems_writeday_persist_error", json!({ "error": e }), Level::Warn);
            }
        }
    }

    pub fn retry_write_day(&mut self) {
        if self.e.deps.env.read_only() || self.st.write_day_unsaved_mono.is_none_or(|u| self.mono() - u < 60000.0) {
            return;
        }
        self.write_day_bucket();
        if self.st.write_day_unsaved_mono.is_some() {
            self.save_write_day();
        }
    }

    fn count_write(&mut self, address: u16) {
        self.write_day_bucket();
        *self.st.write_day.regs.entry(address.to_string()).or_insert(0) += 1;
        if write_day_path(&self.e.deps).is_some() && address == EMS_MODE_ADDR {
            self.save_write_day();
            if let (Some(m), Some(ek), Some(key)) =
                (self.e.deps.write_day_mirror.clone(), self.st.endpoint_key.clone(), self.st.write_day.key.clone())
            {
                m.save(&ek, &key, &self.st.write_day.regs);
            }
        }
    }

    pub fn mode_budget_left(&mut self) -> i64 {
        let n = self.write_day_bucket().regs.get(&EMS_MODE_ADDR.to_string()).copied().unwrap_or(0);
        MODE_WRITES_PER_DAY - i64::try_from(n).unwrap_or(i64::MAX)
    }

    fn update_response_ms(&mut self, ms: f64) {
        if !ms.is_finite() || ms < 0.0 {
            return;
        }
        self.st.response_ms = Some(match self.st.response_ms {
            None => ms,
            Some(r) => dvhub_types::js::math_round(0.7 * r + 0.3 * ms),
        });
    }

    pub fn configured_regulate_ms(&self, cfg: &Value) -> f64 {
        sungrow_configured_regulate_ms(cfg, self.is_slave())
    }

    /// Adaptiver Regeltakt (Punkt 2/E, M7b).
    pub fn adaptive_regulate_ms(&self, cfg: &Value) -> f64 {
        let fixed = self.configured_regulate_ms(cfg);
        let rt = self.e.health.response_ms().or(self.st.response_ms);
        if fixed.is_finite() && fixed > 0.0 {
            let want = REGULATE_MAX_MS.min(REGULATE_FIXED_MIN_MS.max(dvhub_types::js::math_round(fixed)));
            if let Some(rt) = rt
                && rt > want
            {
                return REGULATE_MAX_MS.min(dvhub_types::js::math_round(rt));
            }
            return want;
        }
        if let Some(rt) = rt.filter(|r| *r > 0.0) {
            return REGULATE_MAX_MS.min(REGULATE_MIN_MS.max(dvhub_types::js::math_round(rt * 2.0)));
        }
        REGULATE_MAX_MS
    }

    /// M22: Register (Doku), Draht-Adresse, Wert und Fehlerart eines abgelehnten Writes.
    pub fn write_error_info(e: &EmsErr) -> Map<String, Value> {
        let k = classify_modbus_error(
            &e.message,
            // Node `e?.code`: die Kennung der Senke/des Busses, sonst DVhubs eigene (readback_mismatch, gate_blocked …).
            // bus_error/write_error gibt es nur in Rust (Node-Fehler ohne code).
            e.cause_code.as_deref().or(Some(e.code).filter(|c| !matches!(*c, "bus_error" | "write_error" | ""))),
        );
        let mut m = Map::new();
        m.insert("register".into(), e.ems_address.map_or(Value::Null, |a| Value::from(u32::from(a) + 1)));
        m.insert("wireAddress".into(), e.ems_address.map_or(Value::Null, Value::from));
        m.insert("value".into(), e.ems_value.map_or(Value::Null, Value::from));
        m.insert("kind".into(), Value::from(k.kind));
        m.insert("code".into(), k.code);
        m
    }

    // --- Herzschlag --------------------------------------------------------------------------------------------

    async fn neutralize_heartbeat_failure(&mut self, conf: &Value, hb_read: Option<u16>, heartbeat_s: u16) -> EmsErr {
        let _ = async {
            self.submit_reg(conf, EMS_CMD_ADDR, ems_cmd::STOP, SubmitOpts::neutralize()).await?;
            self.submit_reg(conf, EMS_MODE_ADDR, ems_mode::SELF, SubmitOpts::neutralize()).await?;
            self.st.dev = None;
            self.read_device(conf).await.map(|_| ())
        }
        .await;
        self.set_owns(None);
        self.st.hb = Hb {
            key: self.st.endpoint_key.clone(),
            supported: Some(false),
            working_fc: None,
            working_fc_set: false,
            device_managed: false,
        };
        let ist = hb_read.map_or_else(|| "NaN".to_string(), |v| v.to_string());
        self.log_once(
            "hb-mismatch",
            "sungrow_ems_heartbeat_unsupported",
            json!({
                "soll": heartbeat_s, "ist": hb_read,
                "text": format!("Sungrow übernimmt den External-EMS-Herzschlag (13080) nicht (geschrieben {heartbeat_s} s, gelesen {ist} s) — der Rückfall-Schutz griffe nicht. DVhub steuert den Akku NICHT über External EMS. Firmware/Doku prüfen oder „Forced mode\" wählen."),
            }),
            Level::Warn,
        );
        EmsErr::new(
            "heartbeat_mismatch",
            format!("Herzschlag nicht übernommen (Soll {heartbeat_s} s, Ist {ist}) — External EMS abgebrochen, zurück in Self-consumption"),
        )
    }

    async fn apply_heartbeat(
        &mut self,
        conf: &Value,
        heartbeat_s: u16,
        opt: SubmitOpts,
        write_fc: Option<u8>,
        accept_device_s: u16,
    ) -> Result<(), EmsErr> {
        let order: Vec<u8> = match (write_fc, self.st.hb.working_fc) {
            (Some(fc), _) => vec![fc],
            (None, Some(w)) => vec![w, if w == 6 { 16 } else { 6 }],
            (None, None) => vec![6, 16],
        };
        let mut last: Option<u16> = None;
        for fc in order {
            self.submit_reg(conf, HEARTBEAT_ADDR, heartbeat_s, SubmitOpts { fc, keepalive: true, ..opt.clone() }).await?;
            let conn = self.endpoint(conf);
            let hb = self.bus_read(&conn, 3, HEARTBEAT_ADDR, 2).await.map_err(|e| EmsErr::new("bus_error", e.message))?;
            let hb_read = hb.first().copied();
            last = hb_read;
            let ok = hb_read.is_some_and(|v| i32::from(v) <= i32::from(heartbeat_s) && i32::from(v) >= i32::from(heartbeat_s) - 3);
            if ok {
                self.st.hb = Hb {
                    key: self.st.endpoint_key.clone(),
                    supported: Some(true),
                    working_fc: Some(fc),
                    working_fc_set: true,
                    device_managed: false,
                };
                self.st.sent_timeout_s = Some(heartbeat_s);
                self.mark_heartbeat();
                self.log_once(
                    &format!("hb-fc-{fc}"),
                    "sungrow_ems_heartbeat_fc",
                    json!({ "fc": fc, "heartbeatS": heartbeat_s }),
                    Level::Info,
                );
                return Ok(());
            }
        }
        if accept_device_s > 0
            && let Some(dev_hb) = last.filter(|v| *v > 0 && *v <= accept_device_s)
        {
            self.st.hb = Hb {
                key: self.st.endpoint_key.clone(),
                supported: Some(true),
                working_fc: None,
                working_fc_set: true,
                device_managed: true,
            };
            self.st.sent_timeout_s = Some(dev_hb);
            self.mark_heartbeat();
            self.log_once(
                    &format!("hb-device-{dev_hb}"),
                    "sungrow_ems_heartbeat_device_managed",
                    json!({
                        "deviceS": dev_hb, "acceptS": accept_device_s,
                        "text": format!("Sungrow übernimmt keinen geschriebenen Herzschlag — DVhub fährt External EMS mit dem geräteeigenen Wert ({dev_hb} s). Der Rückfall dauert bei einem Ausfall entsprechend länger. Am Gerät prüfen."),
                    }),
                    Level::Warn,
                );
            return Ok(());
        }
        Err(self.neutralize_heartbeat_failure(conf, last, heartbeat_s).await)
    }

    /// Gewünschten Zustand schreiben (nur was abweicht; `force_all`: alles) und zurücklesen (Node `writeDecision`).
    pub async fn write_decision(&mut self, conf: &Value, d: &Decision, w: WriteOpts) -> Result<Dev, EmsErr> {
        let dev = match self.st.dev {
            Some(d) => d,
            None => self.read_device(conf).await?,
        };
        let foreign = if self.is_slave() { dev.mode == ems_mode::VPP } else { self.is_foreign_mode(dev.mode, Some(&dev)) };
        if foreign {
            return Err(self.foreign_mode_error(dev.mode));
        }
        let write_started = self.now();
        if d.mode == "self" {
            let opt = SubmitOpts { neutralize: w.neutralize, ..SubmitOpts::default() };
            if dev.cmd != ems_cmd::STOP {
                self.submit_reg(conf, EMS_CMD_ADDR, ems_cmd::STOP, opt.clone()).await?;
            }
            if !self.is_slave() && dev.mode != ems_mode::SELF {
                self.submit_reg(conf, EMS_MODE_ADDR, ems_mode::SELF, opt).await?;
            }
        } else {
            let opt = SubmitOpts { neutralize: w.neutralize, claim_mode: Some(w.mode_value), ..SubmitOpts::default() };
            let cmd = d.command.and_then(cmd_by_name).unwrap_or(ems_cmd::STOP);
            self.set_stop_confirmed(false);
            let power = d.power_w.unwrap_or(0.0);
            if d.command != Some("stop") && (w.force_all || w.adopt || f64::from(dev.power_w) != power) {
                self.submit_reg(conf, EMS_POWER_ADDR, js_u16(power), opt.clone()).await?;
            }
            if w.force_all || w.adopt || dev.cmd != cmd {
                self.submit_reg(conf, EMS_CMD_ADDR, cmd, opt.clone()).await?;
            }
            let need_hb = !self.is_slave() && w.mode_value == ems_mode::EXTERNAL && (w.force_all || dev.mode != w.mode_value);
            let hb_s = w.heartbeat_s.unwrap_or(30);
            if need_hb && !w.heartbeat_after_mode {
                self.apply_heartbeat(conf, hb_s, opt.clone(), w.heartbeat_write_fc, w.accept_device_heartbeat_s).await?;
            }
            if !self.is_slave() && (w.force_all || dev.mode != w.mode_value) {
                self.submit_reg(conf, EMS_MODE_ADDR, w.mode_value, opt.clone()).await?;
            }
            if need_hb && w.heartbeat_after_mode {
                self.apply_heartbeat(conf, hb_s, opt, w.heartbeat_write_fc, w.accept_device_heartbeat_s).await?;
            }
        }
        self.st.dev = None;
        let mut back = self.read_device(conf).await?;
        let rt = (self.now() - write_started) as f64;
        self.update_response_ms(rt);
        // Nachfrist: Ein träges Gerät zeigt den Befehl erst kurz danach.
        for ms in [200u64, 400, 900] {
            // Ein Not-Halt wartet nicht; `write_guard` aus = Abgleich mit den Node-Aufzeichnungen.
            if !self.e.deps.write_guard || self.paused() || ems_matches(Some(&back), d, 10.0, w.mode_value, self.is_slave()) {
                break;
            }
            (self.e.deps.sleep)(ms).await;
            self.st.dev = None;
            back = self.read_device(conf).await?;
        }
        if !ems_matches(Some(&back), d, 10.0, w.mode_value, self.is_slave()) {
            return Err(EmsErr::new(
                "readback_mismatch",
                format!(
                    "EMS-Rücklesung weicht ab (Soll {}, Ist Modus {}, Befehl 0x{:x}, {} W)",
                    describe(d, w.mode_value),
                    back.mode,
                    back.cmd,
                    back.power_w
                ),
            ));
        }
        if !self.is_slave() {
            self.st.last_master_write = Some(Dev { at: self.now(), ..back });
        }
        if !self.is_slave() && d.mode == "forced" {
            self.st.entry_deferred = EntryDeferred::default();
            if let Some(p) = self.st.reentry_log_pending.take() {
                let text = reentry_text(&p.cause);
                self.log_reentry(
                    &format!("reentry-{}", p.count),
                    "sungrow_ems_reentry",
                    json!({ "count1h": p.count, "cause": p.cause, "watchdogAgeMs": Value::Null, "text": text }),
                );
            }
        }
        if d.mode == "self" {
            self.set_owns(None);
            self.set_stop_confirmed(true);
            if self.st.release.is_some() {
                self.release_completed(&d.reason.clone());
            }
        }
        Ok(back)
    }

    /// Messwerte für den Regler (Node `telemetry(cfg, opts)`).
    pub fn telemetry(&self, cfg: &Value, state: &Value, max_age_ms: f64) -> Telemetry {
        let t = self.now() as f64;
        let m = meter_import(state, cfg, t, max_age_ms, self.mono());
        let v = state.get("victron").cloned().unwrap_or(Value::Null);
        let fresh = |field: &str| -> Option<f64> {
            let at_ = crate::sungrow::util::num_or0(at(&v, &["fieldUpdatedAt", field]));
            let val = v.get(field);
            (at_ > 0.0 && t - at_ <= max_age_ms && fin_loose(val)).then(|| dvhub_config::js::to_number(val))
        };
        let untrusted = is_true(at(&v, &["freeze", "active"])) || is_true(at(&v, &["sourceMismatch", "active"]));
        let keep = |x: Option<f64>| if untrusted { None } else { x };
        Telemetry {
            grid_import_w: keep(m),
            battery_w: keep(fresh("batteryPowerW")),
            pv_w: keep(fresh("pvPowerW")),
            load_w: keep(fresh("selfConsumptionW")),
        }
    }

    /// Schreiben nur an ein erkanntes, unterstütztes Gerät an genau dieser Verbindung (Node `deviceGate`).
    pub fn device_gate(&self, cfg: &Value, state: &Value) -> Option<&'static str> {
        let d = at(state, &["victron", "device"]);
        let Some(d) = d.filter(|d| d.is_object()) else { return Some("sungrow_device_not_identified") };
        if d.get("vendor").and_then(Value::as_str) != Some("sungrow") {
            return Some("sungrow_device_not_identified");
        }
        let key = endpoint_key_of(at(cfg, &["victron"]).unwrap_or(&Value::Null));
        if d.get("endpointKey").and_then(Value::as_str) != Some(key.as_str()) {
            return Some("sungrow_device_not_identified");
        }
        if !is_true(d.get("supported")) {
            return Some("sungrow_device_not_supported");
        }
        None
    }

    // --- Status ------------------------------------------------------------------------------------------------

    pub fn status_decision(&self) -> Value {
        let Some(d) = &self.st.decision else { return Value::Null };
        let a = &self.st.master_alone;
        if self.is_slave() || !a.active || a.at != Some(d.at) || d.d.mode == "self" {
            return d.to_json();
        }
        let cfg = self.cfg();
        let mut j = d.to_json();
        if let Value::Object(o) = &mut j {
            o.insert(
                "masterAlone".into(),
                json!({
                    "reason": "slave_unconfirmed", "since": a.alone_since_wall, "slaveUnconfirmedSince": a.since_wall,
                    "afterMin": num(dvhub_types::js::math_round(sungrow_master_alone_after_ms(&cfg) / 60000.0)), "error": a.error,
                }),
            );
        }
        j
    }

    /// Status nach `state.ctrl[statusKey]` (Node `publish()`).
    pub fn publish(&mut self) {
        let cfg = self.cfg();
        let ctl = resolve_sungrow_control(&cfg);
        let mono = self.mono();
        let fallback_count = self.st.fallback_times.iter().filter(|x| mono - **x < 60000.0).count();
        self.write_day_bucket();
        let r = |a: u16| self.st.write_day.regs.get(&a.to_string()).copied().unwrap_or(0);
        let writes_today = json!({ "mode13050": r(EMS_MODE_ADDR), "cmd13051": r(EMS_CMD_ADDR), "power13052": r(EMS_POWER_ADDR), "heartbeat13080": r(HEARTBEAT_ADDR) });
        let budget = self.mode_budget_left();
        let mut s = Map::new();
        s.insert("controlMode".into(), Value::from(ctl.mode));
        s.insert("heartbeatTimeoutS".into(), Value::from(ctl.heartbeat_timeout_s));
        s.insert("heartbeatSupported".into(), self.st.hb.supported.map_or(Value::Null, Value::from));
        s.insert("heartbeatWriteFc".into(), ctl.heartbeat_write_fc.map_or(Value::Null, Value::from));
        if self.st.hb.working_fc_set {
            s.insert("heartbeatWorkingFc".into(), self.st.hb.working_fc.map_or(Value::Null, Value::from));
        }
        s.insert("heartbeatDeviceManaged".into(), Value::from(self.st.hb.device_managed));
        s.insert("heartbeatSentS".into(), self.st.sent_timeout_s.map_or(Value::Null, Value::from));
        s.insert("keepaliveRegister".into(), Value::from(ctl.keepalive_register));
        s.insert(
            "deviceFallbackAfterS".into(),
            if self.st.last_fallback_after_s > 0.0 { num(self.st.last_fallback_after_s) } else { Value::Null },
        );
        if !self.is_slave() {
            // SG-1 a: ohne Box-Watchdog kein Forced-Schutz-Block (Node `forcedGuardStatus()` → null).
            s.insert("forcedGuard".into(), Value::Null);
        }
        s.insert("deviceFallbackCount60s".into(), Value::from(fallback_count));
        s.insert(
            "lastHeartbeatAt".into(),
            if self.st.last_heartbeat_at != 0 { Value::from(self.st.last_heartbeat_at) } else { Value::Null },
        );
        s.insert(
            "regulateEveryMs".into(),
            if self.is_slave() { opt(self.st.driven_regulate_ms) } else { num(self.adaptive_regulate_ms(&cfg)) },
        );
        s.insert("regulateFollowsMaster".into(), Value::from(self.is_slave()));
        s.insert("regulateConfiguredMs".into(), num(self.configured_regulate_ms(&cfg)));
        s.insert("health".into(), self.e.health.snapshot());
        s.insert("responseMs".into(), opt(self.e.health.response_ms().or(self.st.response_ms)));
        s.insert("writesToday".into(), writes_today);
        s.insert("modeBudgetLeft".into(), Value::from(budget));
        s.insert("socFloorBufferPct".into(), num(sungrow_soc_floor_buffer_pct(&cfg)));
        s.insert(
            "target".into(),
            self.st.target.as_ref().map_or(
                Value::Null,
                |t| json!({ "setpointW": num(t.setpoint_w), "source": t.source, "at": t.at, "noGridCharge": t.no_grid_charge }),
            ),
        );
        s.insert(
            "device".into(),
            self.st.dev.map_or(Value::Null, |d| json!({ "mode": d.mode, "cmd": d.cmd, "powerW": d.power_w, "at": d.at })),
        );
        s.insert("decision".into(), self.status_decision());
        s.insert("owns".into(), Value::from(self.st.owns));
        s.insert("ownMode".into(), self.st.own_mode.map_or(Value::Null, Value::from));
        s.insert("error".into(), self.st.error.clone().map_or(Value::Null, Value::from));
        if let Some(rel) = self.release_status(&cfg) {
            s.insert("release".into(), rel);
        }
        let v = Value::Object(s);
        if let Ok(mut p) = self.e.published.lock() {
            *p = v.clone();
        }
        self.sync_mirror();
        self.e.deps.env.publish(&self.e.status_key, v);
    }

    pub fn current_conf(&self) -> Option<Value> {
        let cfg = self.cfg();
        if !self.e.deps.bus.is_modbus() {
            return None;
        }
        sungrow_ems_conf(&cfg).cloned()
    }

    pub fn opts(&self) -> crate::sungrow::EmsOptions {
        let cfg = self.cfg();
        resolve_sungrow_ems_options(sungrow_ems_conf(&cfg))
    }
}

/// Optionen eines Register-Writes (Node `submitReg(..., { neutralize, claimMode, fc, keepalive, manualRelease })`).
#[derive(Debug, Clone)]
pub(crate) struct SubmitOpts {
    pub neutralize: bool,
    pub claim_mode: Option<u16>,
    pub fc: u8,
    pub keepalive: bool,
    pub manual_release: Option<String>,
}

impl Default for SubmitOpts {
    fn default() -> Self {
        Self { neutralize: false, claim_mode: None, fc: 6, keepalive: false, manual_release: None }
    }
}

impl SubmitOpts {
    pub fn neutralize() -> Self {
        Self { neutralize: true, ..Self::default() }
    }
}

/// Optionen von `writeDecision`.
#[derive(Debug, Clone)]
pub(crate) struct WriteOpts {
    pub neutralize: bool,
    pub mode_value: u16,
    pub heartbeat_s: Option<u16>,
    pub force_all: bool,
    pub adopt: bool,
    pub heartbeat_after_mode: bool,
    pub heartbeat_write_fc: Option<u8>,
    pub accept_device_heartbeat_s: u16,
}

impl Default for WriteOpts {
    fn default() -> Self {
        Self {
            neutralize: false,
            mode_value: ems_mode::FORCED,
            heartbeat_s: None,
            force_all: false,
            adopt: false,
            heartbeat_after_mode: true,
            heartbeat_write_fc: None,
            accept_device_heartbeat_s: 0,
        }
    }
}

impl WriteOpts {
    pub fn from_ctl(ctl: &Control) -> Self {
        Self {
            mode_value: ctl.mode_value,
            heartbeat_s: Some(ctl.heartbeat_timeout_s),
            heartbeat_after_mode: ctl.heartbeat_after_mode,
            heartbeat_write_fc: ctl.heartbeat_write_fc,
            accept_device_heartbeat_s: ctl.accept_device_heartbeat_s,
            ..Self::default()
        }
    }
}

/// Messwerte des Reglers.
#[derive(Debug, Clone, Copy, Default)]
pub struct Telemetry {
    pub grid_import_w: Option<f64>,
    pub battery_w: Option<f64>,
    pub pv_w: Option<f64>,
    pub load_w: Option<f64>,
}

/// `value & 0xffff` für eine Leistung (W).
pub(crate) fn js_u16(v: f64) -> u16 {
    dvhub_types::js::js_u16(v)
}

fn outcome_name(o: Outcome) -> &'static str {
    match o {
        Outcome::Ok => "ok",
        Outcome::Error => "error",
        Outcome::SkippedUnchanged => "skipped_unchanged",
        Outcome::SkippedNotOwned => "skipped_not_owned",
        Outcome::BlockedReadonly => "blocked_readonly",
        Outcome::BlockedNothalt => "blocked_nothalt",
        Outcome::BlockedGate => "blocked_gate",
        Outcome::ShadowSuppressed => "shadow_suppressed",
    }
}

/// Node `inverterReleaseState(cfg)`: `open` | `profileInvalid` | `setupIncomplete`.
pub fn inverter_release_state(cfg: &Value) -> &'static str {
    let ok = at(cfg, &["writeSafety", "ok"]).and_then(Value::as_bool);
    let reason = at(cfg, &["writeSafety", "reason"]).and_then(Value::as_str);
    dvhub_gate::ReleaseState::from_write_safety(ok, reason).as_str()
}

/// Monotone Marke eines Erzeugers (`container["$mono"][key]`, Abweichung P03-6).
pub(crate) fn mono_stamp_of(container: Option<&Value>, key: &str) -> Option<f64> {
    container?.get("$mono")?.get(key)?.as_f64().filter(|x| x.is_finite())
}

/// Node `meterImport(state, cfg, { now, maxAgeMs })` → `importW` (frisch) oder `None`.
pub(crate) fn meter_import(state: &Value, cfg: &Value, now: f64, max_age_ms: f64, mono_now: f64) -> Option<f64> {
    let m = state.get("meter");
    let n = |k: &str| crate::sungrow::util::num_or0(m.and_then(|m| m.get(k)));
    let polled = n("updatedAt");
    let src = n("sourceAt");
    let at_ = if src > 0.0 { polled.min(src) } else { polled };
    let mono_polled = if polled > 0.0 { mono_stamp_of(m, "updatedAt").map(|x| mono_now - x) } else { None };
    let mono_src = if src > 0.0 { mono_stamp_of(m, "sourceAt").map(|x| mono_now - x) } else { None };
    let mono_age = match (at_ > 0.0, mono_polled) {
        (true, Some(p)) if src <= 0.0 => Some(p),
        (true, Some(p)) => mono_src.map(|s| p.max(s)),
        _ => None,
    };
    let age = (at_ > 0.0).then(|| dvhub_types::js::math_round(mono_age.unwrap_or(now - at_)));
    let sign = if cfg.get("gridPositiveMeans").and_then(Value::as_str) == Some("grid_import") { 1.0 } else { -1.0 };
    let total = m.and_then(|m| m.get("grid_total_w"));
    if !is_true(m.and_then(|m| m.get("ok"))) || age.is_none_or(|a| a > max_age_ms) || !fin_loose(total) {
        return None;
    }
    Some(dvhub_config::js::to_number(total) * sign)
}

/// M30 T14: Text eines Wiedereintritts (ohne Box-Watchdog nur „Ursache unbekannt“ bzw. die übergebene Ursache).
fn reentry_text(cause: &str) -> String {
    let c = match cause {
        "watchdog" => "vom Box-Watchdog zurückgenommen",
        "probable" => "vermutlich vom Box-Watchdog zurückgenommen (Ergebnis der Rücknahme unbekannt)",
        _ => "Modus 0 erkannt, Ursache unbekannt (z. B. Neustart oder Firmware des Wechselrichters)",
    };
    format!("Sungrow-Master stand in Modus 0, obwohl DVhub den Forced mode führte: {c}. DVhub tritt wieder ein.")
}

/// M30 T14: Häufungs-Text der Wiedereintritte.
fn reentry_rate_text(n: usize, causes: &BTreeMap<&str, usize>) -> String {
    let g = |k: &str| causes.get(k).copied().unwrap_or(0);
    let parts: Vec<String> = [
        (g("watchdog"), "vom Box-Watchdog"),
        (g("probable"), "vermutlich vom Box-Watchdog"),
        (g("unknown"), "Ursache unbekannt"),
        (g("blocked"), "gesperrte Takte"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, t)| format!("{n} {t}"))
    .collect();
    let mut check = Vec::new();
    if g("watchdog") > 0 || g("probable") > 0 {
        check.push("Speicherplatz der Box und DVhub-Protokoll prüfen");
    }
    if g("unknown") > 0 {
        check.push("Firmware und Verkabelung prüfen");
    }
    let check = check.join("; ");
    format!(
        "Sungrow-Master stand in der letzten Stunde {n}-mal in Modus 0, obwohl DVhub den Forced mode führte ({}). DVhub tritt vorerst nicht wieder ein (13050-Budget), der Akku bleibt im Eigenverbrauch (Modus 0).{}",
        parts.join(", "),
        if check.is_empty() { String::new() } else { format!(" {check}.") }
    )
}

#[cfg(test)]
mod tag_tests {
    use super::*;
    use dvhub_core::time::LocalZone;

    #[test]
    fn tagesschluessel_wie_to_date_string() {
        assert_eq!(local_day_key_in(0, LocalZone::Utc), "Thu Jan 01 1970");
        assert_eq!(local_day_key_in(1_797_204_600_000, LocalZone::Berlin), "Mon Dec 14 2026");
        assert_eq!(local_day_key_in(1_797_201_000_000, LocalZone::Berlin), "Sun Dec 13 2026");
        assert_eq!(local_day_key_in(1_797_204_600_000, LocalZone::Utc), "Sun Dec 13 2026");
        assert_eq!(local_day_key_in(1_784_068_200_000, LocalZone::Berlin), "Wed Jul 15 2026");
        assert_eq!(local_day_key_in(-86_400_000, LocalZone::Utc), "Wed Dec 31 1969");
    }
}
