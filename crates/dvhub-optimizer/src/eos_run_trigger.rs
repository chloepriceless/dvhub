//! Lauf-Auslöser (Node `services/optimizer/eos-run-trigger.js` @84694cce): DVhub stößt jeden EOS-Lauf selbst an –
//! zur vollen Taktgrenze (+2 s), bei Anstößen (`kick`, höchstens alle 2 min, Neuplan-Anlässe werden nachgeholt) und
//! nach heilbarem Datenmangel (Selbstheilung mit 5 min Abkühlung). Je Lauf: Vorbereitung (Prognose-Push), Prüfung
//! vor dem Lauf, Ladestand, `POST /v1/optimize` mit Warmstart, Prüfung nach dem Lauf, Dauer-Statistik in
//! `state.optimizer.eosRun`.
//!
//! Zeitgeber: statt `setTimeout` hält der Auslöser zwei Fälligkeiten (Taktgrenze, nachgeholter Neuplan) mit
//! fortlaufender Kennung; der Dienst schläft bis zur nächsten ([`RunTrigger::next_due`]) und ruft
//! [`RunTrigger::fire`]. Golden-Fälle: `testdata/gen-run-trigger.mjs` (eingespielte Uhr und Zeitgeber in Node, gleiche
//! Schritte in Rust, Spur verglichen).

#![allow(clippy::neg_cmp_op_on_partial_ord)] // JS `!(x > 0)` gilt auch für NaN

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::jsv::{round, truthy};
use dvhub_config::js::to_number;

pub const EOS_RUN_TIMEOUT_MS: f64 = 3.0 * 3_600_000.0;
pub const EOS_RUN_BOUNDARY_OFFSET_MS: f64 = 2_000.0;
pub const EOS_RUN_KICK_MIN_GAP_MS: f64 = 120_000.0;
pub const EOS_RUN_DURATION_WINDOW: usize = 8;
pub const EOS_RUN_STARTUP_GRACE_MS: f64 = 60.0 * 60_000.0;
pub const EOS_SELF_HEAL_COOLDOWN_MS: f64 = 5.0 * 60_000.0;
pub const PLAN_MATCH_SLACK_MS: f64 = 120_000.0;

fn re_any(e: &str, words: &[&str]) -> bool {
    words.iter().any(|w| e.contains(w))
}

/// Wortgrenze vor/nach `w` in `e` (ASCII-`\b` wie JS ohne `u`-Flag).
fn word(e: &str, w: &str) -> bool {
    let wc = word_char;
    let mut from = 0;
    while let Some(i) = e[from..].find(w) {
        let s = from + i;
        let end = s + w.len();
        if !wc(e[..s].chars().next_back()) && !wc(e[end..].chars().next()) {
            return true;
        }
        from = s + 1;
    }
    false
}

fn word_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// JS `/\btimed?\s*out\b|\btimeout\b/i` (Eingabe schon klein).
fn timeout_word(e: &str) -> bool {
    if word(e, "timeout") {
        return true;
    }
    let mut i = 0;
    while let Some(p) = e[i..].find("time") {
        let s = i + p;
        i = s + 1;
        if word_char(e[..s].chars().next_back()) {
            continue;
        }
        let k = s + 4;
        if (e[k..].starts_with('d') && ws_out(e, k + 1)) || ws_out(e, k) {
            return true;
        }
    }
    false
}

/// `\s*out\b` ab Byte `k`.
fn ws_out(e: &str, k: usize) -> bool {
    let rest = e[k..].trim_start_matches(char::is_whitespace);
    rest.starts_with("out") && !word_char(rest[3..].chars().next())
}

/// Node `isRecoverableDataGap(error)`: heilbarer Datenmangel (Selbstheilung), nicht Netz/Zeitüberschreitung.
pub fn is_recoverable_data_gap(error: Option<&Value>) -> bool {
    let Some(Value::String(e)) = error else { return false };
    if e.is_empty() {
        return false;
    }
    let l = e.to_lowercase();
    if ["econnrefused", "econnreset", "etimedout", "enotfound", "ehostunreach", "epipe"].iter().any(|w| word(&l, w)) {
        return false;
    }
    if timeout_word(&l) {
        return false;
    }
    if l.contains("missing or invalid pv within the control horizon") || l.contains("configure an inverter") {
        return true;
    }
    if l.contains("no_solution")
        && (re_any(&l, &["missing", "invalid", "within the control horizon", "configure", "provider", "inverter"]) || no_data(&l))
    {
        return true;
    }
    false
}

/// `/no\s+(pv|load|price|forecast|data)/`.
fn no_data(l: &str) -> bool {
    let mut i = 0;
    while let Some(p) = l[i..].find("no") {
        let s = i + p;
        i = s + 1;
        let after = &l[s + 2..];
        let rest = after.trim_start_matches(char::is_whitespace);
        if rest.len() < after.len() && ["pv", "load", "price", "forecast", "data"].iter().any(|w| rest.starts_with(w)) {
            return true;
        }
    }
    false
}

/// Node `dvhubTriggersEosRuns(cfg)`: dort stellt `optimizer.eosStartAfterPreviousRun=true` den EMS-Takt des externen GENETIC-EOS
/// an und DVhub startet keine Läufe. Der Kern im Prozess rechnet nur auf Anstoß (`/v1/optimize`); die Einstellung würde
/// hier jeden Lauf verhindern (S13-Planer P1, Abweichung S13-P1h): DVhub stößt immer selbst an.
pub fn dvhub_triggers_eos_runs(_cfg: &Value) -> bool {
    true
}

/// Node `planControlFor(lastPlanControl, generatedAtMs)`.
pub fn plan_control_for(c: Option<&Value>, generated_at_ms: f64) -> Value {
    let Some(c) = c.filter(|c| truthy(Some(c))) else { return Value::Null };
    if !generated_at_ms.is_finite() {
        return Value::Null;
    }
    let started = to_number(c.get("runStartedAt"));
    let done = to_number(c.get("runDoneAt"));
    if !(generated_at_ms >= started - PLAN_MATCH_SLACK_MS && generated_at_ms <= done + PLAN_MATCH_SLACK_MS) {
        return Value::Null;
    }
    let mut out = c.as_object().cloned().unwrap_or_default();
    for k in ["runStartedAt", "runDoneAt", "at"] {
        out.remove(k);
    }
    Value::Object(out)
}

/// Node `nextBoundaryMs(nowMs, intervalMs)`.
pub fn next_boundary_ms(now_ms: f64, interval_ms: f64) -> f64 {
    ((now_ms / interval_ms).floor() + 1.0) * interval_ms
}

/// Ergebnis von [`align_start_solution`].
#[derive(Debug, Clone, PartialEq)]
pub struct Aligned {
    pub genes: Vec<Value>,
    pub start_ms: f64,
    pub blocks: usize,
    pub elapsed_slots: i64,
}

impl Aligned {
    pub fn to_json(&self) -> Value {
        json!({"genes": self.genes, "startMs": self.start_ms, "blocks": self.blocks, "elapsedSlots": self.elapsed_slots})
    }
}

/// Node `alignStartSolution({genes, geneStartMs, previousSlots, currentSlots, slotMs, runStartMs})`.
pub fn align_start_solution(
    genes: Option<&Value>,
    gene_start_ms: f64,
    previous: Option<&Value>,
    current: Option<&Value>,
    slot_ms: f64,
    run_start_ms: f64,
) -> Option<Aligned> {
    let genes = genes?.as_array()?;
    if !genes.iter().all(|g| g.as_f64().is_some_and(f64::is_finite)) {
        return None;
    }
    let p = to_number(previous).trunc();
    let n = to_number(current).trunc();
    if !(p > 0.0) || !(n > 0.0) || !(slot_ms > 0.0) {
        return None;
    }
    if !gene_start_ms.is_finite() || !run_start_ms.is_finite() {
        return None;
    }
    let (p, n) = (p as usize, n as usize);
    let l = genes.len();
    let blocks = if l >= p && l < 2 * p {
        1
    } else if l >= 2 * p && l < 3 * p {
        2
    } else {
        return None;
    };
    let elapsed = ((run_start_ms - gene_start_ms) / slot_ms).floor();
    if elapsed < 0.0 || elapsed >= p as f64 {
        return None;
    }
    let e = elapsed as usize;
    let mut out = Vec::new();
    for b in 0..blocks {
        let mut block: Vec<Value> = genes[b * p + e..(b + 1) * p].to_vec();
        while block.len() < n {
            let last = block.last().cloned().unwrap_or(Value::Null);
            block.push(last);
        }
        out.extend(block.into_iter().take(n));
    }
    out.extend(genes[blocks * p..].iter().cloned());
    Some(Aligned { genes: out, start_ms: gene_start_ms + elapsed * slot_ms, blocks, elapsed_slots: e as i64 })
}

/// Abhängigkeiten des Auslösers (Node-Optionen von `createEosRunTrigger`). Fehler = Node `throw` (Text der Meldung).
#[async_trait]
pub trait RunDeps: Send + Sync {
    /// `Date.now()`.
    fn now(&self) -> f64;
    fn is_active(&self) -> bool;
    fn interval_sec(&self) -> Value;
    fn slot_sec(&self) -> Value;
    fn horizon_hours(&self) -> Value;
    /// `getControlInfo()`; `Err` = wirft (→ `null`).
    fn control_info(&self) -> Result<Value, String> {
        Ok(Value::Null)
    }
    fn has_prepare(&self) -> bool {
        true
    }
    async fn prepare_run(&self) -> Result<Value, String>;
    fn has_verify_before(&self) -> bool {
        true
    }
    async fn verify_before_run(&self) -> Result<Value, String>;
    async fn collect_soc(&self) -> Result<Value, String>;
    async fn post_optimize(&self, body: Value, timeout_ms: f64) -> Result<Value, String>;
    fn has_verify_after(&self) -> bool {
        true
    }
    async fn verify_after_run(&self, run: Value) -> Result<Value, String>;
    async fn on_solution(&self) -> Result<(), String> {
        Ok(())
    }
    /// `eosStatus()` (Monitor-Status oder `null`).
    fn eos_status(&self) -> Value {
        Value::Null
    }
    fn has_recover(&self) -> bool {
        true
    }
    /// `recoverEosState(reason)` – wird nicht abgewartet (Node: Promise ohne `await`).
    fn recover(&self, reason: &str);
    /// `state.optimizer.eosRun = {...eosRun, ...patch}`.
    fn publish(&self, patch: Map<String, Value>);
    fn log(&self, kind: &str, data: Value);
    /// Spur der Zeitgeber (Tests).
    fn timer_set(&self, _id: u64, _ms: f64) {}
    fn timer_clear(&self, _id: u64) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerKind {
    Boundary,
    Pending,
}

#[derive(Debug, Clone, Copy)]
struct Timer {
    id: u64,
    at: f64,
}

#[derive(Debug, Clone)]
struct LastStart {
    genes: Vec<Value>,
    start_ms: f64,
    slots: f64,
}

#[derive(Debug, Default)]
struct Core {
    running: bool,
    stopped: bool,
    in_flight: bool,
    last_attempt_at: f64,
    finished_runs: u64,
    last_start: Option<LastStart>,
    durations: VecDeque<f64>,
    control_h: VecDeque<Option<f64>>,
    last_self_heal_at: f64,
    self_heal_pending: Option<(String, Value)>,
    pending_replan: Option<String>,
    pending_timer: Option<Timer>,
    boundary_timer: Option<Timer>,
    timer_seq: u64,
}

/// Der Lauf-Auslöser.
pub struct RunTrigger {
    started_at: f64,
    timeout_ms: f64,
    core: Mutex<Core>,
}

fn obj(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn skipped(s: &str) -> Value {
    json!({"ok": false, "skipped": s})
}

/// JS `a || b` für Fehlertexte.
fn or_text(v: Option<&Value>, d: &str) -> Value {
    v.filter(|x| truthy(Some(x))).cloned().unwrap_or_else(|| json!(d))
}

fn err_value(e: &str) -> Value {
    json!(e)
}

/// `Object.keys(x).length > 0` für einen wahren Wert.
fn has_keys(v: &Value) -> bool {
    match v {
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::String(s) => !s.is_empty(),
        _ => false,
    }
}

impl RunTrigger {
    pub fn new(now_ms: f64) -> Self {
        Self::with_timeout(now_ms, EOS_RUN_TIMEOUT_MS)
    }

    pub fn with_timeout(now_ms: f64, timeout_ms: f64) -> Self {
        Self { started_at: now_ms, timeout_ms, core: Mutex::new(Core::default()) }
    }

    fn core(&self) -> std::sync::MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `isRunning()`.
    pub fn is_running(&self) -> bool {
        self.core().in_flight
    }

    /// `lastStartSolution()` → `{genes, startMs, slots}` oder `null`.
    pub fn last_start_solution(&self) -> Value {
        self.core().last_start.as_ref().map_or(Value::Null, |l| json!({"genes": l.genes, "startMs": l.start_ms, "slots": l.slots}))
    }

    /// Offene Zeitgeber `(Kennung, fällig, Art)`.
    pub fn timers(&self) -> Vec<(u64, f64, TimerKind)> {
        let c = self.core();
        let mut v = Vec::new();
        if let Some(t) = c.boundary_timer {
            v.push((t.id, t.at, TimerKind::Boundary));
        }
        if let Some(t) = c.pending_timer {
            v.push((t.id, t.at, TimerKind::Pending));
        }
        v
    }

    /// Nächste Fälligkeit (ms Wanduhr).
    pub fn next_due(&self) -> Option<f64> {
        self.timers().iter().map(|t| t.1).reduce(f64::min)
    }

    fn set_timer(c: &mut Core, deps: &dyn RunDeps, ms: f64) -> Timer {
        c.timer_seq += 1;
        deps.timer_set(c.timer_seq, ms);
        Timer { id: c.timer_seq, at: deps.now() + ms }
    }

    fn clear_pending(c: &mut Core, deps: &dyn RunDeps) {
        c.pending_replan = None;
        if let Some(t) = c.pending_timer.take() {
            deps.timer_clear(t.id);
        }
    }

    fn arm_pending(c: &mut Core, deps: &dyn RunDeps, delay_ms: Option<f64>) {
        if c.stopped {
            c.pending_replan = None;
            return;
        }
        if c.pending_replan.as_deref().is_none_or(str::is_empty) || c.pending_timer.is_some() || c.in_flight {
            return;
        }
        let wait = delay_ms.unwrap_or_else(|| (c.last_attempt_at + EOS_RUN_KICK_MIN_GAP_MS - deps.now()).max(0.0));
        c.pending_timer = Some(Self::set_timer(c, deps, wait));
    }

    fn schedule(&self, deps: &dyn RunDeps) {
        let mut c = self.core();
        if !c.running {
            return;
        }
        let iv = to_number(Some(&deps.interval_sec()));
        let iv = if iv.is_nan() || iv == 0.0 { 900.0 } else { iv };
        let interval_ms = iv.max(60.0) * 1000.0;
        let now = deps.now();
        let next_at = next_boundary_ms(now, interval_ms) + EOS_RUN_BOUNDARY_OFFSET_MS;
        deps.publish(obj(vec![("nextAt", json!(next_at))]));
        c.boundary_timer = Some(Self::set_timer(&mut c, deps, (next_at - now).max(0.0)));
    }

    /// `start()`.
    pub fn start(&self, deps: &dyn RunDeps) {
        let go = {
            let mut c = self.core();
            c.stopped = false;
            if c.running {
                false
            } else {
                c.running = true;
                true
            }
        };
        if go {
            self.schedule(deps);
        }
    }

    /// `stop()`.
    pub fn stop(&self, deps: &dyn RunDeps) {
        let mut c = self.core();
        c.stopped = true;
        c.running = false;
        if let Some(t) = c.boundary_timer.take() {
            deps.timer_clear(t.id);
        }
        Self::clear_pending(&mut c, deps);
    }

    /// Synchroner Teil von `trigger(reason)`: `Err(Antwort)` = nicht gestartet; `Ok(carried)` = Lauf gehört dem
    /// Aufrufer, der [`Self::finish_run`] abwartet.
    fn begin(&self, reason: &str, deps: &dyn RunDeps) -> Result<Option<String>, Value> {
        let mut c = self.core();
        if c.stopped {
            return Err(skipped("stopped"));
        }
        drop(c);
        if !deps.is_active() {
            return Err(skipped("inactive"));
        }
        c = self.core();
        if c.in_flight {
            drop(c);
            deps.log("eos_run_skipped", json!({"reason": reason, "error": "voriger Lauf rechnet noch"}));
            return Err(skipped("in_flight"));
        }
        if c.finished_runs == 0 && deps.now() - self.started_at < EOS_RUN_STARTUP_GRACE_MS {
            drop(c);
            let busy = deps.eos_status().get("status").and_then(Value::as_str) == Some("busy");
            if busy {
                deps.log("eos_run_skipped", json!({"reason": reason, "error": "EOS rechnet noch (Lauf vor dem DVhub-Neustart)"}));
                return Err(skipped("eos_busy"));
            }
            c = self.core();
        }
        let carried = c.pending_replan.clone();
        Self::clear_pending(&mut c, deps);
        c.in_flight = true;
        Ok(carried)
    }

    async fn finish_run(&self, reason: &str, carried: Option<String>, deps: &dyn RunDeps) -> Value {
        let res = match self.run(reason, deps).await {
            Ok(v) => v,
            Err(error) => {
                let error = if error.is_empty() { "Error".to_string() } else { error };
                deps.log("eos_run_failed", json!({"reason": reason, "error": error}));
                deps.publish(obj(vec![("inFlight", json!(false)), ("lastError", json!(error)), ("lastErrorAt", json!(deps.now()))]));
                json!({"ok": false, "error": error})
            }
        };
        let job = {
            let mut c = self.core();
            if let Some(carried) = carried
                && c.pending_replan.is_none()
                && !c.stopped
                && res.get("ok") != Some(&Value::Bool(true))
            {
                c.pending_replan = Some(carried);
            }
            c.in_flight = false;
            Self::arm_pending(&mut c, deps, None);
            c.self_heal_pending.take()
        };
        // fireSelfHeal
        if let Some((r, e)) = job {
            let stopped = self.core().stopped;
            if !stopped && deps.has_recover() {
                deps.log("eos_run_self_heal", json!({"reason": r, "error": e}));
                deps.recover(&r);
            }
        }
        res
    }

    /// `trigger(reason)`.
    pub async fn trigger(&self, reason: &str, deps: &dyn RunDeps) -> Value {
        match self.begin(reason, deps) {
            Err(v) => v,
            Ok(carried) => self.finish_run(reason, carried, deps).await,
        }
    }

    /// `kick(reason)`.
    pub async fn kick(&self, reason: &str, deps: &dyn RunDeps) -> Value {
        let replan = reason.starts_with("replan:");
        {
            let mut c = self.core();
            if c.stopped {
                return skipped("stopped");
            }
            if c.in_flight || deps.now() - c.last_attempt_at < EOS_RUN_KICK_MIN_GAP_MS {
                if replan {
                    c.pending_replan = Some(reason.to_string());
                    Self::arm_pending(&mut c, deps, None);
                }
                return skipped("recent");
            }
        }
        let res = self.trigger(reason, deps).await;
        if replan && res.get("skipped").and_then(Value::as_str) == Some("eos_busy") {
            let mut c = self.core();
            c.pending_replan = Some(reason.to_string());
            Self::arm_pending(&mut c, deps, Some(EOS_RUN_KICK_MIN_GAP_MS));
        }
        res
    }

    /// Zeitgeber `id` ist fällig. Taktgrenze: synchroner Teil von `trigger('boundary')`, dann nächste Grenze planen,
    /// Rückgabe [`Fired::Run`] (der Aufrufer wartet den Lauf ab oder startet ihn nebenher). Nachgeholter Neuplan:
    /// [`Fired::Kick`] mit dem Anlass.
    pub fn fire(&self, id: u64, deps: &dyn RunDeps) -> Fired {
        let kind = {
            let mut c = self.core();
            if c.boundary_timer.is_some_and(|t| t.id == id) {
                c.boundary_timer = None;
                TimerKind::Boundary
            } else if c.pending_timer.is_some_and(|t| t.id == id) {
                c.pending_timer = None;
                TimerKind::Pending
            } else {
                return Fired::Nothing;
            }
        };
        match kind {
            TimerKind::Boundary => {
                let begun = self.begin("boundary", deps);
                self.schedule(deps);
                match begun {
                    Ok(carried) => Fired::Run { carried },
                    Err(_) => Fired::Nothing,
                }
            }
            TimerKind::Pending => {
                let reason = self.core().pending_replan.take();
                match reason.filter(|r| !r.is_empty()) {
                    Some(r) => Fired::Kick(r),
                    None => Fired::Nothing,
                }
            }
        }
    }

    /// Zweiter Teil von [`Fired::Run`].
    pub async fn run_boundary(&self, carried: Option<String>, deps: &dyn RunDeps) -> Value {
        self.finish_run("boundary", carried, deps).await
    }

    fn slots_for(deps: &dyn RunDeps, hours: &Value) -> Option<f64> {
        let slot_sec = to_number(Some(&deps.slot_sec()));
        let h = to_number(Some(hours));
        if !(slot_sec > 0.0) || !(h > 0.0) {
            return None;
        }
        Some(round(h * 3600.0 / slot_sec))
    }

    fn warm_start_for(&self, deps: &dyn RunDeps, current: Option<f64>, run_at_ms: f64) -> Option<(Aligned, f64)> {
        let last = self.core().last_start.clone()?;
        let current = current.filter(|c| *c != 0.0)?;
        if last.slots == current {
            return None;
        }
        let slot_ms = to_number(Some(&deps.slot_sec())) * 1000.0;
        let aligned = align_start_solution(
            Some(&Value::Array(last.genes.clone())),
            last.start_ms,
            Some(&json!(last.slots)),
            Some(&json!(current)),
            slot_ms,
            (run_at_ms / slot_ms).floor() * slot_ms,
        )?;
        Some((aligned, last.slots))
    }

    /// Lauf ohne Lösung: Fehler melden und veröffentlichen, bei behebbarer Datenlücke (mit Abkühlzeit) eine Selbstheilung vormerken.
    fn fail_without_solution(&self, reason: &str, deps: &dyn RunDeps, res: &Value, duration_s: f64) -> Value {
        let error = or_text(res.get("error"), "keine Lösung");
        deps.log("eos_run_failed", json!({"reason": reason, "error": error, "durationS": duration_s}));
        deps.publish(obj(vec![("inFlight", json!(false)), ("lastError", error.clone()), ("lastErrorAt", json!(deps.now()))]));
        if deps.has_recover() && is_recoverable_data_gap(Some(&error)) {
            let t = deps.now();
            let mut c = self.core();
            if t - c.last_self_heal_at < EOS_SELF_HEAL_COOLDOWN_MS {
                drop(c);
                deps.log("eos_run_self_heal", json!({"reason": reason, "error": error, "skipped": "cooldown"}));
            } else {
                c.last_self_heal_at = t;
                c.self_heal_pending = Some((reason.to_string(), error.clone()));
            }
        }
        json!({"ok": false, "error": error})
    }

    /// Prüfung nach dem Lauf (Node `verifyAfterRun`); fehlt die Fähigkeit, gilt der Lauf als nicht bestätigt.
    async fn verify_after(deps: &dyn RunDeps, verified: &Value, soc: &Value, at: f64) -> Value {
        if deps.has_verify_after() {
            let mut run = Map::new();
            if let Some(t) = verified.get("token") {
                run.insert("token".into(), t.clone());
            }
            run.insert("soc".into(), soc.clone());
            run.insert("startedAt".into(), json!(at));
            run.insert("doneAt".into(), json!(deps.now()));
            deps.verify_after_run(Value::Object(run)).await.unwrap_or_else(|e| json!({"ok": false, "error": err_value(&e)}))
        } else {
            json!({"ok": false, "error": "Prüfung nach dem Lauf fehlt"})
        }
    }

    /// Merkt Dauer und Steuerzeitraum des Laufs im Fenster der letzten Läufe und rechnet die Mittelwerte für die Anzeige.
    fn record_run_stats(&self, new_last: Option<LastStart>, duration_s: f64, ctrl_h: f64) -> (f64, usize, Value, Value) {
        let mut c = self.core();
        c.last_start = new_last;
        c.durations.push_back(duration_s);
        c.control_h.push_back((ctrl_h.is_finite() && ctrl_h > 0.0).then_some(ctrl_h));
        if c.durations.len() > EOS_RUN_DURATION_WINDOW {
            c.durations.pop_front();
            c.control_h.pop_front();
        }
        let sum = c.durations.iter().fold(0.0, |a, s| a + s);
        let avg = round(sum / c.durations.len() as f64 * 10.0) / 10.0;
        let (mut sum_s, mut sum_h, mut with_h) = (0.0, 0.0, 0u32);
        for (s, h) in c.durations.iter().zip(&c.control_h) {
            let Some(h) = h else { continue };
            sum_s += s;
            sum_h += h;
            with_h += 1;
        }
        let sec_per_h = if sum_h > 0.0 { json!(round(sum_s / sum_h * 10_000.0) / 10_000.0) } else { Value::Null };
        let avg_h = if with_h > 0 { json!(round(sum_h / f64::from(with_h) * 10.0) / 10.0) } else { Value::Null };
        (avg, c.durations.len(), sec_per_h, avg_h)
    }

    async fn run(&self, reason: &str, deps: &dyn RunDeps) -> Result<Value, String> {
        self.core().last_attempt_at = deps.now();
        let fail_skip = |error: Value, at: f64| {
            deps.log("eos_run_skipped", json!({"reason": reason, "error": error}));
            deps.publish(obj(vec![("lastError", error.clone()), ("lastErrorAt", json!(at))]));
            json!({"ok": false, "skipped": error})
        };
        if deps.has_prepare() {
            let prep = deps.prepare_run().await.unwrap_or_else(|e| json!({"ok": false, "error": err_value(&e)}));
            if truthy(Some(&prep)) && prep.get("ok") == Some(&Value::Bool(false)) {
                let error = or_text(prep.get("error"), "Vorbereitung des Laufs fehlgeschlagen");
                return Ok(fail_skip(error, deps.now()));
            }
        }
        if self.core().stopped {
            return Ok(skipped("stopped"));
        }
        let mut verified = Value::Null;
        let mut have_verified = false;
        if deps.has_verify_before() {
            have_verified = true;
            verified = deps.verify_before_run().await.unwrap_or_else(|e| json!({"ok": false, "applies": true, "error": err_value(&e)}));
            if self.core().stopped {
                return Ok(skipped("stopped"));
            }
            if !truthy(Some(&verified)) || verified.get("ok") != Some(&Value::Bool(true)) {
                let error = or_text(verified.get("error"), "Prüfung vor dem Lauf fehlgeschlagen");
                return Ok(fail_skip(error, deps.now()));
            }
        }
        let at = deps.now();
        let soc_res = deps.collect_soc().await?;
        if self.core().stopped {
            return Ok(skipped("stopped"));
        }
        let soc = soc_res.get("soc").cloned().unwrap_or(Value::Null);
        if !truthy(Some(&soc)) || !has_keys(&soc) {
            let error = soc_res
                .get("skipped")
                .filter(|x| truthy(Some(x)))
                .or_else(|| soc_res.get("error").filter(|x| truthy(Some(x))))
                .cloned()
                .unwrap_or_else(|| json!("kein Ladestand"));
            return Ok(fail_skip(error, at));
        }
        let horizon = deps.horizon_hours();
        let control = deps.control_info().unwrap_or(Value::Null);
        let control = if truthy(Some(&control)) { control } else { Value::Null };
        let current = Self::slots_for(deps, &horizon);
        let warm = self.warm_start_for(deps, current, at);
        let mut body = json!({"soc": soc});
        if let Some((w, _)) = &warm {
            body["start_solution"] = Value::Array(w.genes.clone());
            body["start_solution_datetime"] = json!(crate::jsv::iso(w.start_ms as i64));
        }
        deps.publish(obj(vec![
            ("inFlight", json!(true)),
            ("startedAt", json!(at)),
            ("reason", json!(reason)),
            ("runControl", control.clone()),
        ]));
        let warm_log = match &warm {
            Some((w, prev)) => json!({"from": prev, "to": current, "elapsedSlots": w.elapsed_slots}),
            None => json!("eos"),
        };
        deps.log("eos_run_started", json!({"reason": reason, "soc": soc, "horizonHours": horizon, "warmStart": warm_log}));
        let res = deps.post_optimize(body, self.timeout_ms).await?;
        let duration_s = round((deps.now() - at) / 100.0) / 10.0;
        self.core().finished_runs += 1;
        let sol = if truthy(res.get("ok")) { res.get("data").cloned().unwrap_or(Value::Null) } else { Value::Null };
        if !truthy(Some(&sol)) {
            return Ok(self.fail_without_solution(reason, deps, &res, duration_s));
        }
        if have_verified && verified.get("applies") == Some(&Value::Bool(true)) {
            let confirmed = Self::verify_after(deps, &verified, &soc, at).await;
            if confirmed.get("ok") != Some(&Value::Bool(true)) {
                let error = or_text(confirmed.get("error"), "Prüfung nach dem Lauf fehlgeschlagen");
                deps.log("eos_run_failed", json!({"reason": reason, "error": error, "durationS": duration_s}));
                deps.publish(obj(vec![("inFlight", json!(false)), ("lastError", error.clone()), ("lastErrorAt", json!(deps.now()))]));
                return Ok(json!({"ok": false, "error": error}));
            }
        }
        let start_ms = crate::jsv::date_parse(sol.get("start_solution_datetime")).map_or(f64::NAN, |x| x as f64);
        let genes = sol.get("start_solution").and_then(Value::as_array);
        let new_last = match (genes, current) {
            (Some(g), Some(cur)) if start_ms.is_finite() && cur != 0.0 => Some(LastStart { genes: g.clone(), start_ms, slots: cur }),
            _ => None,
        };
        let genes_len = new_last.as_ref().map(|l| l.genes.len());
        let ctrl_h = to_number(Some(&horizon));
        let (avg, n, sec_per_h, avg_h) = self.record_run_stats(new_last, duration_s, ctrl_h);
        deps.log("eos_run_done", json!({"reason": reason, "durationS": duration_s, "genes": genes_len}));
        let done_at = deps.now();
        let plan_control = match control.as_object() {
            Some(m) => {
                let mut m = m.clone();
                m.insert("runStartedAt".into(), json!(at));
                m.insert("runDoneAt".into(), json!(done_at));
                Value::Object(m)
            }
            None => Value::Null,
        };
        deps.publish(obj(vec![
            ("inFlight", json!(false)),
            ("lastDoneAt", json!(done_at)),
            ("lastDurationS", json!(duration_s)),
            ("lastError", Value::Null),
            ("lastErrorAt", Value::Null),
            ("avgDurationS", json!(avg)),
            ("recentRuns", json!(n)),
            ("secPerControlHour", sec_per_h),
            ("avgControlHours", avg_h),
            ("lastPlanControl", plan_control),
        ]));
        let _ = deps.on_solution().await;
        Ok(json!({"ok": true, "durationS": duration_s}))
    }
}

/// Ergebnis von [`RunTrigger::fire`].
#[derive(Debug, Clone, PartialEq)]
pub enum Fired {
    Nothing,
    /// Taktgrenzen-Lauf ist begonnen; `run_boundary(carried)` abwarten.
    Run {
        carried: Option<String>,
    },
    /// Nachgeholter Neuplan: `kick(reason)`.
    Kick(String),
}
