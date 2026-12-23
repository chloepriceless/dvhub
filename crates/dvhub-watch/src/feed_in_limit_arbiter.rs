//! Eine Einspeisegrenze, mehrere Quellen (Node `services/feed-in-limit-arbiter.js` @84694cce).
//!
//! Die Teilvorgabe des Direktvermarkters (LUOX, Quelle `dv`), die Einspeisebegrenzung der Steuerbox (EEBUS LPP,
//! `eebus_lpp`) und die feste Grenze des Betreibers (`fixed`, Einspeisedeckel) wirken auf denselben Begrenzer
//! (`controlWrite.dvFeedInLimitW`, Victron 2706). Es gilt die kleinste aktive Grenze; erst wenn keine Quelle mehr
//! begrenzt, wird der Wert zurückgeschrieben, der vor der ersten Begrenzung galt (`apply_limit(None)`; Sichern und
//! Zurückschreiben macht der Schreiber über die Steuersequenz – durchs Tor).
//!
//! Writes laufen strikt nacheinander wie die Node-`chain`: jeder Aufruf hängt sich an den vorigen an (ein
//! gescheiterter Vorgänger hält den Nächsten nicht auf). Die Entscheidung „schreiben oder nicht“ fällt beim Aufruf
//! (gegen den zuletzt **fertig** geschriebenen Wert), der Write selbst läuft als eigene Aufgabe – auch wenn der
//! Aufrufer nicht wartet. Ein Aufruf ohne eigenen Write liefert das Ergebnis des letzten angehängten Laufs (wie Node
//! `return chain`).
//!
//! Not-Halt („als ob aus“, `services/emergency-stop/policy.js`): im Not-Halt schreibt keine Quelle, deren Klasse
//! nicht weiterläuft ([`NotHaltPolicy`], seit 1.0.10 keine); die Sperre wird je Quelle einmal gemeldet
//! (`feed_in_limit_blocked_nothalt`, Stufe `warn`). [`FeedInLimitArbiter::emergency_stop`] nimmt die Grenzen von
//! Direktvermarkter und Steuerbox beim Eintritt **einmal** zurück; es bleibt die feste Grenze bzw. der Wert vor DVhub.

use dvhub_gate::sinks::BoxFut;
use serde_json::{Map, Value as J, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// Klassen, die im Not-Halt weiterschreiben (Node `NOT_HALT_CONTINUES`; seit 10.11.2026 alle `false`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotHaltPolicy {
    pub dv_curtailment: bool,
    pub grid_operator_production: bool,
}

impl NotHaltPolicy {
    /// Node `notHaltAllowsFeedInSource`: `dv` → Direktvermarkter, `eebus_lpp` → Steuerbox, sonst nein (fail-safe).
    pub fn allows_feed_in_source(&self, source: &str) -> bool {
        match source {
            "dv" => self.dv_curtailment,
            "eebus_lpp" => self.grid_operator_production,
            _ => false,
        }
    }
}

pub use dvhub_core::ports::StillValid;

/// Schreibt die wirksame Grenze in W; `None` = Wert vor der ersten Begrenzung zurückschreiben. Der Schreibweg fragt
/// [`StillValid`] unter seiner Sperre unmittelbar vor dem Write: `false` = vom Not-Halt überholt, nichts schreiben.
pub type ApplyLimit = Arc<dyn Fn(Option<f64>, StillValid) -> BoxFut<'static, Result<(), ApplyError>> + Send + Sync>;

/// Gescheiterter Write. Ohne nähere Angabe kann er trotzdem am Gerät angekommen sein (Zeitüberschreitung).
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyError {
    pub message: String,
    /// Nachweislich ohne Wirkung: am Gerät gilt weiter der Stand von vorher.
    pub not_sent: bool,
}

impl From<String> for ApplyError {
    fn from(message: String) -> Self {
        Self { message, not_sent: false }
    }
}

impl From<dvhub_core::PortError> for ApplyError {
    fn from(e: dvhub_core::PortError) -> Self {
        use dvhub_core::PortError::{NotYet, Rejected};
        Self { message: e.node_text(), not_sent: matches!(e, NotYet(_) | Rejected { .. }) }
    }
}
/// Protokoll (Ereignis, Daten, Stufe – `None` = Info).
pub type PushLog = Arc<dyn Fn(&str, J, Option<&str>) + Send + Sync>;
/// Not-Halt aktiv (`state.ctrl.discretionaryWritesPaused`).
pub type IsPaused = Arc<dyn Fn() -> bool + Send + Sync>;

/// Ergebnis eines Laufs: `Ok(Null)` = Grenze geschrieben (Node `undefined`), beim Not-Halt-Eintritt das Objekt
/// `{ok, limitW|skipped}`; `Err` = Schreiben gescheitert.
pub type RunResult = Result<J, String>;

/// Fehlertext des Schreibwegs, solange der Regeltakt (`dvhub-kern`) noch keinen Schreibweg eingesetzt hat: nichts geschrieben,
/// die Grenze bleibt „offen“ und wird im nächsten Takt erneut versucht. Wird nicht als Fehler protokolliert.
pub const UNWIRED: &str = "feed_in_limit_unwired";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Applied {
    /// Noch nie geschrieben (Node `undefined`).
    Never,
    /// Zuletzt geschrieben; `None` = zurückgeschrieben.
    Value(Option<f64>),
    /// Ein Write endete ohne Nachweis, oder beim Not-Halt-Eintritt war einer unterwegs: der nächste Vergleich schreibt immer.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Job {
    Write,
    /// Nur schreiben, wenn nach den Vorgängern etwas anderes gilt.
    IfChanged,
    Reapply,
}

struct State {
    /// Quelle → W, in Einfüge-Reihenfolge (Node `Map`).
    sources: Vec<(String, f64)>,
    applied: Applied,
    blocked_logged: std::collections::BTreeSet<String>,
    chain: watch::Receiver<Option<RunResult>>,
    /// Not-Halt im Kern: festgehaltene Grenze zwischen [`FeedInLimitArbiter::emergency_stop_limit`] und
    /// [`FeedInLimitArbiter::emergency_stop_written`].
    stop_kept: Option<Option<f64>>,
    /// Generation der normalen Aufträge: der Not-Halt-Eintritt erhöht sie und entwertet damit alles Wartende.
    epoch: u64,
    /// Ein Auftrag ist an den Schreibweg übergeben, sein Ergebnis noch nicht in `applied` eingetragen.
    writing: bool,
}

/// Der Begrenzer-Schiedsrichter.
pub struct FeedInLimitArbiter {
    state: Arc<Mutex<State>>,
    apply_limit: ApplyLimit,
    push_log: PushLog,
    is_paused: IsPaused,
    policy: NotHaltPolicy,
}

/// JavaScript `Math.round` (halbe nach oben).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Node `smallestLimit`: kleinster endlicher Wert, sonst `None`.
pub fn smallest_limit(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    values.into_iter().filter(|w| w.is_finite()).fold(None, |m, w| Some(m.map_or(w, |m: f64| m.min(w))))
}

/// Zahl wie in JavaScript-JSON (ganze Zahlen ohne `.0`, nicht endlich → `null`).
pub fn js_num(x: f64) -> J {
    if !x.is_finite() {
        J::Null
    } else if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        J::from(x as i64)
    } else {
        J::from(x)
    }
}

fn opt_num(x: Option<f64>) -> J {
    x.map_or(J::Null, js_num)
}

impl State {
    fn effective(&self) -> Option<f64> {
        smallest_limit(self.sources.iter().map(|(_, w)| *w))
    }
    /// Gilt `target` laut letztem fertigen Write schon?
    fn unchanged(&self, target: Option<f64>) -> bool {
        Applied::Value(target) == self.applied || (target.is_none() && self.applied == Applied::Never)
    }
    /// Ein Write scheiterte: Kann er trotzdem angekommen sein, gilt der alte Stand nicht mehr.
    fn write_failed(&mut self, e: &ApplyError) {
        if !e.not_sent {
            self.applied = Applied::Unknown;
        }
    }
    fn sources_json(&self) -> J {
        J::Object(self.sources.iter().map(|(k, w)| (k.clone(), js_num(*w))).collect::<Map<_, _>>())
    }
}

impl FeedInLimitArbiter {
    pub fn new(apply_limit: ApplyLimit, push_log: Option<PushLog>, is_paused: Option<IsPaused>) -> Self {
        let (_tx, rx) = watch::channel(Some(Ok(J::Null)));
        Self {
            state: Arc::new(Mutex::new(State {
                sources: Vec::new(),
                applied: Applied::Never,
                blocked_logged: Default::default(),
                chain: rx,
                stop_kept: None,
                epoch: 0,
                writing: false,
            })),
            apply_limit,
            push_log: push_log.unwrap_or_else(|| Arc::new(|_, _, _| {})),
            is_paused: is_paused.unwrap_or_else(|| Arc::new(|| false)),
            policy: NotHaltPolicy::default(),
        }
    }

    pub fn with_policy(mut self, policy: NotHaltPolicy) -> Self {
        self.policy = policy;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wirksame Grenze (kleinste), `None` = keine Quelle begrenzt.
    pub fn effective(&self) -> Option<f64> {
        self.lock().effective()
    }

    /// Quellen → W (Node `sources()`).
    pub fn sources(&self) -> J {
        self.lock().sources_json()
    }

    fn blocked_in_not_halt(&self, s: &mut State, source: Option<&str>) -> bool {
        if !(self.is_paused)() {
            s.blocked_logged.clear();
            return false;
        }
        if source.is_some_and(|x| self.policy.allows_feed_in_source(x)) {
            return false;
        }
        let key = source.unwrap_or("reapply").to_string();
        if s.blocked_logged.insert(key.clone()) {
            let data = json!({ "source": key, "limitW": opt_num(s.effective()), "sources": s.sources_json() });
            (self.push_log)("feed_in_limit_blocked_nothalt", data, Some("warn"));
        }
        true
    }

    /// Warten auf den letzten angehängten Lauf, Ergebnis wie dieser.
    fn await_chain(rx: watch::Receiver<Option<RunResult>>) -> BoxFut<'static, RunResult> {
        Box::pin(async move {
            let mut rx = rx;
            match rx.wait_for(Option::is_some).await {
                Ok(v) => v.clone().unwrap_or(Ok(J::Null)),
                Err(_) => Err("Lauf abgebrochen".into()),
            }
        })
    }

    /// Lauf anhängen: wartet auf den Vorgänger (Fehler egal), dann `body`.
    fn enqueue<F>(&self, s: &mut State, body: F) -> BoxFut<'static, RunResult>
    where
        F: FnOnce() -> BoxFut<'static, RunResult> + Send + 'static,
    {
        let prev = s.chain.clone();
        let (tx, rx) = watch::channel(None);
        s.chain = rx.clone();
        tokio::spawn(async move {
            let _ = Self::await_chain(prev).await;
            let r = body().await;
            let _ = tx.send(Some(r));
        });
        Self::await_chain(rx)
    }

    /// Grenze einer Quelle setzen (W) oder aufheben (`None`). `Err`, wenn der Begrenzer nicht geschrieben werden
    /// konnte – der Aufrufer entscheidet über die Rückfallebene.
    pub fn set(&self, source: &str, limit_w: Option<f64>) -> BoxFut<'static, RunResult> {
        let mut s = self.lock();
        match limit_w {
            None => s.sources.retain(|(k, _)| k != source),
            Some(w) => {
                // JS `Math.max(0, Math.round(NaN))` ist NaN (Rust `max` verwirft NaN) – zählt nicht als Grenze.
                let w = if w.is_nan() { f64::NAN } else { js_round(w).max(0.0) };
                match s.sources.iter_mut().find(|(k, _)| k == source) {
                    Some(e) => e.1 = w,
                    None => s.sources.push((source.to_string(), w)),
                }
            }
        }
        let target = s.effective();
        let pending = s.chain.borrow().is_none();
        if (s.unchanged(target) && !pending) || self.blocked_in_not_halt(&mut s, Some(source)) {
            return Self::await_chain(s.chain.clone());
        }
        // `applied` kennt nur fertige Writes: steht davor noch ein Auftrag an, wird erst nach ihm verglichen (Abweichung
        // V-WAE-5) – sonst ginge streng → locker → streng verloren.
        let job = if s.unchanged(target) { Job::IfChanged } else { Job::Write };
        self.write_job(&mut s, target, job)
    }

    /// Schreibauftrag anhängen; der Not-Halt-Eintritt entwertet ihn, solange er nicht geschrieben ist.
    fn write_job(&self, s: &mut State, target: Option<f64>, job: Job) -> BoxFut<'static, RunResult> {
        let (apply, log, state) = (self.apply_limit.clone(), self.push_log.clone(), self.state.clone());
        let epoch = s.epoch;
        let prev = s.chain.clone();
        self.enqueue(s, move || {
            Box::pin(async move {
                {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.epoch != epoch {
                        return Ok(J::Null);
                    }
                    if job == Job::IfChanged && st.unchanged(target) {
                        // Nichts zu tun: Ergebnis des Vorgängers, wie ohne eigenen Auftrag.
                        return prev.borrow().clone().unwrap_or(Ok(J::Null));
                    }
                    st.writing = true;
                }
                let st = state.clone();
                let valid: StillValid = Arc::new(move || st.lock().unwrap_or_else(|e| e.into_inner()).epoch == epoch);
                let r = apply(target, valid).await;
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                let current = st.epoch == epoch;
                if current {
                    st.writing = false;
                }
                match r {
                    Ok(()) => {
                        let mut d = json!({ "limitW": opt_num(target), "sources": st.sources_json() });
                        if job == Job::Reapply {
                            d["reapply"] = J::Bool(true);
                        }
                        log("feed_in_limit", d, None);
                        // Vom Not-Halt überholt: was jetzt gilt, hat dessen Rücknahme eingetragen.
                        if current {
                            st.applied = Applied::Value(target);
                        }
                        Ok(J::Null)
                    }
                    Err(e) if current => {
                        st.write_failed(&e);
                        Err(e.message)
                    }
                    Err(_) => Ok(J::Null),
                }
            })
        })
    }

    /// Wirksame Grenze erneut schreiben, auch ohne Änderung (Gerät zeigt etwas anderes). Ohne Grenze nichts.
    pub fn reapply(&self) -> BoxFut<'static, RunResult> {
        let mut s = self.lock();
        let target = s.effective();
        if target.is_none() || self.blocked_in_not_halt(&mut s, None) {
            return Self::await_chain(s.chain.clone());
        }
        self.write_job(&mut s, target, Job::Reapply)
    }

    /// Not-Halt-Eintritt: die Grenzen von Direktvermarkter und Steuerbox **einmal** zurücknehmen. Es bleibt die feste
    /// Grenze bzw. der Wert vor DVhub. Die verbleibende Grenze wird beim Aufruf festgehalten; verglichen wird erst,
    /// wenn laufende Writes durch sind. Kein Wiederholen; ein Fehler kommt als `{ok:false,error}` zurück.
    pub fn emergency_stop(&self) -> impl Future<Output = J> + Send + 'static {
        let mut s = self.lock();
        let kept = smallest_limit(s.sources.iter().filter(|(k, _)| k == "fixed" || self.policy.allows_feed_in_source(k)).map(|(_, w)| *w));
        let (apply, log, state) = (self.apply_limit.clone(), self.push_log.clone(), self.state.clone());
        let run = self.enqueue(&mut s, move || {
            Box::pin(async move {
                let applied = state.lock().unwrap_or_else(|e| e.into_inner()).applied;
                if Applied::Value(kept) == applied || (kept.is_none() && applied == Applied::Never) {
                    return Ok(json!({ "ok": true, "skipped": "unchanged" }));
                }
                let r = apply(kept, Arc::new(|| true)).await;
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = r {
                    st.write_failed(&e);
                    return Err(e.message);
                }
                log("feed_in_limit", json!({ "limitW": opt_num(kept), "sources": st.sources_json(), "reason": "emergency_stop" }), None);
                st.applied = Applied::Value(kept);
                Ok(json!({ "ok": true, "limitW": opt_num(kept) }))
            })
        });
        async move { run.await.unwrap_or_else(|e| json!({ "ok": false, "error": e })) }
    }

    /// Not-Halt im Kern (Port `FeedInLimitHooks`, Abweichung P03-18): der Kern hält seine Halt-Sperre und schreibt
    /// selbst. Liefert die Grenze, die bleibt (`Some(None)` = Rücknahme), oder `None`, wenn sie schon gilt (Node
    /// `{ ok: true, skipped: 'unchanged' }`). Alle normalen Aufträge verfallen hier: Wartende sehen unter der Sperre des
    /// Kerns [`StillValid`] = `false` und schreiben nichts. War einer schon übergeben, kann sein Write kurz vor dem Halt
    /// rausgegangen sein, ohne dass `applied` es weiß – dann wird die bleibende Grenze immer geschrieben.
    pub fn emergency_stop_limit(&self) -> Option<Option<f64>> {
        let mut s = self.lock();
        let kept = smallest_limit(s.sources.iter().filter(|(k, _)| k == "fixed" || self.policy.allows_feed_in_source(k)).map(|(_, w)| *w));
        s.epoch += 1;
        if std::mem::take(&mut s.writing) {
            s.applied = Applied::Unknown;
        }
        if s.unchanged(kept) {
            s.stop_kept = None;
            return None;
        }
        s.stop_kept = Some(kept);
        Some(kept)
    }

    /// Ergebnis des Kern-Writes aus [`Self::emergency_stop_limit`]: Protokoll `feed_in_limit` (`reason: emergency_stop`)
    /// und `{ok, limitW}` bzw. `{ok:false, error}` für `devices.feedInLimit`. Ohne vorherige Grenze `None`.
    pub fn emergency_stop_written(&self, r: Result<(), String>) -> Option<J> {
        let mut s = self.lock();
        let kept = s.stop_kept.take()?;
        Some(match r {
            Ok(()) => {
                (self.push_log)(
                    "feed_in_limit",
                    json!({ "limitW": opt_num(kept), "sources": s.sources_json(), "reason": "emergency_stop" }),
                    None,
                );
                s.applied = Applied::Value(kept);
                json!({ "ok": true, "limitW": opt_num(kept) })
            }
            Err(e) => {
                // Die Rücknahme kann angekommen sein: dieselbe Vorgabe nach dem Aufheben nicht als „gilt schon“ auslassen.
                s.applied = Applied::Unknown;
                json!({ "ok": false, "error": e })
            }
        })
    }

    /// Quellen als Tabelle (für Status-Routen).
    pub fn sources_map(&self) -> BTreeMap<String, f64> {
        self.lock().sources.iter().cloned().collect()
    }
}
