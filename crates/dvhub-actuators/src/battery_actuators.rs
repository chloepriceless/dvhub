//! `services/inverter/battery-actuators.js` @84694cce — Verzeichnis der Akku-Aktuatoren, Regler-Einstellungen,
//! Messwerte für den Regler und der gemeinsame Netz-Sollwert-Regler (`createRegulatedBatteryActuator`) für die
//! Hersteller ohne eigenen Kernvertrag (GoodWe ET, AlphaESS SMILE, Sofar, Solis).
//!
//! Abweichung zu Node: Das Verzeichnis ist eine feste Liste ([`KNOWN`]) statt einer Laufzeit-Anmeldung
//! (`registerBatteryActuator`) — Rust hat keine Seiteneffekt-Importe; Namensregel und `BUILTIN_EMULATE` gelten gleich.

use crate::battery_core::{CoreDeps, Dep, Lv, undef};
use crate::ems::{EmsDecision, EmsInput, decide_ems_command};
use crate::js::{JsError, JsResult, day_key_berlin, fin_num, get, is_true, js_num, num, obj, path, to_js_string, words_json};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Die vier Akku-Ziele, die ein Aktuator bedienen kann.
pub const BATTERY_ACTUATOR_TARGETS: [&str; 4] = ["gridSetpointW", "chargeCurrentA", "minSocPct", "maxDischargeW"];
/// emulate-Namen, die NICHT über das Verzeichnis laufen (eigener Weg in schedule-eval.js).
pub const BUILTIN_EMULATE: [&str; 1] = ["sungrow-ems"];
/// Alle Aktuatoren: die zwölf, die Node @84694cce über `actuators/index.js` anmeldet, dazu nur in Rust `foxess-h1`,
/// `lg-ess-home-http` und `sma-speedwire`; sortiert wie `listBatteryActuators`.
pub const KNOWN: [&str; 15] = [
    "alphaess-smile",
    "deye-hp3",
    "deye-lp1",
    "deye-lv",
    "foxess-h1",
    "goodwe-et",
    "growatt-sph",
    "huawei-sun2000",
    "kostal-plenticore",
    "lg-ess-home-http",
    "sma-speedwire",
    "solaredge-storedge",
    "solax-g4",
    "sofar",
    "solis",
];

/// `NAME_RE = /^[a-z0-9][a-z0-9-]{0,40}$/`.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 41
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `listBatteryActuators()`.
pub fn list_battery_actuators() -> Vec<&'static str> {
    let mut v = KNOWN.to_vec();
    v.sort_unstable();
    v
}

/// `configuredBatteryActuators(cfg)`: eingeschaltete Akku-Ziele mit emulate-Namen (ohne `sungrow-ems`), sortiert.
pub fn configured_battery_actuators(cfg: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in BATTERY_ACTUATOR_TARGETS {
        let Some(c) = path(cfg, "controlWrite").and_then(|cw| get(cw, t)) else { continue };
        if is_true(get(c, "enabled"))
            && let Some(e) = get(c, "emulate").and_then(Value::as_str)
            && !BUILTIN_EMULATE.contains(&e)
            && !out.iter().any(|x| x == e)
        {
            out.push(e.to_string());
        }
    }
    // GoodWe (Rust-Zusatz): Der Aktuator bleibt auch bei ausgeschalteter Steuerung da. Er gibt eigene Vorgaben zurück und holt
    // ein Gerät aus dem Rückfall nach Fristablauf ([`Vendor::watchdog`]); dafür reicht es nicht, ihn nur bei „enabled“ anzulegen.
    if path(cfg, "controlWrite.gridSetpointW.emulate").and_then(Value::as_str) == Some("goodwe-et") && !out.iter().any(|x| x == "goodwe-et")
    {
        out.push("goodwe-et".into());
    }
    out.sort();
    out
}

/// `readbackMismatch(name, what, want, got)`.
pub fn readback_mismatch(name: &str, what: &str, want: &Value, got: &Value) -> JsError {
    JsError::coded(
        "readback_mismatch",
        format!(
            "{name}: Rücklesung {what} weicht ab (soll {}, ist {})",
            serde_json::to_string(want).unwrap_or_default(),
            serde_json::to_string(got).unwrap_or_default()
        ),
    )
}

/// `REG_DEFAULTS`.
pub fn reg_defaults() -> Value {
    json!({
        "bandW": 300, "gain": 0.7, "minPowerW": 50, "stepW": 100, "regulateEveryMs": 10000, "telemetryMaxAgeMs": 20000,
        "targetMaxAgeMs": 120000, "deviceRecheckMs": 60000, "keepaliveMs": 0, "maxPowerW": null,
    })
}

/// `resolveRegulatorOptions(conf, vendorDefaults)`.
pub fn resolve_regulator_options(conf: Option<&Value>, vendor_defaults: &Value) -> Value {
    let empty = Value::Object(Map::new());
    let o = conf.and_then(|c| get(c, "batteryActuator")).filter(|v| v.is_object()).unwrap_or(&empty);
    let mut base = reg_defaults().as_object().cloned().unwrap_or_default();
    let reg_keys: Vec<String> = base.keys().cloned().collect();
    if let Some(v) = vendor_defaults.as_object() {
        for (k, x) in v {
            base.insert(k.clone(), x.clone());
        }
    }
    let base = Value::Object(base);
    let n = |k: &str, min: f64| -> Value {
        let v = js_num(get(o, k));
        if v.is_finite() && v >= min { num(v) } else { get(&base, k).cloned().unwrap_or(Value::Null) }
    };
    let mut m = Map::new();
    for (k, min) in [
        ("bandW", 0.0),
        ("gain", 0.1),
        ("minPowerW", 0.0),
        ("stepW", 0.0),
        ("regulateEveryMs", 2000.0),
        ("telemetryMaxAgeMs", 1000.0),
        ("targetMaxAgeMs", 10000.0),
        ("deviceRecheckMs", 5000.0),
        ("keepaliveMs", 0.0),
    ] {
        m.insert(k.into(), n(k, min));
    }
    // Rust-Zusatz (nur FoxESS): Obergrenze des Regeltakts, damit er den Geräte-Watchdog nicht überholt.
    let cap = js_num(get(vendor_defaults, "maxRegulateEveryMs"));
    if cap > 0.0 && m.get("regulateEveryMs").is_some_and(|v| js_num(Some(v)) > cap) {
        m.insert("regulateEveryMs".into(), num(cap));
    }
    let mp = js_num(get(o, "maxPowerW"));
    let bp = js_num(get(&base, "maxPowerW"));
    m.insert(
        "maxPowerW".into(),
        if mp > 0.0 {
            num(mp)
        } else if bp > 0.0 {
            num(bp)
        } else {
            Value::Null
        },
    );
    if let Some(v) = vendor_defaults.as_object() {
        for (k, d) in v {
            let dn = js_num(Some(d));
            if reg_keys.contains(k) || !dn.is_finite() || d.is_null() {
                continue;
            }
            let x = js_num(get(o, k));
            m.insert(k.clone(), num(if x.is_finite() && x >= 0.0 { x } else { dn }));
        }
    }
    Value::Object(m)
}

/// `feedInBlockedNow(state)` über die Steuer-Flags (`state.ctrl`).
pub fn feed_in_blocked_now(ctrl: &Value) -> bool {
    get(ctrl, "_lastDvFeedIn") == Some(&Value::Bool(false))
        || is_true(get(ctrl, "_dvPartialBlock"))
        || is_true(get(ctrl, "forcedOff"))
        || is_true(get(ctrl, "negativePriceActive"))
}

// ------------------------------------------------------------------------------------------- Regler (Hersteller) --

/// Geräte, bei denen jeder Write eine Frist startet: Ohne neuen Write fällt das Gerät in einen Zustand, in dem es steht
/// (GoodWe ET, [`Vendor::lapsed`]).
#[derive(Debug, Clone, Copy)]
pub struct Watchdog {
    /// So alt darf der letzte Write höchstens werden.
    pub refresh_ms: f64,
    /// So oft liest DVhub, solange es noch keinen Rückfall gesehen hat.
    pub poll_ms: f64,
}

/// Einordnung des Gerätezustands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Eigenverbrauch des Herstellers — DVhub darf übernehmen.
    Neutral,
    /// DVhubs Betrieb.
    Ours,
    /// Anderes EMS/App — nie überschreiben.
    Foreign,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Ours => "ours",
            Self::Foreign => "foreign",
        }
    }
}

/// Grenzen, unter denen der Regler den Befehl der letzten Entscheidung gebildet hat (`decide_ems_command`). Hersteller, die
/// die Leistung selbst umrechnen (FoxESS: Wirkleistung am AC-Anschluss = PV + Entladung), wenden sie auf ihre frischere
/// Messung noch einmal an. Rust-Zusatz, Node kennt ihn nicht.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bounds {
    /// Laden nur aus dem PV-Überschuss (Ziel ≤ 0 oder „Netzladen gesperrt“).
    pub charge_pv_only: bool,
    /// Entladen nur für die Hauslast (Ziel ≥ 0, Einspeisung oder Laden gesperrt).
    pub discharge_load_only: bool,
    /// Hauslast der Messung, auf der die Entscheidung beruht.
    pub load_w: Option<f64>,
    /// Netzanschluss-Decke für den Bezug (`grid_hooks.battery_ceiling_w`); Ladung darf den Bezug nicht darüber treiben.
    pub import_ceiling_w: Option<f64>,
}

/// `ctx` von `vendor.apply`.
pub struct ApplyCtx<'a> {
    pub entering: bool,
    pub keepalive: bool,
    pub bounds: Bounds,
    pub saved: &'a Value,
    pub opts: &'a Value,
}

/// Registerbild eines Herstellers für den gemeinsamen Regler.
#[async_trait]
pub trait Vendor: Send + Sync {
    fn name(&self) -> &'static str;
    fn defaults(&self) -> Value;
    async fn read_device(&self, io: &RegIo) -> JsResult<Value>;
    fn classify(&self, dev: &Value, owned: bool) -> Class;
    /// `checkDevice` (optional): `None` = keine Prüfung, sonst `{ ok, error?, text? }`.
    async fn check_device(&self, _io: &RegIo) -> JsResult<Option<Value>> {
        Ok(None)
    }
    async fn capture(&self, io: &RegIo, dev: &Value) -> JsResult<Value>;
    /// Rückgabe `Some(dev)` ersetzt den Gerätezustand (Node: `back !== undefined`).
    async fn apply(&self, io: &RegIo, cmd: &Value, ctx: ApplyCtx<'_>) -> JsResult<Option<Value>>;
    async fn restore(&self, io: &RegIo, saved: &Value) -> JsResult<()>;
    /// Schlug die Übernahme (`entering`) nach einzelnen Writes fehl, kann ein Hersteller seine schon gesetzten Werte
    /// kontrolliert zurücknehmen. `true` = zurückgenommen, DVhub führt das Gerät nicht mehr (Abweichung A-P06-ENTRY-1:
    /// Node lässt den selbst gesetzten Startbefehl stehen und gibt den Besitz beim nächsten Prüfen als „fremd“ ab).
    async fn rollback_entry(&self, _io: &RegIo, _saved: &Value) -> JsResult<bool> {
        Ok(false)
    }
    /// Rust-Zusatz (nur FoxESS): der Hersteller schreibt in **jedem** Regelschritt, der Rahmen überspringt „Befehl unverändert“ nicht
    /// (das Wort am Gerät hängt auch von der PV und den Grenzen ab, nicht nur vom Akku-Befehl).
    fn always_apply(&self) -> bool {
        false
    }
    /// Rust-Zusatz (nur FoxESS): kein Dauerspeicher. Nach einem Neustart gilt DVhub als nicht im Besitz und tritt neu ein; das
    /// Gerät räumt selbst auf (Timeout).
    fn persists(&self) -> bool {
        true
    }
    /// Rust-Zusatz (GoodWe): Frist je Write.
    fn watchdog(&self) -> Option<Watchdog> {
        None
    }
    /// Das Gerät steht im Rückfallzustand nach abgelaufener Frist.
    fn lapsed(&self, _dev: &Value) -> bool {
        false
    }
    /// Den Ruhezustand des Geräts neu schreiben (GoodWe: „Auto“).
    async fn write_idle(&self, _io: &RegIo) -> JsResult<()> {
        Ok(())
    }
    /// Rust-Zusatz (FoxESS, GoodWe): Betreiber-Schalter, die **alle** ein echtes JSON-`true` haben müssen, sonst regelt der Aktuator nicht.
    fn enable_switches(&self) -> &'static [&'static str] {
        &[]
    }
    /// Rust-Zusatz (nur FoxESS): Die Freigabe schreibt auch dann, wenn `read_device` scheitert (bei Not-Halt und Dienstende gibt
    /// es keinen zweiten Versuch).
    fn release_without_read(&self) -> bool {
        false
    }
    fn has_cleanup(&self) -> bool {
        false
    }
    async fn cleanup(&self, _io: &RegIo, _saved: &Value, _dev: &Value, _recent: &[Value], _opts: &Value) -> JsResult<()> {
        Ok(())
    }
}

/// `io` des Reglers: Lesen, der eine Schreibweg `submit`, Meldungen.
pub struct RegIo {
    deps: Arc<dyn CoreDeps>,
    name: &'static str,
    restoring: AtomicBool,
    keepalive: AtomicBool,
    /// Writes des laufenden `apply`, die das Gerät angenommen hat (Rücklesung nicht „abweichend“): nur dann gibt es bei
    /// einem Fehlschlag der Übernahme etwas zurückzunehmen.
    applied: AtomicUsize,
}

impl RegIo {
    /// Rücklesen nach einem Write, mit Nachfrist ([`crate::battery_core::readback`]).
    pub(crate) async fn read_back(&self, address: u32, words: &[u16]) -> JsResult<Vec<u16>> {
        crate::battery_core::readback(
            || self.read(3, address, words.len() as u32),
            |back| !back.iter().zip(words).any(|(b, w)| b != w),
            || !self.is_restoring() && self.deps.has(Dep::IsHalted) && self.deps.is_halted().ok() == Some(Value::Bool(true)),
        )
        .await
    }

    /// Aktuelle Konfiguration (live, nicht der Schnappschuss des Schritts) – für Schalter, die vor jedem Write gelten.
    pub fn cfg(&self) -> dvhub_core::SharedConfig {
        self.deps.get_cfg()
    }
    /// Monotone Millisekunden (für Pausen nach abgelehnten Writes).
    pub fn mono(&self) -> f64 {
        self.deps.mono_now()
    }
    /// Der laufende Write gehört zu einer Freigabe (`restore`): er darf auch bei ausgeschaltetem Schalter hinaus.
    pub fn is_restoring(&self) -> bool {
        self.restoring.load(Ordering::SeqCst)
    }
    /// Das Gerät hat den letzten Write angenommen.
    pub fn note_applied(&self) {
        self.applied.fetch_add(1, Ordering::SeqCst);
    }
    /// Die Rücklesung zeigte einen anderen Wert: der letzte Write gilt nicht als angenommen.
    pub fn note_not_applied(&self) {
        // Ein `apply` läuft nie nebenläufig (Sperre `op`): Lesen und Schreiben genügen.
        self.applied.store(self.applied.load(Ordering::SeqCst).saturating_sub(1), Ordering::SeqCst);
    }
    pub async fn read(&self, fc: u8, address: u32, count: u32) -> JsResult<Vec<u16>> {
        let r = self.deps.read(fc.into(), address.into(), count.into(), undef()).await?;
        let words = crate::js::words_of(&r);
        if words.len() < count as usize {
            return Err(JsError::new(format!("{}: unvollständige Antwort", self.name)));
        }
        Ok(words)
    }
    /// `io.submit({ point, value, fn, args: [{ address, value|values }] })`.
    pub async fn submit(&self, point: &str, value: f64, address: u32, words: &[u16], multi: bool) -> JsResult<Value> {
        let mut a = Map::new();
        a.insert("address".into(), address.into());
        if multi {
            a.insert("values".into(), words_json(words));
        } else {
            a.insert("value".into(), words.first().copied().unwrap_or(0).into());
        }
        let mut op = Map::new();
        op.insert("source".into(), self.name.into());
        op.insert("point".into(), point.into());
        op.insert("value".into(), num(value));
        op.insert("fn".into(), if multi { "mbWriteMultiple" } else { "mbWriteSingle" }.into());
        op.insert("args".into(), Value::Array(vec![Value::Object(a)]));
        let restoring = self.restoring.load(Ordering::SeqCst);
        if restoring {
            op.insert("restore".into(), true.into());
        }
        if self.keepalive.load(Ordering::SeqCst) && !restoring {
            op.insert("keepalive".into(), true.into());
        }
        let r = self.deps.submit(Value::Object(op)).await?;
        if let Some(o) = get(&r, "outcome").and_then(Value::as_str)
            && o.starts_with("blocked")
        {
            let code = if o.contains("halt") { "emergency_stop_active" } else { "gate_blocked" };
            return Err(JsError::coded(code, format!("gate {o}")));
        }
        Ok(r)
    }
    /// Schreiben (FC 16) und zurücklesen; Abweichung → `readback_mismatch`.
    pub async fn write_checked(&self, point: &str, address: u32, words: &[u16], value: f64, what: &str) -> JsResult<Vec<u16>> {
        self.submit(point, value, address, words, true).await?;
        self.note_applied();
        let same = |back: &[u16]| !back.iter().zip(words).any(|(b, w)| b != w);
        let back = self.read_back(address, words).await?;
        if !same(&back) {
            self.note_not_applied();
            return Err(readback_mismatch(self.name, what, &words_json(words), &words_json(&back)));
        }
        Ok(back)
    }
    pub fn log(&self, event: &str, data: Value, level: Lv) {
        let mut m = Map::new();
        m.insert("actuator".into(), self.name.into());
        if let Value::Object(d) = data {
            m.extend(d);
        }
        self.deps.push_log(event, Value::Object(m), level);
    }
}

/// So oft in Folge darf die Geräteprüfung während der Steuerung unlesbar sein.
const CHECK_FAILS_MAX: u8 = 3;

#[derive(Default)]
struct Target {
    setpoint_w: f64,
    source: Value,
    at: f64,
    mono_at: f64,
    no_grid_charge: bool,
    release_for_floor: bool,
}

struct St {
    owned: bool,
    saved: Value,
    recent: Vec<Value>,
    target: Option<Target>,
    last_cmd: Option<Value>,
    last_write_mono: Option<f64>,
    last_step_mono: Option<f64>,
    last_check_mono: Option<f64>,
    dev: Value,
    decision: Value,
    error: Option<String>,
    last_error_log: Option<(String, f64)>,
    writes_day: Option<String>,
    writes_count: f64,
    entered_at: Value,
    released_at: Value,
    restored_after_restart: bool,
    bounds: Bounds,
    /// Frist-Geräte: DVhub hat hier schon einmal gesteuert (Ablage vorhanden).
    wrote: bool,
    /// Frist-Geräte: Das Gerät ist in diesem Lauf in den Rückfall gegangen, DVhub frischt seither auch die Ruhe auf.
    armed: bool,
    watch_mono: Option<f64>,
    /// Letzter gemeldeter Befund von `check_device`.
    checked: Option<String>,
    /// Wie oft in Folge die Geräteprüfung während der Steuerung nicht lesbar war.
    check_fails: u8,
    /// Durfte DVhub im letzten Takt steuern? Beim Ausschalten verfallen die Hinweise.
    switched_on: bool,
}

/// `createRegulatedBatteryActuator(deps, vendor)`.
pub struct RegulatedActuator {
    deps: Arc<dyn CoreDeps>,
    vendor: Arc<dyn Vendor>,
    io: RegIo,
    st: Mutex<St>,
    op: tokio::sync::Mutex<()>,
}

fn same_cmd(a: Option<&Value>, b: Option<&Value>, step_w: f64) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    if get(a, "command") != get(b, "command") {
        return false;
    }
    if get(a, "command").and_then(Value::as_str) == Some("stop") {
        return true;
    }
    (js_num(get(a, "powerW")) - js_num(get(b, "powerW"))).abs() < step_w.max(1.0)
}

impl RegulatedActuator {
    pub fn new(deps: Arc<dyn CoreDeps>, vendor: Arc<dyn Vendor>) -> Self {
        let name = vendor.name();
        let persisted = if vendor.persists() && deps.has(Dep::Store) { deps.store_load().unwrap_or(Value::Null) } else { Value::Null };
        let owned = is_true(get(&persisted, "owned"));
        let recent = if owned {
            get(&persisted, "recent").and_then(Value::as_array).map(|a| a[a.len().saturating_sub(3)..].to_vec()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let st = St {
            owned,
            saved: if owned { get(&persisted, "saved").cloned().unwrap_or(Value::Null) } else { Value::Null },
            recent,
            target: None,
            last_cmd: None,
            last_write_mono: None,
            last_step_mono: None,
            last_check_mono: None,
            dev: Value::Null,
            decision: Value::Null,
            error: None,
            last_error_log: None,
            writes_day: None,
            writes_count: 0.0,
            entered_at: Value::Null,
            released_at: Value::Null,
            restored_after_restart: owned,
            bounds: Bounds::default(),
            wrote: !persisted.is_null(),
            armed: false,
            watch_mono: None,
            checked: None,
            check_fails: 0,
            switched_on: false,
        };
        if owned {
            deps.push_log(
                "battery_actuator_owned_after_restart",
                obj([
                    ("actuator", name.into()),
                    (
                        "text",
                        format!("{name}: DVhub hatte die Akku-Steuerung vor dem Neustart — die gesicherten Kundenwerte werden zurückgestellt, sobald kein frischer Sollwert vorliegt.")
                            .into(),
                    ),
                ]),
                Lv::Warn,
            );
        }
        let io = RegIo {
            deps: Arc::clone(&deps),
            name,
            restoring: AtomicBool::new(false),
            keepalive: AtomicBool::new(false),
            applied: AtomicUsize::new(0),
        };
        Self { deps, vendor, io, st: Mutex::new(st), op: tokio::sync::Mutex::new(()) }
    }

    fn s(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn name(&self) -> &'static str {
        self.vendor.name()
    }
    fn now(&self) -> f64 {
        self.deps.now()
    }
    fn mono(&self) -> f64 {
        self.deps.mono_now()
    }
    fn halted(&self) -> bool {
        self.deps.has(Dep::IsHalted) && self.deps.is_halted().ok() == Some(Value::Bool(true))
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        self.deps.push_log(event, data, level);
    }

    /// Besitz + Sicherung ablegen; `false` = nicht gespeichert.
    fn save(&self) -> bool {
        if !self.vendor.persists() || !self.deps.has(Dep::Store) {
            return true;
        }
        match self.deps.store_save(self.store_payload()) {
            Ok(()) => true,
            Err(e) => {
                self.push_log(
                    "battery_actuator_store_error",
                    obj([("actuator", self.name().into()), ("error", e.message.into())]),
                    Lv::Error,
                );
                false
            }
        }
    }

    fn store_payload(&self) -> Value {
        {
            let s = self.s();
            if s.owned {
                obj([
                    ("owned", true.into()),
                    ("saved", s.saved.clone()),
                    ("recent", Value::Array(s.recent.clone())),
                    ("at", num(self.now())),
                ])
            } else {
                obj([("owned", false.into()), ("at", num(self.now()))])
            }
        }
    }

    fn opts(&self) -> Value {
        let cfg = self.deps.get_cfg();
        resolve_regulator_options(path(&cfg, "controlWrite.gridSetpointW"), &self.vendor.defaults())
    }

    fn count_write(&self) {
        let day = day_key_berlin(self.now());
        let mut s = self.s();
        if s.writes_day.as_deref() != Some(&day) {
            s.writes_day = Some(day);
            s.writes_count = 0.0;
        }
        s.writes_count += 1.0;
    }

    /// Gleichen Fehler höchstens alle 60 s melden.
    fn log_err(&self, key: String, event: &str, data: Value) {
        let t = self.mono();
        {
            let mut s = self.s();
            if let Some((k, at)) = &s.last_error_log
                && *k == key
                && t - at < 60000.0
            {
                return;
            }
            s.last_error_log = Some((key, t));
        }
        let mut m = Map::new();
        m.insert("actuator".into(), self.name().into());
        if let Value::Object(d) = data {
            m.extend(d);
        }
        self.push_log(event, Value::Object(m), Lv::Warn);
    }

    fn caps(cfg: &Value, opts: &Value) -> (Option<f64>, Option<f64>) {
        let empty = Value::Object(Map::new());
        let opt = get(cfg, "optimizer").unwrap_or(&empty);
        let gl = js_num(path(cfg, "gridConnection.limitKw"));
        let grid = (gl > 0.0).then_some(gl * 1000.0);
        let pick = |xs: &[Option<f64>]| xs.iter().flatten().copied().filter(|x| *x > 0.0).reduce(f64::min);
        let n = |v: Option<&Value>| Some(js_num(v));
        (
            pick(&[n(get(opt, "maxChargeW")), n(get(opts, "maxPowerW")), grid]),
            pick(&[n(get(opt, "maxDischargeW")), n(get(opts, "maxPowerW"))]),
        )
    }

    async fn decide(&self, cfg: &Value, opts: &Value) -> Value {
        let t = self.mono();
        if self.disabled(cfg) {
            return obj([("mode", "self".into()), ("reason", "control_disabled".into())]);
        }
        let (sp, mono_at, ngc, rff) = {
            let s = self.s();
            match &s.target {
                None => return obj([("mode", "self".into()), ("reason", "no_setpoint".into())]),
                Some(tg) => (tg.setpoint_w, tg.mono_at, tg.no_grid_charge, tg.release_for_floor),
            }
        };
        if t - mono_at > js_num(get(opts, "targetMaxAgeMs")) {
            return obj([("mode", "self".into()), ("reason", "target_expired".into())]);
        }
        if rff {
            return obj([("mode", "self".into()), ("reason", "soc_floor_unknown".into())]);
        }
        let tel = if self.deps.has(Dep::Telemetry) { self.deps.telemetry(opts.clone()).await.unwrap_or(Value::Null) } else { Value::Null };
        let (mc, md) = Self::caps(cfg, opts);
        let charge_blocked = self.deps.has(Dep::ChargeBlocked) && self.deps.charge_blocked().ok() == Some(Value::Bool(true));
        let feed_blocked = self.deps.has(Dep::FeedInBlocked) && self.deps.feed_in_blocked().ok() == Some(Value::Bool(true));
        let mut i = EmsInput::new();
        i.setpoint_w = Some(sp);
        i.grid_import_w = fin_num(get(&tel, "gridImportW"));
        i.battery_w = fin_num(get(&tel, "batteryW"));
        i.pv_w = fin_num(get(&tel, "pvW"));
        i.load_w = fin_num(get(&tel, "loadW"));
        i.max_charge_w = mc;
        i.max_discharge_w = md;
        i.band_w = js_num(get(opts, "bandW"));
        i.gain = js_num(get(opts, "gain"));
        i.min_power_w = js_num(get(opts, "minPowerW"));
        i.no_grid_charge = ngc;
        i.no_charge = charge_blocked;
        i.discharge_load_only = charge_blocked || feed_blocked;
        // Grenzen der Entscheidung für Hersteller, die die Leistung selbst umrechnen: vor jedem Forced-Pfad gesetzt.
        let gg = self.deps.grid_guard();
        self.s().bounds = Bounds {
            charge_pv_only: sp <= 0.0 || ngc,
            discharge_load_only: sp >= 0.0 || charge_blocked || feed_blocked || gg.share_locked,
            load_w: fin_num(get(&tel, "loadW")),
            import_ceiling_w: gg.import_ceiling_w.filter(|c| c.is_finite()),
        };
        let (command, power_w, reason) = match decide_ems_command(&i) {
            EmsDecision::SelfMode { reason } => return obj([("mode", "self".into()), ("reason", reason.into())]),
            EmsDecision::Forced { command, power_w, reason } => (command.as_str(), power_w, reason),
        };
        if command == "discharge" {
            let floor = match path(cfg, "optimizer.hardFloorSocPct") {
                None | Some(Value::Null) => 5.0,
                v => js_num(v),
            };
            let Some(soc) = fin_num(get(&tel, "socPct")) else {
                return obj([("mode", "self".into()), ("reason", "soc_unknown".into())]);
            };
            if floor.is_finite() && soc < floor {
                return obj([
                    ("mode", "forced".into()),
                    ("command", "stop".into()),
                    ("powerW", 0.into()),
                    ("reason", "discharge_floor".into()),
                    ("setpointW", num(sp)),
                ]);
            }
        }
        obj([
            ("mode", "forced".into()),
            ("command", command.into()),
            ("powerW", num(power_w)),
            ("reason", reason.into()),
            ("setpointW", num(sp)),
        ])
    }

    async fn drop_ownership(&self, dev: &Value, cls: Class, reason: &str) -> JsResult<()> {
        let name = self.name();
        self.push_log(
            "battery_actuator_device_left",
            obj([
                ("actuator", name.into()),
                ("reason", reason.into()),
                ("device", dev.clone()),
                (
                    "text",
                    format!("{name}: Das Gerät steht nicht mehr in DVhubs Akku-Steuerung — DVhub schreibt den Akku-Betrieb nicht zurück.")
                        .into(),
                ),
            ]),
            Lv::Warn,
        );
        let saved = self.s().saved.clone();
        if cls == Class::Neutral && self.vendor.has_cleanup() && !saved.is_null() {
            let recent = self.s().recent.clone();
            self.io.restoring.store(true, Ordering::SeqCst);
            let r = self.vendor.cleanup(&self.io, &saved, dev, &recent, &self.opts()).await;
            self.io.restoring.store(false, Ordering::SeqCst);
            r?;
            self.count_write();
        }
        {
            let mut s = self.s();
            s.owned = false;
            s.saved = Value::Null;
            s.last_cmd = None;
            s.recent.clear();
            s.restored_after_restart = false;
        }
        self.save();
        Ok(())
    }

    async fn do_release(&self, reason: &str) -> Value {
        if !self.s().owned {
            return obj([("ok", true.into()), ("skipped", true.into()), ("reason", "not_owned".into())]);
        }
        let r: JsResult<Value> = async {
            let saved = self.s().saved.clone();
            if saved.is_null() {
                return Err(JsError::new(format!("{}: keine gesicherten Kundenwerte — nichts zurückgestellt", self.name())));
            }
            let dev = match self.vendor.read_device(&self.io).await {
                Ok(d) => d,
                Err(_) if self.vendor.release_without_read() => Value::Null,
                Err(e) => return Err(e),
            };
            self.s().dev = dev.clone();
            let cls = self.vendor.classify(&dev, true);
            if cls != Class::Ours {
                self.drop_ownership(&dev, cls, reason).await?;
                self.s().error = None;
                return Ok(obj([("ok", true.into()), ("skipped", true.into()), ("reason", format!("device_{}", cls.as_str()).into())]));
            }
            self.io.restoring.store(true, Ordering::SeqCst);
            let r = self.vendor.restore(&self.io, &saved).await;
            self.io.restoring.store(false, Ordering::SeqCst);
            r?;
            self.count_write();
            {
                let now = self.now();
                let mut s = self.s();
                s.owned = false;
                s.saved = Value::Null;
                s.last_cmd = None;
                s.recent.clear();
                s.dev = Value::Null;
                s.error = None;
                s.released_at = num(now);
                s.restored_after_restart = false;
                s.watch_mono = Some(self.mono());
            }
            self.save();
            self.push_log("battery_actuator_release", obj([("actuator", self.name().into()), ("reason", reason.into())]), Lv::Omit);
            Ok(obj([("ok", true.into())]))
        }
        .await;
        match r {
            Ok(v) => v,
            Err(e) => {
                self.s().error = Some(e.message.clone());
                self.log_err(
                    format!("release:{}", e.message),
                    "battery_actuator_release_failed",
                    obj([("reason", reason.into()), ("error", e.message.clone().into())]),
                );
                obj([("ok", false.into()), ("error", e.message.into())])
            }
        }
    }

    fn fail(&self, key: &str, event: &str, e: &JsError) {
        self.s().error = Some(e.message.clone());
        self.log_err(format!("{key}:{}", e.message), event, obj([("error", e.message.clone().into())]));
    }

    fn read_error(&self, e: &JsError) -> Value {
        obj([("ok", false.into()), ("readError", true.into()), ("error", format!("{}_read_error: {}", self.name(), e.message).into())])
    }

    fn switches_on(&self, cfg: &Value) -> bool {
        self.vendor.enable_switches().iter().all(|sw| path(cfg, sw) == Some(&Value::Bool(true)))
    }

    /// Schalter aus – bei Frist-Geräten auch „Schreiben aus“ im Profil (ihr Aktuator bleibt dann trotzdem angelegt).
    fn disabled(&self, cfg: &Value) -> bool {
        !self.switches_on(cfg) || (self.vendor.watchdog().is_some() && !is_true(path(cfg, "controlWrite.gridSetpointW.enabled")))
    }

    /// Frist-Geräte: Ist ein Blick auf das Gerät fällig? Nur dort, wo DVhub schon gesteuert hat oder steuern darf. Solange DVhub
    /// den Akku führt, frischt der Regelschritt auf; nur im Not-Halt (kein Regelschritt) schaut auch dann dieser Weg.
    pub fn watch_due(&self) -> bool {
        let Some(w) = self.vendor.watchdog() else { return false };
        let cfg = self.deps.get_cfg();
        let (halted, now) = (self.halted(), self.mono());
        let s = self.s();
        if !(s.wrote || self.switches_on(&cfg)) || (s.owned && !halted) {
            return false;
        }
        let every = if s.armed { w.refresh_ms } else { w.poll_ms };
        s.watch_mono.is_none_or(|t| now - t >= every)
    }

    /// Das Gerät ist in den Rückfall gegangen: ab jetzt auch die Ruhe auffrischen; einmal melden.
    fn arm(&self) {
        if !std::mem::replace(&mut self.s().armed, true) {
            let name = self.name();
            let text = format!(
                "{name}: Der Wechselrichter ist nach Ablauf seiner Frist stehen geblieben. DVhub holt ihn mit „Auto“ zurück und frischt ab jetzt auf."
            );
            self.deps.warning(&format!("battery_actuator_{name}_watchdog"), Some(&text));
            self.push_log("battery_actuator_watchdog_lapsed", obj([("actuator", name.into()), ("text", text.into())]), Lv::Warn);
        }
    }

    /// Blick auf ein Frist-Gerät ohne Regelschritt (Aufrufer hält `op`): Rückfall beenden, und wenn das Gerät schon einmal
    /// zurückgefallen ist, die Ruhe auffrischen. Fremde Betriebsarten bleiben unberührt. Im Not-Halt gehen die Writes als
    /// Rücknahme durch das Tor: DVhub schreibt dann nur „Auto“, weil das Gerät sonst stehen bliebe.
    async fn watch_locked(&self) {
        if !self.watch_due() {
            return;
        }
        self.s().watch_mono = Some(self.mono());
        let dev = match self.vendor.read_device(&self.io).await {
            Ok(d) => d,
            Err(e) => return self.fail("watch", "battery_actuator_read_error", &e),
        };
        self.s().dev = dev.clone();
        let lapsed = self.vendor.lapsed(&dev);
        if lapsed {
            self.arm();
        }
        let (owned, armed) = {
            let s = self.s();
            (s.owned, s.armed)
        };
        if owned {
            // Nur im Not-Halt: Die Rücknahme war nicht angekommen und das Gerät ist inzwischen zurückgefallen.
            if lapsed {
                self.do_release("watchdog_lapsed").await;
            }
            return;
        }
        if !lapsed && !(armed && self.vendor.classify(&dev, false) == Class::Neutral) {
            return;
        }
        let halted = self.halted();
        self.io.restoring.store(halted, Ordering::SeqCst);
        self.io.keepalive.store(!lapsed, Ordering::SeqCst);
        let r = self.vendor.write_idle(&self.io).await;
        self.io.restoring.store(false, Ordering::SeqCst);
        self.io.keepalive.store(false, Ordering::SeqCst);
        match r {
            Ok(()) => {
                self.count_write();
                let mut s = self.s();
                s.watch_mono = Some(self.mono());
                s.error = None;
            }
            Err(e) => self.fail("watch", "battery_actuator_write_error", &e),
        }
    }

    /// Wie [`Self::watch_locked`], für den Takt im Not-Halt.
    pub async fn halt_watch(&self) {
        let _g = self.op.lock().await;
        self.watch_locked().await;
    }

    async fn step(&self, reason: &str) -> Value {
        let cfg = self.deps.get_cfg();
        let opts = self.opts();
        if self.halted() {
            return obj([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
        }
        self.s().last_step_mono = Some(self.mono());
        let decision = self.decide(&cfg, &opts).await;
        {
            let mut d = decision.as_object().cloned().unwrap_or_default();
            d.insert("at".into(), num(self.now()));
            d.insert("trigger".into(), reason.into());
            self.s().decision = Value::Object(d);
        }
        if get(&decision, "mode").and_then(Value::as_str) == Some("self") {
            if !self.s().owned {
                return obj([("ok", true.into()), ("idle", true.into())]);
            }
            let r = self.do_release(get(&decision, "reason").and_then(Value::as_str).unwrap_or_default()).await;
            return if is_true(get(&r, "ok")) {
                obj([("ok", true.into()), ("released", true.into())])
            } else {
                obj([("ok", false.into()), ("error", get(&r, "error").cloned().unwrap_or(Value::Null))])
            };
        }
        let cmd = obj([
            ("command", get(&decision, "command").cloned().unwrap_or(Value::Null)),
            ("powerW", get(&decision, "powerW").cloned().unwrap_or(Value::Null)),
            ("setpointW", get(&decision, "setpointW").cloned().unwrap_or(Value::Null)),
        ]);
        let recheck = js_num(get(&opts, "deviceRecheckMs"));
        let entering = match self.enter_if_needed(recheck).await {
            Ok(entering) => entering,
            Err(out) => return out,
        };
        let step_w = js_num(get(&opts, "stepW"));
        // Frist-Geräte: fest, keine Einstellung darf das Auffrischen abschalten.
        let ka_ms = self.vendor.watchdog().map_or_else(|| js_num(get(&opts, "keepaliveMs")), |w| w.refresh_ms);
        let (last_cmd, last_write) = {
            let s = self.s();
            (s.last_cmd.clone(), s.last_write_mono)
        };
        let keepalive_due = ka_ms > 0.0 && last_write.is_some_and(|w| self.mono() - w >= ka_ms);
        let same = same_cmd(Some(&cmd), last_cmd.as_ref(), step_w);
        let always = self.vendor.always_apply();
        if !always && !entering && same && !keepalive_due {
            return obj([("ok", true.into()), ("unchanged", true.into())]);
        }
        // Unveränderter Befehl = Lebenszeichen (eigene Klasse am Tor, kein Protokolleintrag je Takt).
        let keepalive = !entering && same && (always || keepalive_due);
        let send_cmd = if keepalive && !always { last_cmd.clone().unwrap_or(Value::Null) } else { cmd.clone() };
        if !keepalive {
            {
                let mut s = self.s();
                s.recent.retain(|c| *c != send_cmd);
                s.recent.push(send_cmd.clone());
                let n = s.recent.len();
                if n > 3 {
                    s.recent.drain(..n - 3);
                }
            }
            self.save();
        }
        self.io.keepalive.store(keepalive, Ordering::SeqCst);
        self.io.applied.store(0, Ordering::SeqCst);
        let (saved, bounds) = {
            let s = self.s();
            (s.saved.clone(), s.bounds)
        };
        let r = self.vendor.apply(&self.io, &send_cmd, ApplyCtx { entering, keepalive, bounds, saved: &saved, opts: &opts }).await;
        self.io.keepalive.store(false, Ordering::SeqCst);
        match r {
            Ok(back) => self.write_applied(back, &send_cmd, keepalive, entering, &decision),
            Err(e) => self.write_failed(e, entering, &saved, &cmd).await,
        }
    }

    /// Schreibweg erfolgreich: Zähler, Zustand und Protokoll nachführen.
    fn write_applied(&self, back: Option<Value>, send_cmd: &Value, keepalive: bool, entering: bool, decision: &Value) -> Value {
        let name = self.name();
        self.count_write();
        {
            let m = self.mono();
            let mut s = self.s();
            s.last_cmd = Some(send_cmd.clone());
            s.last_write_mono = Some(m);
            s.error = None;
            if let Some(b) = back {
                s.dev = b;
            }
        }
        if !keepalive {
            self.push_log(
                "battery_actuator_write",
                obj([
                    ("actuator", name.into()),
                    ("command", get(send_cmd, "command").cloned().unwrap_or(Value::Null)),
                    ("powerW", get(send_cmd, "powerW").cloned().unwrap_or(Value::Null)),
                    ("setpointW", get(send_cmd, "setpointW").cloned().unwrap_or(Value::Null)),
                    ("entering", entering.into()),
                    ("reason", get(decision, "reason").cloned().unwrap_or(Value::Null)),
                ]),
                // Node ruft `pushLog(event, data)` mit zwei Argumenten (battery-actuators.js:462).
                Lv::Omit,
            );
        }
        obj([("ok", true.into())])
    }

    /// Schreibweg gescheitert: Zustand zurücksetzen, bei halber Übernahme zurücknehmen, Fehler melden.
    async fn write_failed(&self, e: JsError, entering: bool, saved: &Value, cmd: &Value) -> Value {
        {
            let mut s = self.s();
            s.error = Some(e.message.clone());
            s.last_cmd = None;
            s.last_check_mono = None;
        }
        if e.code_is("emergency_stop_active") {
            return obj([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
        }
        // Nur wenn das Gerät schon einen Write der Übernahme angenommen hat, gibt es etwas zurückzunehmen.
        if entering && self.io.applied.load(Ordering::SeqCst) > 0 {
            self.io.restoring.store(true, Ordering::SeqCst);
            let rb = self.vendor.rollback_entry(&self.io, saved).await;
            self.io.restoring.store(false, Ordering::SeqCst);
            match rb {
                Ok(true) => {
                    {
                        let mut s = self.s();
                        s.owned = false;
                        s.saved = Value::Null;
                        s.last_cmd = None;
                        s.recent.clear();
                        s.dev = Value::Null;
                    }
                    self.save();
                }
                Ok(false) => {}
                Err(re) => {
                    self.log_err(
                        format!("rollback:{}", re.message),
                        "battery_actuator_write_error",
                        obj([("command", "entry_rollback".into()), ("error", re.message.clone().into())]),
                    );
                }
            }
        }
        self.log_err(
            format!("write:{}", e.message),
            "battery_actuator_write_error",
            obj([
                ("command", get(cmd, "command").cloned().unwrap_or(Value::Null)),
                ("powerW", get(cmd, "powerW").cloned().unwrap_or(Value::Null)),
                ("error", e.message.clone().into()),
            ]),
        );
        obj([("ok", false.into()), ("error", e.message.into())])
    }

    /// `checkDevice` des Herstellers. `Err(out)`: `step` endet mit diesem Ergebnis (`deferred` = Gerät nicht unterstützt).
    async fn check_supported(&self) -> Result<(), Value> {
        let name = self.name();
        let warning = format!("battery_actuator_{name}_not_supported");
        let chk = match self.vendor.check_device(&self.io).await {
            Err(e) => {
                self.fail("check", "battery_actuator_read_error", &e);
                return Err(self.read_error(&e));
            }
            Ok(None) => return Ok(()),
            Ok(Some(c)) => c,
        };
        let text = get(&chk, "text").and_then(Value::as_str);
        if crate::js::js_truthy(get(&chk, "ok")) {
            self.deps.warning(&warning, None);
            // Was das Gerät über sich sagt (GoodWe: 47505), einmal ins Protokoll.
            if let Some(t) = text
                && self.s().checked.replace(t.to_string()).as_deref() != Some(t)
            {
                self.push_log("battery_actuator_device", obj([("actuator", name.into()), ("text", t.into())]), Lv::Omit);
            }
            return Ok(());
        }
        let code =
            get(&chk, "error").filter(|v| crate::js::js_truthy(Some(v))).map_or("device_not_supported".into(), |v| to_js_string(Some(v)));
        let err = format!("{name}_{code}");
        self.s().error = Some(err.clone());
        self.s().checked = None;
        if self.vendor.watchdog().is_some() {
            self.deps.warning(&warning, text);
        }
        self.log_err(
            format!("check:{err}"),
            "battery_actuator_device_not_supported",
            obj([("text", get(&chk, "text").cloned().unwrap_or(Value::Null))]),
        );
        Err(obj([("ok", false.into()), ("deferred", true.into()), ("error", err.into())]))
    }

    /// Besitz prüfen und bei Bedarf übernehmen (Gerät lesen, Fremdsteuerung erkennen, Kundenwerte sichern).
    /// `Ok(entering)`: weiter mit dem Schreiben; `Err(out)`: `step` endet mit diesem Ergebnis.
    async fn enter_if_needed(&self, recheck: f64) -> Result<bool, Value> {
        let mut entering = false;
        let name = self.name();
        let (owned, last_check) = {
            let s = self.s();
            (s.owned, s.last_check_mono)
        };
        if !owned || last_check.is_none_or(|c| self.mono() - c >= recheck) {
            let mut dev = match self.vendor.read_device(&self.io).await {
                Ok(d) => d,
                Err(e) => {
                    self.fail("read", "battery_actuator_read_error", &e);
                    return Err(self.read_error(&e));
                }
            };
            {
                let m = self.mono();
                let mut s = self.s();
                s.dev = dev.clone();
                s.last_check_mono = Some(m);
            }
            // Rückfall nach Fristablauf (auch von DVhub selbst ausgelöst) ist keine fremde Steuerung: erst „Auto“, dann übernehmen.
            if !owned && self.vendor.lapsed(&dev) {
                self.arm();
                let r: JsResult<Value> = async {
                    self.vendor.write_idle(&self.io).await?;
                    self.count_write();
                    self.vendor.read_device(&self.io).await
                }
                .await;
                dev = match r {
                    Ok(d) => d,
                    Err(e) => {
                        self.fail("watch", "battery_actuator_write_error", &e);
                        return Err(obj([("ok", false.into()), ("error", e.message.into())]));
                    }
                };
                self.s().dev = dev.clone();
            }
            let cls = self.vendor.classify(&dev, owned);
            if owned && cls != Class::Ours {
                let r: JsResult<()> = async {
                    self.drop_ownership(&dev, cls, "device_left").await?;
                    if cls == Class::Neutral {
                        dev = self.vendor.read_device(&self.io).await?;
                        self.s().dev = dev.clone();
                    }
                    Ok(())
                }
                .await;
                if let Err(e) = r {
                    self.fail("cleanup", "battery_actuator_write_error", &e);
                    return Err(obj([("ok", false.into()), ("error", e.message.into())]));
                }
                if cls == Class::Foreign {
                    let err = format!("{name}_foreign_control");
                    self.s().error = Some(err.clone());
                    return Err(obj([("ok", false.into()), ("deferred", true.into()), ("error", err.into())]));
                }
            }
            // Frist-Geräte: Der Rückfall-Wert kann sich ändern, während DVhub steuert.
            if self.s().owned && self.vendor.watchdog().is_some() {
                let chk = self.check_supported().await;
                match chk {
                    Ok(()) => self.s().check_fails = 0,
                    Err(out) if out.get("deferred").is_some() => {
                        self.do_release("device_not_supported").await;
                        return Err(out);
                    }
                    // Nicht lesbar: Ein einzelner Fehler ändert nichts, beim dritten in Folge gibt DVhub zurück – ohne
                    // den Wert ist offen, was ein stehender Befehl später tut.
                    Err(out) => {
                        let fails = {
                            let mut s = self.s();
                            s.check_fails = s.check_fails.saturating_add(1);
                            s.check_fails
                        };
                        if fails >= CHECK_FAILS_MAX {
                            self.s().check_fails = 0;
                            self.do_release("device_unreadable").await;
                            return Err(out);
                        }
                    }
                }
            }
            if !self.s().owned {
                if cls != Class::Neutral {
                    let err = format!("{name}_foreign_control");
                    self.s().error = Some(err.clone());
                    self.log_err(
                        "foreign".into(),
                        "battery_actuator_foreign",
                        obj([
                            ("device", dev.clone()),
                            (
                                "text",
                                format!("{name}: Am Gerät steuert gerade etwas anderes den Akku (App, EMS) — DVhub übernimmt nicht.")
                                    .into(),
                            ),
                        ]),
                    );
                    return Err(obj([("ok", false.into()), ("deferred", true.into()), ("error", err.into())]));
                }
                self.check_supported().await?;
                let saved = match self.vendor.capture(&self.io, &dev).await {
                    Ok(s) => s,
                    Err(e) => {
                        self.fail("capture", "battery_actuator_read_error", &e);
                        return Err(self.read_error(&e));
                    }
                };
                {
                    let mut s = self.s();
                    s.saved = saved;
                    s.owned = true;
                    s.wrote = true;
                    s.recent.clear();
                }
                if !self.save() {
                    let err = format!("{name}_store_failed");
                    let mut s = self.s();
                    s.owned = false;
                    s.saved = Value::Null;
                    s.error = Some(err.clone());
                    drop(s);
                    self.deps.store_reverted(&|| self.store_payload());
                    return Err(obj([
                        ("ok", false.into()),
                        ("error", format!("{err}: Sicherung der Kundenwerte nicht speicherbar — keine Übernahme").into()),
                    ]));
                }
                self.s().entered_at = num(self.now());
                entering = true;
            }
        }
        Ok(entering)
    }

    /// `applySetpoint(target, value, source, { noGridCharge, releaseForFloor })`.
    pub async fn apply_setpoint(&self, target: &str, value: &Value, source: &Value, opts: &Value) -> Value {
        let _g = self.op.lock().await;
        if target != "gridSetpointW" {
            return obj([("ok", false.into()), ("error", format!("{}_target_not_supported:{target}", self.name()).into())]);
        }
        let v = js_num(Some(value));
        if !v.is_finite() {
            return obj([("ok", false.into()), ("error", "value_not_finite".into())]);
        }
        let ngc = is_true(get(opts, "noGridCharge"));
        let rff = is_true(get(opts, "releaseForFloor"));
        let (now, mono) = (self.now(), self.mono());
        let changed = {
            let mut s = self.s();
            let changed = s.target.as_ref().is_none_or(|t| t.setpoint_w != v || t.no_grid_charge != ngc || t.release_for_floor != rff);
            s.target =
                Some(Target { setpoint_w: v, source: source.clone(), at: now, mono_at: mono, no_grid_charge: ngc, release_for_floor: rff });
            changed
        };
        let ro = self.opts();
        if !changed && self.s().last_step_mono.is_some_and(|l| mono - l < js_num(get(&ro, "regulateEveryMs"))) {
            return obj([("ok", true.into()), ("refreshed", true.into())]);
        }
        self.step(if changed { "setpoint" } else { "refresh" }).await
    }

    /// `tick()`.
    pub async fn tick(&self) -> Value {
        let _g = self.op.lock().await;
        if self.halted() {
            return undef();
        }
        let o = self.opts();
        let m = self.mono();
        let disabled = self.disabled(&self.deps.get_cfg());
        let switched_off = std::mem::replace(&mut self.s().switched_on, !disabled) && disabled;
        if switched_off {
            self.clear_warnings();
        }
        let fresh = !disabled && self.s().target.as_ref().is_some_and(|t| m - t.mono_at <= js_num(get(&o, "targetMaxAgeMs")));
        if !fresh {
            let (owned, restart) = {
                let mut s = self.s();
                s.target = None;
                (s.owned, s.restored_after_restart)
            };
            if owned {
                let reason = if disabled {
                    "control_disabled"
                } else if restart {
                    "restart"
                } else {
                    "target_expired"
                };
                self.do_release(reason).await;
            }
            self.watch_locked().await;
            return undef();
        }
        // Ein Lebenszeichen darf nicht am längeren Regeltakt hängen (sonst läuft die Frist im Gerät ab).
        let ka_ms = self.vendor.watchdog().map_or_else(|| js_num(get(&o, "keepaliveMs")), |w| w.refresh_ms);
        let refresh = ka_ms > 0.0 && {
            let s = self.s();
            s.owned && s.last_write_mono.is_some_and(|l| m - l >= ka_ms)
        };
        if refresh || self.s().last_step_mono.is_none_or(|l| m - l >= js_num(get(&o, "regulateEveryMs")) - 250.0) {
            self.step("tick").await;
        }
        self.watch_locked().await;
        undef()
    }

    /// `release(reason)`.
    pub async fn release(&self, reason: &str) -> Value {
        let _g = self.op.lock().await;
        self.s().target = None;
        self.do_release(reason).await
    }

    /// Die Hinweise dieses Geräts entfernen (ausgeschaltet, anderes Profil, andere Verbindung).
    pub fn clear_warnings(&self) {
        let name = self.name();
        self.deps.warning(&format!("battery_actuator_{name}_watchdog"), None);
        self.deps.warning(&format!("battery_actuator_{name}_not_supported"), None);
    }

    /// `abandon(reason)`: ohne Write aufgeben (Verbindung gewechselt).
    pub fn abandon(&self, reason: &str) {
        self.clear_warnings();
        let name = self.name();
        let mut s = self.s();
        if s.owned {
            self.deps.push_log(
                "battery_actuator_abandoned",
                obj([
                    ("actuator", name.into()),
                    ("reason", reason.into()),
                    (
                        "text",
                        format!("{name}: Verbindung geändert, während DVhub den Akku steuerte — am alten Gerät kann DVhubs Akku-Betrieb stehen bleiben (GoodWe bleibt dann stehen, AlphaESS behält den Befehl). Bitte dort prüfen.").into(),
                    ),
                ]),
                Lv::Error,
            );
        }
        s.target = None;
        s.owned = false;
        s.saved = Value::Null;
        s.last_cmd = None;
    }

    pub fn owns(&self) -> bool {
        self.s().owned
    }

    /// `status()`.
    pub fn status(&self) -> Value {
        let s = self.s();
        let watchdog = self.vendor.watchdog().map(|_| s.armed);
        let target = s.target.as_ref().map_or(Value::Null, |t| {
            obj([
                ("setpointW", num(t.setpoint_w)),
                ("source", t.source.clone()),
                ("at", num(t.at)),
                ("noGridCharge", t.no_grid_charge.into()),
            ])
        });
        let mut out = obj([
            ("actuator", self.name().into()),
            ("owns", s.owned.into()),
            ("target", target),
            ("decision", s.decision.clone()),
            ("lastCommand", s.last_cmd.clone().unwrap_or(Value::Null)),
            ("device", s.dev.clone()),
            ("error", s.error.clone().map_or(Value::Null, Value::from)),
            ("writesToday", num(s.writes_count)),
            ("enteredAt", s.entered_at.clone()),
            ("releasedAt", s.released_at.clone()),
            ("saved", s.saved.clone()),
        ]);
        if let (Some(a), Value::Object(m)) = (watchdog, &mut out) {
            m.insert("watchdogLapsed".into(), a.into());
        }
        out
    }
}

/// Wort → int16.
pub fn word_s16(w: u16) -> f64 {
    f64::from(w as i16)
}

/// Vorgabe `REG_DEFAULTS.telemetryMaxAgeMs`.
pub const TELEMETRY_MAX_AGE_MS: f64 = 20_000.0;

/// `batteryTelemetry(state, cfg, { now, maxAgeMs })` (`battery-actuators.js:145`): Messwerte des Pollers
/// (`state.victron`, Scheibe `victron`) mit Altersgrenze je Feld (`fieldUpdatedAt`), Netzbezug über `meterImport`
/// (Scheibe `meter`); eingefrorene oder widersprüchliche Quelle (`freeze.active`, `sourceMismatch.active`) → alles
/// `null`. Ergebnis `{ gridImportW, batteryW, pvW, loadW, socPct }`.
pub fn battery_telemetry(victron: &Value, meter: &Value, cfg: &Value, now: f64, max_age_ms: f64) -> Value {
    use dvhub_control::import_limit::{MeterSample, meter_import};
    let grid_pos_import = get(cfg, "gridPositiveMeans").and_then(Value::as_str) == Some("grid_import");
    let m = meter_import(&MeterSample::from_json(Some(meter)), grid_pos_import, now, max_age_ms);
    let untrusted =
        path(victron, "freeze.active") == Some(&Value::Bool(true)) || path(victron, "sourceMismatch.active") == Some(&Value::Bool(true));
    let fresh = |field: &str| {
        let at = js_num(path(victron, &format!("fieldUpdatedAt.{field}")));
        let at = if at.is_nan() { 0.0 } else { at };
        let v = get(victron, field);
        at > 0.0
            && now - at <= max_age_ms
            && !matches!(v, None | Some(Value::Null))
            && v != Some(&Value::String(String::new()))
            && js_num(v).is_finite()
    };
    let val = |field: &str| if fresh(field) && !untrusted { num(js_num(get(victron, field))) } else { Value::Null };
    obj([
        ("gridImportW", if m.fresh() && !untrusted { m.import_w.map_or(Value::Null, num) } else { Value::Null }),
        ("batteryW", val("batteryPowerW")),
        ("pvW", val("pvPowerW")),
        ("loadW", val("selfConsumptionW")),
        ("socPct", val("soc")),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namen_und_verzeichnis() {
        assert!(valid_name("goodwe-et"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("Gross"));
        assert!(!valid_name(&"a".repeat(42)));
        // Node @84694cce meldet 12 an; dazu kommen in 1.1.1 FoxESS H1, LG ESS über HTTPS und SMA Speedwire (kein Node-Vorbild).
        assert_eq!(list_battery_actuators().len(), 15);
        assert!(["foxess-h1", "lg-ess-home-http", "sma-speedwire"].iter().all(|n| list_battery_actuators().contains(n)));
        let cfg = json!({"controlWrite": {
            "gridSetpointW": {"enabled": true, "emulate": "sofar"},
            "minSocPct": {"enabled": true, "emulate": "sungrow-ems"},
            "chargeCurrentA": {"enabled": false, "emulate": "solis"},
            "maxDischargeW": {"enabled": true, "emulate": "sofar"}}});
        assert_eq!(configured_battery_actuators(&cfg), vec!["sofar".to_string()]);
    }

    #[test]
    fn regler_einstellungen() {
        let o = resolve_regulator_options(
            Some(&json!({"batteryActuator": {"bandW": "500", "gain": 0.05, "regulateEveryMs": 100, "dispatchTimeS": 600}})),
            &json!({"maxPowerW": 30000, "dispatchTimeS": 300, "deviceRecheckMs": 30000}),
        );
        assert_eq!(o["bandW"], json!(500));
        assert_eq!(o["gain"], json!(0.7), "unter Minimum → Vorgabe");
        assert_eq!(o["regulateEveryMs"], json!(10000));
        assert_eq!(o["deviceRecheckMs"], json!(30000));
        assert_eq!(o["maxPowerW"], json!(30000));
        assert_eq!(o["dispatchTimeS"], json!(600));
    }

    #[test]
    fn einspeisesperre() {
        assert!(feed_in_blocked_now(&json!({"_lastDvFeedIn": false})));
        assert!(feed_in_blocked_now(&json!({"negativePriceActive": true})));
        assert!(!feed_in_blocked_now(&json!({"_lastDvFeedIn": true})));
    }
}
