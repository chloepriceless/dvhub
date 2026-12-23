//! Abspielen aufgezeichneter Node-Sitzungen (battery-core-Vektoren): Abhängigkeiten und Vertrag-A-Treiber werden
//! aus der Aufzeichnung bedient — in derselben Reihenfolge, mit denselben Argumenten (`dvhub_vectors::same`).

#![allow(dead_code)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::{AMethod, CoreDeps, Dep, DriverA, Io, Lv};
use dvhub_actuators::js::{JsError, JsResult};
use dvhub_vectors::{Ext, Outcome, diff, same};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

/// Aufgezeichnete Außenaufrufe eines Ereignisses, der Reihe nach abgerufen.
#[derive(Default)]
pub struct Tape {
    ext: Vec<Ext>,
    pos: usize,
    /// Erste Abweichung (danach liefert das Band nur noch Leerwerte).
    pub error: Option<String>,
    pub where_: String,
}

impl Tape {
    pub fn load(&mut self, where_: &str, ext: &[Ext]) {
        self.ext = ext.to_vec();
        self.pos = 0;
        self.where_ = where_.to_string();
    }

    /// Nächster Eintrag muss dieser Rückruf mit diesen Argumenten sein.
    pub fn take(&mut self, label: &str, args: &[Value]) -> Outcome {
        if self.error.is_some() {
            return Outcome::Returns(Value::Null);
        }
        while matches!(self.ext.get(self.pos), Some(Ext::Call { .. } | Ext::Clock { .. })) {
            self.pos += 1;
        }
        match self.ext.get(self.pos) {
            // `state:callback`: ein nach dem Bau in `deps` eingesetzter Rückruf (Test setzt `r.deps.feedInBlocked = …`)
            // ist ohne Etikett aufgezeichnet („?“).
            Some(Ext::Callback { label: l, args: a, outcome, .. }) if l == label || (l == "?" && label == "0.deps.feedInBlocked") => {
                self.pos += 1;
                if a.len() != args.len() || !a.iter().zip(args).all(|(p, q)| same(p, q)) {
                    let d =
                        a.iter().zip(args).find_map(|(p, q)| diff(p, q)).unwrap_or_else(|| format!("Anzahl {} ≠ {}", a.len(), args.len()));
                    self.error = Some(format!(
                        "{} #{}: {label} mit anderen Argumenten (aufgezeichnet ↔ Rust): {d}\n  aufgezeichnet: {}\n  Rust:          {}",
                        self.where_,
                        self.pos - 1,
                        trunc(&Value::Array(a.clone())),
                        trunc(&Value::Array(args.to_vec()))
                    ));
                }
                outcome.clone()
            }
            other => {
                self.error = Some(format!(
                    "{} #{}: Rust ruft {label}({}), aufgezeichnet: {}",
                    self.where_,
                    self.pos,
                    trunc(&Value::Array(args.to_vec())),
                    other.map_or("— (Ende)".to_string(), |e| trunc_s(&format!("{e:?}")))
                ));
                Outcome::Returns(Value::Null)
            }
        }
    }

    /// Alles verbraucht?
    pub fn rest(&self) -> Option<String> {
        let rest: Vec<_> = self.ext[self.pos.min(self.ext.len())..].iter().filter(|e| matches!(e, Ext::Callback { .. })).collect();
        (!rest.is_empty()).then(|| format!("{}: aufgezeichnet, aber nicht abgerufen: {}", self.where_, trunc_s(&format!("{:?}", rest[0]))))
    }
}

fn trunc(v: &Value) -> String {
    trunc_s(&v.to_string())
}
fn trunc_s(s: &str) -> String {
    let s: String = s.chars().take(700).collect();
    s
}

/// Ausgang → Rust-Ergebnis (`$promise` aufgelöst, `$undefined` → null).
pub fn outcome_value(o: Outcome) -> JsResult<Value> {
    match o {
        Outcome::Throws(v) => Err(JsError::from_value(&v)),
        Outcome::Pending => Ok(Value::Null),
        Outcome::Returns(v) => {
            if let Some(p) = v.get("$promise") {
                if let Some(r) = p.get("resolved") {
                    return Ok(plain(r));
                }
                if let Some(e) = p.get("rejected") {
                    return Err(JsError::from_value(e));
                }
            }
            Ok(plain(&v))
        }
    }
}

fn plain(v: &Value) -> Value {
    if dvhub_vectors::is_undefined(v) { Value::Null } else { v.clone() }
}

pub type SharedTape = Arc<Mutex<Tape>>;

fn lock(t: &SharedTape) -> std::sync::MutexGuard<'_, Tape> {
    t.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Aufgezeichnete `deps`.
pub struct RecordedDeps {
    pub tape: SharedTape,
    pub has: Vec<String>,
    pub persistent: bool,
}

impl RecordedDeps {
    /// `late_feed_in`: die Sitzung enthält den nachträglich gesetzten Rückruf „?“ (= `feedInBlocked`).
    pub fn from_args(deps: &Value, tape: SharedTape, late_feed_in: bool) -> Self {
        let m = deps.as_object().cloned().unwrap_or_default();
        let mut has: Vec<String> = m.iter().filter(|(_, v)| !dvhub_vectors::is_undefined(v)).map(|(k, _)| k.clone()).collect();
        if late_feed_in {
            has.push("feedInBlocked".into());
        }
        let persistent = m.get("store").and_then(|s| s.get("persistent")) != Some(&Value::Bool(false));
        Self { tape, has, persistent }
    }
    fn call(&self, name: &str, args: &[Value]) -> JsResult<Value> {
        let o = lock(&self.tape).take(&format!("0.deps.{name}"), args);
        outcome_value(o)
    }
    fn num(&self, name: &str) -> f64 {
        self.call(name, &[]).ok().and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
    }
}

#[async_trait]
impl CoreDeps for RecordedDeps {
    fn has(&self, d: Dep) -> bool {
        let k = match d {
            Dep::Now => "now",
            Dep::MonoNow => "monoNow",
            Dep::GetCfg => "getCfg",
            Dep::IsHalted => "isHalted",
            Dep::Telemetry => "telemetry",
            Dep::FeedInBlocked => "feedInBlocked",
            Dep::ChargeBlocked => "chargeBlocked",
            Dep::PushLog => "pushLog",
            Dep::Read => "read",
            Dep::Submit => "submit",
            Dep::Store => "store",
        };
        self.has.iter().any(|h| h == k)
    }
    fn now(&self) -> f64 {
        self.num("now")
    }
    fn mono_now(&self) -> f64 {
        self.num("monoNow")
    }
    fn get_cfg(&self) -> dvhub_core::SharedConfig {
        self.call("getCfg", &[]).unwrap_or(Value::Null).into()
    }
    fn is_halted(&self) -> JsResult<Value> {
        self.call("isHalted", &[])
    }
    async fn telemetry(&self, opts: Value) -> JsResult<Value> {
        self.call("telemetry", &[opts])
    }
    fn feed_in_blocked(&self) -> JsResult<Value> {
        self.call("feedInBlocked", &[])
    }
    fn charge_blocked(&self) -> JsResult<Value> {
        self.call("chargeBlocked", &[])
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        let mut args = vec![Value::String(event.into()), data];
        match level {
            Lv::Omit => {}
            Lv::Undef => args.push(json!({"$undefined": true})),
            l => args.push(Value::String(l.as_str().unwrap_or_default().into())),
        }
        let _ = self.call("pushLog", &args);
    }
    async fn read(&self, fc: Value, address: Value, count: Value, unit_id: Value) -> JsResult<Value> {
        self.call("read", &[fc, address, count, unit_id])
    }
    async fn submit(&self, op: Value) -> JsResult<Value> {
        self.call("submit", &[op])
    }
    fn store_load(&self) -> JsResult<Value> {
        self.call("store.load", &[])
    }
    fn store_save(&self, v: Value) -> JsResult<()> {
        self.call("store.save", &[v]).map(|_| ())
    }
    fn store_persistent(&self) -> bool {
        self.persistent
    }
}

/// Aufgezeichneter Vertrag-A-Treiber.
pub struct RecordedDriverA {
    pub tape: SharedTape,
    pub obj: Map<String, Value>,
    pub io_desc: Value,
}

impl RecordedDriverA {
    pub fn new(driver: &Value, name: &str, deps: &Value, tape: SharedTape) -> Self {
        let mut d = deps.as_object().cloned().unwrap_or_default();
        d.retain(|_, v| !dvhub_vectors::is_undefined(v));
        let mono = if d.contains_key("monoNow") { "0.deps.monoNow" } else { "0.deps.now" };
        let persistent = d.contains_key("store") && d.get("store").and_then(|s| s.get("persistent")) != Some(&Value::Bool(false));
        let io_desc = json!({
            "cfg": {"$fn": "cfg"}, "lastCommand": {"$fn": "lastCommand"}, "lastKnownCommand": {"$fn": "lastKnownCommand"},
            "log": {"$fn": "log"}, "monoNow": {"$cb": mono}, "name": name, "now": {"$cb": "0.deps.now"},
            "persistent": persistent, "read": {"$fn": "read"}, "write": {"$fn": "write"}
        });
        Self { tape, obj: driver.as_object().cloned().unwrap_or_default(), io_desc }
    }
    fn call(&self, name: &str, args: Vec<Value>) -> JsResult<Value> {
        let o = lock(&self.tape).take(&format!("0.driver.{name}"), &args);
        outcome_value(o)
    }
    fn flag(&self, k: &str) -> bool {
        self.obj.get(k) == Some(&Value::Bool(true))
    }
}

#[async_trait]
impl DriverA for RecordedDriverA {
    fn label(&self) -> String {
        self.obj.get("label").and_then(Value::as_str).unwrap_or_default().to_string()
    }
    fn defaults(&self) -> Value {
        self.obj.get("defaults").cloned().unwrap_or_else(|| json!({}))
    }
    fn has(&self, m: AMethod) -> bool {
        let k = match m {
            AMethod::ReadInfo => "readInfo",
            AMethod::Decide => "decide",
            AMethod::ChangeDue => "changeDue",
            AMethod::NoteAttempt => "noteAttempt",
            AMethod::Keepalive => "keepalive",
            AMethod::KeepaliveEveryMs => "keepaliveEveryMs",
            AMethod::Verify => "verify",
            AMethod::ExitOwn => "exitOwn",
            AMethod::Restore => "restore",
            AMethod::Cleanup => "cleanup",
        };
        self.obj.contains_key(k)
    }
    fn persist_command(&self) -> bool {
        self.flag("persistCommand")
    }
    fn verify_needs_command(&self) -> bool {
        self.flag("verifyNeedsCommand")
    }
    fn update_refreshes_watchdog(&self) -> bool {
        self.flag("updateRefreshesWatchdog")
    }
    async fn read_info(&self, _io: &Io, ctx: Value) -> JsResult<Value> {
        self.call("readInfo", vec![self.io_desc.clone(), ctx])
    }
    async fn probe(&self, _io: &Io, ctx: Value) -> JsResult<Value> {
        self.call("probe", vec![self.io_desc.clone(), ctx])
    }
    async fn enter(&self, _io: &Io, decision: &mut Value, ctx: Value) -> JsResult<Value> {
        self.call("enter", vec![self.io_desc.clone(), decision.clone(), ctx])
    }
    async fn update(&self, _io: &Io, decision: &mut Value, prev: Value, ctx: Value) -> JsResult<Value> {
        self.call("update", vec![self.io_desc.clone(), decision.clone(), prev, ctx])
    }
    async fn keepalive(&self, _io: &Io, ctx: Value) -> JsResult<Value> {
        self.call("keepalive", vec![self.io_desc.clone(), ctx])
    }
    fn keepalive_every_ms(&self, opts: &Value) -> JsResult<Value> {
        self.call("keepaliveEveryMs", vec![opts.clone()])
    }
    async fn exit(&self, _io: &Io, ctx: Value) -> JsResult<Value> {
        self.call("exit", vec![self.io_desc.clone(), ctx])
    }
    async fn exit_own(&self, _io: &Io, ctx: Value) -> JsResult<Value> {
        self.call("exitOwn", vec![self.io_desc.clone(), ctx])
    }
    async fn verify(&self, _io: &Io, expected: Value, ctx: Value) -> JsResult<Value> {
        self.call("verify", vec![self.io_desc.clone(), expected, ctx])
    }
    async fn restore(&self, _io: &Io, pr: Value) -> JsResult<Value> {
        self.call("restore", vec![self.io_desc.clone(), pr])
    }
    async fn cleanup(&self, _io: &Io, saved: Value, cmd: Value) -> JsResult<Value> {
        self.call("cleanup", vec![self.io_desc.clone(), saved, cmd])
    }
    fn decide(&self, _io: &Io, args: Value) -> JsResult<Value> {
        let mut a = args.as_object().cloned().unwrap_or_default();
        a.insert("log".into(), json!({"$fn": "log"}));
        self.call("decide", vec![Value::Object(a)])
    }
    fn change_due(&self, next: &Value, prev: &Value, ctx: Value) -> JsResult<Value> {
        self.call("changeDue", vec![next.clone(), prev.clone(), ctx])
    }
    fn note_attempt(&self, known: &Value, decision: &Value) -> JsResult<Value> {
        self.call("noteAttempt", vec![known.clone(), decision.clone()])
    }
}
