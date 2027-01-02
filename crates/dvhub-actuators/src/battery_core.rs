//! `services/inverter/actuators/battery-core.js` @84694cce — der eine Kern aller Akku-Aktuatoren mit eigenem Regler:
//! Deye HP3/LV, SolaX G4, Growatt SPH (Treibervertrag A) und Huawei SUN2000, SolarEdge StorEdge, KOSTAL PLENTICORE
//! (Treibervertrag P, „prepare/apply“).
//!
//! Zeilentreue Übersetzung: Abhängigkeiten ([`CoreDeps`]) und Treiber ([`DriverA`]/[`DriverP`]) werden in derselben
//! Reihenfolge und Anzahl aufgerufen wie in Node, damit die 48 aufgezeichneten Sitzungen
//! (`testdata/vectors/services.inverter.actuators.battery-core.jsonl`) Wert für Wert abspielbar sind. Objekte, die
//! zwischen Kern, Treiber und Host wandern (Entscheidungen, Befehle, Gerätedaten, Sicherungen), sind [`Value`] in der
//! Form der Vorlage.
//!
//! Grundsätze (aus der Vorlage): jeder Write geht über `deps.submit` (Schreibtor am Gerät `battery-<name>`); Besitz
//! erst ab dem ersten Write und vorher gespeichert; Freigabe = zurück in den Eigenverbrauch (H-8); jeder Write wird
//! zurückgelesen; im Not-Halt kein Befehl, kein Lebenszeichen, die Freigabe genau einmal; ein nicht aufgefrischter
//! Sollwert fällt in den Eigenverbrauch zurück.

use crate::ems::{EmsCommand, EmsDecision, EmsInput, decide_ems_command};
use crate::identify::{evaluate_identify, identify_quantity};
use crate::js::{
    JsError, JsResult, fin, fin_num, get, is_obj, is_true, js_num, js_truthy, nullish, num, num_or_null, obj, path, pos, spread,
    string_or_empty, to_js_string, words_json, words_text,
};
use async_trait::async_trait;
use dvhub_drivers::point_read::{Conf, ReadCtx, awaits_sunspec, read_point_value};
use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use serde_json::{Map, Value};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

/// `BATTERY_TARGETS`.
pub const BATTERY_TARGETS: [&str; 4] = ["gridSetpointW", "chargeCurrentA", "minSocPct", "maxDischargeW"];

/// Quellen, deren positiver Sollwert nur die Last aus dem Netz holt, nie den Akku lädt.
const NO_GRID_CHARGE_SOURCES: [&str; 1] = ["eos_grid_hold"];

/// `CORE_DEFAULTS` (Vertrag A), in Node-Reihenfolge.
pub fn core_defaults() -> Value {
    serde_json::json!({
        "bandW": 300, "gain": 0.7, "minPowerW": 50, "stepW": 100, "regulateEveryMs": 10000, "powerMinIntervalMs": 10000,
        "telemetryMaxAgeMs": 20000, "targetMaxAgeMs": 120000, "deviceRecheckMs": 60000, "selfReleaseMs": 900000,
        "reentryMaxPerHour": 6, "maxPowerW": null
    })
}

/// `LOOP_DEFAULTS` (Vertrag P).
pub fn loop_defaults() -> Value {
    serde_json::json!({
        "bandW": 300, "gain": 0.7, "minPowerW": 50, "stepW": 100, "regulateEveryMs": 10000, "renewEveryMs": 30000,
        "targetMaxAgeMs": 120000, "limitsEveryMs": 300000, "identifyEveryMs": 600000, "deviceRecheckMs": 60000,
        "maxPowerW": null
    })
}

const SIGNED_OPTIONS: [&str; 1] = ["batteryPowerSign"];

/// `resolveActuatorOptions(cfg, driverDefaults)`: Treiber-Standard < Profil `controlWrite.gridSetpointW.batteryActuator`.
pub fn resolve_actuator_options(cfg: &Value, driver_defaults: &Value) -> Value {
    let o = path(cfg, "controlWrite.gridSetpointW.batteryActuator");
    let empty = Value::Object(Map::new());
    let src = if is_obj(o) { o.unwrap_or(&empty) } else { &empty };
    let base = spread(&core_defaults(), driver_defaults);
    let mut out = Map::new();
    for (k, d) in base.as_object().into_iter().flatten() {
        let v = get(src, k);
        let n = js_num(v);
        let ok_num =
            !nullish(v) && v != Some(&Value::String(String::new())) && n.is_finite() && (SIGNED_OPTIONS.contains(&k.as_str()) || n >= 0.0);
        let r = match d {
            Value::Number(_) => {
                if ok_num {
                    num(n)
                } else {
                    d.clone()
                }
            }
            Value::Null => {
                if n > 0.0 {
                    num(n)
                } else {
                    Value::Null
                }
            }
            _ => v.cloned().unwrap_or_else(|| d.clone()),
        };
        out.insert(k.clone(), r);
    }
    let g = js_num(out.get("gain"));
    out.insert("gain".into(), num(g.clamp(0.1, 1.0)));
    Value::Object(out)
}

/// `resolveLoopOptions(conf, driverDefaults)`: Grundwerte ← Treiber ← Profil (nur endliche Zahlen ≥ 0).
pub fn resolve_loop_options(conf: Option<&Value>, driver_defaults: &Value) -> Value {
    let mut out = spread(&loop_defaults(), driver_defaults).as_object().cloned().unwrap_or_default();
    let loop_keys = loop_defaults();
    let o = conf.and_then(|c| get(c, "batteryLoop")).filter(|v| is_obj(Some(v)));
    if let Some(Value::Object(o)) = o {
        for (k, raw) in o {
            if k.starts_with('_') {
                continue;
            }
            let v = js_num(Some(raw));
            if get(&loop_keys, k).is_some() || get(driver_defaults, k).is_some() {
                if raw.is_null() {
                    out.insert(k.clone(), Value::Null);
                } else if v.is_finite() && v >= 0.0 {
                    out.insert(k.clone(), num(v));
                }
            }
        }
    }
    let g = js_num(out.get("gain"));
    let g = if g.is_nan() || g == 0.0 { 0.7 } else { g };
    out.insert("gain".into(), num(g.clamp(0.1, 1.0)));
    let r = js_num(out.get("regulateEveryMs"));
    let r = if r.is_nan() || r == 0.0 { 10000.0 } else { r };
    out.insert("regulateEveryMs".into(), num(r.max(1000.0)));
    Value::Object(out)
}

/// `endpointOf(cfg)`: Endpunkt des Wechselrichters (`cfg.victron`), fehlende Felder bleiben weg.
pub fn endpoint_of(cfg: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    for k in ["host", "port", "unitId", "timeoutMs"] {
        if let Some(v) = path(cfg, &format!("victron.{k}")) {
            m.insert(k.into(), v.clone());
        }
    }
    m
}

fn tpl(v: Option<&Value>) -> String {
    if nullish(v) { String::new() } else { to_js_string(v) }
}

/// `isBlockedError(e)`: Not-Halt, Tor, Lese-Modus — nichts gesendet.
pub fn is_blocked_error(e: &JsError) -> bool {
    matches!(e.code.as_deref(), Some("gate_blocked" | "emergency_stop_active" | "DVHUB_READ_ONLY"))
        || e.name == "ReadOnlyViolation"
        || ["Lese-Modus", "blocked_nothalt", "blocked_gate"].iter().any(|p| e.message.contains(p))
}

/// Dritter Parameter von `pushLog(event, data, level)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lv {
    /// Aufruf mit zwei Argumenten.
    Omit,
    /// `level` übergeben, aber `undefined`.
    Undef,
    Warn,
    Error,
    Info,
}

impl Lv {
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Warn => Some("warn"),
            Self::Error => Some("error"),
            Self::Info => Some("info"),
            Self::Omit | Self::Undef => None,
        }
    }
}

/// Welche optionalen Abhängigkeiten der Aufrufer mitgibt (`typeof deps.x === 'function'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dep {
    Now,
    MonoNow,
    GetCfg,
    IsHalted,
    Telemetry,
    FeedInBlocked,
    ChargeBlocked,
    PushLog,
    Read,
    Submit,
    Store,
}

/// `deps` des Kerns (Vertrag aus battery-actuators.js, Host battery-actuator-host.js).
/// Netz-Schutz zum Zeitpunkt der Entscheidung (Rust-Zusatz, Node kennt ihn nicht im Aktuator).
#[derive(Clone, Copy, Debug, Default)]
pub struct GridGuard {
    /// Grid-Share-Sperre: Akku-Energie aus dem Netz darf nicht ins Netz zurück.
    pub share_locked: bool,
    /// Decke für den Netzbezug (`gridConnection.batteryCeilingW`).
    pub import_ceiling_w: Option<f64>,
}

#[async_trait]
pub trait CoreDeps: Send + Sync {
    /// Systemhinweis setzen (`Some`) oder entfernen (Rust-Zusatz).
    fn warning(&self, _id: &str, _message: Option<&str>) {}
    fn has(&self, d: Dep) -> bool;
    fn now(&self) -> f64;
    fn mono_now(&self) -> f64;
    fn get_cfg(&self) -> dvhub_core::SharedConfig;
    /// `deps.isHalted()` (Wert, wie geliefert).
    fn is_halted(&self) -> JsResult<Value>;
    /// `deps.telemetry(opts)` → `{ gridImportW, batteryW, pvW, loadW, socPct }` oder `null`.
    async fn telemetry(&self, opts: Value) -> JsResult<Value>;
    fn feed_in_blocked(&self) -> JsResult<Value>;
    fn charge_blocked(&self) -> JsResult<Value>;
    /// Netz-Schutz für Hersteller, die die Akku-Leistung selbst umrechnen (Rust-Zusatz): Grid-Share-Sperre und Netzdecke.
    fn grid_guard(&self) -> GridGuard {
        GridGuard::default()
    }
    fn push_log(&self, event: &str, data: Value, level: Lv);
    /// `deps.read(fc, address, count, unitId)` → Registerliste.
    async fn read(&self, fc: Value, address: Value, count: Value, unit_id: Value) -> JsResult<Value>;
    /// `deps.submit(op)` — der eine Schreibweg (Schreibtor).
    async fn submit(&self, op: Value) -> JsResult<Value>;
    /// LG ESS über HTTPS lesen (`what`: `batt` = Akku-Einstellungen, `system` = Firmware). Nur der Treiber `lg-ess-home-http`
    /// ruft das; Vorgabe: nicht angebunden.
    async fn lgess_read(&self, _what: &str) -> JsResult<Value> {
        Err(JsError::coded("lgess_unsupported", "LG-ESS-HTTPS ist an dieser Stelle nicht angebunden"))
    }
    fn store_load(&self) -> JsResult<Value>;
    fn store_save(&self, v: Value) -> JsResult<()>;
    /// Ein Schritt hat seinen nicht gespeicherten Stand zurückgenommen. Hat ihn der Not-Halt beim Warten unterbrochen, ist er noch
    /// vorgemerkt und läge später doch auf der Platte: `now` löst ihn ab. Vorgabe: der Speicher kennt kein Vormerken.
    fn store_reverted(&self, _now: &dyn Fn() -> Value) {}
    /// `store.persistent !== false`.
    fn store_persistent(&self) -> bool {
        true
    }
}

/// Optionale Methoden eines Vertrag-A-Treibers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AMethod {
    ReadInfo,
    Decide,
    ChangeDue,
    NoteAttempt,
    Keepalive,
    KeepaliveEveryMs,
    Verify,
    ExitOwn,
    Restore,
    Cleanup,
}

/// Treibervertrag A (Deye, SolaX, Growatt): readInfo/probe/enter/update/keepalive/exit/exitOwn/verify/restore/cleanup,
/// optional decide/changeDue/noteAttempt. `ctx` ist das Objekt, das Node übergibt.
#[async_trait]
pub trait DriverA: Send + Sync {
    fn label(&self) -> String;
    fn defaults(&self) -> Value;
    fn has(&self, m: AMethod) -> bool;
    fn persist_command(&self) -> bool {
        false
    }
    fn verify_needs_command(&self) -> bool {
        false
    }
    fn update_refreshes_watchdog(&self) -> bool {
        false
    }
    async fn read_info(&self, _io: &Io, _ctx: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn probe(&self, io: &Io, ctx: Value) -> JsResult<Value>;
    /// `enter(io, cmd, ctx)`. Der Treiber darf `cmd` ergänzen (Growatt `cmd.wrote`), wie in Node am selben Objekt.
    async fn enter(&self, io: &Io, decision: &mut Value, ctx: Value) -> JsResult<Value>;
    async fn update(&self, io: &Io, decision: &mut Value, prev: Value, ctx: Value) -> JsResult<Value>;
    async fn keepalive(&self, _io: &Io, _ctx: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    fn keepalive_every_ms(&self, _opts: &Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    /// Trägt das Ergebnis `release` (`dvhub_core::ports::actuators::RELEASE_UNCONFIRMED`/`RELEASE_NOT_APPLIED`), gilt die Rückgabe
    /// im Not-Halt als offen, auch wenn der Besitz damit endet: der Kern fragt bei der Wiederholung [`Self::halt_follow_up`].
    async fn exit(&self, io: &Io, ctx: Value) -> JsResult<Value>;
    /// Not-Halt, Wiederholung einer Rückgabe ohne Besitz (`ctx`: `saved`, `info`). Der Treiber liest nach; nur wenn das Gerät
    /// nachweislich nicht übernommen hat, darf er den Abschaltbefehl noch einmal senden. Ergebnis `{ok, release?, error?}`;
    /// `None` = nichts offen (Vorgabe). Kein eigenes Limit: gezählt wird in `dvhub-kern` `halt_retry`.
    async fn halt_follow_up(&self, _io: &Io, _ctx: Value) -> Option<Value> {
        None
    }
    async fn exit_own(&self, _io: &Io, _ctx: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn verify(&self, io: &Io, expected: Value, ctx: Value) -> JsResult<Value>;
    async fn restore(&self, _io: &Io, _pr: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn cleanup(&self, _io: &Io, _saved: Value, _cmd: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    /// `decide({ setpointW, tel, lim, opts, target, prev, info, cfg, sinceCmdMs, sinceReleaseMs, log })` — `log` ist
    /// `io.log`, hier über `io`.
    fn decide(&self, _io: &Io, _args: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    fn change_due(&self, _next: &Value, _prev: &Value, _ctx: Value) -> JsResult<Value> {
        Ok(Value::Bool(true))
    }
    fn note_attempt(&self, known: &Value, _decision: &Value) -> JsResult<Value> {
        Ok(known.clone())
    }
    /// Scheitert der **erste** Befehl nach der Übernahme nachweislich ohne Wirkung (gesperrt, Code `not_sent`), gibt der
    /// Kern den ganzen Besitz dauerhaft zurück (`owns`, `saved`, `cmd`). Vorgabe aus (Node-Verhalten: Besitz bleibt).
    fn rollback_unsent_entry(&self) -> bool {
        false
    }
    /// Steht laut gespeichertem Treiberzustand eine Rückgabe aus? Dann führt der Kern das Gerät nach dem Laden weiter (mit dieser
    /// Sicherung), auch wenn `owns` nicht (mehr) gespeichert ist. Vorgabe: nein.
    fn outstanding(&self, _driver_state: &Value) -> Option<Value> {
        None
    }
    /// Freigegeben, aber die Rückgabe ist am Gerät noch nicht bestätigt: die Sicherung, die im Not-Halt noch einmal (mit dem einen
    /// Versuch) hinausgehen soll. Vorgabe: nein.
    fn unconfirmed(&self, _driver_state: &Value) -> Option<Value> {
        None
    }
    /// Nacharbeit ohne Besitz (nur lesen): Rückgabe bestätigen. Zeigt das Gerät sie nach der Einschwingzeit nicht, liefert der
    /// Treiber die Sicherung, und der Kern nimmt den Besitz wieder auf (die gewöhnliche Freigabe wiederholt dann). Im Not-Halt nur
    /// lesen und melden. Vorgabe: nichts.
    async fn follow_up(&self, _io: &Io, _halt: bool) -> Option<Value> {
        None
    }
    /// Steht Nacharbeit aus ([`Self::follow_up`])? Vorgabe: nein.
    fn follow_up_pending(&self, _driver_state: &Value) -> bool {
        false
    }
    /// Wartet die Wiederholung einer gescheiterten Freigabe noch? Im Not-Halt fragt der Kern nicht. Vorgabe: nein.
    fn release_wait(&self, _io: &Io, _reason: &str) -> bool {
        false
    }
    /// Vor der Freigabe `verify` fragen (fremder Betrieb, Leerlauf)? Vorgabe: ja, wie Node.
    fn verify_before_release(&self) -> bool {
        true
    }
}

/// Treibervertrag P (Huawei, SolarEdge, Kostal): prepare/apply/release, optional inspect/cleanup/limits.
#[async_trait]
pub trait DriverP: Send + Sync {
    fn name(&self) -> String;
    fn defaults(&self) -> Value;
    /// `true`: Befehl „selbst regeln“ ohne Konfig-Write möglich (Band nutzbar).
    fn self_native(&self) -> bool;
    fn has_inspect(&self) -> bool {
        true
    }
    fn has_cleanup(&self) -> bool {
        true
    }
    fn has_limits(&self) -> bool {
        true
    }
    /// Schalter des Betreibers, den der Treiber zusätzlich verlangt (Rust-eigen, z. B. `sma.controlEnabled`). `false`
    /// wirkt wie ein nicht eingerichteter Netz-Sollwert: keine Übernahme, eine laufende wird im nächsten Takt
    /// zurückgegeben. Vorgabe: kein eigener Schalter.
    fn control_enabled(&self, _cfg: &Value) -> bool {
        true
    }
    /// `true`: Gerät mit langsamer Taktung (SMA: ≥ 10 s je Modbus-Transfer). `applySetpoint` merkt den Sollwert nur vor
    /// und kehrt sofort zurück; den Schritt macht der Sekundentakt des Hosts (`tick`). So hält eine Übernahme über
    /// mehrere Transfers weder die Befehlsschleife (Not-Halt, Routen mit 30-s-Frist) noch einen Aufrufer auf.
    fn deferred(&self) -> bool {
        false
    }
    /// Nur bei [`DriverP::deferred`]: Wirkt nach einem gescheiterten Schritt am Gerät nichts von DVhub? Dann nimmt der
    /// Kern den Besitz sofort zurück (sonst zeigte der Lese-Modus oder eine Pause „DVhub führt den Akku“).
    fn entry_unused(&self, _ctx: &PCtx) -> bool {
        false
    }
    /// `{ ok }` oder `{ ok: false, blocked: true, error }`.
    async fn prepare(&self, ctx: &PCtx) -> JsResult<Value>;
    /// Nur bei [`DriverP::deferred`]: Seit wie vielen ms steuert DVhub (Freigabe gesetzt)? `None` = nicht. Solange gilt
    /// für die Rückgabe wegen des Bands die Mindestdauer `minModeDwellMs` und die engere Grenze `bandExitW`.
    fn engaged_ms(&self, _ctx: &PCtx) -> Option<f64> {
        None
    }
    /// Abstand, in dem `apply` mit `renew` kommt (Rust-Zusatz: ein Treiber kann ihn an die Dauer seines Befehls binden).
    fn renew_every_ms(&self, opts: &Value) -> f64 {
        js_num(get(opts, "renewEveryMs"))
    }
    async fn apply(&self, cmd: &Value, ctx: &PCtx, prev: &Value, renew: bool) -> JsResult<()>;
    async fn release(&self, ctx: &PCtx, reason: &str, halt: bool) -> JsResult<()>;
    /// Not-Halt: Hat das Gerät die Rücknahme angenommen, ohne dass sie sich nachlesen lässt (SMA)? Dann bleibt sie offen und der
    /// Besitz bestehen: ein erneuter Druck und der erste Takt nach dem Aufheben senden sie noch einmal. Vorgabe: nein.
    fn release_unproven(&self, _ctx: &PCtx) -> bool {
        false
    }
    fn unproven_text(&self) -> &'static str {
        "Abschaltbefehl angenommen, das Gerät kann ihn aber nicht bestätigen"
    }
    /// `'ours' | 'neutral' | 'foreign'`.
    async fn inspect(&self, _ctx: &PCtx, _cmd: &Value) -> JsResult<String> {
        Ok("ours".into())
    }
    async fn cleanup(&self, _ctx: &PCtx, _state: &str) -> JsResult<()> {
        Ok(())
    }
    /// `{ maxChargeW, maxDischargeW }`.
    async fn limits(&self, _ctx: &PCtx) -> JsResult<Value> {
        Ok(Value::Null)
    }
}

/// Ein Treiber nach Vertrag A oder P.
#[derive(Clone)]
pub enum Driver {
    A(Arc<dyn DriverA>),
    P(Arc<dyn DriverP>),
}

// ---------------------------------------------------------------------------------------------------------------
// Zustand

#[derive(Debug, Clone)]
struct Target {
    /// Das Objekt wie Node (`{ setpointW, source, at, monoAt, … }`).
    obj: Map<String, Value>,
    setpoint_w: f64,
    mono_at: f64,
}

impl Target {
    fn flag(&self, k: &str) -> bool {
        is_true(self.obj.get(k))
    }
    fn value(&self) -> Value {
        Value::Object(self.obj.clone())
    }
}

struct St {
    owns: bool,
    target: Option<Target>,
    caps_max_discharge_w: Option<f64>,
    caps_min_soc_pct: Option<f64>,
    cmd: Value,
    last_known_cmd: Value,
    /// Treiberzustand (`Io::driver_state`), dauerhaft unter `driverState`; nur gesetzt, wenn ein Treiber ihn nutzt.
    driver_state: Value,
    cmd_mono_at: Option<f64>,
    info: Value,
    saved: Value,
    pending_restore: Value,
    last_step_mono: Option<f64>,
    last_verify_mono: Option<f64>,
    last_keepalive_mono: Option<f64>,
    released_mono_at: Option<f64>,
    band_since_mono: Option<f64>,
    reentries: Vec<f64>,
    blocked: Value,
    error: Value,
    last_decision: Value,
    writes_day: Option<String>,
    writes_counts: Map<String, Value>,
    write_count: u64,
    readbacks: u64,
    seq: u64,
    budget_day: Value,
    budget_n: f64,
    last_regulate_at: f64,
    last_renew_at: f64,
    limits: Value,
    limits_at: f64,
    identified: Option<bool>,
    identified_at: f64,
    checked_at: f64,
    halt_done: bool,
    blocked_reason: Value,
    /// Kennung des zuletzt protokollierten Grundes, bis zur nächsten Übernahme ([`BatteryCore::log_blocked`]).
    blocked_logged: Option<String>,
    telemetry: Value,
    updated_at: Value,
    endpoint_key: Option<String>,
    halt_release_tried: bool,
    /// Sicherung der im Not-Halt gesendeten Rückgabe, für [`DriverA::halt_follow_up`].
    halt_saved: Value,
    restoring: bool,
    /// Vertrag P: Sperre bis Schalter aus und ein (`PCtx::lock_out`), gespeichert.
    lockout: Value,
    /// Vertrag P: Merker des Treibers über eine Rückgabe hinweg (`PCtx::kept`), gespeichert.
    kept: Value,
    /// Vertrag P: gelesene Geräteangaben für die Anzeige.
    device_info: Value,
    /// Nur `deferred`: zuletzt bestätigte Worte je Register, Zeitpunkt der letzten Änderung am Gerät (Wanduhr ms) und
    /// das letzte zusammenpassende Messpaar.
    sent_words: std::collections::BTreeMap<u32, Vec<u16>>,
    changed_at: Option<f64>,
    pair: Option<Pair>,
    /// Nur `deferred`: monotoner Zeitpunkt der letzten gescheiterten Rückgabe.
    give_back_failed_at: Option<f64>,
    /// Nur `deferred`: Sperren (Einspeisung, Laden) im letzten Takt; eine neue wirkt sofort.
    blocked_flags: (bool, bool),
}

/// Netz (+ = Bezug) und Akku (+ = Laden), beide nach der letzten Änderung am Gerät gemessen; `at` = ältere Messung.
#[derive(Clone, Copy)]
struct Pair {
    grid_w: f64,
    battery_w: f64,
    at: f64,
}

impl St {
    fn new(pa: bool) -> Self {
        Self {
            owns: false,
            target: None,
            caps_max_discharge_w: None,
            caps_min_soc_pct: None,
            cmd: Value::Null,
            last_known_cmd: Value::Null,
            driver_state: Value::Null,
            cmd_mono_at: None,
            info: Value::Null,
            saved: if pa { Value::Object(Map::new()) } else { Value::Null },
            pending_restore: Value::Null,
            last_step_mono: None,
            last_verify_mono: None,
            last_keepalive_mono: None,
            released_mono_at: None,
            band_since_mono: None,
            reentries: Vec::new(),
            blocked: Value::Null,
            error: Value::Null,
            last_decision: Value::Null,
            writes_day: None,
            writes_counts: Map::new(),
            write_count: 0,
            readbacks: 0,
            seq: 0,
            budget_day: Value::Null,
            budget_n: 0.0,
            last_regulate_at: f64::NEG_INFINITY,
            last_renew_at: f64::NEG_INFINITY,
            limits: Value::Null,
            limits_at: f64::NEG_INFINITY,
            identified: None,
            identified_at: f64::NEG_INFINITY,
            checked_at: f64::NEG_INFINITY,
            halt_done: false,
            blocked_reason: Value::Null,
            blocked_logged: None,
            telemetry: Value::Null,
            updated_at: Value::Null,
            endpoint_key: None,
            halt_release_tried: false,
            halt_saved: Value::Null,
            restoring: false,
            lockout: Value::Null,
            kept: Value::Null,
            device_info: Value::Null,
            sent_words: std::collections::BTreeMap::new(),
            changed_at: None,
            pair: None,
            blocked_flags: (false, false),
            give_back_failed_at: None,
        }
    }
    fn saved_map(&mut self) -> &mut Map<String, Value> {
        if !self.saved.is_object() {
            self.saved = Value::Object(Map::new());
        }
        match &mut self.saved {
            Value::Object(m) => m,
            _ => unreachable!("eben gesetzt"),
        }
    }
}

/// Der gemeinsame Kern (eine Instanz je Aktuator).
pub struct Inner {
    name: String,
    deps: Arc<dyn CoreDeps>,
    driver: Driver,
    st: Mutex<St>,
    op: tokio::sync::Mutex<()>,
}

/// Ein Akku-Aktuator aus Kern + Hersteller-Treiber (`createBatteryActuator`).
#[derive(Clone)]
pub struct BatteryCore {
    c: Arc<Inner>,
}

/// Ergebnis-Objekte wie Node.
fn res(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    obj(pairs)
}
fn ok_idle() -> Value {
    res([("ok", true.into()), ("idle", true.into())])
}
fn err_text(e: &JsError) -> String {
    // `e?.message || String(e)`
    if e.message.is_empty() { e.name.clone() } else { e.message.clone() }
}

// ---------------------------------------------------------------------------------------------------------------
// io (Vertrag A) und ctx (Vertrag P)

/// Nachfrist beim Rücklesen: Manche Geräte zeigen einen angenommenen Wert erst kurz danach. Weicht er ab, liest DVhub nach
/// diesen Abständen erneut.
pub const READBACK_AGAIN_MS: [u64; 3] = [200, 400, 900];

static NODE_PARITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Nur für den Abgleich mit den Node-Aufzeichnungen: ohne Nachfrist beim Rücklesen und ohne das vom Regeltakt
/// unabhängige Lebenszeichen (beides kennt Node nicht, die Aufzeichnungen enthalten die Aufrufe dazu nicht).
#[doc(hidden)]
pub fn node_parity() {
    NODE_PARITY.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn parity() -> bool {
    NODE_PARITY.load(std::sync::atomic::Ordering::SeqCst)
}

/// Rücklesen mit Nachfrist. `stop` (Not-Halt während eines Writes, der keine Rücknahme ist) beendet das Warten sofort: Die
/// Rücknahme wartet auf diesen Schritt.
pub(crate) async fn readback<F, Fut>(mut read: F, ok: impl Fn(&[u16]) -> bool, stop: impl Fn() -> bool) -> JsResult<Vec<u16>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = JsResult<Vec<u16>>>,
{
    let mut back = read().await?;
    for ms in READBACK_AGAIN_MS {
        if ok(&back) || parity() {
            break;
        }
        for _ in 0..ms / 100 {
            if stop() {
                return Err(JsError::coded("emergency_stop_active", "emergency_stop_active"));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        back = read().await?;
    }
    Ok(back)
}

/// Ein Write über `io.write(point, { fc, address, words, value, kind, action, source, readback })`.
#[derive(Debug, Clone, Default)]
pub struct IoWrite {
    /// `undefined` → 16.
    pub fc: Option<u8>,
    pub address: u32,
    pub words: Vec<u16>,
    pub value: Option<f64>,
    /// `undefined` → `'write'`.
    pub kind: Option<String>,
    /// `undefined` → `'command'`.
    pub action: Option<String>,
    pub source: Option<String>,
    pub readback: Option<bool>,
}

/// `io` für Vertrag-A-Treiber.
#[derive(Clone)]
pub struct Io {
    c: Arc<Inner>,
}

impl Io {
    pub fn name(&self) -> &str {
        &self.c.name
    }
    pub fn now(&self) -> f64 {
        self.c.now()
    }
    pub fn mono_now(&self) -> f64 {
        self.c.mono()
    }
    pub fn cfg(&self) -> dvhub_core::SharedConfig {
        self.c.get_cfg()
    }
    pub fn persistent(&self) -> bool {
        self.c.deps.has(Dep::Store) && self.c.deps.store_persistent()
    }
    /// `io.read(fc, address, count = 1)`.
    pub async fn read(&self, fc: u8, address: u32, count: u32) -> JsResult<Vec<u16>> {
        let a = address;
        self.c
            .read_words(Value::from(fc), Value::from(address), Value::from(count), || {
                JsError::new(format!("Register {a}: unvollständige Antwort"))
            })
            .await
    }
    /// `io.write(point, w)`: über das Tor, Rücknahme-Writes zurückgelesen.
    pub async fn write(&self, point: &str, w: IoWrite) -> JsResult<Value> {
        let fc = w.fc.unwrap_or(16);
        let kind = w.kind.clone().unwrap_or_else(|| "write".into());
        let action = w.action.clone().unwrap_or_else(|| "command".into());
        let r = self.c.send_write(point, fc, w.address, &w.words, w.value, Some(&kind), &action, w.source.as_deref()).await?;
        let check = w.readback.unwrap_or(kind == "neutralize" || kind == "restore");
        if check {
            let same = |back: &[u16]| w.words.iter().enumerate().all(|(i, x)| back.get(i) == Some(x));
            let undo = kind == "neutralize" || kind == "restore";
            let back = readback(|| self.read(3, w.address, w.words.len() as u32), same, || !undo && self.c.halted()).await?;
            if !same(&back) {
                let n = w.words.len().min(back.len());
                return Err(JsError::coded(
                    "readback_mismatch",
                    format!(
                        "{}: {point} @{} geschrieben {}, gelesen {}",
                        self.c.name,
                        w.address,
                        words_text(&w.words),
                        words_text(&back[..n])
                    ),
                ));
            }
        }
        Ok(r)
    }
    /// LG ESS: die drei Akku-Einstellungen (`backupMode`, `backupSoc`, `autoCharge`) über das Schreibtor setzen, wie
    /// `io.write` für Modbus: ein Befehl, kein Rücklesen hier. `device` = gebundenes Gerät (`{endpoint, cert}`), `restore` = Rücknahme der Sicherung, `quick` = kurze Fristen (Beenden).
    pub async fn lgess_set(&self, point: &str, settings: Value, device: Value, restore: bool, quick: bool) -> JsResult<Value> {
        self.c.send_lgess(point, settings, device, restore, quick).await
    }
    /// Netz-Schutz zum Zeitpunkt der Entscheidung.
    pub fn grid_guard(&self) -> GridGuard {
        self.c.deps.grid_guard()
    }
    /// Gespeicherte Sicherung des Kerns (`saved`), `Null` ohne Besitz.
    pub fn saved(&self) -> Value {
        self.c.s().saved.clone()
    }
    /// Treiberzustand (dauerhaft, `driverState`); `Null`, wenn keiner gesetzt ist.
    pub fn driver_state(&self) -> Value {
        self.c.s().driver_state.clone()
    }
    /// Treiberzustand setzen und sofort speichern; `false` = nicht gespeichert (dann darf der Treiber nichts senden).
    pub fn set_driver_state(&self, v: Value) -> bool {
        let before = std::mem::replace(&mut self.c.s().driver_state, v);
        let ok = self.c.persist();
        if !ok {
            // Speicher und Ablage gleich halten: was nicht gespeichert ist, gilt nicht.
            self.c.s().driver_state = before;
            self.c.deps.store_reverted(&|| self.c.store_payload());
        }
        ok
    }
    /// LG ESS über HTTPS lesen (`batt`, `system`).
    pub async fn lgess_read(&self, what: &str) -> JsResult<Value> {
        self.c.deps.lgess_read(what).await
    }
    /// `io.log(event, data, level)` → `pushLog(event, { actuator: name, ...data }, level)`.
    pub fn log(&self, event: &str, data: Value, level: Lv) {
        self.c.io_log(event, data, level);
    }
    pub fn last_command(&self) -> Value {
        self.c.s().cmd.clone()
    }
    pub fn last_known_command(&self) -> Value {
        let s = self.c.s();
        if s.owns { s.last_known_cmd.clone() } else { Value::Null }
    }
}

/// Spezifikation eines Vertrag-P-Writes (`ctx.write(spec)`).
pub struct WriteSpec {
    pub point: String,
    pub address: u32,
    pub words: Vec<u16>,
    pub value: Option<f64>,
    pub verify: Option<Box<dyn Fn(&[u16]) -> bool + Send + Sync>>,
    pub keepalive: bool,
    pub fc: Option<u8>,
    /// `true`: nicht zurücklesen (Register nur schreibbar und ohne lesbaren Spiegel, SMA „WO“). Den Nachweis ersetzt
    /// der Treiber selbst (SMA: Bestätigung des Betreibers und Plausibilität der gemessenen Leistung).
    pub no_readback: bool,
}

impl WriteSpec {
    pub fn new(point: &str, address: u32, words: Vec<u16>) -> Self {
        Self { point: point.into(), address, words, value: None, verify: None, keepalive: false, fc: None, no_readback: false }
    }
    /// Ohne Rücklesen schreiben (siehe [`WriteSpec::no_readback`]).
    pub fn no_readback(mut self) -> Self {
        self.no_readback = true;
        self
    }
    pub fn value(mut self, v: f64) -> Self {
        self.value = Some(v);
        self
    }
    pub fn verify(mut self, f: impl Fn(&[u16]) -> bool + Send + Sync + 'static) -> Self {
        self.verify = Some(Box::new(f));
        self
    }
    pub fn keepalive(mut self) -> Self {
        self.keepalive = true;
        self
    }
    pub fn fc(mut self, fc: u8) -> Self {
        self.fc = Some(fc);
        self
    }
}

/// `ctx` für Vertrag-P-Treiber (`ctxOf(cfg, opts)`).
pub struct PCtx {
    c: Arc<Inner>,
    pub cfg: dvhub_core::SharedConfig,
    pub opts: Value,
}

impl PCtx {
    pub fn name(&self) -> &str {
        &self.c.name
    }
    pub fn now(&self) -> f64 {
        self.c.now()
    }
    /// Option als Zahl (`opts[k]`, `undefined` → NaN).
    pub fn opt(&self, k: &str) -> f64 {
        js_num(get(&self.opts, k))
    }
    /// `ctx.read(address, count, fc = 3)`.
    pub async fn read(&self, address: u32, count: u32, fc: u8) -> JsResult<Vec<u16>> {
        self.c.read_regs(f64::from(address), f64::from(count), f64::from(fc)).await
    }
    /// `ctx.write(spec)`: über das Tor, jeder Write zurückgelesen.
    pub async fn write(&self, spec: WriteSpec) -> JsResult<Vec<u16>> {
        if !self.c.p().is_some_and(|d| d.deferred()) {
            return self.c.write_reg(spec).await;
        }
        // Ab wann wirkt am Gerät etwas Neues? Netz und Akku passen erst wieder zusammen, wenn beide danach gemessen
        // sind. Derselbe Wert noch einmal ändert nichts; bei einem Fehler ist offen, was gilt.
        let (address, words) = (spec.address, spec.words.clone());
        let r = self.c.write_reg(spec).await;
        let now = self.c.now();
        let mut s = self.c.s();
        let same = r.is_ok() && s.sent_words.get(&address) == Some(&words);
        if r.is_ok() {
            s.sent_words.insert(address, words);
        } else {
            s.sent_words.remove(&address);
        }
        if !same {
            s.changed_at = Some(now);
        }
        r
    }
    /// Der Befehl, den der Kern in diesem Schritt geplant hat (`charge`, `discharge`, `stop`), leer bei „selbst“.
    pub fn planned(&self) -> String {
        get(&self.c.s().last_decision, "command").and_then(Value::as_str).unwrap_or("").to_string()
    }
    /// Eine Rückgabe kam nicht an (`true`) bzw. kam an: Der Takt versucht es erst nach `renewEveryMs` wieder.
    pub fn note_give_back(&self, failed: bool) {
        let m = self.c.mono();
        self.c.s().give_back_failed_at = failed.then_some(m);
    }
    pub fn saved_get(&self, k: &str) -> Option<Value> {
        self.c.s().saved.get(k).cloned()
    }
    pub fn saved_set(&self, k: &str, v: Value) {
        self.c.s().saved_map().insert(k.into(), v);
    }
    pub fn saved_remove(&self, k: &str) {
        self.c.s().saved_map().shift_remove(k);
    }
    /// `ctx.persist()`.
    pub fn persist(&self) -> bool {
        self.c.persist()
    }
    pub fn config_writes_left(&self, budget: f64) -> f64 {
        self.c.config_writes_left(budget)
    }
    pub fn count_config_write(&self) {
        self.c.count_config_write();
    }
    /// Absicht vor dem Write festhalten: Merker setzen und speichern, sonst kein Write.
    pub fn intend(&self, key: &str) -> JsResult<()> {
        self.c.s().saved_map().insert(key.into(), Value::Bool(true));
        if !self.c.persist() {
            return Err(JsError::coded("store_failed", format!("{}_store_failed: Sicherung nicht speicherbar — kein Write", self.c.name)));
        }
        Ok(())
    }
    /// `ctx.log` = `noteP`.
    pub fn log(&self, event: &str, data: Value, level: Lv) {
        self.c.note_p(event, data, level);
    }
    /// Not-Halt jetzt (nicht der Stand bei Beginn des Schritts).
    pub fn halted(&self) -> bool {
        self.c.halted()
    }
    /// Läuft gerade eine Rücknahme (`release`/`cleanup`)?
    pub fn restoring(&self) -> bool {
        self.c.s().restoring
    }
    /// Die Config jetzt (für Schalter, die zwischen zwei langsamen Transfers umgelegt werden können).
    pub fn live_cfg(&self) -> dvhub_core::SharedConfig {
        self.c.get_cfg()
    }
    /// Messwerte dieses Schritts (`{ gridW, batteryW, batteryAt, pvW, loadW, socPct, at }`, `null` ohne Messung).
    pub fn telemetry(&self) -> Value {
        self.c.s().telemetry.clone()
    }
    /// Gelesene Geräteangaben für die Anzeige (`status().device`), bleiben über eine Rückgabe hinweg stehen.
    pub fn set_device_info(&self, v: Value) {
        self.c.s().device_info = v;
    }
    /// Sperre bis der Betreiber den Schalter aus- und wieder einschaltet (`status().lockout`); gespeichert, gilt also
    /// auch nach einem Neustart. Solange sie steht, übernimmt DVhub nicht und eine laufende Übernahme wird zurückgegeben.
    pub fn lock_out(&self, reason: &str) -> bool {
        let at = self.c.now();
        self.c.s().lockout = obj([("reason", reason.into()), ("at", num(at))]);
        self.c.persist()
    }
    /// Steht eine Sperre ([`PCtx::lock_out`])? Dann ihr Grund.
    pub fn locked(&self) -> Option<String> {
        self.c.lockout_reason()
    }
    /// Merker des Treibers, die eine Rückgabe und einen Neustart überdauern (z. B. eine Pause nach „folgt nicht“). Sie
    /// enden, wenn der Betreiber den Schalter ausschaltet. `Null` löscht. Gespeichert mit dem nächsten [`PCtx::persist`].
    pub fn kept(&self) -> Value {
        self.c.s().kept.clone()
    }
    pub fn set_kept(&self, v: Value) {
        self.c.s().kept = v;
    }
    /// Besitz vor dem ersten Write festhalten; nicht speicherbar → keine Übernahme.
    pub fn claim(&self) -> JsResult<()> {
        {
            let mut s = self.c.s();
            if s.owns {
                return Ok(());
            }
            s.owns = true;
        }
        if !self.c.persist() {
            self.c.s().owns = false;
            self.c.deps.store_reverted(&|| self.c.store_payload());
            return Err(JsError::coded(
                "store_failed",
                format!("{}_store_failed: Sicherung nicht speicherbar — keine Übernahme", self.c.name),
            ));
        }
        Ok(())
    }
}

/// Lesequelle für `readPointValue` (Rust-Lese-Engine aus `dvhub-drivers`).
#[derive(Clone)]
struct CoreSource {
    c: Arc<Inner>,
    /// `true`: über `io.read` (Vertrag A, Einheit aus `cfg.victron`); `false`: `deps.read(fc, address, quantity, c.unitId)`.
    via_io: bool,
}

impl RegisterSource for CoreSource {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let c = Arc::clone(&self.c);
        let via_io = self.via_io;
        async move {
            if via_io {
                let a = req.address;
                c.read_words(Value::from(req.fc), Value::from(req.address), Value::from(req.quantity), || {
                    JsError::new(format!("Register {a}: unvollständige Antwort"))
                })
                .await
                .map_err(|e| e.message)
            } else {
                let r = c
                    .deps
                    .read(Value::from(req.fc), Value::from(req.address), Value::from(req.quantity), Value::from(req.unit_id))
                    .await
                    .map_err(|e| e.message)?;
                Ok(crate::js::words_of(&r))
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Kern

impl Inner {
    fn s(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn pa(&self) -> bool {
        matches!(self.driver, Driver::P(_))
    }
    fn a(&self) -> Option<&Arc<dyn DriverA>> {
        match &self.driver {
            Driver::A(d) => Some(d),
            Driver::P(_) => None,
        }
    }
    fn p(&self) -> Option<&Arc<dyn DriverP>> {
        match &self.driver {
            Driver::P(d) => Some(d),
            Driver::A(_) => None,
        }
    }
    fn driver_defaults(&self) -> Value {
        match &self.driver {
            Driver::A(d) => d.defaults(),
            Driver::P(d) => d.defaults(),
        }
    }
    fn now(&self) -> f64 {
        if self.deps.has(Dep::Now) { self.deps.now() } else { wall_ms() }
    }
    /// Monotone Uhr: Vertrag P `deps.monoNow ?? now`, Vertrag A `pickMonoNow(deps.monoNow, deps.now)`.
    fn mono(&self) -> f64 {
        if self.deps.has(Dep::MonoNow) {
            self.deps.mono_now()
        } else if self.deps.has(Dep::Now) {
            self.deps.now()
        } else if self.pa() {
            wall_ms()
        } else {
            mono_ms()
        }
    }
    fn get_cfg(&self) -> dvhub_core::SharedConfig {
        if self.deps.has(Dep::GetCfg) { self.deps.get_cfg() } else { Value::Object(Map::new()).into() }
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        if self.deps.has(Dep::PushLog) {
            self.deps.push_log(event, data, level);
        }
    }
    fn halted(&self) -> bool {
        if !self.deps.has(Dep::IsHalted) {
            // Node fragt ohne deps.isHalted (Vertrag P) die Not-Halt-Sonde des Prozesses; in Rust gibt der Host
            // isHalted immer mit (Abweichung A-P06-3).
            return false;
        }
        match self.deps.is_halted() {
            Ok(v) => is_true(Some(&v)),
            // Vertrag A: Fehler gilt als Not-Halt. Vertrag P würde werfen; auch hier sicher: Not-Halt.
            Err(_) => true,
        }
    }
    fn io(self: &Arc<Self>) -> Io {
        Io { c: Arc::clone(self) }
    }
    fn io_log(&self, event: &str, data: Value, level: Lv) {
        let mut m = Map::new();
        m.insert("actuator".into(), Value::String(self.name.clone()));
        if let Value::Object(d) = data {
            m.extend(d);
        }
        self.push_log(event, Value::Object(m), level);
    }
    fn log_prefix(&self) -> String {
        format!("battery_{}", self.name.replace('-', "_"))
    }
    fn note_p(&self, event: &str, data: Value, level: Lv) {
        self.push_log(&format!("{}_{event}", self.log_prefix()), data, level);
    }
    fn endpoint_key(&self) -> String {
        let e = endpoint_of(&self.get_cfg());
        format!("{}:{}:{}", tpl(e.get("host")), tpl(e.get("port")), tpl(e.get("unitId")))
    }
    fn day_key(&self) -> String {
        crate::js::day_key_berlin(self.now())
    }

    /// `persist()`: false = nicht gespeichert (dann übernimmt DVhub nicht).
    fn persist(&self) -> bool {
        if !self.deps.has(Dep::Store) {
            return true;
        }
        let payload = self.store_payload();
        match self.deps.store_save(payload) {
            Ok(()) => true,
            Err(e) => {
                if self.pa() {
                    self.note_p("state_write_error", obj([("error", e.message.clone().into())]), Lv::Error);
                } else {
                    self.push_log(
                        "battery_actuator_persist_error",
                        obj([("actuator", self.name.clone().into()), ("error", err_text(&e).into())]),
                        Lv::Warn,
                    );
                }
                false
            }
        }
    }

    fn store_payload(&self) -> Value {
        if self.pa() {
            let s = self.s();
            let (owns, saved, bd, bn, lo) = (s.owns, s.saved.clone(), s.budget_day.clone(), s.budget_n, s.lockout.clone());
            let kept = s.kept.clone();
            drop(s);
            let mut v = vec![
                ("actuator", Value::String(self.name.clone())),
                ("owns", owns.into()),
                ("saved", saved),
                ("budget", obj([("day", bd), ("n", num(bn))])),
                ("at", num(self.now())),
            ];
            if !lo.is_null() {
                v.push(("lockout", lo));
            }
            if !kept.is_null() {
                v.push(("kept", kept));
            }
            obj(v)
        } else {
            let pc = self.a().is_some_and(|d| d.persist_command());
            let s = self.s();
            let (owns, saved, pr) = (s.owns, s.saved.clone(), s.pending_restore.clone());
            let cmd = if owns && pc { s.cmd.clone() } else { Value::Null };
            let lk = if owns && pc { s.last_known_cmd.clone() } else { Value::Null };
            let ds = s.driver_state.clone();
            drop(s);
            let ek = self.endpoint_key();
            let mut p = obj([
                ("actuator", Value::String(self.name.clone())),
                ("owns", owns.into()),
                ("saved", saved),
                ("pendingRestore", pr),
                ("cmd", cmd),
                ("lastKnownCmd", lk),
                ("endpointKey", Value::String(ek)),
                ("at", num(self.now())),
            ]);
            // Nur wenn ein Treiber ihn nutzt: sonst bleibt die Nutzlast wie in Node.
            if !ds.is_null()
                && let Value::Object(m) = &mut p
            {
                m.insert("driverState".into(), ds);
            }
            p
        }
    }

    fn count_write(&self, point: &str) {
        let day = self.day_key();
        let mut s = self.s();
        if s.writes_day.as_deref() != Some(&day) {
            s.writes_day = Some(day);
            s.writes_counts = Map::new();
        }
        let n = js_num(s.writes_counts.get(point));
        s.writes_counts.insert(point.into(), num(if n.is_nan() { 1.0 } else { n + 1.0 }));
        s.write_count += 1;
    }

    async fn read_words(&self, fc: Value, address: Value, count: Value, incomplete: impl FnOnce() -> JsError) -> JsResult<Vec<u16>> {
        if !self.deps.has(Dep::Read) {
            return Err(JsError::new("battery_actuator_no_read"));
        }
        let unit = endpoint_of(&self.get_cfg()).get("unitId").cloned().unwrap_or_else(undef);
        let regs = self.deps.read(fc, address, count.clone(), unit).await?;
        match regs.as_array() {
            Some(a) if (a.len() as f64) >= js_num(Some(&count)) => Ok(crate::js::words_of(&regs)),
            _ => Err(incomplete()),
        }
    }

    async fn read_regs(&self, address: f64, count: f64, fc: f64) -> JsResult<Vec<u16>> {
        let a = crate::js::number_to_string(address);
        self.read_words(num(fc), num(address), num(count), || JsError::coded("read_error", format!("Lesen @{a}: unvollständige Antwort")))
            .await
    }

    /// Der eine Schreibweg beider Verträge (`sendWrite`).
    #[allow(clippy::too_many_arguments)]
    async fn send_write(
        &self,
        point: &str,
        fc: u8,
        address: u32,
        words: &[u16],
        value: Option<f64>,
        kind: Option<&str>,
        action: &str,
        source: Option<&str>,
    ) -> JsResult<Value> {
        if !self.deps.has(Dep::Submit) {
            return Err(JsError::coded("gate_blocked", "battery_actuator_no_gate"));
        }
        let ep = endpoint_of(&self.get_cfg());
        let fn_name = if fc == 6 { "mbWriteSingle" } else { "mbWriteMultiple" };
        if fc == 6 && words.len() != 1 {
            return Err(JsError::new("fc6 schreibt genau ein Register"));
        }
        let mut args = ep;
        args.insert("address".into(), Value::from(address));
        if fc == 6 {
            args.insert("value".into(), Value::from(words[0]));
        } else {
            args.insert("values".into(), words_json(words));
        }
        let seq = {
            let mut s = self.s();
            s.seq += 1;
            s.seq
        };
        let mut op = Map::new();
        op.insert("point".into(), point.into());
        op.insert("value".into(), value.map_or_else(|| words.first().map_or_else(undef, |w| Value::from(*w)), num));
        op.insert("source".into(), source.filter(|s| !s.is_empty()).unwrap_or(&self.name).into());
        op.insert("fn".into(), fn_name.into());
        op.insert("args".into(), Value::Array(vec![Value::Object(args)]));
        op.insert("kind".into(), kind.map_or_else(undef, Value::from));
        op.insert("action".into(), action.into());
        op.insert("seq".into(), Value::from(seq));
        op.insert("keepalive".into(), (action == "keepalive").into());
        op.insert("restore".into(), (action == "autoRestore").into());
        let r = self.deps.submit(Value::Object(op)).await?;
        if let Some(o) = get(&r, "outcome").and_then(Value::as_str)
            && o.starts_with("blocked")
        {
            return Err(JsError::coded("gate_blocked", format!("gate {o}")));
        }
        self.count_write(point);
        Ok(r)
    }

    /// LG ESS: ein `PUT /v1/user/setting/batt` als Absicht ans Tor (`fn: lgessSetBatt`); der Host sendet ihn über HTTPS.
    async fn send_lgess(&self, point: &str, settings: Value, device: Value, restore: bool, quick: bool) -> JsResult<Value> {
        let (kind, action) = if restore { ("neutralize", "autoRestore") } else { ("write", "command") };
        if !self.deps.has(Dep::Submit) {
            return Err(JsError::coded("gate_blocked", "battery_actuator_no_gate"));
        }
        let seq = {
            let mut s = self.s();
            s.seq += 1;
            s.seq
        };
        let mut op = Map::new();
        op.insert("point".into(), point.into());
        op.insert("value".into(), get(&settings, "backupSoc").cloned().unwrap_or(Value::Null));
        op.insert("source".into(), self.name.clone().into());
        op.insert("fn".into(), "lgessSetBatt".into());
        op.insert("args".into(), Value::Array(vec![settings]));
        op.insert("kind".into(), kind.into());
        op.insert("action".into(), action.into());
        op.insert("seq".into(), Value::from(seq));
        op.insert("keepalive".into(), (action == "keepalive").into());
        op.insert("restore".into(), restore.into());
        op.insert("x-lgessDevice".into(), device);
        op.insert("x-lgessQuick".into(), quick.into());
        let r = self.deps.submit(Value::Object(op)).await?;
        if let Some(o) = get(&r, "outcome").and_then(Value::as_str)
            && o.starts_with("blocked")
        {
            return Err(JsError::coded("gate_blocked", format!("gate {o}")));
        }
        self.count_write(point);
        Ok(r)
    }

    /// Vertrag P: ein Register (oder 32-bit-Paar) über das Tor schreiben und zurücklesen (`writeReg`).
    async fn write_reg(&self, spec: WriteSpec) -> JsResult<Vec<u16>> {
        let restoring = self.s().restoring;
        if self.halted() && !restoring {
            return Err(JsError::coded("emergency_stop_active", "emergency_stop_active"));
        }
        let cfg = self.get_cfg();
        if path(&cfg, "writeSafety.ok") == Some(&Value::Bool(false)) && !restoring {
            let r = path(&cfg, "writeSafety.reason")
                .filter(|v| js_truthy(Some(v)))
                .map_or("config_invalid".to_string(), |v| to_js_string(Some(v)));
            return Err(JsError::coded("config_unsafe", format!("config_unsafe_{r}")));
        }
        if spec.words.is_empty() || spec.words.len() > 2 {
            return Err(JsError::new(format!("{}: ungültige Wortzahl", spec.point)));
        }
        let fc = if spec.words.len() == 1 && spec.fc != Some(16) { 6 } else { 16 };
        let value = spec.value.filter(|v| v.is_finite()).unwrap_or_else(|| f64::from(spec.words[0]));
        let (kind, action) = if restoring {
            ("restore", "autoRestore")
        } else if spec.keepalive {
            ("keepalive", "keepalive")
        } else {
            ("write", "command")
        };
        if let Err(mut e) = self.send_write(&spec.point, fc, spec.address, &spec.words, Some(value), Some(kind), action, None).await {
            e.extra.entry("batteryPoint").or_insert_with(|| spec.point.clone().into());
            e.extra.entry("batteryAddress").or_insert_with(|| spec.address.into());
            e.extra.entry("batteryValue").or_insert_with(|| num(value));
            return Err(e);
        }
        if spec.no_readback {
            return Ok(spec.words.clone());
        }
        let same = |back: &[u16]| match &spec.verify {
            Some(f) => f(back),
            None => back.iter().enumerate().all(|(i, w)| spec.words.get(i) == Some(w)),
        };
        let back = readback(|| self.read_regs(f64::from(spec.address), spec.words.len() as f64, 3.0), same, || !restoring && self.halted())
            .await?;
        self.s().readbacks += 1;
        let ok = match &spec.verify {
            Some(f) => f(&back),
            None => back.iter().enumerate().all(|(i, w)| spec.words.get(i) == Some(w)),
        };
        if !ok {
            return Err(JsError::coded(
                "readback_mismatch",
                format!("{} @{}: geschrieben {}, gelesen {}", spec.point, spec.address, words_text(&spec.words), words_text(&back)),
            )
            .with("batteryPoint", spec.point.clone().into())
            .with("batteryAddress", spec.address.into())
            .with("written", words_json(&spec.words))
            .with("readback", words_json(&back)));
        }
        Ok(back)
    }

    fn config_writes_left(&self, budget: f64) -> f64 {
        let day = self.day_key();
        let mut s = self.s();
        if s.budget_day.as_str() != Some(&day) {
            s.budget_day = Value::String(day);
            s.budget_n = 0.0;
        }
        (budget - s.budget_n).max(0.0)
    }

    fn count_config_write(&self) {
        let day = self.day_key();
        {
            let mut s = self.s();
            if s.budget_day.as_str() != Some(&day) {
                s.budget_day = Value::String(day);
                s.budget_n = 0.0;
            }
            s.budget_n += 1.0;
        }
        self.persist();
    }

    /// Langsam getaktetes Gerät hat die letzte Rückgabe nicht angenommen: vor `renewEveryMs` kein neuer Versuch.
    fn give_back_waits(&self) -> bool {
        let (owns, at) = {
            let s = self.s();
            (s.owns, s.give_back_failed_at)
        };
        owns && at.is_some_and(|at| self.mono() - at < js_num(get(&self.options_of(&self.get_cfg()), "renewEveryMs")))
    }

    fn lockout_reason(&self) -> Option<String> {
        let s = self.s();
        (!s.lockout.is_null()).then(|| get(&s.lockout, "reason").and_then(Value::as_str).unwrap_or("lockout").to_string())
    }

    /// Sperre aufheben, sobald der Betreiber den Schalter des Treibers ausgeschaltet hat.
    fn clear_lockout_if_switched_off(&self) {
        // Ohne Sperre und Merker kein Config-Zugriff (die Node-Aufrufspuren der übrigen Treiber bleiben gleich).
        let (free, kept) = {
            let s = self.s();
            (s.lockout.is_null(), !s.kept.is_null())
        };
        if (free && !kept) || self.p().is_none_or(|d| d.control_enabled(&self.get_cfg())) {
            return;
        }
        {
            let mut s = self.s();
            s.lockout = Value::Null;
            s.kept = Value::Null;
        }
        self.persist();
        if !free {
            self.note_p("lockout_cleared", obj([("reason", "switched_off".into())]), Lv::Undef);
        }
    }

    fn ctx_of(self: &Arc<Self>, cfg: dvhub_core::SharedConfig, opts: Value) -> PCtx {
        PCtx { c: Arc::clone(self), cfg, opts }
    }

    /// Zusammenpassendes Messpaar für langsam getaktete Geräte: Netz und Akku liegen dort 20–30 s auseinander. Gilt nur,
    /// was beides frühestens `followReactionMs` nach der letzten Änderung am Gerät gemessen wurde; bis dahin bleibt das
    /// letzte gültige Paar, höchstens `pairMaxAgeMs` alt. Damit regelt DVhub je neuer Messung genau einmal nach, denn aus
    /// demselben Paar folgt derselbe Befehl.
    fn measured_pair(&self, t: &Value, opts: &Value) -> Option<Pair> {
        let v = |k: &str| fin_num(get(t, k));
        let now = self.now();
        let mut s = self.s();
        // Zurückgestellte Uhr: Änderung und Paar nie in der Zukunft.
        s.changed_at = s.changed_at.map(|c| c.min(now));
        let settled = s.changed_at.map(|c| c + js_num(get(opts, "followReactionMs")).max(0.0));
        if let (Some(grid_w), Some(battery_w)) = (v("gridW"), v("batteryW")) {
            let at = v("gridAt").zip(v("batteryAt")).map(|(g, b)| g.min(b));
            let ok = match (settled, at) {
                (None, _) => true,
                (Some(c), Some(at)) => at >= c,
                (Some(_), None) => false,
            };
            if ok {
                s.pair = Some(Pair { grid_w, battery_w, at: at.unwrap_or(now) });
            }
        }
        let max = js_num(get(opts, "pairMaxAgeMs"));
        s.pair.filter(|p| (0.0..=max).contains(&(now - p.at)))
    }

    /// Sperren jetzt: (Einspeisung aus dem Akku, Laden).
    fn blocked_flags(&self) -> (bool, bool) {
        (
            self.deps.has(Dep::FeedInBlocked) && matches!(self.deps.feed_in_blocked(), Ok(Value::Bool(true))),
            self.deps.has(Dep::ChargeBlocked) && matches!(self.deps.charge_blocked(), Ok(Value::Bool(true))),
        )
    }

    /// Kam seit dem letzten Takt eine Sperre dazu?
    fn newly_blocked(&self) -> bool {
        let f = self.blocked_flags();
        let old = std::mem::replace(&mut self.s().blocked_flags, f);
        (f.0 && !old.0) || (f.1 && !old.1)
    }

    /// Befohlene Akku-Leistung (+ = Laden), solange der Akku unter Befehl steht.
    fn commanded_w(&self) -> Option<f64> {
        let cmd = self.s().cmd.clone();
        let w = js_num(get(&cmd, "powerW"));
        match get(&cmd, "kind").and_then(Value::as_str)? {
            "charge" => Some(w),
            "discharge" => Some(-w),
            "self" => None,
            _ => Some(0.0),
        }
        .filter(|w| w.is_finite())
    }

    /// Zeigt ein neues zusammenpassendes Paar mehr Bezug oder Einspeisung als der Sollwert erlaubt (über `stepW`)? Dann
    /// nicht auf den Regeltakt warten; je Paar höchstens einmal.
    async fn limit_exceeded(self: &Arc<Self>, opts: &Value) -> bool {
        let Some(sp) = self.s().target.as_ref().map(|t| t.setpoint_w) else { return false };
        let Ok(t) = self.telemetry_p(&self.get_cfg(), opts).await else { return false };
        if fin_num(get(&t, "gridAt")).is_none() || fin_num(get(&t, "batteryAt")).is_none() {
            return false;
        }
        let old = self.s().pair.map(|p| p.at);
        let Some(p) = self.measured_pair(&t, opts).filter(|p| Some(p.at) != old) else { return false };
        limit_excess(sp, p.grid_w) > js_num(get(opts, "stepW"))
    }

    /// Vertrag P ist nur aktiv, solange das Profil ihn als Netz-Sollwert-Aktuator führt.
    fn loop_conf(&self) -> Option<Value> {
        let cfg = self.get_cfg();
        let c = path(&cfg, "controlWrite.gridSetpointW")?;
        if self.p().is_some_and(|d| !d.control_enabled(&cfg)) {
            return None;
        }
        (is_true(get(c, "enabled")) && get(c, "emulate").and_then(Value::as_str) == Some(self.name.as_str())).then(|| c.clone())
    }

    fn options_of(&self, cfg: &Value) -> Value {
        if self.pa() {
            let lc = self.loop_conf();
            let conf = lc.or_else(|| path(cfg, "controlWrite.gridSetpointW").cloned());
            resolve_loop_options(conf.as_ref(), &self.driver_defaults())
        } else {
            resolve_actuator_options(cfg, &self.driver_defaults())
        }
    }

    // --- Messwerte ------------------------------------------------------------------------------------------------

    async fn read_profile_telemetry(self: &Arc<Self>, cfg: &Value) -> Value {
        let src = CoreSource { c: Arc::clone(self), via_io: true };
        let rctx = ReadCtx::new();
        let val = |key: &'static str| {
            let c = path(cfg, &format!("points.{key}")).cloned();
            let src = src.clone();
            let rctx = rctx.clone();
            async move {
                let c = c?;
                if !is_true(get(&c, "enabled")) || (nullish(get(&c, "address")) && !matches!(get(&c, "combine"), Some(Value::Array(_)))) {
                    return None;
                }
                let conf = with_read_defaults(&c, true);
                match read_point_value(&conf, &src, &rctx).await {
                    Ok(v) => v.filter(|x| x.is_finite()),
                    Err(_) => None,
                }
            }
        };
        let mut grid: Option<f64> = None;
        if let Some(m) = get(cfg, "meter").filter(|m| js_truthy(Some(m))) {
            if string_or_empty(get(m, "layout")).to_lowercase() == "point" {
                let conf = with_read_defaults(m, true);
                grid = read_point_value(&conf, &src, &rctx).await.ok().flatten().filter(|x| x.is_finite());
            } else if !nullish(get(m, "address")) {
                let q = js_num(get(m, "quantity"));
                let q = if q > 0.0 { q.floor() } else { 1.0 };
                let fc = get(m, "fc").filter(|v| !v.is_null()).cloned().unwrap_or(Value::from(3));
                let addr = get(m, "address").cloned().unwrap_or(Value::Null);
                let a = to_js_string(Some(&addr));
                if let Ok(regs) = self.read_words(fc, addr, num(q), || JsError::new(format!("Register {a}: unvollständige Antwort"))).await
                {
                    let sc = get(m, "scale").filter(|v| !v.is_null()).map_or(1.0, |v| js_num(Some(v)));
                    let sign = if !nullish(get(m, "sign")) && js_num(get(m, "sign")) < 0.0 { -1.0 } else { 1.0 };
                    let sum: f64 = regs.iter().take((q as usize).min(3)).map(|r| f64::from(*r as i16)).sum();
                    let v = crate::js::math_round(sum * sc * sign);
                    grid = v.is_finite().then_some(v);
                }
            }
        }
        let soc = val("soc").await;
        let bat = val("batteryPowerW").await;
        let pv = val("pvPowerW").await;
        let mut load = val("selfConsumptionW").await;
        if load.is_none()
            && let (Some(p), Some(g), Some(b)) = (pv, grid, bat)
        {
            load = Some((p + g - b).max(0.0));
        }
        tel_value(grid, bat, pv, load, soc)
    }

    async fn telemetry_a(self: &Arc<Self>, cfg: &Value) -> Value {
        if self.deps.has(Dep::Telemetry) {
            let opts = resolve_actuator_options(cfg, &self.driver_defaults());
            let arg = obj([("telemetryMaxAgeMs", get(&opts, "telemetryMaxAgeMs").cloned().unwrap_or(Value::Null))]);
            if let Ok(t) = self.deps.telemetry(arg).await
                && is_obj(Some(&t))
            {
                let n = |k: &str| fin_num(get(&t, k));
                let (g, b, p, mut l, s) = (n("gridImportW"), n("batteryW"), n("pvW"), n("loadW"), n("socPct"));
                if l.is_none()
                    && let (Some(p), Some(g), Some(b)) = (p, g, b)
                {
                    l = Some((p + g - b).max(0.0));
                }
                return tel_value(g, b, p, l, s);
            }
            return tel_value(None, None, None, None, None);
        }
        self.read_profile_telemetry(cfg).await
    }

    async fn read_point_p(self: &Arc<Self>, pconf: Option<&Value>) -> JsResult<Option<f64>> {
        let Some(p) = pconf.filter(|v| js_truthy(Some(v))) else { return Ok(None) };
        let Some(conf) = p.as_object() else { return Ok(None) };
        if get(p, "enabled") == Some(&Value::Bool(false)) || awaits_sunspec(conf) {
            return Ok(None);
        }
        if js_truthy(get(p, "derive")) {
            return Ok(None);
        }
        let src = CoreSource { c: Arc::clone(self), via_io: false };
        let conf = with_read_defaults(p, false);
        read_point_value(&conf, &src, &ReadCtx::new()).await.map_err(|e| JsError::new(e.msg))
    }

    async fn telemetry_p(self: &Arc<Self>, cfg: &Value, opts: &Value) -> JsResult<Value> {
        if self.deps.has(Dep::Telemetry) {
            let t = self.deps.telemetry(opts.clone()).await.unwrap_or(Value::Null);
            let v = |k: &str| fin_num(get(&t, k));
            let (g, b, p) = (v("gridImportW"), v("batteryW"), v("pvW"));
            let l = v("loadW").or(match (g, b, p) {
                (Some(g), Some(b), Some(p)) => Some(p + g - b),
                _ => None,
            });
            let soc = v("socPct");
            let mut tel = obj([
                ("gridW", num_or_null(g)),
                ("batteryW", num_or_null(b)),
                ("pvW", num_or_null(p)),
                ("loadW", num_or_null(l)),
                ("socPct", num_or_null(soc)),
                ("at", num(self.now())),
                ("source", "poller".into()),
            ]);
            // Rust-eigen (nur wenn der Host ihn liefert): Zeitpunkt der Akku-Messung für die Plausibilität langsamer Geräte.
            if let (Some(_), Some(at), Value::Object(m)) = (b, v("batteryAt"), &mut tel) {
                m.insert("batteryAt".into(), num(at));
            }
            if let (Some(_), Some(at), Value::Object(m)) = (g, v("gridAt"), &mut tel) {
                m.insert("gridAt".into(), num(at));
            }
            self.s().telemetry = tel.clone();
            return Ok(tel);
        }
        let g = self.read_point_p(get(cfg, "meter")).await?;
        let b = self.read_point_p(path(cfg, "points.batteryPowerW")).await?;
        let p = self.read_point_p(path(cfg, "points.pvPowerW")).await?;
        let soc = self.read_point_p(path(cfg, "points.soc")).await.unwrap_or(None);
        let l = match (g.filter(|x| x.is_finite()), b.filter(|x| x.is_finite()), p.filter(|x| x.is_finite())) {
            (Some(g), Some(b), Some(p)) => Some(p + g - b),
            _ => None,
        };
        let tel = obj([
            ("gridW", num_or_null(g)),
            ("batteryW", num_or_null(b)),
            ("pvW", num_or_null(p)),
            ("loadW", num_or_null(l)),
            ("socPct", num_or_null(soc)),
            ("at", num(self.now())),
            ("source", "device".into()),
        ]);
        self.s().telemetry = tel.clone();
        Ok(tel)
    }

    // --- Grenzen ----------------------------------------------------------------------------------------------

    fn limits_a(&self, cfg: &Value, opts: &Value) -> Value {
        let empty = Value::Object(Map::new());
        let opt = get(cfg, "optimizer").filter(|v| js_truthy(Some(v))).unwrap_or(&empty);
        let s = self.s();
        let rated = pos(get(&s.info, "ratedW")).then(|| js_num(get(&s.info, "ratedW")));
        let gl = js_num(path(cfg, "gridConnection.limitKw"));
        let grid_limit = (gl > 0.0).then_some(gl * 1000.0);
        let pick = |xs: &[Option<f64>]| xs.iter().flatten().copied().filter(|x| *x > 0.0).reduce(f64::min);
        let n = |v: Option<&Value>| Some(js_num(v));
        let cap_dis = s.caps_max_discharge_w;
        let max_c = pick(&[n(get(opt, "maxChargeW")), n(get(opts, "maxPowerW")), rated, grid_limit]);
        let max_d =
            if cap_dis == Some(0.0) { Some(0.0) } else { pick(&[n(get(opt, "maxDischargeW")), n(get(opts, "maxPowerW")), rated, cap_dis]) };
        let floor = fin_num(get(opt, "hardFloorSocPct")).unwrap_or(5.0).max(s.caps_min_soc_pct.unwrap_or(0.0));
        obj([
            ("maxChargeW", num_or_null(max_c)),
            ("maxDischargeW", num_or_null(max_d)),
            ("floorSocPct", num(floor)),
            ("gridLimitW", num_or_null(grid_limit)),
        ])
    }

    async fn ensure_limits_p(self: &Arc<Self>, cfg: &Value, opts: &Value, ctx: &PCtx) -> JsResult<Value> {
        let have = js_truthy(Some(&self.s().limits));
        if have {
            let at = self.s().limits_at;
            if self.mono() - at < js_num(get(opts, "limitsEveryMs")) {
                return Ok(self.s().limits.clone());
            }
        }
        let l = match self.p() {
            Some(d) if d.has_limits() => d.limits(ctx).await?,
            _ => {
                let c = self.read_point_p(path(cfg, "points.deviceMaxChargeW")).await?;
                let d = self.read_point_p(path(cfg, "points.deviceMaxDischargeW")).await?;
                obj([("maxChargeW", num_or_null(c)), ("maxDischargeW", num_or_null(d))])
            }
        };
        let cap = |v: Option<&Value>, cfg_w: Option<&Value>| {
            [v, get(opts, "maxPowerW"), cfg_w].into_iter().filter(|x| fin(*x) && js_num(*x) > 0.0).map(js_num).reduce(f64::min)
        };
        let lim = obj([
            ("maxChargeW", num_or_null(cap(get(&l, "maxChargeW"), path(cfg, "optimizer.maxChargeW")))),
            ("maxDischargeW", num_or_null(cap(get(&l, "maxDischargeW"), path(cfg, "optimizer.maxDischargeW")))),
        ]);
        let m = self.mono();
        let mut s = self.s();
        s.limits = lim.clone();
        s.limits_at = m;
        Ok(lim)
    }

    async fn ensure_identified_p(&self, cfg: &Value, opts: &Value) -> JsResult<Value> {
        let ok = || obj([("ok", true.into())]);
        let Some(idc) = get(cfg, "identify").filter(|v| js_truthy(Some(v))) else { return Ok(ok()) };
        if !is_true(get(idc, "requiredForWrites")) || get(idc, "kind").and_then(Value::as_str) != Some("register") {
            return Ok(ok());
        }
        if self.s().identified == Some(true) {
            let at = self.s().identified_at;
            if self.mono() - at < js_num(get(opts, "identifyEveryMs")) {
                return Ok(ok());
            }
        }
        let fc = get(idc, "fc").filter(|v| !v.is_null()).map_or(3.0, |v| js_num(Some(v)));
        let regs = self.read_regs(js_num(get(idc, "address")), identify_quantity(idc), fc).await?;
        let r = evaluate_identify(idc, &regs);
        let m = self.mono();
        {
            let mut s = self.s();
            s.identified = Some(r.supported);
            s.identified_at = m;
        }
        if !r.supported {
            let t = r.id_text.clone().or_else(|| r.id_raw.map(crate::js::number_to_string)).unwrap_or_else(|| "?".into());
            return Ok(obj([("ok", false.into()), ("blocked", true.into()), ("error", format!("device_not_identified ({t})").into())]));
        }
        Ok(ok())
    }

    /// Standard-Entscheidung (Regler wie Sungrow-EMS): Akku-Leistung, + = Laden.
    fn regulate(&self, setpoint_w: f64, tel: &Value, lim: &Value, opts: &Value, target: &Value) -> Value {
        let lmd = fin_num(get(lim, "maxDischargeW"));
        if lmd == Some(0.0) && nullish(get(lim, "maxChargeW")) {
            return obj([("kind", "self".into()), ("reason", "power_limit_unknown".into())]);
        }
        let gl = fin_num(get(lim, "gridLimitW"));
        let s = match gl {
            Some(g) if setpoint_w > g => g,
            _ => setpoint_w,
        };
        let t = |k: &str| fin_num(get(tel, k));
        let d = decide_ems_command(&EmsInput {
            setpoint_w: Some(s),
            grid_import_w: t("gridImportW"),
            battery_w: t("batteryW"),
            pv_w: t("pvW"),
            load_w: t("loadW"),
            max_charge_w: opt_num(get(lim, "maxChargeW")),
            max_discharge_w: if lmd == Some(0.0) { Some(1.0) } else { opt_num(get(lim, "maxDischargeW")) },
            band_w: 0.0,
            gain: js_num(get(opts, "gain")),
            min_power_w: js_num(get(opts, "minPowerW")),
            forced: true,
            no_grid_charge: is_true(get(target, "noGridCharge")),
            soc_pct: t("socPct"),
            floor_soc_pct: fin_num(get(lim, "floorSocPct")),
            discharge_load_only: is_true(get(target, "dischargeLoadOnly")),
            no_charge: is_true(get(target, "noCharge")),
        });
        match d {
            EmsDecision::SelfMode { reason } => obj([("kind", "self".into()), ("reason", reason.into())]),
            EmsDecision::Forced { command, power_w, reason } => {
                let mut bw = match command {
                    EmsCommand::Charge => power_w,
                    EmsCommand::Discharge => -power_w,
                    EmsCommand::Stop => 0.0,
                };
                if lmd == Some(0.0) && bw < 0.0 {
                    bw = 0.0;
                }
                obj([("kind", "power".into()), ("batteryW", num(bw)), ("reason", reason.into())])
            }
        }
    }

    fn set_error(&self, e: Option<&JsError>) {
        let now = self.now();
        let mut s = self.s();
        s.error = e.map_or(Value::Null, |e| Value::String(err_text(e)));
        s.updated_at = num(now);
    }

    fn blocked_result(&self, error: &str) -> Value {
        self.s().blocked = Value::String(error.into());
        res([("ok", false.into()), ("blocked", true.into()), ("error", error.into())])
    }
    fn refused_result(&self, error: &str) -> Value {
        self.s().blocked = Value::String(error.into());
        res([("ok", false.into()), ("deferred", true.into()), ("refused", true.into()), ("error", error.into())])
    }

    // --- Freigabe ---------------------------------------------------------------------------------------------

    async fn do_release(self: &Arc<Self>, reason: &str, o: ReleaseOpts) -> Value {
        if self.pa() { self.release_p(reason, o).await } else { self.release_a(reason).await }
    }

    /// Offene Rückgabe im Not-Halt: weitere Aufrufe im selben Durchgang gehen nicht ans Gerät, erst die nächste Wiederholung
    /// ([`BatteryCore::rearm_halt_release`]).
    fn note_halt_result(&self, r: &Value) {
        let open = dvhub_core::ports::actuators::release_is_open(r);
        self.s().halt_release_tried = open;
    }

    fn opts_a(&self) -> Value {
        resolve_actuator_options(&self.get_cfg(), &self.driver_defaults())
    }

    async fn release_a(self: &Arc<Self>, reason: &str) -> Value {
        let Some(d) = self.a().cloned() else { return ok_idle() };
        let io = self.io();
        let halt_now = self.halted() || reason == "emergency_stop";
        if !halt_now {
            self.s().halt_release_tried = false;
        } else if self.s().halt_release_tried {
            let e = self.s().error.clone();
            let e = if js_truthy(Some(&e)) { e } else { "halt_release_failed".into() };
            return res([("ok", false.into()), ("error", e)]);
        }
        if halt_now && !self.s().owns {
            // Rückgabe von vor dem Not-Halt noch unbestätigt: der Not-Halt schreibt sie selbst noch einmal.
            let ds = self.s().driver_state.clone();
            if let Some(saved) = d.unconfirmed(&ds) {
                self.take_back(saved);
            }
        }
        if !self.s().owns {
            self.s().target = None;
            let pr = js_truthy(Some(&self.s().pending_restore));
            if !halt_now && pr {
                return self.finish_restore().await;
            }
            if halt_now {
                let ctx = {
                    let s = self.s();
                    obj([("saved", s.halt_saved.clone()), ("info", s.info.clone())])
                };
                if let Some(r) = d.halt_follow_up(&io, ctx).await {
                    self.note_halt_result(&r);
                    return r;
                }
            }
            return ok_idle();
        }
        if !halt_now && d.release_wait(&io, reason) {
            let e = self.s().error.clone();
            let e = if js_truthy(Some(&e)) { e } else { "release_pending".into() };
            return res([("ok", false.into()), ("releasePending", true.into()), ("error", e)]);
        }
        let cmd_null = self.s().cmd.is_null();
        if d.has(AMethod::Verify)
            && d.verify_before_release()
            && !(cmd_null && d.verify_needs_command())
            && let Some(out) = self.release_after_verify(&d, &io, reason, halt_now).await
        {
            return out;
        }
        let (saved, info) = {
            let s = self.s();
            (s.saved.clone(), s.info.clone())
        };
        let ctx = obj([("halt", halt_now.into()), ("saved", saved), ("info", info), ("reason", reason.into())]);
        match d.exit(&io, ctx).await {
            Ok(r) => {
                let m = self.mono();
                let pr = {
                    let mut s = self.s();
                    s.halt_saved = if halt_now { s.saved.clone() } else { Value::Null };
                    s.owns = false;
                    s.cmd = Value::Null;
                    s.target = None;
                    s.band_since_mono = None;
                    s.released_mono_at = Some(m);
                    if halt_now && js_truthy(get(&r, "pendingRestore")) {
                        s.pending_restore = get(&r, "pendingRestore").cloned().unwrap_or(Value::Null);
                    }
                    s.saved = Value::Null;
                    js_truthy(Some(&s.pending_restore))
                };
                self.persist();
                io.log(
                    "battery_actuator_released",
                    obj([("reason", reason.into()), ("halt", halt_now.into()), ("pendingRestore", pr.into())]),
                    Lv::Undef,
                );
                let mut out = res([("ok", true.into()), ("released", true.into())]);
                if halt_now && let Some(open) = get(&r, "release") {
                    out["release"] = open.clone();
                    for k in ["retry", "outcome", "error"] {
                        if let Some(v) = get(&r, k) {
                            out[k] = v.clone();
                        }
                    }
                    self.note_halt_result(&out);
                }
                out
            }
            Err(e) => {
                let msg = err_text(&e);
                self.s().error = msg.clone().into();
                io.log("battery_actuator_release_error", obj([("reason", reason.into()), ("error", msg.clone().into())]), Lv::Error);
                if halt_now {
                    let m = self.mono();
                    {
                        let mut s = self.s();
                        s.target = None;
                        s.released_mono_at = Some(m);
                        s.halt_release_tried = true;
                    }
                    self.persist();
                }
                with_blocked(res([("ok", false.into()), ("error", msg.into())]), &e)
            }
        }
    }

    fn take_back(&self, saved: Value) {
        {
            let mut s = self.s();
            s.owns = true;
            s.saved = saved;
            s.cmd = Value::Null;
            s.last_known_cmd = Value::Null;
        }
        self.persist();
    }

    /// Nacharbeit des Treibers ohne Besitz; `true` = es steht noch etwas aus.
    async fn follow_up(self: &Arc<Self>) -> bool {
        let Some(d) = self.a().cloned() else { return false };
        let state = |c: &Self| {
            let s = c.s();
            (s.owns, s.driver_state.clone())
        };
        let (owns, ds) = state(self);
        if owns || !d.follow_up_pending(&ds) {
            return false;
        }
        if let Some(saved) = d.follow_up(&self.io(), self.halted()).await {
            self.take_back(saved);
        }
        let (owns, ds) = state(self);
        !owns && d.follow_up_pending(&ds)
    }

    /// Rücknahme-Vorprüfung (Verify): fremder Betrieb oder Leerlauf werden ohne `exit` abgeschlossen. `None`: weiter mit
    /// dem regulären `exit`.
    async fn release_after_verify(self: &Arc<Self>, d: &Arc<dyn DriverA>, io: &Io, reason: &str, halt_now: bool) -> Option<Value> {
        let (cmd, info) = {
            let s = self.s();
            (s.cmd.clone(), s.info.clone())
        };
        let ctx = obj([("info", info), ("opts", self.opts_a())]);
        let v = d.verify(io, cmd, ctx).await.unwrap_or(Value::Null);
        let state = get(&v, "state").and_then(Value::as_str).unwrap_or("");
        let text = string_or_falsy(get(&v, "text"));
        if state == "foreign" && is_true(get(&v, "releaseOwn")) && d.has(AMethod::ExitOwn) {
            io.log(
                "battery_actuator_release_conflict",
                obj([("reason", reason.into()), ("text", format!("{text} DVhub nimmt nur seinen eigenen Betrieb zurück.").trim().into())]),
                Lv::Warn,
            );
            let cmd = self.s().cmd.clone();
            if let Err(e) = d.exit_own(io, obj([("halt", halt_now.into()), ("cmd", cmd)])).await {
                // Abweichung A-P06-HALT-1: auch im Not-Halt bleiben Besitz und Sicherung, und der Fehlschlag wird
                // gemeldet (Node löscht beides und meldet `released`, obwohl das eigene Fenster noch an ist).
                self.s().error = err_text(&e).into();
                if halt_now {
                    let m = self.mono();
                    {
                        let mut s = self.s();
                        s.target = None;
                        s.released_mono_at = Some(m);
                        s.halt_release_tried = true;
                    }
                    self.persist();
                }
                return Some(with_blocked(res([("ok", false.into()), ("error", err_text(&e).into())]), &e));
            }
            let m = self.mono();
            let cleanup = {
                let mut s = self.s();
                let cleanup = if js_truthy(Some(&s.saved)) && d.has(AMethod::Cleanup) {
                    obj([("cleanup", true.into()), ("saved", s.saved.clone()), ("cmd", s.cmd.clone())])
                } else {
                    Value::Null
                };
                s.owns = false;
                s.cmd = Value::Null;
                s.target = None;
                s.band_since_mono = None;
                s.released_mono_at = Some(m);
                s.saved = Value::Null;
                s.pending_restore = cleanup.clone();
                cleanup
            };
            self.persist();
            if !cleanup.is_null() && !halt_now {
                return Some(self.finish_restore().await);
            }
            return Some(res([("ok", true.into()), ("released", true.into())]));
        }
        if (state == "foreign" && !is_true(get(&v, "releaseOwn"))) || state == "idle" {
            let foreign = state == "foreign";
            io.log(
                if foreign { "battery_actuator_release_foreign" } else { "battery_actuator_release_idle" },
                obj([
                    ("reason", reason.into()),
                    (
                        "text",
                        format!("{text} {}", if foreign { "DVhub schreibt nichts zurück." } else { "Keine Rücknahme des Betriebs nötig." })
                            .trim()
                            .into(),
                    ),
                ]),
                Lv::Warn,
            );
            let m = self.mono();
            let cleanup = {
                let mut s = self.s();
                let cleanup = if state == "idle" && js_truthy(Some(&s.saved)) && d.has(AMethod::Cleanup) {
                    obj([("cleanup", true.into()), ("saved", s.saved.clone()), ("cmd", s.cmd.clone())])
                } else {
                    Value::Null
                };
                s.owns = false;
                s.cmd = Value::Null;
                s.target = None;
                s.band_since_mono = None;
                s.released_mono_at = Some(m);
                s.saved = Value::Null;
                if !cleanup.is_null() && halt_now {
                    s.pending_restore = cleanup.clone();
                }
                cleanup
            };
            self.persist();
            if !cleanup.is_null() && !halt_now {
                self.s().pending_restore = cleanup;
                return Some(self.finish_restore().await);
            }
            return Some(res([("ok", true.into()), ("released", true.into()), ("wrote", false.into())]));
        }
        None
    }

    async fn finish_restore(self: &Arc<Self>) -> Value {
        let Some(d) = self.a().cloned() else { return ok_idle() };
        let pr = self.s().pending_restore.clone();
        if !js_truthy(Some(&pr)) || self.halted() {
            return ok_idle();
        }
        let io = self.io();
        let r = if is_true(get(&pr, "cleanup")) {
            if d.has(AMethod::Cleanup) {
                d.cleanup(&io, get(&pr, "saved").cloned().unwrap_or_else(undef), get(&pr, "cmd").cloned().unwrap_or_else(undef))
                    .await
                    .map(|_| ())
            } else {
                Ok(())
            }
        } else if d.has(AMethod::Restore) {
            d.restore(&io, pr).await.map(|_| ())
        } else {
            Ok(())
        };
        match r {
            Ok(()) => {
                io.log("battery_actuator_restored", obj([]), Lv::Undef);
                {
                    let mut s = self.s();
                    s.pending_restore = Value::Null;
                    s.saved = Value::Null;
                }
                self.persist();
                res([("ok", true.into()), ("restored", true.into())])
            }
            Err(e) => {
                self.s().error = err_text(&e).into();
                res([("ok", false.into()), ("error", err_text(&e).into())])
            }
        }
    }

    async fn inspect_p(&self, ctx: &PCtx) -> JsResult<String> {
        match self.p() {
            Some(d) if d.has_inspect() => {
                let cmd = self.s().cmd.clone();
                d.inspect(ctx, &cmd).await
            }
            _ => Ok("ours".into()),
        }
    }

    async fn drop_ownership_p(&self, ctx: &PCtx, cls: &str, reason: &str) -> JsResult<()> {
        ctx.log("device_left", obj([("reason", reason.into()), ("state", cls.into())]), Lv::Warn);
        if let Some(d) = self.p().filter(|d| d.has_cleanup()) {
            self.s().restoring = true;
            let r = d.cleanup(ctx, cls).await;
            self.s().restoring = false;
            if let Err(e) = r {
                self.s().checked_at = f64::NEG_INFINITY;
                return Err(e);
            }
        }
        {
            let mut s = self.s();
            s.owns = false;
            s.cmd = Value::Null;
            s.checked_at = f64::NEG_INFINITY;
            s.saved_map().clear();
        }
        self.persist();
        Ok(())
    }

    async fn release_p(self: &Arc<Self>, reason: &str, o: ReleaseOpts) -> Value {
        let Some(d) = self.p().cloned() else { return ok_idle() };
        let cfg = self.get_cfg();
        let opts = self.options_of(&cfg);
        if !o.keep_target {
            self.s().target = None;
        }
        if !self.s().owns {
            self.s().cmd = Value::Null;
            return res([("ok", true.into()), ("skipped", true.into()), ("reason", "not_owned".into())]);
        }
        let ctx = self.ctx_of(cfg, opts);
        let cls = if o.skip_inspect { Ok("ours".to_string()) } else { self.inspect_p(&ctx).await };
        let r: JsResult<Option<Value>> = match cls {
            Ok(cls) if cls != "ours" => match self.drop_ownership_p(&ctx, &cls, reason).await {
                Ok(()) => {
                    self.set_error(None);
                    Ok(Some(res([("ok", true.into()), ("skipped", true.into()), ("reason", format!("device_{cls}").into())])))
                }
                Err(e) => Err(e),
            },
            Ok(_) => Ok(None),
            Err(e) => Err(e),
        };
        match r {
            Ok(Some(v)) => return v,
            Ok(None) => {}
            Err(e) => {
                self.set_error(Some(&e));
                ctx.log("release_error", obj([("reason", reason.into()), ("error", e.message.clone().into())]), Lv::Error);
                return res([("ok", false.into()), ("error", e.message.into())]);
            }
        }
        self.s().restoring = true;
        let r = d.release(&ctx, reason, o.halt).await;
        let out = match r {
            Ok(()) if o.halt && d.release_unproven(&ctx) => {
                self.s().cmd = Value::Null;
                self.persist();
                self.set_error(None);
                ctx.log("release_unconfirmed", obj([("reason", reason.into())]), Lv::Warn);
                res([
                    ("ok", true.into()),
                    ("release", dvhub_core::ports::actuators::RELEASE_UNCONFIRMED.into()),
                    // Dasselbe noch einmal zu senden, brächte keinen Nachweis.
                    ("retry", false.into()),
                    ("outcome", dvhub_core::ports::actuators::RELEASE_OUTCOME_ACCEPTED.into()),
                    ("error", d.unproven_text().into()),
                ])
            }
            Ok(()) => {
                {
                    let mut s = self.s();
                    s.cmd = Value::Null;
                    s.owns = false;
                    s.checked_at = f64::NEG_INFINITY;
                    s.saved_map().clear();
                }
                self.persist();
                self.set_error(None);
                ctx.log("released", obj([("reason", reason.into()), ("halt", o.halt.into())]), Lv::Undef);
                res([("ok", true.into())])
            }
            Err(e) => {
                self.s().cmd = Value::Null;
                self.set_error(Some(&e));
                ctx.log(
                    "release_error",
                    obj([
                        ("reason", reason.into()),
                        ("error", e.message.clone().into()),
                        ("point", e.extra_or_null("batteryPoint")),
                        ("address", e.extra_or_null("batteryAddress")),
                    ]),
                    Lv::Error,
                );
                res([("ok", false.into()), ("error", e.message.into())])
            }
        };
        self.s().restoring = false;
        out
    }

    async fn rollback_entry_p(self: &Arc<Self>, err: Option<&JsError>) {
        let r = Box::pin(self.release_p("entry_failed", ReleaseOpts { keep_target: true, skip_inspect: true, halt: false })).await;
        let ok = is_true(get(&r, "ok"));
        if !ok {
            self.s().checked_at = f64::NEG_INFINITY;
        }
        self.push_log(
            &format!("{}_entry_rolled_back", self.log_prefix()),
            obj([("error", err.map_or(Value::Null, |e| e.message.clone().into())), ("released", ok.into())]),
            Lv::Warn,
        );
    }

    // --- Ein Regelschritt -------------------------------------------------------------------------------------

    async fn step(self: &Arc<Self>, reason: &str) -> Value {
        let cfg = self.get_cfg();
        let pa = self.pa();
        if pa && self.loop_conf().is_none() {
            return ok_idle();
        }
        let opts = self.options_of(&cfg);
        if !pa {
            let m = self.mono();
            self.s().last_step_mono = Some(m);
            if self.halted() {
                return self.blocked_result("emergency_stop_active");
            }
            // Abweichung A-P06-HALT-2: Läuft die Steuerung wieder, gilt ein früherer Rücknahmefehler nicht für den
            // nächsten Not-Halt (Node setzt die Markierung nur bei einer Freigabe außerhalb des Not-Halts zurück).
            self.s().halt_release_tried = false;
            let (pr, owns) = {
                let s = self.s();
                (js_truthy(Some(&s.pending_restore)), s.owns)
            };
            if pr && !owns {
                let r = self.finish_restore().await;
                if !is_true(get(&r, "ok")) {
                    return r;
                }
            }
            let ek = self.endpoint_key();
            let (old, owns) = {
                let s = self.s();
                (s.endpoint_key.clone(), s.owns)
            };
            if old.as_deref().is_some_and(|o| !o.is_empty() && o != ek) && owns {
                self.io_log("battery_actuator_endpoint_changed", obj([("from", old.clone().into()), ("to", ek.clone().into())]), Lv::Warn);
                {
                    let mut s = self.s();
                    s.owns = false;
                    s.cmd = Value::Null;
                    s.saved = Value::Null;
                }
                self.persist();
            }
            let mut s = self.s();
            if s.endpoint_key.as_deref() != Some(&ek) {
                s.info = Value::Null;
            }
            s.endpoint_key = Some(ek);
        }

        let t = self.s().target.clone();
        let fresh = match &t {
            Some(t) => self.mono() - t.mono_at <= js_num(get(&opts, "targetMaxAgeMs")),
            None => false,
        };
        let owns = self.s().owns;
        let Some(t) = t.filter(|_| fresh).or(None) else {
            let had = self.s().target.is_some();
            if pa && had {
                let at = self.s().target.as_ref().map_or(0.0, |t| t.mono_at);
                self.note_p("target_expired", obj([("ageMs", num(self.mono() - at))]), Lv::Undef);
                return self.do_release("target_expired", ReleaseOpts::default()).await;
            }
            if owns {
                return self.do_release(if had { "target_expired" } else { "no_target" }, ReleaseOpts::default()).await;
            }
            return ok_idle();
        };
        if t.flag("releaseForFloor") {
            if pa {
                self.s().target = None;
                return if owns {
                    self.do_release("soc_floor_unknown", ReleaseOpts::default()).await
                } else {
                    res([("ok", true.into()), ("idle", true.into()), ("reason", "soc_floor_unknown".into())])
                };
            }
            if owns {
                return self.do_release("discharge_floor_release", ReleaseOpts::default()).await;
            }
            return ok_idle();
        }

        if pa {
            let plan = match self.plan_p(&cfg, &opts, &t).await {
                Plan::Result(r) => return r,
                Plan::P(p) => p,
                Plan::A(_) => return ok_idle(),
            };
            let r: JsResult<Value> = async {
                if !self.s().owns {
                    if let Some(r) = self.enter_p(&plan, &cfg, &opts, reason).await? {
                        return Ok(r);
                    }
                } else if let Some(r) = self.recheck_p(&plan, &opts).await? {
                    return Ok(r);
                }
                self.command_p(&plan, &opts).await
            }
            .await;
            match r {
                Ok(v) => v,
                Err(e) => {
                    if let Some(d) = self.p().filter(|d| d.deferred()) {
                        let unused = d.entry_unused(&plan.ctx);
                        {
                            let mut s = self.s();
                            // Fehlversuche im Regeltakt wiederholen, nicht in jedem Host-Takt (≥ 10 s je Transfer).
                            s.last_renew_at = s.last_regulate_at;
                            if unused && s.owns {
                                s.owns = false;
                                s.checked_at = f64::NEG_INFINITY;
                                s.saved_map().clear();
                            }
                        }
                        if unused {
                            self.persist();
                        }
                    }
                    self.fail_p(&e, &plan)
                }
            }
        } else {
            let plan = match self.plan_a(&cfg, &opts, &t).await {
                Plan::Result(r) => return r,
                Plan::A(p) => p,
                Plan::P(_) => return ok_idle(),
            };
            let r: JsResult<Value> = async {
                if !self.s().owns
                    && let Some(r) = self.enter_a(&plan, &cfg, &opts).await?
                {
                    return Ok(r);
                }
                self.command_a(&plan, &opts).await
            }
            .await;
            match r {
                Ok(v) => v,
                Err(e) => self.fail_a(&e, reason),
            }
        }
    }

    // --- Vertrag A ------------------------------------------------------------------------------------------

    fn flag(&self, d: Dep) -> bool {
        if !self.deps.has(d) {
            return false;
        }
        let r = if d == Dep::FeedInBlocked { self.deps.feed_in_blocked() } else { self.deps.charge_blocked() };
        matches!(r, Ok(Value::Bool(true)))
    }

    fn since(&self, x: Option<f64>) -> f64 {
        match x {
            None => f64::INFINITY,
            Some(x) => self.mono() - x,
        }
    }

    async fn plan_a(self: &Arc<Self>, cfg: &Value, opts: &Value, t: &Target) -> Plan {
        let Some(d) = self.a().cloned() else { return Plan::Result(ok_idle()) };
        let io = self.io();
        let tel = self.telemetry_a(cfg).await;
        let in_band = t.setpoint_w.abs() <= js_num(get(opts, "bandW")) && !t.flag("noGridCharge");
        let owns = self.s().owns;
        if in_band && !owns {
            self.s().last_decision = obj([("kind", "self".into()), ("reason", "band".into())]);
            return Plan::Result(ok_idle());
        }
        if in_band {
            if self.s().band_since_mono.is_none() {
                let m = self.mono();
                self.s().band_since_mono = Some(m);
            }
            let since = self.s().band_since_mono.unwrap_or(0.0);
            if self.mono() - since >= js_num(get(opts, "selfReleaseMs")) {
                return Plan::Result(self.do_release("band", ReleaseOpts::default()).await);
            }
        } else {
            self.s().band_since_mono = None;
        }

        let need_info = !js_truthy(Some(&self.s().info));
        if need_info && d.has(AMethod::ReadInfo) {
            match d.read_info(&io, obj([("cfg", cfg.clone()), ("opts", opts.clone())])).await {
                Ok(info) => self.s().info = info,
                Err(e) => {
                    let err = e.code.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| format!("info: {}", err_text(&e)));
                    self.s().error = err.clone().into();
                    if e.code_is("device_not_supported") {
                        if self.s().blocked != Value::String("device_not_supported".into()) {
                            io.log("battery_actuator_device_not_supported", obj([("text", e.message.clone().into())]), Lv::Warn);
                        }
                        return Plan::Result(self.refused_result("device_not_supported"));
                    }
                    return Plan::Result(res([("ok", false.into()), ("readError", true.into()), ("error", err.into())]));
                }
            }
        }
        let lim_now = self.limits_a(cfg, opts);
        let dlo = t.flag("dischargeLoadOnly") || self.flag(Dep::FeedInBlocked);
        let nc = t.flag("noCharge") || self.flag(Dep::ChargeBlocked);
        let mut tgt = t.obj.clone();
        tgt.insert("dischargeLoadOnly".into(), dlo.into());
        tgt.insert("noCharge".into(), nc.into());
        let tgt = Value::Object(tgt);
        let decision = if d.has(AMethod::Decide) {
            let (prev, info, cmd_at, rel_at) = {
                let s = self.s();
                (if s.owns { s.cmd.clone() } else { Value::Null }, s.info.clone(), s.cmd_mono_at, s.released_mono_at)
            };
            let since_cmd = self.since(cmd_at);
            let since_rel = self.since(rel_at);
            let args = obj([
                ("setpointW", num(t.setpoint_w)),
                ("tel", tel.clone()),
                ("lim", lim_now.clone()),
                ("opts", opts.clone()),
                ("target", tgt.clone()),
                ("prev", prev),
                ("info", info),
                ("cfg", cfg.clone()),
                ("sinceCmdMs", num(since_cmd)),
                ("sinceReleaseMs", num(since_rel)),
            ]);
            match d.decide(&io, args) {
                Ok(v) => v,
                Err(e) => return Plan::Result(self.fail_a(&e, "decide")),
            }
        } else if empty_tel(&tel) {
            obj([("kind", "self".into()), ("reason", "telemetry_missing".into())])
        } else if !pos(get(&lim_now, "maxChargeW")) && !pos(get(&lim_now, "maxDischargeW")) {
            obj([("kind", "self".into()), ("reason", "power_limit_unknown".into())])
        } else {
            self.regulate(t.setpoint_w, &tel, &lim_now, opts, &tgt)
        };
        let now = self.now();
        let mut ld = decision.as_object().cloned().unwrap_or_default();
        ld.insert("setpointW".into(), num(t.setpoint_w));
        ld.insert("at".into(), num(now));
        self.s().last_decision = Value::Object(ld);

        if get(&decision, "kind").and_then(Value::as_str) == Some("self") {
            let reason = get(&decision, "reason").cloned();
            if self.s().owns {
                let r = reason.as_ref().filter(|v| js_truthy(Some(v))).map_or("self".to_string(), |v| to_js_string(Some(v)));
                return Plan::Result(self.do_release(&r, ReleaseOpts::default()).await);
            }
            if reason.as_ref().and_then(Value::as_str) == Some("telemetry_missing") {
                return Plan::Result(res([("ok", false.into()), ("readError", true.into()), ("error", "telemetry_missing".into())]));
            }
            return Plan::Result(res([("ok", true.into()), ("idle", true.into()), ("reason", reason.unwrap_or_else(undef))]));
        }
        Plan::A(PlanA { tel, tgt, decision, setpoint_w: t.setpoint_w, source: t.obj.get("source").cloned().unwrap_or_else(undef) })
    }

    fn note_attempt(&self, d: &Arc<dyn DriverA>, known: &Value, decision: &Value) -> Value {
        if !d.persist_command() || !d.has(AMethod::NoteAttempt) {
            return known.clone();
        }
        match d.note_attempt(known, decision) {
            Ok(v) if !v.is_null() && !crate::js::is_undefined_marker(&v) => v,
            _ => known.clone(),
        }
    }

    async fn enter_a(self: &Arc<Self>, plan: &PlanA, cfg: &Value, opts: &Value) -> JsResult<Option<Value>> {
        let Some(d) = self.a().cloned() else { return Ok(None) };
        let io = self.io();
        let mut decision = plan.decision.clone();
        let p = d.probe(&io, obj([("cfg", cfg.clone()), ("opts", opts.clone())])).await?;
        if !js_truthy(get(&p, "ok")) {
            let err = get(&p, "error").filter(|v| js_truthy(Some(v))).map_or("probe_failed".to_string(), |v| to_js_string(Some(v)));
            if self.s().blocked != Value::String(err.clone()) {
                let text = get(&p, "text").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null);
                io.log("battery_actuator_entry_blocked", obj([("error", err.clone().into()), ("text", text)]), Lv::Warn);
            }
            self.s().error = err.clone().into();
            if js_truthy(get(&p, "readError")) {
                return Ok(Some(res([("ok", false.into()), ("readError", true.into()), ("error", err.into())])));
            }
            return Ok(Some(self.refused_result(&err)));
        }
        self.s().info = get(&p, "info").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null);
        let lim2 = self.limits_a(cfg, opts);
        if !d.has(AMethod::Decide) {
            decision = self.regulate(plan.setpoint_w, &plan.tel, &lim2, opts, &plan.tgt);
            if get(&decision, "kind").and_then(Value::as_str) == Some("self") {
                return Ok(Some(res([
                    ("ok", true.into()),
                    ("idle", true.into()),
                    ("reason", get(&decision, "reason").cloned().unwrap_or_else(undef)),
                ])));
            }
        }
        if self.reentry_budget_exhausted(opts) {
            return Ok(Some(self.refused_result("reentry_budget_exhausted")));
        }
        let saved = get(&p, "saved").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        let lk = self.note_attempt(&d, &Value::Null, &decision);
        {
            let mut s = self.s();
            s.saved = saved;
            s.owns = true;
            s.last_known_cmd = lk;
        }
        if !self.persist() {
            let mut s = self.s();
            s.owns = false;
            s.saved = Value::Null;
            s.last_known_cmd = Value::Null;
            s.error = "store_failed".into();
            drop(s);
            self.deps.store_reverted(&|| self.store_payload());
            return Ok(Some(self.refused_result("store_failed")));
        }
        let ctx = {
            let s = self.s();
            obj([("info", s.info.clone()), ("opts", opts.clone()), ("saved", s.saved.clone()), ("lastKnown", s.last_known_cmd.clone())])
        };
        if let Err(e) = d.enter(&io, &mut decision, ctx).await {
            if d.rollback_unsent_entry() && (e.code_is("not_sent") || is_blocked_error(&e)) {
                {
                    let mut s = self.s();
                    s.owns = false;
                    s.saved = Value::Null;
                    s.cmd = Value::Null;
                    s.last_known_cmd = Value::Null;
                }
                self.persist();
            }
            return Err(e);
        }
        {
            let mut s = self.s();
            s.cmd = decision.clone();
            s.last_known_cmd = decision.clone();
        }
        if d.persist_command() {
            self.persist();
        }
        let m = self.mono();
        self.s().cmd_mono_at = Some(m);
        let m = self.mono();
        self.s().last_keepalive_mono = Some(m);
        let v = self.verify_now(&decision).await;
        if !is_true(get(&v, "ok")) {
            return Ok(Some(v));
        }
        {
            let mut s = self.s();
            s.blocked = Value::Null;
            s.error = Value::Null;
        }
        io.log(
            "battery_actuator_entered",
            obj([("decision", decision), ("setpointW", num(plan.setpoint_w)), ("source", plan.source.clone())]),
            Lv::Undef,
        );
        Ok(Some(res([("ok", true.into()), ("entered", true.into())])))
    }

    async fn command_a(self: &Arc<Self>, plan: &PlanA, opts: &Value) -> JsResult<Value> {
        let Some(d) = self.a().cloned() else { return Ok(ok_idle()) };
        let io = self.io();
        let decision = &plan.decision;
        let mut wrote = false;
        let cur = self.s().cmd.clone();
        if self.change_due(&d, decision, &cur, opts) {
            let prev_cmd = cur;
            if d.persist_command() {
                let lk = self.s().last_known_cmd.clone();
                let lk = self.note_attempt(&d, &lk, decision);
                {
                    let mut s = self.s();
                    s.cmd = Value::Null;
                    s.last_known_cmd = lk;
                }
                self.persist();
            }
            let ctx = {
                let s = self.s();
                obj([("info", s.info.clone()), ("opts", opts.clone()), ("saved", s.saved.clone()), ("lastKnown", s.last_known_cmd.clone())])
            };
            let mut decision = decision.clone();
            let r = d.update(&io, &mut decision, prev_cmd.clone(), ctx).await?;
            let decision = &decision;
            if get(&r, "written") == Some(&Value::Bool(false)) {
                self.s().cmd = prev_cmd;
            } else {
                let m = self.mono();
                {
                    let mut s = self.s();
                    s.cmd = decision.clone();
                    s.last_known_cmd = decision.clone();
                    s.cmd_mono_at = Some(m);
                }
                wrote = true;
                if d.persist_command() {
                    self.persist();
                }
                if d.update_refreshes_watchdog() {
                    let m = self.mono();
                    self.s().last_keepalive_mono = Some(m);
                }
            }
        }
        if d.has(AMethod::Keepalive) {
            let last = self.s().last_keepalive_mono;
            let due = match last {
                None => true,
                Some(l) => {
                    let el = self.mono() - l;
                    let every = if d.has(AMethod::KeepaliveEveryMs) { d.keepalive_every_ms(opts)? } else { Value::Null };
                    let every =
                        if nullish(Some(&every)) || crate::js::is_undefined_marker(&every) { f64::INFINITY } else { js_num(Some(&every)) };
                    el >= every
                }
            };
            if due {
                let info = self.s().info.clone();
                d.keepalive(&io, obj([("info", info), ("opts", opts.clone())])).await?;
                let m = self.mono();
                self.s().last_keepalive_mono = Some(m);
                wrote = true;
            }
        }
        let lv = self.s().last_verify_mono;
        let recheck = wrote || lv.is_none() || self.mono() - lv.unwrap_or(0.0) >= js_num(get(opts, "deviceRecheckMs"));
        if recheck {
            let cmd = self.s().cmd.clone();
            let v = self.verify_now(&cmd).await;
            if !is_true(get(&v, "ok")) {
                return Ok(v);
            }
        }
        {
            let mut s = self.s();
            s.blocked = Value::Null;
            s.error = Value::Null;
        }
        Ok(if wrote {
            res([("ok", true.into()), ("written", true.into())])
        } else {
            res([("ok", true.into()), ("unchanged", true.into())])
        })
    }

    fn fail_a(&self, e: &JsError, reason: &str) -> Value {
        let msg = err_text(e);
        self.s().error = msg.clone().into();
        if is_blocked_error(e) {
            return self.blocked_result(&msg);
        }
        self.io_log("battery_actuator_write_error", obj([("error", msg.clone().into()), ("reason", reason.into())]), Lv::Error);
        res([("ok", false.into()), ("error", msg.into())])
    }

    fn reentry_budget_exhausted(&self, opts: &Value) -> bool {
        let h = self.mono() - 3_600_000.0;
        let per_hour = js_num(get(opts, "reentryMaxPerHour"));
        let mut s = self.s();
        s.reentries.retain(|x| *x > h);
        if s.reentries.len() as f64 >= per_hour {
            let log = s.blocked != Value::String("reentry_budget_exhausted".into());
            drop(s);
            if log {
                self.io_log(
                    "battery_actuator_reentry_budget",
                    obj([
                        ("perHour", num(per_hour)),
                        ("text", "Gerät fällt immer wieder aus der Fernsteuerung — DVhub tritt diese Stunde nicht mehr ein.".into()),
                    ]),
                    Lv::Warn,
                );
            }
            return true;
        }
        false
    }

    async fn verify_now(self: &Arc<Self>, expected: &Value) -> Value {
        let Some(d) = self.a().cloned() else { return ok_idle() };
        let io = self.io();
        let m = self.mono();
        self.s().last_verify_mono = Some(m);
        let info = self.s().info.clone();
        let ctx = obj([("info", info), ("opts", self.opts_a())]);
        let mut v = if d.has(AMethod::Verify) {
            d.verify(&io, expected.clone(), ctx.clone()).await
        } else {
            Err(JsError { name: "TypeError".into(), ..JsError::new("driver.verify is not a function") })
        };
        // Nachfrist: Ein träges Gerät zeigt den neuen Befehl erst kurz danach.
        for ms in READBACK_AGAIN_MS {
            if !v.as_ref().is_ok_and(|v| get(v, "state").and_then(Value::as_str) == Some("mismatch")) || self.halted() || parity() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            v = d.verify(&io, expected.clone(), ctx.clone()).await;
        }
        let v = match v {
            Ok(v) => v,
            Err(e) => {
                let err = format!("verify: {}", err_text(&e));
                self.s().error = err.clone().into();
                return res([("ok", false.into()), ("readError", true.into()), ("error", err.into())]);
            }
        };
        let state = get(&v, "state").and_then(Value::as_str);
        if state == Some("ours") {
            return res([("ok", true.into())]);
        }
        if state == Some("idle") {
            let m = self.mono();
            {
                let mut s = self.s();
                if js_truthy(Some(&s.saved)) && d.has(AMethod::Cleanup) {
                    s.pending_restore = obj([("cleanup", true.into()), ("saved", s.saved.clone()), ("cmd", s.cmd.clone())]);
                }
                s.saved = Value::Null;
                s.owns = false;
                s.cmd = Value::Null;
                s.reentries.push(m);
            }
            self.persist();
            let text =
                get(&v, "text").filter(|t| js_truthy(Some(t))).cloned().unwrap_or_else(|| "Gerät steht wieder im Eigenverbrauch".into());
            io.log("battery_actuator_device_fell_back", obj([("text", text)]), Lv::Warn);
            return res([("ok", false.into()), ("deferred", true.into()), ("error", "device_fell_back".into())]);
        }
        if state == Some("foreign") {
            let text = get(&v, "text").filter(|t| js_truthy(Some(t))).cloned().unwrap_or_else(|| "fremde Fernsteuerung erkannt".into());
            io.log("battery_actuator_foreign_control", obj([("text", text)]), Lv::Warn);
            if is_true(get(&v, "releaseOwn")) {
                Box::pin(self.do_release("foreign_conflict", ReleaseOpts::default())).await;
                return self.refused_result("foreign_control");
            }
            {
                let mut s = self.s();
                s.owns = false;
                s.cmd = Value::Null;
                s.saved = Value::Null;
            }
            self.persist();
            return self.refused_result("foreign_control");
        }
        let err = get(&v, "text").filter(|t| js_truthy(Some(t))).cloned().unwrap_or_else(|| "verify_mismatch".into());
        self.s().error = err;
        io.log(
            "battery_actuator_verify_mismatch",
            obj([("expected", expected.clone()), ("got", get(&v, "got").cloned().unwrap_or(Value::Null))]),
            Lv::Error,
        );
        res([("ok", false.into()), ("error", "verify_mismatch".into())])
    }

    fn change_due(&self, d: &Arc<dyn DriverA>, next: &Value, prev: &Value, opts: &Value) -> bool {
        if d.has(AMethod::ChangeDue) {
            let at = self.s().cmd_mono_at;
            let since = self.since(at);
            return d
                .change_due(next, prev, obj([("opts", opts.clone()), ("sinceMs", num(since))]))
                .map(|v| js_truthy(Some(&v)))
                .unwrap_or(true);
        }
        if !js_truthy(Some(prev)) || get(prev, "kind") != get(next, "kind") {
            return true;
        }
        let z = |x: f64| if x.is_nan() { 0.0 } else { x };
        let a = z(js_num(get(prev, "batteryW")));
        let b = z(js_num(get(next, "batteryW")));
        if a == b {
            return false;
        }
        if b == 0.0 || js_sign(a) != js_sign(b) {
            return true;
        }
        if (a - b).abs() < js_num(get(opts, "stepW")) {
            return false;
        }
        match self.s().cmd_mono_at {
            None => true,
            Some(at) => self.mono() - at >= js_num(get(opts, "powerMinIntervalMs")),
        }
    }

    // --- Vertrag P ------------------------------------------------------------------------------------------

    async fn plan_p(self: &Arc<Self>, cfg: &Value, opts: &Value, target: &Target) -> Plan {
        let Some(d) = self.p().cloned() else { return Plan::Result(ok_idle()) };
        let ctx = self.ctx_of(cfg.clone().into(), opts.clone());
        let m = self.mono();
        self.s().last_regulate_at = m;
        let (t, read_err) = match self.telemetry_p(cfg, opts).await {
            Ok(t) => (Some(t), None),
            Err(e) => {
                ctx.log("read_error", obj([("error", e.message.clone().into())]), Lv::Warn);
                (None, Some(e))
            }
        };
        let s = target.setpoint_w;
        let mut s_reg = s;
        let mut topts = get(&target.value(), "opts").and_then(Value::as_object).cloned().unwrap_or_default();
        let (feed_in_blocked, charge_blocked) = self.blocked_flags();
        if feed_in_blocked {
            topts.insert("dischargeLoadOnly".into(), true.into());
        }
        if charge_blocked {
            topts.insert("noCharge".into(), true.into());
            topts.insert("dischargeLoadOnly".into(), true.into());
        }
        let floor = fin_num(topts.get("floorSocPct")).or_else(|| fin_num(path(cfg, "optimizer.hardFloorSocPct"))).unwrap_or(5.0);
        let decision = match (&t, &read_err) {
            (Some(t), None) => {
                let lim = match self.ensure_limits_p(cfg, opts, &ctx).await {
                    Ok(l) => l,
                    Err(e) => {
                        if !self.s().owns && e.code_is("blocked") {
                            self.s().blocked_reason = e.message.clone().into();
                            self.set_error(Some(&e));
                            self.log_blocked(&ctx, &e.message);
                            return Plan::Result(res([("ok", false.into()), ("blocked", true.into()), ("error", e.message.into())]));
                        }
                        obj([("maxChargeW", Value::Null), ("maxDischargeW", Value::Null)])
                    }
                };
                let tv = |k: &str| fin_num(get(t, k));
                let band = opt_num(get(opts, "bandW"));
                let (mut band_w, mut forced) = (band.unwrap_or(0.0), !d.self_native() || band.unwrap_or(0.0) <= 0.0);
                let (mut pv_w, mut load_w) = (tv("pvW"), tv("loadW"));
                let (mut grid_w, mut battery_w) = (tv("gridW"), tv("batteryW"));
                let (mut gain, mut unmatched) = (js_num(get(opts, "gain")), false);
                if d.deferred() {
                    // Steuert DVhub gerade, gibt das Band erst nach der Mindestdauer und unter `bandExitW` zurück: Jeder
                    // Wechsel kostet Freigabe-Writes (Flash, Tagesgrenze).
                    if let Some(ms) = d.engaged_ms(&ctx) {
                        band_w = opt_num(get(opts, "bandExitW")).filter(|x| *x >= 0.0).unwrap_or(band_w).min(band_w);
                        forced |= ms < js_num(get(opts, "minModeDwellMs"));
                    }
                    // Fehlt eine Messung, bleibt es dabei („telemetry_missing“, Rückgabe).
                    let pair = self.measured_pair(t, opts).filter(|_| grid_w.is_some() && battery_w.is_some());
                    if let Some(p) = pair {
                        (grid_w, battery_w) = (Some(p.grid_w), Some(p.battery_w));
                        gain = limit_gain(s, p.grid_w, gain);
                        // Ändert sich der Sollwert dauernd, käme nie ein neues Paar zustande. Je Paar gibt es darum nur
                        // eine freie Änderung; danach bleibt der Akku bei seinem Befehl, bis ein neues da ist: Ziel ist
                        // das Netz, das sich daraus ergibt, begrenzt auf den neuen Sollwert. Engere Grenzen und Verbote
                        // wirken so weiter sofort.
                        let changed = self.s().changed_at.is_some_and(|c| c > p.at);
                        let held = self.commanded_w().filter(|_| (forced || s.abs() > band_w) && d.engaged_ms(&ctx).is_some() && changed);
                        if let Some(b) = held {
                            let g = p.grid_w - p.battery_w + b;
                            s_reg = g.clamp(s.min(0.0), s.max(0.0));
                            (grid_w, battery_w, gain, forced) = (Some(g), Some(b), 1.0, true);
                        }
                    } else {
                        unmatched = grid_w.is_some() && battery_w.is_some();
                    }
                    // Ohne PV- oder Lastwert (reiner Batterie-Wechselrichter): Last − PV = Netz − Akku, aber nur aus
                    // einem zusammenpassenden Paar; sonst gelten Überschuss und Restlast als unbekannt (0 W).
                    if pv_w.is_none() || load_w.is_none() {
                        let net = pair.map(|p| p.grid_w - p.battery_w);
                        (pv_w, load_w) = (net.map(|n| (-n).max(0.0)), net.map(|n| n.max(0.0)));
                    }
                }
                let mut dec = decide_ems_command(&EmsInput {
                    setpoint_w: Some(s_reg),
                    grid_import_w: grid_w,
                    battery_w,
                    pv_w,
                    load_w,
                    max_charge_w: opt_num(get(&lim, "maxChargeW")),
                    max_discharge_w: opt_num(get(&lim, "maxDischargeW")),
                    band_w: if d.self_native() { band_w } else { 0.0 },
                    gain,
                    min_power_w: js_num(get(opts, "minPowerW")),
                    no_grid_charge: is_true(topts.get("noGridCharge")),
                    forced,
                    soc_pct: tv("socPct"),
                    floor_soc_pct: Some(floor),
                    no_charge: is_true(topts.get("noCharge")),
                    discharge_load_only: is_true(topts.get("dischargeLoadOnly")),
                });
                if let EmsDecision::Forced { command: EmsCommand::Discharge, .. } = dec {
                    match tv("socPct") {
                        None => dec = EmsDecision::SelfMode { reason: "soc_unknown" },
                        Some(soc) if soc < floor => {
                            dec = EmsDecision::Forced { command: EmsCommand::Stop, power_w: 0.0, reason: "discharge_floor" }
                        }
                        Some(_) => {}
                    }
                }
                if unmatched && matches!(dec, EmsDecision::Forced { .. }) {
                    // Hauslast unbekannt: weder laden noch entladen, bis ein zusammenpassendes Paar da ist; ohne Freigabe
                    // gar nicht erst übernehmen.
                    let reason = "measurement_unmatched";
                    dec = if d.engaged_ms(&ctx).is_some() {
                        EmsDecision::Forced { command: EmsCommand::Stop, power_w: 0.0, reason }
                    } else {
                        EmsDecision::SelfMode { reason }
                    };
                }
                dec
            }
            _ => EmsDecision::SelfMode { reason: "telemetry_read_error" },
        };
        let now = self.now();
        let mut ld = decision.to_value().as_object().cloned().unwrap_or_default();
        ld.insert("setpointW".into(), num(s));
        ld.insert("at".into(), num(now));
        self.s().last_decision = Value::Object(ld);
        let cmd = cmd_from_decision(&decision, s, &topts);
        let read_fail = |e: &JsError| res([("ok", false.into()), ("readError", true.into()), ("error", e.message.clone().into())]);
        let kind_self = get(&cmd, "kind").and_then(Value::as_str) == Some("self");
        if kind_self && !d.self_native() {
            if self.s().owns {
                let r = self
                    .do_release(&format!("self_{}", decision.reason()), ReleaseOpts { keep_target: true, ..ReleaseOpts::default() })
                    .await;
                if let Some(e) = &read_err {
                    self.set_error(Some(e));
                }
                return Plan::Result(read_err.as_ref().map_or(r, read_fail));
            }
            self.s().cmd = Value::Null;
            self.set_error(read_err.as_ref());
            return Plan::Result(
                read_err
                    .as_ref()
                    .map_or_else(|| res([("ok", true.into()), ("idle", true.into()), ("reason", decision.reason().into())]), read_fail),
            );
        }
        if !self.s().owns && kind_self {
            self.s().cmd = Value::Null;
            self.set_error(read_err.as_ref());
            return Plan::Result(read_err.as_ref().map_or_else(
                || res([("ok", true.into()), ("idle", true.into()), ("reason", get(&cmd, "reason").cloned().unwrap_or(Value::Null))]),
                read_fail,
            ));
        }
        Plan::P(PlanP { ctx, cmd, s, t, read_err })
    }

    /// Verweigerte Übernahme melden. Treiber mit eigenem Takt ([`DriverP::deferred`], SMA) versuchen es jede Regelrunde wieder und melden
    /// nur einen neuen Grund; die übrigen melden wie Node jeden Versuch. Verglichen wird die Kennung vor dem Doppelpunkt, denn der Text
    /// dahinter kann Restzeiten nennen. Der Status zeigt immer den vollen Text.
    fn log_blocked(&self, ctx: &PCtx, reason: &str) {
        let code = reason.split(':').next().unwrap_or(reason).to_string();
        let new = {
            let mut s = self.s();
            let new = s.blocked_logged.as_ref() != Some(&code);
            s.blocked_logged = Some(code);
            new
        };
        if new || !self.p().is_some_and(|d| d.deferred()) {
            ctx.log("blocked", obj([("error", reason.into())]), Lv::Warn);
        }
    }

    async fn enter_p(self: &Arc<Self>, plan: &PlanP, cfg: &Value, opts: &Value, reason: &str) -> JsResult<Option<Value>> {
        let Some(d) = self.p().cloned() else { return Ok(None) };
        let ctx = &plan.ctx;
        let idr = self.ensure_identified_p(cfg, opts).await?;
        if !is_true(get(&idr, "ok")) {
            let e = get(&idr, "error").cloned().unwrap_or(Value::Null);
            self.s().blocked_reason = e.clone();
            self.set_error(Some(&JsError::coded("blocked", to_js_string(Some(&e)))));
            return Ok(Some(idr));
        }
        let pr = match d.prepare(ctx).await {
            Ok(v) => v,
            Err(e) => {
                if self.s().owns {
                    self.rollback_entry_p(Some(&e)).await;
                }
                return Err(e);
            }
        };
        if !js_truthy(get(&pr, "ok")) {
            if self.s().owns {
                self.rollback_entry_p(None).await;
            }
            let br = get(&pr, "error").filter(|v| js_truthy(Some(v))).map_or("prepare_failed".to_string(), |v| to_js_string(Some(v)));
            self.s().blocked_reason = br.clone().into();
            self.set_error(Some(&JsError::coded("blocked", br.clone())));
            self.log_blocked(ctx, &br);
            return Ok(Some(res([("ok", false.into()), ("blocked", is_true(get(&pr, "blocked")).into()), ("error", br.into())])));
        }
        ctx.claim()?;
        let m = self.mono();
        {
            let mut s = self.s();
            s.checked_at = m;
            s.blocked_reason = Value::Null;
            s.blocked_logged = None;
        }
        ctx.log("takeover", obj([("reason", reason.into())]), Lv::Undef);
        Ok(None)
    }

    async fn recheck_p(&self, plan: &PlanP, opts: &Value) -> JsResult<Option<Value>> {
        let at = self.s().checked_at;
        if self.mono() - at < js_num(get(opts, "deviceRecheckMs")) {
            return Ok(None);
        }
        let m = self.mono();
        self.s().checked_at = m;
        let cls = self.inspect_p(&plan.ctx).await?;
        if cls != "ours" {
            self.drop_ownership_p(&plan.ctx, &cls, "device_left").await?;
            if cls == "foreign" {
                let br = format!("{}_foreign_control", self.name);
                self.s().blocked_reason = br.clone().into();
                self.set_error(Some(&JsError::coded("blocked", br.clone())));
                return Ok(Some(res([("ok", false.into()), ("blocked", true.into()), ("error", br.into())])));
            }
            return Ok(Some(res([("ok", true.into()), ("idle", true.into()), ("reason", "device_fell_back".into())])));
        }
        Ok(None)
    }

    async fn command_p(&self, plan: &PlanP, opts: &Value) -> JsResult<Value> {
        let Some(d) = self.p().cloned() else { return Ok(ok_idle()) };
        let lr = self.s().last_renew_at;
        let started = self.mono();
        let renew = started - lr >= d.renew_every_ms(opts);
        let cur = self.s().cmd.clone();
        let read_fail = |e: &JsError| res([("ok", false.into()), ("readError", true.into()), ("error", e.message.clone().into())]);
        if same_cmd(&plan.cmd, &cur, js_num(get(opts, "stepW"))) && !renew {
            self.set_error(plan.read_err.as_ref());
            return Ok(plan.read_err.as_ref().map_or_else(|| res([("ok", true.into()), ("unchanged", true.into())]), read_fail));
        }
        d.apply(&plan.cmd, &plan.ctx, &cur, renew).await?;
        let cur = self.s().cmd.clone();
        if !same_cmd(&plan.cmd, &cur, 1.0) {
            let t = plan.t.as_ref();
            plan.ctx.log(
                "command",
                obj([
                    ("kind", get(&plan.cmd, "kind").cloned().unwrap_or(Value::Null)),
                    ("powerW", get(&plan.cmd, "powerW").cloned().unwrap_or(Value::Null)),
                    ("reason", get(&plan.cmd, "reason").cloned().unwrap_or_else(undef)),
                    ("setpointW", num(plan.s)),
                    ("gridW", t.and_then(|t| get(t, "gridW")).cloned().unwrap_or(Value::Null)),
                    ("batteryW", t.and_then(|t| get(t, "batteryW")).cloned().unwrap_or(Value::Null)),
                ]),
                Lv::Undef,
            );
        }
        self.s().cmd = plan.cmd.clone();
        if renew {
            // Langsame Geräte: ab Beginn des Schritts zählen, nicht ab dem Ende des Writes (der bei 10 s Taktung hinter
            // einem ganzen Poll-Durchlauf bis zu 90 s in der Schlange steht); sonst verpasst der nächste Regelschritt das Auffrischen.
            let m = if d.deferred() { started } else { self.mono() };
            self.s().last_renew_at = m;
        }
        self.set_error(plan.read_err.as_ref());
        Ok(plan.read_err.as_ref().map_or_else(|| res([("ok", true.into())]), read_fail))
    }

    fn fail_p(&self, e: &JsError, plan: &PlanP) -> Value {
        self.set_error(Some(e));
        if e.code_is("emergency_stop_active") {
            return res([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
        }
        self.s().cmd = Value::Null;
        plan.ctx.log(
            "write_error",
            obj([
                ("error", e.message.clone().into()),
                ("point", e.extra_or_null("batteryPoint")),
                ("address", e.extra_or_null("batteryAddress")),
                ("value", e.extra_or_null("batteryValue")),
            ]),
            Lv::Error,
        );
        res([("ok", false.into()), ("error", e.message.clone().into())])
    }
}

/// `String(x || '')` für Meldungstexte.
/// Schrittweite, damit eine überschrittene Grenze mit einem Schritt eingehalten ist: Was über den Sollwert hinaus bezogen
/// (über `max(Sollwert, 0)`) oder eingespeist wird (unter `min(Sollwert, 0)`), nimmt der Regler voll zurück, alles andere
/// (Lockern, Nachregeln in die erlaubte Richtung) mit `gain`. Der Schritt endet nie jenseits des Sollwerts. Setzt ein
/// zusammenpassendes Messpaar voraus.
fn limit_gain(setpoint_w: f64, grid_w: f64, gain: f64) -> f64 {
    let e = (setpoint_w - grid_w).abs();
    let over = limit_excess(setpoint_w, grid_w);
    if e > 0.0 && over > 0.0 { gain.max(over / e).min(1.0) } else { gain }
}

/// Bezug über `max(Sollwert, 0)` bzw. Einspeisung unter `min(Sollwert, 0)` in W; ≤ 0 = eingehalten.
fn limit_excess(setpoint_w: f64, grid_w: f64) -> f64 {
    (grid_w - setpoint_w.max(0.0)).max(setpoint_w.min(0.0) - grid_w)
}

fn string_or_falsy(v: Option<&Value>) -> String {
    if js_truthy(v) { to_js_string(v) } else { String::new() }
}

fn with_blocked(mut v: Value, e: &JsError) -> Value {
    if is_blocked_error(e)
        && let Value::Object(m) = &mut v
    {
        m.insert("blocked".into(), true.into());
    }
    v
}

use dvhub_types::js::math_sign as js_sign;

/// `Number(x)` mit `undefined`/`null` → `None` (für Regler-Grenzen: `Number(null) = 0`, also nicht > 0).
fn opt_num(v: Option<&Value>) -> Option<f64> {
    match v {
        None => None,
        Some(Value::Null) => Some(0.0),
        Some(x) => Some(js_num(Some(x))),
    }
}

/// Wert `undefined` (Aufzeichnungsform).
pub fn undef() -> Value {
    serde_json::json!({"$undefined": true})
}

fn tel_value(g: Option<f64>, b: Option<f64>, p: Option<f64>, l: Option<f64>, s: Option<f64>) -> Value {
    obj([
        ("gridImportW", num_or_null(g)),
        ("batteryW", num_or_null(b)),
        ("pvW", num_or_null(p)),
        ("loadW", num_or_null(l)),
        ("socPct", num_or_null(s)),
    ])
}

fn empty_tel(tel: &Value) -> bool {
    !fin(get(tel, "gridImportW")) || !fin(get(tel, "batteryW"))
}

/// Lesepunkt für die Rust-Lese-Engine: `fc` fehlt → 3 (Node `c.fc ?? 3`); über `io` (Vertrag A) auch `quantity ?? 1`.
fn with_read_defaults(c: &Value, via_io: bool) -> Conf {
    let mut m = c.as_object().cloned().unwrap_or_default();
    if nullish(m.get("fc")) {
        m.insert("fc".into(), Value::from(3));
    }
    let _ = via_io;
    m
}

/// Vertrag P: Entscheidung des Reglers → Befehl an den Treiber.
fn cmd_from_decision(d: &EmsDecision, s: f64, topts: &Map<String, Value>) -> Value {
    match d {
        EmsDecision::SelfMode { reason } => obj([("kind", "self".into()), ("reason", (*reason).into())]),
        EmsDecision::Forced { command: EmsCommand::Stop, reason, .. } => {
            obj([("kind", "idle".into()), ("powerW", 0.into()), ("reason", (*reason).into())])
        }
        EmsDecision::Forced { command: EmsCommand::Charge, power_w, reason } => obj([
            ("kind", "charge".into()),
            ("powerW", num(*power_w)),
            ("gridCharge", (s > 0.0 && !is_true(topts.get("noGridCharge"))).into()),
            ("reason", (*reason).into()),
        ]),
        EmsDecision::Forced { command: EmsCommand::Discharge, power_w, reason } => obj([
            ("kind", "discharge".into()),
            ("powerW", num(*power_w)),
            ("toGrid", (s < 0.0 && !is_true(topts.get("dischargeLoadOnly"))).into()),
            ("reason", (*reason).into()),
        ]),
    }
}

/// `sameCmd(a, b, stepW)`.
pub fn same_cmd(a: &Value, b: &Value, step_w: f64) -> bool {
    if !js_truthy(Some(a)) || !js_truthy(Some(b)) || get(a, "kind") != get(b, "kind") {
        return false;
    }
    let kind = get(a, "kind").and_then(Value::as_str);
    if kind == Some("charge") && get(a, "gridCharge") != get(b, "gridCharge") {
        return false;
    }
    if kind == Some("discharge") && get(a, "toGrid") != get(b, "toGrid") {
        return false;
    }
    let z = |x: f64| if x.is_nan() { 0.0 } else { x };
    let st = js_num(Some(&num(step_w)));
    (z(js_num(get(a, "powerW"))) - z(js_num(get(b, "powerW")))).abs() < 1f64.max(z(st))
}

#[derive(Debug, Clone, Copy, Default)]
struct ReleaseOpts {
    halt: bool,
    keep_target: bool,
    skip_inspect: bool,
}

struct PlanA {
    tel: Value,
    tgt: Value,
    decision: Value,
    setpoint_w: f64,
    source: Value,
}

struct PlanP {
    ctx: PCtx,
    cmd: Value,
    s: f64,
    t: Option<Value>,
    read_err: Option<JsError>,
}

enum Plan {
    Result(Value),
    A(PlanA),
    P(PlanP),
}

fn wall_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

fn mono_ms() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
}

// ---------------------------------------------------------------------------------------------------------------
// Vertrag nach außen

impl BatteryCore {
    /// `createBatteryActuator({ name, deps, driver })`.
    pub fn new(name: Option<&str>, deps: Arc<dyn CoreDeps>, driver: Driver) -> JsResult<Self> {
        let pa = matches!(driver, Driver::P(_));
        let name = match (&driver, name) {
            (_, Some(n)) => n.to_string(),
            (Driver::P(d), None) => d.name(),
            (Driver::A(_), None) => "undefined".to_string(),
        };
        if pa && !(deps.has(Dep::GetCfg) && deps.has(Dep::Read) && deps.has(Dep::Submit)) {
            return Err(JsError::new(format!("{name}: deps getCfg/read/submit fehlen")));
        }
        let c = Arc::new(Inner { name, deps, driver, st: Mutex::new(St::new(pa)), op: tokio::sync::Mutex::new(()) });
        if c.deps.has(Dep::Store) {
            match c.deps.store_load() {
                Ok(m) => {
                    if get(&m, "actuator").and_then(Value::as_str) == Some(c.name.as_str()) {
                        let mut s = c.s();
                        s.owns = is_true(get(&m, "owns"));
                        if pa {
                            s.saved = get(&m, "saved").filter(|v| is_obj(Some(v))).cloned().unwrap_or_else(|| Value::Object(Map::new()));
                            s.lockout = get(&m, "lockout").filter(|v| is_obj(Some(v))).cloned().unwrap_or(Value::Null);
                            s.kept = get(&m, "kept").filter(|v| is_obj(Some(v))).cloned().unwrap_or(Value::Null);
                            if let Some(b) = get(&m, "budget").filter(|v| is_obj(Some(v))) {
                                s.budget_day = get(b, "day").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
                                let n = js_num(get(b, "n"));
                                s.budget_n = if n.is_nan() { 0.0 } else { n };
                            }
                        } else {
                            let objv = |k: &str| get(&m, k).filter(|v| js_truthy(Some(v)) && is_obj(Some(v))).cloned();
                            s.cmd = if s.owns { objv("cmd").unwrap_or(Value::Null) } else { Value::Null };
                            s.last_known_cmd = if s.owns { objv("lastKnownCmd").unwrap_or_else(|| s.cmd.clone()) } else { s.cmd.clone() };
                            s.saved = get(&m, "saved").cloned().unwrap_or(Value::Null);
                            s.pending_restore = get(&m, "pendingRestore").cloned().unwrap_or(Value::Null);
                            s.endpoint_key = get(&m, "endpointKey").and_then(|v| (!v.is_null()).then(|| to_js_string(Some(v))));
                            s.driver_state = get(&m, "driverState").cloned().unwrap_or(Value::Null);
                            if !s.owns
                                && let Some(saved) = c.a().and_then(|d| d.outstanding(&s.driver_state))
                            {
                                s.owns = true;
                                s.saved = saved;
                            }
                            let (owns, pr) = (s.owns, js_truthy(Some(&s.pending_restore)));
                            drop(s);
                            if owns || pr {
                                c.push_log(
                                    "battery_actuator_resume",
                                    obj([("actuator", c.name.clone().into()), ("owns", owns.into()), ("pendingRestore", pr.into())]),
                                    Lv::Omit,
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    if !pa {
                        c.push_log(
                            "battery_actuator_store_unreadable",
                            obj([("actuator", c.name.clone().into()), ("error", err_text(&e).into())]),
                            Lv::Warn,
                        );
                    }
                }
            }
        }
        if pa && c.s().owns {
            let keys: Vec<Value> =
                c.s().saved.as_object().map(|m| m.keys().map(|k| Value::String(k.clone())).collect()).unwrap_or_default();
            c.note_p("owned_after_restart", obj([("saved", Value::Array(keys))]), Lv::Warn);
        }
        Ok(Self { c })
    }

    pub fn name(&self) -> &str {
        &self.c.name
    }

    /// Vertrag P (prepare/apply)?
    pub fn is_prepare_apply(&self) -> bool {
        self.c.pa()
    }

    /// Langsam getakteter Treiber ([`DriverP::deferred`])? Dann merken `apply_setpoint` und [`Self::request_release`] nur
    /// vor und dürfen neben einem laufenden Schritt aufgerufen werden.
    pub fn is_deferred(&self) -> bool {
        self.c.p().is_some_and(|d| d.deferred())
    }

    /// Nur für [`Self::is_deferred`]: Sollwert verwerfen, die Rückgabe macht der nächste Takt.
    pub fn request_release(&self) -> Value {
        let mut s = self.c.s();
        s.target = None;
        s.last_regulate_at = f64::NEG_INFINITY;
        res([("ok", true.into()), ("pending", s.owns.into())])
    }

    /// `applySetpoint(target, value, source, opts = {})`.
    pub async fn apply_setpoint(&self, target: &str, value: &Value, source: &Value, opts: &Value) -> Value {
        if self.is_deferred() {
            return self.apply_setpoint_deferred(target, value, source, opts);
        }
        let _g = self.c.op.lock().await;
        let c = &self.c;
        let o = if is_obj(Some(opts)) { opts.clone() } else { Value::Object(Map::new()) };
        if c.pa() {
            if target != "gridSetpointW" {
                return res([
                    ("ok", false.into()),
                    ("blocked", true.into()),
                    ("error", format!("{target}_not_supported_by_{}", c.name).into()),
                ]);
            }
            if c.halted() {
                c.s().target = None;
                return res([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
            }
            c.s().halt_done = false;
            if c.loop_conf().is_none() {
                return res([("ok", false.into()), ("blocked", true.into()), ("error", format!("{}_not_configured", c.name).into())]);
            }
            if !fin(Some(value)) {
                return res([("ok", false.into()), ("blocked", true.into()), ("error", "invalid_setpoint".into())]);
            }
            let sp = js_num(Some(value));
            let now = c.now();
            let mono = c.mono();
            let mut m = Map::new();
            m.insert("setpointW".into(), num(sp));
            m.insert("source".into(), string_or_empty(Some(source)).into());
            m.insert("at".into(), num(now));
            m.insert("monoAt".into(), num(mono));
            m.insert("releaseForFloor".into(), is_true(get(&o, "releaseForFloor")).into());
            m.insert("opts".into(), o);
            c.s().target = Some(Target { obj: m, setpoint_w: sp, mono_at: mono });
            return c.step("setpoint").await;
        }
        if !BATTERY_TARGETS.contains(&target) {
            return res([("ok", false.into()), ("error", format!("unknown_target_{target}").into())]);
        }
        if target == "gridSetpointW" {
            if !fin(Some(value)) {
                return res([("ok", false.into()), ("error", "invalid_value".into())]);
            }
            let prev = c.s().target.clone();
            let sp = js_num(Some(value));
            let now = c.now();
            let mono = c.mono();
            let src_s = to_js_string(Some(source));
            let mut m = Map::new();
            m.insert("setpointW".into(), num(sp));
            m.insert("source".into(), source.clone());
            m.insert("at".into(), num(now));
            m.insert("monoAt".into(), num(mono));
            m.insert("noGridCharge".into(), (is_true(get(&o, "noGridCharge")) || NO_GRID_CHARGE_SOURCES.contains(&src_s.as_str())).into());
            m.insert("releaseForFloor".into(), is_true(get(&o, "releaseForFloor")).into());
            m.insert("dischargeLoadOnly".into(), is_true(get(&o, "dischargeLoadOnly")).into());
            m.insert("noCharge".into(), is_true(get(&o, "noCharge")).into());
            let next = Target { obj: m, setpoint_w: sp, mono_at: mono };
            let changed = match &prev {
                None => true,
                Some(p) => {
                    p.setpoint_w != next.setpoint_w
                        || p.flag("noGridCharge") != next.flag("noGridCharge")
                        || p.flag("releaseForFloor") != next.flag("releaseForFloor")
                }
            };
            c.s().target = Some(next);
            let (owns, ls) = {
                let s = c.s();
                (s.owns, s.last_step_mono)
            };
            if !changed
                && owns
                && let Some(ls) = ls
            {
                let el = c.mono() - ls;
                if el < js_num(get(&c.opts_a(), "regulateEveryMs")) {
                    return res([("ok", true.into()), ("refreshed", true.into())]);
                }
            }
            return c.step(if changed { "setpoint" } else { "refresh" }).await;
        }
        if target == "maxDischargeW" || target == "minSocPct" {
            let v = if nullish(Some(value)) {
                None
            } else if !fin(Some(value)) || js_num(Some(value)) < 0.0 {
                return res([("ok", false.into()), ("error", "invalid_value".into())]);
            } else {
                Some(js_num(Some(value)))
            };
            {
                let mut s = c.s();
                if target == "maxDischargeW" {
                    s.caps_max_discharge_w = v;
                } else {
                    s.caps_min_soc_pct = v;
                }
            }
            let (owns, has_t) = {
                let s = c.s();
                (s.owns, s.target.is_some())
            };
            if owns && has_t {
                c.step("cap").await;
            }
            let mut r = res([("ok", true.into()), ("internal", true.into())]);
            if !c.s().owns
                && let Value::Object(m) = &mut r
            {
                m.insert("note".into(), "wirkt nur, solange DVhub den Akku führt".into());
            }
            return r;
        }
        res([
            ("ok", false.into()),
            ("error", "unsupported_target".into()),
            ("text", format!("{}: {target} wird nicht ins Gerät geschrieben", c.name).into()),
        ])
    }

    /// Vertrag P mit `deferred()`: Sollwert vormerken ohne auf einen laufenden Schritt zu warten. Ein geänderter Sollwert
    /// macht den nächsten Takt fällig; geschrieben wird nur im Takt.
    fn apply_setpoint_deferred(&self, target: &str, value: &Value, source: &Value, opts: &Value) -> Value {
        let c = &self.c;
        if target != "gridSetpointW" {
            return res([
                ("ok", false.into()),
                ("blocked", true.into()),
                ("error", format!("{target}_not_supported_by_{}", c.name).into()),
            ]);
        }
        if c.halted() {
            c.s().target = None;
            return res([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
        }
        let blocked_deferred =
            |e: String| res([("ok", false.into()), ("blocked", true.into()), ("deferred", true.into()), ("error", e.into())]);
        if c.p().is_some_and(|d| !d.control_enabled(&c.get_cfg())) {
            // Bewusst nur Anzeige (Schalter aus): gesperrt, kein Schreibfehler; eine laufende Übernahme gibt der Takt zurück.
            c.s().target = None;
            return blocked_deferred(format!("{}_control_disabled", c.name));
        }
        if let Some(r) = c.lockout_reason() {
            c.s().target = None;
            return blocked_deferred(r);
        }
        if c.loop_conf().is_none() {
            return res([("ok", false.into()), ("blocked", true.into()), ("error", format!("{}_not_configured", c.name).into())]);
        }
        if !fin(Some(value)) {
            return res([("ok", false.into()), ("blocked", true.into()), ("error", "invalid_setpoint".into())]);
        }
        let o = if is_obj(Some(opts)) { opts.clone() } else { Value::Object(Map::new()) };
        let sp = js_num(Some(value));
        let now = c.now();
        let mono = c.mono();
        let mut m = Map::new();
        m.insert("setpointW".into(), num(sp));
        m.insert("source".into(), string_or_empty(Some(source)).into());
        m.insert("at".into(), num(now));
        m.insert("monoAt".into(), num(mono));
        m.insert("releaseForFloor".into(), is_true(get(&o, "releaseForFloor")).into());
        m.insert("opts".into(), o);
        let ngc = |o: Option<&Value>| is_true(o.and_then(|o| get(o, "noGridCharge")));
        let mut s = c.s();
        let changed = s.target.as_ref().is_none_or(|t| {
            t.setpoint_w != sp
                || t.flag("releaseForFloor") != is_true(m.get("releaseForFloor"))
                || ngc(t.obj.get("opts")) != ngc(m.get("opts"))
        });
        s.target = Some(Target { obj: m, setpoint_w: sp, mono_at: mono });
        if changed {
            s.last_regulate_at = f64::NEG_INFINITY;
        }
        res([("ok", true.into()), ("pending", true.into())])
    }

    /// `tick()`.
    pub async fn tick(&self) -> Value {
        let _g = self.c.op.lock().await;
        let c = &self.c;
        if c.pa() {
            if c.halted() {
                c.s().target = None;
                return res([("ok", true.into()), ("idle", true.into()), ("halted", true.into())]);
            }
            c.s().halt_done = false;
            c.clear_lockout_if_switched_off();
            if c.give_back_waits() {
                return res([("ok", false.into()), ("waiting", true.into()), ("error", c.s().error.clone())]);
            }
            if c.loop_conf().is_none() {
                return if c.s().owns { c.do_release("not_configured", ReleaseOpts::default()).await } else { ok_idle() };
            }
            if let Some(r) = c.lockout_reason() {
                c.s().target = None;
                if c.s().owns {
                    return c.do_release("lockout", ReleaseOpts::default()).await;
                }
                c.s().blocked_reason = r.clone().into();
                return res([("ok", false.into()), ("blocked", true.into()), ("error", r.into())]);
            }
            let opts = c.options_of(&c.get_cfg());
            let (has_t, owns, lr, lrn) = {
                let s = c.s();
                (s.target.is_some(), s.owns, s.last_regulate_at, s.last_renew_at)
            };
            if !has_t && !owns {
                return ok_idle();
            }
            let urgent = c.p().is_some_and(|d| d.deferred()) && (c.newly_blocked() | (owns && c.limit_exceeded(&opts).await));
            let due_regulate = urgent || c.mono() - lr >= js_num(get(&opts, "regulateEveryMs"));
            let renew_ms = c.p().map_or_else(|| js_num(get(&opts, "renewEveryMs")), |d| d.renew_every_ms(&opts));
            let due_renew = owns && c.mono() - lrn >= renew_ms;
            if !due_regulate && !due_renew {
                return ok_idle();
            }
            return c.step("tick").await;
        }
        let opts = c.opts_a();
        if c.halted() {
            if c.s().owns {
                return c.do_release("emergency_stop", ReleaseOpts::default()).await;
            }
            return res([("ok", false.into()), ("blocked", true.into()), ("error", "emergency_stop_active".into())]);
        }
        // Der Not-Halt ist vorbei: seine Rückgabe zählt für den nächsten nicht mehr.
        c.s().halt_saved = Value::Null;
        c.follow_up().await;
        let (owns, t, pr, ls) = {
            let s = c.s();
            (s.owns, s.target.clone(), js_truthy(Some(&s.pending_restore)), s.last_step_mono)
        };
        if !owns && t.is_none() && !pr {
            return ok_idle();
        }
        // Ein Lebenszeichen darf nicht am längeren Regeltakt hängen (sonst läuft die Frist im Gerät ab).
        let keepalive_due = owns
            && !parity()
            && c.a().is_some_and(|d| {
                let every = d.keepalive_every_ms(&opts).ok().map_or(f64::NAN, |v| js_num(Some(&v)));
                every > 0.0 && c.s().last_keepalive_mono.is_some_and(|l| c.mono() - l >= every)
            });
        if let Some(ls) = ls
            && !keepalive_due
            && c.mono() - ls < js_num(get(&opts, "regulateEveryMs")) - 250.0
        {
            let fresh = t.as_ref().is_some_and(|t| c.mono() - t.mono_at <= js_num(get(&opts, "targetMaxAgeMs")));
            if !owns || fresh {
                return res([("ok", true.into()), ("skipped", true.into())]);
            }
        }
        c.step("tick").await
    }

    /// Nacharbeit ohne Besitz (siehe [`DriverA::follow_up`]); `true` = es steht noch etwas aus.
    pub async fn follow_up(&self) -> bool {
        let _g = self.c.op.lock().await;
        self.c.follow_up().await
    }

    /// `release(reason = 'release')`.
    pub async fn release(&self, reason: &str) -> Value {
        let _g = self.c.op.lock().await;
        let c = &self.c;
        // Rückgabe eines nicht mehr eingerichteten Aktors: der Host ruft sie in jedem Takt auf.
        if reason == "deconfigured" && c.give_back_waits() {
            return res([("ok", false.into()), ("waiting", true.into()), ("error", c.s().error.clone())]);
        }
        if c.pa() && c.halted() {
            if c.s().halt_done {
                c.s().target = None;
                return res([("ok", true.into()), ("skipped", true.into()), ("reason", "emergency_stop_done".into())]);
            }
            {
                let mut s = c.s();
                s.halt_done = true;
                s.target = None;
            }
            let mut r = c.do_release("emergency_stop", ReleaseOpts { halt: true, ..ReleaseOpts::default() }).await;
            // Nach dem Not-Halt holt der erste Takt eine nicht angekommene Rückgabe sofort nach.
            c.s().give_back_failed_at = None;
            if let Value::Object(m) = &mut r {
                m.insert("halt".into(), true.into());
            }
            return r;
        }
        c.do_release(reason, ReleaseOpts::default()).await
    }

    /// `abandon(reason)`: Instanz ohne Write verwerfen (Verbindung gewechselt).
    pub fn abandon(&self, reason: Option<&str>) {
        let c = &self.c;
        if c.pa() {
            if c.s().owns {
                c.note_p("abandoned", obj([("reason", reason.unwrap_or("abandon").into())]), Lv::Error);
            }
            let mut s = c.s();
            s.target = None;
            s.owns = false;
            s.cmd = Value::Null;
            s.saved = Value::Object(Map::new());
            return;
        }
        let (owns, pr) = {
            let s = c.s();
            (s.owns, js_truthy(Some(&s.pending_restore)))
        };
        if owns || pr {
            c.io_log(
                "battery_actuator_abandoned",
                obj([("reason", reason.unwrap_or("abandoned").into()), ("owns", owns.into()), ("pendingRestore", pr.into())]),
                Lv::Warn,
            );
        }
        let mut s = c.s();
        s.owns = false;
        s.cmd = Value::Null;
        s.target = None;
        s.saved = Value::Null;
        s.pending_restore = Value::Null;
    }

    /// Die eine Rücknahme je Not-Halt noch einmal zulassen. Vertrag A auch ohne Besitz (Rückgabe gesendet, aber nicht bestätigt:
    /// [`DriverA::halt_follow_up`]), Vertrag P nur, solange DVhub das Gerät besitzt.
    pub fn rearm_halt_release(&self) {
        let mut s = self.c.s();
        s.halt_release_tried = false;
        if s.owns {
            s.halt_done = false;
        }
    }

    /// Besitzt der Aktuator das Gerät?
    pub fn owns(&self) -> bool {
        self.c.s().owns
    }

    /// `status()`.
    pub fn status(&self) -> Value {
        let c = &self.c;
        if c.pa() {
            let configured = c.loop_conf().is_some();
            let s = c.s();
            let target = s.target.as_ref().map_or(Value::Null, |t| {
                obj([
                    ("value", num(t.setpoint_w)),
                    ("source", t.obj.get("source").cloned().unwrap_or(Value::Null)),
                    ("at", t.obj.get("at").cloned().unwrap_or(Value::Null)),
                ])
            });
            let mut m = vec![
                ("actuator", Value::String(c.name.clone())),
                ("configured", configured.into()),
                ("owns", s.owns.into()),
                ("target", target),
                ("command", s.cmd.clone()),
                ("decision", s.last_decision.clone()),
                ("telemetry", s.telemetry.clone()),
                ("limits", s.limits.clone()),
                ("blockedReason", s.blocked_reason.clone()),
                ("error", s.error.clone()),
            ];
            let (wc, rb, bn, ua) = (s.write_count, s.readbacks, s.budget_n, s.updated_at.clone());
            drop(s);
            {
                let s = c.s();
                if !s.lockout.is_null() {
                    m.push(("lockout", s.lockout.clone()));
                }
                if !s.kept.is_null() {
                    m.push(("kept", s.kept.clone()));
                }
                if !s.device_info.is_null() {
                    m.push(("device", s.device_info.clone()));
                }
            }
            m.push(("halted", c.halted().into()));
            m.push(("writes", wc.into()));
            m.push(("readbacks", rb.into()));
            m.push(("configWritesToday", num(bn)));
            m.push(("updatedAt", ua));
            return obj(m);
        }
        let s = c.s();
        let target = s.target.as_ref().map_or(Value::Null, |t| {
            obj([
                ("setpointW", num(t.setpoint_w)),
                ("source", t.obj.get("source").cloned().unwrap_or(Value::Null)),
                ("at", t.obj.get("at").cloned().unwrap_or(Value::Null)),
            ])
        });
        obj([
            ("actuator", Value::String(c.name.clone())),
            ("owns", s.owns.into()),
            ("target", target),
            ("caps", obj([("maxDischargeW", num_or_null(s.caps_max_discharge_w)), ("minSocPct", num_or_null(s.caps_min_soc_pct))])),
            ("command", s.cmd.clone()),
            ("lastDecision", s.last_decision.clone()),
            ("device", s.info.clone()),
            ("blocked", s.blocked.clone()),
            ("error", s.error.clone()),
            ("pendingRestore", js_truthy(Some(&s.pending_restore)).into()),
            ("writesToday", Value::Object(s.writes_counts.clone())),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn optionen_wie_node() {
        let cfg = json!({"controlWrite": {"gridSetpointW": {"batteryActuator": {"bandW": "500", "gain": 3, "maxPowerW": 4000, "stepW": -5, "batteryPowerSign": -1}}}});
        let o = resolve_actuator_options(&cfg, &json!({"batteryPowerSign": 1, "keepaliveMs": 20000}));
        assert_eq!(o["bandW"], json!(500));
        assert_eq!(o["gain"], json!(1));
        assert_eq!(o["maxPowerW"], json!(4000));
        assert_eq!(o["stepW"], json!(100), "negativ bleibt Standard");
        assert_eq!(o["batteryPowerSign"], json!(-1), "Vorzeichen darf negativ sein");
        assert_eq!(o["keepaliveMs"], json!(20000));
        let l = resolve_loop_options(
            Some(&json!({"batteryLoop": {"regulateEveryMs": 10, "renewEveryMs": null, "x": 5, "_c": 1, "forcibleMinutes": 9}})),
            &json!({"forcibleMinutes": 5}),
        );
        assert_eq!(l["regulateEveryMs"], json!(1000));
        assert_eq!(l["renewEveryMs"], Value::Null);
        assert_eq!(l["forcibleMinutes"], json!(9));
        assert!(l.get("x").is_none());
    }

    #[test]
    fn gesperrt_erkennen() {
        assert!(is_blocked_error(&JsError::coded("gate_blocked", "x")));
        assert!(is_blocked_error(&JsError::new("Schreibversuch im Lese-Modus")));
        assert!(!is_blocked_error(&JsError::new("timeout")));
    }

    #[test]
    fn gleiche_befehle() {
        let a = json!({"kind": "charge", "powerW": 1000, "gridCharge": true});
        assert!(same_cmd(&a, &json!({"kind": "charge", "powerW": 1050, "gridCharge": true}), 100.0));
        assert!(!same_cmd(&a, &json!({"kind": "charge", "powerW": 1050, "gridCharge": false}), 100.0));
        assert!(!same_cmd(&a, &Value::Null, 100.0));
        assert!(!same_cmd(&a, &json!({"kind": "charge", "powerW": 1001, "gridCharge": true}), 1.0));
    }
}
