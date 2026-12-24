//! EEBUS in DVhub – Node `services/eebus/index.js` @84694cce (§14a-Steuerbox und EEBUS-Geräte).
//!
//! Das Protokoll spricht der Hilfsprozess `dvhub-eebus` (Go, JSON-Zeilen über stdin/stdout, siehe
//! [`crate::eebus_protocol`]). Dieser Dienst startet und überwacht ihn, hält Kopplungen und Geräte, führt die
//! Grenzzustände der Netzseite ([`crate::eebus_limit_state`]) und setzt die Grenzen um:
//!
//! * Bezugsgrenze (LPC, §14a) → `state.ctrl.eebusConsumptionLimitW`, Aufteilung über den §14a-Dienst (`dvhub-grid`) auf die
//!   EEBUS-Geräte ([`EebusService::apply_consumption_shares`]).
//! * Einspeisegrenze (LPP) → Einspeisebegrenzer (`feed_in_limit_set`), ohne Begrenzer Einspeisesperre.
//! * Netzanschlusspunkt (MGCP) → Leistung und Zählerstände an die Steuerbox.
//! * Verdichter (OHPCF) → angekündigte Läufe in den günstigsten Zeitraum.
//! * E-Auto an der Wallbox → Stand je Gerät, Ladestrom über [`EebusService::set_ev_current_limits`].
//!
//! Aufbau wie Node: Jeder synchrone Abschnitt einer Node-Funktion läuft unter der Sperre des Dienstes; wo Node auf
//! eine Antwort wartet (`await send(…)`), wartet hier ein Task auf die Antwort. Rückrufe in andere Dienste, die
//! zurück in diesen Dienst greifen können (`ctx.p14a.update()`), laufen ohne Sperre. Alles, was Node aus `ctx`/`deps`
//! nimmt (Uhr, Konfig, `state.ctrl`, Protokoll, Zeitgeber, Prozessstart …), kommt über [`EebusEnv`].

use crate::eebus_limit_state::{LimitStateMachine, Now};
use dvhub_config::js::{num, to_js_string, to_number, truthy};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use tokio::sync::oneshot;

mod basis;
mod befehle;
mod betrieb;
mod ereignisse;
mod geraete;
mod halt;
mod hilfsprozess;

pub const EEBUS_DEFAULT_PORT: f64 = 4712.0;
const RESTART_DELAYS_MS: [f64; 4] = [5_000.0, 10_000.0, 30_000.0, 60_000.0];
const REQUEST_TIMEOUT_MS: f64 = 10_000.0;
const PAIRING_WINDOW_MS: f64 = 600_000.0;
const GCP_INTERVAL_MS: f64 = 5_000.0;
/// So lange darf der Hilfsprozess still sein, bevor DVhub nachfragt, und so lange darf die Antwort dauern.
const HELPER_QUIET_MS: f64 = 30_000.0;
const HELPER_REPLY_MS: f64 = 30_000.0;
const TICK_INTERVAL_MS: f64 = 1_000.0;
const NOT_INSTALLED_RETRY_MS: f64 = 60_000.0;
const STOP_KILL_MS: f64 = 5_000.0;
const DEVICE_LIMIT_REFRESH_MS: f64 = 300_000.0;
const STDERR_KEEP: usize = 40;
/// Anlaufstufe einer EEBUS-Wallbox ohne Angabe des Autos: 6 A auf drei Phasen.
const EV_START_W: f64 = 6.0 * 3.0 * 230.0;
const ISSUE_GRACE_MS: f64 = 60_000.0;
const RESEND_MS: f64 = 60_000.0;
const RETRY_MS: f64 = 10_000.0;
const OVER_LIMIT_TOL_MIN_W: f64 = 300.0;
const OVER_LIMIT_TOL_SHARE: f64 = 0.1;
const DEVICE_POWER_MAX_AGE_MS: f64 = 300_000.0;
const GCP_METER_MAX_AGE_MS: f64 = 30_000.0;
const FAILSAFE_SYNC_MS: f64 = 30_000.0;

/// Feste Orte des Hilfsprozesses (Node `EEBUS_BINARY_CANDIDATES`).
pub const EEBUS_BINARY_CANDIDATES: [&str; 2] = ["/opt/dvhub/bin/dvhub-eebus", "/usr/local/bin/dvhub-eebus"];

/// Befehle, die ein Gerät steuern (Not-Halt-Tor und Lese-Modus als letzte Sperre).
const DEVICE_CONTROL_CMDS: [&str; 4] = ["device_limit", "device_failsafe", "ohpcf", "ev_current_limits"];

fn issue_text(code: &str) -> &'static str {
    match code {
        "unreachable" => "nicht erreichbar — die §14a-Steuerung wirkt nicht, das Gerät fällt auf seinen eigenen Failsafe-Wert zurück",
        "not_applied" => "setzt die Vorgabe nicht um (meldet eine andere Grenze)",
        "over_limit" => "zieht mehr als die Vorgabe",
        "rejected" => "hat die Vorgabe abgelehnt",
        _ => "undefined",
    }
}

/// Node `GRID_ROLE_HINT`: Gerätetypen von Steuerboxen/Gateways.
fn grid_role_hint(s: &str) -> bool {
    let l = s.to_lowercase();
    ["control", "guard", "gateway", "grid", "smgw", "steuer", "gcph", "connectionhub"].iter().any(|k| l.contains(k))
}

// ---------------------------------------------------------------------------------------------------------------
// Kleine JS-Helfer
// ---------------------------------------------------------------------------------------------------------------

fn get<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    v.and_then(Value::as_object).and_then(|o| o.get(k))
}

use dvhub_types::jsvalue::is_true;

/// `x ?? null` als JSON (fehlend → `null`).
fn or_null(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// `x || null` als JSON.
fn truthy_or_null(v: Option<&Value>) -> Value {
    if truthy(v) { or_null(v) } else { Value::Null }
}

/// JS-Zahl als JSON-Wert, der beim erneuten `Number(…)` dieselbe Zahl ergibt (NaN/±Infinity als Zeichenkette;
/// `JSON.stringify` machte `null` daraus, das hieße 0).
fn js_num_value(x: f64) -> Value {
    if x.is_nan() {
        json!("NaN")
    } else if x.is_infinite() {
        json!(if x > 0.0 { "Infinity" } else { "-Infinity" })
    } else {
        num(x)
    }
}

/// `Number.isFinite(Number(v))`.
fn finite_num(v: Option<&Value>) -> Option<f64> {
    let x = to_number(v);
    x.is_finite().then_some(x)
}

/// Node `numOrNull`: `Number.isFinite(Number(v)) && v !== null ? Number(v) : null`.
fn num_or_null(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Null) | None => Value::Null,
        _ => finite_num(v).map_or(Value::Null, num),
    }
}

/// Node `numList`.
fn num_list(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Array(a)) => Value::Array(a.iter().map(|x| num_or_null(Some(x))).collect()),
        _ => Value::Null,
    }
}

/// `Number.isFinite(v)` ohne Umwandlung.
fn finite_raw(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

/// `new Date(ms).toISOString()`.
use dvhub_types::jsdate::iso_or_null as iso;

/// Objekt aus Schlüssel/Wert, `None`-Werte fehlen (JS `undefined` fällt bei `JSON.stringify` weg).
fn obj(pairs: &[(&str, Option<Value>)]) -> Value {
    Value::Object(pairs.iter().filter_map(|(k, v)| v.clone().map(|v| ((*k).to_owned(), v))).collect())
}

/// Einfache geordnete Zuordnung mit JS-`Map`-Semantik (Neusetzen behält den Platz, Löschen rückt auf).
#[derive(Debug, Clone)]
struct JsMap<V>(Vec<(String, V)>);

impl<V> Default for JsMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> JsMap<V> {
    fn get(&self, k: &str) -> Option<&V> {
        self.0.iter().find(|(x, _)| x == k).map(|(_, v)| v)
    }
    fn get_mut(&mut self, k: &str) -> Option<&mut V> {
        self.0.iter_mut().find(|(x, _)| x == k).map(|(_, v)| v)
    }
    fn has(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    fn set(&mut self, k: &str, v: V) {
        match self.get_mut(k) {
            Some(x) => *x = v,
            None => self.0.push((k.to_owned(), v)),
        }
    }
    fn delete(&mut self, k: &str) -> Option<V> {
        let i = self.0.iter().position(|(x, _)| x == k)?;
        Some(self.0.remove(i).1)
    }
    fn keys(&self) -> Vec<String> {
        self.0.iter().map(|(k, _)| k.clone()).collect()
    }
    fn clear(&mut self) {
        self.0.clear();
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Konfiguration
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Trusted {
    pub ski: String,
    pub name: String,
    /// `grid` oder `device`.
    pub role: &'static str,
    pub added_at: Value,
}

impl Trusted {
    fn to_value(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("ski".into(), json!(self.ski));
        m.insert("name".into(), json!(self.name));
        m.insert("role".into(), json!(self.role));
        m.insert("addedAt".into(), self.added_at.clone());
        m
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridCfg {
    pub consumption_nominal_max_w: f64,
    /// 0 = automatisch (Pmin,14a, mindestens 4200 W).
    pub failsafe_consumption_w: f64,
    pub failsafe_consumption_duration_s: f64,
    pub production_nominal_max_w: f64,
    pub failsafe_production_w: f64,
    pub failsafe_production_duration_s: f64,
}

/// Normalisierte Einstellungen (Node `resolveEebusConfig`).
#[derive(Debug, Clone, PartialEq)]
pub struct EebusConfig {
    pub enabled: bool,
    pub port: f64,
    pub binary_path: Option<String>,
    pub trusted: Vec<Trusted>,
    pub grid: GridCfg,
    /// §14a-Grenze an gekoppelte EEBUS-Geräte weitergeben.
    pub forward_grid_limit: bool,
    pub default_nominal_w: f64,
    /// `cheapest`, `immediate` oder `off`.
    pub ohpcf_mode: &'static str,
}

impl EebusConfig {
    fn role_of(&self, ski: &str) -> Option<&'static str> {
        self.trusted.iter().find(|t| t.ski == ski).map(|t| t.role)
    }
    fn has_grid_peer(&self) -> bool {
        self.trusted.iter().any(|t| t.role == "grid")
    }
    fn trusted_name(&self, ski: &str) -> Option<String> {
        self.trusted.iter().find(|t| t.ski == ski).map(|t| t.name.clone()).filter(|n| !n.is_empty())
    }
    /// Node `configKey`.
    fn key(&self) -> String {
        let mut skis: Vec<&str> = self.trusted.iter().map(|t| t.ski.as_str()).collect();
        skis.sort_unstable();
        let grid = self.trusted.iter().find(|t| t.role == "grid").map(|t| t.ski.clone());
        json!([self.enabled, num(self.port), self.binary_path, skis, grid]).to_string()
    }
}

fn is_ski(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Node `resolveEebusConfig(cfg)`.
pub fn resolve_eebus_config(cfg: &Value) -> EebusConfig {
    let e = get(Some(cfg), "eebus").filter(|v| truthy(Some(v)));
    let n = |v: Option<&Value>, d: f64, min: f64| -> f64 {
        let x = to_number(v);
        if x.is_finite() && x >= min { x } else { d }
    };
    let grid = get(e, "grid");
    let devices = get(e, "devices");
    let port = to_number(get(e, "port"));
    let trusted = match get(e, "trusted") {
        Some(Value::Array(a)) => a
            .iter()
            .filter(|t| truthy(Some(t)))
            .filter_map(|t| {
                let raw = get(Some(t), "ski");
                let ski = if truthy(raw) { to_js_string(raw) } else { String::new() }.to_lowercase();
                if !is_ski(&ski) {
                    return None;
                }
                let nm = get(Some(t), "name");
                let name: String = if truthy(nm) { to_js_string(nm) } else { String::new() }.chars().take(80).collect();
                Some(Trusted {
                    ski,
                    name,
                    role: if get(Some(t), "role") == Some(&json!("grid")) { "grid" } else { "device" },
                    added_at: truthy_or_null(get(Some(t), "addedAt")),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    let binary_path = match get(e, "binaryPath") {
        Some(Value::String(s)) if !dvhub_config::js::trim(s).is_empty() => Some(dvhub_config::js::trim(s).to_owned()),
        _ => None,
    };
    let mode = get(get(e, "ohpcf"), "mode").and_then(Value::as_str);
    EebusConfig {
        enabled: is_true(get(e, "enabled")),
        port: if port.fract() == 0.0 && port > 0.0 && port < 65536.0 { port } else { EEBUS_DEFAULT_PORT },
        binary_path,
        trusted,
        grid: GridCfg {
            consumption_nominal_max_w: n(get(grid, "consumptionNominalMaxW"), 0.0, 0.0),
            failsafe_consumption_w: n(get(grid, "failsafeConsumptionW"), 0.0, 0.0),
            failsafe_consumption_duration_s: n(get(grid, "failsafeConsumptionDurationS"), 7200.0, 7200.0),
            production_nominal_max_w: n(get(grid, "productionNominalMaxW"), 0.0, 0.0),
            failsafe_production_w: n(get(grid, "failsafeProductionW"), 0.0, 0.0),
            failsafe_production_duration_s: n(get(grid, "failsafeProductionDurationS"), 7200.0, 7200.0),
        },
        forward_grid_limit: get(devices, "forwardGridLimit") != Some(&Value::Bool(false)),
        default_nominal_w: n(get(devices, "defaultNominalW"), 4200.0, 1.0),
        ohpcf_mode: match mode {
            Some("immediate") => "immediate",
            Some("off") => "off",
            _ => "cheapest",
        },
    }
}

/// Startzeitpunkt für einen angekündigten Verdichterlauf (OHPCF, Node `planOhpcfStart`): Beginn im erlaubten Fenster
/// mit dem niedrigsten mittleren Börsenpreis über die Mindestlaufzeit; ohne Preise frühestmöglich. Sekunden ab jetzt.
pub fn plan_ohpcf_start(announce: &Value, price_slots: Option<&Value>, now_ms: f64) -> f64 {
    let or0 = |k: &str| {
        let x = to_number(get(Some(announce), k));
        if x.is_nan() || x == 0.0 { 0.0 } else { x }
    };
    let earliest = dvhub_control::js::max(0.0, or0("earliest_start_s"));
    let latest_end = or0("latest_end_s");
    let min_dur = dvhub_control::js::max(0.0, or0("min_duration_s"));
    let latest_start = if latest_end > 0.0 { latest_end - min_dur } else { earliest };
    let mut slots: Vec<(f64, f64)> = match price_slots {
        Some(Value::Array(a)) => {
            a.iter().filter_map(|p| Some((finite_num(get(Some(p), "ts"))?, finite_num(get(Some(p), "ct_kwh"))?))).collect()
        }
        _ => Vec::new(),
    };
    slots.sort_by(|a, b| a.0.total_cmp(&b.0));
    if slots.is_empty() || latest_start <= earliest {
        return earliest;
    }
    let price_at = |ms: f64| {
        let mut cur = None;
        for p in &slots {
            if p.0 <= ms {
                cur = Some(p.1);
            } else {
                break;
            }
        }
        cur
    };
    let step = 900.0;
    let (mut best, mut best_cost) = (earliest, f64::INFINITY);
    let mut s = earliest;
    while s <= latest_start {
        let (mut sum, mut n) = (0.0, 0u32);
        let mut t = s;
        while t < s + dvhub_control::js::max(min_dur, 1.0) {
            match price_at(now_ms + t * 1000.0) {
                Some(ct) => {
                    sum += ct;
                    n += 1;
                }
                None => {
                    n = 0;
                    break;
                }
            }
            t += step;
        }
        if n > 0 && sum / f64::from(n) < best_cost - 1e-9 {
            best_cost = sum / f64::from(n);
            best = s;
        }
        s += step;
    }
    best
}

/// Leistung am Netzanschlusspunkt für MGCP (Bezug positiv) – nur ein gültiger, frischer Zählerwert (Node
/// `gridImportPositiveW`).
pub fn grid_import_positive_w(meter: Option<&Value>, cfg: &Value, now_ms: f64, max_age_ms: f64) -> Option<f64> {
    let m = dvhub_control::import_limit::MeterSample::from_json(meter);
    let import = get(Some(cfg), "gridPositiveMeans") == Some(&json!("grid_import"));
    let r = dvhub_control::import_limit::meter_import(&m, import, now_ms, max_age_ms);
    if r.fresh() { r.import_w } else { None }
}

// ---------------------------------------------------------------------------------------------------------------
// Umgebung
// ---------------------------------------------------------------------------------------------------------------

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Ereignisse des Hilfsprozesses.
#[derive(Debug, Clone, PartialEq)]
pub enum ChildEvent {
    Stdout(String),
    Stderr(String),
    Exit(Option<i64>, Option<String>),
    Error(String),
}

pub type ChildSink = Arc<dyn Fn(ChildEvent) + Send + Sync>;

/// Der laufende Hilfsprozess (Node `child`).
pub trait ChildIo: Send {
    /// Node `child.stdin.writable`.
    fn writable(&self) -> bool;
    fn write_line(&mut self, line: &str) -> Result<(), String>;
    /// Node `child.stdin.end()`.
    fn end_stdin(&mut self);
    /// Node `child.kill(signal)`.
    fn kill(&mut self, signal: &str);
}

/// Was Node aus `ctx` und `deps` nimmt.
pub trait EebusEnv: Send + Sync {
    /// Wanduhr (ms) und monotone Uhr (ms).
    fn now(&self) -> Now;
    /// Ganze Konfig (`getCfg()`).
    fn cfg(&self) -> dvhub_core::SharedConfig;
    fn ctrl_get(&self, key: &str) -> Option<Value>;
    fn ctrl_set(&self, key: &str, v: Value);
    /// `state.meter`.
    fn meter(&self) -> Value;
    /// `state.energy` (Tageszähler).
    fn energy(&self) -> Value;
    /// `state.epex.data`.
    fn epex_data(&self) -> Value;
    /// `pushLog(event, data, level)`; `level` `None` = Vorgabe.
    fn log(&self, event: &str, data: Value, level: Option<&str>);
    /// `ctx.notifyDirect(n)`.
    fn notify(&self, _n: Value) {}
    /// `ctx.telemetrySafeWrite(() => ctx.telemetryStore.writeControlEvent(e))`.
    fn telemetry_control_event(&self, _e: Value) {}
    /// Gibt es `ctx.feedInLimit`?
    fn has_feed_in_limit(&self) -> bool {
        false
    }
    /// `ctx.feedInLimit.set(source, w)`; der Aufruf selbst gilt sofort, das Ergebnis kommt später.
    fn feed_in_limit_set(&self, _source: &str, _w: Option<f64>) -> BoxFut<Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// `ctx.p14a.update()`; `false` = kein §14a-Dienst.
    fn p14a_update(&self) -> bool {
        false
    }
    /// `Number(ctx.p14a?.pminW?.())` (NaN ohne Dienst).
    fn p14a_pmin_w(&self) -> f64 {
        f64::NAN
    }
    /// `ctx.gridConnection?.capW?.(kind)`, nur endliche Werte.
    fn grid_connection_cap_w(&self, _kind: &str) -> Option<f64> {
        None
    }
    /// Hängt der Hilfsprozess (keine Zeile mehr, auch nicht auf Nachfrage), wird er beendet und neu gestartet (1.1.1).
    fn watch_helper(&self) -> bool {
        false
    }
    /// Lese-Modus (`DVHUB_READ_ONLY=1`).
    fn read_only(&self) -> bool;
    fn note_blocked_write(&self, _what: &str) {}
    fn set_timeout(&self, ms: f64, f: Box<dyn FnOnce() + Send>) -> u64;
    fn clear_timeout(&self, id: u64);
    fn set_interval(&self, ms: f64, f: Arc<dyn Fn() + Send + Sync>) -> u64;
    fn clear_interval(&self, id: u64);
    /// Hilfsprozess starten; seine Ereignisse gehen an `sink`.
    fn spawn(&self, bin: &str, args: &[String], sink: ChildSink) -> Result<Box<dyn ChildIo>, String>;
    /// Datei ausführbar (Node `fs.accessSync(p, X_OK)`).
    fn executable(&self, path: &str) -> bool;
    fn hostname(&self) -> String;
    /// `execFile(bin, args, {timeout: 15 s})`.
    fn gen_cert(&self, bin: &str, args: Vec<String>) -> BoxFut<Result<(), String>>;
    /// Orte des mitgelieferten Hilfsprozesses (Node: `<Modul>/../../bin/dvhub-eebus`).
    fn extra_binary_candidates(&self) -> Vec<String> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Zustand
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Rec {
    no: u64,
    w: Option<f64>,
    active: bool,
    duration_s: f64,
    at: f64,
    sent_at: f64,
    rejected: bool,
    resent_at: Option<f64>,
    id: Option<u64>,
    reply_ok: Option<bool>,
    owner: String,
    expires_at: Option<f64>,
    confirmed: bool,
    until: Option<f64>,
}

#[derive(Debug, Clone)]
struct Last {
    name: Option<String>,
    kind: String,
    max_w: f64,
}

#[derive(Debug, Clone, Default)]
struct Known {
    entity: Option<String>,
    lost_at: Option<f64>,
    last: Option<Last>,
}

#[derive(Debug, Clone)]
struct Issue {
    ski: String,
    code: String,
    since: f64,
    logged: bool,
    name: String,
    detail: Map<String, Value>,
}

#[derive(Debug, Clone, Copy)]
struct CacheEntry {
    w: f64,
    until: Option<f64>,
    at: f64,
}

struct PendingReq {
    tx: oneshot::Sender<Value>,
    timer: u64,
}

/// Vorgabe an ein Gerät (Node `writeDeviceLimit(entity, {…})`).
#[derive(Debug, Clone)]
struct WriteOpts {
    w: Option<f64>,
    duration_s: f64,
    active: bool,
    owner: &'static str,
    expires_at: Option<f64>,
}

impl WriteOpts {
    fn free() -> Self {
        Self { w: Some(0.0), duration_s: 0.0, active: false, owner: "p14a", expires_at: None }
    }
}

/// Antwort auf einen Befehl: sofort oder später.
pub enum Sent {
    Now(Value),
    Wait(oneshot::Receiver<Value>),
}

impl Sent {
    pub async fn done(self) -> Value {
        match self {
            Sent::Now(v) => v,
            Sent::Wait(rx) => rx.await.unwrap_or_else(|_| json!({"ok": false, "error": "eebus exited"})),
        }
    }
}

struct Ui {
    status: &'static str,
    error: Option<String>,
    ski: Value,
    ship_id: Value,
    port: Value,
    qr: Value,
    pairing_on: bool,
    pairing_until: Option<f64>,
    discovered: Vec<Value>,
    peers: Map<String, Value>,
    grid_lpc: Value,
    grid_lpp: Value,
    last_write_ski: Option<String>,
    devices: Map<String, Value>,
    consumption_limit_w: Option<f64>,
    production_limit_w: Option<f64>,
    production_block: bool,
    not_halt: Value,
    stderr: Vec<String>,
    started_at: Option<f64>,
    restarts: u64,
}

fn not_halt_idle() -> Value {
    json!({"active": false, "since": null, "released": 0, "heartbeat": null})
}

struct Inner {
    ui: Ui,
    child: Option<Box<dyn ChildIo>>,
    stdout_buf: String,
    /// Letzte Zeile des Hilfsprozesses und offene Nachfrage (monoton, ms).
    last_line_at: f64,
    probed_at: Option<f64>,
    stopping: bool,
    /// Der Hilfsprozess endete von selbst; bis zum nächsten Start gemerkt.
    crashed: bool,
    restart_timer: Option<u64>,
    restart_index: usize,
    tick_timer: Option<u64>,
    gcp_timer: Option<u64>,
    req_id: u64,
    pending: BTreeMap<u64, PendingReq>,
    exit_waiters: Vec<oneshot::Sender<()>>,
    device_limit_cache: JsMap<CacheEntry>,
    ems_limits: JsMap<f64>,
    last_shares: Value,
    last_shares_until: Option<f64>,
    last_shares_until_by_id: Value,
    last_config_key: Option<String>,
    prev_consumption_w: Option<f64>,
    lpc_known: JsMap<Known>,
    device_writes: JsMap<Rec>,
    rec_no: u64,
    write_ids: Vec<(u64, String)>,
    issues: JsMap<Issue>,
    over_since: JsMap<f64>,
    led_devices: Vec<String>,
    energy: Map<String, Value>,
    last_energy_save: f64,
    not_halt_logged: HashSet<String>,
    lpc: LimitStateMachine,
    lpp: LimitStateMachine,
    lpp_failsafe_from_config: bool,
    offline: bool,
    started_once: bool,
    restored_block_limit_w: Option<f64>,
    only_block_protects: bool,
    production_write: u64,
    last_failsafe_sync_at: f64,
}

/// Der EEBUS-Dienst (Node `createEebusService(ctx, deps)`).
pub struct EebusService {
    env: Arc<dyn EebusEnv>,
    dir: PathBuf,
    me: Weak<EebusService>,
    st: Mutex<Inner>,
}

impl EebusService {
    /// `base_dir` = Datenordner (`ctx.dataDir`); die Dateien liegen in `<base_dir>/eebus`.
    pub fn new(env: Arc<dyn EebusEnv>, base_dir: &Path) -> Arc<Self> {
        let dir = base_dir.join("eebus");
        let load = |name: &str| -> Option<Value> { serde_json::from_slice(&dvhub_core::durable::read(&dir.join(name)).ok()?).ok() };
        let led_devices = match load("controlled.json").as_ref().and_then(|c| c.get("skis")) {
            Some(Value::Array(a)) => a.iter().map(|s| to_js_string(Some(s))).collect(),
            _ => Vec::new(),
        };
        let energy = match load("energy.json") {
            Some(Value::Object(m)) => m,
            _ => json!({"importWh": 0, "exportWh": 0, "lastDailyImportWh": null, "lastDailyExportWh": null})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        };
        let c = resolve_eebus_config(&env.cfg());
        let t = env.now();
        let mut lpp_from_cfg = false;
        let auto_w = auto_failsafe_consumption_w(env.as_ref());
        let lpc = make_machine(env.as_ref(), "lpc", &c, t, &mut lpp_from_cfg, auto_w);
        let lpp = make_machine(env.as_ref(), "lpp", &c, t, &mut lpp_from_cfg, auto_w);
        let inner = Inner {
            ui: Ui {
                status: "disabled",
                error: None,
                ski: Value::Null,
                ship_id: Value::Null,
                port: Value::Null,
                qr: Value::Null,
                pairing_on: false,
                pairing_until: None,
                discovered: Vec::new(),
                peers: Map::new(),
                grid_lpc: Value::Null,
                grid_lpp: Value::Null,
                last_write_ski: None,
                devices: Map::new(),
                consumption_limit_w: None,
                production_limit_w: None,
                production_block: false,
                not_halt: not_halt_idle(),
                stderr: Vec::new(),
                started_at: None,
                restarts: 0,
            },
            child: None,
            stdout_buf: String::new(),
            last_line_at: 0.0,
            probed_at: None,
            stopping: false,
            crashed: false,
            restart_timer: None,
            restart_index: 0,
            tick_timer: None,
            gcp_timer: None,
            req_id: 0,
            pending: BTreeMap::new(),
            exit_waiters: Vec::new(),
            device_limit_cache: JsMap::default(),
            ems_limits: JsMap::default(),
            last_shares: json!({}),
            last_shares_until: None,
            last_shares_until_by_id: Value::Null,
            last_config_key: None,
            prev_consumption_w: None,
            lpc_known: JsMap::default(),
            device_writes: JsMap::default(),
            rec_no: 0,
            write_ids: Vec::new(),
            issues: JsMap::default(),
            over_since: JsMap::default(),
            led_devices,
            energy,
            last_energy_save: 0.0,
            not_halt_logged: HashSet::new(),
            lpc,
            lpp,
            lpp_failsafe_from_config: lpp_from_cfg,
            offline: false,
            started_once: false,
            restored_block_limit_w: None,
            only_block_protects: false,
            production_write: 0,
            last_failsafe_sync_at: 0.0,
        };
        Arc::new_cyclic(|me| Self { env, dir, me: me.clone(), st: Mutex::new(inner) })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// freie Helfer
// ---------------------------------------------------------------------------------------------------------------

fn applied(ui: &Ui) -> Value {
    json!({"consumptionLimitW": opt_num(ui.consumption_limit_w), "productionLimitW": opt_num(ui.production_limit_w),
           "productionBlock": ui.production_block})
}

/// `Math.min(a, b)`: NaN gewinnt.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

fn js_num_value_json(x: f64) -> Value {
    if x.is_finite() { num(x) } else { Value::Null }
}

/// EEBUS zählt Erzeugung negativ; LPP rechnet mit dem Betrag (Node `gridW`).
fn grid_w(uc: Option<&Value>, w: Option<&Value>) -> Value {
    let n = to_number(w);
    if uc == Some(&json!("lpp")) && n.is_finite() { num(n.abs()) } else { js_num_value(n) }
}

fn default_production_nominal(env: &dyn EebusEnv) -> f64 {
    let cfg = env.cfg();
    let kwp = dvhub_config::effective_pv::control_plants_kwp(get(get(Some(&cfg), "userEnergyPricing"), "pvPlants"));
    if kwp > 0.0 { math_round(kwp * 1000.0) } else { 30_000.0 }
}

fn auto_failsafe_consumption_w(env: &dyn EebusEnv) -> f64 {
    let p = env.p14a_pmin_w();
    dvhub_control::js::max(4200.0, if p.is_nan() { 0.0 } else { p })
}

/// `auto_w` = [`auto_failsafe_consumption_w`], vom Aufrufer **vor** der EEBUS-Sperre geholt.
fn make_machine(env: &dyn EebusEnv, kind: &str, c: &EebusConfig, t: Now, lpp_from_cfg: &mut bool, auto_w: f64) -> LimitStateMachine {
    let or = |a: f64, b: f64| if a != 0.0 && !a.is_nan() { a } else { b };
    if kind == "lpc" {
        let w = or(c.grid.failsafe_consumption_w, auto_w);
        LimitStateMachine::new("lpc", w, c.grid.failsafe_consumption_duration_s, t)
    } else {
        *lpp_from_cfg = c.grid.failsafe_production_w != 0.0;
        let w = or(c.grid.failsafe_production_w, or(c.grid.production_nominal_max_w, default_production_nominal(env)));
        LimitStateMachine::new("lpp", w, c.grid.failsafe_production_duration_s, t)
    }
}

fn forget_connection_values(d: &mut Value) {
    if let Some(o) = d.as_object_mut() {
        o.insert("powerW".into(), Value::Null);
        o.insert("powerAt".into(), Value::Null);
        o.insert("lpcLimit".into(), Value::Null);
    }
}

fn fresh_power_w(d: &Value, t: f64) -> Option<f64> {
    let p = d.get("powerW").filter(|v| !v.is_null())?;
    let x = to_number(Some(p));
    if !x.is_finite() {
        return None;
    }
    let at = d.get("powerAt").filter(|v| !v.is_null())?;
    if t - to_number(Some(at)) > DEVICE_POWER_MAX_AGE_MS {
        return None;
    }
    Some(x)
}

fn ski_of_entity(i: &Inner, entity: &str) -> Option<String> {
    i.lpc_known.0.iter().find(|(_, k)| k.entity.as_deref() == Some(entity)).map(|(s, _)| s.clone())
}

fn ski_of_lpc_entity(i: &Inner, entity: &str) -> Option<String> {
    i.ui.devices.iter().find(|(_, d)| get(get(Some(d), "entities"), "lpc") == Some(&json!(entity))).map(|(s, _)| s.clone())
}

/// Node `opevInfo(o)`.
fn opev_info(o: Option<&Value>) -> Value {
    let arr = |k: &str| -> Vec<Value> { get(o, k).and_then(Value::as_array).cloned().unwrap_or_default() };
    let max_list: Vec<f64> = arr("maxA").iter().filter_map(finite_raw).collect();
    let usable = !max_list.is_empty() && arr("limits").iter().any(|l| truthy(l.get("changeable")));
    let stop = usable && !arr("defaultA").iter().any(|v| finite_raw(v).is_some_and(|x| x > 0.0));
    json!({"opev": usable, "opevStop": stop, "maxA": max_list.into_iter().reduce(f64::max).map_or(Value::Null, num)})
}
