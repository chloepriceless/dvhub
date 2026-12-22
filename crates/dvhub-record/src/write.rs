//! `dvhub.write/2` – Schreibereignis, gemeinsam mit Node (Schema `schema/dvhub.write.2.json` im Repo-Wurzelordner).
//!
//! Feldnamen und Werte wie das Ereignis des Node-Tors (`services/gate/index.js` `emit()` @ `feat/vcl-tor` 8c0f34ea;
//! Christin 20.11.2026: Node-Feldnamen, Rust gibt nach). Dazu die Draht-Ebene als Objekt [`Wire`] (nur bei
//! `layer: wire`, Schreibweise wie Node `transport-modbus.js`).
//!
//! Lesen ist streng: unbekannte Schlüssel und fehlende Pflichtfelder (auch die, die `null` sein dürfen) sind ein
//! Fehler – die Schlüsselmenge ist geschlossen wie im Schema (`additionalProperties: false`).
//!
//! `dvhub.write/1` (Rust-Form vom 10.11.) gibt es nicht mehr: es wurde nie gespeichert (Node hatte keinen Recorder,
//! Replay liest `dvhub.input/1`, der Schatten liest den künftigen Node-Strom), und die Node-Ereignisse mit derselben
//! Kennung waren damit ohnehin nicht lesbar (Abgleich 20.11. G13).

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Fester Schema-Kennzeichner. Eine inkompatible Änderung heißt `dvhub.write/3`.
pub const SCHEMA_ID: &str = "dvhub.write/2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchemaTag {
    #[serde(rename = "dvhub.write/2")]
    V2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Impl {
    Node,
    Rust,
}

/// live = schreibt wirklich; shadow = rechnet mit, schreibt nie; replay = aus Aufzeichnung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Live,
    Shadow,
    Replay,
}

/// Takt, aus dem die Absicht kommt (STEUERLOGIK-INVENTAR.md §1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Loop {
    Poll,
    Eval,
    Zfi,
    Multigx,
    EvBridge,
    DeviceBridge,
    Eebus,
    Mypv,
    /// Ereignisgetrieben (API, DV-Write, Not-Halt-Eintritt, Start).
    Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tick {
    #[serde(rename = "loop")]
    pub loop_: Loop,
    /// Laufende Nummer des Takts; im Abgriff-Schatten vergibt Node sie (gleiche `seq` beidseitig).
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// Was wollte die Logik und warum – daran wird verglichen.
    Semantic,
    /// Was ging auf den Draht – daran werden Kodierung und Skalierung geprüft.
    Wire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Modbus,
    Mqtt,
    Http,
    Ocpp,
    Eebus,
    Ws,
}

/// Ziel des Ereignisses: Art und Gerät – auf beiden Ebenen gleich. Was auf den Draht ging, steht in [`Wire`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// `null` = Ziel unbekannt (keine Richtlinie).
    #[serde(deserialize_with = "Option::deserialize")]
    pub kind: Option<TargetKind>,
    /// Gerät im Tor, z. B. `inverter`, `sungrow-master`, `gx2`, `wallbox`.
    pub device: String,
}

/// Draht-Ebene (nur bei `layer: wire`): Schreibweise wie Node `transport-modbus.js` (`host`, `port`, `unitId`,
/// `fc`, `address`, `values`). `values` = Rohwörter im Rahmen, auch bei FC 6 als Liste mit einem Wort.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Wire {
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<u8>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub fc: Option<u8>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub address: Option<u16>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<u16>>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
}

/// Ingenieurwert: Zahl (W, A, %), Schalter oder Modus-Text (evcc `off`/`pv`/`now`). Ganze Zahlen werden wie in
/// JavaScript ohne Nachkommastelle geschrieben (`170`, nicht `170.0`) – dieselbe Zeile wie Node.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum EngValue {
    Number(f64),
    Bool(bool),
    Text(String),
}

/// Größte ganze Zahl, die JavaScript exakt darstellt (`Number.MAX_SAFE_INTEGER + 1`).
const JS_SAFE: f64 = 9_007_199_254_740_992.0;

impl Serialize for EngValue {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            // -0 schreibt JavaScript als `0` (`JSON.stringify(-0)`).
            Self::Number(x) if x.fract() == 0.0 && x.abs() < JS_SAFE => s.serialize_i64(*x as i64),
            Self::Number(x) => s.serialize_f64(*x),
            Self::Bool(b) => s.serialize_bool(*b),
            Self::Text(t) => s.serialize_str(t),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Value {
    /// Wert der Operation (was geschrieben würde bzw. wurde).
    pub eng: EngValue,
    /// Einheit aus der Richtlinie; fehlt, wenn sie leer ist (Node: `pol.unit ? { unit } : {}`).
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Wert vor der Gate-Kette (was die Logik wollte).
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub requested: Option<EngValue>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cause {
    /// Genau der `source`-String der Operation (`rule:<id>`, `emergency_stop`, `negative_price_protection` …).
    pub source: String,
    /// Welche Gates gegriffen haben, in Reihenfolge, z. B. `["eeg_gate:pass", "t0075:clamp"]`.
    pub gates: Vec<String>,
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
}

/// Art der Operation (Node `KINDS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Write,
    Keepalive,
    Restore,
    SequenceStep,
    /// Einmalige Neutralisierung beim Not-Halt-Eintritt.
    Neutralize,
    Heartbeat,
}

/// Aktionsklasse (VCL v6 A.5; Node `ACTIONS`). Die Klasse vergibt der Layer; ein Profil kann sie nicht wählen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Command,
    Keepalive,
    ProtectiveLimit,
    AutoRestore,
    SafetyRelease,
    HaltNeutralize,
    ManualForceRelease,
}

impl Action {
    pub const ALL: [Action; 7] = [
        Self::Command,
        Self::Keepalive,
        Self::ProtectiveLimit,
        Self::AutoRestore,
        Self::SafetyRelease,
        Self::HaltNeutralize,
        Self::ManualForceRelease,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Keepalive => "keepalive",
            Self::ProtectiveLimit => "protectiveLimit",
            Self::AutoRestore => "autoRestore",
            Self::SafetyRelease => "safetyRelease",
            Self::HaltNeutralize => "haltNeutralize",
            Self::ManualForceRelease => "manualForceRelease",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == s)
    }

    /// Braucht eine Lease (A.5, Spalte „Lease“; Node `LEASE_REQUIRED`).
    pub fn requires_lease(self) -> bool {
        matches!(self, Self::Command | Self::Keepalive | Self::ProtectiveLimit | Self::AutoRestore | Self::SafetyRelease)
    }

    /// Bei `profileInvalid` gesperrt (D.1 R-T2.2; Node `BLOCKED_WHEN_PROFILE_INVALID`).
    pub fn blocked_when_profile_invalid(self) -> bool {
        matches!(self, Self::Command | Self::Keepalive | Self::ProtectiveLimit | Self::AutoRestore)
    }

    /// Im Not-Halt erlaubt (Durchgang und H-7); schreibt nur Grundzustands-Literale.
    pub fn halt_exempt(self) -> bool {
        matches!(self, Self::HaltNeutralize | Self::ManualForceRelease)
    }
}

/// Zustellung je Versuch (VCL v6 §0.2, B.5, H-6) – vier Werte, kein fünfter (Node `DELIVERIES`).
///
/// | Wert | Bedeutung | Folge für den Besitz |
/// |---|---|---|
/// | `acked` | Gegenstelle hat den Empfang quittiert (nicht: „Gerät steht im Sollzustand“) | bestätigt |
/// | `rejected` | nachgewiesene Nichtwirkung | unverändert |
/// | `notSent` | nachweislich nicht gesendet | unverändert |
/// | `unknown` | Wirkung unbestimmt – zählt als angekommen | unsicherer Kandidat |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Delivery {
    Acked,
    Rejected,
    NotSent,
    Unknown,
}

impl Delivery {
    /// Name wie im Node-Tor (`acked`, `rejected`, `notSent`, `unknown`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acked => "acked",
            Self::Rejected => "rejected",
            Self::NotSent => "notSent",
            Self::Unknown => "unknown",
        }
    }

    /// Kann der Versuch gewirkt haben (`acked` oder `unknown`)?
    pub fn possibly_effective(self) -> bool {
        matches!(self, Self::Acked | Self::Unknown)
    }

    /// Ging etwas auf den Draht (alles außer `notSent`)?
    pub fn on_wire(self) -> bool {
        self != Self::NotSent
    }
}

/// Vertrauensklasse des Pfads (D.2). Rust hat keine Legacy-Pfade und schreibt immer `contract`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Trust {
    Legacy,
    Contract,
}

/// Lease (A.2): Ressource und Epoche (Sperrmarke), unter der die Operation läuft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub resource: String,
    pub epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Error,
    SkippedUnchanged,
    /// Neutralisierung ausgelassen, weil DVhub das Ziel nicht (mehr) steuert oder es im Zweifel ist
    /// (Grund in `detail`: `not_controlled`, `not_dvhub_state`, `already_neutral`, `ownership_unknown`).
    SkippedNotOwned,
    BlockedReadonly,
    BlockedNothalt,
    BlockedGate,
    ShadowSuppressed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateFlags {
    pub not_halt: bool,
    pub forced_off: bool,
    pub read_only: bool,
    pub license_pro: bool,
}

/// Ein Schreibereignis (`dvhub.write/2`). Feldreihenfolge wie Node `emit()`. Jedes Lesen (auch `parse_line`,
/// `serde_json::from_value`) prüft zusätzlich die Formregeln ([`WriteEvent::check_form`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct WriteEvent {
    pub schema: SchemaTag,
    #[serde(rename = "impl")]
    pub implementation: Impl,
    pub mode: Mode,
    /// Zeitpunkt der Entscheidung (Uhr des Erzeugers), ms seit Epoche.
    pub ts_ms: i64,
    pub tick: Tick,
    /// `loop-seq-point` – verknüpft die Ereignisse einer Entscheidung, z. B. `eval-123456-gridSetpointW`.
    pub decision_id: String,
    /// `opId` des Versuchs (gleich im `SubmitResult`): `loop-seq-device-point-step`, bei Wiederholung `~n`.
    pub op_id: String,
    pub layer: Layer,
    pub target: Target,
    /// Logischer Steuerpunkt (Profil-Schlüssel), z. B. `gridSetpointW`.
    pub point: String,
    pub value: Value,
    pub cause: Cause,
    pub kind: Kind,
    pub action: Action,
    /// Schritt in einer Folge desselben Takts (Teil der `opId`).
    pub step: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub lease: Option<Lease>,
    pub outcome: Outcome,
    /// Zustellung des Versuchs; `null` = nicht versucht.
    #[serde(deserialize_with = "Option::deserialize")]
    pub delivery: Option<Delivery>,
    /// Fehlermeldung der Senke (bzw. der Kodierung).
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
    /// Zusatzgrund bei `skipped_*`/`blocked_*` und bei Zustellungen (`not_halt`, `lease_epoch_stale`, …).
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub trust: Trust,
    /// Verweis auf den Eingangs-Snapshot dieses Takts (`snap-sha256:…`).
    #[serde(deserialize_with = "Option::deserialize")]
    pub inputs_ref: Option<String>,
    /// Hash der effektiven Config inkl. Herstellerprofil (`sha256:…`).
    #[serde(deserialize_with = "Option::deserialize")]
    pub config_rev: Option<String>,
    pub state_flags: StateFlags,
    /// Nur bei `layer: wire`: was auf den Draht ging.
    #[serde(default, deserialize_with = "vorhanden", skip_serializing_if = "Option::is_none")]
    pub wire: Option<Wire>,
}

impl Serialize for WriteEvent {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        WriteEvent::serialize(self, s)
    }
}

impl<'de> Deserialize<'de> for WriteEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let ev = WriteEvent::deserialize(d)?;
        ev.check_form().map_err(|e| serde::de::Error::custom(e.0))?;
        Ok(ev)
    }
}

/// Optionales Feld, das – wenn vorhanden – nicht `null` sein darf (Schema: Typ ohne `null`). Fehlt es, greift
/// `default` (`None`).
fn vorhanden<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// Vergleichsschlüssel für den Schatten: `(tick.loop, tick.seq, target.device, point)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CompareKey {
    pub loop_: Loop,
    pub seq: u64,
    pub device: String,
    pub point: String,
}

/// Fehler beim Lesen einer Zeile, die die Formregeln des Schemas verletzt, die serde nicht ausdrückt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormError(pub String);

impl WriteEvent {
    pub fn compare_key(&self) -> CompareKey {
        CompareKey { loop_: self.tick.loop_, seq: self.tick.seq, device: self.target.device.clone(), point: self.point.clone() }
    }

    /// Hat dieses Ereignis die Anlage tatsächlich erreicht (oder zumindest versucht)?
    pub fn reached_wire(&self) -> bool {
        matches!(self.outcome, Outcome::Ok | Outcome::Error)
    }

    /// Regeln des Schemas über die Feldtypen hinaus: `wire` genau bei `layer: wire`; Namen und Gründe nicht leer
    /// (`minLength: 1`); Funktionscode 1–127.
    pub fn check_form(&self) -> Result<(), FormError> {
        match (self.layer, &self.wire) {
            (Layer::Wire, None) => return Err(FormError("layer wire ohne wire".into())),
            (Layer::Semantic, Some(_)) => return Err(FormError("layer semantic mit wire".into())),
            _ => {}
        }
        let w = self.wire.as_ref();
        let names = [
            ("decision_id", Some(&self.decision_id)),
            ("op_id", Some(&self.op_id)),
            ("target.device", Some(&self.target.device)),
            ("point", Some(&self.point)),
            ("cause.source", Some(&self.cause.source)),
            ("detail", self.detail.as_ref()),
            ("lease.resource", self.lease.as_ref().map(|l| &l.resource)),
            ("wire.host", w.and_then(|w| w.host.as_ref())),
            ("wire.topic", w.and_then(|w| w.topic.as_ref())),
            ("wire.url", w.and_then(|w| w.url.as_ref())),
            ("wire.method", w.and_then(|w| w.method.as_ref())),
            ("wire.cmd", w.and_then(|w| w.cmd.as_ref())),
        ];
        if let Some((k, _)) = names.iter().find(|(_, v)| v.is_some_and(|s| s.is_empty())) {
            return Err(FormError(format!("{k} leer")));
        }
        if w.and_then(|w| w.fc).is_some_and(|fc| !(1..=127).contains(&fc)) {
            return Err(FormError("wire.fc außerhalb 1–127".into()));
        }
        Ok(())
    }
}

/// Eine NDJSON-Zeile als Ereignis lesen (Formregeln aus [`WriteEvent::check_form`] eingeschlossen).
pub fn parse_event(line: &str) -> Result<WriteEvent, String> {
    serde_json::from_str(line).map_err(|e| e.to_string())
}
