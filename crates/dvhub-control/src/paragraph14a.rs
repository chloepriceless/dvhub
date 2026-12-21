//! Netzorientierte Steuerung nach § 14a EnWG: reine Rechenregeln (BNetzA-Festlegung BK6-22-300, Anlage 1; VDE FNN
//! Hinweis „Berechnung der Mindestleistung“, April 2025).
//!
//! Port von Node `services/paragraph14a/rules.js` (alle Exporte) und den reinen Exporten von
//! `services/paragraph14a/index.js` (`resolveParagraph14aConfig`, `parseRelayPayload`, `PRIORITY_PRESETS`,
//! `RELAY_RESTORED_MAX_MS`) @ `feat/vcl-tor` 8c0f34ea. Der Dienst (`createParagraph14aService`: MQTT-Relais, Datei,
//! Takt, Hysterese, Akku-Hilfe, Not-Halt) ist ein eigener, späterer Baustein; diese Regeln kennen keinen Not-Halt.
//!
//! | Rust | Node |
//! |---|---|
//! | [`simultaneity_factor`] | `simultaneityFactor(n)` – Gleichzeitigkeitsfaktor (Ziffer 4.5.2) |
//! | [`group_steuve`] | `groupSteuve(devices)` – SteuVE bilden (Ziffer 2.4.1/2.4.2) |
//! | [`compute_pmin14a`] | `computePmin14a(devices)` – Mindestleistung Pmin,14a (Ziffer 4.5.2, 4.4.a) |
//! | [`budget_w`] | `budgetW({…})` – Budget = Grenze + PV-Überschuss (Ziffer 2.3) |
//! | [`demand_w`] | `demandW({…})` – aktueller Bedarf eines Geräts |
//! | [`allocate_budget`] | `allocateBudget(budget, consumers, opts)` – Aufteilung (Ziffer 4.5.2 Satz 6) |
//! | [`resolve_config`] | `resolveParagraph14aConfig(cfg)` |
//! | [`parse_relay_payload`] | `parseRelayPayload(payload)` (mit `parseMqttPayload` aus `transport-mqtt.js`) |
//!
//! Zahlen sind JS-Doubles; die Reihenfolge der Gleitkomma-Operationen ist die von Node, `Math.round` ist
//! [`math_round`], `Math.max/min` sind [`crate::js::max`]/[`crate::js::min`]. Eingaben, die Node als beliebiges
//! JS-Objekt nimmt, liest je ein `from_json` mit derselben Umwandlung (`Number(x)`, `=== true`, `String(x)` …).

use crate::js::{max as jmax, min as jmin, or_zero};
use dvhub_config::js::{array_index, prop, string_to_number, to_js_string, to_number, trim, truthy, utf16_prefix};
use dvhub_config::load::parse_json_text;
use dvhub_types::js::math_round;
use serde_json::Value;

/// Mindestleistung je steuerbarer Verbrauchseinrichtung (Ziffer 4.5.1).
pub const P14A_MIN_W: f64 = 4200.0;
/// Ab dieser Netzanschlussleistung gilt der Skalierungsfaktor (Ziffer 4.5.1 Satz 2, 4.5.2).
pub const P14A_LARGE_W: f64 = 11000.0;
/// Skalierungsfaktor für Wärmepumpen/Klimaanlagen über 11 kW (Ziffer 4.5.1 Satz 3).
pub const P14A_SCALING: f64 = 0.4;
/// Reserve zum Hochfahren über der gemessenen Leistung: max(500 W, 10 % der Höchstleistung).
pub const DEMAND_RAMP_MIN_W: f64 = 500.0;
pub const DEMAND_RAMP_SHARE: f64 = 0.1;
/// Anlaufreserve stehender Wärmepumpen/Klimaanlagen: max(1 kW, 30 % der Höchstleistung).
pub const DEMAND_START_MIN_W: f64 = 1000.0;
pub const DEMAND_START_SHARE: f64 = 0.3;
/// Eine gespeicherte Dimmung von vor dem Neustart gilt höchstens so lange nach der letzten echten Meldung.
pub const RELAY_RESTORED_MAX_MS: i64 = 24 * 3_600_000;

// --- Typen ---------------------------------------------------------------------------------------------------------

/// Fallgruppe nach Ziffer 2.4.1 (`STEUVE_KINDS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SteuveKind {
    Ladepunkt,
    Waermepumpe,
    Klima,
    Speicher,
}

/// `STEUVE_KINDS` in Node-Reihenfolge.
pub const STEUVE_KINDS: [SteuveKind; 4] = [SteuveKind::Ladepunkt, SteuveKind::Waermepumpe, SteuveKind::Klima, SteuveKind::Speicher];

/// Standard-Vorrang bei der Aufteilung: Wärme vor Mobilität vor Netzladen des Speichers (`DEFAULT_PRIORITY`).
pub const DEFAULT_PRIORITY: [SteuveKind; 4] = [SteuveKind::Waermepumpe, SteuveKind::Klima, SteuveKind::Ladepunkt, SteuveKind::Speicher];

impl SteuveKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SteuveKind::Ladepunkt => "ladepunkt",
            SteuveKind::Waermepumpe => "waermepumpe",
            SteuveKind::Klima => "klima",
            SteuveKind::Speicher => "speicher",
        }
    }

    /// `STEUVE_KIND_LABELS`.
    pub fn label(self) -> &'static str {
        match self {
            SteuveKind::Ladepunkt => "Ladepunkt",
            SteuveKind::Waermepumpe => "Wärmepumpe",
            SteuveKind::Klima => "Raumkühlung",
            SteuveKind::Speicher => "Stromspeicher",
        }
    }

    /// Genau einer der vier Namen (`STEUVE_KINDS.includes(s)`, Groß-/Kleinschreibung zählt).
    pub fn parse(s: &str) -> Option<Self> {
        STEUVE_KINDS.into_iter().find(|k| k.as_str() == s)
    }

    /// Wärmepumpe oder Klimaanlage (eigene Regeln für Gruppen, Skalierung und Anlaufreserve).
    fn heat_or_cool(self) -> bool {
        matches!(self, SteuveKind::Waermepumpe | SteuveKind::Klima)
    }
}

/// `kind === '<name>'` für einen JSON-Wert: nur eine Zeichenkette kann gleich sein.
fn kind_strict(v: Option<&Value>) -> Option<SteuveKind> {
    v.and_then(Value::as_str).and_then(SteuveKind::parse)
}

/// Ansteuerung: über das EMS (Ziffer 4.4.b) oder direkt (Ziffer 4.4.a). Alles außer `'direct'` ist EMS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    Ems,
    Direct,
}

impl Control {
    pub fn as_str(self) -> &'static str {
        match self {
            Control::Ems => "ems",
            Control::Direct => "direct",
        }
    }

    /// `v === 'direct' ? 'direct' : 'ems'`.
    pub fn from_json(v: Option<&Value>) -> Self {
        if v.and_then(Value::as_str) == Some("direct") { Control::Direct } else { Control::Ems }
    }
}

/// Vorrang-Vorgaben der Konfiguration (`PRIORITY_PRESETS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriorityPreset {
    HeatFirst,
    EvFirst,
    StorageFirst,
}

impl PriorityPreset {
    pub const ALL: [PriorityPreset; 3] = [PriorityPreset::HeatFirst, PriorityPreset::EvFirst, PriorityPreset::StorageFirst];

    pub fn as_str(self) -> &'static str {
        match self {
            PriorityPreset::HeatFirst => "heat_first",
            PriorityPreset::EvFirst => "ev_first",
            PriorityPreset::StorageFirst => "storage_first",
        }
    }

    /// Genau einer der drei Namen; ein Schlüssel von `Object.prototype` (`constructor`, `toString`, `__proto__` …) findet
    /// keine Vorgabe (wie Node seit A8).
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// Reihenfolge der Fallgruppen.
    pub fn order(self) -> [SteuveKind; 4] {
        use SteuveKind::{Klima, Ladepunkt, Speicher, Waermepumpe};
        match self {
            PriorityPreset::HeatFirst => [Waermepumpe, Klima, Ladepunkt, Speicher],
            PriorityPreset::EvFirst => [Ladepunkt, Waermepumpe, Klima, Speicher],
            PriorityPreset::StorageFirst => [Speicher, Waermepumpe, Klima, Ladepunkt],
        }
    }
}

/// Aufteilung des Budgets: nach Vorrang oder anteilig nach Höchstleistung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllocationMode {
    Priority,
    Proportional,
}

impl AllocationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AllocationMode::Priority => "priority",
            AllocationMode::Proportional => "proportional",
        }
    }

    /// `v === 'proportional' ? 'proportional' : 'priority'`.
    fn from_json(v: Option<&Value>) -> Self {
        if v.and_then(Value::as_str) == Some("proportional") { AllocationMode::Proportional } else { AllocationMode::Priority }
    }
}

/// Schaltzustand des Relaiskontakts (`'high'`/`'low'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelayLevel {
    High,
    Low,
}

impl RelayLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            RelayLevel::High => "high",
            RelayLevel::Low => "low",
        }
    }
}

// --- Gleichzeitigkeit und Mindestleistung --------------------------------------------------------------------------

/// Gleichzeitigkeitsfaktor nach Ziffer 4.5.2: 0,8 bei zwei SteuVE, je weitere 0,05 weniger, ab neun konstant 0,45.
/// Unter zwei (auch NaN) → 1. Node `simultaneityFactor(n)` (Argument wie `Number(n)`).
pub fn simultaneity_factor(n: f64) -> f64 {
    if n.is_nan() || n < 2.0 {
        // Node `!(n >= 2)`; so auch die übrigen `!(x > y)` hier (NaN ausdrücklich).
        return 1.0;
    }
    jmax(0.45, math_round((0.8 - (jmin(n, 9.0) - 2.0) * 0.05) * 100.0) / 100.0)
}

/// Ein Eintrag der Geräteliste für [`group_steuve`]/[`compute_pmin14a`].
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// Node-Wert von `d.id` (`None` = `undefined`); geht unverändert in `members`/`ignored` und als `String(id)` in
    /// den Schlüssel. Rust-Aufrufer geben eine Zeichenkette ([`Device::new`]).
    pub id: Option<Value>,
    /// `String(d.kind || '')`, wenn das eine der vier Fallgruppen ist; sonst `None` (wird ignoriert).
    pub kind: Option<SteuveKind>,
    /// `Number(d.powerW)`.
    pub power_w: f64,
    pub control: Control,
}

impl Device {
    pub fn new(id: &str, kind: SteuveKind, power_w: f64, control: Control) -> Self {
        Device { id: Some(Value::String(id.to_string())), kind: Some(kind), power_w, control }
    }

    /// Ein Listeneintrag wie Node ihn liest (`d?.kind`, `Number(d?.powerW)`, `d?.control === 'direct'`). Kein Objekt
    /// (z. B. `null`) → ohne Fallgruppe, wird mit `id: null` ignoriert.
    pub fn from_json(d: Option<&Value>) -> Self {
        let d = d.filter(|v| v.is_object());
        let kind = prop(d, "kind");
        let kind = if truthy(kind) { SteuveKind::parse(&to_js_string(kind)) } else { None };
        Device { id: prop(d, "id").cloned(), kind, power_w: to_number(prop(d, "powerW")), control: Control::from_json(prop(d, "control")) }
    }

    /// `for (const d of devices || [])`: falsch → leer, Liste → je Eintrag; eine Zeichenkette ist in JS iterierbar
    /// (je Zeichen ein Eintrag ohne Fallgruppe). Andere Werte wirft Node (`not iterable`) → `Err`.
    pub fn list_from_json(devices: Option<&Value>) -> Result<Vec<Device>, String> {
        match devices {
            d if !truthy(d) => Ok(Vec::new()),
            Some(Value::Array(a)) => Ok(a.iter().map(|d| Device::from_json(Some(d))).collect()),
            Some(Value::String(s)) => Ok(s.chars().map(|_| Device::from_json(None)).collect()),
            Some(other) => Err(format!("TypeError: {other} is not iterable")),
            None => Ok(Vec::new()),
        }
    }
}

/// Warum ein Gerät keine SteuVE ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreReason {
    /// Unbekannte Fallgruppe oder keine positive Leistung.
    UnknownKindOrPower,
    /// Ladepunkt/Speicher bis 4,2 kW (Ziffer 2.4.1).
    NotAbove4200W,
    /// Wärmepumpen bzw. Klimaanlagen einer Gruppe zusammen bis 4,2 kW (Ziffer 2.4.2).
    GroupNotAbove4200W,
}

impl IgnoreReason {
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoreReason::UnknownKindOrPower => "unknown_kind_or_power",
            IgnoreReason::NotAbove4200W => "not_above_4200w",
            IgnoreReason::GroupNotAbove4200W => "group_not_above_4200w",
        }
    }
}

/// Ein ignoriertes Gerät. `id` wie in Node: bei unbekannter Fallgruppe `d?.id ?? null`, sonst `d.id` unverändert.
#[derive(Debug, Clone, PartialEq)]
pub struct Ignored {
    pub id: Option<Value>,
    pub reason: IgnoreReason,
}

/// Eine steuerbare Verbrauchseinrichtung (einzeln oder als Gruppe von Wärmepumpen bzw. Klimaanlagen).
#[derive(Debug, Clone, PartialEq)]
pub struct Steuve {
    /// `String(id)` bzw. `'<kind>:<control>'` für Gruppen.
    pub key: String,
    pub kind: SteuveKind,
    pub power_w: f64,
    pub control: Control,
    pub members: Vec<Option<Value>>,
}

/// Ergebnis von [`group_steuve`].
#[derive(Debug, Clone, PartialEq)]
pub struct Grouped {
    pub steuve: Vec<Steuve>,
    pub ignored: Vec<Ignored>,
}

/// SteuVE im Sinne der Festlegung bilden: nur Anlagen über 4,2 kW sind SteuVE (Ziffer 2.4.1); mehrere Wärmepumpen
/// bzw. mehrere Klimaanlagen zählen je Fallgruppe und Ansteuerung als eine SteuVE, sobald ihre Summe 4,2 kW
/// überschreitet (Ziffer 2.4.2). Reihenfolge wie Node: Einzelne in Listenfolge, dann die Gruppen in der Folge ihres
/// ersten Mitglieds; ignorierte Gruppenmitglieder am Ende. Node `groupSteuve(devices)`.
pub fn group_steuve(devices: &[Device]) -> Grouped {
    let mut steuve = Vec::new();
    let mut ignored = Vec::new();
    let mut groups: Vec<Steuve> = Vec::new(); // `${kind}:${control}` → Gruppe (nur WP/Klima), Einfügefolge
    for d in devices {
        let kind = match d.kind {
            Some(k) if d.power_w > 0.0 => k,
            _ => {
                let id = match &d.id {
                    None | Some(Value::Null) => Value::Null,
                    Some(v) => v.clone(),
                };
                ignored.push(Ignored { id: Some(id), reason: IgnoreReason::UnknownKindOrPower });
                continue;
            }
        };
        if kind.heat_or_cool() {
            let key = format!("{}:{}", kind.as_str(), d.control.as_str());
            match groups.iter_mut().find(|g| g.key == key) {
                Some(g) => {
                    g.power_w += d.power_w;
                    g.members.push(d.id.clone());
                }
                // Node beginnt bei 0 und addiert; 0 + P = P, da P > 0.
                None => groups.push(Steuve { key, kind, power_w: d.power_w, control: d.control, members: vec![d.id.clone()] }),
            }
            continue;
        }
        if d.power_w <= P14A_MIN_W {
            ignored.push(Ignored { id: d.id.clone(), reason: IgnoreReason::NotAbove4200W });
            continue;
        }
        steuve.push(Steuve { key: to_js_string(d.id.as_ref()), kind, power_w: d.power_w, control: d.control, members: vec![d.id.clone()] });
    }
    for g in groups {
        if g.power_w > P14A_MIN_W {
            steuve.push(g);
        } else {
            ignored.extend(g.members.into_iter().map(|id| Ignored { id, reason: IgnoreReason::GroupNotAbove4200W }));
        }
    }
    Grouped { steuve, ignored }
}

/// Welche Formel die Mindestleistung bestimmt hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Formula {
    /// Keine SteuVE über das EMS.
    None,
    /// Eine SteuVE: 4,2 kW.
    Single,
    /// 4,2 kW + (n−1)·GZF·4,2 kW.
    Standard,
    /// Mit WP/Klima über 11 kW: max(0,4·ΣP_WP ; 0,4·ΣP_Klima) + (n−1)·GZF·4,2 kW.
    LargeHpAc,
}

impl Formula {
    pub fn as_str(self) -> &'static str {
        match self {
            Formula::None => "none",
            Formula::Single => "single",
            Formula::Standard => "standard",
            Formula::LargeHpAc => "large_hp_ac",
        }
    }
}

/// Direkt angesteuerte SteuVE (Ziffer 4.4.a) mit eigener Mindestleistung.
#[derive(Debug, Clone, PartialEq)]
pub struct DirectSteuve {
    pub key: String,
    pub kind: SteuveKind,
    pub power_w: f64,
    pub pmin_w: f64,
}

/// Ergebnis von [`compute_pmin14a`].
#[derive(Debug, Clone, PartialEq)]
pub struct Pmin14a {
    /// Mindestleistung der über das EMS gesteuerten SteuVE (W, gerundet).
    pub pmin_w: f64,
    /// Zahl der SteuVE über das EMS.
    pub n: usize,
    /// Gleichzeitigkeitsfaktor (1 ohne SteuVE).
    pub gzf: f64,
    pub formula: Formula,
    pub steuve: Vec<Steuve>,
    pub ignored: Vec<Ignored>,
    pub direct: Vec<DirectSteuve>,
}

/// Mindestleistung Pmin,14a für die über das EMS gesteuerten SteuVE (Ziffer 4.5.2). Direkt angesteuerte SteuVE
/// haben je eigene Mindestleistung (4,2 kW bzw. 0,4·P über 11 kW) und gehen nicht in die EMS-Formel ein.
/// Node `computePmin14a(devices)`.
pub fn compute_pmin14a(devices: &[Device]) -> Pmin14a {
    let Grouped { steuve, ignored } = group_steuve(devices);
    let large_one = |s: &Steuve| s.kind.heat_or_cool() && s.power_w > P14A_LARGE_W;
    let direct = steuve
        .iter()
        .filter(|s| s.control == Control::Direct)
        .map(|s| DirectSteuve {
            key: s.key.clone(),
            kind: s.kind,
            power_w: s.power_w,
            pmin_w: if large_one(s) { math_round(P14A_SCALING * s.power_w) } else { P14A_MIN_W },
        })
        .collect();
    let ems: Vec<&Steuve> = steuve.iter().filter(|s| s.control == Control::Ems).collect();
    let n = ems.len();
    if n == 0 {
        return Pmin14a { pmin_w: 0.0, n, gzf: 1.0, formula: Formula::None, steuve, ignored, direct };
    }
    let gzf = simultaneity_factor(n as f64);
    let sum_kind = |kind: SteuveKind| ems.iter().filter(|s| s.kind == kind).fold(0.0, |a, s| a + s.power_w);
    let large = ems.iter().any(|s| large_one(s));
    let base =
        if large { jmax(P14A_SCALING * sum_kind(SteuveKind::Waermepumpe), P14A_SCALING * sum_kind(SteuveKind::Klima)) } else { P14A_MIN_W };
    let pmin_w = math_round(base + (n as f64 - 1.0) * gzf * P14A_MIN_W);
    let formula = if large {
        Formula::LargeHpAc
    } else if n == 1 {
        Formula::Single
    } else {
        Formula::Standard
    };
    Pmin14a { pmin_w, n, gzf, formula, steuve, ignored, direct }
}

// --- Budget und Bedarf ---------------------------------------------------------------------------------------------

/// Eingang von [`budget_w`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudgetInput {
    /// Vorgabe des Netzbetreibers (W), `Number(limitW)`.
    pub limit_w: f64,
    /// Netzbezug am Anschlusspunkt, Bezug positiv; `None` = kein gültiger, frischer Messwert (`null`/`undefined`).
    pub grid_import_w: Option<f64>,
    /// Aktuelle Leistung aller gesteuerten SteuVE, `Number(steuveW)`.
    pub steuve_w: f64,
    /// PV-Überschuss zusätzlich nutzen (Vorgabe `true`).
    pub use_pv_surplus: bool,
}

/// `x == null ? None : Some(Number(x))`.
fn opt_number(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        x => Some(to_number(x)),
    }
}

/// Argument einer Funktion mit `({ … })`-Zerlegung: `undefined`/`null` wirft in Node.
fn destructure<'a>(p: Option<&'a Value>, first: &str) -> Result<Option<&'a Value>, String> {
    match p {
        None | Some(Value::Null) => Err(format!("TypeError: Cannot destructure property '{first}'")),
        Some(Value::Object(_)) => Ok(p),
        Some(_) => Ok(None), // Zahl, Zeichenkette …: alle Eigenschaften undefined
    }
}

impl BudgetInput {
    /// Wie Node die Zerlegung `{ limitW, gridImportW, steuveW, usePvSurplus = true }` liest.
    pub fn from_json(p: Option<&Value>) -> Result<Self, String> {
        let p = destructure(p, "limitW")?;
        let pv = prop(p, "usePvSurplus");
        Ok(BudgetInput {
            limit_w: to_number(prop(p, "limitW")),
            grid_import_w: opt_number(prop(p, "gridImportW")),
            steuve_w: to_number(prop(p, "steuveW")),
            use_pv_surplus: pv.is_none() || truthy(pv),
        })
    }
}

/// Budget für die SteuVE während einer Begrenzung. Begrenzt ist nur der netzwirksame Bezug (Ziffer 2.3);
/// PV-Überschuss darf zusätzlich genutzt werden: `baseW = Netzbezug − Leistung der SteuVE`,
/// `Budget = Grenze + max(0, −baseW)`. Ohne gültigen Messwert nur die Grenze (null ist kein Bezug von 0 W).
/// Node `budgetW({ limitW, gridImportW, steuveW, usePvSurplus })`.
pub fn budget_w(p: &BudgetInput) -> f64 {
    let limit = jmax(0.0, or_zero(p.limit_w));
    match p.grid_import_w {
        Some(grid) if p.use_pv_surplus && grid.is_finite() => {
            let base_w = grid - jmax(0.0, or_zero(p.steuve_w));
            limit + jmax(0.0, -base_w)
        }
        _ => limit,
    }
}

/// Eingang von [`demand_w`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DemandInput {
    /// Fallgruppe (`kind === …`); `None` = andere.
    pub kind: Option<SteuveKind>,
    /// Höchstleistung, `Number(maxW)`.
    pub max_w: f64,
    /// Gemessene Leistung; `None` = kein Messwert (`null`/`undefined`).
    pub current_w: Option<f64>,
    /// Anlaufstufe des Aufrufers (Wallbox: Mindeststrom); `None` = keine Angabe (`null`/`undefined`).
    pub start_w: Option<f64>,
    /// `false` (nur genau `false`) = kein Bedarf, z. B. kein Auto an der Wallbox.
    pub available: bool,
}

impl DemandInput {
    /// Wie Node die Zerlegung `{ kind, maxW, currentW, startW = null, available = true }` liest.
    pub fn from_json(d: Option<&Value>) -> Result<Self, String> {
        let d = destructure(d, "kind")?;
        Ok(DemandInput {
            kind: kind_strict(prop(d, "kind")),
            max_w: to_number(prop(d, "maxW")),
            current_w: opt_number(prop(d, "currentW")),
            start_w: opt_number(prop(d, "startW")),
            available: prop(d, "available") != Some(&Value::Bool(false)),
        })
    }
}

/// Aktueller Bedarf eines Geräts (W, höchstens seine Höchstleistung): gemessene Leistung + Reserve zum Hochfahren,
/// mindestens die Anlaufstufe (Wallbox: `start_w`; Wärmepumpe/Klima ohne eigene Angabe: Anlaufreserve; Speicher:
/// keine). Ohne Messwert volle Höchstleistung; nicht verfügbar → 0. Node `demandW({…})`.
pub fn demand_w(d: &DemandInput) -> f64 {
    let max = jmax(0.0, or_zero(d.max_w));
    if !d.available {
        return 0.0;
    }
    let cur = match d.current_w {
        Some(c) if c.is_finite() => jmax(0.0, c),
        _ => return max,
    };
    let ramp = jmax(DEMAND_RAMP_MIN_W, DEMAND_RAMP_SHARE * max);
    let mut start = match d.start_w {
        Some(s) if s.is_finite() => jmax(0.0, s),
        _ => 0.0,
    };
    if d.start_w.is_none() && d.kind.is_some_and(SteuveKind::heat_or_cool) {
        start = jmax(DEMAND_START_MIN_W, DEMAND_START_SHARE * max);
    }
    math_round(jmin(max, jmax(cur + ramp, start)))
}

// --- Aufteilung ----------------------------------------------------------------------------------------------------

/// Ein Gerät für [`allocate_budget`].
#[derive(Debug, Clone, PartialEq)]
pub struct Consumer {
    /// Schlüssel im Ergebnis (`String(c.id)`). Gleiche ids teilen sich – wie in Node – einen Eintrag.
    pub id: String,
    /// Fallgruppe für den Vorrang; `None` = keine (kommt nach allen in der Vorrangliste).
    pub kind: Option<SteuveKind>,
    /// Höchstleistung, `Number(c.maxW)`; nur Geräte mit `max_w > 0` nehmen teil.
    pub max_w: f64,
    /// Bedarf (nur mit `demand`); `None` = keine Angabe (`null`/`undefined`) → Höchstleistung.
    pub need_w: Option<f64>,
    /// Läuft an seiner Grenze (`c.atCap === true`).
    pub at_cap: bool,
}

impl Consumer {
    /// `(consumers || [])`: falsch → leer, Liste → je Objekt-Eintrag (andere Einträge filtert Node über
    /// `c && Number(c.maxW) > 0` ohnehin heraus). Andere Werte wirft Node (`filter is not a function`) → `Err`.
    pub fn list_from_json(consumers: Option<&Value>) -> Result<Vec<Consumer>, String> {
        match consumers {
            c if !truthy(c) => Ok(Vec::new()),
            Some(Value::Array(a)) => Ok(a
                .iter()
                .filter(|c| c.is_object())
                .map(|c| {
                    let c = Some(c);
                    Consumer {
                        id: to_js_string(prop(c, "id")),
                        kind: kind_strict(prop(c, "kind")),
                        max_w: to_number(prop(c, "maxW")),
                        need_w: opt_number(prop(c, "needW")),
                        at_cap: prop(c, "atCap") == Some(&Value::Bool(true)),
                    }
                })
                .collect()),
            Some(other) => Err(format!("TypeError: (consumers || []).filter is not a function ({other})")),
            None => Ok(Vec::new()),
        }
    }
}

/// Optionen von [`allocate_budget`] (Node `{ mode = 'priority', priority = DEFAULT_PRIORITY, demand = false }`).
#[derive(Debug, Clone, PartialEq)]
pub struct AllocateOptions {
    pub mode: AllocationMode,
    /// Vorrang der Fallgruppen; die erste Nennung zählt (`indexOf`), nicht genannte kommen zuletzt.
    pub priority: Vec<SteuveKind>,
    /// Zuerst nach Bedarf (`needW`), dann der Rest.
    pub demand: bool,
}

impl Default for AllocateOptions {
    fn default() -> Self {
        AllocateOptions { mode: AllocationMode::Priority, priority: DEFAULT_PRIORITY.to_vec(), demand: false }
    }
}

impl AllocateOptions {
    /// Wie Node die Optionen liest. `priority || DEFAULT_PRIORITY`: falsch → Vorgabe. Einträge, die keine der vier
    /// Fallgruppen sind, fallen weg (sie träfen nur ein Gerät ohne Fallgruppe; Reihenfolge der übrigen bleibt).
    /// Keine Liste (Node: Zeichenkette → Teilstring-Suche, sonst `indexOf is not a function`) → `Err`.
    pub fn from_json(opts: Option<&Value>) -> Result<Self, String> {
        let o = match opts {
            Some(Value::Null) => return Err("TypeError: Cannot read properties of null (reading 'mode')".into()),
            Some(Value::Object(_)) => opts,
            _ => None,
        };
        let priority = match prop(o, "priority") {
            p if !truthy(p) => DEFAULT_PRIORITY.to_vec(),
            Some(Value::Array(a)) => a.iter().filter_map(|k| kind_strict(Some(k))).collect(),
            Some(other) => return Err(format!("priority {other} ist keine Liste (Node: indexOf auf Nicht-Liste)")),
            None => DEFAULT_PRIORITY.to_vec(),
        };
        Ok(AllocateOptions { mode: AllocationMode::from_json(prop(o, "mode")), priority, demand: truthy(prop(o, "demand")) })
    }
}

/// Teilt das Budget auf die steuerbaren Geräte auf (Ziffer 4.5.2 Satz 6: nach eigener Maßgabe des Betreibers).
///
/// * `Priority`: in der Reihenfolge der Fallgruppen, jedes Gerät bis zu seiner Höchstleistung, bis das Budget
///   verbraucht ist. `Proportional`: anteilig nach Höchstleistung.
/// * Mit `demand` zuerst nach Bedarf: (1) jedes Gerät bis zu seinem Bedarf, (2) der Rest an Geräte, die an ihrer
///   Grenze laufen (`at_cap`), bis zur Höchstleistung, (3) was übrig ist, an alle bis zur Höchstleistung.
///
/// Es verfällt nichts, und die Summe bleibt im Budget. Ergebnis: Watt je Gerät (abgerundet) als Liste in
/// JS-Schlüsselfolge (Array-Index-Schlüssel aufsteigend, dann Einfügefolge). Budget ungültig (NaN, < 0) oder kein
/// Gerät → leer. Node `allocateBudget(budget, consumers, opts)`.
pub fn allocate_budget(budget: f64, consumers: &[Consumer], opts: &AllocateOptions) -> Vec<(String, f64)> {
    let list: Vec<&Consumer> = consumers.iter().filter(|c| c.max_w > 0.0).collect();
    // Objekt-Schlüssel wie `out[c.id]`/`got[c.id]`: gleiche ids teilen sich einen Platz.
    let mut keys: Vec<&str> = Vec::new();
    let slot: Vec<usize> = list
        .iter()
        .map(|c| {
            keys.iter().position(|k| *k == c.id).unwrap_or_else(|| {
                keys.push(&c.id);
                keys.len() - 1
            })
        })
        .collect();
    let total = list.iter().fold(0.0, |s, c| s + c.max_w);
    if list.is_empty() || budget.is_nan() || budget < 0.0 {
        return Vec::new();
    }
    let mut out: Vec<f64> = vec![0.0; keys.len()];
    if total <= budget {
        for (c, &s) in list.iter().zip(&slot) {
            out[s] = c.max_w.floor(); // gleiche id: die letzte Zuweisung gilt
        }
        return js_object(&keys, &out);
    }
    let prio = &opts.priority;
    let rank = |k: Option<SteuveKind>| k.and_then(|k| prio.iter().position(|p| *p == k)).unwrap_or(prio.len());
    let mut ordered: Vec<usize> = (0..list.len()).collect();
    ordered.sort_by_key(|&i| rank(list[i].kind)); // stabil wie Array.prototype.sort
    let max_of = |i: usize| list[i].max_w;
    let mut got = vec![0.0; keys.len()];
    let mut rest = budget;

    // Füllt die Geräte bis zur Obergrenze cap(i): nach Vorrang oder anteilig zum jeweils freien Spielraum.
    let mut fill = |items: &[usize], cap: &dyn Fn(usize) -> f64| {
        if rest.is_nan() || rest <= 0.0 || items.is_empty() {
            return;
        }
        if opts.mode == AllocationMode::Proportional {
            let room: Vec<f64> = items.iter().map(|&i| jmax(0.0, cap(i) - got[slot[i]])).collect();
            let sum = room.iter().fold(0.0, |a, h| a + h);
            if sum.is_nan() || sum <= 0.0 {
                return;
            }
            let f = jmin(1.0, rest / sum);
            let mut used = 0.0;
            for (k, &i) in items.iter().enumerate() {
                let w = room[k] * f;
                got[slot[i]] += w;
                used += w;
            }
            rest -= used;
            return;
        }
        for &i in items {
            let w = jmax(0.0, jmin(cap(i) - got[slot[i]], rest));
            got[slot[i]] += w;
            rest -= w;
        }
    };

    if opts.demand {
        let need = |i: usize| {
            let c = list[i];
            let n = match c.need_w {
                Some(n) if n.is_finite() => jmax(0.0, n),
                _ => c.max_w,
            };
            jmin(c.max_w, n)
        };
        fill(&ordered, &need);
        let at_cap: Vec<usize> = ordered.iter().copied().filter(|&i| list[i].at_cap).collect();
        fill(&at_cap, &max_of);
    }
    fill(&ordered, &max_of);
    for &s in &slot {
        out[s] = jmax(0.0, got[s].floor());
    }
    js_object(&keys, &out)
}

/// Ein frisches JS-Objekt aus Schlüsseln in Einfügefolge: Array-Index-Schlüssel kommen aufsteigend zuerst.
/// `__proto__` legt per Zuweisung keine eigene Eigenschaft an (Setter von `Object.prototype`) → fehlt wie in Node.
fn js_object(keys: &[&str], values: &[f64]) -> Vec<(String, f64)> {
    let mut idx: Vec<(u32, usize)> = keys.iter().enumerate().filter_map(|(i, k)| array_index(k).map(|n| (n, i))).collect();
    idx.sort_unstable();
    let named = keys.iter().enumerate().filter(|(_, k)| array_index(k).is_none() && **k != "__proto__").map(|(i, _)| i);
    idx.into_iter().map(|(_, i)| i).chain(named).map(|i| (keys[i].to_string(), values[i])).collect()
}

// --- Konfiguration -------------------------------------------------------------------------------------------------

/// Anteil eines Geräts in einer Tabelle Geräte-ID → Watt setzen (A13, Christin 21.11.2026): eigene Dateneigenschaft,
/// auch für IDs wie `__proto__` oder `constructor` (Node `Object.defineProperty`). Ein vorhandener Schlüssel bleibt an
/// seiner Stelle, ein neuer kommt ans Ende. Gibt den Wert zurück. Node `setShare(table, id, value)`.
pub fn set_share(table: &mut serde_json::Map<String, Value>, id: &str, value: Value) -> Value {
    table.insert(id.to_owned(), value.clone());
    value
}

/// Anteil eines Geräts aus einer Tabelle – nur eigene Schlüssel (nie `constructor` o. Ä. vom Prototyp); `None` =
/// `undefined`. Node `ownShare(table, id)`.
pub fn own_share<'a>(table: Option<&'a serde_json::Map<String, Value>>, id: &str) -> Option<&'a Value> {
    table.and_then(|t| t.get(id))
}

/// Ein Gerät von Hand (`paragraph14a.devices`) für Anlagen, die DVhub nicht selbst steuert.
#[derive(Debug, Clone, PartialEq)]
pub struct ManualDevice {
    /// `String(d.id || 'manual-<n>')` (n zählt die gültigen Einträge ab 1).
    pub id: String,
    /// Höchstens 60 UTF-16-Einheiten.
    pub name: String,
    pub kind: SteuveKind,
    /// `Math.round(Number(d.powerW))` (kann bei 0 < P < 0,5 W zu 0 werden – wie Node).
    pub power_w: f64,
    pub control: Control,
}

impl ManualDevice {
    /// Als Eintrag für [`group_steuve`]/[`compute_pmin14a`].
    pub fn device(&self) -> Device {
        Device::new(&self.id, self.kind, self.power_w, self.control)
    }
}

/// Relaiskontakt einer FNN-Steuerbox (nur „gedimmt ja/nein“).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayConfig {
    /// Nur mit `enabled === true` und nicht leerem Thema.
    pub enabled: bool,
    pub topic: String,
    /// Bei welchem Pegel gedimmt ist (Vorgabe `high`).
    pub active_when: RelayLevel,
}

/// Konfiguration mit Vorgaben (`resolveParagraph14aConfig`).
#[derive(Debug, Clone, PartialEq)]
pub struct P14aConfig {
    pub auto_devices: bool,
    pub devices: Vec<ManualDevice>,
    pub allocation: AllocationMode,
    /// Zuerst nach aktuellem Bedarf (ab 1.0.10 Standard, auch ohne den Schlüssel).
    pub demand_first: bool,
    pub priority: [SteuveKind; 4],
    pub priority_preset: PriorityPreset,
    pub use_pv_surplus: bool,
    /// Hausspeicher deckt zuerst, gekürzt wird nur der Rest.
    pub battery_assist: bool,
    pub relay: RelayConfig,
}

/// Konfiguration `cfg.paragraph14a` mit Vorgaben lesen; ungültige Geräte fallen raus.
/// Node `resolveParagraph14aConfig(cfg)`.
///
/// `priorityPreset` gilt nur als Text und nur mit einem der drei eigenen Schlüssel (A8, Christin 21.11.2026; Node
/// `typeof … === 'string' && Object.hasOwn(PRIORITY_PRESETS, …)`), sonst `heat_first`.
pub fn resolve_config(cfg: Option<&Value>) -> P14aConfig {
    let p = prop(cfg, "paragraph14a").filter(|v| truthy(Some(v)));
    let relay = prop(p, "relay").filter(|v| truthy(Some(v)));
    let not_false = |k: &str| prop(p, k) != Some(&Value::Bool(false));
    let devices = match prop(p, "devices") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|d| {
                let d = Some(d);
                let kind = kind_strict(prop(d, "kind"))?;
                (to_number(prop(d, "powerW")) > 0.0).then_some((d, kind))
            })
            .enumerate()
            .map(|(i, (d, kind))| {
                let id = prop(d, "id");
                let name = prop(d, "name");
                ManualDevice {
                    id: if truthy(id) { to_js_string(id) } else { format!("manual-{}", i + 1) },
                    name: utf16_prefix(&if truthy(name) { to_js_string(name) } else { String::new() }, 60),
                    kind,
                    power_w: math_round(to_number(prop(d, "powerW"))),
                    control: Control::from_json(prop(d, "control")),
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    // A8: nur Texte, nur eigene Schlüssel (kein `String(x)` mehr – `["ev_first"]` gilt nicht).
    let preset = prop(p, "priorityPreset").and_then(Value::as_str).and_then(PriorityPreset::parse);
    let topic = prop(relay, "topic").and_then(Value::as_str).map(trim);
    P14aConfig {
        auto_devices: not_false("autoDevices"),
        devices,
        allocation: AllocationMode::from_json(prop(p, "allocation")),
        demand_first: not_false("demandFirst"),
        priority: preset.map_or(DEFAULT_PRIORITY, PriorityPreset::order),
        priority_preset: preset.unwrap_or(PriorityPreset::HeatFirst),
        use_pv_surplus: not_false("usePvSurplus"),
        battery_assist: not_false("batteryAssist"),
        relay: RelayConfig {
            enabled: prop(relay, "enabled") == Some(&Value::Bool(true)) && topic.is_some_and(|t| !t.is_empty()),
            topic: topic.unwrap_or_default().to_string(),
            active_when: if prop(relay, "activeWhen").and_then(Value::as_str) == Some("low") { RelayLevel::Low } else { RelayLevel::High },
        },
    }
}

// --- Relais-Nutzlast -----------------------------------------------------------------------------------------------

/// `String(payload ?? '')` für einen JSON-Wert (Zahl, Wahrheitswert, Zeichenkette …).
pub fn relay_payload_text(payload: Option<&Value>) -> String {
    match payload {
        None | Some(Value::Null) => String::new(),
        p => to_js_string(p),
    }
}

/// Ergebnis von `parseMqttPayload`: unbrauchbar (`undefined`), `null` oder endliche Zahl.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mqtt {
    Undefined,
    Null,
    Num(f64),
}

fn finite_num(x: f64) -> Mqtt {
    if x.is_finite() { Mqtt::Num(x) } else { Mqtt::Undefined }
}

/// Node `parseMqttPayload(payload)` (`transport-mqtt.js`) für `text = String(payload ?? '')`: nackte Zahl, JSON-Zahl
/// oder Venus `{"value": X}`. JSON wie `JSON.parse`, Zahlen wie `Number(…)`.
fn parse_mqtt_payload(text: &str) -> Mqtt {
    let text = trim(text);
    if text.is_empty() {
        return Mqtt::Undefined;
    }
    match parse_json_text(text) {
        Ok(Value::Number(n)) => finite_num(n.as_f64().unwrap_or(f64::NAN)),
        Ok(Value::Object(o)) if o.contains_key("value") => match &o["value"] {
            Value::Null => Mqtt::Null,
            Value::Number(n) => finite_num(n.as_f64().unwrap_or(f64::NAN)),
            Value::String(s) if !trim(s).is_empty() => finite_num(string_to_number(s)),
            _ => Mqtt::Undefined,
        },
        Ok(_) => Mqtt::Undefined,
        Err(_) => finite_num(string_to_number(text)),
    }
}

/// Schaltzustand aus einer MQTT-Nachricht (`text = String(payload ?? '')`, siehe [`relay_payload_text`]):
/// 1/true/on/closed/high/yes = `High`, 0/false/off/open/low/no = `Low` (Groß-/Kleinschreibung egal), Zahlen und
/// Venus-JSON `{"value": …}` (auch Wahrheitswerte), sonst `None` (unbekannt). Node `parseRelayPayload(payload)`.
pub fn parse_relay_payload(text: &str) -> Option<RelayLevel> {
    let lower = trim(text).to_lowercase();
    if ["on", "true", "closed", "high", "yes"].contains(&lower.as_str()) {
        return Some(RelayLevel::High);
    }
    if ["off", "false", "open", "low", "no"].contains(&lower.as_str()) {
        return Some(RelayLevel::Low);
    }
    let mut v = parse_mqtt_payload(text);
    // Noch nichts erkannt: Wahrheitswert im kleingeschriebenen JSON (`{"Value": TRUE}` → `{"value": true}`).
    if v == Mqtt::Undefined
        && let Ok(o) = parse_json_text(&lower)
    {
        if let Some(Value::Bool(b)) = o.get("value") {
            v = Mqtt::Num(f64::from(u8::from(*b)));
        }
        if let Value::Bool(b) = o {
            v = Mqtt::Num(f64::from(u8::from(b)));
        }
    }
    match v {
        Mqtt::Undefined | Mqtt::Null => None,
        Mqtt::Num(x) => Some(if x != 0.0 { RelayLevel::High } else { RelayLevel::Low }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dev(id: &str, kind: SteuveKind, power_w: f64) -> Device {
        Device::new(id, kind, power_w, Control::Ems)
    }

    fn cons(id: &str, kind: SteuveKind, max_w: f64, need_w: Option<f64>, at_cap: bool) -> Consumer {
        Consumer { id: id.into(), kind: Some(kind), max_w, need_w, at_cap }
    }

    fn alloc_json(budget: f64, consumers: Value, opts: Value) -> Vec<(String, f64)> {
        let list = Consumer::list_from_json(Some(&consumers)).expect("Liste");
        allocate_budget(budget, &list, &AllocateOptions::from_json(Some(&opts)).expect("Optionen"))
    }

    fn pairs(v: &[(&str, f64)]) -> Vec<(String, f64)> {
        v.iter().map(|(k, w)| ((*k).to_string(), *w)).collect()
    }

    fn relay(p: &str) -> Option<&'static str> {
        parse_relay_payload(p).map(RelayLevel::as_str)
    }

    #[test]
    fn konstanten_wie_node() {
        assert_eq!((P14A_MIN_W, P14A_LARGE_W, P14A_SCALING), (4200.0, 11000.0, 0.4));
        assert_eq!((DEMAND_RAMP_MIN_W, DEMAND_RAMP_SHARE, DEMAND_START_MIN_W, DEMAND_START_SHARE), (500.0, 0.1, 1000.0, 0.3));
        assert_eq!(RELAY_RESTORED_MAX_MS, 86_400_000);
        assert_eq!(STEUVE_KINDS.map(SteuveKind::as_str), ["ladepunkt", "waermepumpe", "klima", "speicher"]);
        assert_eq!(STEUVE_KINDS.map(SteuveKind::label), ["Ladepunkt", "Wärmepumpe", "Raumkühlung", "Stromspeicher"]);
        assert_eq!(DEFAULT_PRIORITY, PriorityPreset::HeatFirst.order());
        assert_eq!(PriorityPreset::EvFirst.order().map(SteuveKind::as_str), ["ladepunkt", "waermepumpe", "klima", "speicher"]);
        assert_eq!(PriorityPreset::StorageFirst.order().map(SteuveKind::as_str), ["speicher", "waermepumpe", "klima", "ladepunkt"]);
    }

    /// Node-Werte (probe 21.11., `simultaneityFactor`): Zwischenwerte runden auf zwei Stellen, Grenze bei 2.
    #[test]
    fn gleichzeitigkeit_grenzfaelle() {
        let cases = [(2.5, 0.78), (8.9, 0.46), (10.0, 0.45), (f64::INFINITY, 0.45), (2.04, 0.8), (2.1, 0.8), (-1.0, 1.0)];
        for (n, want) in cases {
            assert_eq!(simultaneity_factor(n), want, "n = {n}");
        }
        assert_eq!(simultaneity_factor(f64::NAN), 1.0);
        assert_eq!(simultaneity_factor(1.999_999), 1.0, "Grenze: erst ab 2");
        assert_eq!(simultaneity_factor(2.0), 0.8);
        assert_eq!(simultaneity_factor(to_number(Some(&json!("3")))), 0.75);
        assert_eq!(simultaneity_factor(to_number(Some(&json!([3])))), 0.75);
    }

    /// Node-Werte (probe 21.11., `groupSteuve`): Gruppen je Fallgruppe *und* Ansteuerung, Reihenfolge, ids.
    #[test]
    fn steuve_bilden_wie_node() {
        let list = json!([
            {"kind": "ladepunkt", "powerW": 3000},
            {"id": "k1", "kind": "klima", "powerW": 2000, "control": "direct"},
            {"id": "w1", "kind": "waermepumpe", "powerW": 2000},
            {"kind": "waermepumpe", "powerW": 2500},
            {"id": "k2", "kind": "klima", "powerW": 3000, "control": "direct"},
            {"id": 5, "kind": ["speicher"], "powerW": "5000"},
            null, 7,
            {"id": null, "kind": "toaster", "powerW": 9000},
            {"id": "neg", "kind": "speicher", "powerW": -1},
            {"kind": "ladepunkt", "powerW": 4200},
            {"kind": "ladepunkt", "powerW": 4200.5}
        ]);
        let g = group_steuve(&Device::list_from_json(Some(&list)).expect("gültig"));
        let keys: Vec<_> = g.steuve.iter().map(|s| (s.key.as_str(), s.kind.as_str(), s.power_w, s.control.as_str())).collect();
        assert_eq!(
            keys,
            [
                ("5", "speicher", 5000.0, "ems"),
                ("undefined", "ladepunkt", 4200.5, "ems"),
                ("klima:direct", "klima", 5000.0, "direct"),
                ("waermepumpe:ems", "waermepumpe", 4500.0, "ems"),
            ]
        );
        assert_eq!(g.steuve[0].members, [Some(json!(5))], "id unverändert");
        assert_eq!(g.steuve[3].members, [Some(json!("w1")), None], "fehlende id bleibt undefined");
        let ign: Vec<_> = g.ignored.iter().map(|i| (i.id.clone(), i.reason.as_str())).collect();
        assert_eq!(
            ign,
            [
                (None, "not_above_4200w"),
                (Some(Value::Null), "unknown_kind_or_power"),
                (Some(Value::Null), "unknown_kind_or_power"),
                (Some(Value::Null), "unknown_kind_or_power"),
                (Some(json!("neg")), "unknown_kind_or_power"),
                (None, "not_above_4200w"),
            ]
        );
        // Zeichenkette ist in JS iterierbar: je Zeichen ein ignorierter Eintrag; Objekt wirft.
        assert_eq!(group_steuve(&Device::list_from_json(Some(&json!("ab"))).expect("gültig")).ignored.len(), 2);
        assert!(Device::list_from_json(Some(&json!(""))).expect("gültig").is_empty());
        assert!(Device::list_from_json(Some(&json!({}))).is_err());
        // Gruppe genau 4,2 kW: keine SteuVE (> 4200), Mitglieder einzeln ignoriert.
        let g = group_steuve(&[dev("a", SteuveKind::Klima, 2100.0), dev("b", SteuveKind::Klima, 2100.0)]);
        assert!(g.steuve.is_empty());
        assert_eq!(g.ignored.iter().map(|i| i.reason).collect::<Vec<_>>(), [IgnoreReason::GroupNotAbove4200W; 2]);
    }

    /// Node-Werte (probe 21.11., `computePmin14a`).
    #[test]
    fn mindestleistung_grenzfaelle() {
        let ems = |l: &[(&str, SteuveKind, f64)]| compute_pmin14a(&l.iter().map(|(i, k, p)| dev(i, *k, *p)).collect::<Vec<_>>());
        use SteuveKind::{Klima, Ladepunkt, Speicher, Waermepumpe};
        // Klima über 11 kW: 0,4·ΣKlima ist größer als 0,4·ΣWP.
        let r = ems(&[("k", Klima, 20000.0), ("w", Waermepumpe, 6000.0), ("b", Speicher, 5000.0)]);
        assert_eq!((r.pmin_w, r.n, r.gzf, r.formula), (14300.0, 3, 0.75, Formula::LargeHpAc));
        let r = ems(&[("k", Klima, 12000.0), ("w", Waermepumpe, 13000.0)]);
        assert_eq!((r.pmin_w, r.formula), (8560.0, Formula::LargeHpAc));
        let r = ems(&[("w", Waermepumpe, 11001.3), ("b", Speicher, 5000.0), ("c", Ladepunkt, 5000.0)]);
        assert_eq!(r.pmin_w, 10701.0, "Math.round(4400.52 + 6300)");
        let r = compute_pmin14a(
            &(0..10).map(|i| dev(&format!("d{i}"), if i % 2 == 1 { Ladepunkt } else { Speicher }, 5000.0)).collect::<Vec<_>>(),
        );
        assert_eq!((r.pmin_w, r.n, r.gzf, r.formula), (21210.0, 10, 0.45, Formula::Standard));
        // Genau 11 kW ist nicht „über 11 kW“; direkte: eigene Pmin, nicht in der EMS-Formel.
        let r = compute_pmin14a(&[
            dev("w", Waermepumpe, 11000.0),
            Device::new("wd", Waermepumpe, 11000.0, Control::Direct),
            Device::new("kd", Klima, 11001.0, Control::Direct),
            Device::new("ld", Ladepunkt, 22000.0, Control::Direct),
        ]);
        assert_eq!((r.pmin_w, r.n, r.formula), (4200.0, 1, Formula::Single));
        let d: Vec<_> = r.direct.iter().map(|d| (d.key.as_str(), d.pmin_w)).collect();
        assert_eq!(d, [("ld", 4200.0), ("waermepumpe:direct", 4200.0), ("klima:direct", 4400.0)]);
        let r = compute_pmin14a(&[Device::new("w", Waermepumpe, 11001.25, Control::Direct)]);
        assert_eq!((r.pmin_w, r.n, r.gzf, r.formula, r.direct[0].pmin_w), (0.0, 0, 1.0, Formula::None, 4401.0));
    }

    /// Node-Werte (probe 21.11., `budgetW`): Umwandlung der Eingänge.
    #[test]
    fn budget_umwandlung_wie_node() {
        let b = |j: Value| budget_w(&BudgetInput::from_json(Some(&j)).expect("gültig"));
        assert_eq!(b(json!({"limitW": "4200", "gridImportW": "-1000", "steuveW": "500"})), 5700.0);
        assert_eq!(b(json!({"limitW": 4200, "gridImportW": "", "steuveW": 3000})), 7200.0, "'' ist Messwert 0");
        assert_eq!(b(json!({"limitW": 4200, "gridImportW": -1000, "steuveW": 0, "usePvSurplus": 0})), 4200.0);
        assert_eq!(b(json!({"limitW": 4200, "gridImportW": -1000, "steuveW": 0, "usePvSurplus": null})), 4200.0);
        assert_eq!(b(json!({"limitW": -5, "gridImportW": -1000, "steuveW": -300})), 1000.0);
        assert_eq!(b(json!({"limitW": "x", "gridImportW": "y", "steuveW": 0})), 0.0);
        let inf = BudgetInput { limit_w: 1.0, grid_import_w: Some(f64::NEG_INFINITY), steuve_w: 0.0, use_pv_surplus: true };
        assert_eq!(budget_w(&inf), 1.0);
        assert!(BudgetInput::from_json(None).is_err(), "Node: Cannot destructure");
        // Grenze genau: Netzbezug = Leistung der SteuVE → kein Zuschlag, aber auch nichts abgezogen.
        let eq = BudgetInput { limit_w: 4200.0, grid_import_w: Some(3000.0), steuve_w: 3000.0, use_pv_surplus: true };
        assert_eq!(budget_w(&eq).to_bits(), 4200f64.to_bits());
    }

    /// Node-Werte (probe 21.11., `demandW`).
    #[test]
    fn bedarf_grenzfaelle_wie_node() {
        let d = |j: Value| demand_w(&DemandInput::from_json(Some(&j)).expect("gültig"));
        assert_eq!(d(json!({"kind": "waermepumpe", "maxW": 5500, "currentW": 0, "startW": ""})), 550.0, "'' ist Angabe 0");
        assert_eq!(d(json!({"kind": "ladepunkt", "maxW": 11000, "currentW": 0, "startW": -5})), 1100.0);
        assert_eq!(d(json!({"kind": "klima", "maxW": 5500, "currentW": 0, "startW": "x"})), 550.0);
        assert_eq!(d(json!({"kind": ["klima"], "maxW": 5500, "currentW": 0})), 550.0, "kind streng verglichen");
        assert_eq!(d(json!({"kind": "klima", "maxW": 5500, "currentW": 0, "available": 0})), 1650.0, "nur false zählt");
        assert_eq!(d(json!({"kind": "speicher", "maxW": "10000", "currentW": "-300"})), 1000.0);
        assert_eq!(d(json!({"kind": "speicher", "maxW": 10000, "currentW": ""})), 1000.0);
        assert_eq!(d(json!({"kind": "speicher", "maxW": "x", "currentW": 100})), 0.0);
        assert_eq!(d(json!({"kind": "speicher", "maxW": 5005, "currentW": 0.5})), 501.0, "Math.round(500.5 + 0.5)");
        assert_eq!(d(json!({"kind": "waermepumpe", "maxW": 20000, "currentW": 0})), 6000.0, "30 % über 1 kW");
        assert_eq!(d(json!({"kind": "ladepunkt", "maxW": 20000, "currentW": 1000})), 3000.0, "10 % über 500 W");
        let inf = DemandInput { kind: None, max_w: f64::INFINITY, current_w: Some(1000.0), start_w: None, available: true };
        assert_eq!(demand_w(&inf), f64::INFINITY);
        assert!(DemandInput::from_json(None).is_err(), "Node: Cannot destructure");
        // Rundung: .5 nach oben (Math.round), nicht zur geraden Zahl.
        let half = DemandInput { kind: None, max_w: 10000.0, current_w: Some(500.5), start_w: None, available: true };
        assert_eq!(demand_w(&half), 1501.0);
        let half = DemandInput { kind: None, max_w: 10000.0, current_w: Some(1500.5), start_w: None, available: true };
        assert_eq!(demand_w(&half), 2501.0);
    }

    /// Node-Werte (probe 21.11., `allocateBudget`): Schlüssel wie ein JS-Objekt (Reihenfolge, gleiche ids, `__proto__`).
    #[test]
    fn aufteilung_schluessel_wie_js_objekt() {
        let r = alloc_json(
            5000.0,
            json!([{"id": "z", "kind": "speicher", "maxW": 3000}, {"id": 10, "kind": "ladepunkt", "maxW": 3000},
                   {"id": "2", "kind": "klima", "maxW": 3000}, {"id": "01", "kind": "waermepumpe", "maxW": 3000}]),
            json!({}),
        );
        assert_eq!(r, pairs(&[("2", 2000.0), ("10", 0.0), ("z", 0.0), ("01", 3000.0)]));
        let r = alloc_json(
            9000.0,
            json!([{"id": "4294967295", "kind": "speicher", "maxW": 3000}, {"id": "4294967294", "kind": "speicher", "maxW": 3000},
                   {"id": "b", "kind": "speicher", "maxW": 3000}, {"id": "7", "kind": "speicher", "maxW": 3000}]),
            json!({}),
        );
        assert_eq!(r, pairs(&[("7", 0.0), ("4294967294", 3000.0), ("4294967295", 3000.0), ("b", 3000.0)]));
        let two = json!([{"id": "a", "kind": "speicher", "maxW": 3000}, {"id": "a", "kind": "ladepunkt", "maxW": 4000}]);
        assert_eq!(alloc_json(5000.0, two.clone(), json!({})), pairs(&[("a", 4000.0)]));
        assert_eq!(alloc_json(5000.0, two, json!({"mode": "proportional"})), pairs(&[("a", 5000.0)]));
        let two = json!([{"id": "a", "kind": "speicher", "maxW": 3000}, {"id": "a", "kind": "ladepunkt", "maxW": 4000.7}]);
        assert_eq!(alloc_json(50000.0, two, json!({})), pairs(&[("a", 4000.0)]), "letzte Zuweisung gewinnt");
        let proto = json!([{"id": "__proto__", "kind": "ladepunkt", "maxW": 3000}, {"id": "b", "kind": "speicher", "maxW": 3000}]);
        assert_eq!(alloc_json(1000.0, proto.clone(), json!({})), pairs(&[("b", 0.0)]));
        assert_eq!(alloc_json(100000.0, proto, json!({})), pairs(&[("b", 3000.0)]));
        assert_eq!(alloc_json(1000.0, json!([{"kind": "speicher", "maxW": 4000}]), json!({})), pairs(&[("undefined", 1000.0)]));
    }

    /// Node-Werte (probe 21.11., `allocateBudget`): Budget, Optionen und Einträge wie Node gelesen.
    #[test]
    fn aufteilung_eingaenge_wie_node() {
        let ab = json!([{"id": "a", "kind": "speicher", "maxW": 3000}, {"id": "b", "kind": "ladepunkt", "maxW": 4000}]);
        let budget = |v: Value| to_number(Some(&v));
        let list = Consumer::list_from_json(Some(&ab)).expect("gültig");
        let d = AllocateOptions::default();
        assert_eq!(allocate_budget(budget(json!("5000")), &list, &d), pairs(&[("a", 1000.0), ("b", 4000.0)]));
        assert_eq!(allocate_budget(budget(json!(null)), &list[..1], &d), pairs(&[("a", 0.0)]));
        assert!(allocate_budget(f64::NAN, &list, &d).is_empty(), "undefined → {{}}");
        assert!(allocate_budget(-1.0, &list, &d).is_empty());
        assert_eq!(allocate_budget(0.0, &list[..1], &d), pairs(&[("a", 0.0)]), "0 ist gültig");
        // Unendliche Höchstleistung: anteilig NaN wie Node, nach Vorrang der Rest.
        let inf = vec![cons("a", SteuveKind::Speicher, f64::INFINITY, None, false), cons("b", SteuveKind::Ladepunkt, 4000.0, None, false)];
        let r = allocate_budget(5000.0, &inf, &AllocateOptions { mode: AllocationMode::Proportional, ..d.clone() });
        assert!(r[0].1.is_nan() && r[1] == ("b".to_string(), 0.0));
        assert_eq!(allocate_budget(5000.0, &inf, &d), pairs(&[("a", 1000.0), ("b", 4000.0)]));
        // Unbekannte Fallgruppe kommt zuletzt; Vorrang null → Vorgabe; Modus nur genau 'proportional'.
        let r = alloc_json(
            5000.0,
            json!([{"id": "x", "kind": "heizstab", "maxW": 3000}, {"id": "b", "kind": "speicher", "maxW": 4000}, {"id": "c", "kind": "ladepunkt", "maxW": 4000}]),
            json!({}),
        );
        assert_eq!(r, pairs(&[("x", 0.0), ("b", 1000.0), ("c", 4000.0)]));
        let bc = json!([{"id": "b", "kind": "speicher", "maxW": 4000}, {"id": "c", "kind": "ladepunkt", "maxW": 4000}]);
        assert_eq!(alloc_json(5000.0, bc.clone(), json!({"priority": null})), pairs(&[("b", 1000.0), ("c", 4000.0)]));
        assert_eq!(alloc_json(5000.0, bc.clone(), json!({"mode": "PROPORTIONAL"})), pairs(&[("b", 1000.0), ("c", 4000.0)]));
        assert!(AllocateOptions::from_json(Some(&json!(null))).is_err(), "Node: Cannot read properties of null");
        assert!(AllocateOptions::from_json(Some(&json!({"priority": 5}))).is_err(), "Node: indexOf is not a function");
        // P5-8: jede Nicht-Liste ist in Rust ein Fehler der JSON-Sicht (Node: Zeichenkette → Teilstring-Suche, sonst
        // TypeError – beides erst bei gültigem, überschrittenem Budget und mindestens zwei Geräten).
        for p in [json!("speicher"), json!({}), json!(true)] {
            assert!(AllocateOptions::from_json(Some(&json!({ "priority": p }))).is_err(), "priority {p}");
        }
        let r = alloc_json(
            5000.0,
            json!([{"id": "b", "kind": "speicher", "maxW": "4000.9"}, {"id": "c", "kind": "ladepunkt", "maxW": true}, null, 5, {"id": "d", "maxW": 0}]),
            json!({}),
        );
        assert_eq!(r, pairs(&[("b", 4000.0), ("c", 1.0)]));
        let r = alloc_json(
            6000.0,
            json!([{"id": "w", "kind": "waermepumpe", "maxW": 5000, "needW": 1000}, {"id": "b", "kind": "ladepunkt", "maxW": 4000, "needW": 1000, "atCap": 1},
                   {"id": "c", "kind": "speicher", "maxW": 4000, "needW": 1000, "atCap": true}]),
            json!({"demand": 1}),
        );
        assert_eq!(r, pairs(&[("w", 1000.0), ("b", 1000.0), ("c", 4000.0)]), "atCap nur genau true, demand wahrheitswertig");
        let r = alloc_json(
            6000.0,
            json!([{"id": "w", "kind": "waermepumpe", "maxW": 5000, "needW": "x"}, {"id": "b", "kind": "ladepunkt", "maxW": 4000, "needW": "500"},
                   {"id": "c", "kind": "speicher", "maxW": 4000, "needW": -50}]),
            json!({"demand": true}),
        );
        assert_eq!(r, pairs(&[("w", 5000.0), ("b", 1000.0), ("c", 0.0)]));
    }

    /// Node-Werte (probe 21.11.): Gleitkomma-Reihenfolge der anteiligen Aufteilung.
    #[test]
    fn aufteilung_anteilig_bitgleich() {
        let r = alloc_json(
            9000.0,
            json!([{"id": "x", "kind": "speicher", "maxW": 3000.9}, {"id": "y", "kind": "klima", "maxW": 3000.2},
                   {"id": "z", "kind": "heizstab", "maxW": 3000.5}, {"id": "w", "kind": "waermepumpe", "maxW": 1000}]),
            json!({"mode": "proportional"}),
        );
        assert_eq!(r, pairs(&[("x", 2700.0), ("y", 2699.0), ("z", 2700.0), ("w", 899.0)]));
        let r = alloc_json(
            7001.0,
            json!([{"id": "w", "kind": "waermepumpe", "maxW": 5000, "needW": 1234}, {"id": "b", "kind": "ladepunkt", "maxW": 4000, "needW": 999, "atCap": true},
                   {"id": "c", "kind": "speicher", "maxW": 4000, "needW": 3001}]),
            json!({"demand": true, "mode": "proportional"}),
        );
        assert_eq!(r, pairs(&[("w", 1234.0), ("b", 2766.0), ("c", 3001.0)]));
        let r = alloc_json(
            10000.0,
            json!([{"id": "wp", "kind": "waermepumpe", "maxW": 5500, "needW": 2000}, {"id": "wb", "kind": "ladepunkt", "maxW": 11000, "needW": 6000, "atCap": true},
                   {"id": "bat", "kind": "speicher", "maxW": 10000, "needW": 1000, "atCap": true}]),
            json!({"mode": "proportional", "demand": true}),
        );
        assert_eq!(r, pairs(&[("wp", 2000.0), ("wb", 6357.0), ("bat", 1642.0)]));
    }

    /// Node `test/paragraph14a-rules.test.js`, alle Aufteilungs-Tests mit festen Werten (Soll aus den `deepEqual` dort).
    /// Keiner davon steckt in den Vektoren: die Auswahl nach Hash traf beim Regeltest nur die Zufallsschleife.
    /// Ergebnis in JS-Schlüsselfolge (hier Listenfolge).
    #[test]
    fn node_regeltests_aufteilung() {
        use SteuveKind::{Ladepunkt, Speicher, Waermepumpe};
        let d = AllocateOptions::default();
        let prop = AllocateOptions { mode: AllocationMode::Proportional, ..AllocateOptions::default() };
        let demand = AllocateOptions { demand: true, ..AllocateOptions::default() };
        let both = AllocateOptions { mode: AllocationMode::Proportional, demand: true, ..AllocateOptions::default() };
        // „Aufteilung nach Vorrang: Wärmepumpe, dann Wallbox, Speicher zuletzt“
        let c = [
            cons("bat", Speicher, 10000.0, None, false),
            cons("wb", Ladepunkt, 11000.0, None, false),
            cons("wp", Waermepumpe, 3000.0, None, false),
        ];
        assert_eq!(allocate_budget(7560.0, &c, &d), pairs(&[("bat", 0.0), ("wb", 4560.0), ("wp", 3000.0)]));
        let eigen = AllocateOptions { priority: vec![Speicher, Ladepunkt, Waermepumpe], ..AllocateOptions::default() };
        assert_eq!(allocate_budget(7560.0, &c, &eigen), pairs(&[("bat", 7560.0), ("wb", 0.0), ("wp", 0.0)]));
        // „Aufteilung anteilig nach Höchstleistung“
        let c = [cons("bat", Speicher, 10000.0, None, false), cons("wb", Ladepunkt, 11000.0, None, false)];
        assert_eq!(allocate_budget(4200.0, &c, &prop), pairs(&[("bat", 2000.0), ("wb", 2200.0)]));
        // „Budget reicht für alle: jedes Gerät bis zur Höchstleistung“
        assert_eq!(allocate_budget(30000.0, &[cons("wb", Ladepunkt, 11000.0, None, false)], &d), pairs(&[("wb", 11000.0)]));
        // „nach Bedarf: Wärmepumpe mit 1,5 kW Last hält nicht 5,5 kW fest — die Wallbox bekommt den Rest“
        let c = [cons("wp", Waermepumpe, 5500.0, Some(2050.0), false), cons("wb", Ladepunkt, 11000.0, Some(6900.0), true)];
        assert_eq!(allocate_budget(7560.0, &c, &demand), pairs(&[("wp", 2050.0), ("wb", 5510.0)]));
        // „nach Bedarf: bei Knappheit entscheidet der Vorrang über den Bedarf“
        let c = [cons("wb", Ladepunkt, 11000.0, Some(6000.0), false), cons("wp", Waermepumpe, 5500.0, Some(2000.0), false)];
        assert_eq!(allocate_budget(3000.0, &c, &demand), pairs(&[("wb", 1000.0), ("wp", 2000.0)]));
        let ev = AllocateOptions { demand: true, priority: vec![Ladepunkt, Waermepumpe], ..AllocateOptions::default() };
        assert_eq!(allocate_budget(3000.0, &c, &ev), pairs(&[("wb", 3000.0), ("wp", 0.0)]));
        // „nach Bedarf: der Rest geht zuerst an Geräte, die an ihrer Grenze laufen, dann nach Vorrang …“
        let c = [
            cons("wp", Waermepumpe, 5500.0, Some(2000.0), false),
            cons("wb", Ladepunkt, 11000.0, Some(4000.0), true),
            cons("bat", Speicher, 10000.0, Some(1000.0), false),
        ];
        assert_eq!(allocate_budget(10000.0, &c, &demand), pairs(&[("wp", 2000.0), ("wb", 7000.0), ("bat", 1000.0)]));
        assert_eq!(allocate_budget(20000.0, &c, &demand), pairs(&[("wp", 5500.0), ("wb", 11000.0), ("bat", 3500.0)]));
        // „nach Bedarf: ohne Bedarfswert zählt die Höchstleistung (wie bisher)“
        let c = [cons("wp", Waermepumpe, 5500.0, None, false), cons("wb", Ladepunkt, 11000.0, Some(3000.0), false)];
        assert_eq!(allocate_budget(7560.0, &c, &demand), pairs(&[("wp", 5500.0), ("wb", 2060.0)]));
        // „nach Bedarf anteilig: knapp nach Bedarf, sonst der Rest nach freiem Spielraum“
        let c = [cons("wp", Waermepumpe, 5500.0, Some(2000.0), false), cons("wb", Ladepunkt, 11000.0, Some(6000.0), false)];
        assert_eq!(allocate_budget(4000.0, &c, &both), pairs(&[("wp", 1000.0), ("wb", 3000.0)]));
        assert_eq!(allocate_budget(10000.0, &c, &both), pairs(&[("wp", 2823.0), ("wb", 7176.0)]));
    }

    /// Node `test/paragraph14a-rules.test.js` „Aufteilung: die Summe liegt in keiner Betriebsart über dem Budget“:
    /// 500 Zufallsfälle × 4 Betriebsarten mit demselben Zufallsgenerator (Doubles wie in JS), die Vektoren enthalten
    /// davon nur eine Auswahl.
    #[test]
    fn aufteilung_summe_nie_ueber_budget() {
        let mut seed = 7.0f64;
        let mut rnd = || {
            seed = (seed * 1_103_515_245.0 + 12345.0) % 2_147_483_648.0;
            seed / 2_147_483_648.0
        };
        let kinds = [SteuveKind::Waermepumpe, SteuveKind::Klima, SteuveKind::Ladepunkt, SteuveKind::Speicher];
        for _ in 0..500 {
            let n = 1 + (rnd() * 5.0).floor() as usize;
            let consumers: Vec<Consumer> = (0..n)
                .map(|k| {
                    let max_w = 1000.0 + (rnd() * 12000.0).floor();
                    let need_w = if rnd() < 0.2 { None } else { Some((rnd() * max_w).floor()) };
                    Consumer { id: format!("d{k}"), kind: Some(kinds[k % 4]), max_w, need_w, at_cap: rnd() < 0.5 }
                })
                .collect();
            let budget = (rnd() * 30000.0).floor();
            for (mode, demand) in [
                (AllocationMode::Priority, false),
                (AllocationMode::Proportional, false),
                (AllocationMode::Priority, true),
                (AllocationMode::Proportional, true),
            ] {
                let out = allocate_budget(budget, &consumers, &AllocateOptions { mode, demand, ..AllocateOptions::default() });
                let sum = out.iter().fold(0.0, |a, (_, w)| a + w);
                assert!(sum <= budget, "Summe {sum} > Budget {budget} ({mode:?}, {demand})");
                for c in &consumers {
                    let w = out.iter().find(|(k, _)| *k == c.id).map(|(_, w)| *w).expect("jedes Gerät im Ergebnis");
                    assert!(w >= 0.0 && w <= c.max_w, "{} außerhalb 0…maxW", c.id);
                }
            }
        }
    }

    /// Nach Bedarf: bei Gleichstand der Fallgruppe bleibt die Listenfolge (stabile Sortierung), und `at_cap` bekommt
    /// den Rest vor den übrigen.
    #[test]
    fn aufteilung_stabil_und_at_cap_zuerst() {
        use SteuveKind::{Ladepunkt, Speicher, Waermepumpe};
        let l = [cons("b1", Speicher, 3000.0, None, false), cons("b2", Speicher, 3000.0, None, false)];
        assert_eq!(allocate_budget(4000.0, &l, &AllocateOptions::default()), pairs(&[("b1", 3000.0), ("b2", 1000.0)]));
        let l = [cons("wp", Waermepumpe, 5000.0, Some(1000.0), false), cons("wb", Ladepunkt, 5000.0, Some(1000.0), true)];
        let o = AllocateOptions { demand: true, ..AllocateOptions::default() };
        assert_eq!(allocate_budget(4000.0, &l, &o), pairs(&[("wp", 1000.0), ("wb", 3000.0)]), "Rest an at_cap, nicht nach Vorrang");
        // Bedarf genau Höchstleistung / darüber: nie über maxW.
        let l = [cons("wp", Waermepumpe, 5000.0, Some(7000.0), false), cons("wb", Ladepunkt, 5000.0, Some(5000.0), false)];
        assert_eq!(allocate_budget(9999.0, &l, &o), pairs(&[("wp", 5000.0), ("wb", 4999.0)]));
        // Budget genau = Summe: jeder bis maxW (abgerundet), auch nach Bedarf.
        let l = [cons("wp", Waermepumpe, 5000.4, Some(10.0), false), cons("wb", Ladepunkt, 4999.6, Some(10.0), false)];
        assert_eq!(allocate_budget(10000.0, &l, &o), pairs(&[("wp", 5000.0), ("wb", 4999.0)]));
    }

    /// Node-Werte (probe 21.11., `resolveParagraph14aConfig`).
    #[test]
    fn konfiguration_wie_node() {
        let c = resolve_config(Some(&json!({"paragraph14a": {
            "autoDevices": false, "allocation": "proportional", "demandFirst": 0, "priorityPreset": "storage_first",
            "usePvSurplus": null, "batteryAssist": false,
            "relay": {"enabled": true, "topic": "  dvhub/relay  ", "activeWhen": "low"},
            "devices": [null, {"id": 0, "kind": "klima", "powerW": "4200.5"},
                        {"id": 7, "name": "x".repeat(70), "kind": "speicher", "powerW": 5000.4, "control": "direct"},
                        {"kind": "Klima", "powerW": 5000}, {"id": "", "name": 0, "kind": "ladepunkt", "powerW": 1e-9}]
        }})));
        assert!(!c.auto_devices && c.demand_first && c.use_pv_surplus && !c.battery_assist);
        assert_eq!(
            (c.allocation, c.priority_preset, c.priority),
            (AllocationMode::Proportional, PriorityPreset::StorageFirst, PriorityPreset::StorageFirst.order())
        );
        assert_eq!(c.relay, RelayConfig { enabled: true, topic: "dvhub/relay".into(), active_when: RelayLevel::Low });
        let d: Vec<_> = c.devices.iter().map(|d| (d.id.as_str(), d.name.len(), d.kind, d.power_w, d.control)).collect();
        assert_eq!(
            d,
            [
                ("manual-1", 0, SteuveKind::Klima, 4201.0, Control::Ems),
                ("7", 60, SteuveKind::Speicher, 5000.0, Control::Direct),
                ("manual-3", 0, SteuveKind::Ladepunkt, 0.0, Control::Ems),
            ]
        );
        let def = resolve_config(None);
        assert_eq!(def, resolve_config(Some(&json!(null))));
        assert_eq!(def, resolve_config(Some(&json!({"paragraph14a": "x"}))));
        assert_eq!(def, resolve_config(Some(&json!({"paragraph14a": {"devices": {"a": 1}, "priorityPreset": "xyz"}}))));
        assert!(def.auto_devices && def.demand_first && def.devices.is_empty() && def.priority == DEFAULT_PRIORITY);
        let relay = |r: Value| resolve_config(Some(&json!({"paragraph14a": {"relay": r}}))).relay;
        assert!(!relay(json!({"enabled": true, "topic": "   "})).enabled, "leeres Thema");
        assert_eq!(
            relay(json!({"enabled": 1, "topic": "t"})),
            RelayConfig { enabled: false, topic: "t".into(), active_when: RelayLevel::High }
        );
        assert_eq!(relay(json!({"enabled": true, "topic": 5})).topic, "");
        let preset = |p: Value| resolve_config(Some(&json!({"paragraph14a": {"priorityPreset": p}})));
        assert_eq!(preset(json!("ev_first")).priority, PriorityPreset::EvFirst.order());
        // A8 (Node 84694cce, test/preset-tabellen-eigene-schluessel.test.js): nur Texte, nur eigene Schlüssel.
        assert_eq!(preset(json!(["ev_first"])).priority, DEFAULT_PRIORITY, "kein String(x) mehr");
        assert_eq!(preset(json!("constructor")).priority_preset, PriorityPreset::HeatFirst);
        assert_eq!(preset(json!("__proto__")).priority, DEFAULT_PRIORITY);
        // Name: höchstens 60 UTF-16-Einheiten; ein halbiertes Ersatzpaar fällt weg (Node behielte \ud83d).
        let emoji = resolve_config(Some(
            &json!({"paragraph14a": {"devices": [{"kind": "klima", "powerW": 5000, "name": format!("{}😀", "a".repeat(59))}]}}),
        ));
        assert_eq!(emoji.devices[0].name, "a".repeat(59));
        assert_eq!(emoji.devices[0].device(), Device::new("manual-1", SteuveKind::Klima, 5000.0, Control::Ems));
    }

    /// Node-Werte (probe 21.11., `parseRelayPayload`): Wörter, Zahlen wie `Number()`, Venus-JSON, Kleinschreibung.
    #[test]
    fn relais_nutzlast_wie_node() {
        let cases: &[(&str, Option<&str>)] = &[
            (" 1 ", Some("high")),
            ("2", Some("high")),
            ("-1", Some("high")),
            ("0.0", Some("low")),
            ("-0", Some("low")),
            ("0x10", Some("high")),
            ("Infinity", None),
            ("1e400", None),
            ("NaN", None),
            ("", None),
            ("   ", None),
            ("TRUE", Some("high")),
            ("Yes", Some("high")),
            ("No", Some("low")),
            ("CLOSED", Some("high")),
            ("Open", Some("low")),
            ("HIGH", Some("high")),
            ("lOw", Some("low")),
            ("tRuE", Some("high")),
            ("FALSE", Some("low")),
            ("NULL", None),
            ("{\"value\": \"1\"}", Some("high")),
            ("{\"value\": \" 0 \"}", Some("low")),
            ("{\"value\": \" \"}", None),
            ("{\"value\": false}", Some("low")),
            ("{\"value\": null}", None),
            ("{\"value\": 0}", Some("low")),
            ("{\"Value\": true}", Some("high")),
            ("{\"VALUE\": 1}", None),
            ("{\"VALUE\": TRUE}", Some("high")),
            ("{\"Value\": \"1\"}", None),
            ("[1]", None),
            ("\"1\"", None),
            ("null", None),
            ("{\"value\": 1e400}", None),
            ("{\"value\": \"0x1\"}", Some("high")),
            ("{\"value\": \"abc\"}", None),
            ("{}", None),
            ("{\"v\": 1}", None),
            ("true ", Some("high")),
            (" on\n", Some("high")),
            ("\u{a0}1\u{a0}", Some("high")),
            ("1_0", None),
            (".5", Some("high")),
            ("5.", Some("high")),
            ("+1", Some("high")),
            ("01", Some("high")),
            ("00", Some("low")),
            ("1 2", None),
            ("{\"value\":true,\"value\":0}", Some("low")),
            ("{\"value\": {\"value\": 1}}", None),
            ("{\"value\": -0}", Some("low")),
            ("{\"value\": \"-0\"}", Some("low")),
            ("{\"value\": \"Infinity\"}", None),
            ("{\"value\":\"1e400\"}", None),
            ("{\"value\": [1]}", None),
            ("{\"value\": \"\", \"x\": 1}", None),
        ];
        for (p, want) in cases {
            assert_eq!(relay(p), *want, "Nutzlast {p:?}");
        }
        let t = |v: Value| relay(&relay_payload_text(Some(&v)));
        assert_eq!(
            (t(json!(1)), t(json!(0)), t(json!(true)), t(json!(false)), t(json!(null))),
            (Some("high"), Some("low"), Some("high"), Some("low"), None)
        );
        assert_eq!(relay(&relay_payload_text(None)), None);
    }

    /// Bewusste Abweichung (siehe ABWEICHUNGEN): `JSON.parse` liest Zahlen außerhalb des Double-Bereichs als
    /// ±Infinity und kennt keine Tiefengrenze; serde_json (auch `dvhub_config::load::parse_json_text`) lehnt beides ab.
    /// Node (probe 21.11.) gibt in allen vier Fällen `high`; Rust in den ersten drei „unbekannt“. Sobald ein
    /// JS-genaues JSON-Lesen da ist, muss dieser Test rot werden und angepasst werden.
    #[test]
    fn relais_json_grenzen_bewusst_anders() {
        assert_eq!(relay("{\"value\": 1, \"x\": 1e400}"), None, "Node: high");
        assert_eq!(relay("{\"value\": true, \"x\": -1e400}"), None, "Node: high");
        let tief = |n: usize| format!("{{\"value\":1,\"x\":{}{}}}", "[".repeat(n), "]".repeat(n));
        assert_eq!(relay(&tief(200)), None, "Node: high (serde_json-Tiefengrenze 128)");
        assert_eq!(relay(&tief(100)), Some("high"), "innerhalb der Grenze wie Node");
        // Nur der Wert selbst außerhalb des Bereichs: gleich wie Node (beide unbekannt).
        assert_eq!(relay("{\"value\": 1e400}"), None);
    }
}
