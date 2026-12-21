//! Einspeise-Begrenzer (eine Einspeisegrenze, mehrere Quellen) – z. B. Victron 2706 `controlWrite.dvFeedInLimitW`.
//!
//! Port von Node `services/feed-in-limit-arbiter.js` @ `feat/vcl-tor` 8c0f34ea. Quellen: Teilvorgabe des
//! Direktvermarkters (`dv`), Einspeisegrenze der Steuerbox (`eebus_lpp`), feste Grenze des Betreibers (`fixed`). Es gilt
//! die **kleinste** aktive Grenze ([`crate::import_limit::smallest_limit`]); begrenzt keine Quelle mehr, wird der Wert vor
//! der ersten Begrenzung zurückgeschrieben (`None` an die Schale; Sichern/Zurückschreiben macht der Schreibpfad).
//!
//! **Not-Halt** („als ob aus“): Der Begrenzer trägt nur rechtliche Grenzen. Beim Eintritt nimmt
//! [`FeedInLimitArbiter::emergency_stop`] die DV-/Steuerbox-Grenze **einmal** zurück; es bleibt, was ohne sie gilt –
//! **die feste Grenze bleibt** (bzw. der Wert vor DVhub). Danach schreibt der Begrenzer nur noch Änderungen einer
//! Quelle, deren Klasse laut Richtlinie weiterläuft ([`crate::not_halt`]); feste Grenze und Nachprüfen schweigen.
//!
//! **Rein und ohne Async:** Node reiht jeden Write in eine Promise-Kette. Hier ist die Kette eine Warteschlange von
//! Aufträgen: Aufrufe ([`set`](FeedInLimitArbiter::set), [`reapply`](FeedInLimitArbiter::reapply),
//! [`emergency_stop`](FeedInLimitArbiter::emergency_stop)) reihen ein; die Schale holt mit
//! [`start_next`](FeedInLimitArbiter::start_next) den nächsten Auftrag (immer erst, wenn der vorige erledigt ist),
//! schreibt über das Tor und meldet mit [`finish`](FeedInLimitArbiter::finish) zurück. Wie in Node gilt: Ob `set`
//! einen Write braucht, entscheidet der **zuletzt erfolgreich geschriebene** Wert zum Zeitpunkt des Aufrufs; ob die
//! Not-Halt-Rücknahme schreibt, entscheidet sich erst, wenn sie an der Reihe ist (laufende Writes zuerst).

use crate::import_limit::smallest_limit;
use crate::not_halt::{NotHaltPolicy, allows_feed_in_source};
use dvhub_types::js::math_round;
use std::collections::VecDeque;

/// Kennung eines Auftrags (je Begrenzer fortlaufend ab 1).
pub type JobId = u64;

/// Name der festen Grenze (bleibt im Not-Halt stehen).
pub const SOURCE_FIXED: &str = "fixed";

/// Zuletzt erfolgreich geschriebener Wert (Node `applied`: `undefined` / `null` / Zahl).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Applied {
    /// Noch nie geschrieben.
    Never,
    /// Alter Wert zurückgeschrieben.
    Restored,
    /// Grenze in W.
    Limit(f64),
}

impl Applied {
    fn of(target: Option<f64>) -> Self {
        target.map_or(Applied::Restored, Applied::Limit)
    }

    /// Node `target === applied || (target === null && applied === undefined)`.
    fn same_as(self, target: Option<f64>) -> bool {
        match (self, target) {
            (Applied::Limit(a), Some(t)) => a == t,
            (Applied::Restored | Applied::Never, None) => true,
            _ => false,
        }
    }
}

/// Protokolleintrag (Node `pushLog(event, data, level)`).
#[derive(Debug, Clone, PartialEq)]
pub enum Log {
    /// `feed_in_limit`: Grenze geschrieben. `sources` = Stand beim Abschluss des Writes.
    Applied { limit_w: Option<f64>, sources: Vec<(String, f64)>, reapply: bool, emergency_stop: bool },
    /// `feed_in_limit_blocked_nothalt` (Stufe `warn`): im Not-Halt nicht geschrieben; einmal je Quelle und Not-Halt.
    /// `source` = Quelle oder `reapply`; `limit_w` = wirksame Grenze beim Sperren.
    BlockedNotHalt { source: String, limit_w: Option<f64>, sources: Vec<(String, f64)> },
}

impl Log {
    /// Ereignisname wie in Node.
    pub fn event(&self) -> &'static str {
        match self {
            Log::Applied { .. } => "feed_in_limit",
            Log::BlockedNotHalt { .. } => "feed_in_limit_blocked_nothalt",
        }
    }
}

/// Was der Aufrufer zurückbekommt (Node: das Promise von `set`/`reapply`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// Ein Write wurde eingereiht; das Ergebnis kommt mit [`FeedInLimitArbiter::finish`] dieses Auftrags.
    Queued(JobId),
    /// Kein eigener Write (unverändert oder im Not-Halt gesperrt). Node gibt dann die laufende Kette zurück: das
    /// Ergebnis ist das des zuletzt eingereihten Auftrags ([`JobOutcome::chain`]); `None` = es gab noch keinen.
    Follows(Option<JobId>),
}

/// Ergebnis eines Aufrufs.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub reply: Reply,
    pub logs: Vec<Log>,
}

/// Nächster Schritt für die Schale.
#[derive(Debug, Clone, PartialEq)]
pub enum Start {
    /// Grenze schreiben (`None` = Wert vor der ersten Begrenzung zurückschreiben), danach [`FeedInLimitArbiter::finish`].
    Write { job: JobId, limit_w: Option<f64> },
    /// Auftrag ohne Write erledigt (Not-Halt-Rücknahme: schon so geschrieben).
    Done { job: JobId, outcome: JobOutcome },
}

/// Ausgang eines Auftrags.
#[derive(Debug, Clone, PartialEq)]
pub enum JobOutcome {
    /// `set`/`reapply`: geschrieben.
    Applied,
    /// Write gescheitert (Meldung der Schale). Nichts wird wiederholt.
    Failed(String),
    /// Not-Halt-Rücknahme: der wirksame Wert war schon geschrieben (`{ ok: true, skipped: 'unchanged' }`).
    EmergencyUnchanged,
    /// Not-Halt-Rücknahme geschrieben (`{ ok: true, limitW }`).
    EmergencyApplied(Option<f64>),
}

/// Antwort der Not-Halt-Rücknahme an ihren Aufrufer (Node fängt Fehler ab).
#[derive(Debug, Clone, PartialEq)]
pub enum EmergencyReply {
    Unchanged,
    Applied(Option<f64>),
    /// `{ ok: false, error }` – kein Wiederholen.
    Failed(String),
}

impl JobOutcome {
    /// Ergebnis für alle, die diesem Auftrag in der Kette folgen ([`Reply::Follows`]): `Err` = Ablehnung.
    /// `Ok(None)` = Write ohne Rückgabewert, `Ok(Some(..))` = Antwort der Not-Halt-Rücknahme.
    pub fn chain(&self) -> Result<Option<EmergencyReply>, String> {
        match self {
            JobOutcome::Applied => Ok(None),
            JobOutcome::Failed(e) => Err(e.clone()),
            JobOutcome::EmergencyUnchanged => Ok(Some(EmergencyReply::Unchanged)),
            JobOutcome::EmergencyApplied(w) => Ok(Some(EmergencyReply::Applied(*w))),
        }
    }

    /// Antwort an den Aufrufer von [`FeedInLimitArbiter::emergency_stop`] (Fehler als `Failed`, keine Ablehnung).
    pub fn emergency_reply(&self) -> EmergencyReply {
        match self.chain() {
            Ok(Some(r)) => r,
            Ok(None) => EmergencyReply::Unchanged,
            Err(e) => EmergencyReply::Failed(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Apply { target: Option<f64>, reapply: bool },
    EmergencyStop { kept: Option<f64> },
}

#[derive(Debug, Clone, PartialEq)]
struct Job {
    id: JobId,
    kind: Kind,
}

/// Der Begrenzer. Zustand: Grenzen je Quelle, zuletzt geschriebener Wert, Warteschlange.
#[derive(Debug, Clone)]
pub struct FeedInLimitArbiter {
    policy: NotHaltPolicy,
    /// Quelle → W in Einfügereihenfolge (wie eine JS-`Map`).
    sources: Vec<(String, f64)>,
    applied: Applied,
    blocked_logged: Vec<String>,
    queue: VecDeque<Job>,
    running: Option<Job>,
    last_job: Option<JobId>,
    next_id: JobId,
}

impl Default for FeedInLimitArbiter {
    fn default() -> Self {
        Self::new(NotHaltPolicy::AS_IF_OFF)
    }
}

/// Node `Math.max(0, Math.round(Number(w)))` für eine bereits umgewandelte Zahl (NaN bleibt NaN, −0 → 0).
pub fn normalize_limit_w(w: f64) -> f64 {
    let r = math_round(w);
    if r.is_nan() {
        f64::NAN
    } else if r > 0.0 {
        r
    } else {
        0.0
    }
}

impl FeedInLimitArbiter {
    pub fn new(policy: NotHaltPolicy) -> Self {
        Self {
            policy,
            sources: Vec::new(),
            applied: Applied::Never,
            blocked_logged: Vec::new(),
            queue: VecDeque::new(),
            running: None,
            last_job: None,
            next_id: 1,
        }
    }

    /// Wirksame Grenze: die kleinste aller Quellen; `None` = keine Quelle begrenzt.
    pub fn effective(&self) -> Option<f64> {
        smallest_limit(self.sources.iter().map(|(_, w)| *w))
    }

    /// Grenzen je Quelle (Einfügereihenfolge).
    pub fn sources(&self) -> &[(String, f64)] {
        &self.sources
    }

    /// Zuletzt erfolgreich geschriebener Wert.
    pub fn applied(&self) -> Applied {
        self.applied
    }

    /// Läuft gerade ein Write oder wartet ein Auftrag?
    pub fn busy(&self) -> bool {
        self.running.is_some() || !self.queue.is_empty()
    }

    fn enqueue(&mut self, kind: Kind) -> JobId {
        let id = self.next_id;
        self.next_id += 1;
        self.queue.push_back(Job { id, kind });
        self.last_job = Some(id);
        id
    }

    /// Node `blockedInNotHalt(source)`; `is_paused` wird höchstens einmal gefragt (wie in Node nur, wenn ein Write
    /// nötig wäre).
    fn blocked_in_not_halt(&mut self, source: Option<&str>, is_paused: impl FnOnce() -> bool, logs: &mut Vec<Log>) -> bool {
        if !is_paused() {
            self.blocked_logged.clear();
            return false;
        }
        if source.is_some_and(|s| allows_feed_in_source(s, &self.policy)) {
            return false;
        }
        let key = source.unwrap_or("reapply").to_string();
        if !self.blocked_logged.contains(&key) {
            self.blocked_logged.push(key.clone());
            logs.push(Log::BlockedNotHalt { source: key, limit_w: self.effective(), sources: self.sources.clone() });
        }
        true
    }

    /// Grenze einer Quelle setzen (`Some(W)`, wird auf ganze W ≥ 0 gerundet) oder aufheben (`None`).
    /// `is_paused`: Not-Halt aktiv? Wird nur gefragt, wenn sich die wirksame Grenze ändert.
    pub fn set(&mut self, source: &str, limit_w: Option<f64>, is_paused: impl FnOnce() -> bool) -> Call {
        match limit_w {
            None => self.sources.retain(|(k, _)| k != source),
            Some(w) => {
                let w = normalize_limit_w(w);
                match self.sources.iter_mut().find(|(k, _)| k == source) {
                    Some((_, slot)) => *slot = w,
                    None => self.sources.push((source.to_string(), w)),
                }
            }
        }
        let target = self.effective();
        let mut logs = Vec::new();
        if self.applied.same_as(target) || self.blocked_in_not_halt(Some(source), is_paused, &mut logs) {
            return Call { reply: Reply::Follows(self.last_job), logs };
        }
        Call { reply: Reply::Queued(self.enqueue(Kind::Apply { target, reapply: false })), logs }
    }

    /// Wirksame Grenze erneut schreiben, auch ohne Änderung (Gerät zeigt etwas anderes). Ohne Grenze nichts.
    pub fn reapply(&mut self, is_paused: impl FnOnce() -> bool) -> Call {
        let mut logs = Vec::new();
        let Some(target) = self.effective() else { return Call { reply: Reply::Follows(self.last_job), logs } };
        if self.blocked_in_not_halt(None, is_paused, &mut logs) {
            return Call { reply: Reply::Follows(self.last_job), logs };
        }
        Call { reply: Reply::Queued(self.enqueue(Kind::Apply { target: Some(target), reapply: true })), logs }
    }

    /// Not-Halt-Eintritt: DV-/Steuerbox-Grenzen **einmal** zurücknehmen. Es bleibt, was ohne sie gilt: die feste
    /// Grenze (und jede Quelle, deren Klasse weiterläuft) bzw. der Wert vor DVhub. Der verbleibende Wert wird **jetzt**
    /// festgehalten (eine später geänderte Quelle kommt nicht über die Hintertür mit); ob geschrieben wird, entscheidet
    /// sich, wenn der Auftrag an der Reihe ist. Kein Wiederholen, wenn es scheitert.
    pub fn emergency_stop(&mut self) -> JobId {
        let kept = smallest_limit(
            self.sources.iter().filter(|(name, _)| name == SOURCE_FIXED || allows_feed_in_source(name, &self.policy)).map(|(_, w)| *w),
        );
        self.enqueue(Kind::EmergencyStop { kept })
    }

    /// Nächsten Auftrag beginnen – nur, wenn keiner läuft. `None` = nichts zu tun oder ein Write läuft noch.
    pub fn start_next(&mut self) -> Option<Start> {
        if self.running.is_some() {
            return None;
        }
        let job = self.queue.pop_front()?;
        let limit_w = match job.kind {
            Kind::Apply { target, .. } => target,
            Kind::EmergencyStop { kept } => {
                if self.applied.same_as(kept) {
                    return Some(Start::Done { job: job.id, outcome: JobOutcome::EmergencyUnchanged });
                }
                kept
            }
        };
        let id = job.id;
        self.running = Some(job);
        Some(Start::Write { job: id, limit_w })
    }

    /// Ergebnis des laufenden Writes melden (`Err` = Meldung der Schale). Gibt den Ausgang und die Protokolleinträge
    /// zurück. Eine falsche Kennung ändert nichts (`None`).
    pub fn finish(&mut self, job: JobId, result: Result<(), String>) -> Option<(JobOutcome, Vec<Log>)> {
        if self.running.as_ref().map(|j| j.id) != Some(job) {
            return None;
        }
        let kind = self.running.take()?.kind;
        if let Err(e) = result {
            return Some((JobOutcome::Failed(e), Vec::new()));
        }
        let (target, reapply, emergency_stop) = match kind {
            Kind::Apply { target, reapply } => (target, reapply, false),
            Kind::EmergencyStop { kept } => (kept, false, true),
        };
        let log = Log::Applied { limit_w: target, sources: self.sources.clone(), reapply, emergency_stop };
        self.applied = Applied::of(target);
        let outcome = if emergency_stop { JobOutcome::EmergencyApplied(target) } else { JobOutcome::Applied };
        Some((outcome, vec![log]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Schale für Tests: arbeitet die Warteschlange ab; `write` entscheidet über Erfolg.
    fn drain(
        a: &mut FeedInLimitArbiter,
        written: &mut Vec<Option<f64>>,
        mut write: impl FnMut(Option<f64>) -> Result<(), String>,
    ) -> Vec<JobOutcome> {
        let mut out = Vec::new();
        while let Some(s) = a.start_next() {
            match s {
                Start::Write { job, limit_w } => {
                    written.push(limit_w);
                    let r = write(limit_w);
                    out.push(a.finish(job, r).expect("laufender Auftrag").0);
                }
                Start::Done { outcome, .. } => out.push(outcome),
            }
        }
        out
    }

    fn ok(_: Option<f64>) -> Result<(), String> {
        Ok(())
    }

    // Node test/eebus-application.test.js „Arbiter: kleinste Grenze gilt, Aufheben schreibt den alten Wert zurück (null)“.
    #[test]
    fn kleinste_gilt_aufheben_schreibt_zurueck() {
        let mut a = FeedInLimitArbiter::default();
        let mut w = Vec::new();
        for (src, lim) in [("dv", Some(20000.0)), ("eebus_lpp", Some(8000.0)), ("dv", Some(12000.0)), ("eebus_lpp", None), ("dv", None)] {
            a.set(src, lim, || false);
            drain(&mut a, &mut w, ok);
        }
        assert_eq!(w, vec![Some(20000.0), Some(8000.0), Some(12000.0), None]);
        assert_eq!(a.effective(), None);
    }

    // „Arbiter: ohne vorherige Grenze wird beim Aufheben nichts geschrieben“.
    #[test]
    fn ohne_grenze_nichts() {
        let mut a = FeedInLimitArbiter::default();
        assert_eq!(a.set("eebus_lpp", None, || false).reply, Reply::Follows(None));
        assert!(!a.busy());
    }

    // „Arbiter: Schreibfehler wird an den Aufrufer gemeldet, der nächste Versuch schreibt erneut“.
    #[test]
    fn schreibfehler_gemeldet_naechster_versuch_schreibt() {
        let mut a = FeedInLimitArbiter::default();
        let mut w = Vec::new();
        assert!(matches!(a.set("eebus_lpp", Some(5000.0), || false).reply, Reply::Queued(_)));
        assert_eq!(drain(&mut a, &mut w, |_| Err("modbus".into())), vec![JobOutcome::Failed("modbus".into())]);
        assert!(matches!(a.set("eebus_lpp", Some(5000.0), || false).reply, Reply::Queued(_)));
        drain(&mut a, &mut w, ok);
        assert_eq!(w, vec![Some(5000.0), Some(5000.0)]);
    }

    // Node test/nothalt-als-ob-aus.test.js „Begrenzer 2706 im Not-Halt: DV-/Steuerbox-Grenze einmal zurück auf die feste
    // Grenze, danach still; nach dem Aufheben wieder“.
    #[test]
    fn not_halt_feste_grenze_bleibt() {
        let mut a = FeedInLimitArbiter::default();
        let mut w = Vec::new();
        a.set("fixed", Some(6000.0), || false);
        a.set("dv", Some(3000.0), || false);
        drain(&mut a, &mut w, ok);
        assert_eq!(w, vec![Some(6000.0), Some(3000.0)]);
        a.emergency_stop();
        assert_eq!(drain(&mut a, &mut w, ok), vec![JobOutcome::EmergencyApplied(Some(6000.0))]);
        assert_eq!(w.last(), Some(&Some(6000.0)), "DV-Teilvorgabe einmal zurückgenommen, feste Grenze bleibt");
        let mut logs = Vec::new();
        logs.extend(a.set("dv", Some(1000.0), || true).logs);
        logs.extend(a.set("eebus_lpp", Some(2000.0), || true).logs);
        logs.extend(a.set("fixed", Some(5000.0), || true).logs);
        logs.extend(a.reapply(|| true).logs);
        drain(&mut a, &mut w, ok);
        assert_eq!(w.len(), 3, "im Not-Halt kein Write mehr – auch kein Nachprüfen");
        let names: Vec<_> = logs
            .iter()
            .map(|l| match l {
                Log::BlockedNotHalt { source, .. } => source.as_str(),
                Log::Applied { .. } => "?",
            })
            .collect();
        assert_eq!(names, ["dv", "eebus_lpp", "fixed", "reapply"], "je Quelle eine Meldung");
        assert!(a.set("dv", Some(1000.0), || true).logs.is_empty(), "zweite Sperre derselben Quelle schweigt");
        a.set("fixed", Some(5000.0), || false);
        drain(&mut a, &mut w, ok);
        assert_eq!(w.last(), Some(&Some(1000.0)), "nach dem Aufheben gilt wieder die kleinste Grenze");
    }

    // „Begrenzer 2706 ohne DV-/Steuerbox-Grenze: im Not-Halt nichts zu neutralisieren“.
    #[test]
    fn not_halt_ohne_eigene_grenze_nichts() {
        let mut a = FeedInLimitArbiter::default();
        let mut w = Vec::new();
        a.emergency_stop();
        assert_eq!(drain(&mut a, &mut w, ok), vec![JobOutcome::EmergencyUnchanged]);
        assert!(w.is_empty());
    }

    // Begrenzer: Die Neutralisierung wartet auf einen laufenden DV-Write; eine während des Wartens geänderte feste
    // Grenze schreibt die Neutralisierung nicht mit.
    #[test]
    fn not_halt_wartet_auf_laufenden_write_und_haelt_eintrittsstand() {
        let mut a = FeedInLimitArbiter::default();
        let mut w = Vec::new();
        a.set("fixed", Some(6000.0), || false);
        drain(&mut a, &mut w, ok);
        a.set("dv", Some(3000.0), || false);
        let Some(Start::Write { job, limit_w: Some(3000.0) }) = a.start_next() else { panic!("DV-Write läuft") };
        let es = a.emergency_stop();
        let changed = a.set("fixed", Some(0.0), || true);
        assert_eq!(changed.reply, Reply::Follows(Some(es)), "gesperrt, folgt der Rücknahme");
        assert_eq!(a.start_next(), None, "Rücknahme wartet auf den laufenden Write");
        a.finish(job, Ok(())).expect("DV fertig");
        let Some(Start::Write { job, limit_w }) = a.start_next() else { panic!("Rücknahme schreibt") };
        assert_eq!(limit_w, Some(6000.0), "Stand beim Eintritt, nicht die neue Grenze 0");
        assert_eq!(a.finish(job, Ok(())).expect("fertig").0.emergency_reply(), EmergencyReply::Applied(Some(6000.0)));
    }

    // Node test/c2-nothalt-release.test.js: scheitert die Rücknahme (Tor sperrt), meldet sie `ok: false`, kein Wiederholen.
    #[test]
    fn not_halt_ruecknahme_scheitert_einmal() {
        let mut a = FeedInLimitArbiter::default();
        let mut w = Vec::new();
        a.set("dv", Some(3000.0), || false);
        drain(&mut a, &mut w, ok);
        a.emergency_stop();
        let out = drain(&mut a, &mut w, |_| Err("config_unsafe_config_broken".into()));
        assert_eq!(out[0].emergency_reply(), EmergencyReply::Failed("config_unsafe_config_broken".into()));
        assert_eq!(w, vec![Some(3000.0), None], "genau ein Versuch, Zurückschreiben auf den Wert vor DVhub");
        assert!(!a.busy());
    }

    #[test]
    fn rundung_wie_node() {
        assert_eq!(normalize_limit_w(2500.5), 2501.0);
        assert_eq!(normalize_limit_w(-0.4).to_bits(), 0.0f64.to_bits());
        assert!(normalize_limit_w(f64::NAN).is_nan());
        let mut a = FeedInLimitArbiter::default();
        a.set("dv", Some(f64::NAN), || false);
        assert_eq!(a.effective(), None, "NaN begrenzt nicht");
    }
}
