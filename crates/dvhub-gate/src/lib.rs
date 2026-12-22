//! Schreibtor – die **einzige** Stelle in dvhub-rs, die nach außen schreiben darf (ARCHITEKTUR.md
//! Leitsatz 2). Treiber und Fachlogik reichen Schreibabsichten als [`GateOp`] ein (VCL-Vertrag v6
//! §0.2, die „Taille“); hier wirken Not-Halt, Frist, Nur-Lesen, Schreibfreigabe je Gerät, Ziel und
//! Freigabestufe, Lease, Einschränkung und „unverändert“, hier entsteht jedes `dvhub.write/2`-Ereignis –
//! **auch für Absichten, die nicht geschrieben werden** (Schema gemeinsam mit Node: `schema/dvhub.write.2.json`).
//!
//! # Vorprüfungen (D.1, Node `services/gate/index.js@84694cce`)
//! In fester Reihenfolge, die erste, die greift, entscheidet ([`PRE_CHECKS`]):
//! 1. `halt` – Not-Halt; nur der Not-Halt-Durchgang (`haltNeutralize`) und eine bestätigte manuelle
//!    Zwangsfreigabe (`manualForceRelease`, H-7) mit festem Literal Richtung Grundzustand kommen durch.
//!    Was vor einem Not-Halt zugelassen wurde, geht auch nach dem Aufheben nie mehr raus (`fenced`).
//! 2. `deadline` – Frist abgelaufen, monoton gemessen ab der Zulassung (A23 b, Node c018a489).
//! 3. `readOnly` – Nur-Lesen.
//! 4. `release` – Schreibfreigabe je Gerät ([`ReleaseState`], R-T2).
//! 5. `target` – unbekanntes Ziel, Freigabestufe.
//! 6. `lease` – Lease-Epoche aktuell, Ressource passt; Freigabezustand seit der Zulassung gewechselt
//!    (R-T5) → verfallen.
//! 7. `constraint` – Einschränkung ([`ConstraintChecker`], Voreinstellung „erlauben“ wie Node; die
//!    durchsetzende Prüfung ist H-4).
//! 8. `unchanged` – unverändert → kein Write (nur `kind: write`).
//!
//! # Not-Halt (Christin, 06./07.11.2026 und 10.11.2026 – ersetzt Plan-E14; VCL v6 A.6)
//! „Als ob die Kiste aus ist“:
//! 1. Beim Eintritt **genau ein** Durchgang, und nur bei Zielen, die DVhub gerade selbst vorgibt
//!    (Besitz-Register [`owner`]). Im Zweifel wird **nicht** gesendet: Rücklesung scheitert, kein
//!    Rücksetzwert bekannt, jemand anderes hat den Wert geändert (Handstart) → nichts.
//! 2. Danach **keine Writes** – aus keiner Quelle. Einzige Ausnahme: die manuelle Zwangsfreigabe (H-7).
//! 3. Lesen und Protokollieren laufen weiter (das Tor sitzt nur vor dem Schreiben).
//! 4. Unlesbarer Steuerzustand (`control_state.json`) → Start im Not-Halt ohne Neutralisierung +
//!    Alarm; fehlende Datei (Erstinstallation) → normal.
//!
//! # Nur-Lesen / Schatten
//! Nur-Lesen (`DVHUB_READ_ONLY=1`, nie aus der Config): jede Absicht `blocked_readonly`, nichts
//! geht raus. Schatten: rechnet wie live, schreibt nie (`shadow_suppressed`) – samt „virtuellem“
//! Besitz, damit auch Not-Halt-Entscheidungen vergleichbar sind. Der Schatten überspringt nur
//! Nur-Lesen und Freigabestufe (Einstellungen des Rechners, nicht der Anlage).

pub mod delivery;
pub mod legacy;
pub mod modbus_sink;
pub mod op;
pub mod opid;
pub mod owner;
pub mod pickup;
pub mod policy;
pub mod release;
pub mod sinks;
pub mod state_file;
pub mod wire;

pub use delivery::{Delivery, SubmitResult, modbus_exception_delivery};
use dvhub_record::write::{
    Cause, EngValue, Impl, Kind, Layer, Mode, Outcome, SchemaTag, StateFlags, Target, TargetKind, Tick, Trust, Value, Wire, WriteEvent,
};
use dvhub_types::Clock;
pub use legacy::{
    LEGACY_RUNS_KEPT, LegacyCall, LegacyFn, LegacyRun, RawCall, RawSend, legacy_read_only_message, legacy_read_only_message_for,
    modbus_address_error,
};
pub use op::{Action, Caps, ConstraintSet, Constraints, GateOp, Lease};
use owner::Register;
pub use pickup::{PickupVerdict, pickup_verdict};
pub use policy::{
    DEFAULT_ORDER, MULTI_GX_DEVICE, NeutralPolicy, PointPolicy, Policies, PolicyCore, RES_BATTERY, RES_PV, SUNGROW_MASTER, SUNGROW_SLAVE,
    TargetClass, inverter_point, multi_gx_policy, sungrow_point, sungrow_policies,
};
pub use release::ReleaseState;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// Die acht Vorprüfungen in fester Reihenfolge (D.1; Node `PRE_CHECKS`). Der Name steht im Ergebnis
/// als `blocked_by`; dazu `shape` (ungültige Form) und `dispatch` (Kodierung/Ziel nicht ausführbar).
pub const PRE_CHECKS: [&str; 8] = ["halt", "deadline", "readOnly", "release", "target", "lease", "constraint", "unchanged"];

/// Was an die Senke geht (Draht-Ebene).
#[derive(Debug, Clone, PartialEq)]
pub struct WireOp {
    /// `opId` des Versuchs (gleich im Ergebnis) – damit die Senke Zustellung und Versuch zuordnen kann.
    pub op_id: String,
    pub action: Action,
    pub device: String,
    pub point: String,
    pub value: EngValue,
    /// Art und Gerät (wie im Ereignis).
    pub target: Target,
    /// Was auf den Draht geht (Modbus: Host, Port, Unit-ID, FC, Adresse, Rohwörter); leer bei Zielen, deren Senke
    /// selbst kodiert. Steht so im Ereignis der Draht-Ebene.
    pub wire: Wire,
    pub timeout_ms: Option<u64>,
    /// Restzeit bis zur Frist beim Übergeben an die Senke.
    pub remaining_ms: Option<i64>,
    /// Generation der Senke bei der **Zulassung** der Absicht (vor jeder Wartezeit). Ein Not-Halt
    /// danach erhöht die Generation → der Transport verwirft den Write (Codex 55fffb7 P1).
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SinkError {
    /// Nachweislich nicht gesendet (Verbindung verweigert, Nur-Lesen im Transport …).
    #[error("nicht gesendet: {0}")]
    NotSent(String),
    /// Nachgewiesene Nichtwirkung (Gegenstelle hat abgelehnt).
    #[error("abgelehnt: {0}")]
    Rejected(String),
    /// Gesendet, Ausgang unbekannt (Zeitüberschreitung) – zählt als angekommen.
    #[error("unbestätigt: {0}")]
    Unknown(String),
    /// Modbus-Ausnahme-Antwort: Einordnung nach Code (H-6, [`modbus_exception_delivery`]).
    #[error("modbus exception {0}")]
    ModbusException(u8),
}

impl SinkError {
    /// Zustellung dieses Ausgangs (§0.2, H-6).
    pub fn delivery(&self) -> Delivery {
        match self {
            Self::NotSent(_) => Delivery::NotSent,
            Self::Rejected(_) => Delivery::Rejected,
            Self::Unknown(_) => Delivery::Unknown,
            Self::ModbusException(c) => modbus_exception_delivery(*c),
        }
    }

    pub fn exception_code(&self) -> Option<u8> {
        match self {
            Self::ModbusException(c) => Some(*c),
            _ => None,
        }
    }

    /// Meldung ohne Präfix (wie die Senke sie lieferte).
    pub fn message(&self) -> String {
        match self {
            Self::NotSent(m) | Self::Rejected(m) | Self::Unknown(m) => m.clone(),
            Self::ModbusException(c) => format!("modbus exception {c}"),
        }
    }
}

/// Frische Rücklesung eines Ziels für die Besitzprüfung.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadBack {
    Value(EngValue),
    /// Ziel lässt sich nicht zurücklesen → Besitz-Register entscheidet allein.
    Unsupported,
    /// Rücklesung gescheitert → im Zweifel nicht senden.
    Failed(String),
}

/// Erfolgreicher Ausgang einer Senke (Node `classifySinkResult`): bei Modbus/HTTP `acked`; MQTT ohne Quittung der
/// Gegenstelle `unknown` + `no_ack`; MQTT ohne Broker und die HTTP-Abholung `unknown` + `pickupPending` (B.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkAck {
    pub delivery: Delivery,
    /// Zusatzgrund im Ergebnis und im Ereignis (`no_ack`, `pickupPending`).
    pub detail: Option<String>,
}

impl SinkAck {
    /// Gegenstelle hat quittiert.
    pub fn acked() -> Self {
        Self { delivery: Delivery::Acked, detail: None }
    }
    /// Übergeben, aber keine Quittung der Gegenstelle (MQTT QoS 0) – zählt als womöglich angekommen.
    pub fn no_ack() -> Self {
        Self { delivery: Delivery::Unknown, detail: Some("no_ack".into()) }
    }
    /// Abholbereit hinterlegt (MQTT ohne Broker, HTTP-Abholung) – kann jederzeit wirken.
    pub fn pickup_pending() -> Self {
        Self { delivery: Delivery::Unknown, detail: Some("pickupPending".into()) }
    }
}

/// Senke: führt Draht-Operationen aus (Modbus/MQTT/HTTP-Adapter; in Tests ein Fake).
pub trait Sink: Send + Sync + 'static {
    fn write(&self, op: &WireOp) -> impl Future<Output = Result<(), SinkError>> + Send;
    /// Wie [`Self::write`], mit der Zustellung des Erfolgs. Vorgabe: `Ok` = quittiert (Modbus, HTTP). MQTT- und
    /// Abhol-Senken überschreiben das ([`SinkAck`]).
    fn write_ack(&self, op: &WireOp) -> impl Future<Output = Result<SinkAck, SinkError>> + Send {
        async move { self.write(op).await.map(|()| SinkAck::acked()) }
    }
    /// Draht-Angaben für Ziele, die die Senke selbst kodiert (MQTT-Topic, HTTP-URL, EEBUS-Befehl, OCPP-Aktion):
    /// füllt `op.wire` vor dem Senden – so steht im Ereignis der Draht-Ebene, was wirklich rausging. `Err` = Ziel nicht
    /// kodierbar → `blocked_gate`/`encode` wie ein Modbus-Kodierfehler. Vorgabe: nichts zu tun.
    fn encode(&self, _op: &mut WireOp) -> Result<(), String> {
        Ok(())
    }
    fn read_back(&self, device: &str, point: &str) -> impl Future<Output = ReadBack> + Send;
    /// Not-Halt: alles, was schon in Transport-Warteschlangen steht, vor dem Draht verwerfen.
    /// Wird **sofort** beim Eintritt aufgerufen, vor dem Warten auf laufende Writes.
    fn fence(&self) {}
    /// Aktuelle Generation (für die Zulassung einer Absicht); ohne Transport-Sperre `None`.
    fn generation(&self) -> Option<u64> {
        None
    }
    /// Nur die Warteschlange **eines** Geräts entwerten (geänderte Richtlinie oder Freigabe; Node `bumpDevice`: die
    /// globale Sperrmarke gehört dem Not-Halt). Vorgabe für Senken ohne Geräte-Trennung: alles.
    fn fence_device(&self, _device: &str) {
        self.fence();
    }
    /// Generation für Writes an `device`: ändert sich mit [`Self::fence`] und [`Self::fence_device`].
    fn generation_for(&self, _device: &str) -> Option<u64> {
        self.generation()
    }
    /// Roh-Register-Weg (D.2): bietet die Senke `sink` diese Modbus-Funktion an (Node `sinks[sink].legacy[fn]`)?
    /// Vorgabe: nein – nur Modbus-Senken und der Verteiler sagen ja.
    fn legacy_offered(&self, _sink: &str, _func: legacy::LegacyFn) -> bool {
        false
    }
    /// Art der Senke `sink` für das Ereignis eines Roh-Writes (Node `EVENT_TARGET_KIND[sinks[sink].kind]`). Vorgabe:
    /// keine (dann die Zielart der Richtlinie).
    fn legacy_kind(&self, _sink: &str) -> Option<TargetKind> {
        None
    }
    /// Roh-Weg MQTT: Topic, unter dem die Senke `sink` den Punkt schreibt (für die Lese-Modus-Zeile, Node
    /// `readOnlyWhat`). Vorgabe: keins.
    fn legacy_topic(&self, _sink: &str, _point: &str) -> Option<String> {
        None
    }
}

/// Eine geteilte Senke ist eine Senke (das Tor hält den Verteiler, die Verdrahtung schließt Geräte an).
impl<S: Sink> Sink for std::sync::Arc<S> {
    fn write(&self, op: &WireOp) -> impl Future<Output = Result<(), SinkError>> + Send {
        (**self).write(op)
    }
    fn write_ack(&self, op: &WireOp) -> impl Future<Output = Result<SinkAck, SinkError>> + Send {
        (**self).write_ack(op)
    }
    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        (**self).encode(op)
    }
    fn read_back(&self, device: &str, point: &str) -> impl Future<Output = ReadBack> + Send {
        (**self).read_back(device, point)
    }
    fn fence(&self) {
        (**self).fence();
    }
    fn generation(&self) -> Option<u64> {
        (**self).generation()
    }
    fn fence_device(&self, device: &str) {
        (**self).fence_device(device);
    }
    fn generation_for(&self, device: &str) -> Option<u64> {
        (**self).generation_for(device)
    }
    fn legacy_offered(&self, sink: &str, func: legacy::LegacyFn) -> bool {
        (**self).legacy_offered(sink, func)
    }
    fn legacy_kind(&self, sink: &str) -> Option<TargetKind> {
        (**self).legacy_kind(sink)
    }
    fn legacy_topic(&self, sink: &str, point: &str) -> Option<String> {
        (**self).legacy_topic(sink, point)
    }
}

/// Punkte, deren Rohwörter ein Geheimnis sind (SolaX: Entsperrpasswort). Sie gehen auf den Draht, im Ereignis fehlt
/// `wire.values`.
const SECRET_POINTS: [&str; 1] = ["solaxUnlock"];

/// Abnehmer der Write-Ereignisse (Recorder-Datei, Schatten-Vergleich, Test).
pub trait EventOut: Send + Sync + 'static {
    fn emit(&self, ev: &WriteEvent);
}

/// Vorprüfung 7 (A.1 K3): `Err(grund)` sperrt. Bis H-4 nur Schnittstelle; Voreinstellung [`AllowAll`]
/// wie Node `allowAllConstraints`. Ein Prüfer, der in Panik gerät, sperrt (`checker_error`).
pub trait ConstraintChecker: Send + Sync + 'static {
    fn check(&self, op: &GateOp, policy: &PointPolicy) -> Result<(), String>;
}

/// Voreinstellung für Vorprüfung 7: alles erlauben (Node `allowAllConstraints`, H-4 offen).
pub struct AllowAll;

impl ConstraintChecker for AllowAll {
    fn check(&self, _: &GateOp, _: &PointPolicy) -> Result<(), String> {
        Ok(())
    }
}

impl<F> ConstraintChecker for F
where
    F: Fn(&GateOp, &PointPolicy) -> Result<(), String> + Send + Sync + 'static,
{
    fn check(&self, op: &GateOp, policy: &PointPolicy) -> Result<(), String> {
        self(op, policy)
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub implementation: Impl,
    /// `Live`: schreibt über die Senke; `Shadow`: nie; `Replay`: über die (Fake-)Senke.
    pub mode: Mode,
    /// Nur-Lesen (aus `DVHUB_READ_ONLY=1` oder erzwungen) – gewinnt immer.
    pub read_only: bool,
    /// Freigegebene Zielklassen (Freigabestufen, PLAN §2.5). Leer = nichts freigegeben.
    pub released: BTreeSet<TargetClass>,
    /// Pfad zu `control_state.json`; `None` = keine Persistenz (Tests).
    pub state_path: Option<PathBuf>,
    pub config_rev: Option<String>,
    pub license_pro: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HaltReason {
    /// Betreiber hat den Not-Halt gedrückt (API, MQTT, App).
    Operator,
    /// Beim Start aus `control_state.json` übernommen.
    Restored,
    /// `control_state.json` unlesbar → fail-closed.
    StateUnreadable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HaltInfo {
    pub at_ms: i64,
    pub by: String,
    pub reason: HaltReason,
}

/// Ergebnis je Ziel beim Not-Halt-Eintritt.
#[derive(Debug, Clone, PartialEq)]
pub struct NeutralizeResult {
    pub device: String,
    pub point: String,
    pub op_id: String,
    pub outcome: Outcome,
    /// Zustellung des Neutralisierungs-Writes; `None` = nicht versucht.
    pub delivery: Option<Delivery>,
    /// Zusatzgrund. Nach einem Write: `None` = Grundzustand per Rücklesung bestätigt, Besitz abgegeben;
    /// `release_mismatch` / `release_unobserved` / `release_unconfirmed` = nicht bestätigt, Besitz bleibt
    /// (I-Release, A.8).
    pub detail: Option<String>,
    pub error: Option<String>,
    pub exception_code: Option<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HaltReport {
    pub already_halted: bool,
    pub results: Vec<NeutralizeResult>,
}

/// Abgelehnte Richtlinien-Eingabe.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// Gerätename leer (Node `TypeError('device')`).
    #[error("Richtlinien ohne Gerätenamen")]
    EmptyDevice,
}

/// Ergebnis von [`Gate::set_release`] (Node `setRelease`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseChange {
    pub changed: bool,
    pub generation: u64,
}

struct Inner {
    owners: Register,
    halt: Option<HaltInfo>,
    alarms: Vec<String>,
    /// Ziele, deren einmaliger Neutralisierungsversuch schon begonnen hat (Fortschritt über
    /// abgebrochene Aufrufe hinweg, Codex 76df P1; genau ein Versuch je Punkt, A.6).
    neutralized: BTreeSet<(String, String)>,
    /// Neutralisierungs-Durchgang für den aktuellen Not-Halt vollständig.
    pass_complete: bool,
}

#[derive(Debug, Default)]
struct DevState {
    state: ReleaseState,
    generation: u64,
    /// `profileInvalid`: Punkte, deren eine Rücknahme (`safetyRelease`) schon versucht wurde (R-T2.3).
    pass_done: BTreeSet<String>,
}

/// Zustand, der ohne Warten gelesen und geändert wird (Zulassung, Freigabe, Epochen). Nie über ein
/// `await` gesperrt – so verfallen eingereihte Operationen sofort, wenn die Freigabe wechselt (R-T5).
struct Ctl {
    policies: Policies,
    released: BTreeSet<TargetClass>,
    devices: BTreeMap<String, DevState>,
    epochs: BTreeMap<(String, String), u64>,
    ids: opid::OpIds,
    checker: Arc<dyn ConstraintChecker>,
    /// Ziele, deren Besitz eine neue Config verworfen hat (anderes Ziel, Wegfall). Wird von jedem, der
    /// das Besitz-Register hält, zuerst angewandt – so sehen neue Richtlinien und Besitz-Abgabe für jeden
    /// Leser gleichzeitig aus (Codex 5a01c0b P1).
    pending_release: BTreeSet<(String, String)>,
    /// Ausgegebene Lauf-Zulassungen (Node `issuedRuns`), höchstens [`LEGACY_RUNS_KEPT`].
    runs: BTreeMap<u64, LegacyRun>,
    run_serial: u64,
}

impl Ctl {
    fn state(&self, device: &str) -> ReleaseState {
        self.devices.get(device).map(|d| d.state).unwrap_or_default()
    }

    fn generation(&self, device: &str) -> u64 {
        self.devices.get(device).map_or(0, |d| d.generation)
    }

    fn epoch(&self, device: &str, resource: &str) -> u64 {
        self.epochs.get(&(device.to_string(), resource.to_string())).copied().unwrap_or(0)
    }

    fn advance_epoch(&mut self, device: &str, resource: &str) -> u64 {
        let e = self.epochs.entry((device.to_string(), resource.to_string())).or_insert(0);
        *e += 1;
        *e
    }

    /// Gerätegeneration und alle Lease-Epochen des Geräts erhöhen: zugelassene Operationen verfallen.
    fn bump_device(&mut self, device: &str, extra: &BTreeSet<String>) -> u64 {
        let mut res = self.policies.resources_of(device);
        res.extend(extra.iter().cloned());
        res.extend(self.epochs.keys().filter(|(d, _)| d == device).map(|(_, r)| r.clone()));
        for r in res {
            self.advance_epoch(device, &r);
        }
        let d = self.devices.entry(device.to_string()).or_default();
        d.generation += 1;
        d.generation
    }
}

/// Zulassung einer Operation (beim Einreichen, vor dem Warten auf die Sperre).
#[derive(Debug, Clone, Copy)]
struct Admission {
    generation: u64,
    fence: u64,
    halted: bool,
    /// Frist monoton (A23 b, Node c018a489): monotone Zeit der Zulassung und die Restzeit nach der Wanduhr in diesem
    /// Augenblick. Ab hier zählt nur die monotone Uhr – auch die Wartezeit vor der Sperre. `None` = ohne Frist.
    deadline: Option<(Instant, i64)>,
}

impl Admission {
    /// Monoton verstrichene ms seit der Zulassung (Bruchteile wie Node `performance.now`).
    fn elapsed_ms(t0: Instant, now: Instant) -> f64 {
        now.saturating_duration_since(t0).as_secs_f64() * 1000.0
    }

    /// Frist abgelaufen (Node `monoNow() > adm.deadlineMono`)?
    fn expired(&self, mono_now: Instant) -> bool {
        self.deadline.is_some_and(|(t0, rest)| Self::elapsed_ms(t0, mono_now) > rest as f64)
    }

    /// Restzeit für die Senke (Node `adm.deadlineMono - monoNow()`), abgerundet auf ganze ms.
    fn remaining_ms(&self, mono_now: Instant) -> Option<i64> {
        self.deadline.map(|(t0, rest)| (rest as f64 - Self::elapsed_ms(t0, mono_now)).floor() as i64)
    }
}

/// Eine Vorprüfung hat entschieden.
struct Verdict {
    outcome: Outcome,
    detail: Option<&'static str>,
    blocked_by: &'static str,
    reason: Option<String>,
}

fn verdict(outcome: Outcome, detail: &'static str, blocked_by: &'static str) -> Option<Verdict> {
    Some(Verdict { outcome, detail: Some(detail), blocked_by, reason: None })
}

/// Was jedes Ereignis eines Versuchs über die Operation weiß.
struct EvCtx<'a> {
    op: &'a GateOp,
    op_id: &'a str,
    /// Zielart aus der Richtlinie; `None` = unbekanntes Ziel.
    kind: Option<TargetKind>,
    unit: Option<&'a str>,
    /// Vertrauensklasse (D.2): `legacy` für Roh-Register-Writes, sonst `contract`.
    trust: Trust,
}

impl<'a> EvCtx<'a> {
    fn new(op: &'a GateOp, op_id: &'a str, pol: Option<&'a PointPolicy>) -> Self {
        // Eine leere Einheit erscheint nicht (Node: `pol?.unit ? { unit } : {}`).
        let unit = pol.and_then(|p| p.unit.as_deref()).filter(|u| !u.is_empty());
        Self { op, op_id, kind: pol.map(|p| p.target_kind), unit, trust: Trust::Contract }
    }
}

pub struct Gate<S: Sink, C: Clock> {
    sink: S,
    clock: C,
    out: Arc<dyn EventOut>,
    settings: Settings,
    halted: AtomicBool,
    /// Nummer des Not-Halts ([`Gate::halt_generation`]).
    halt_seq: AtomicU64,
    /// Not-Halt-Drücke ([`Gate::request_halt`]). Die Sperre macht „seither kein weiterer Druck“ und das Öffnen beim Aufheben
    /// unteilbar; sie wird nie über ein `await` gehalten.
    presses: std::sync::Mutex<u64>,
    /// Nur-Lesen, nachträglich erzwungen ([`Gate::force_read_only`]) – kann nur verschärfen.
    forced_read_only: AtomicBool,
    /// Not-Halt-Sperrmarke im Tor: steigt bei jedem Not-Halt-Eintritt. Vorher zugelassene Operationen
    /// gehen danach nie mehr raus, auch nicht nach dem Aufheben (Node Codex 7a183a18 P1).
    fence: AtomicU64,
    inner: tokio::sync::Mutex<Inner>,
    /// Serialisiert Not-Halt-Eintritt und Aufheben vollständig (Codex 76df P1).
    transition: tokio::sync::Mutex<()>,
    persist_lock: std::sync::Mutex<()>,
    ctl: std::sync::Mutex<Ctl>,
}

const NEUTRALIZE_SOURCE: &str = "emergency_stop";

impl<S: Sink, C: Clock> Gate<S, C> {
    /// Tor anlegen und den Not-Halt-Zustand laden (fail-closed bei unlesbarer Datei). Jedes Gerät
    /// beginnt als `setupIncomplete`, bis seine Schreibfreigabe gemeldet ist ([`Self::set_release`]).
    pub fn new(sink: S, clock: C, out: Arc<dyn EventOut>, settings: Settings, policies: Policies) -> Self {
        let mut alarms = Vec::new();
        let halt = match settings.state_path.as_deref().map(state_file::load) {
            None | Some(state_file::Loaded::Missing) => None,
            Some(state_file::Loaded::Ok(st)) if st.discretionary_writes_paused => Some(HaltInfo {
                at_ms: if st.paused_at > 0 { st.paused_at } else { clock.now_ms() },
                by: st.paused_by.unwrap_or_else(|| "unknown".into()),
                reason: HaltReason::Restored,
            }),
            Some(state_file::Loaded::Ok(_)) => None,
            Some(state_file::Loaded::Unreadable(e)) => {
                let msg = format!("control_state.json unlesbar – Start im Not-Halt (nur lesen): {e}");
                tracing::error!("{msg}");
                alarms.push(msg);
                Some(HaltInfo { at_ms: clock.now_ms(), by: "system".into(), reason: HaltReason::StateUnreadable(e) })
            }
        };
        let halted = AtomicBool::new(halt.is_some());
        // Gestartet im Not-Halt (übernommen/unlesbar): es gibt nichts zu neutralisieren – „Kiste war aus“.
        let pass_complete = halt.is_some();
        let released = settings.released.clone();
        Self {
            sink,
            clock,
            out,
            settings,
            halted,
            halt_seq: AtomicU64::new(0),
            presses: std::sync::Mutex::new(0),
            forced_read_only: AtomicBool::new(false),
            fence: AtomicU64::new(0),
            inner: tokio::sync::Mutex::new(Inner {
                owners: Register::default(),
                halt,
                alarms,
                neutralized: BTreeSet::new(),
                pass_complete,
            }),
            transition: tokio::sync::Mutex::new(()),
            persist_lock: std::sync::Mutex::new(()),
            ctl: std::sync::Mutex::new(Ctl {
                policies,
                released,
                devices: BTreeMap::new(),
                epochs: BTreeMap::new(),
                ids: opid::OpIds::default(),
                checker: Arc::new(AllowAll),
                pending_release: BTreeSet::new(),
                runs: BTreeMap::new(),
                run_serial: 0,
            }),
        }
    }

    fn ctl(&self) -> std::sync::MutexGuard<'_, Ctl> {
        self.ctl.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_op_id(&self, tick: &Tick, device: &str, point: &str, step: u32) -> String {
        self.ctl().ids.next(&loop_name(tick.loop_), tick.seq, device, point, step)
    }

    /// Richtlinien ersetzen (neue Config). Not-Halt, Besitz und Fortschritt bleiben erhalten.
    ///
    /// * Ändert sich irgendetwas an den Richtlinien eines Geräts, verfallen dessen schon zugelassene
    ///   Operationen (neue Gerätegeneration und Lease-Epochen, Node Codex 7a183a18 P1) – sofort, auch
    ///   wenn gerade ein Write läuft.
    /// * Besitz für Ziele, deren physisches Ziel (Host, Port, Unit, FC, Adresse, Kodierung) oder
    ///   Ressource sich ändert oder die wegfallen, wird verworfen – er gehört zum alten Gerät (Codex
    ///   14a9f6c P2). Zeitlimit, Lebenszeichen-Takt, Freigabe-Schalter und Kommentare zählen nicht
    ///   (Codex 7f4cfe5 P1).
    pub async fn set_policies(&self, policies: Policies) {
        self.replace_policies(|_| policies).await;
    }

    /// Richtlinien **eines** Geräts ersetzen, die übrigen bleiben (Node `setDevicePolicies`; für Treiber, die die
    /// Punkte ihres Geräts selbst liefern, z. B. Sungrow mit M3). Sonst wie [`Self::set_policies`]: Epochen und Besitz
    /// nur, wo sich etwas ändert. Ein leerer Gerätename ist ein Verdrahtungsfehler – abgelehnt, nichts geändert
    /// (Node `TypeError('device')`, Kreuztest P1-T5b).
    pub async fn set_device_policies(&self, device: &str, points: BTreeMap<String, PointPolicy>) -> Result<(), PolicyError> {
        if device.is_empty() {
            return Err(PolicyError::EmptyDevice);
        }
        self.replace_policies(|old| {
            let mut next = Policies::default();
            for (d, p) in old.keys().into_iter().filter(|(d, _)| d != device) {
                if let Some(pol) = old.get(&d, &p) {
                    next.insert(&d, &p, pol.clone());
                }
            }
            for (p, pol) in points {
                next.insert(device, &p, pol);
            }
            next
        })
        .await;
        Ok(())
    }

    /// Aktuelle Richtlinien (Abzug).
    pub fn policies(&self) -> Policies {
        self.ctl().policies.clone()
    }

    /// Neue Richtlinien aus den alten bilden – unter derselben Sperre, damit kein anderer Wechsel dazwischen fällt.
    async fn replace_policies(&self, next: impl FnOnce(&Policies) -> Policies) {
        let changed: Vec<String> = {
            let mut c = self.ctl();
            let policies = next(&c.policies);
            let old = std::mem::replace(&mut c.policies, policies.clone());
            for (d, p) in old.keys() {
                if !matches!((old.get(&d, &p), policies.get(&d, &p)), (Some(a), Some(b)) if a.same_target(b)) {
                    c.pending_release.insert((d, p));
                }
            }
            let devices: BTreeSet<String> = old.devices().into_iter().chain(policies.devices()).collect();
            let mut changed = Vec::new();
            for d in devices {
                if old.device_points(&d) != policies.device_points(&d) {
                    let extra = old.resources_of(&d);
                    c.bump_device(&d, &extra);
                    changed.push(d);
                }
            }
            changed
        };
        // Auch was schon in der Transport-Warteschlange steht, wurde gegen das alte Ziel zugelassen – nur an den
        // geänderten Geräten (Node `setPolicies`); fremde Befehle laufen weiter.
        for d in &changed {
            self.sink.fence_device(d);
        }
        let mut inner = self.inner.lock().await;
        self.sync_owners(&mut inner);
    }

    /// Von einer neuen Config verworfenen Besitz jetzt abgeben (vor jedem Lesen des Registers).
    fn sync_owners(&self, inner: &mut Inner) {
        let pending = std::mem::take(&mut self.ctl().pending_release);
        for (d, p) in pending {
            inner.owners.release(&d, &p);
        }
    }

    /// Schreibfreigabe eines Geräts setzen. Jeder **Wechsel** erhöht die Epoche (R-T5): die
    /// Gerätegeneration und die Lease-Epoche jeder Ressource des Geräts; eingereihte Operationen mit
    /// alter Epoche verfallen in Vorprüfung 6. Ein neuer Abschnitt `profileInvalid` erlaubt wieder genau
    /// einen Rücknahme-Durchgang je Punkt.
    pub fn set_release(&self, device: &str, state: ReleaseState) -> ReleaseChange {
        let mut c = self.ctl();
        let cur = c.devices.entry(device.to_string()).or_default();
        if cur.state == state {
            return ReleaseChange { changed: false, generation: cur.generation };
        }
        cur.state = state;
        cur.pass_done.clear();
        let generation = c.bump_device(device, &BTreeSet::new());
        drop(c);
        // Wird die Freigabe enger, verfallen eingereihte Writes – auch in der Transport-Warteschlange; sie
        // wurden unter dem alten Zustand zugelassen (R-T5, Codex 5a01c0b P1). Ein Wechsel nach `open` erlaubt nur
        // mehr – da gibt es nichts zu verwerfen.
        if state != ReleaseState::Open {
            self.sink.fence_device(device);
        }
        ReleaseChange { changed: true, generation }
    }

    pub fn release_state(&self, device: &str) -> ReleaseState {
        self.ctl().state(device)
    }

    pub fn release_generation(&self, device: &str) -> u64 {
        self.ctl().generation(device)
    }

    pub fn lease_epoch(&self, device: &str, resource: &str) -> u64 {
        self.ctl().epoch(device, resource)
    }

    /// Lease-Schicht vergibt die Ressource neu: alte Leases sind veraltet.
    pub fn advance_lease_epoch(&self, device: &str, resource: &str) -> u64 {
        let e = self.ctl().advance_epoch(device, resource);
        self.sink.fence_device(device);
        e
    }

    /// Aktuelle Lease für ein Ziel (Ressource aus der Richtlinie, Epoche jetzt).
    pub fn lease_for(&self, device: &str, point: &str) -> Option<Lease> {
        let c = self.ctl();
        let resource = c.policies.get(device, point)?.resource.clone();
        let epoch = c.epoch(device, &resource);
        Some(Lease { resource, epoch })
    }

    pub fn policy(&self, device: &str, point: &str) -> Option<PointPolicy> {
        self.ctl().policies.get(device, point).cloned()
    }

    /// Darf der Abholpfad des Geräts jetzt eine Vorgabe herausgeben (R-T3)? Kein Ereignis, keine `opId`. Ein leerer
    /// Gerätename ist ein Verdrahtungsfehler (Node `pickupVerdict('')` wirft `TypeError('device')`).
    pub fn pickup_verdict(&self, device: &str) -> Result<PickupVerdict, PolicyError> {
        if device.is_empty() {
            return Err(PolicyError::EmptyDevice);
        }
        Ok(pickup_verdict(Some(self.is_halted()), Some(self.is_read_only()), self.release_state(device)))
    }

    /// Freigabestufen ersetzen (PLAN §2.5).
    pub fn set_released(&self, classes: BTreeSet<TargetClass>) {
        self.ctl().released = classes;
    }

    /// Prüfer für Vorprüfung 7 einsetzen.
    pub fn set_constraint_checker(&self, checker: Arc<dyn ConstraintChecker>) {
        self.ctl().checker = checker;
    }

    /// Wie viele Takte je Schleife sich das Tor für die Eindeutigkeit der `opId` merkt (Node-Option `opIdTicks`,
    /// Voreinstellung [`opid::OPID_TICKS`]). Gemerktes und Zähler bleiben: auch nach dem Umstellen kommt keine
    /// `opId` doppelt vor.
    pub fn set_op_id_ticks(&self, ticks: usize) {
        self.ctl().ids.set_ticks(ticks);
    }

    pub fn is_halted(&self) -> bool {
        self.halted.load(Ordering::SeqCst)
    }

    /// Nur-Lesen jetzt erzwingen (z. B. Lese-Modus-Schalter zur Laufzeit). Einweg: kein Weg zurück.
    pub fn force_read_only(&self) {
        self.forced_read_only.store(true, Ordering::SeqCst);
    }

    pub fn is_read_only(&self) -> bool {
        self.settings.read_only || self.forced_read_only.load(Ordering::SeqCst)
    }

    pub async fn halt_info(&self) -> Option<HaltInfo> {
        self.inner.lock().await.halt.clone()
    }

    pub async fn alarms(&self) -> Vec<String> {
        self.inner.lock().await.alarms.clone()
    }

    pub async fn owned(&self, device: &str, point: &str) -> Option<owner::Owned> {
        let mut inner = self.inner.lock().await;
        self.sync_owners(&mut inner);
        inner.owners.get(device, point).cloned()
    }

    fn flags(&self) -> StateFlags {
        StateFlags { not_halt: self.is_halted(), forced_off: false, read_only: self.is_read_only(), license_pro: self.settings.license_pro }
    }

    /// Ein Ereignis der Operation `c` (Feldnamen und Werte wie Node `emit()` @ 8c0f34ea).
    #[allow(clippy::too_many_arguments)]
    fn event(
        &self,
        c: &EvCtx<'_>,
        layer: Layer,
        outcome: Outcome,
        delivery: Option<Delivery>,
        error: Option<String>,
        detail: Option<String>,
        wire: Option<Wire>,
    ) -> WriteEvent {
        let op = c.op;
        WriteEvent {
            schema: SchemaTag::V2,
            implementation: self.settings.implementation,
            mode: self.settings.mode,
            ts_ms: self.clock.now_ms(),
            tick: op.tick.clone(),
            decision_id: format!("{}-{}-{}", loop_name(op.tick.loop_), op.tick.seq, op.point),
            op_id: c.op_id.to_string(),
            layer,
            target: Target { kind: c.kind, device: op.device.clone() },
            point: op.point.clone(),
            value: Value { eng: op.value.clone(), unit: c.unit.map(str::to_string), requested: op.requested.clone() },
            cause: Cause { source: op.source.clone(), gates: vec![], rule_id: op.rule_id.clone() },
            kind: op.kind,
            action: op.action,
            step: op.step,
            lease: op.lease.clone(),
            outcome,
            delivery,
            error,
            detail,
            trust: c.trust,
            inputs_ref: None,
            config_rev: self.settings.config_rev.clone(),
            state_flags: self.flags(),
            wire: (layer == Layer::Wire).then(|| {
                let mut w = wire.unwrap_or_default();
                if SECRET_POINTS.contains(&op.point.as_str()) {
                    w.values = None;
                }
                w
            }),
        }
    }

    /// Eine Schreibabsicht prüfen und ggf. ausführen. Gibt das Ergebnis samt Zustellung und `opId`
    /// zurück (R-11, H-6); das Ereignis geht an `out` (immer `semantic`, zusätzlich `wire`, wenn etwas
    /// auf den Draht ging).
    pub async fn submit(&self, op: GateOp) -> SubmitResult {
        if let Err(reason) = op.validate() {
            // Wie Node kein Ereignis: `dvhub.write/2` kann eine leere Geräte-/Punktkennung oder einen nicht-endlichen
            // Wert nicht darstellen (T5; ABWEICHUNGEN A15 entfällt). Protokolliert wird im Log.
            let op_id = self.ctl().ids.invalid();
            tracing::warn!("Schreibtor: ungültige Operation {op_id} ({reason}): {}/{} von {}", op.device, op.point, op.source);
            return SubmitResult {
                op_id,
                outcome: Outcome::BlockedGate,
                delivery: None,
                detail: Some("invalid_op".into()),
                blocked_by: Some("shape"),
                reason: Some(reason),
                exception_code: None,
                error: None,
            };
        }
        let admitted_generation = self.sink.generation_for(&op.device);
        // Zulassung: opId, Gerätegeneration, Not-Halt-Sperrmarke und Not-Halt jetzt festhalten (R-T5, R-L6)
        // – vor dem Warten auf die Sperre.
        let (op_id, adm) = {
            let mut c = self.ctl();
            let op_id = c.ids.next(&loop_name(op.tick.loop_), op.tick.seq, &op.device, &op.point, op.step);
            // Frist als monotoner Zeitpunkt (A23 b): Restzeit nach Wanduhr jetzt, ab hier monoton.
            let deadline = op.valid_until_ms.map(|t| (self.clock.mono(), t.saturating_sub(self.clock.now_ms())));
            let adm = Admission {
                generation: c.generation(&op.device),
                fence: self.fence.load(Ordering::SeqCst),
                halted: self.is_halted(),
                deadline,
            };
            (op_id, adm)
        };
        let mut inner = self.inner.lock().await;
        self.evaluate(&mut inner, op, op_id, adm, admitted_generation).await
    }

    /// Ist `v` ein erlaubter Neutralwert für den Durchgang? Feste Literale und – bei „Wert davor“ – der
    /// vom Tor selbst gemerkte Wert vor DVhubs erstem Befehl (nie ein Wert des Aufrufers).
    fn neutral_allowed(pol: &PointPolicy, owned: Option<&owner::Owned>, v: &EngValue) -> bool {
        pol.neutral.is_literal(v)
            || (matches!(pol.neutral, NeutralPolicy::RestoreBefore { .. }) && owned.and_then(|o| o.before.as_ref()) == Some(v))
    }

    /// Vorprüfungen 1–8 in fester Reihenfolge.
    fn pre_checks(&self, inner: &Inner, op: &GateOp, pol: Option<&PointPolicy>, adm: Admission) -> Option<Verdict> {
        use Outcome::*;
        let owned = inner.owners.get(&op.device, &op.point);
        let shadow = self.settings.mode == Mode::Shadow;
        let c = self.ctl();
        // 1 halt
        let halted = self.is_halted();
        let stopped = if halted { BlockedNothalt } else { BlockedGate };
        let halt = match op.action {
            Action::ManualForceRelease => {
                // H-7: einzige Ausnahme im Not-Halt – ausdrückliche Bedienhandlung, festes Literal Richtung
                // Grundzustand, nie ein Sollwert. Gilt als Klassen-Definition auch außerhalb des Not-Halts.
                if op.confirmed_by.is_none() {
                    verdict(stopped, "force_release_unconfirmed", "halt")
                } else if !pol.is_some_and(|p| p.neutral.is_literal(&op.value)) {
                    verdict(stopped, "force_release_not_neutral", "halt")
                } else {
                    None
                }
            }
            Action::HaltNeutralize => {
                if !halted {
                    verdict(BlockedGate, "neutralize_outside_halt", "halt")
                } else if pol.is_some_and(|p| p.neutral == NeutralPolicy::Never) {
                    // H-8: was DVhub nie zurücksetzen darf, wird im Durchgang nie geschrieben.
                    verdict(SkippedNotOwned, "never_neutralized", "halt")
                } else if pol.is_some_and(|p| !Self::neutral_allowed(p, owned, &op.value)) {
                    verdict(stopped, "neutralize_not_neutral", "halt")
                } else if inner.neutralized.contains(&(op.device.clone(), op.point.clone())) {
                    // Genau ein Versuch je Punkt und Not-Halt (A.6; Node erlaubt hier mehr, N-2).
                    verdict(BlockedNothalt, "neutralize_done", "halt")
                } else {
                    None
                }
            }
            _ if halted => verdict(BlockedNothalt, "not_halt", "halt"),
            // Nach dem Aufheben: was vor dem Eintritt oder während des Not-Halts zugelassen wurde, geht
            // nie mehr raus.
            _ if adm.halted || adm.fence != self.fence.load(Ordering::SeqCst) => verdict(BlockedNothalt, "fenced", "halt"),
            _ => None,
        };
        if halt.is_some() {
            return halt;
        }
        // 2 deadline (monoton gemessen, A23 b)
        if adm.expired(self.clock.mono()) {
            return verdict(BlockedGate, "expired", "deadline");
        }
        // 3 readOnly (der Schatten schreibt ohnehin nie)
        if !shadow && self.is_read_only() {
            tracing::warn!("[READ-ONLY] Schreibabsicht blockiert: {}/{} = {:?} ({})", op.device, op.point, op.value, op.source);
            return verdict(BlockedReadonly, "read_only", "readOnly");
        }
        // 4 release
        let dev = c.devices.get(&op.device);
        let state = dev.map(|d| d.state).unwrap_or_default();
        match state {
            ReleaseState::Open => {}
            ReleaseState::ProfileInvalid => {
                // R-T2: Befehl, Lebenszeichen, Schutz-Begrenzung, bequeme Wiederfreigabe gesperrt; genau eine
                // Rücknahme je Punkt; Durchgang und Zwangsfreigabe nur als festes Literal (ein gesicherter
                // Wert bräuchte die Kodierung des ungültigen Profils, R-T2.3).
                if op.action.blocked_when_profile_invalid()
                    || (op.action.halt_exempt() && !pol.is_some_and(|p| p.neutral.is_literal(&op.value)))
                {
                    return verdict(BlockedGate, "profile_invalid", "release");
                }
                if op.action == Action::SafetyRelease && dev.is_some_and(|d| d.pass_done.contains(&op.point)) {
                    return verdict(BlockedGate, "release_pass_done", "release");
                }
            }
            // Kein Write – auch keine Rücknahme an ein nicht sicher erkanntes Gerät (R-L7).
            other => return verdict(BlockedGate, other.detail().unwrap_or("setup_incomplete"), "release"),
        }
        // 5 target
        let Some(pol) = pol else { return verdict(BlockedGate, "unknown_target", "target") };
        if !shadow && !c.released.contains(&pol.class) {
            return verdict(BlockedGate, "stage_not_released", "target");
        }
        // 6 lease
        if op.action != Action::ManualForceRelease {
            match &op.lease {
                Some(l) if pol.resource.is_empty() || l.resource != pol.resource => {
                    return verdict(BlockedGate, "lease_resource_mismatch", "lease");
                }
                Some(l) if l.epoch != c.epoch(&op.device, &l.resource) => return verdict(BlockedGate, "lease_epoch_stale", "lease"),
                None if op.action.requires_lease() => return verdict(BlockedGate, "lease_missing", "lease"),
                _ => {}
            }
        }
        if c.generation(&op.device) != adm.generation {
            return verdict(BlockedGate, "epoch_stale", "lease");
        }
        if op.action == Action::HaltNeutralize && owned.is_none_or(|o| o.candidates().next().is_none()) {
            return verdict(SkippedNotOwned, "not_controlled", "lease");
        }
        // 7 constraint – Durchgang und Zwangsfreigabe schreiben nur Grundzustand (in 1 geprüft)
        if !op.action.halt_exempt() {
            let checker = c.checker.clone();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| checker.check(op, pol)));
            let reason = match r {
                Result::Ok(Result::Ok(())) => None,
                Result::Ok(Err(r)) => Some(r),
                Err(_) => Some("checker_error".to_string()),
            };
            if let Some(reason) = reason {
                return Some(Verdict { outcome: BlockedGate, detail: Some("constraint"), blocked_by: "constraint", reason: Some(reason) });
            }
        }
        // 8 unchanged – exakt auf dem kodierten (am Gerät stehenden) Wert, nicht mit der Besitz-Toleranz:
        // 2706 4300 → 4200 W muss geschrieben werden (Codex 76df P1). Nur bestätigt, ohne unsichere oder
        // gekürzte Kandidaten. Lebenszeichen, Schritte und Rücknahmen schreiben immer.
        if op.kind == Kind::Write && owned.and_then(owner::Owned::settled) == Some(&pol.canonical(&op.value)) {
            return Some(Verdict { outcome: SkippedUnchanged, detail: None, blocked_by: "unchanged", reason: None });
        }
        None
    }

    async fn evaluate(
        &self,
        inner: &mut Inner,
        op: GateOp,
        op_id: String,
        adm: Admission,
        admitted_generation: Option<u64>,
    ) -> SubmitResult {
        self.sync_owners(inner);
        let pol = self.ctl().policies.get(&op.device, &op.point).cloned();
        let result = |outcome: Outcome, delivery: Option<Delivery>, detail: Option<String>, blocked_by: Option<&'static str>| {
            SubmitResult { op_id: op_id.clone(), outcome, delivery, detail, blocked_by, reason: None, exception_code: None, error: None }
        };
        if let Some(v) = self.pre_checks(inner, &op, pol.as_ref(), adm) {
            let detail = v.detail.map(str::to_string);
            let ev = self.event(&EvCtx::new(&op, &op_id, pol.as_ref()), Layer::Semantic, v.outcome, None, None, detail.clone(), None);
            self.out.emit(&ev);
            return SubmitResult { reason: v.reason, ..result(v.outcome, None, detail, Some(v.blocked_by)) };
        }
        let Some(pol) = pol else { unreachable!("Vorprüfung 5 sperrt unbekannte Ziele") };
        // Draht-Kodierung (bei Modbus-Zielen) und Ziel-Prüfungen.
        let wire = match pol.wire_op(&op.device, &op.point, &op.value) {
            Ok(mut w) => {
                // Durchgang und Zwangsfreigabe gelten im Not-Halt: sie tragen die Transport-Generation von
                // jetzt, nicht die der Zulassung (sonst verwürfe der Not-Halt-Zaun genau die erlaubte
                // Rücknahme). Alles andere die der Zulassung (Codex 55fffb7 P1).
                w.generation = if op.action.halt_exempt() { self.sink.generation_for(&op.device) } else { admitted_generation };
                w.op_id = op_id.clone();
                w.action = op.action;
                match self.sink.encode(&mut w) {
                    Ok(()) => Ok(w),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };
        let mut wire = match wire {
            Ok(w) => w,
            Err(e) => {
                let ev = self.event(
                    &EvCtx::new(&op, &op_id, Some(&pol)),
                    Layer::Semantic,
                    Outcome::BlockedGate,
                    None,
                    Some(e.clone()),
                    Some("encode".into()),
                    None,
                );
                self.out.emit(&ev);
                return SubmitResult { error: Some(e), ..result(Outcome::BlockedGate, None, Some("encode".into()), Some("dispatch")) };
            }
        };
        if op.action == Action::HaltNeutralize {
            // Derselbe Weg wie der Durchgang des Tors: Eigentumsbeleg per Rücklesung, ein Versuch, Abgabe
            // erst nach bestätigtem Grundzustand (H-2, I-Release).
            inner.neutralized.insert((op.device.clone(), op.point.clone()));
            let value = op.value.clone();
            let r = self.neutralize_one(inner, &pol, op, op_id.clone(), Some(value), Some(adm)).await;
            return SubmitResult {
                op_id,
                outcome: r.outcome,
                delivery: r.delivery,
                detail: r.detail,
                blocked_by: None,
                reason: None,
                exception_code: r.exception_code,
                error: r.error,
            };
        }
        let applied = pol.canonical(&op.value);
        // Wert vor DVhubs erstem Befehl merken, wenn die Neutralisierung „zurücksetzen“ heißt
        // (auch im Schatten – Lesen ist erlaubt, Codex 76df P2).
        let before = if inner.owners.get(&op.device, &op.point).is_none() && matches!(pol.neutral, NeutralPolicy::RestoreBefore { .. }) {
            match self.sink.read_back(&op.device, &op.point).await {
                ReadBack::Value(v) => Some(v),
                _ => None,
            }
        } else {
            None
        };
        // Nach der Rücklesung erneut prüfen, was sich währenddessen ändern konnte: Not-Halt, Frist, Nur-Lesen,
        // Epoche, Freigabestufe, Richtlinie (Codex 55fffb7 P1, 5a01c0b P1/P2) – im Schatten wie live, nur ohne
        // Nur-Lesen und Freigabestufe. Die Restfrist wird erst jetzt berechnet.
        let now = self.clock.now_ms();
        let shadow = self.settings.mode == Mode::Shadow;
        let late = if self.is_halted() && !op.action.halt_exempt() {
            Some((Outcome::BlockedNothalt, "not_halt", "halt"))
        } else if adm.expired(self.clock.mono()) {
            Some((Outcome::BlockedGate, "expired", "deadline"))
        } else if !shadow && self.is_read_only() {
            Some((Outcome::BlockedReadonly, "read_only", "readOnly"))
        } else {
            let c = self.ctl();
            let key = (op.device.clone(), op.point.clone());
            if !shadow && !c.released.contains(&pol.class) {
                Some((Outcome::BlockedGate, "stage_not_released", "target"))
            } else if c.generation(&op.device) != adm.generation
                || c.pending_release.contains(&key)
                || c.policies.get(&op.device, &op.point) != Some(&pol)
            {
                Some((Outcome::BlockedGate, "epoch_stale", "lease"))
            } else if op.lease.as_ref().is_some_and(|l| l.epoch != c.epoch(&op.device, &l.resource)) {
                Some((Outcome::BlockedGate, "lease_epoch_stale", "lease"))
            } else {
                None
            }
        };
        let ctx = EvCtx::new(&op, &op_id, Some(&pol));
        if let Some((o, d, by)) = late {
            let ev = self.event(&ctx, Layer::Semantic, o, None, None, Some(d.into()), None);
            self.out.emit(&ev);
            return result(o, None, Some(d.into()), Some(by));
        }
        // Ab hier gilt der Versuch: auch ein Abbruch verbraucht ihn (R-T2.3), im Schatten wie live (Codex
        // 6d21b42 P2). Vom Tor gesperrte Versuche verbrauchen ihn nicht (Codex 5a01c0b P2).
        if op.action == Action::SafetyRelease
            && let Some(d) = self.ctl().devices.get_mut(&op.device)
            && d.state == ReleaseState::ProfileInvalid
        {
            d.pass_done.insert(op.point.clone());
        }
        if shadow {
            // Virtueller Besitz: so, als hätte Rust geschrieben (für vergleichbare Not-Halt-Entscheidungen).
            inner.owners.note(&op.device, &op.point, applied, Delivery::Acked, &op.source, now, before);
            let ev = self.event(&ctx, Layer::Semantic, Outcome::ShadowSuppressed, None, None, None, None);
            self.out.emit(&ev);
            return result(Outcome::ShadowSuppressed, None, None, None);
        }
        wire.remaining_ms = adm.remaining_ms(self.clock.mono());
        // Vor dem Senden als „unterwegs“ eintragen: bricht der Aufrufer ab, bleibt der Befehl als
        // womöglich angekommen im Besitz-Register (Codex 76df P1).
        inner.owners.begin(&op.device, &op.point, applied.clone(), &op.source, now, before);
        let res = self.sink.write_ack(&wire).await;
        let (outcome, error, delivery, exception_code, detail) = match res {
            Ok(a) => (Outcome::Ok, None, a.delivery, None, a.detail),
            Err(e) => (Outcome::Error, Some(e.message()), e.delivery(), e.exception_code(), None),
        };
        inner.owners.finish(&op.device, &op.point, &applied, delivery);
        let ev = self.event(&ctx, Layer::Semantic, outcome, Some(delivery), error.clone(), detail.clone(), None);
        self.out.emit(&ev);
        if delivery.on_wire() {
            let ev = self.event(&ctx, Layer::Wire, outcome, Some(delivery), error.clone(), detail.clone(), Some(wire.wire.clone()));
            self.out.emit(&ev);
        }
        SubmitResult { exception_code, error, ..result(outcome, Some(delivery), detail, None) }
    }

    /// Nur sperren, ohne zu warten: ab jetzt kommt keine neue Absicht durch, Eingereihtes geht nicht mehr raus (Node
    /// `setEmergencyStop`: Flag, `fenceModbusWrites()` und `gate.fence()` vor dem Speichern). `true` = Übergang. Der
    /// Aufrufer ruft danach [`Self::enter_halt`] (Durchgang, Zeitpunkt, Speichern).
    pub fn engage_halt(&self) -> bool {
        let entered = !self.halted.swap(true, Ordering::SeqCst);
        if entered {
            self.halt_seq.fetch_add(1, Ordering::SeqCst);
            self.fence.fetch_add(1, Ordering::SeqCst);
            self.sink.fence();
        }
        entered
    }

    fn presses(&self) -> std::sync::MutexGuard<'_, u64> {
        self.presses.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Jemand drückt Not-Halt: sperren wie [`Self::engage_halt`] und den Druck zählen – auch wenn schon gesperrt ist, damit
    /// eine ältere, noch wartende Freigabe ihn nicht aufhebt ([`Self::resume_if`]).
    pub fn request_halt(&self) {
        let mut p = self.presses();
        *p += 1;
        self.engage_halt();
    }

    /// Zahl der Not-Halt-Drücke in diesem Prozess.
    pub fn halt_presses(&self) -> u64 {
        *self.presses()
    }

    /// Laufende Nummer des Not-Halts in diesem Prozess (steigt bei jedem Eintritt, unabhängig von der Wanduhr).
    pub fn halt_generation(&self) -> u64 {
        self.halt_seq.load(Ordering::SeqCst)
    }

    /// Not-Halt eintreten: Flag sofort setzen, Transport-Warteschlangen entwerten, Zustand speichern,
    /// laufende Writes abwarten, dann je Ziel **einmal** neutralisieren, wo DVhub vorgibt.
    ///
    /// Ein zweiter Aufruf neutralisiert nichts neu. Wurde ein früherer Aufruf abgebrochen, setzt er
    /// den Durchgang bei den noch offenen Zielen fort (je Ziel höchstens ein Versuch).
    pub async fn enter_halt(&self, by: &str, tick: Tick) -> HaltReport {
        // Sofort: keine neue Absicht kommt mehr durch, eingereihte gehen nicht mehr raus. Nur beim
        // Übergang entwerten – ein zweiter Aufruf darf die laufende Neutralisierung des ersten nicht
        // verwerfen (Codex 2f2a6a1 P1).
        if self.engage_halt() {
            // Sofort speichern, nicht erst nach dem Warten auf laufende Writes: wird dieser Aufruf
            // abgebrochen, bleibt der Not-Halt über einen Neustart erhalten (Codex 2f2a6a1 P1).
            if let Err(e) = self.persist(true, self.clock.now_ms(), Some(by)) {
                tracing::error!("Not-Halt konnte nicht sofort gespeichert werden: {e}");
            }
        }
        let _t = self.transition.lock().await;
        // Unter der Übergangssperre maßgeblich: ein dazwischen gelaufenes Aufheben ist vorbei, dieser
        // Not-Halt gilt (Flag erneut setzen, dazwischen Zugelassenes verwerfen).
        self.engage_halt();
        let mut inner = self.inner.lock().await;
        self.sync_owners(&mut inner);
        let already = inner.halt.is_some();
        if already && inner.pass_complete {
            return HaltReport { already_halted: true, results: Vec::new() };
        }
        if !already {
            let at = self.clock.now_ms();
            inner.halt = Some(HaltInfo { at_ms: at, by: by.to_string(), reason: HaltReason::Operator });
            // `neutralized` nicht leeren: ein `haltNeutralize` von außen kann zwischen Marke und diesem
            // Eintrag schon gelaufen sein – auch er ist der eine Versuch (Codex 5a01c0b P2). Geleert wird
            // beim Aufheben.
            if let Err(e) = self.persist(true, at, Some(by)) {
                let msg = format!("Not-Halt konnte nicht gespeichert werden (gilt bis zum Neustart): {e}");
                tracing::error!("{msg}");
                inner.alarms.push(msg);
            }
        }
        let mut results = Vec::new();
        let policies = self.ctl().policies.clone();
        // Reihenfolge der Ressourcen (`order`): Folgegerät vor Führungsgerät, Befehl vor Modus (H-2,
        // Codex f5ef6ff P2).
        for (step, (device, point)) in (0u32..).zip(policies.halt_order()) {
            if inner.neutralized.contains(&(device.clone(), point.clone())) {
                continue;
            }
            let Some(pol) = policies.get(&device, &point).cloned() else { continue };
            // Vor dem Versuch vermerken: auch ein abgebrochener Versuch zählt (nie wiederholen).
            inner.neutralized.insert((device.clone(), point.clone()));
            let op = GateOp {
                device: device.clone(),
                point: point.clone(),
                value: EngValue::Text(String::new()),
                requested: None,
                source: NEUTRALIZE_SOURCE.into(),
                kind: Kind::Neutralize,
                action: Action::HaltNeutralize,
                lease: None,
                constraints: ConstraintSet::default(),
                valid_until_ms: None,
                tick: tick.clone(),
                step,
                rule_id: None,
                confirmed_by: None,
            };
            let op_id = self.next_op_id(&op.tick, &op.device, &op.point, op.step);
            let r = self.neutralize_one(&mut inner, &pol, op, op_id, None, None).await;
            results.push(r);
        }
        inner.pass_complete = true;
        HaltReport { already_halted: already, results }
    }

    /// Ein Ziel im Not-Halt neutralisieren (Durchgang des Tors oder `haltNeutralize` von außen mit
    /// geprüftem Wert `value`). Im Zweifel nicht senden; nach dem Write zurücklesen und den Besitz nur bei
    /// bestätigtem Grundzustand abgeben (I-Release). Genau ein Versuch, kein Nachsenden (B.5).
    async fn neutralize_one(
        &self,
        inner: &mut Inner,
        pol: &PointPolicy,
        mut op: GateOp,
        op_id: String,
        value: Option<EngValue>,
        adm: Option<Admission>,
    ) -> NeutralizeResult {
        // Epoche der Zulassung (von außen) bzw. jetzt (Durchgang des Tors): ändert sie sich bis zum Senden,
        // verfällt der Versuch – auch bei Wechseln hin und zurück (Codex d865663 P1).
        let generation0 = adm.map_or_else(|| self.ctl().generation(&op.device), |a| a.generation);
        let skip = |o: Outcome, d: &str| (o, Some(d.to_string()), None::<String>);
        let owned = inner.owners.get(&op.device, &op.point).cloned();
        let neutral = value.or_else(|| match (&pol.neutral, &owned) {
            (NeutralPolicy::Never, _) => None,
            (NeutralPolicy::Fixed(v), _) => Some(v.clone()),
            // Geordnete Rücknahme: das erste Freigabe-Literal; ohne Literal wird der Punkt nicht geschrieben.
            (NeutralPolicy::Sequence { literals }, _) => literals.first().cloned(),
            (NeutralPolicy::RestoreBefore { fallback }, Some(o)) => o.before.clone().or_else(|| fallback.clone()),
            (NeutralPolicy::RestoreBefore { fallback }, None) => fallback.clone(),
        });
        if let Some(n) = &neutral {
            op.value = n.clone();
        }
        let (state, stage_ok) = {
            let c = self.ctl();
            (c.state(&op.device), c.released.contains(&pol.class))
        };
        let mut sent: Option<Delivery> = None;
        let mut exception_code = None;
        let decision: (Outcome, Option<String>, Option<String>) = 'd: {
            if matches!(pol.neutral, NeutralPolicy::Never) {
                break 'd skip(Outcome::SkippedNotOwned, "never_neutralized");
            }
            let Some(o) = owned.as_ref() else { break 'd skip(Outcome::SkippedNotOwned, "not_controlled") };
            let Some(n) = neutral.as_ref() else { break 'd skip(Outcome::SkippedNotOwned, "no_restore_value") };
            // Schreibfreigabe (Vorprüfung 4): an ein nicht sicher erkanntes Gerät keine Rücknahme; bei
            // ungültigem Profil nur ein festes Literal (R-T2.3, Christin 19.11.2026).
            match state {
                ReleaseState::Open => {}
                ReleaseState::ProfileInvalid if pol.neutral.is_literal(n) => {}
                other => break 'd skip(Outcome::BlockedGate, other.detail().unwrap_or("setup_incomplete")),
            }
            if !o.truncated && o.candidates().all(|c| pol.same(c, n)) {
                inner.owners.release(&op.device, &op.point);
                break 'd skip(Outcome::SkippedNotOwned, "already_neutral");
            }
            if self.settings.mode != Mode::Shadow {
                // Eigentumsbeleg vor dem Write (A.3 `lastConfirmedMatch`).
                match self.sink.read_back(&op.device, &op.point).await {
                    ReadBack::Value(cur) => {
                        // Rücklesung widerlegt den gemerkten Wert → Besitz verwerfen, sonst hielte
                        // „unverändert“ nach dem Aufheben einen neuen Befehl zurück (Codex 76df P2).
                        if pol.same(&cur, n) {
                            inner.owners.release(&op.device, &op.point);
                            break 'd skip(Outcome::SkippedNotOwned, "already_neutral");
                        }
                        if !o.candidates().any(|c| pol.same(c, &cur)) {
                            if o.truncated {
                                // Kandidaten unvollständig: vielleicht doch DVhubs Wert – nicht senden, Besitz halten.
                                break 'd skip(Outcome::SkippedNotOwned, "ownership_unknown");
                            }
                            inner.owners.release(&op.device, &op.point);
                            break 'd skip(Outcome::SkippedNotOwned, "not_dvhub_state");
                        }
                    }
                    ReadBack::Unsupported => {}
                    ReadBack::Failed(_) => break 'd skip(Outcome::SkippedNotOwned, "ownership_unknown"),
                }
                // Während der Rücklesung kann sich die Freigabe, die Stufe oder die Richtlinie geändert haben:
                // unmittelbar vor dem Senden erneut prüfen (Codex 5a01c0b P1).
                // Reihenfolge wie die Vorprüfungen: Freigabe (4), Stufe (5), Epoche/Lease (6).
                let c = self.ctl();
                let key = (op.device.clone(), op.point.clone());
                match c.state(&op.device) {
                    ReleaseState::Open => {}
                    ReleaseState::ProfileInvalid if pol.neutral.is_literal(n) => {}
                    other => break 'd skip(Outcome::BlockedGate, other.detail().unwrap_or("setup_incomplete")),
                }
                if !c.released.contains(&pol.class) {
                    break 'd skip(Outcome::BlockedGate, "stage_not_released");
                }
                if c.pending_release.contains(&key)
                    || c.policies.get(&op.device, &op.point) != Some(pol)
                    || c.generation(&op.device) != generation0
                {
                    break 'd skip(Outcome::BlockedGate, "epoch_stale");
                }
                if op.lease.as_ref().is_some_and(|l| l.epoch != c.epoch(&op.device, &l.resource)) {
                    break 'd skip(Outcome::BlockedGate, "lease_epoch_stale");
                }
            }
            if self.settings.mode == Mode::Shadow {
                // Simuliert erfolgreich neutralisiert → virtuellen Besitz abgeben wie live (Codex 76df P2).
                inner.owners.release(&op.device, &op.point);
                break 'd (Outcome::ShadowSuppressed, None, None);
            }
            if self.is_read_only() {
                break 'd skip(Outcome::BlockedReadonly, "read_only");
            }
            if !stage_ok {
                break 'd skip(Outcome::BlockedGate, "stage_not_released");
            }
            let mut wire = match pol.wire_op(&op.device, &op.point, n) {
                Ok(w) => w,
                Err(e) => break 'd (Outcome::BlockedGate, Some("encode".into()), Some(e)),
            };
            wire.op_id = op_id.clone();
            wire.action = Action::HaltNeutralize;
            if let Err(e) = self.sink.encode(&mut wire) {
                break 'd (Outcome::BlockedGate, Some("encode".into()), Some(e));
            }
            // Frist der Zulassung (von außen); der Durchgang des Tors hat keine.
            let mono = self.clock.mono();
            if adm.is_some_and(|a| a.expired(mono)) {
                break 'd skip(Outcome::BlockedGate, "expired");
            }
            wire.remaining_ms = adm.and_then(|a| a.remaining_ms(mono));
            wire.generation = self.sink.generation_for(&op.device);
            let applied = pol.canonical(n);
            // Wie jeder Write: Besitz beginnt vor dem Senden (A.3) – bricht der Durchgang ab, zählt der
            // Rücknahme-Wert als womöglich angekommen.
            inner.owners.begin(&op.device, &op.point, applied.clone(), NEUTRALIZE_SOURCE, self.clock.now_ms(), None);
            let res = self.sink.write_ack(&wire).await;
            let (outcome, err, delivery) = match res {
                // Der Zusatzgrund des Durchgangs ist die Rücklesung (I-Release); `no_ack`/`pickupPending` zeigt die
                // Zustellung `unknown` schon.
                Ok(a) => (Outcome::Ok, None, a.delivery),
                Err(e) => {
                    exception_code = e.exception_code();
                    (Outcome::Error, Some(e.message()), e.delivery())
                }
            };
            sent = Some(delivery);
            if delivery.on_wire() {
                let ev = self.event(
                    &EvCtx::new(&op, &op_id, Some(pol)),
                    Layer::Wire,
                    outcome,
                    Some(delivery),
                    err.clone(),
                    None,
                    Some(wire.wire.clone()),
                );
                self.out.emit(&ev);
            }
            if !delivery.possibly_effective() {
                // Nachweislich nicht angekommen: Besitz wie vorher; nicht wiederholen, der Not-Halt bleibt.
                inner.owners.finish(&op.device, &op.point, &applied, delivery);
                tracing::error!("emergency_stop_neutralize_failed {}/{}: {:?}", op.device, op.point, err);
                break 'd (outcome, None, err);
            }
            // I-Release: zurücklesen NACH dem Write; „quittiert“ heißt nicht „Gerät im Grundzustand“.
            // Bestätigt → Besitz abgeben. Sonst bleibt der Besitz, der Rücknahme-Wert als unsicherer Kandidat
            // (B.5: halten, zurücklesen, nicht nachsenden). Bricht der Aufrufer während der Rücklesung ab,
            // schreibt der Wächter das semantische Ereignis trotzdem – als nicht beobachtet (Codex d865663 P2).
            let mut guard = PendingEvent {
                out: &self.out,
                ev: Some(self.event(
                    &EvCtx::new(&op, &op_id, Some(pol)),
                    Layer::Semantic,
                    outcome,
                    Some(delivery),
                    err.clone(),
                    Some("release_unobserved".into()),
                    None,
                )),
            };
            let detail = match self.sink.read_back(&op.device, &op.point).await {
                ReadBack::Value(cur) if pol.same(&cur, n) => None,
                ReadBack::Value(_) => Some("release_mismatch"),
                ReadBack::Failed(_) => Some("release_unobserved"),
                ReadBack::Unsupported => Some("release_unconfirmed"),
            };
            guard.ev = None; // das endgültige Ereignis folgt unten
            if detail.is_none() {
                inner.owners.release(&op.device, &op.point);
            } else {
                inner.owners.finish(&op.device, &op.point, &applied, Delivery::Unknown);
                if outcome == Outcome::Error {
                    tracing::error!("emergency_stop_neutralize_failed {}/{}: {:?}", op.device, op.point, err);
                }
            }
            (outcome, detail.map(str::to_string), err)
        };
        let (outcome, detail, error) = decision;
        let ev = self.event(&EvCtx::new(&op, &op_id, Some(pol)), Layer::Semantic, outcome, sent, error.clone(), detail.clone(), None);
        self.out.emit(&ev);
        NeutralizeResult { device: op.device, point: op.point, op_id, outcome, delivery: sent, detail, error, exception_code }
    }

    /// Not-Halt aufheben (nur durch ausdrückliche Bedienung). Danach regelt die Fachlogik wieder.
    pub async fn resume(&self, by: &str) -> bool {
        self.resume_if(by, None).await
    }

    /// Wie [`Self::resume`], aber nur, wenn seit dem Stand `presses` niemand erneut Not-Halt gedrückt hat.
    pub async fn resume_if(&self, by: &str, presses: Option<u64>) -> bool {
        let _t = self.transition.lock().await;
        let mut inner = self.inner.lock().await;
        // Ab hier kein `await`: ein Druck wartet kurz und gilt danach.
        let pressed = self.presses();
        if presses.is_some_and(|p| p != *pressed) {
            return false;
        }
        // Auch ein abgebrochener Eintritt (Flag gesetzt, Zustand noch nicht eingetragen) gilt als Not-Halt.
        if inner.halt.is_none() && !self.is_halted() {
            return false;
        }
        if let Err(e) = self.persist(false, 0, None) {
            let msg = format!("Aufheben des Not-Halts konnte nicht gespeichert werden – bleibt im Not-Halt: {e}");
            tracing::error!("{msg}");
            inner.alarms.push(msg);
            return false;
        }
        tracing::warn!("emergency_stop_resumed by {by}");
        inner.owners.unsettle_all();
        inner.halt = None;
        inner.neutralized.clear();
        inner.pass_complete = false;
        self.halted.store(false, Ordering::SeqCst);
        true
    }

    fn persist(&self, paused: bool, at: i64, by: Option<&str>) -> std::io::Result<()> {
        let Some(p) = &self.settings.state_path else { return Ok(()) };
        // Alle Speichervorgänge nacheinander: sonst teilen sich überlappende Aufrufe die .tmp-Datei
        // und ein verspätetes rename veröffentlicht fremden Inhalt (Codex 14a9f6c P1).
        let _g = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        state_file::save(
            p,
            &state_file::ControlState { discretionary_writes_paused: paused, paused_at: at, paused_by: by.map(str::to_string) },
        )
    }
}

/// Schreibt ein semantisches Ereignis, falls der Aufrufer abbricht, bevor es regulär geschrieben wird.
struct PendingEvent<'a> {
    out: &'a Arc<dyn EventOut>,
    ev: Option<WriteEvent>,
}

impl Drop for PendingEvent<'_> {
    fn drop(&mut self) {
        if let Some(ev) = self.ev.take() {
            self.out.emit(&ev);
        }
    }
}

fn loop_name(l: dvhub_record::write::Loop) -> String {
    serde_json::to_value(l).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}
