//! Wiedergabe der Node-Spuren (`tests/node-trace/*.mjs` @84694cce): jeder Node-Test aus `sungrow-ems`,
//! `sungrow-second`, „Master allein“, „Nur-Master/Slave-Altbefehl“, „externes Forced zurückgestellt“ und H-9 läuft
//! hier gegen den Rust-Aktuator, mit denselben Eingängen und denselben Antworten des Busses.
//!
//! Je Aktuator-Aufruf wird verglichen: Folge der Bus-Operationen (Lesen, Schreiben durch das ECHTE Rust-Tor, Warten),
//! Rückgabe, Protokoll (Ereignis, Stufe, Daten), Status jeder Instanz, ausgewählte `_st`-Felder und die Merker-Dateien.
//! Reine Funktionen werden mit den aufgezeichneten Argumenten aufgerufen und am Ergebnis gemessen.
#![allow(dead_code)]

use async_trait::async_trait;
use dvhub_core::{Clock, GateHandle};
use dvhub_gate::{ReadBack, SinkError, WireOp};
use dvhub_record::write::{Loop, TargetKind, Tick};
use dvhub_sungrow::log::Level;
use dvhub_sungrow::modbus_health::{HealthClock, ModbusHealth};
use dvhub_sungrow::sungrow::ems::{BusError, Conn, EmsBus, EmsDeps, EmsEnv, SungrowEms};
use dvhub_sungrow::sungrow::{Control, Decision};
use dvhub_types::FakeClock;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Gepackte Spur laden.
pub fn load(gz: &[u8]) -> Value {
    let mut s = String::new();
    flate2::read::GzDecoder::new(gz).read_to_string(&mut s).expect("gzip");
    serde_json::from_str(&s).expect("Spur")
}

// ---- JSON-Hilfen -------------------------------------------------------------------------------------------------

/// Kanonische Form: Schlüssel sortiert, ganzzahlige Gleitkommazahlen als Ganzzahl, `{ $num: … }` als Text.
pub fn canon(v: &Value) -> Value {
    match v {
        Value::Object(m) if m.len() == 1 && m.contains_key("$num") => m["$num"].clone(),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), canon(x))).collect::<BTreeMap<_, _>>().into_iter().collect()),
        Value::Array(a) => Value::Array(a.iter().map(canon).collect()),
        Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() < 1e15) => json!(n.as_f64().unwrap_or(0.0) as i64),
        x => x.clone(),
    }
}

/// Unterschiede zweier Werte als `pfad: rust ≠ node` (höchstens `max`).
pub fn diffs(path: &str, rust: &Value, node: &Value, out: &mut Vec<String>, max: usize) {
    if out.len() >= max {
        return;
    }
    match (rust, node) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for k in keys {
                // Status-JSON: fehlender Schlüssel (Node `undefined`) ≠ `null` (Bank 08.12.: `heartbeatWorkingFc`).
                // Ausnahme P07-17: `decision.reason` fehlt nur bei alten Rigs ohne `reason`.
                if path.contains("status")
                    && a.contains_key(k) != b.contains_key(k)
                    && !(k.as_str() == "reason" && path.ends_with(".decision"))
                {
                    out.push(format!("{path}.{k}: Schlüssel rust {} node {}", a.contains_key(k), b.contains_key(k)));
                    continue;
                }
                diffs(&format!("{path}.{k}"), a.get(k).unwrap_or(&Value::Null), b.get(k).unwrap_or(&Value::Null), out, max);
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                diffs(&format!("{path}[{i}]"), x, y, out, max);
            }
        }
        (Value::Number(a), Value::Number(b))
            if TOL.with(std::cell::Cell::get) > 0.0
                && (a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(0.0)).abs() <= TOL.with(std::cell::Cell::get) => {}
        (a, b) => {
            if canon(a) != canon(b) {
                out.push(format!("{path}: rust {} ≠ node {}", short(&canon(a)), short(&canon(b))));
            }
        }
    }
}

thread_local! {
    /// Zahlen-Toleranz (ms) für Tests mit echter Uhr in Node (`Date.now`, `performance.now`): Rust spielt die Uhr nur
    /// an den Bus-Operationen und ganzzahlig nach.
    pub static TOL: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

pub fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 160 { format!("{}…", s.chars().take(160).collect::<String>()) } else { s }
}

fn set_path(root: &mut Value, path: &[Value], v: Value) {
    if path.is_empty() {
        *root = v;
        return;
    }
    let mut cur = root;
    for k in &path[..path.len() - 1] {
        let k = k.as_str().unwrap_or_default();
        if !cur.get(k).is_some_and(|x| x.is_object()) {
            cur[k] = json!({});
        }
        cur = cur.get_mut(k).expect("Pfad");
    }
    if let Some(k) = path[path.len() - 1].as_str() {
        if !cur.is_object() {
            *cur = json!({});
        }
        cur[k] = v;
    }
}

fn del_path(root: &mut Value, path: &[Value]) {
    let mut cur = root;
    for k in &path[..path.len().saturating_sub(1)] {
        match cur.get_mut(k.as_str().unwrap_or_default()) {
            Some(x) => cur = x,
            None => return,
        }
    }
    if let (Some(Value::String(k)), Some(m)) = (path.last(), cur.as_object_mut()) {
        m.remove(k);
    }
}

/// Änderung `{ set: [[pfad, wert]], del: [pfad] }` (wrap-sungrow.mjs `diff`) anwenden.
pub fn apply_diff(root: &mut Value, d: &Value) {
    for s in d["set"].as_array().into_iter().flatten() {
        set_path(root, s[0].as_array().map_or(&[][..], Vec::as_slice), s[1].clone());
    }
    for p in d["del"].as_array().into_iter().flatten() {
        del_path(root, p.as_array().map_or(&[][..], Vec::as_slice));
    }
}

/// JS `new Date(ms).toDateString()` in UTC (die Spuren laufen mit `TZ=UTC`).
pub fn js_date_string(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let mn = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m - 1) as usize];
    format!("{wd} {mn} {d:02} {y:04}")
}

// ---- Uhren -------------------------------------------------------------------------------------------------------

/// Uhr einer Instanz: Wanduhr frei stellbar, monotone Uhr = Node-Wert (ms) über dem Ursprung.
#[derive(Clone)]
pub struct InstClock {
    pub fake: FakeClock,
    pub origin: Instant,
}

impl InstClock {
    fn new(wall: i64, mono: f64) -> Self {
        let fake = FakeClock::new(wall);
        let origin = fake.mono();
        let c = Self { fake, origin };
        c.set(wall, mono);
        c
    }
    fn mono_ms(&self) -> f64 {
        self.fake.mono().duration_since(self.origin).as_secs_f64() * 1000.0
    }
    /// Gibt `false` zurück, wenn die monotone Uhr zurückgestellt werden müsste (geht nicht).
    fn set(&self, wall: i64, mono: f64) -> bool {
        self.fake.set(wall);
        let delta = mono.round() - self.mono_ms().round();
        if delta > 0.0 {
            self.fake.advance_mono(delta as u64);
        }
        delta >= 0.0
    }
}

struct HealthClk(InstClock);
impl HealthClock for HealthClk {
    fn wall_ms(&self) -> i64 {
        self.0.fake.now_ms()
    }
    fn mono_ms(&self) -> f64 {
        self.0.mono_ms()
    }
}

// ---- Wiedergabe-Umgebung -----------------------------------------------------------------------------------------

/// Gemeinsamer Zustand eines Tests: Eingänge aus Node, Status-Ausgaben aus Rust, Bus-Erwartung des laufenden Aufrufs.
/// Eine „Welt“ (ein Rig in Node: eigenes Zustandsobjekt, eigene Konfig).
#[derive(Default)]
pub struct WorldIo {
    pub cfg: Mutex<Value>,
    /// Node-Zustand ohne die Status-Schlüssel der Instanzen.
    pub inputs: Mutex<Value>,
    /// Status je Schlüssel (`ctrl[statusKey]`), von Rust veröffentlicht.
    pub statuses: Mutex<Map<String, Value>>,
    pub read_only: AtomicBool,
}

pub struct World {
    pub io: Arc<WorldIo>,
    pub gate: Arc<ReplayGate>,
    pub gate_clock: FakeClock,
    pub devices: Arc<Mutex<BTreeMap<String, usize>>>,
    pub halted: bool,
}

#[derive(Default)]
pub struct Shared {
    pub logs: Mutex<Vec<(usize, String, Value, Level)>>,
    /// Welten nach Nummer (für Änderungen des Tests während eines Aufrufs).
    pub worlds: Mutex<BTreeMap<i64, Arc<WorldIo>>>,
    /// Erwartete Bus-Operationen des laufenden Aufrufs (Node-Reihenfolge).
    pub queue: Mutex<VecDeque<Value>>,
    /// Erste Abweichung der Bus-Folge im laufenden Aufruf.
    pub diverged: Mutex<Option<String>>,
    /// Ausgeführte Rust-Operationen (Kurzform) im laufenden Aufruf.
    pub done: Mutex<Vec<String>>,
    pub clocks: Mutex<Vec<InstClock>>,
    pub conns: Mutex<Vec<Option<Conn>>>,
    pub notes: Mutex<Vec<String>>,
}

impl Shared {
    fn op_short(o: &Value) -> String {
        match o["k"].as_str() {
            Some("r") => format!("#{} R{} {}@{}x{}", o["i"], o["fc"], o["a"], o["host"].as_str().unwrap_or("-"), o["q"]),
            Some("w") => format!("#{} W{} {}={}@{}", o["i"], o["fc"], o["a"], o["v"], o["host"].as_str().unwrap_or("-")),
            Some("s") => format!("#{} sleep {}", o["i"], o["ms"]),
            _ => o.to_string(),
        }
    }
    /// Nächste erwartete Operation; passt sie nicht zu `want`, wird die Abweichung gemerkt.
    fn take(&self, rust: String, matches: impl Fn(&Value) -> bool) -> Option<Value> {
        lock(&self.done).push(rust.clone());
        if lock(&self.diverged).is_some() {
            return None;
        }
        let next = lock(&self.queue).pop_front();
        match next {
            Some(o) if matches(&o) => {
                self.apply_clocks(&o);
                let worlds = lock(&self.worlds).clone();
                for (key, target) in [("st", true), ("cfg", false)] {
                    for (w, d) in o.get(key).and_then(Value::as_object).into_iter().flatten() {
                        if let Some(io) = w.parse::<i64>().ok().and_then(|w| worlds.get(&w)) {
                            apply_diff(&mut lock(if target { &io.inputs } else { &io.cfg }), d);
                        }
                    }
                }
                Some(o)
            }
            Some(o) => {
                *lock(&self.diverged) = Some(format!("Rust {rust}, Node {}", Self::op_short(&o)));
                None
            }
            None => {
                *lock(&self.diverged) = Some(format!("Rust {rust}, Node: keine weitere Operation"));
                None
            }
        }
    }
    fn apply_clocks(&self, o: &Value) {
        let clocks = lock(&self.clocks).clone();
        for (i, c) in o["c"].as_array().into_iter().flatten().enumerate() {
            if let (Some(cl), Some(w), Some(m)) = (clocks.get(i), c[0].as_f64(), c[1].as_f64())
                && !cl.set(w as i64, m)
            {
                lock(&self.notes).push("monotone Uhr rückwärts".into());
            }
        }
    }
    pub fn set_clocks(&self, arr: &Value) {
        let clocks = lock(&self.clocks).clone();
        for (i, c) in arr.as_array().into_iter().flatten().enumerate() {
            if let (Some(cl), Some(w), Some(m)) = (clocks.get(i), c["wall"].as_f64(), c["mono"].as_f64())
                && !cl.set(w as i64, m)
            {
                lock(&self.notes).push("monotone Uhr rückwärts".into());
            }
        }
    }
}

pub fn conn_of(v: &Value) -> Option<Conn> {
    let host = v.get("host")?.as_str()?.to_string();
    Some(Conn {
        host,
        port: v.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(502),
        unit_id: v.get("unitId").and_then(Value::as_u64).and_then(|p| u8::try_from(p).ok()).unwrap_or(1),
        timeout_ms: v.get("timeoutMs").and_then(Value::as_f64),
    })
}

struct InstEnv {
    sh: Arc<Shared>,
    w: Arc<WorldIo>,
    id: usize,
}

impl EmsEnv for InstEnv {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        lock(&self.w.cfg).clone().into()
    }
    fn state(&self) -> Value {
        let mut s = lock(&self.w.inputs).clone();
        let st = lock(&self.w.statuses).clone();
        if !st.is_empty() {
            if !s.get("ctrl").is_some_and(Value::is_object) {
                s["ctrl"] = json!({});
            }
            for (k, v) in st {
                s["ctrl"][k] = v;
            }
        }
        s
    }
    fn publish(&self, status_key: &str, status: Value) {
        lock(&self.w.statuses).insert(status_key.to_string(), status);
    }
    fn push_log(&self, event: &str, data: Value, level: Level) {
        lock(&self.sh.logs).push((self.id, event.to_string(), data, level));
    }
    fn read_only(&self) -> bool {
        self.w.read_only.load(Ordering::SeqCst)
    }
}

struct ReplayBus {
    sh: Arc<Shared>,
    id: usize,
    modbus: bool,
}

#[async_trait]
impl EmsBus for ReplayBus {
    async fn read(&self, conn: &Conn, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, BusError> {
        let rust = format!("#{} R{fc} {address}@{}x{quantity}", self.id, conn.host);
        let id = self.id;
        let host = conn.host.clone();
        let Some(o) = self.sh.take(rust, |o| {
            o["k"] == "r"
                && o["i"].as_u64() == Some(id as u64)
                && o["fc"].as_u64() == Some(u64::from(fc))
                && o["a"].as_u64() == Some(u64::from(address))
                && o["q"].as_u64() == Some(u64::from(quantity))
                && o["host"].as_str().is_none_or(|h| h == host)
        }) else {
            return Err(BusError::new("modbus timeout"));
        };
        if let Some(e) = o["err"].as_str() {
            return Err(BusError { message: e.to_string(), code: o["code"].as_str().map(str::to_string) });
        }
        Ok(o["ok"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(|x| x as u16).collect())
    }
    fn is_modbus(&self) -> bool {
        self.modbus
    }
}

/// Senke des echten Tors: prüft jeden Write gegen die Node-Folge und antwortet wie Node.
#[derive(Clone)]
pub struct ReplaySink {
    sh: Arc<Shared>,
    /// Gerät im Tor → Instanz (zuletzt angelegte Master-/Slave-Instanz).
    devices: Arc<Mutex<BTreeMap<String, usize>>>,
}

impl dvhub_gate::Sink for ReplaySink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        let w = &op.wire;
        let host = w.host.clone().unwrap_or_default();
        let fc = w.fc.unwrap_or(6);
        let (Some(address), Some(values)) = (w.address, w.values.clone()) else {
            return Err(SinkError::NotSent("Ziel unvollständig".into()));
        };
        let id = lock(&self.devices).get(&op.device).copied();
        let vtxt = if fc == 16 { format!("{values:?}") } else { values.first().map_or(String::new(), u16::to_string) };
        let rust = format!("#{} W{fc} {address}={vtxt}@{host}", id.map_or("?".into(), |i| i.to_string()));
        let Some(o) = self.sh.take(rust, |o| {
            let v_ok = if fc == 16 {
                o["v"].as_array().is_some_and(|a| {
                    a.iter().map(Value::as_u64).collect::<Vec<_>>() == values.iter().map(|x| Some(u64::from(*x))).collect::<Vec<_>>()
                })
            } else {
                o["v"].as_u64() == values.first().map(|x| u64::from(*x))
            };
            o["k"] == "w"
                && o["fc"].as_u64() == Some(u64::from(fc))
                && o["a"].as_u64() == Some(u64::from(address))
                && v_ok
                && o["host"].as_str().is_none_or(|h| h == host)
        }) else {
            return Err(SinkError::Unknown("replay: abweichender Write".into()));
        };
        match o["err"].as_str() {
            None => Ok(()),
            Some(e) => {
                if let Some(n) = e.strip_prefix("modbus exception ").and_then(|n| n.trim().parse::<u8>().ok()) {
                    Err(SinkError::ModbusException(n))
                } else {
                    Err(SinkError::Unknown(e.to_string()))
                }
            }
        }
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
    fn legacy_offered(&self, _sink: &str, _func: dvhub_gate::LegacyFn) -> bool {
        true
    }
    fn legacy_kind(&self, _sink: &str) -> Option<TargetKind> {
        Some(TargetKind::Modbus)
    }
}

pub type ReplayGate = dvhub_gate::Gate<ReplaySink, FakeClock>;

struct NoEv;
impl dvhub_gate::EventOut for NoEv {
    fn emit(&self, _ev: &dvhub_record::write::WriteEvent) {}
}

pub struct Inst {
    pub ems: Arc<SungrowEms>,
    pub world: i64,
    pub forced_hb: bool,
    pub shared_health: bool,
    pub status_key: String,
    pub state_path: Option<PathBuf>,
    pub node_status: Value,
    pub node_st: Value,
    pub dir: Option<PathBuf>,
}

/// Ein Node-Test in Wiedergabe.
pub struct Run {
    pub name: String,
    /// Node-Merkerpfad (Nummer je Test) → Rust-Ordner: Instanzen mit demselben Pfad teilen die Dateien.
    pub paths: BTreeMap<i64, PathBuf>,
    /// Test mit gleichzeitigen Aufrufen: Status/_st nicht vergleichbar (Reihenfolge der Abschlüsse).
    pub concurrent: bool,
    /// Zwei Master-Instanzen mit verschiedenen Verbindungen in einer Welt (P07-1: Verbindung je Tor-Gerät).
    pub collision: bool,
    /// Laufender `applyDirectCommand` mit einer Entscheidung ohne `reason` (Rust: Pflichtfeld, leer).
    pub no_reason: bool,
    pub sh: Arc<Shared>,
    pub cfg_base: Value,
    pub worlds: BTreeMap<i64, World>,
    pub inst: Vec<Inst>,
    pub found: Vec<String>,
    pub calls: usize,
    pub fns: usize,
    pub skipped: Vec<String>,
}

fn uniq() -> u128 {
    use std::sync::atomic::AtomicU64;
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    // Zähler in den oberen 64 Bit: eindeutig je Prozess, auch wenn die Uhr zurückspringt (CI-VM, Flake 21.12.).
    (u128::from(N.fetch_add(1, Ordering::SeqCst)) << 64) | (t & u128::from(u64::MAX))
}

fn level_of(l: &Value) -> Level {
    match l.as_str() {
        Some("warn") => Level::Warn,
        Some("error") => Level::Error,
        _ => Level::Info,
    }
}

fn level_name(l: Level) -> &'static str {
    match l {
        Level::Info => "info",
        Level::Warn => "warn",
        Level::Error => "error",
    }
}

pub fn decision_of(v: &Value) -> Decision {
    let mode = match v["mode"].as_str() {
        Some("forced") => "forced",
        Some("adopt_wait") => "adopt_wait",
        _ => "self",
    };
    let command = match v["command"].as_str() {
        Some("charge") => Some("charge"),
        Some("discharge") => Some("discharge"),
        Some("stop") => Some("stop"),
        _ => None,
    };
    Decision { mode, command, power_w: v["powerW"].as_f64(), reason: v["reason"].as_str().unwrap_or_default().to_string() }
}

pub fn control_of(v: &Value) -> Control {
    let mode = if v["mode"] == "forced" { "forced" } else { "external" };
    Control {
        mode,
        mode_value: v["modeValue"].as_u64().and_then(|x| u16::try_from(x).ok()).unwrap_or(if mode == "forced" { 2 } else { 3 }),
        heartbeat_timeout_s: v["heartbeatTimeoutS"].as_u64().and_then(|x| u16::try_from(x).ok()).unwrap_or(30),
        heartbeat_after_mode: v["heartbeatAfterMode"] != false,
        heartbeat_write_fc: v["heartbeatWriteFc"].as_u64().and_then(|x| u8::try_from(x).ok()),
        accept_device_heartbeat_s: v["acceptDeviceHeartbeatS"].as_u64().and_then(|x| u16::try_from(x).ok()).unwrap_or(0),
        keepalive_register: match v["keepaliveRegister"].as_str() {
            Some("13052") => "13052",
            Some("both") => "both",
            _ => "13080",
        },
    }
}

impl Run {
    pub fn new(name: &str, cfg_base: &Value) -> Self {
        Self {
            name: name.to_string(),
            sh: Arc::new(Shared::default()),
            paths: BTreeMap::new(),
            concurrent: false,
            collision: false,
            no_reason: false,
            cfg_base: cfg_base.clone(),
            worlds: BTreeMap::new(),
            inst: Vec::new(),
            found: Vec::new(),
            calls: 0,
            fns: 0,
            skipped: Vec::new(),
        }
    }

    fn make_gate(sh: &Arc<Shared>, devices: &Arc<Mutex<BTreeMap<String, usize>>>, clock: &FakeClock, read_only: bool) -> Arc<ReplayGate> {
        let settings = dvhub_gate::Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only,
            released: {
                let p = dvhub_gate::sungrow_policies();
                p.keys().iter().filter_map(|(d, pt)| p.get(d, pt).map(|x| x.class)).collect()
            },
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        Arc::new(dvhub_gate::Gate::new(
            ReplaySink { sh: sh.clone(), devices: devices.clone() },
            clock.clone(),
            Arc::new(NoEv),
            settings,
            dvhub_gate::Policies::default(),
        ))
    }

    fn found(&mut self, s: String) {
        // P07_TRACE_STRENG=1: Grenzen der Wiedergabe nicht abziehen (zum Untersuchen).
        if std::env::var_os("P07_TRACE_STRENG").is_some() {
            self.found.push(format!("{}: {s}", self.name));
            return;
        }
        if self.collision {
            self.skipped.push(format!("P07-1 (zwei Master-Instanzen, ein Tor-Gerät): {s}"));
            return;
        }
        if self.concurrent && (s.contains(": status#") || s.contains(": _st#")) {
            self.skipped.push(format!("gleichzeitige Aufrufe, Status/_st nicht vergleichbar: {s}"));
            return;
        }
        if self.no_reason && s.contains(".reason: rust \"\" ≠ node null") {
            self.skipped.push(format!("Entscheidung ohne reason im Test (Rust: Pflichtfeld): {s}"));
            return;
        }
        if TOL.with(std::cell::Cell::get) > 0.0 && (s.contains(".regulateEveryMs:") || s.contains(".responseMs:")) {
            self.skipped.push(format!("echte Uhr in Node, Antwortzeit nicht nachstellbar: {s}"));
            return;
        }
        self.found.push(format!("{}: {s}", self.name));
    }

    pub fn create(&mut self, ev: &Value) {
        let id = ev["id"].as_u64().unwrap_or(0) as usize;
        assert_eq!(id, self.inst.len(), "Instanz-Reihenfolge");
        let wall = ev["wall"].as_f64().unwrap_or(0.0) as i64;
        let mono = ev["mono"].as_f64().unwrap_or(0.0);
        let wid = ev["world"].as_i64().unwrap_or(-1);
        if !self.worlds.contains_key(&wid) {
            // Tor je Welt, im Nur-Lesen-Modus wie Node (DVHUB_READ_ONLY beim ersten Aktuator).
            let io = Arc::new(WorldIo::default());
            *lock(&io.cfg) = self.cfg_base.clone();
            *lock(&io.inputs) = json!({});
            let devices = Arc::new(Mutex::new(BTreeMap::new()));
            let gate_clock = FakeClock::new(wall);
            let gate = Self::make_gate(&self.sh, &devices, &gate_clock, ev["readOnly"] == true);
            lock(&self.sh.worlds).insert(wid, io.clone());
            self.worlds.insert(wid, World { io, gate, gate_clock, devices, halted: false });
        }
        let world = self.worlds.get(&wid).expect("Welt");
        world.io.read_only.store(ev["readOnly"] == true, Ordering::SeqCst);
        let clock = InstClock::new(wall, mono);
        lock(&self.sh.clocks).push(clock.clone());
        let conn_present = ev.get("conn").is_some();
        lock(&self.sh.conns).push(ev.get("conn").and_then(conn_of));
        let is_slave = ev["isSlave"] == true;
        let status_key = ev["statusKey"].as_str().unwrap_or("sungrowEms").to_string();
        if ev["realClock"] == true {
            TOL.with(|t| t.set(2.0));
            self.skipped.push("echte Uhr in Node: Zeitwerte mit ±2 ms verglichen".into());
        }
        let forced_hb = ev["ext"].get("forcedHeartbeatPath").is_some();
        if forced_hb {
            self.skipped.push("forcedHeartbeatPath (Box-Watchdog, SG-1 a, P07-11): status.forcedGuard nicht verglichen".into());
        }
        let env: Arc<dyn EmsEnv> = Arc::new(InstEnv { sh: self.sh.clone(), w: world.io.clone(), id });
        let bus: Arc<dyn EmsBus> = Arc::new(ReplayBus { sh: self.sh.clone(), id, modbus: ev["transportType"] == "modbus" });
        let handle: GateHandle = world.gate.clone();
        let devices = world.devices.clone();
        let c: Arc<dyn Clock> = Arc::new(clock.fake.clone());
        let mut d = EmsDeps::new(env, bus, handle, c);
        d.mono_origin = clock.origin;
        d.is_slave = is_slave;
        // Node hat keinen Schreibschutz (P07-27): die Aufzeichnungen zeigen den Regler ohne Haltezeit.
        d.write_guard = false;
        let sh = self.sh.clone();
        d.sleep = Arc::new(move |ms| {
            let sh = sh.clone();
            Box::pin(async move {
                let _ = sh.take(format!("#{id} sleep {ms}"), |o| {
                    o["k"] == "s" && o["i"].as_u64() == Some(id as u64) && o["ms"].as_u64() == Some(ms)
                });
            })
        });
        d.day_key = Arc::new(js_date_string);
        d.status_key = Some(status_key.clone());
        if conn_present {
            let sh = self.sh.clone();
            d.conn_override = Some(Arc::new(move || lock(&sh.conns).get(id).cloned().flatten()));
        }
        if let Some(s) = ev["slave"].as_u64() {
            d.slave = Some(self.inst[s as usize].ems.clone());
        } else if ev["slave"] == "fake" {
            self.skipped.push("Slave-Attrappe".into());
        }
        let ext = ev["ext"].as_object().cloned().unwrap_or_default();
        let shared_health = ext.contains_key("modbusHealth");
        if shared_health {
            self.skipped.push("vom Test geteilter Modbus-Zähler (zählt auch Fremd-Anfragen): status.health nicht verglichen".into());
            // Vom Test übergebener Zähler ohne eigenes Protokoll.
            d.modbus_health = Some(Arc::new(ModbusHealth::new(Arc::new(HealthClk(clock.clone())), None, None, None)));
        }
        let mut dir = None;
        if ev["statePath"] == true {
            let pid = ev["statePathId"].as_i64().unwrap_or(-1);
            let p = self
                .paths
                .entry(pid)
                .or_insert_with(|| {
                    let p = std::env::temp_dir().join(format!("dvhub-p07-trace-{}", uniq()));
                    std::fs::create_dir_all(&p).expect("Ordner");
                    p
                })
                .clone();
            let sp = p.join("sungrow_ems_state.json");
            if let Some(s) = ev["stateFile"].as_str() {
                std::fs::write(&sp, s).expect("Merker");
            }
            if let Some(s) = ev["writeDayFile"].as_str() {
                std::fs::write(p.join("sungrow_ems_writeday.json"), s).expect("Zähler");
            }
            d.state_path = Some(sp.clone());
            dir = Some(p);
        }
        let state_path = d.state_path.clone();
        let ems = SungrowEms::new(d);
        let dev_name: String = if is_slave { "sungrow-slave".into() } else { "sungrow-master".into() };
        let other = lock(&devices).get(&dev_name).copied();
        if let Some(other) = other {
            let conns = lock(&self.sh.conns).clone();
            if conns.get(other).cloned().flatten() != conns.get(id).cloned().flatten() {
                self.collision = true;
            }
        }
        lock(&devices).insert(dev_name, id);
        self.inst.push(Inst {
            ems,
            world: wid,
            forced_hb,
            shared_health,
            status_key,
            state_path,
            node_status: Value::Null,
            node_st: Value::Null,
            dir,
        });
    }

    fn files_now(&self, i: usize) -> (Option<String>, Option<String>) {
        let Some(p) = &self.inst[i].state_path else { return (None, None) };
        let wd = p.with_file_name("sungrow_ems_writeday.json");
        // Im Not-Halt wartet das Ablegen nur `HALT_WAIT` und läuft dann im Hintergrund weiter: verglichen wird der fertige Stand.
        for f in [p, &wd] {
            let _ = dvhub_core::durable::outcome(f, std::time::Duration::from_secs(60));
        }
        (std::fs::read_to_string(p).ok(), std::fs::read_to_string(wd).ok())
    }

    fn set_files(&self, i: usize, f: &Value) {
        let Some(p) = &self.inst[i].state_path else { return };
        let wd = p.with_file_name("sungrow_ems_writeday.json");
        for (path, v) in [(p.clone(), &f["state"]), (wd, &f["writeDay"])] {
            match v.as_str() {
                Some(s) => {
                    let _ = std::fs::write(&path, s);
                }
                None => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    async fn invoke(&mut self, i: usize, m: &str, args: &Value) -> Option<Value> {
        let e = self.inst[i].ems.clone();
        let a = |n: usize| args.get(n).cloned().unwrap_or(Value::Null);
        let s = |n: usize, d: &str| a(n).as_str().map_or_else(|| d.to_string(), str::to_string);
        Some(match m {
            "applySetpoint" => {
                let o = a(2);
                e.apply_setpoint(
                    a(0).as_f64().unwrap_or(f64::NAN),
                    &s(1, ""),
                    o["noGridCharge"] == true,
                    o["releaseForFloor"] == true,
                    o["eosGridCharge"] == true,
                )
                .await
            }
            "revoke" => e.revoke(&s(0, ""), a(1)["unlessAcceptedAfter"].as_u64()).await,
            "acceptSeq" => json!(e.accept_seq().await),
            "tick" => e.tick().await,
            "emergencyStop" => e.emergency_stop().await,
            "applyDirectCommand" => {
                let d = decision_of(&a(0));
                let c = (!a(1).is_null()).then(|| control_of(&a(1)));
                e.apply_direct_command(&d, c.as_ref()).await
            }
            "setDrivenRegulateMs" => {
                e.set_driven_regulate_ms(a(0).as_f64().unwrap_or(f64::NAN)).await;
                Value::Null
            }
            "neutralize" => e.neutralize(&s(0, "neutralize")).await,
            "stopUnowned" => e.stop_unowned(&s(0, "master_adopted")).await,
            "releaseControl" => e.release_control(&s(0, "shutdown_release")).await,
            "forceRelease" => e.force_release(&s(0, "manual_release"), a(1)["requestedAt"].as_f64().map(|x| x as i64)).await,
            "retryRelease" => {
                let o = a(0);
                e.retry_release(
                    o["masterForeignMode"].as_u64().and_then(|x| u16::try_from(x).ok()),
                    o["masterReadError"].as_str().map(str::to_string),
                )
                .await
            }
            "ownsControl" => json!(e.owns_control()),
            "stopConfirmed" => json!(e.stop_confirmed()),
            "stopConfirmedAt" => json!(e.stop_confirmed_at()),
            "releasePending" => json!(e.release_pending()),
            "releaseDue" => json!(e.release_due()),
            "status" => e.status().await,
            _ => return None,
        })
    }

    /// Einen Node-Aufruf wiedergeben und vergleichen.
    pub async fn call(&mut self, ev: &Value) {
        self.calls += 1;
        let i = ev["i"].as_u64().unwrap_or(0) as usize;
        let m = ev["m"].as_str().unwrap_or_default().to_string();
        let tag = format!("Aufruf {} #{i}.{m}", self.calls);
        let wid = self.inst[i].world;
        let io = self.worlds[&wid].io.clone();
        // Eingänge
        if let Some(d) = ev.get("cfg") {
            apply_diff(&mut lock(&io.cfg), d);
        }
        if let Some(d) = ev.get("state") {
            apply_diff(&mut lock(&io.inputs), d);
        }
        io.read_only.store(ev["readOnly"] == true, Ordering::SeqCst);
        self.sh.set_clocks(&ev["clocks"]);
        if let Some(w) = ev["clocks"].get(i).and_then(|c| c["wall"].as_f64()) {
            self.worlds[&wid].gate_clock.set(w as i64);
        }
        for (k, c) in ev["conns"].as_array().into_iter().flatten().enumerate() {
            if let Some(slot) = lock(&self.sh.conns).get_mut(k) {
                *slot = conn_of(c);
            }
        }
        for k in 0..self.inst.len() {
            match ev.get("files").and_then(|f| f.get(k)) {
                Some(f) => self.set_files(k, f),
                None => self.set_files(k, &json!({})),
            }
        }
        if let Some(p) = ev.get("stPatch").and_then(Value::as_object) {
            for (k, full) in p {
                let k: usize = k.parse().unwrap_or(0);
                let old = &self.inst[k].node_st;
                let changed: Map<String, Value> = full
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(f, v)| canon(old.get(f.as_str()).unwrap_or(&Value::Null)) != canon(v))
                    .map(|(f, v)| (f.clone(), v.clone()))
                    .collect();
                let rest = self.inst[k].ems.debug_set(&Value::Object(changed.clone())).await;
                if !rest.is_empty() {
                    self.found(format!("{tag}: _st-Eingriff nicht nachstellbar: {rest:?}"));
                }
                self.inst[k].node_st = full.clone();
            }
        }
        // Not-Halt des Tors wie der Betrieb (Not-Halt-Marke ↔ Tor-Durchgang)
        let paused = lock(&io.inputs).pointer("/ctrl/discretionaryWritesPaused") == Some(&Value::Bool(true));
        let w = self.worlds.get_mut(&wid).expect("Welt");
        if paused != w.halted {
            w.halted = paused;
            if paused {
                let _ = w.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
            } else {
                let _ = w.gate.resume("test").await;
            }
        }
        *lock(&self.sh.queue) = ev["ops"].as_array().cloned().unwrap_or_default().into();
        *lock(&self.sh.diverged) = None;
        lock(&self.sh.done).clear();
        let log_start = lock(&self.sh.logs).len();
        // Aufruf
        let Some(ret) = self.invoke(i, &m, &ev["args"]).await else {
            self.found(format!("{tag}: Methode ohne Rust-Gegenstück"));
            return;
        };
        // Bus-Folge
        let diverged = lock(&self.sh.diverged).clone();
        let rest = lock(&self.sh.queue).front().cloned();
        let n_rest = lock(&self.sh.queue).len();
        if let Some(d) = diverged {
            let done = lock(&self.sh.done).clone();
            self.found(format!("{tag}: Bus weicht ab: {d} (Rust bis dahin {:?})", &done[..done.len().saturating_sub(1)]));
        } else if let Some(rest) = rest {
            self.found(format!("{tag}: Node hat {n_rest} weitere Operation(en), zuerst {}", Shared::op_short(&rest)));
        }
        self.no_reason = m == "applyDirectCommand" && ev["args"][0].get("reason").is_none();
        // Rückgabe
        if ev.get("err").is_some() {
            self.found(format!("{tag}: Node warf {}", ev["err"]));
        } else {
            let (mut r, mut n) = (ret.clone(), ev["ret"].clone());
            if self.inst[i].shared_health && m == "status" {
                for v in [&mut r, &mut n] {
                    if let Some(x) = v.as_object_mut() {
                        x.remove("health");
                    }
                }
            }
            let mut d = Vec::new();
            diffs("ret", &r, &n, &mut d, 6);
            for x in d {
                self.found(format!("{tag}: {x}"));
            }
        }
        // Protokoll
        let logs: Vec<(usize, String, Value, Level)> = lock(&self.sh.logs)[log_start..].to_vec();
        let want = ev["logs"].as_array().cloned().unwrap_or_default();
        let rl: Vec<String> = logs.iter().map(|(i, e, _, l)| format!("#{i} {e}:{}", level_name(*l))).collect();
        let nl: Vec<String> =
            want.iter().map(|w| format!("#{} {}:{}", w["i"], w["e"].as_str().unwrap_or(""), level_name(level_of(&w["l"])))).collect();
        if rl != nl {
            self.found(format!("{tag}: Protokoll rust {rl:?} ≠ node {nl:?}"));
        } else {
            for (k, ((_, e, data, _), w)) in logs.iter().zip(&want).enumerate() {
                let mut d = Vec::new();
                diffs(&format!("log[{k}] {e}"), data, &w["d"], &mut d, 4);
                for x in d {
                    self.found(format!("{tag}: {x}"));
                }
            }
        }
        // Status je Instanz
        for (k, d) in ev["status"].as_object().into_iter().flatten() {
            let k: usize = k.parse().unwrap_or(0);
            apply_diff(&mut self.inst[k].node_status, d);
        }
        for k in 0..self.inst.len() {
            let statuses = lock(&self.worlds[&self.inst[k].world].io.statuses).clone();
            let mut r = statuses.get(&self.inst[k].status_key).cloned().unwrap_or(Value::Null);
            let mut n = self.inst[k].node_status.clone();
            for v in [&mut r, &mut n] {
                if let Some(m) = v.as_object_mut() {
                    if self.inst[k].forced_hb {
                        m.remove("forcedGuard");
                    }
                    if self.inst[k].shared_health {
                        m.remove("health");
                    }
                }
            }
            let mut d = Vec::new();
            diffs(&format!("status#{k}"), &r, &n, &mut d, 6);
            for x in d {
                self.found(format!("{tag}: {x}"));
            }
        }
        // _st-Felder
        for (k, d) in ev["stAfter"].as_object().into_iter().flatten() {
            let k: usize = k.parse().unwrap_or(0);
            apply_diff(&mut self.inst[k].node_st, d);
        }
        for k in 0..self.inst.len() {
            // Felder, die Node nie gesetzt hat (undefined → null), werden nicht verglichen.
            let mut r = self.inst[k].ems.debug_st().await;
            if let (Some(rm), Some(nm)) = (r.as_object_mut(), self.inst[k].node_st.as_object()) {
                rm.retain(|f, _| {
                    nm.get(f).is_some_and(|v| !v.is_null()) || f == "target" || f == "dev" || f == "lastMasterWrite" || f == "decision"
                });
            }
            let mut d = Vec::new();
            diffs(&format!("_st#{k}"), &r, &self.inst[k].node_st, &mut d, 6);
            for x in d {
                self.found(format!("{tag}: {x}"));
            }
        }
        // Merker-Dateien
        for k in 0..self.inst.len() {
            let want = ev.get("filesAfter").and_then(|f| f.get(k)).cloned().unwrap_or(json!({}));
            let (s, w) = self.files_now(k);
            for (name, r, n) in [("Merker", s, &want["state"]), ("Schreibzähler", w, &want["writeDay"])] {
                let rj = r.as_deref().and_then(|x| serde_json::from_str::<Value>(x).ok());
                let nj = n.as_str().and_then(|x| serde_json::from_str::<Value>(x).ok());
                let mut d = Vec::new();
                diffs(&format!("{name}#{k}"), &rj.unwrap_or(Value::Null), &nj.unwrap_or(Value::Null), &mut d, 4);
                for x in d {
                    self.found(format!("{tag}: {x}"));
                }
            }
        }
        // Uhren nach dem Aufruf (vom Test im Transport vorgestellt)
        if let Some(ca) = ev.get("clocksAfter") {
            self.sh.set_clocks(ca);
        }
    }

    pub fn cleanup(&self) {
        for i in &self.inst {
            if let Some(d) = &i.dir {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
}

/// Ergebnis einer Spur-Datei.
#[derive(Default)]
pub struct Report {
    /// Befunde, die als Grenze der Wiedergabe gezählt (nicht verglichen) wurden.
    pub skipped: usize,
    pub tests: usize,
    pub calls: usize,
    pub fns: usize,
    pub found: Vec<String>,
    pub notes: Vec<String>,
}

/// Alle Tests einer Spur-Datei wiedergeben. `pure` prüft eine reine Funktion (Name, Argumente) → Rust-Ergebnis oder
/// `None` (kein Rust-Gegenstück in diesem Crate).
pub async fn replay_file(trace: &Value, only: Option<&str>, pure: &dyn Fn(&str, &Value) -> Option<Value>) -> Report {
    let mut rep = Report::default();
    let cfg_base = trace["cfgBase"].clone();
    for t in trace["tests"].as_array().into_iter().flatten() {
        let name = t["name"].as_str().unwrap_or_default();
        if only.is_some_and(|o| !name.contains(o)) {
            continue;
        }
        TOL.with(|x| x.set(0.0));
        rep.tests += 1;
        let mut run = Run::new(name, &cfg_base);
        run.concurrent = t["events"].as_array().into_iter().flatten().any(|e| e.get("concurrent") == Some(&Value::Bool(true)));
        for ev in t["events"].as_array().into_iter().flatten() {
            match ev["k"].as_str() {
                Some("new") => run.create(ev),
                Some("call") => {
                    if ev.get("concurrent") == Some(&Value::Bool(true)) {
                        rep.notes.push(format!("{name}: gleichzeitiger Aufruf, nacheinander wiedergegeben"));
                    }
                    run.call(ev).await;
                }
                Some("fn") => {
                    run.fns += 1;
                    let fname = ev["name"].as_str().unwrap_or_default();
                    match pure(fname, &ev["args"]) {
                        Some(r) => {
                            let mut d = Vec::new();
                            diffs(&format!("{fname}{}", short(&ev["args"])), &r, &ev["ret"], &mut d, 4);
                            for x in d {
                                run.found(x);
                            }
                        }
                        None => rep.notes.push(format!("ohne Rust-Gegenstück: {fname}")),
                    }
                }
                _ => {}
            }
        }
        if t.get("stray").is_some() {
            rep.notes.push(format!("{name}: Bus-Operationen außerhalb eines Aufrufs"));
        }
        rep.notes.extend(lock(&run.sh.notes).iter().map(|n| format!("{name}: {n}")));
        rep.notes.extend(run.skipped.iter().filter(|n| !n.contains(": Aufruf ")).map(|n| format!("{name}: {n}")));
        let lim: Vec<&String> = run.skipped.iter().filter(|n| n.contains(": Aufruf ")).collect();
        if !lim.is_empty() {
            rep.notes.push(format!("{name}: {} Befunde als Grenze der Wiedergabe gezählt, z. B. {}", lim.len(), short(&json!(lim[0]))));
        }
        rep.calls += run.calls;
        rep.fns += run.fns;
        rep.found.append(&mut run.found);
        rep.skipped += run.skipped.iter().filter(|s| s.contains(": Aufruf ")).count();
        run.cleanup();
    }
    rep.notes.sort();
    rep.notes.dedup();
    rep
}
