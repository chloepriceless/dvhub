//! Gescheiterte Rücknahmen beim Not-Halt: begrenzt wiederholen und je Gerät anzeigen (Entscheidung 21.12.2026,
//! `docs/entwurf/NOT-HALT-VORRANG.md`). Eine Schicht für alle Hersteller; der Treiber liefert nur Versuch und Ergebnis
//! (`BatteryActuator::emergency_stop_retry`).
//!
//! **Ein Eintrag je Ziel** ([`Entry`]: Wert, Zustand, Versuche) ist der einzige Merkstand. Er entsteht vor dem Write der Vorgabe
//! (Geräte-Dienste: beim Druck, denn nur sie wissen, was sie steuern) und verschwindet erst mit dem Nachweis, dass am Gerät nichts
//! mehr von DVhub steht. Der erste Versuch läuft im Not-Halt selbst (`emergency_stop.rs`), für Vorgaben im Zustand des Regeltakts im
//! nächsten Takt ([`State::Tick`]). Jedes Ergebnis geht durch [`Releases::resolve`]; was offen bleibt, wiederholt je Gruppe genau eine
//! Schleife. Die Wiederholungen laufen ohne die Kern-Sperre (außer `halt_inverter`); ein stummes Gerät hält weder den Takt noch
//! die Bedienung auf.
//!
//! Der Stand überlebt einen Neustart (`control_state.json`, [`Releases::persisted`]). Danach schreibt nichts von selbst; erst ein
//! erneuter Druck versucht es, und nur, wenn am Gerät noch der eigene Wert steht. Was sich danach nicht nachweisen lässt, bleibt
//! als offen stehen – „nichts zu tun“ eines Treibers, der seinen Speicher verloren hat, gilt nicht als zurückgesetzt.

use crate::halt_grid_setpoint::TARGET as SETPOINT;
use crate::regeltakt::{Kern, KernState};
use dvhub_core::Severity;
use dvhub_core::ports::actuators::{
    RELEASE_NOT_APPLIED, RELEASE_OUTCOME_ACCEPTED, RELEASE_OUTCOME_NOT_DELIVERED, RELEASE_OUTCOME_UNKNOWN, RELEASE_UNCONFIRMED,
    release_is_open,
};
use serde_json::{Value, json};
use std::time::Duration;

/// Abstände der Wiederholungen nach dem jeweils vorigen Versuch: 5 Stück, zusammen 2 Minuten.
pub const RETRY_AFTER: [Duration; 5] =
    [Duration::from_secs(5), Duration::from_secs(10), Duration::from_secs(20), Duration::from_secs(35), Duration::from_secs(50)];
/// Versuche insgesamt: der erste im Not-Halt und die Wiederholungen.
pub const MAX_ATTEMPTS: u32 = 1 + RETRY_AFTER.len() as u32;
/// Kennung des Systemhinweises.
pub const WARNING_ID: &str = "emergency_stop_release_open";
/// So lange (und mindestens zwei Takte) wartet eine Rücknahme höchstens auf den Regeltakt.
const TICK_WAIT: Duration = Duration::from_secs(60);
/// Beim Beenden bekommt ein letzter Versuch höchstens so lange.
const LAST_ATTEMPT: Duration = Duration::from_secs(4);

const WALLBOX: &str = "wallbox";
const BATTERY: [&str; 2] = ["batteryEms", "batteryActuators"];
/// Vorgaben im Zustand des Regeltakts (`halt_inverter`).
pub(crate) const FEED_IN_LIMIT: &str = "feedInLimit";
pub(crate) const PV_BLOCK: &str = "pvBlock";
pub(crate) const ZERO_FEED_IN: &str = "zeroFeedIn";
pub(crate) const FEED_IN_CAP: &str = "feedInCap";
pub(crate) const SECOND_GX: &str = "gx2";
const AFTER_RESTART: &str = "nach einem Neustart nicht feststellbar, ob dort noch eine Vorgabe von DVhub steht";
/// Ziele, deren Rücknahme wiederholt werden kann. Jede Gruppe läuft für sich: ein langsames Gerät hält kein anderes auf.
pub(crate) const GROUPS: [&[&str]; 11] = [
    &BATTERY,
    &[SETPOINT],
    &[WALLBOX],
    &["heater"],
    &["devices"],
    &["eebus"],
    &[FEED_IN_LIMIT],
    &[PV_BLOCK],
    &[ZERO_FEED_IN],
    &[FEED_IN_CAP],
    &[SECOND_GX],
];

/// Zustand eines Eintrags.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) enum State {
    /// Kein Not-Halt: DVhub gibt das gerade vor.
    #[default]
    Standing,
    /// Not-Halt: den ersten Versuch macht der nächste Takt (`halt_inverter`), höchstens bis [`TICK_WAIT`].
    Tick,
    /// Ein Versuch läuft oder beginnt gleich.
    Running,
    /// Gescheitert; nächster Versuch nach monotoner Uhr, daneben die Uhrzeit für die Anzeige.
    Retry(tokio::time::Instant, i64),
    /// Nicht zurückgesetzt, keine Wiederholung mehr.
    GaveUp,
    /// Zurückgesetzt; nur noch Anzeige bis zum Aufheben.
    Released,
}

/// Eine Vorgabe von DVhub und der Stand ihrer Rücknahme.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Entry {
    /// Ziel der Not-Halt-Antwort (`batteryActuators`, `wallbox` …).
    pub(crate) target: String,
    /// Gerät innerhalb des Ziels (`goodwe-et`), sonst wie `target`.
    device: String,
    /// Bestätigter und danach gesendete, unbestätigte Werte (Zeitüberschreitung: kann trotzdem angekommen sein), soweit der Nachweis
    /// sie braucht.
    pub(crate) values: Vec<f64>,
    /// Zeitpunkt des letzten bestätigten Writes (MQTT: nur später Empfangenes zählt).
    pub(crate) at: i64,
    pub(crate) state: State,
    attempts: u32,
    error: String,
    /// Was mit dem Abschaltbefehl geschah (`RELEASE_OUTCOME_*`), leer = offen.
    outcome: String,
    /// Aus einem früheren Lauf von DVhub: der Treiber weiß nichts mehr davon.
    pub(crate) restored: bool,
}

impl Entry {
    fn new(target: &str, state: State) -> Self {
        Self { target: target.into(), device: target.into(), state, ..Self::default() }
    }

    fn is_open(&self) -> bool {
        matches!(self.state, State::Retry(..) | State::GaveUp)
    }

    /// Netz-Sollwert ungleich 0, den DVhub vorgibt; kein Not-Halt.
    pub(crate) fn is_own_setpoint(&self) -> bool {
        self.target == SETPOINT && self.state == State::Standing && self.last_value().is_some()
    }

    /// Zuletzt gesendeter Wert ungleich 0, auch ein unbestätigter.
    pub(crate) fn last_value(&self) -> Option<f64> {
        self.values.iter().rev().copied().find(|v| v.is_finite() && *v != 0.0)
    }

    fn is_running(&self) -> bool {
        matches!(self.state, State::Tick | State::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Phase {
    #[default]
    Free,
    /// Gedrückt, der Durchgang hat noch nicht begonnen.
    Pressed,
    /// Bis zum Aufheben ist jeder weitere Druck ein erneuter.
    Entered,
}

/// Stand der Rücknahmen.
#[derive(Debug, Default)]
pub(crate) struct Releases {
    entries: Vec<Entry>,
    phase: Phase,
    /// Ein Durchgang steht aus oder läuft: niemand weiß, ob etwas offen bleibt.
    pending: bool,
    /// Zeitpunkt des letzten Drucks.
    pressed_at: i64,
    /// Kennung des laufenden Durchgangs; eine Wiederholung aus einem früheren endet.
    run: u64,
    /// Durchgang, für den die Wiederholung der Gruppe läuft (0 = keine).
    loops: [u64; GROUPS.len()],
}

/// Welche Vorgaben den Zustand des Regeltakts spiegeln ([`Releases::sync`]).
const TICK_TARGETS: [&str; 3] = [PV_BLOCK, ZERO_FEED_IN, FEED_IN_CAP];

fn label(target: &str, device: &str) -> String {
    match target {
        "batteryEms" => "Akku (Sungrow)".into(),
        "batteryActuators" if device == target => "Akku".into(),
        "batteryActuators" => format!("Akku ({device})"),
        "gridSetpointW" => "Akku (Netz-Sollwert am Wechselrichter)".into(),
        "wallbox" => "Wallbox".into(),
        "heater" => "Heizstab".into(),
        "eebus" => "EEBUS-Gerät".into(),
        FEED_IN_LIMIT => "Einspeisegrenze".into(),
        PV_BLOCK => "PV-Abregelung am Wechselrichter".into(),
        ZERO_FEED_IN => "Nulleinspeise-Grenze am Wechselrichter".into(),
        FEED_IN_CAP => "Leistungsgrenze am Wechselrichter".into(),
        SECOND_GX => "Akku (zweites Victron-GX)".into(),
        "peakShaving" => "Peak Shaving im Wechselrichter".into(),
        "devices" => "Schaltgerät".into(),
        _ => "Von DVhub gesteuertes Gerät".into(),
    }
}

fn noun(target: &str) -> &'static str {
    match target {
        "batteryEms" | "batteryActuators" | "gridSetpointW" | SECOND_GX => "Akku",
        "wallbox" => "Wallbox",
        "heater" => "Heizstab",
        FEED_IN_LIMIT => "Einspeisegrenze",
        PV_BLOCK => "PV-Abregelung",
        ZERO_FEED_IN | FEED_IN_CAP => "PV-Leistungsgrenze",
        "peakShaving" => "Peak Shaving",
        _ => "Gerät",
    }
}

fn error_of(r: &Value) -> String {
    let known = match r.get("release").and_then(Value::as_str) {
        Some(RELEASE_UNCONFIRMED) => "Abschaltbefehl gesendet, vom Gerät noch nicht bestätigt",
        Some(RELEASE_NOT_APPLIED) => "Abschaltbefehl vom Gerät nicht übernommen",
        _ => "unknown",
    };
    r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(known).to_string()
}

/// Feld `outcome`: vom Treiber, sonst heißt ein Fehlschlag ohne Annahme durch das Gerät „nicht angekommen“.
fn outcome_of(r: &Value) -> String {
    let failed = r.get("ok") == Some(&Value::Bool(false)) && r.get("release").is_none();
    r.get("outcome").and_then(Value::as_str).unwrap_or(if failed { RELEASE_OUTCOME_NOT_DELIVERED } else { "" }).to_string()
}

/// Das Gerät wurde wirklich zurückgenommen (nicht nur übersprungen, weil DVhub nichts vorgab). Heizstab und Schaltgeräte melden
/// auch ohne Vorgabe ein bloßes `{ok:true}`: ohne nähere Angabe steht nichts da.
fn was_released(target: &str, v: &Value) -> bool {
    (BATTERY.contains(&target) || v.as_object().is_some_and(|m| m.len() > 1))
        && v.get("ok") == Some(&Value::Bool(true))
        && !dvhub_config::js::truthy(v.get("skipped"))
        && !release_is_open(v)
}

/// Übersprungen mit Nachweis: am Gerät steht nichts (mehr) von DVhub, oder es gibt dort gar keinen Treiber. Die
/// Wallbox-Brücke meldet `not_dvhub_state` erst, nachdem sie die Box gefragt hat.
fn proven_clean(v: &Value) -> bool {
    v.get("ok") == Some(&Value::Bool(true))
        && matches!(v.get("reason").and_then(Value::as_str), Some("already_neutral" | "foreign_setpoint" | "foreign_ems_mode" | "none"))
        || (v.get("ok") == Some(&Value::Bool(true)) && v.get("skipped").and_then(Value::as_str) == Some("not_dvhub_state"))
}

/// Ergebnisse je Gerät eines Ziels: der Akku-Rahmen führt sie unter `actuators`, alle anderen melden sich als eines.
fn per_device<'a>(target: &'a str, r: &'a Value) -> Vec<(&'a str, &'a Value)> {
    match r.get("actuators").and_then(Value::as_object) {
        Some(m) => m.iter().map(|(n, v)| (n.as_str(), v)).collect(),
        None => vec![(target, r)],
    }
}

impl Releases {
    pub(crate) fn entry(&self, target: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.target == target)
    }

    fn entry_or_new(&mut self, target: &str, state: State) -> &mut Entry {
        let i = self.entries.iter().position(|e| e.target == target).unwrap_or_else(|| {
            self.entries.push(Entry::new(target, state));
            self.entries.len() - 1
        });
        &mut self.entries[i]
    }

    fn remove(&mut self, target: &str) {
        self.entries.retain(|e| e.target != target);
    }

    /// Eine Vorgabe geht gleich hinaus. Im Not-Halt lässt das Tor sie nicht mehr durch.
    pub(crate) fn sending(&mut self, target: &str, value: Option<f64>) {
        if self.phase != Phase::Free {
            return;
        }
        let e = self.entry_or_new(target, State::Standing);
        e.state = State::Standing;
        if let Some(v) = value {
            if !e.values.contains(&v) {
                e.values.push(v);
            }
            if e.values.len() > 8 {
                // Der bestätigte Wert steht vorn und bleibt.
                e.values.remove(1);
            }
        }
    }

    /// Die Vorgabe steht nachweislich am Gerät; `None` = zurückgenommen.
    pub(crate) fn confirmed(&mut self, target: &str, value: Option<f64>, at: i64) {
        match (value, self.entries.iter_mut().find(|e| e.target == target)) {
            (Some(v), Some(e)) => (e.values, e.at, e.restored) = (vec![v], at, false),
            // Im Not-Halt schließt das Ergebnis der Rücknahme den Eintrag.
            (None, Some(e)) if e.state == State::Standing || e.is_open() && self.phase == Phase::Free => self.remove(target),
            _ => {}
        }
    }

    /// Das Tor hat `value` nicht hinausgelassen.
    pub(crate) fn not_sent(&mut self, target: &str, value: f64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.target == target) {
            // Der bestätigte Wert steht vorn und bleibt.
            let keep = usize::from(e.at > 0);
            if let Some(i) = e.values.iter().skip(keep).position(|v| *v == value) {
                e.values.remove(i + keep);
            }
        }
    }

    /// Vorgaben, die im Zustand des Regeltakts stehen (`standing`: Ziel und Wert), solange der Not-Halt nicht vollzogen ist.
    pub(crate) fn sync(&mut self, standing: &[(&str, Option<f64>)]) {
        let state = if self.phase == Phase::Free { State::Standing } else { State::Tick };
        self.entries.retain(|e| !TICK_TARGETS.contains(&e.target.as_str()) || standing.iter().any(|(t, _)| *t == e.target));
        for (t, v) in standing {
            let e = self.entry_or_new(t, state);
            e.state = state;
            // Ein zuletzt gesendeter, nicht bestätigter Wert kann trotzdem am Gerät stehen.
            if let Some(v) = v
                && (e.values.last() == Some(v) || !e.values.contains(v))
            {
                e.values = vec![*v];
            }
        }
    }

    /// Not-Halt gedrückt. `candidates`: Geräte-Dienste, die etwas steuern könnten; erst ihr Ergebnis sagt es.
    pub(crate) fn pressed(&mut self, now: i64, candidates: &[&str]) {
        self.pending = true;
        self.pressed_at = now;
        if self.phase != Phase::Free {
            return;
        }
        self.phase = Phase::Pressed;
        self.run += 1;
        self.entries.retain(|e| e.target != SETPOINT || e.values.iter().any(|v| v.is_finite() && *v != 0.0));
        for e in &mut self.entries {
            e.state = if TICK_TARGETS.contains(&e.target.as_str()) { State::Tick } else { State::Running };
            e.attempts = 0;
        }
        for t in candidates {
            self.entry_or_new(t, State::Running);
        }
    }

    /// Start im gespeicherten Halt, auch ohne lesbare Datei: jeder weitere Druck ist ein erneuter.
    pub(crate) fn restored_halt(&mut self) {
        self.phase = Phase::Entered;
    }

    /// Nach dem Neustart gefundene eigene Vorgabe, die noch nirgends steht.
    pub(crate) fn add_restored(&mut self, target: &str) {
        let state = if self.phase == Phase::Free { State::Standing } else { State::GaveUp };
        if self.entry(target).is_none() {
            self.entries.push(Entry { error: AFTER_RESTART.into(), restored: true, ..Entry::new(target, state) });
        }
    }

    /// `true`: dieser Druck vollzieht den Not-Halt; `false`: er war es schon.
    pub(crate) fn enter(&mut self) -> bool {
        std::mem::replace(&mut self.phase, Phase::Entered) != Phase::Entered
    }

    /// Der Durchgang ist fertig.
    pub(crate) fn passed(&mut self) {
        self.pending = false;
    }

    /// Diese Vorgabe bleibt mit Absicht stehen.
    pub(crate) fn keep_standing(&mut self, target: &str) {
        for e in self.entries.iter_mut().filter(|e| e.target == target) {
            e.state = State::Standing;
        }
    }

    pub(crate) fn waits_for_tick(&self, target: &str) -> bool {
        self.entry(target).is_some_and(|e| e.state == State::Tick)
    }

    /// Ergebnis eines Versuchs für `target` – der einzige Weg, auf dem ein Eintrag zurückgesetzt, offen oder gelöscht wird. Betroffen
    /// sind die Geräte, deren Versuch lief ([`State::Running`], [`State::Tick`]). Liefert die Meldungen fürs Protokoll.
    fn resolve(&mut self, target: &str, r: &Value, now: i64) -> Vec<(&'static str, Value, Severity)> {
        let due: Vec<Entry> = self.entries.iter().filter(|e| e.target == target && e.is_running()).cloned().collect();
        self.entries.retain(|e| e.target != target || !e.is_running());
        let whole = due.iter().find(|e| e.device == e.target);
        let mut log = Vec::new();
        let first = due.is_empty() && self.entry(target).is_none();
        let results = if r.is_null() { Vec::new() } else { per_device(target, r) };
        for (device, v) in &results {
            // Ein Ziel ohne Geräteangabe (Druck, Neustart) steht für alle seine Geräte.
            let known = due.iter().find(|e| e.device == *device).or(whole);
            if known.is_none() && !first {
                continue;
            }
            let mut e = known.cloned().unwrap_or_else(|| Entry::new(target, State::Running));
            e.device = (*device).into();
            e.attempts += 1;
            let again = e.attempts > 1;
            if was_released(target, v) {
                if again {
                    log.push(("emergency_stop_release_recovered", json!({"device": device, "attempts": e.attempts}), Severity::Warn));
                }
                e.state = State::Released;
                self.entries.push(e);
                continue;
            }
            let open = release_is_open(v);
            // „Nichts zu tun“ räumt nur auf, wenn der Treiber die Vorgabe selbst kannte oder es am Gerät nachgewiesen ist.
            if !open && (proven_clean(v) || !e.restored) {
                if again || e.restored {
                    let reason = v.get("reason").or_else(|| v.get("skipped"));
                    let d = json!({"device": device, "attempts": e.attempts, "reason": reason});
                    log.push(("emergency_stop_release_not_ours", d, Severity::Info));
                }
                continue;
            }
            e.error = if open { error_of(v) } else { AFTER_RESTART.to_string() };
            e.outcome = if open { outcome_of(v) } else { String::new() };
            let wait = RETRY_AFTER.get(e.attempts as usize - 1).filter(|_| open && may_retry(v) && retryable(target));
            e.state = match wait {
                Some(w) => State::Retry(tokio::time::Instant::now() + *w, now + w.as_millis() as i64),
                None => State::GaveUp,
            };
            if wait.is_none() && (again || e.restored) {
                log.push(gave_up(&e));
            }
            self.entries.push(e);
        }
        // Ohne Ergebnis: im ersten Durchgang hatte der Dienst nichts zu tun; sonst kann er nicht wiederholen.
        let silent = due.into_iter().filter(|e| {
            let answered = results.iter().any(|(d, _)| *d == e.device) || (e.device == e.target && !results.is_empty());
            !answered && (e.restored || e.attempts > 0)
        });
        for mut e in silent {
            e.attempts += 1;
            e.error = if e.restored { AFTER_RESTART } else { "keine Wiederholung möglich" }.into();
            e.state = State::GaveUp;
            log.push(gave_up(&e));
            self.entries.push(e);
        }
        log
    }

    /// Offenes der Gruppe geht in den nächsten Versuch; `fresh`: ein erneuter Druck beginnt von vorn, auch Aufgegebenes.
    fn start_attempt(&mut self, group: usize, fresh: bool) -> Vec<Entry> {
        let mut due = Vec::new();
        for e in self.entries.iter_mut().filter(|e| GROUPS[group].contains(&e.target.as_str())) {
            if matches!(e.state, State::Retry(..)) || (fresh && e.state == State::GaveUp) {
                e.state = State::Running;
                if fresh {
                    e.attempts = 0;
                }
                due.push(e.clone());
            }
        }
        due
    }

    /// Für `control_state.json`: jede noch nicht zurückgesetzte Vorgabe; `null` = keine. `setpoint`: dazu der eigene Netz-Sollwert, den
    /// DVhub gerade vorgibt (`standing`) – ohne Netz-Standard nimmt ihn nach einem Neustart sonst niemand zurück.
    pub(crate) fn persisted(&self, setpoint: bool) -> Value {
        let open: Vec<Value> = self
            .entries
            .iter()
            .filter(|e| e.is_open() || e.is_running() || setpoint && e.is_own_setpoint())
            .map(|e| {
                let error = if e.error.is_empty() { AFTER_RESTART } else { &e.error };
                let mut v =
                    json!({"target": e.target, "device": e.device, "values": e.values, "at": e.at, "attempts": e.attempts, "error": error});
                if e.state == State::Standing {
                    v["standing"] = json!(true);
                }
                if !e.outcome.is_empty() {
                    v["outcome"] = json!(e.outcome);
                }
                v
            })
            .collect();
        if open.is_empty() { Value::Null } else { json!(open) }
    }

    /// Nach einem Neustart im Not-Halt: anzeigen, aber nicht von selbst schreiben.
    pub(crate) fn restore(&mut self, saved: Option<&Value>) {
        let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        self.entries = saved
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
            .map(|v| Entry {
                target: text(v, "target"),
                device: text(v, "device"),
                values: v.get("values").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_f64).collect(),
                at: v.get("at").and_then(Value::as_i64).unwrap_or(0),
                state: if v.get("standing") == Some(&Value::Bool(true)) { State::Standing } else { State::GaveUp },
                attempts: v.get("attempts").and_then(Value::as_u64).unwrap_or(1) as u32,
                error: text(v, "error"),
                outcome: text(v, "outcome"),
                restored: true,
            })
            .collect();
    }

    /// Feld `emergencyStop.release`: `open` = mindestens ein Gerät ist nicht zurückgesetzt; `pending` (nur wenn wahr) = der
    /// erste Durchgang läuft noch. `state` je Gerät: `running` (läuft), `released` (zurückgesetzt), `retrying`/`failed`
    /// (nicht zurückgesetzt, wird wiederholt bzw. aufgegeben). `outcome` bei den offenen: `RELEASE_OUTCOME_*`.
    pub(crate) fn slice(&self) -> Value {
        let open = |e: &&Entry| e.is_open();
        let brief = |e: &Entry, state: &str| json!({"device": e.device, "label": label(&e.target, &e.device), "kind": noun(&e.target), "state": state});
        let mut devices: Vec<Value> = Vec::new();
        for e in self.entries.iter().filter(open) {
            let next = if let State::Retry(_, at) = e.state { Some(at) } else { None };
            let mut d = brief(e, if next.is_some() { "retrying" } else { "failed" });
            d["attempts"] = json!(e.attempts);
            d["maxAttempts"] = json!(if retryable(&e.target) { MAX_ATTEMPTS } else { 1 });
            d["nextAttemptAt"] = json!(next);
            d["error"] = json!(e.error);
            if !e.outcome.is_empty() {
                d["outcome"] = json!(e.outcome);
            }
            devices.push(d);
        }
        let any = !devices.is_empty();
        devices.extend(self.entries.iter().filter(|e| e.is_running()).map(|e| brief(e, "running")));
        devices.extend(self.entries.iter().filter(|e| e.state == State::Released).map(|e| brief(e, "released")));
        let mut r = json!({"open": any, "devices": devices});
        if self.pending {
            r["pending"] = json!(true);
        }
        r
    }

    fn warning(&self) -> Option<String> {
        let open: Vec<&Entry> = self.entries.iter().filter(|e| e.is_open()).collect();
        if open.is_empty() {
            return None;
        }
        // Angenommen oder nicht feststellbar ist etwas anderes als „nicht zurückgesetzt“.
        let (unproven, failed): (Vec<&&Entry>, Vec<&&Entry>) =
            open.iter().partition(|e| [RELEASE_OUTCOME_ACCEPTED, RELEASE_OUTCOME_UNKNOWN].contains(&e.outcome.as_str()));
        let mut nouns: Vec<&str> = failed.iter().map(|e| noun(&e.target)).collect();
        nouns.dedup();
        let names: Vec<String> = failed.iter().map(|e| label(&e.target, &e.device)).collect();
        let next = if open.iter().any(|e| matches!(e.state, State::Retry(..))) {
            "DVhub versucht es noch einige Male, nur mit dem Abschaltbefehl."
        } else {
            "DVhub versucht es nicht weiter; ein erneuter Druck auf Not-Halt beginnt neu."
        };
        let mut parts = Vec::new();
        if !failed.is_empty() {
            parts.push(format!(
                "{} nicht zurückgesetzt: {}. Die letzte Vorgabe von DVhub kann dort noch wirken. Bitte am Gerät selbst abschalten.",
                nouns.join(" und "),
                names.join(", ")
            ));
        }
        for e in unproven {
            parts.push(format!("{}: {}. Bitte am Gerät prüfen, ob es wieder selbst regelt.", label(&e.target, &e.device), e.error));
        }
        Some(format!("{} {next}", parts.join(" ")))
    }

    /// Aufgehoben: nichts mehr wiederholen, nichts mehr anzeigen (DVhub steuert die Geräte wieder selbst). Ausnahme: `keep`, weil es
    /// niemand sonst zurücknimmt.
    pub(crate) fn resume(&mut self, keep: Option<&str>) {
        self.run += 1;
        self.phase = Phase::Free;
        self.pending = false;
        self.entries.retain(|e| Some(e.target.as_str()) == keep && e.is_open());
        for e in &mut self.entries {
            e.state = State::GaveUp;
        }
    }

    /// Aufgehoben, aber der eigene Netz-Sollwert steht vielleicht noch am Gerät: Er bleibt eigene Vorgabe, bis der erste Write bestätigt ist
    /// ([`Self::confirmed`]; danach gilt der alte Nachweis nicht mehr). Diesen Write macht der Takt: Netz-Standard oder Regel, ohne
    /// beides 0 W (`end_setpoint_without_default`).
    pub(crate) fn keep_setpoint(&mut self, e: Entry) {
        self.remove(SETPOINT);
        self.entries.push(Entry { state: State::Standing, ..e });
    }

    pub(crate) fn open(&self, target: &str) -> Option<&Entry> {
        self.entry(target).filter(|e| e.is_open())
    }
}

fn gave_up(e: &Entry) -> (&'static str, Value, Severity) {
    let text = format!("{} nicht zurückgesetzt. Bitte am Gerät selbst abschalten.", noun(&e.target));
    ("emergency_stop_release_failed", json!({"device": e.device, "attempts": e.attempts, "error": e.error, "text": text}), Severity::Error)
}

fn group_of(target: &str) -> Option<usize> {
    GROUPS.iter().position(|g| g.contains(&target))
}

fn retryable(target: &str) -> bool {
    group_of(target).is_some()
}

/// `retry: false` = der Anbieter kann die Rücknahme nicht nachweisen; Wiederholen änderte nichts.
fn may_retry(r: &Value) -> bool {
    r.get("retry") != Some(&Value::Bool(false))
}

impl Kern {
    pub(crate) fn releases(&self) -> std::sync::MutexGuard<'_, Releases> {
        self.halt_releases.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Scheibe `emergencyStop`. Gedrückt, aber noch nicht vollzogen (der Kern wartet auf ein Gerät), zeigt sie den Halt schon.
    pub(crate) fn emergency_slice(&self, ctrl: &Value) -> Value {
        let release = self.show_releases();
        let paused = dvhub_config::js::truthy(ctrl.get("discretionaryWritesPaused"));
        if paused || !self.ctx.gate.is_halted() {
            return crate::emergency_stop::emergency_stop_slice(ctrl, &self.policy, &release);
        }
        let ctrl = json!({"discretionaryWritesPaused": true, "pausedAt": self.releases().pressed_at, "pausedReason": "operator"});
        crate::emergency_stop::emergency_stop_slice(&ctrl, &self.policy, &release)
    }

    /// Feld `release` und Systemhinweis zum Stand.
    pub(crate) fn show_releases(&self) -> Value {
        let r = self.releases();
        match r.warning() {
            Some(w) => self.ctx.state.warn(WARNING_ID, &w, true),
            None => self.ctx.state.clear_warning(WARNING_ID),
        }
        r.slice()
    }

    /// Erste Rücknahme von `target` beginnt: anzeigen, auch wenn sie Minuten dauert.
    pub(crate) fn release_running(&self, target: &str) {
        self.releases().entry_or_new(target, State::Running).state = State::Running;
        self.publish_halt();
    }

    /// Ergebnis eines Versuchs eintragen; was offen bleibt, wiederholt die eine Schleife seiner Gruppe.
    pub(crate) fn release_result(&self, target: &str, r: &Value) {
        let log = self.releases().resolve(target, r, self.ctx.clock.now_ms());
        for (event, details, sev) in log {
            self.log(event, details, sev);
        }
        if let Some(g) = group_of(target) {
            self.start_loop(g);
        }
        self.publish_halt();
    }

    /// Ein Takt hat eine Vorgabe des Regeltakts zurückgenommen (`Ok`) oder es vergeblich versucht (`Err`).
    pub(crate) fn tick_result(&self, target: &str, result: Result<(), String>) {
        if self.releases().waits_for_tick(target) {
            let r = result.map_or_else(|e| json!({"ok": false, "error": e}), |()| json!({"ok": true, "value": 0}));
            self.release_result(target, &r);
        }
    }

    /// Frist für [`State::Tick`]: Übergeht der Takt eine Vorgabe (Einstellung inzwischen geändert), gilt sein Versuch als gescheitert. Damit
    /// wird sie wie jede andere wiederholt und angezeigt, statt still auf „läuft“ zu bleiben. `paused_at` kennzeichnet diesen Halt.
    pub(crate) fn limit_wait_for_tick(&self, st: &KernState, paused_at: i64) {
        if !TICK_TARGETS.iter().any(|t| self.releases().waits_for_tick(t)) {
            return;
        }
        debug_assert!(st.paused());
        let Some(kern) = self.me.upgrade() else { return };
        let ticks = Duration::from_millis(2 * crate::service::evaluate_interval_ms(&self.ctx.config.effective_resolved()));
        tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(ticks.max(TICK_WAIT)) => {}
                () = kern.ctx.shutdown.wait() => return,
            }
            // Unter der Kern-Sperre: kein Takt ist gerade mitten in dieser Rücknahme.
            let st = kern.st.lock().await;
            if !st.paused() || st.ctrl_get("pausedAt") != Some(&json!(paused_at)) {
                return;
            }
            for t in TICK_TARGETS {
                kern.tick_result(t, Err("vom Regeltakt nicht zurückgenommen (Einstellung geändert oder Gerät nicht bereit)".into()));
            }
            kern.persist_control_state(&st);
            kern.publish(&st);
        });
    }

    /// Schleife einer Gruppe: läuft höchstens einmal und endet, wenn nichts mehr zu wiederholen ist oder ein neuer Durchgang beginnt.
    fn start_loop(&self, group: usize) {
        let Some(kern) = self.me.upgrade() else { return };
        let next = move |r: &mut Releases, run: u64| {
            let of_group = |e: &&Entry| GROUPS[group].contains(&e.target.as_str());
            let due = r.entries.iter().filter(of_group).filter_map(|e| if let State::Retry(at, _) = e.state { Some(at) } else { None });
            let due = due.min().filter(|_| r.run == run);
            if due.is_none() && r.loops[group] == run {
                r.loops[group] = 0;
            }
            due
        };
        let run = {
            let mut r = self.releases();
            let run = r.run;
            if r.loops[group] == run || next(&mut r, run).is_none() {
                return;
            }
            r.loops[group] = run;
            run
        };
        tokio::spawn(async move {
            loop {
                let Some(at) = next(&mut kern.releases(), run) else { return };
                tokio::select! {
                    () = tokio::time::sleep_until(at) => {}
                    () = kern.ctx.shutdown.wait() => return,
                }
                if !kern.attempt(run, group, false).await {
                    return;
                }
                let st = kern.st.lock().await;
                if kern.releases().run == run {
                    kern.persist_control_state(&st);
                }
                kern.publish(&st);
            }
        });
    }

    /// Ein Versuch für alles Offene einer Gruppe; `fresh` = erneuter Druck.
    /// `false`: dieser Durchgang ist vorbei.
    async fn attempt(&self, run: u64, group: usize, fresh: bool) -> bool {
        // Aufheben wartet auf einen laufenden Versuch: danach kommt von hier kein Abschaltbefehl mehr.
        let _one = self.halt_groups[group].lock().await;
        let _attempt = self.halt_attempts.read().await;
        let due = {
            let mut r = self.releases();
            if r.run != run || !self.ctx.gate.is_halted() {
                return false;
            }
            r.start_attempt(group, fresh)
        };
        let Some(first) = due.first() else { return true };
        let task = first.clone();
        let results = self.own_task(move |k| async move { k.release_again(&task).await }).await.unwrap_or_else(|e| {
            // Je Gerät ein Fehlschlag, damit jedes weiter wiederholt wird.
            let of = |t: &str| {
                let own = due.iter().filter(|d| d.target == t && d.device != d.target).map(|d| (d.device.clone(), e.clone()));
                let own: serde_json::Map<String, Value> = own.collect();
                if own.is_empty() { e.clone() } else { json!({"ok": false, "error": e["error"], "actuators": own}) }
            };
            GROUPS[group].iter().map(|t| (t.to_string(), of(t))).collect()
        });
        for t in GROUPS[group].iter().filter(|t| due.iter().any(|e| e.target == **t)) {
            let r = results.iter().find(|(x, _)| x == t).map_or(&Value::Null, |(_, r)| r);
            self.release_result(t, r);
        }
        true
    }

    /// Abschaltbefehl der Gruppe von `first` noch einmal: Ergebnis je Ziel.
    async fn release_again(&self, first: &Entry) -> Vec<(String, Value)> {
        let p = &self.ctx.ports;
        let r = match first.target.as_str() {
            t if BATTERY.contains(&t) => return p.battery.get().emergency_stop_retry().await,
            SETPOINT => self.release_own_setpoint(first).await,
            WALLBOX => p.evcc_bridge.get().emergency_stop_retry().await,
            "heater" => p.heater_halt.get().emergency_stop_retry().await,
            "devices" => p.device_bridge.get().emergency_stop_retry().await,
            "eebus" => p.eebus.get().emergency_stop_retry().await,
            SECOND_GX => {
                let all = p.grid_halt.get().emergency_stop_retry().await;
                all.into_iter().find(|(t, _)| t == SECOND_GX).map_or(Value::Null, |(_, r)| r)
            }
            _ => self.release_in_tick_state(first).await,
        };
        vec![(first.target.clone(), r)]
    }

    /// Alle Gruppen gleichzeitig; keine wartet auf eine andere.
    async fn attempt_all(&self, run: u64, fresh: bool) {
        let mut all = tokio::task::JoinSet::new();
        for g in 0..GROUPS.len() {
            let Some(kern) = self.me.upgrade() else { return };
            all.spawn(async move { kern.attempt(run, g, fresh).await });
        }
        while all.join_next().await.is_some() {}
    }

    /// Geräte-Dienste, die beim Druck etwas steuern könnten; ob es so ist, sagt erst ihr Ergebnis.
    pub(crate) fn candidates(&self) -> Vec<&'static str> {
        let p = &self.ctx.ports;
        let cfg = self.ctx.config.effective_resolved();
        let emulate = |t: &str| cfg.get("controlWrite").and_then(|c| c.get(t)).is_some_and(|c| dvhub_config::js::truthy(c.get("emulate")));
        let battery = emulate(SETPOINT) || emulate("chargeCurrentA");
        let sungrow = crate::regeltakt::sungrow_ems_conf(&cfg);
        let on = |v: Value| dvhub_config::js::truthy(v.get("enabled"));
        [
            ("batteryEms", sungrow),
            ("batteryActuators", battery && !sungrow),
            (WALLBOX, p.evcc_bridge.get().available()),
            ("heater", p.heater_halt.get().status().is_some_and(|s| s.as_object().is_some_and(|m| !m.is_empty()))),
            ("devices", p.device_bridge.get().status().get("devices").and_then(Value::as_array).is_some_and(|d| !d.is_empty())),
            ("eebus", on(p.eebus.get().summary())),
            (SECOND_GX, cfg.get("multiGx").is_some_and(|c| on(c.clone()))),
        ]
        .into_iter()
        .filter_map(|(t, present)| present.then_some(t))
        .collect()
    }

    /// Erneuter Druck im Not-Halt: für alles noch Offene sofort ein neuer erster Versuch, danach wieder Wiederholungen.
    pub(crate) async fn restart_releases(&self) {
        let run = {
            let mut r = self.releases();
            r.run += 1;
            r.run
        };
        self.attempt_all(run, true).await;
        self.releases().passed();
    }

    /// Beenden während offener Wiederholungen: ein letzter Versuch, solange der Transport noch lebt.
    pub(crate) async fn last_release_attempt(&self) {
        let run = {
            let r = self.releases();
            if !r.entries.iter().any(|e| matches!(e.state, State::Retry(..))) {
                return;
            }
            r.run
        };
        let _ = tokio::time::timeout(LAST_ATTEMPT, async {
            self.attempt_all(run, false).await;
            let st = self.st.lock().await;
            self.persist_control_state(&st);
        })
        .await;
    }

    /// [`Releases::sync`] mit dem Zustand des Regeltakts.
    pub(crate) fn sync_releases(&self, st: &KernState) {
        if !st.paused() {
            self.releases().sync(&Self::standing_in_tick_state(st));
        }
    }
}
