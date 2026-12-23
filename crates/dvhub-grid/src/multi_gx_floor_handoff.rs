//! Einspeisung aus Akku 2, wenn Akku 1 am harten Boden steht: Port von Node `services/multi-gx/floor-handoff.js`
//! @84694cce (Schalter `multiGx.exportHandoffAtFloor`).
//!
//! Phasen: `off` → `arming` (Entladegrenze 2704 der Hauptanlage sichern und 0 schreiben) → `active` (GX meldet 0
//! frisch nach dem Schreiben, der geplante Einspeise-Sollwert geht durch) → `restoring` (gesicherten Wert
//! zurückschreiben, sobald Akku 1 frisch 3 Punkte über dem Boden liegt) → `off`. Jeder Fehler lässt Akku 1 gesperrt.
//! Not-Halt: höchstens ein Rückschreibversuch im ersten Takt, sonst nur lesen.
//!
//! Zeit wie Node (A23 b/A24): Frische und Fristen monoton, Reihenfolge „Messwert nach dem Schreiben“ monoton, wenn
//! beide Seiten eine monotone Erzeugerzeit haben, sonst Wanduhr. Die Erzeuger-Marken (Node WeakMap) liefert die
//! Umgebung ([`FhEnv::stamp_of`], [`FhEnv::mono_age_multigx`]).

use dvhub_config::js::{num, prop, to_js_string, to_number, truthy};
use dvhub_types::js::math_round;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const FOLLOWER_MAX_AGE_MS: f64 = 15000.0;
const RESTORE_HYSTERESIS_PCT: f64 = 3.0;
/// Node `MAX_BATTERY_DISCHARGE_W` (server-utils.js).
const MAX_BATTERY_DISCHARGE_W: f64 = 30_000.0;
pub const HANDOFF_MIN_EXPORT_W: f64 = 1000.0;

/// Node `finite` dieser Datei (`v != null && v !== '' && Number.isFinite(Number(v))`).
use crate::multi_gx_planning::finite;
fn path<'a>(v: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(v?, |acc, k| prop(Some(acc), k))
}
use dvhub_config::js::to_number_or_zero as num_or0;

/// Node `isHandoffRequest(source, requestedW)`.
pub fn is_handoff_request(source: Option<&Value>, requested_w: Option<&Value>) -> bool {
    let s = match source {
        Some(v) if truthy(Some(v)) => to_js_string(Some(v)),
        _ => String::new(),
    };
    let src_ok = s.starts_with("rule:") || matches!(s.as_str(), "manual_override" | "manual_override_persistent" | "api_manual_write");
    src_ok && finite(requested_w) && to_number(requested_w) <= -HANDOFF_MIN_EXPORT_W
}

/// Node `controlWriteBoundsError('maxDischargeW', v)?.error`.
fn max_discharge_bounds_error(v: f64) -> Option<&'static str> {
    if !v.is_finite() {
        return Some("value_not_finite");
    }
    (v != -1.0 && (v < 0.0 || v > MAX_BATTERY_DISCHARGE_W)).then_some("max_discharge_out_of_range")
}

/// Node `stampAfter(a, b)`.
fn stamp_after(a: (f64, Option<f64>), b: (f64, Option<f64>)) -> bool {
    match (a.1, b.1) {
        (Some(x), Some(y)) => x > y,
        _ => a.0 > b.0,
    }
}

/// Node `createStampAge` (gleich `dvhub-watch` `js::StampAge`, hier ohne Abhängigkeit).
#[derive(Debug, Default, Clone)]
struct StampAge {
    seen: BTreeMap<String, (f64, f64)>,
}
impl StampAge {
    fn received_mono(&mut self, key: &str, stamp: Option<f64>, producer: Option<f64>, wall: f64, mono: f64) -> Option<f64> {
        let s = stamp.filter(|s| s.is_finite())?;
        let e = self.seen.get(key).copied();
        if let Some(pm) = producer.filter(|p| p.is_finite()) {
            if e != Some((s, pm)) {
                self.seen.insert(key.into(), (s, pm));
            }
            return Some(pm);
        }
        match e {
            Some((st, m)) if st == s => Some(m),
            _ => {
                let m = mono - (wall - s).max(0.0);
                self.seen.insert(key.into(), (s, m));
                Some(m)
            }
        }
    }
    fn age_ms(&mut self, key: &str, stamp: Option<f64>, producer: Option<f64>, wall: f64, mono: f64) -> f64 {
        self.received_mono(key, stamp, producer, wall, mono).map_or(f64::INFINITY, |r| mono - r)
    }
}

/// Umgebung (Node `deps` + der Parameter `applyControlTarget` von `maintain`).
#[async_trait::async_trait]
pub trait FhEnv: Send {
    /// Wanduhr.
    fn now(&mut self) -> f64;
    /// Monotone Uhr.
    fn mono(&mut self) -> f64;
    /// `getCfg() || {}`
    fn cfg(&mut self) -> dvhub_core::SharedConfig;
    /// Node-`state` (`victron`, `multiGx`, `ctrl`, `schedule`; `multiGxHandoff` schreibt die Übergabe).
    fn state(&mut self) -> &mut Value;
    /// `monoStampOf(container, key, mono)`: monotone Erzeuger-Marke des Stempels `key` im Behälter unter `container`
    /// (`victron.fieldUpdatedAt`, `victron.fieldSourceAt`, `schedule.lastWrite.maxDischargeW`), sonst `None`.
    fn stamp_of(&mut self, container: &str, key: &str) -> Option<f64>;
    /// `monoAgeOf(state.multiGx)`
    fn mono_age_multigx(&mut self) -> Option<f64>;
    /// Gibt es einen Speicher für die Sicherung (`store`)?
    fn has_store(&mut self) -> bool;
    fn store_load(&mut self) -> Result<Value, String>;
    fn store_save(&mut self, v: &Value) -> Result<(), String>;
    fn store_clear(&mut self) -> Result<(), String>;
    /// `transportType()` (`modbus` | `mqtt`).
    fn transport_type(&mut self) -> String;
    /// `batteryNeeded()`; `Err` = wirft (zählt als ja).
    fn battery_needed(&mut self) -> Result<Value, String>;
    /// Gibt es `readExactMaxDischargeW` (Victron 2720)?
    fn has_read_exact(&mut self) -> bool;
    async fn read_exact(&mut self) -> Result<Value, String>;
    /// `applyControlTarget(target, value, source)`; `stop_restore` = Not-Halt-Tor lässt genau diesen Write durch
    /// (Node `isStopRestore(value)` während des Aufrufs).
    async fn apply(&mut self, target: &str, value: f64, source: &str, stop_restore: bool) -> Value;
    fn log(&mut self, event: &str, data: Value, level: Option<&str>);
}

#[derive(Debug, Clone, Copy)]
struct Exact {
    value: f64,
    at: f64,
    mono: f64,
    error: bool,
}

/// Zustand (Node-Closure von `createFloorHandoff`).
#[derive(Debug, Clone, Default)]
pub struct FloorHandoff {
    phase: &'static str,
    saved: Option<f64>,
    since: f64,
    last_request_mono: Option<f64>,
    last_zero_mono: Option<f64>,
    last_reason: Option<String>,
    unknown_logged: bool,
    zero_written: bool,
    zero_written_at: f64,
    zero_written_mono: Option<f64>,
    restore_written_at: f64,
    restore_written_mono: Option<f64>,
    last_restore_mono: Option<f64>,
    zero_attempts: i32,
    restore_attempts: i32,
    zero_tried: bool,
    stop_restore_used: bool,
    stop_restore_value: Option<f64>,
    exact: Option<Exact>,
    exact_unsupported: bool,
    exact_wanted_mono: Option<f64>,
    stamps: StampAge,
}

fn eval_ms(cfg: &Value) -> f64 {
    let x = to_number(path(Some(cfg), &["schedule", "evaluateMs"]));
    5000f64.max(if x.is_nan() || x == 0.0 { 15000.0 } else { x })
}
fn request_grace_ms(cfg: &Value) -> f64 {
    20000f64.max(3.0 * eval_ms(cfg))
}
fn zero_retry_ms(cfg: &Value) -> f64 {
    10000f64.max(eval_ms(cfg))
}
fn retry_delay_ms(cfg: &Value, attempts: i32) -> f64 {
    600000f64.min(zero_retry_ms(cfg) * 2f64.powi((attempts - 1).max(0)))
}
/// `Number(x ?? d)`
use dvhub_config::js::to_number_or as num_or;
fn max_age_ms(cfg: &Value) -> f64 {
    num_or(path(Some(cfg), &["victron", "telemetryMaxAgeMs"]), 90000.0)
}

impl FloorHandoff {
    /// Node `createFloorHandoff(deps)`: lädt eine Sicherung aus dem letzten Lauf und veröffentlicht den Stand.
    pub fn new(env: &mut dyn FhEnv) -> Self {
        let mut s = Self { phase: "off", ..Self::default() };
        if env.has_store() {
            match env.store_load() {
                Ok(p) => {
                    if truthy(Some(&p)) && finite(prop(Some(&p), "savedMaxDischargeW")) {
                        let saved = to_number(prop(Some(&p), "savedMaxDischargeW"));
                        s.saved = Some(saved);
                        s.phase = "restoring";
                        s.zero_tried = true;
                        s.since = env.now();
                        s.last_reason = Some("restart".into());
                        env.log(
                            "multi_gx_handoff_restore_pending",
                            json!({"savedMaxDischargeW": num(saved), "reason": "restart"}),
                            Some("warn"),
                        );
                    }
                }
                Err(e) => env.log("multi_gx_handoff_store_error", json!({"error": e}), Some("error")),
            }
        }
        s.publish(env, None);
        s
    }

    fn saved_json(&self) -> Value {
        self.saved.map_or(Value::Null, num)
    }

    fn is_mqtt(env: &mut dyn FhEnv) -> bool {
        env.transport_type() == "mqtt"
    }

    fn field_fresh(&mut self, env: &mut dyn FhEnv, name: &str, cfg: &Value) -> bool {
        let at = path(Some(env.state()), &["victron", "fieldUpdatedAt", name]).cloned();
        if !finite(at.as_ref()) {
            return false;
        }
        let pm = env.stamp_of("victron.fieldUpdatedAt", name);
        let (wall, mono) = (env.now(), env.mono());
        self.stamps.age_ms(&format!("field:{name}"), Some(to_number(at.as_ref())), pm, wall, mono) <= max_age_ms(cfg)
    }

    fn main_max_discharge_w(&mut self, env: &mut dyn FhEnv, cfg: &Value) -> Option<f64> {
        if !self.field_fresh(env, "maxDischargeW", cfg) {
            return None;
        }
        let v = path(Some(env.state()), &["victron", "maxDischargeW"]).cloned();
        finite(v.as_ref()).then(|| to_number(v.as_ref()))
    }

    fn sent_stamp(env: &mut dyn FhEnv) -> (f64, Option<f64>) {
        let st = env.state();
        let src_key = if path(Some(st), &["victron", "fieldSourceAt", "maxDischargeW"]).is_some_and(|v| !v.is_null()) {
            "fieldSourceAt"
        } else {
            "fieldUpdatedAt"
        };
        let wall = num_or0(path(Some(st), &["victron", src_key, "maxDischargeW"]));
        (wall, env.stamp_of(&format!("victron.{src_key}"), "maxDischargeW"))
    }
    fn zero_stamp(&self) -> (f64, Option<f64>) {
        (self.zero_written_at, self.zero_written_mono)
    }
    fn restore_stamp(&self) -> (f64, Option<f64>) {
        (self.restore_written_at, self.restore_written_mono)
    }
    fn sent_after(env: &mut dyn FhEnv, written: (f64, Option<f64>)) -> bool {
        stamp_after(Self::sent_stamp(env), written)
    }
    fn exact_fresh(&self, env: &mut dyn FhEnv, cfg: &Value, after: (f64, Option<f64>)) -> bool {
        let Some(e) = self.exact else { return false };
        !e.error && stamp_after((e.at, Some(e.mono)), after) && env.mono() - e.mono <= max_age_ms(cfg)
    }
    fn lock_confirmed(&mut self, env: &mut dyn FhEnv, cfg: &Value) -> bool {
        self.zero_written
            && self.main_max_discharge_w(env, cfg) == Some(0.0)
            && Self::sent_after(env, self.zero_stamp())
            && (Self::is_mqtt(env) || (self.exact_fresh(env, cfg, self.zero_stamp()) && self.exact.is_some_and(|e| e.value == 0.0)))
    }
    fn last_write_stamp(env: &mut dyn FhEnv) -> (f64, Option<f64>) {
        let lw = path(Some(env.state()), &["schedule", "lastWrite", "maxDischargeW"]).cloned();
        let wall = num_or0(prop(lw.as_ref(), "at"));
        let mono = if truthy(lw.as_ref()) { env.stamp_of("schedule.lastWrite.maxDischargeW", "at") } else { None };
        (wall, mono)
    }

    fn observe_stamps(&mut self, env: &mut dyn FhEnv) {
        let (wall, mono) = (env.now(), env.mono());
        for name in ["soc", "maxDischargeW"] {
            let at = path(Some(env.state()), &["victron", "fieldUpdatedAt", name]).cloned();
            if finite(at.as_ref()) {
                let pm = env.stamp_of("victron.fieldUpdatedAt", name);
                self.stamps.received_mono(&format!("field:{name}"), Some(to_number(at.as_ref())), pm, wall, mono);
            }
        }
        let mg = prop(Some(env.state()), "multiGx").cloned();
        if truthy(mg.as_ref()) && env.mono_age_multigx().is_none() && finite(prop(mg.as_ref(), "updatedAt")) {
            self.stamps.received_mono("follower", Some(to_number(prop(mg.as_ref(), "updatedAt"))), None, wall, mono);
        }
    }

    /// `state.multiGxHandoff` (Node `publish(cfg)`).
    fn publish(&mut self, env: &mut dyn FhEnv, cfg: Option<&Value>) {
        let own = cfg.is_none().then(|| env.cfg());
        let cfg = cfg.or(own.as_deref()).unwrap_or(&Value::Null);
        let blocked = if self.phase == "active" {
            self.lock_confirmed(env, cfg)
        } else {
            self.phase == "restoring" && self.main_max_discharge_w(env, cfg) == Some(0.0) && Self::sent_after(env, self.restore_stamp())
        };
        let v = json!({"phase": self.phase, "savedMaxDischargeW": self.saved_json(), "since": num(self.since),
            "reason": self.last_reason, "mainDischargeBlocked": blocked});
        if let Some(o) = env.state().as_object_mut() {
            o.insert("multiGxHandoff".into(), v);
        }
    }

    fn set_phase(&mut self, env: &mut dyn FhEnv, next: &'static str, reason: &str) {
        if next == self.phase {
            return;
        }
        env.log(
            "multi_gx_handoff",
            json!({"from": self.phase, "to": next, "reason": reason, "savedMaxDischargeW": self.saved_json()}),
            None,
        );
        self.phase = next;
        self.since = env.now();
        self.last_reason = Some(reason.into());
        self.publish(env, None);
    }

    fn needs_battery(env: &mut dyn FhEnv) -> bool {
        env.battery_needed().map_or(true, |v| v == Value::Bool(true))
    }

    /// Warum die Übergabe gerade nicht erlaubt ist (Node `blocker(cfg)`).
    fn blocker(&mut self, env: &mut dyn FhEnv, cfg: &Value) -> Option<&'static str> {
        let c = Some(cfg);
        if path(c, &["multiGx", "exportHandoffAtFloor"]) != Some(&Value::Bool(true)) {
            return Some("disabled");
        }
        if !crate::multi_gx_multi_gx::resolve_multi_gx_options(c) {
            return Some("multi_gx_off");
        }
        let m = prop(c, "manufacturer");
        let m = if truthy(m) { to_js_string(m) } else { "victron".into() };
        if m != "victron" {
            return Some("manufacturer_unsupported");
        }
        if !truthy(path(c, &["controlWrite", "maxDischargeW", "enabled"])) {
            return Some("max_discharge_not_writable");
        }
        let ctrl = prop(Some(env.state()), "ctrl").cloned();
        let t = |k: &str| prop(ctrl.as_ref(), k) == Some(&Value::Bool(true));
        if t("discretionaryWritesPaused") {
            return Some("emergency_stop");
        }
        if t("forcedOff") || t("negativePriceActive") {
            return Some("export_blocked");
        }
        if Self::needs_battery(env) {
            return Some("grid_needs_battery");
        }
        if !Self::is_mqtt(env) && self.exact_unsupported {
            return Some("max_discharge_not_verifiable");
        }
        let mg = prop(Some(env.state()), "multiGx").filter(|v| truthy(Some(v))).cloned();
        let g = |k: &str| prop(mg.as_ref(), k);
        if g("online") != Some(&Value::Bool(true)) {
            return Some("follower_offline");
        }
        if !finite(g("updatedAt")) {
            return Some("follower_stale");
        }
        let age = match env.mono_age_multigx() {
            Some(a) => a,
            None => {
                let (wall, mono) = (env.now(), env.mono());
                self.stamps.age_ms("follower", Some(to_number(g("updatedAt"))), None, wall, mono)
            }
        };
        if age > FOLLOWER_MAX_AGE_MS {
            return Some("follower_stale");
        }
        let min_soc = if finite(g("minSocPct")) {
            to_number(g("minSocPct"))
        } else if finite(path(c, &["multiGx", "minSocPct"])) {
            to_number(path(c, &["multiGx", "minSocPct"]))
        } else {
            10.0
        };
        if !finite(g("socPct")) || to_number(g("socPct")) <= min_soc + 1.0 {
            return Some("follower_empty");
        }
        None
    }

    fn skip_once(&mut self, env: &mut dyn FhEnv, data: Value) {
        if !self.unknown_logged {
            self.unknown_logged = true;
            env.log("multi_gx_handoff_skipped", data, Some("warn"));
        }
    }

    fn drop_last_write(env: &mut dyn FhEnv) {
        if let Some(lw) = env.state().get_mut("schedule").and_then(|s| s.get_mut("lastWrite"))
            && truthy(Some(lw))
            && let Some(o) = lw.as_object_mut()
        {
            o.remove("maxDischargeW");
        }
    }

    /// Vom Entlade-Boden gerufen, wenn er einen Einspeise-Sollwert der Hauptanlage auf 0 setzen würde (Node
    /// `onFloorHold({target, requested, original, source})`). Liefert den Sollwert, der stattdessen durchgehen darf.
    pub fn on_floor_hold(&mut self, env: &mut dyn FhEnv, req: &Value) -> Option<f64> {
        self.observe_stamps(env);
        let r = Some(req);
        let requested = prop(r, "requested");
        let original = prop(r, "original").or(requested);
        let source = prop(r, "source");
        if prop(r, "target") != Some(&json!("gridSetpointW")) || !finite(requested) || to_number(requested) >= 0.0 {
            return None;
        }
        if !is_handoff_request(source, original) {
            return None;
        }
        let cfg = env.cfg();
        if self.blocker(env, &cfg).is_some() {
            return None;
        }
        let src = source.and_then(Value::as_str).unwrap_or("");
        if (src == "manual_override_persistent" || src == "api_manual_write")
            && path(Some(env.state()), &["schedule", "manualOverride", "gridSetpointW", "persistent"]) == Some(&Value::Bool(true))
        {
            let floor = num_or(path(Some(&cfg), &["schedule", "manualOverrideMinSocPct"]), 10.0);
            let soc = to_number(path(Some(env.state()), &["victron", "soc"]));
            if !soc.is_finite() || soc <= floor {
                return None;
            }
        }
        self.last_request_mono = Some(env.mono());
        let current = self.main_max_discharge_w(env, &cfg);
        match self.phase {
            "off" => {
                if path(Some(env.state()), &["ctrl", "_peakShaving", "discharge", "phase"]) == Some(&json!("lifted")) {
                    return None;
                }
                let Some(current) = current else {
                    self.skip_once(env, json!({"reason": "max_discharge_unknown"}));
                    return None;
                };
                let lws = Self::last_write_stamp(env);
                if !Self::sent_after(env, lws) {
                    return None;
                }
                let mut base = current;
                let mqtt = Self::is_mqtt(env);
                if !mqtt {
                    if self.exact_unsupported {
                        self.skip_once(env, json!({"reason": "max_discharge_not_verifiable"}));
                        return None;
                    }
                    if current == 0.0 {
                        self.exact_wanted_mono = Some(env.mono());
                        let lws = Self::last_write_stamp(env);
                        if !self.exact_fresh(env, &cfg, lws) {
                            return None;
                        }
                        let ev = self.exact.map_or(f64::NAN, |e| e.value);
                        base = if ev < 0.0 { -1.0 } else { ev };
                    }
                }
                self.unknown_logged = false;
                if base == 0.0 && !mqtt {
                    self.skip_once(env, json!({"reason": "max_discharge_locked"}));
                    return None;
                }
                let snapshot = if base >= 0.0 { base } else { -1.0 };
                if let Some(err) = max_discharge_bounds_error(snapshot) {
                    self.skip_once(env, json!({"reason": "saved_value_not_restorable", "maxDischargeW": num(snapshot), "error": err}));
                    return None;
                }
                self.saved = Some(snapshot);
                self.zero_written = false;
                self.zero_tried = false;
                if env.has_store() {
                    let at = env.now();
                    if let Err(e) = env.store_save(&json!({"savedMaxDischargeW": num(snapshot), "at": num(at)})) {
                        env.log("multi_gx_handoff_store_error", json!({"error": e}), Some("error"));
                        self.saved = None;
                        return None;
                    }
                }
                self.last_zero_mono = None;
                self.zero_attempts = 0;
                self.set_phase(env, "arming", "floor_export_request");
                None
            }
            "restoring" => {
                self.zero_written = false;
                self.zero_written_at = 0.0;
                self.zero_written_mono = None;
                self.last_zero_mono = None;
                self.zero_attempts = 0;
                self.restore_written_at = 0.0;
                self.restore_written_mono = None;
                self.last_restore_mono = None;
                self.restore_attempts = 0;
                self.set_phase(env, "arming", "floor_export_request");
                None
            }
            _ => {
                if self.lock_confirmed(env, &cfg) {
                    if self.phase == "arming" {
                        self.set_phase(env, "active", "main_discharge_blocked");
                    }
                    return Some(math_round(to_number(requested)));
                }
                if self.phase == "active" {
                    if current.is_some_and(|c| c != 0.0) {
                        self.zero_written = false;
                    }
                    self.set_phase(env, "arming", "main_discharge_not_blocked");
                }
                None
            }
        }
    }

    async fn read_exact(&mut self, env: &mut dyn FhEnv) {
        let mqtt = Self::is_mqtt(env);
        if mqtt || !env.has_read_exact() {
            if !mqtt {
                self.exact_unsupported = true;
            }
            return;
        }
        match env.read_exact().await {
            Ok(r) => {
                if truthy(prop(Some(&r), "unsupported")) {
                    self.exact_unsupported = true;
                    self.exact = None;
                    return;
                }
                if truthy(Some(&r)) && finite(prop(Some(&r), "value")) {
                    self.exact = Some(Exact { value: to_number(prop(Some(&r), "value")), at: env.now(), mono: env.mono(), error: false });
                }
            }
            Err(e) => {
                if !self.exact.is_some_and(|x| x.error) {
                    env.log("multi_gx_handoff_read_error", json!({"error": e}), Some("warn"));
                }
                self.exact = self.exact.map(|x| Exact { error: true, ..x });
            }
        }
    }

    /// Jeder Auswertungstakt (Node `maintain(applyControlTarget)`; Schreiben über [`FhEnv::apply`]).
    pub async fn maintain(&mut self, env: &mut dyn FhEnv) {
        self.observe_stamps(env);
        let cfg = env.cfg();
        let armed = self.phase == "arming" || self.phase == "active";
        if !self.exact_unsupported
            && (armed || (self.phase == "off" && self.exact_wanted_mono.is_some_and(|w| env.mono() - w <= request_grace_ms(&cfg))))
        {
            self.read_exact(env).await;
        }
        if self.phase == "arming" || self.phase == "active" {
            if let Some(why) = self.blocker(env, &cfg) {
                self.set_phase(env, "restoring", why);
            } else if self.last_request_mono.is_none_or(|l| env.mono() - l > request_grace_ms(&cfg)) {
                self.set_phase(env, "restoring", "no_export_request");
            }
        }
        if self.phase == "arming" {
            let current = self.main_max_discharge_w(env, &cfg);
            if self.zero_written && current.is_some_and(|c| c != 0.0) && Self::sent_after(env, self.zero_stamp()) {
                self.zero_written = false;
            }
            if self.zero_written
                && !Self::is_mqtt(env)
                && self.exact_fresh(env, &cfg, self.zero_stamp())
                && self.exact.is_some_and(|e| e.value != 0.0)
            {
                self.zero_written = false;
            }
            if !self.zero_written && self.last_zero_mono.is_none_or(|l| env.mono() - l >= retry_delay_ms(&cfg, self.zero_attempts)) {
                self.last_zero_mono = Some(env.mono());
                self.zero_attempts += 1;
                Self::drop_last_write(env);
                self.zero_tried = true;
                let gate = self.is_stop_restore(0.0);
                let res = env.apply("maxDischargeW", 0.0, "multi_gx_handoff", gate).await;
                if truthy(prop(Some(&res), "ok")) && !truthy(prop(Some(&res), "skipped")) {
                    self.zero_written = true;
                    self.zero_written_at = env.now();
                    self.zero_written_mono = Some(env.mono());
                }
            }
        }
        let paused = path(Some(env.state()), &["ctrl", "discretionaryWritesPaused"]) == Some(&Value::Bool(true));
        if !paused {
            self.stop_restore_used = false;
        }
        if self.phase == "restoring" {
            let Some(saved) = self.saved.filter(|s| s.is_finite()) else {
                self.finish(env, "restored");
                return;
            };
            if !self.zero_tried {
                self.finish(env, "not_locked");
                return;
            }
            let floor = num_or(path(Some(&cfg), &["optimizer", "hardFloorSocPct"]), 5.0);
            let soc = path(Some(env.state()), &["victron", "soc"]).cloned();
            let soc_ok = self.field_fresh(env, "soc", &cfg)
                && finite(soc.as_ref())
                && path(Some(env.state()), &["victron", "freeze", "active"]) != Some(&Value::Bool(true))
                && path(Some(env.state()), &["victron", "sourceMismatch", "active"]) != Some(&Value::Bool(true));
            let socn = to_number(soc.as_ref());
            let above_hard = soc_ok && socn > floor;
            let restore_above = (floor + RESTORE_HYSTERESIS_PCT).min((floor + 100.0) / 2.0);
            let above_floor = soc_ok && (socn > restore_above || (above_hard && Self::needs_battery(env)));
            let confirmed = self.restore_written_at > 0.0
                && self.main_max_discharge_w(env, &cfg) == Some(saved)
                && Self::sent_after(env, self.restore_stamp());
            if paused {
                if confirmed {
                    self.finish(env, "restored");
                    return;
                }
                if !self.stop_restore_used {
                    self.stop_restore_used = true;
                    if !above_hard {
                        env.log(
                            "multi_gx_handoff_stop_deferred",
                            json!({"savedMaxDischargeW": num(saved), "soc": if finite(soc.as_ref()) { num(socn) } else { Value::Null },
                                "floorPct": num(floor), "reason": if soc_ok { "below_hard_floor" } else { "soc_unknown" }}),
                            Some("warn"),
                        );
                        self.publish(env, Some(&cfg));
                        return;
                    }
                    Self::drop_last_write(env);
                    self.stop_restore_value = Some(saved);
                    let gate = self.is_stop_restore(saved);
                    let res = env.apply("maxDischargeW", saved, "multi_gx_handoff_stop", gate).await;
                    self.stop_restore_value = None;
                    self.note_restore(env, &res, saved);
                    let ok = truthy(prop(Some(&res), "ok"));
                    let err = prop(Some(&res), "error").filter(|e| truthy(Some(e))).cloned().unwrap_or(Value::Null);
                    env.log(
                        "multi_gx_handoff_stop_restore",
                        json!({"savedMaxDischargeW": num(saved), "ok": prop(Some(&res), "ok") == Some(&Value::Bool(true)), "error": err}),
                        Some(if ok { "info" } else { "warn" }),
                    );
                }
                self.publish(env, Some(&cfg));
                return;
            }
            if above_floor {
                if confirmed {
                    self.finish(env, "restored");
                    return;
                }
                if self.last_restore_mono.is_none_or(|l| env.mono() - l >= retry_delay_ms(&cfg, self.restore_attempts)) {
                    self.last_restore_mono = Some(env.mono());
                    self.restore_attempts += 1;
                    if self.restore_attempts == 4 {
                        env.log(
                            "multi_gx_handoff_restore_unconfirmed",
                            json!({"savedMaxDischargeW": num(saved), "attempts": self.restore_attempts}),
                            Some("warn"),
                        );
                    }
                    Self::drop_last_write(env);
                    let gate = self.is_stop_restore(saved);
                    let res = env.apply("maxDischargeW", saved, "multi_gx_handoff_restore", gate).await;
                    self.note_restore(env, &res, saved);
                }
            }
        }
        self.publish(env, Some(&cfg));
    }

    fn note_restore(&mut self, env: &mut dyn FhEnv, res: &Value, saved: f64) {
        let lw = path(Some(env.state()), &["schedule", "lastWrite", "maxDischargeW"]).cloned();
        if truthy(prop(Some(res), "ok"))
            && !truthy(prop(Some(res), "skipped"))
            && truthy(lw.as_ref())
            && to_number(prop(lw.as_ref(), "value")) == saved
        {
            self.restore_written_at = env.now();
            self.restore_written_mono = Some(env.mono());
        }
    }

    fn finish(&mut self, env: &mut dyn FhEnv, reason: &str) {
        if env.has_store()
            && let Err(e) = env.store_clear()
        {
            env.log("multi_gx_handoff_store_error", json!({"error": e}), Some("error"));
        }
        let restored = self.saved_json();
        self.saved = None;
        self.zero_written = false;
        self.zero_written_at = 0.0;
        self.zero_written_mono = None;
        self.zero_tried = false;
        self.restore_written_at = 0.0;
        self.restore_written_mono = None;
        self.last_restore_mono = None;
        self.restore_attempts = 0;
        self.zero_attempts = 0;
        self.set_phase(env, "off", reason);
        if reason == "restored" {
            env.log("multi_gx_handoff_restored", json!({"maxDischargeW": restored}), None);
        }
    }

    /// Not-Halt-Tor: wahr nur während des einen Rückschreibversuchs und nur für den gesicherten Wert.
    pub fn is_stop_restore(&self, value: f64) -> bool {
        self.stop_restore_value.is_some_and(|s| value.is_finite() && value == s)
    }

    /// Node `status()`.
    pub fn status(&self) -> Value {
        json!({"phase": self.phase, "savedMaxDischargeW": self.saved_json(), "since": num(self.since), "reason": self.last_reason})
    }
}
