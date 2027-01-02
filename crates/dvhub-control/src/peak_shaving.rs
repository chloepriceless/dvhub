//! Peak Shaving: Netzbezug begrenzen (GitHub #28) – reiner Kern.
//!
//! Port der reinen Exporte von Node `services/peak-shaving/index.js` @ `feat/vcl-tor` 8c0f34ea, dazu aus
//! `beta-features.js` der Update-Kanal (`updateChannelOf`, `betaGateOpen(cfg, 'peakShaving')`) und aus `tz-fast.js`
//! die Ortszeit (nur Europe/Berlin, ABWEICHUNGEN P5-3). Der Dienst `createPeakShaving` (Zeitgeber, Datenbank) und die
//! Verdrahtung in `schedule-eval.js` gehören nicht hierher.
//!
//! Gewerbekunden mit Leistungsmessung (RLM) zahlen einen Leistungspreis auf die höchste Viertelstunden-Bezugsleistung
//! im Jahr. Zwei Hebel, beide nur bei Victron:
//!
//! 1. [`clamp_grid_setpoint`] – Deckel auf einen **positiven** Netz-Sollwert (Bezug am Zähler) auf das Ziel
//!    Grenze − Abstand. Braucht der Deckel den Akku, muss der Ladestand frisch und über dem Boden sein; sonst nur bis
//!    zur Netto-Last ([`ClampMode::NetLoad`], kein Entladen) bzw. gar nicht ([`ClampMode::Held`]). Nie nach oben, nie
//!    unter 0 (Kern [`crate::import_limit::cap_positive_setpoint`]).
//! 2. [`discharge_step`] – ein Takt der Entlade-Freigabe: steht die Akku-Entladung auf 0 (Victron 2704) und liegt der
//!    Bezug [`DISCHARGE_ENTER_TICKS`] Takte über der Grenze, wird die Sperre um den Überschuss angehoben; nach
//!    [`DISCHARGE_RELEASE_TICKS`] Takten mit Bedarf unter Ziel − Hysterese zurück zur Sperre. Liefert nur die Absicht
//!    ([`DischargeAction`]); geschrieben wird über das Tor.
//!
//! Lagebild ([`peak_shaving_telemetry`]) und bekannte Entladegrenze ([`known_max_discharge_w`]) lesen den
//! Laufzeitzustand über Sichten ([`TelemetryInputs::from_json`], [`MaxDischargeView::from_json`]); die Uhr kommt immer
//! als `now_ms`. Zahlen folgen JS (`Number(v)`, `Math.round`, `Math.max/min` mit NaN und ±0), die Rechenreihenfolge
//! ist die von Node.
//!
//! Not-Halt (`paused`): keine Freigabe, kein Anheben; eine stehende eigene Freigabe wird zurückgenommen (Rückkehr zur
//! Sperre = DVhubs eigene Vorgabe zurück, „als ob die Kiste aus ist“). Die Grenze des Hausanschlusses (Victron 2714
//! ohne Abstand) ist Sache des Netzanschluss-Wächters; der Abstand hier ist die Peak-Shaving-Einstellung.

pub mod billing;
pub mod budget;
pub mod builtin;

use crate::grid_connection::{LeverKind, resolve_battery_lever};
use crate::import_limit::{cap_positive_setpoint, finite_value};
use crate::js::{max, min, or_zero};
use crate::tz::{JS_TIME_MAX, berlin_offset_ms, civil_from_days, days_from_civil, iso_string};
use dvhub_config::js::{js_key_order, nullish, number_to_string, prop, string_to_number, to_js_string, to_number, trim, truthy};
use dvhub_types::js::math_round;
use serde_json::Value;

// --- Einstellungen -------------------------------------------------------------------------------------------------------

/// Vorgaben der Einstellungen `peakShaving.*` (Node `PEAK_SHAVING_DEFAULTS`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeakShavingDefaults {
    pub enabled: bool,
    pub grid_import_limit_w: Option<f64>,
    pub margin_w: f64,
    pub release_hysteresis_w: f64,
    pub min_soc_pct: Option<f64>,
    /// Abrechnung nach 15-min-Mittelwert (Viertelstunden-Budget, P1); aus = Deckel auf den Augenblickswert.
    pub billing_15min: bool,
    /// Grenze an die erreichte Jahres-/Monatsspitze anpassen (P3).
    pub adapt_to_reached_peak: bool,
}

pub const PEAK_SHAVING_DEFAULTS: PeakShavingDefaults = PeakShavingDefaults {
    enabled: false,
    grid_import_limit_w: None,
    margin_w: 300.0,
    release_hysteresis_w: 500.0,
    min_soc_pct: None,
    billing_15min: true,
    adapt_to_reached_peak: false,
};

/// Unter 1 kW ist eine Bezugsgrenze kein Gewerbe-Leistungspreis, sondern ein Tippfehler (kW statt W) – dann regelt
/// DVhub gar nicht.
pub const MIN_LIMIT_W: f64 = 1000.0;
const MAX_LIMIT_W: f64 = 10_000_000.0;

/// Update-Kanal, in dem Beta-Funktionen wirken (Node `beta-features.js` `DEV_CHANNEL`).
pub const DEV_CHANNEL: &str = "dev";

/// Update-Kanal der Anlage (Node `updateChannelOf`): `updateChannel` als nicht-leere Zeichenkette (getrimmt), sonst
/// `stable` – eine Box ohne ausdrückliche Entscheidung ist eine Produktivanlage.
pub fn update_channel_of(cfg: Option<&Value>) -> String {
    match prop(cfg, "updateChannel") {
        Some(Value::String(s)) if !trim(s).is_empty() => trim(s).to_string(),
        _ => "stable".to_string(),
    }
}

/// Node `betaGateOpen(cfg, 'peakShaving')`: Peak Shaving ist ein Laufzeit-Beta-Feature (`gate: 'runtime'`) und wirkt
/// nur im Bleeding-Edge-Kanal.
pub fn peak_shaving_gate_open(cfg: Option<&Value>) -> bool {
    update_channel_of(cfg) == DEV_CHANNEL
}

/// Warum Peak Shaving nicht regelt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InactiveReason {
    /// Schalter aus.
    Disabled,
    /// Schalter an, aber nicht im Bleeding-Edge-Kanal.
    BetaGateClosed,
    /// Keine gültige Grenze (1 000 W … 10 MW).
    LimitMissing,
    /// Kein steuerbarer Akku und keine eingebaute Funktion: nur Anzeige.
    ManufacturerUnsupported,
    /// Eingebaute Peak-Shaving-Funktion im Profil, aber der Schalter `peakShaving.builtin.enabled` ist aus.
    BuiltinDisabled,
}

impl InactiveReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::BetaGateClosed => "beta_gate_closed",
            Self::LimitMissing => "limit_missing",
            Self::ManufacturerUnsupported => "manufacturer_unsupported",
            Self::BuiltinDisabled => "builtin_disabled",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        [Self::Disabled, Self::BetaGateClosed, Self::LimitMissing, Self::ManufacturerUnsupported, Self::BuiltinDisabled]
            .into_iter()
            .find(|r| r.as_str() == s)
    }

    /// Statustext (Node `STATUS_TEXT`).
    pub fn status_text(self) -> &'static str {
        match self {
            Self::Disabled => "Peak Shaving ist aus.",
            Self::BetaGateClosed => "Peak Shaving ist eine Beta-Funktion und wirkt nur im Bleeding-Edge-Kanal.",
            Self::LimitMissing => "Keine gültige Bezugsgrenze eingetragen (mindestens 1000 W) — DVhub regelt nicht.",
            Self::ManufacturerUnsupported => {
                "Peak Shaving braucht einen steuerbaren Akku: Victron, ein Profil mit schreibbarem Netz-Sollwert oder \
                 Entladegrenze (z. B. Sungrow, MQTT-Bridge) oder eine eingebaute Peak-Shaving-Funktion des \
                 Wechselrichters. Bei diesem Hersteller zeigt DVhub die Spitzen nur an."
            }
            Self::BuiltinDisabled => {
                "Der Wechselrichter hat eine eingebaute Peak-Shaving-Funktion (im Profil hinterlegt, ungetestet). DVhub \
                 nutzt sie erst, wenn „Eingebaute Peak-Shaving-Funktion nutzen“ eingeschaltet ist — bis dahin nur Anzeige."
            }
        }
    }
}

/// Hebel, mit dem Peak Shaving den Bezug kappt (P5) – nach dem, was das Profil kann, nicht nach dem Herstellernamen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lever {
    /// Sollwert-Deckel + Entlade-Freigabe im Steuerpfad.
    Victron,
    /// Netz-Sollwert und/oder Entladegrenze schreibbar → Akku-Hilfe des Netzanschluss-Wächters (Quelle `peak-shaving`).
    Native,
    /// Eingebaute Peak-Shaving-Funktion des Wechselrichters (Profilblock `peakShavingBuiltin`, ungetestet).
    Builtin,
    /// Wie [`Lever::Builtin`], aber der Schalter ist aus.
    BuiltinOff,
    /// Nichts davon → nur Anzeige.
    None,
}

impl Lever {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Victron => "victron",
            Self::Native => "native",
            Self::Builtin => "builtin",
            Self::BuiltinOff => "builtin_off",
            Self::None => "none",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        [Self::Victron, Self::Native, Self::Builtin, Self::BuiltinOff, Self::None].into_iter().find(|r| r.as_str() == s)
    }
}

/// Text des Hebels bei eingebauter Funktion.
pub const BUILTIN_LEVER_TEXT: &str = "eingebaute Peak-Shaving-Funktion des Wechselrichters (ungetestet)";

/// Profilblock `peakShavingBuiltin` (P5): mindestens ein Schreibpunkt `limit` oder `mode` mit ganzzahliger Adresse
/// 0…65535. Node `builtinSpecValid(spec)`.
pub fn builtin_spec_valid(spec: Option<&Value>) -> bool {
    let Some(Value::Object(_)) = spec else { return false };
    let ok = |p: Option<&Value>| {
        matches!(p, Some(Value::Object(_))) && {
            let a = to_number(prop(p, "address"));
            a.is_finite() && a.fract() == 0.0 && (0.0..=65535.0).contains(&a)
        }
    };
    ok(prop(spec, "limit")) || ok(prop(spec, "mode"))
}

/// Wirksame Einstellungen (Node-Ergebnis von `resolvePeakShaving`). `enabled` = Schalter UND Beta-Gate, `active` =
/// DVhub regelt wirklich (zusätzlich Grenze gültig und ein Hebel: Victron, nativ oder eingebaut).
#[derive(Debug, Clone, PartialEq)]
pub struct PeakShaving {
    pub enabled: bool,
    pub configured: bool,
    pub supported: bool,
    pub active: bool,
    pub manufacturer: String,
    pub lever: Lever,
    pub lever_text: String,
    /// Profil hat einen gültigen Block `peakShavingBuiltin`.
    pub builtin_available: bool,
    /// gerundete Grenze (W), `None` = nicht gültig eingetragen.
    pub limit_w: Option<f64>,
    /// Abstand (W), höchstens die halbe Grenze, nie negativ.
    pub margin_w: f64,
    /// Regelziel Grenze − Abstand, `None` ohne Grenze.
    pub target_w: Option<f64>,
    pub release_hysteresis_w: f64,
    /// eigener Mindest-Ladestand (0–100 %), `None` = nur der harte Boden.
    pub min_soc_pct: Option<f64>,
    /// `billing15min !== false`
    pub billing_15min: bool,
    /// `adaptToReachedPeak === true`
    pub adapt_to_reached_peak: bool,
    /// `None` = aktiv.
    pub reason: Option<InactiveReason>,
    /// Herstellerabhängiger Boden (Sungrow: Geräte-Minimum + Puffer), setzt erst der Dienst (`withDeviceFloor`);
    /// `resolve_peak_shaving` lässt ihn leer. Node `resolved.extraFloorPct`.
    pub extra_floor_pct: Option<f64>,
}

/// Wirksame Einstellungen aus der effektiven Config (JSON). Node `resolvePeakShaving(cfg)`.
pub fn resolve_peak_shaving(cfg: Option<&Value>) -> PeakShaving {
    // `cfg?.peakShaving || {}`
    let c = prop(cfg, "peakShaving").filter(|v| truthy(Some(v)));
    let get = |k: &str| prop(c, k);
    let flag_on = get("enabled") == Some(&Value::Bool(true));
    let gate_open = peak_shaving_gate_open(cfg);
    let enabled = flag_on && gate_open;
    let raw_limit = to_number(get("gridImportLimitW"));
    let configured = finite_value(get("gridImportLimitW")).is_some() && (MIN_LIMIT_W..=MAX_LIMIT_W).contains(&raw_limit);
    let limit_w = configured.then(|| math_round(raw_limit));
    // `String(cfg?.manufacturer || 'victron')`
    let manufacturer = match prop(cfg, "manufacturer") {
        m if truthy(m) => to_js_string(m),
        _ => "victron".to_string(),
    };
    let battery_lever = resolve_battery_lever(cfg);
    let builtin_available = builtin_spec_valid(prop(cfg, "peakShavingBuiltin"));
    let lever = match battery_lever.kind {
        LeverKind::Victron => Lever::Victron,
        LeverKind::Native => Lever::Native,
        LeverKind::None if builtin_available => {
            if prop(get("builtin"), "enabled") == Some(&Value::Bool(true)) {
                Lever::Builtin
            } else {
                Lever::BuiltinOff
            }
        }
        LeverKind::None => Lever::None,
    };
    let supported = matches!(lever, Lever::Victron | Lever::Native | Lever::Builtin);
    let margin_raw = finite_value(get("marginW")).unwrap_or(PEAK_SHAVING_DEFAULTS.margin_w);
    let margin_w = match limit_w {
        None => max(0.0, math_round(margin_raw)),
        Some(l) => min(math_round(l / 2.0), max(0.0, math_round(margin_raw))),
    };
    let hyst_raw = finite_value(get("releaseHysteresisW")).unwrap_or(PEAK_SHAVING_DEFAULTS.release_hysteresis_w);
    let release_hysteresis_w = max(0.0, math_round(hyst_raw));
    let min_soc_pct = finite_value(get("minSocPct")).filter(|p| *p >= 0.0 && *p <= 100.0);
    // Ab Werk an; nur ein ausdrückliches `false` schaltet auf den Augenblickswert.
    let billing_15min = get("billing15min") != Some(&Value::Bool(false));
    let adapt_to_reached_peak = get("adaptToReachedPeak") == Some(&Value::Bool(true));
    let reason = if !flag_on {
        Some(InactiveReason::Disabled)
    } else if !gate_open {
        Some(InactiveReason::BetaGateClosed)
    } else if !configured {
        Some(InactiveReason::LimitMissing)
    } else if !supported {
        Some(if lever == Lever::BuiltinOff { InactiveReason::BuiltinDisabled } else { InactiveReason::ManufacturerUnsupported })
    } else {
        None
    };
    PeakShaving {
        enabled,
        configured,
        supported,
        active: reason.is_none(),
        manufacturer,
        lever,
        lever_text: if matches!(lever, Lever::Builtin | Lever::BuiltinOff) { BUILTIN_LEVER_TEXT.to_string() } else { battery_lever.text },
        builtin_available,
        limit_w,
        margin_w,
        target_w: limit_w.map(|l| l - margin_w),
        release_hysteresis_w,
        min_soc_pct,
        billing_15min,
        adapt_to_reached_peak,
        reason,
        extra_floor_pct: None,
    }
}

fn js_num_text(x: Option<f64>) -> String {
    x.map_or_else(|| "null".to_string(), number_to_string)
}

/// Kurzer deutscher Statustext. Node `peakShavingStatusText(resolved)`; `None` = nichts aufgelöst (wie „aus“).
pub fn peak_shaving_status_text(resolved: Option<&PeakShaving>) -> String {
    let Some(r) = resolved else { return InactiveReason::Disabled.status_text().to_string() };
    if let Some(reason) = r.reason {
        return reason.status_text().to_string();
    }
    format!("Bezugsgrenze {} W aktiv (Regelziel {} W).", js_num_text(r.limit_w), js_num_text(r.target_w))
}

// --- Lagebild ------------------------------------------------------------------------------------------------------------

/// Höchstalter des Zählers für eine Peak-Shaving-Entscheidung (strenger als T-0075).
const METER_MAX_AGE_MS: f64 = 15_000.0;
/// Akku-Leistung fürs Viertelstunden-Budget: höchstens so alt (Abfrage alle 2–5 s).
const BATTERY_POWER_MAX_AGE_MS: f64 = 30_000.0;
/// Vorgabe `victron.telemetryMaxAgeMs`.
const TELEMETRY_MAX_AGE_MS: f64 = 90_000.0;
/// Vorgabe `optimizer.hardFloorSocPct`.
const HARD_FLOOR_SOC_PCT: f64 = 5.0;

/// PV-Punkte, aus denen das Lagebild die PV summiert (nur die eingeschalteten).
pub const PV_FIELDS: [&str; 7] = ["pvPowerW", "acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"];

/// Ein Messwert aus `state.victron` mit Erfolgs-Zeitstempel und Fehlermerker.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Reading {
    /// Wert als Zahl; `None` = fehlt oder ungültig (die Regel steht an der jeweiligen Lesestelle).
    pub value: Option<f64>,
    /// `Number(victron.fieldUpdatedAt[feld] ?? 0)` (ms); ≤ 0 oder NaN = nie erfolgreich gelesen.
    pub updated_at_ms: f64,
    /// `victron.errors[feld]` ist gesetzt (wahr).
    pub error: bool,
    /// A24: monotone Marke des Erzeugers (Node `monoStampOf`), `None` ohne Marke – dann zählt die Wanduhr. Aus JSON nie
    /// gesetzt (Node hält die Marke in einer WeakMap, unsichtbar in JSON).
    pub mono_at_ms: Option<f64>,
}

impl Reading {
    /// Node `fieldAgeMs`: Alter seit dem letzten Erfolg; `None` ohne Zeitstempel. Ein Feld **ohne** Erfolgs-Zeitstempel
    /// gilt als unbekannt, nicht als frisch. Mit monotoner Marke und monotoner Uhr `mono_now_ms` monoton, sonst Wanduhr.
    pub fn age_ms(&self, now_ms: f64, mono_now_ms: Option<f64>) -> Option<f64> {
        if !greater(self.updated_at_ms, 0.0) {
            return None;
        }
        Some(match (self.mono_at_ms, mono_now_ms) {
            (Some(m), Some(c)) => c - m,
            _ => now_ms - self.updated_at_ms,
        })
    }

    fn fresh(&self, now_ms: f64, mono_now_ms: Option<f64>, max_age_ms: f64) -> bool {
        self.age_ms(now_ms, mono_now_ms).is_some_and(|age| age <= max_age_ms) && !self.error
    }
}

/// Eingänge des Lagebilds aus `state.victron`, `state.meter` und der Config – JS-Werte schon in Zahlen umgesetzt.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TelemetryInputs {
    /// `Number(cfg.victron.telemetryMaxAgeMs ?? 90000)`
    pub max_age_ms: f64,
    /// `Number(cfg.optimizer.hardFloorSocPct ?? 5)` (das `|| 0` macht das Lagebild)
    pub hard_floor_soc_pct: f64,
    /// `victron.soc`: Wert, wenn nicht `null`/`''` und endlich.
    pub soc: Reading,
    /// Hauslast: Wert aus `selfConsumptionMeasuredW ?? selfConsumptionW` (nicht `null`/`''`, endlich), Zeitstempel und
    /// Fehler von `selfConsumptionW`.
    pub load: Reading,
    /// `victron.freeze.active === true`
    pub frozen: bool,
    /// `victron.sourceMismatch.active === true`
    pub source_mismatch: bool,
    /// Die **eingeschalteten** PV-Punkte (`cfg.points[f].enabled === true`) in der Reihenfolge von [`PV_FIELDS`]; Wert
    /// wie bei `soc`.
    pub pv: Vec<Reading>,
    /// `meter.ok === true`
    pub meter_ok: bool,
    /// `Number(meter.updatedAt || 0)`
    pub meter_updated_at_ms: f64,
    /// `victron.gridImportW`, wenn nicht `null` und `Number(v)` endlich (`''` zählt als 0).
    pub grid_import_w: Option<f64>,
    /// `Number(victron.batteryDischargeW)` (NaN, wenn es fehlt; das `|| 0` macht das Lagebild)
    pub battery_discharge_w: f64,
    /// `victron.batteryPowerW` (nicht `null`, `Number(v)` endlich; `''` → 0) mit Zeitstempel und Fehler – fürs
    /// Viertelstunden-Budget (`batteryFresh`).
    pub battery_power: Reading,
    /// Monotone Uhr jetzt (Node `clock()`), nur zusammen mit monotonen Marken an den Messwerten wirksam.
    pub mono_now_ms: Option<f64>,
}

/// `v != null && Number.isFinite(Number(v))` – anders als `finite` zählt `''` (→ 0).
fn number_not_null(v: Option<&Value>) -> Option<f64> {
    if nullish(v) { None } else { Some(to_number(v)).filter(|n| n.is_finite()) }
}

/// `Number(x ?? dflt)`
fn number_or(v: Option<&Value>, dflt: f64) -> f64 {
    if nullish(v) { dflt } else { to_number(v) }
}

fn reading(victron: Option<&Value>, field: &str, value: Option<f64>) -> Reading {
    Reading {
        value,
        updated_at_ms: number_or(prop(prop(victron, "fieldUpdatedAt"), field), 0.0),
        error: truthy(prop(prop(victron, "errors"), field)),
        mono_at_ms: None,
    }
}

fn active_flag(victron: Option<&Value>, key: &str) -> bool {
    prop(prop(victron, key), "active") == Some(&Value::Bool(true))
}

impl TelemetryInputs {
    /// Sicht auf `state` (Laufzeitzustand) und `cfg` (effektive Config) wie Node `peakShavingTelemetry` sie liest.
    pub fn from_json(state: Option<&Value>, cfg: Option<&Value>) -> Self {
        // `state?.victron || {}`, `state?.meter || {}`
        let victron = prop(state, "victron").filter(|v| truthy(Some(v)));
        let meter = prop(state, "meter").filter(|v| truthy(Some(v)));
        let field = |f: &str| prop(victron, f);
        let load_raw = match field("selfConsumptionMeasuredW") {
            m if nullish(m) => field("selfConsumptionW"),
            m => m,
        };
        let points = prop(cfg, "points");
        TelemetryInputs {
            max_age_ms: number_or(prop(prop(cfg, "victron"), "telemetryMaxAgeMs"), TELEMETRY_MAX_AGE_MS),
            hard_floor_soc_pct: number_or(prop(prop(cfg, "optimizer"), "hardFloorSocPct"), HARD_FLOOR_SOC_PCT),
            soc: reading(victron, "soc", finite_value(field("soc"))),
            load: reading(victron, "selfConsumptionW", finite_value(load_raw)),
            frozen: active_flag(victron, "freeze"),
            source_mismatch: active_flag(victron, "sourceMismatch"),
            pv: PV_FIELDS
                .iter()
                .filter(|f| prop(prop(points, f), "enabled") == Some(&Value::Bool(true)))
                .map(|f| reading(victron, f, finite_value(field(f))))
                .collect(),
            meter_ok: prop(meter, "ok") == Some(&Value::Bool(true)),
            // Über MQTT zählt der Empfang: Die Abfrage des Zwischenspeichers ist immer frisch, auch wenn der Zähler schweigt.
            meter_updated_at_ms: match (prop(meter, "updatedAt"), to_number(prop(meter, "sourceAt"))) {
                (u, at) if truthy(u) && at > 0.0 => to_number(u).min(at),
                (u, _) if truthy(u) => to_number(u),
                _ => 0.0,
            },
            grid_import_w: number_not_null(field("gridImportW")),
            battery_discharge_w: to_number(field("batteryDischargeW")),
            battery_power: reading(victron, "batteryPowerW", number_not_null(field("batteryPowerW"))),
            mono_now_ms: None,
        }
    }
}

/// Warum der Ladestand den Akku nicht freigibt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocReason {
    /// fehlt, ungültig, veraltet oder mit Fehler gelesen
    SocUnknown,
    TelemetryFrozen,
    SourceMismatch,
    /// am Boden (harter Boden oder eigener Mindest-Ladestand)
    SocFloor,
}

impl SocReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SocUnknown => "soc_unknown",
            Self::TelemetryFrozen => "telemetry_frozen",
            Self::SourceMismatch => "source_mismatch",
            Self::SocFloor => "soc_floor",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        [Self::SocUnknown, Self::TelemetryFrozen, Self::SourceMismatch, Self::SocFloor].into_iter().find(|r| r.as_str() == s)
    }
}

/// Lagebild, auf dem eine Peak-Shaving-Entscheidung beruhen darf (Node-Ergebnis von `peakShavingTelemetry`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Telemetry {
    pub soc_ok: bool,
    pub soc_reason: Option<SocReason>,
    /// Ladestand (%), nur wenn frisch bekannt.
    pub soc: Option<f64>,
    pub floor_pct: f64,
    pub load_known: bool,
    pub load_w: Option<f64>,
    /// frische PV der eingeschalteten Punkte, sonst 0.
    pub pv_w: f64,
    /// Last − PV, nie negativ; nur bei bekannter Last.
    pub net_load_w: Option<f64>,
    /// Zähler ok, jünger als 15 s, Bezugswert gültig.
    pub meter_fresh: bool,
    pub import_w: Option<f64>,
    pub battery_discharge_w: f64,
    /// Akku-Leistung frisch gelesen (≤ 30 s, ohne Fehler, nicht eingefroren, gültiger Wert) – fürs Viertelstunden-Budget:
    /// eine hängengebliebene 0 hieße sonst „entlädt nicht“.
    pub battery_fresh: bool,
}

/// Lagebild (rein lesend). Node `peakShavingTelemetry(state, cfg, resolved, now)`; `resolved` liefert nur den eigenen
/// Mindest-Ladestand.
pub fn peak_shaving_telemetry(inp: &TelemetryInputs, resolved: Option<&PeakShaving>, now_ms: f64) -> Telemetry {
    let fresh = |r: &Reading| r.fresh(now_ms, inp.mono_now_ms, inp.max_age_ms);
    let own_floor = resolved.and_then(|r| r.min_soc_pct).unwrap_or(0.0);
    // extraFloorPct: herstellerabhängiger Boden (Sungrow: Geräte-Minimum + Puffer, als echter SoC).
    let extra_floor = resolved.and_then(|r| r.extra_floor_pct).unwrap_or(0.0);
    let floor_pct = max(max(or_zero(inp.hard_floor_soc_pct), or_zero(own_floor)), or_zero(extra_floor));
    let soc = inp.soc.value.filter(|_| fresh(&inp.soc));
    let soc_reason = match soc {
        None => Some(SocReason::SocUnknown),
        Some(_) if inp.frozen => Some(SocReason::TelemetryFrozen),
        Some(_) if inp.source_mismatch => Some(SocReason::SourceMismatch),
        Some(s) if s <= floor_pct => Some(SocReason::SocFloor),
        Some(_) => None,
    };

    // Für „entlädt der Hauptakku?“ zählt die GEMESSENE Last am Hauptzähler (zweite GX: selfConsumptionMeasuredW).
    let load_known = inp.load.value.is_some() && fresh(&inp.load) && !inp.frozen && !inp.source_mismatch;
    let load_w = inp.load.value.filter(|_| load_known).map(|l| max(0.0, l));
    // PV mindert die Netto-Last nur, wenn ALLE eingeschalteten Punkte frisch sind; summiert wird nur über diese.
    let pv_ok = !inp.pv.is_empty() && inp.pv.iter().all(|r| fresh(r) && r.value.is_some());
    let pv_w = if pv_ok { max(0.0, inp.pv.iter().fold(0.0, |sum, r| sum + r.value.unwrap_or(f64::NAN))) } else { 0.0 };

    let meter_fresh = inp.meter_ok && (now_ms - inp.meter_updated_at_ms) < METER_MAX_AGE_MS && inp.grid_import_w.is_some();
    Telemetry {
        soc_ok: soc_reason.is_none(),
        soc_reason,
        soc,
        floor_pct,
        load_known,
        load_w,
        pv_w,
        net_load_w: load_w.map(|l| max(0.0, l - pv_w)),
        meter_fresh,
        import_w: inp.grid_import_w.filter(|_| meter_fresh).map(|w| max(0.0, w)),
        battery_discharge_w: max(0.0, or_zero(inp.battery_discharge_w)),
        battery_fresh: inp.battery_power.fresh(now_ms, inp.mono_now_ms, BATTERY_POWER_MAX_AGE_MS)
            && !inp.frozen
            && inp.battery_power.value.is_some(),
    }
}

// --- Hebel 1: Deckel auf den Netz-Sollwert -------------------------------------------------------------------------------

/// Wie der Deckel gegriffen hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClampMode {
    /// Ziel erreicht; ein Rest über der Netto-Last kommt aus dem Akku (Ladestand frisch und über dem Boden).
    Target,
    /// Akku nicht nutzbar → nur bis zur Netto-Last: weniger Netzladen, aber kein Entladen.
    NetLoad,
    /// Nichts Sicheres bekannt → Wert bleibt (Normalbetrieb).
    Held,
}

impl ClampMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::NetLoad => "net_load",
            Self::Held => "held",
        }
    }
}

/// Grund, warum der Deckel den Akku nicht nutzt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClampReason {
    Soc(SocReason),
    /// gar kein Lagebild
    TelemetryUnknown,
}

impl ClampReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Soc(r) => r.as_str(),
            Self::TelemetryUnknown => "telemetry_unknown",
        }
    }
}

/// Ergebnis von [`clamp_grid_setpoint`]. Ohne Deckel ist `value` der Eingangswert.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clamp {
    pub value: f64,
    pub clamped: bool,
    pub mode: Option<ClampMode>,
    pub reason: Option<ClampReason>,
}

/// Kern-Deckel ([`cap_positive_setpoint`]) mit Zahlen; `None` als Decke = JS `null` (kein Deckel).
fn cap(value: f64, ceiling_w: Option<f64>) -> Option<f64> {
    cap_positive_setpoint(Some(&Value::from(value)), Some(&ceiling_w.map_or(Value::Null, Value::from)))
}

/// Hebel 1 – Deckel auf einen positiven Netz-Sollwert (Victron: Netzbezug am Zähler). Nie unter 0 (das Ziel ist
/// mindestens die halbe Grenze), nie nach oben. `value` ist `Number(wert)` des Sollwerts. Node `clampGridSetpoint`.
pub fn clamp_grid_setpoint(value: f64, resolved: &PeakShaving, tel: Option<&Telemetry>) -> Clamp {
    let keep = |mode, reason| Clamp { value, clamped: false, mode, reason };
    // `!(v > resolved.targetW)` (NaN: nicht größer); JS: `null` → 0 (nur bei inkonsistenter Eingabe erreichbar)
    if !resolved.active || !value.is_finite() || !greater(value, resolved.target_w.unwrap_or(0.0)) {
        return keep(None, None);
    }
    let soc_reason = tel.and_then(|t| t.soc_reason).map(ClampReason::Soc);
    if tel.is_some_and(|t| t.soc_ok) {
        return Clamp { value: cap(value, resolved.target_w).unwrap_or(value), clamped: true, mode: Some(ClampMode::Target), reason: None };
    }
    if let Some(t) = tel.filter(|t| t.load_known) {
        // `Math.max(targetW, Math.ceil(netLoadW))`; `Math.ceil(null)` = 0
        let ceiling = max(resolved.target_w.unwrap_or(0.0), t.net_load_w.unwrap_or(0.0).ceil());
        return match cap(value, Some(ceiling)) {
            Some(capped) => Clamp { value: capped, clamped: true, mode: Some(ClampMode::NetLoad), reason: soc_reason },
            None => keep(Some(ClampMode::Held), soc_reason),
        };
    }
    keep(Some(ClampMode::Held), Some(soc_reason.unwrap_or(ClampReason::TelemetryUnknown)))
}

// --- Hebel 2: Akku-Sperre (Victron 2704 MaxDischargePower = 0) aufheben ---------------------------------------------------

/// Takte über der Grenze bis zur Freigabe (Entprellung).
pub const DISCHARGE_ENTER_TICKS: u32 = 2;
/// Takte unter Ziel − Hysterese bis zur Rückkehr zur Sperre (~30 s).
pub const DISCHARGE_RELEASE_TICKS: u32 = 6;
const LIFT_STEP_W: f64 = 100.0;
/// Ein Poll-Punkt-Rücklesewert zählt erst, wenn er sicher NACH dem eigenen Write gepollt wurde.
const READBACK_GRACE_MS: f64 = 10_000.0;
const READBACK_TOLERANCE_W: f64 = 50.0;

/// `/Settings/CGwacs/MaxDischargePower` als int32 in W (Venus ≥ 3.50): −1 (unbegrenzt) ist dort eindeutig.
pub const MAX_DISCHARGE_INT32_ADDR: u16 = 2720;
/// Dasselbe als int16 in 10-W-Schritten: −1 rundet auf 0 und liest sich wie eine Sperre.
pub const MAX_DISCHARGE_INT16_ADDR: u16 = 2704;

/// Herkunft der bekannten Entladegrenze.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownFrom {
    /// Poll-Punkt `points.maxDischargeW`
    Readback,
    /// Peak Shavings eigene Rücklesung (`state.ctrl._peakShaving.readback`)
    OwnReadback,
    /// DVhubs eigener letzter Write
    OwnWrite,
}

impl KnownFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Readback => "readback",
            Self::OwnReadback => "own_readback",
            Self::OwnWrite => "own_write",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        [Self::Readback, Self::OwnReadback, Self::OwnWrite].into_iter().find(|r| r.as_str() == s)
    }

    fn is_readback(self) -> bool {
        matches!(self, Self::Readback | Self::OwnReadback)
    }
}

/// Was DVhub über die Entladegrenze sicher weiß (Node-Ergebnis von `knownMaxDischargeW`).
#[derive(Debug, Clone, PartialEq)]
pub struct KnownMaxDischarge {
    /// W; −1 = unbegrenzt, 0 = gesperrt.
    pub value: f64,
    pub from: KnownFrom,
    /// Zeitpunkt (ms, Wanduhr-Stempel des Erzeugers) des Werts.
    pub at: f64,
    /// A24: monotone Zeit des Erzeugers (Poller, Rücklesung, Schreibpfad), `None` ohne Marke. Wer zwei Quellen nach
    /// „neuer als“ ordnet, vergleicht damit (Node `mono`).
    pub mono: Option<f64>,
    /// Nur [`KnownFrom::OwnReadback`]: Taktnummer der Lesung (`None` = Node `null`).
    pub tick: Option<f64>,
    /// [`KnownFrom::Readback`] / [`KnownFrom::OwnReadback`]: die 0 stammt aus 2704 und kann auch −1 (unbegrenzt) heißen.
    pub ambiguous_zero: bool,
    /// Nur [`KnownFrom::OwnWrite`]: Quelle des eigenen Writes.
    pub source: Option<String>,
}

/// DVhubs letzter Write auf die Entladegrenze (`state.schedule.lastWrite.maxDischargeW`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LastWrite {
    /// `Number(value)`; `None` = `null`/fehlt.
    pub value: Option<f64>,
    /// `Number(at)` (NaN, wenn es fehlt).
    pub at: f64,
    /// Quelle (`peak_shaving`, `api_manual_write` …) als Text; `None` = nicht gesetzt.
    pub source: Option<String>,
    /// A24: monotone Marke von `at` (Node `monoStampOf(lw, 'at')`), aus JSON nie gesetzt.
    pub mono_at: Option<f64>,
}

impl LastWrite {
    /// Ein falscher JS-Wert (`null`, fehlt, `0`, `''`) heißt „kein Write“.
    pub fn from_json(v: Option<&Value>) -> Option<Self> {
        if !truthy(v) {
            return None;
        }
        Some(LastWrite {
            value: prop(v, "value").filter(|x| !x.is_null()).map(|x| to_number(Some(x))),
            at: to_number(prop(v, "at")),
            source: match prop(v, "source") {
                Some(Value::String(s)) => Some(s.clone()),
                s if truthy(s) => Some(to_js_string(s)),
                _ => None,
            },
            mono_at: None,
        })
    }

    /// `String(source || '')`
    fn source_text(&self) -> &str {
        self.source.as_deref().unwrap_or("")
    }
}

/// Peak Shavings eigene Rücklesung (`state.ctrl._peakShaving.readback`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OwnReadback {
    /// `Number(value)` (`null` → 0)
    pub value: f64,
    /// `Number(at)`
    pub at: f64,
    /// `tick ?? null` als Zahl
    pub tick: Option<f64>,
    /// letzter Leseversuch gescheitert (`error` wahr) – dann gilt auch der alte Wert nicht mehr
    pub error: bool,
    /// `ambiguousZero === true`
    pub ambiguous_zero: bool,
    /// A24: monotone Marke von `at`, aus JSON nie gesetzt.
    pub mono_at: Option<f64>,
}

/// Eingänge von [`known_max_discharge_w`] aus `state` und Config.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MaxDischargeView {
    /// `Number(cfg.victron.telemetryMaxAgeMs ?? 90000)`
    pub max_age_ms: f64,
    pub own_readback: Option<OwnReadback>,
    /// Poll-Punkt `victron.maxDischargeW`: Wert, wenn nicht `null` und `Number(v)` endlich (`''` → 0).
    pub point: Reading,
    /// `points.maxDischargeW` liest 2720 wirklich als int32 über zwei Register (sonst käme nur das obere Wort an).
    pub point_reads_2720_as_int32: bool,
    /// `cfg.victron.transport === 'mqtt'` (MQTT liefert −1 eindeutig)
    pub transport_mqtt: bool,
    pub last_write: Option<LastWrite>,
    /// Monotone Uhr jetzt (Node `clock()`), nur zusammen mit monotonen Marken wirksam.
    pub mono_now_ms: Option<f64>,
}

impl MaxDischargeView {
    /// Sicht auf `state` und `cfg` wie Node `knownMaxDischargeW` sie liest.
    pub fn from_json(state: Option<&Value>, cfg: Option<&Value>) -> Self {
        let victron = prop(state, "victron").filter(|v| truthy(Some(v)));
        let rb = prop(prop(prop(state, "ctrl"), "_peakShaving"), "readback");
        // `cfg?.points?.maxDischargeW || {}`
        let pt = prop(prop(cfg, "points"), "maxDischargeW").filter(|v| truthy(Some(v)));
        let read_type = match prop(pt, "readType") {
            t if truthy(t) => to_js_string(t),
            _ => String::new(),
        };
        MaxDischargeView {
            max_age_ms: number_or(prop(prop(cfg, "victron"), "telemetryMaxAgeMs"), TELEMETRY_MAX_AGE_MS),
            own_readback: truthy(rb).then(|| OwnReadback {
                value: to_number(prop(rb, "value")),
                at: to_number(prop(rb, "at")),
                tick: match prop(rb, "tick") {
                    t if nullish(t) => None,
                    t => Some(to_number(t)),
                },
                error: truthy(prop(rb, "error")),
                ambiguous_zero: prop(rb, "ambiguousZero") == Some(&Value::Bool(true)),
                mono_at: None,
            }),
            point: reading(victron, "maxDischargeW", number_not_null(prop(victron, "maxDischargeW"))),
            point_reads_2720_as_int32: to_number(prop(pt, "address")) == f64::from(MAX_DISCHARGE_INT32_ADDR)
                && read_type.to_lowercase() == "int32"
                && to_number(prop(pt, "quantity")) >= 2.0,
            transport_mqtt: prop(prop(cfg, "victron"), "transport") == Some(&Value::String("mqtt".into())),
            last_write: LastWrite::from_json(prop(prop(prop(state, "schedule"), "lastWrite"), "maxDischargeW")),
            mono_now_ms: None,
        }
    }
}

/// Was DVhub über die Entladegrenze sicher weiß, in dieser Reihenfolge: 1. Poll-Punkt `points.maxDischargeW`,
/// 2. die eigene Rücklesung (ohne Poll-Punkt bzw. bei mehrdeutiger 0 aus dem Poll-Punkt), 3. der eigene letzte Write.
/// Sonst `None` = unbekannt – dann hebt Peak Shaving keine Sperre auf. Node `knownMaxDischargeW(state, cfg, now)`.
pub fn known_max_discharge_w(view: &MaxDischargeView, now_ms: f64) -> Option<KnownMaxDischarge> {
    let rb_age = |rb: &OwnReadback| match (rb.mono_at, view.mono_now_ms) {
        (Some(m), Some(c)) => c - m,
        _ => now_ms - rb.at,
    };
    let own = view.own_readback.filter(|rb| !rb.error && rb.value.is_finite() && rb.at > 0.0 && rb_age(rb) <= view.max_age_ms).map(|rb| {
        KnownMaxDischarge {
            value: rb.value,
            from: KnownFrom::OwnReadback,
            at: rb.at,
            mono: rb.mono_at,
            tick: rb.tick,
            ambiguous_zero: rb.value == 0.0 && rb.ambiguous_zero,
            source: None,
        }
    });
    if let (Some(value), Some(age)) = (view.point.value, view.point.age_ms(now_ms, view.mono_now_ms))
        && age <= view.max_age_ms
        && !view.point.error
    {
        let ambiguous_zero = value == 0.0 && !view.transport_mqtt && !view.point_reads_2720_as_int32;
        // Eine mehrdeutige 0 aus dem Poll-Punkt weicht einer eindeutigen eigenen Rücklesung (2720 bzw. MQTT).
        if ambiguous_zero && own.as_ref().is_some_and(|o| !o.ambiguous_zero) {
            return own;
        }
        // `at` bleibt der Wanduhr-Stempel des Pollers (superseded vergleicht ihn mit dem Wanduhr-Write); die monotone
        // Reihenfolge trägt `mono`.
        return Some(KnownMaxDischarge {
            value,
            from: KnownFrom::Readback,
            at: view.point.updated_at_ms,
            mono: view.point.mono_at_ms,
            tick: None,
            ambiguous_zero,
            source: None,
        });
    }
    if own.is_some() {
        return own;
    }
    let lw = view.last_write.as_ref()?;
    let value = lw.value.filter(|v| v.is_finite())?;
    Some(KnownMaxDischarge {
        value,
        from: KnownFrom::OwnWrite,
        at: or_zero(lw.at),
        mono: lw.mono_at,
        tick: None,
        ambiguous_zero: false,
        source: lw.source.clone(),
    })
}

/// Rohwert-Umrechnung eines Entladegrenzen-Registers (aus `controlWrite.maxDischargeW`).
#[derive(Debug, Clone, PartialEq)]
pub struct RawDecode {
    /// `rawSentinelMap` als `(Ingenieurwert, Rohwert)` in JS-Schlüsselreihenfolge (`Number(schlüssel)`, `Number(wert)`).
    pub sentinel_map: Vec<(f64, f64)>,
    /// `rawSentinels` (unskaliert), `Number` je Eintrag.
    pub sentinels: Vec<f64>,
    /// `Number(scale ?? 1)`
    pub scale: f64,
    /// `Number(offset ?? 0)`
    pub offset: f64,
}

impl Default for RawDecode {
    fn default() -> Self {
        RawDecode { sentinel_map: Vec::new(), sentinels: Vec::new(), scale: 1.0, offset: 0.0 }
    }
}

impl RawDecode {
    /// Aus dem Schreibziel `controlWrite.maxDischargeW` (fehlt → Vorgaben).
    pub fn from_json(conf: Option<&Value>) -> Self {
        // `conf.rawSentinelMap && typeof … === 'object'` – Listen sind in JS auch Objekte (Schlüssel = Index).
        let sentinel_map = match prop(conf, "rawSentinelMap") {
            Some(Value::Object(m)) => js_key_order(m).into_iter().map(|(k, v)| (string_to_number(k), to_number(Some(v)))).collect(),
            Some(Value::Array(a)) => a.iter().enumerate().map(|(i, v)| (i as f64, to_number(Some(v)))).collect(),
            _ => Vec::new(),
        };
        let sentinels = match prop(conf, "rawSentinels") {
            Some(Value::Array(a)) => a.iter().map(|v| to_number(Some(v))).collect(),
            _ => Vec::new(),
        };
        RawDecode { sentinel_map, sentinels, scale: number_or(prop(conf, "scale"), 1.0), offset: number_or(prop(conf, "offset"), 0.0) }
    }
}

/// Rohwert von 2704 (int16, Victron: 10-W-Schritte) → Watt. Sentinels wie beim Schreiben: `rawSentinels` unskaliert
/// (0 = gesperrt), `rawSentinelMap` rückwärts (32767 → −1 = unbegrenzt); 0xFFFF (−1) gilt ebenfalls als unbegrenzt.
/// `raw` ist `Number(roh)`; nicht endlich → `None`. Node `decodeMaxDischargeRaw(raw, conf)`.
pub fn decode_max_discharge_raw(raw: f64, conf: &RawDecode) -> Option<f64> {
    if !raw.is_finite() {
        return None;
    }
    let r = if raw > 32767.0 { raw - 65536.0 } else { raw };
    if let Some((eng, _)) = conf.sentinel_map.iter().find(|(_, mapped)| *mapped == r) {
        return Some(*eng);
    }
    // `includes` (SameValueZero): −0 trifft 0, Ergebnis ist `r` selbst
    if conf.sentinels.contains(&r) || r == -1.0 {
        return Some(r);
    }
    Some(r * conf.scale + conf.offset)
}

/// Phase der Entlade-Freigabe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    /// DVhub hat die Sperre aufgehoben (eigener Wert steht im GX).
    Lifted,
}

/// Merker, solange die Rückkehr zur Sperre auf eine bestätigende Rücklesung wartet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    Readback,
}

/// Zustand der Entlade-Freigabe (Node `state.ctrl._peakShaving.discharge`). [`discharge_step`] ändert nur `over`,
/// `under` und `waiting`; den Rest setzt die Schale nach dem Write.
///
/// Zahlen wie Node `Number(d.x)`: `None` = Schlüssel fehlt (NaN); ein Node-`null` liest sich als 0.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DischargeState {
    pub phase: Phase,
    /// Takte über der Grenze (Entprellung der Freigabe).
    pub over: u32,
    /// Takte unter Ziel − Hysterese (Rückkehr zur Sperre).
    pub under: u32,
    pub waiting: Option<Waiting>,
    /// Freigegebener Wert (W).
    pub lifted_w: Option<f64>,
    /// Wert vor dem letzten eigenen Write (zählt nur in der ersten eigenen Lesung danach).
    pub prev_w: Option<f64>,
    /// Zeitpunkt des letzten eigenen Writes (ms).
    pub last_write_at: Option<f64>,
    /// Taktnummer des letzten eigenen Writes; `None` nach einem Neustart (jede neue Lesung liegt dahinter).
    pub last_write_tick: Option<f64>,
    /// A24: monotone Marke von `last_write_at` (Node `monoStampOf(d, 'lastWriteAt')`), aus JSON nie gesetzt.
    pub last_write_mono: Option<f64>,
}

impl DischargeState {
    /// Sicht auf den Node-Zustand `state.ctrl._peakShaving.discharge`.
    pub fn from_json(d: Option<&Value>) -> Self {
        let num = |k: &str| prop(d, k).map(|v| to_number(Some(v)));
        // `(d.over || 0)`: Zähler, die nur DVhub selbst setzt
        let counter = |k: &str| {
            let n = or_zero(to_number(prop(d, k)));
            if n >= 1.0 { n.min(f64::from(u32::MAX)) as u32 } else { 0 }
        };
        DischargeState {
            phase: if prop(d, "phase") == Some(&Value::String("lifted".into())) { Phase::Lifted } else { Phase::Idle },
            over: counter("over"),
            under: counter("under"),
            waiting: (prop(d, "waiting") == Some(&Value::String("readback".into()))).then_some(Waiting::Readback),
            lifted_w: num("liftedW"),
            prev_w: num("prevW"),
            last_write_at: num("lastWriteAt"),
            last_write_tick: num("lastWriteTick"),
            last_write_mono: None,
        }
    }
}

/// Eingänge eines Takts der Entlade-Freigabe.
#[derive(Debug, Clone, Copy)]
pub struct DischargeInput<'a> {
    pub ps: &'a PeakShaving,
    pub tel: &'a Telemetry,
    pub known: Option<&'a KnownMaxDischarge>,
    /// Not-Halt (`discretionaryWritesPaused`)
    pub paused: bool,
    /// höchste Freigabe (W), Wechselrichter-Leistung
    pub cap_w: f64,
    pub last_write: Option<&'a LastWrite>,
    /// das Gerät ist rücklesbar (sonst bestätigt der eigene letzte Write)
    pub readback_supported: bool,
}

/// Warum die Freigabe zurückgenommen wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreReason {
    EmergencyStop,
    /// Peak Shaving nicht (mehr) aktiv.
    Inactive(InactiveReason),
    Soc(SocReason),
    MeterStale,
    /// Bedarf lange genug unter Ziel − Hysterese.
    BelowLimit,
}

impl RestoreReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmergencyStop => "emergency_stop",
            Self::Inactive(r) => r.as_str(),
            Self::Soc(r) => r.as_str(),
            Self::MeterStale => "meter_stale",
            Self::BelowLimit => "below_limit",
        }
    }
}

/// Was der Takt schreiben soll.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DischargeAction {
    None,
    /// Sperre aufheben: Entladegrenze auf `value_w`.
    Lift {
        value_w: f64,
    },
    /// Freigabe anheben.
    Raise {
        value_w: f64,
    },
    /// Zurück zur Sperre (0).
    Restore {
        reason: RestoreReason,
    },
    /// Im Gerät steht nicht mehr DVhubs Wert (Änderung von außen) – nichts schreiben, Freigabe vergessen.
    Superseded,
}

impl DischargeAction {
    /// Node `type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Lift { .. } => "lift",
            Self::Raise { .. } => "raise",
            Self::Restore { .. } => "restore",
            Self::Superseded => "superseded",
        }
    }
}

/// JS `a > b` (mit NaN immer falsch); als Funktion, damit `!greater(a, b)` die JS-Verneinung `!(a > b)` bleibt.
fn greater(a: f64, b: f64) -> bool {
    a.partial_cmp(&b) == Some(std::cmp::Ordering::Greater)
}

fn lift_value_w(need_w: f64, cap_w: f64) -> f64 {
    let stepped = (max(0.0, need_w) / LIFT_STEP_W).ceil() * LIFT_STEP_W;
    max(LIFT_STEP_W, min(cap_w, stepped))
}

/// Steht im Gerät nicht mehr DVhubs Freigabe?
fn superseded(d: &DischargeState, known: Option<&KnownMaxDischarge>, last_write: Option<&LastWrite>) -> bool {
    // `lastWrite` ist immer DVhubs JÜNGSTER Write: stammt er nicht von Peak Shaving, hat jemand (API, Leitstand, MQTT)
    // nach unserer Freigabe gesetzt.
    if last_write.is_some_and(|lw| !lw.source_text().starts_with("peak_shaving")) {
        return true;
    }
    let Some(k) = known.filter(|k| k.from.is_readback()) else { return false };
    let known_tick = k.tick.unwrap_or(0.0); // `Number(null)` = 0
    let write_tick = d.last_write_tick.unwrap_or(f64::NAN);
    if k.from == KnownFrom::OwnReadback {
        // Eigene Rücklesung: keine Karenz, Reihenfolge über die Taktnummer (Lesen und Schreiben können in derselben
        // Millisekunde liegen); ohne Taktnummer (Neustart) liegt jede neue Lesung hinter dem Write.
        let after = if write_tick.is_finite() { write_tick } else { f64::NEG_INFINITY };
        if !greater(known_tick, after) {
            return false;
        }
    } else {
        // Ein Poll-Punkt hinkt hinterher → Karenz. A24: monoton, wenn beide eine monotone Zeit haben (gemeinsame Uhr) –
        // sonst Wanduhr; nach einem Rücksprung zwischen Poll und Write läge die alte Lesung per Wanduhr „danach“.
        let not_after = match (k.mono, d.last_write_mono) {
            (Some(m), Some(w)) => m <= w + READBACK_GRACE_MS,
            _ => k.at <= or_zero(d.last_write_at.unwrap_or(f64::NAN)) + READBACK_GRACE_MS,
        };
        if not_after {
            return false;
        }
    }
    // Der Wert VOR unserem Write zählt nur in der ersten eigenen Lesung danach (Gerät hat noch nicht übernommen).
    let prev_counts = k.from == KnownFrom::OwnReadback && known_tick == write_tick + 1.0;
    let ours = [d.lifted_w.unwrap_or(f64::NAN), if prev_counts { d.prev_w.unwrap_or(f64::NAN) } else { f64::NAN }];
    // −1 (unbegrenzt) ist eine Betriebsart, keine Zahl nahe 0: nur exakt vergleichen.
    let same = |a: f64, w: f64| if a == -1.0 || w == -1.0 { a == w } else { (a - w).abs() <= READBACK_TOLERANCE_W };
    !ours.iter().filter(|w| w.is_finite()).any(|&w| same(k.value, w))
}

fn restore(d: &mut DischargeState, confirmed: bool, reason: RestoreReason) -> DischargeAction {
    if confirmed {
        d.waiting = None;
        DischargeAction::Restore { reason }
    } else {
        d.waiting = Some(Waiting::Readback);
        DischargeAction::None
    }
}

/// Ein Takt der Entlade-Freigabe (rein; ändert nur `over`, `under`, `waiting` in `d`). Node `dischargeStep(d, …)`.
///
/// `idle`: Sperre bekannt (0 – aus 2704 nur, wenn DVhub selbst zuletzt 0 geschrieben hat), Not-Halt aus, aktiv,
/// Ladestand und Zähler frisch, Bezug über der Grenze → nach [`DISCHARGE_ENTER_TICKS`] Takten [`DischargeAction::Lift`]
/// um den Überschuss (auf 100 W aufgerundet, höchstens `cap_w`, mindestens 100 W).
/// `lifted`: Änderung von außen → [`DischargeAction::Superseded`]; Not-Halt, inaktiv, Ladestand oder Zähler unsicher →
/// sofort zurück zur Sperre; Bezug weiter über der Grenze → anheben; [`DISCHARGE_RELEASE_TICKS`] Takte unter
/// Ziel − Hysterese → zurück. Zurück nur, wenn bestätigt ist, dass im GX noch DVhubs Freigabe steht; sonst warten
/// (`waiting`).
pub fn discharge_step(d: &mut DischargeState, inp: &DischargeInput<'_>) -> DischargeAction {
    let (ps, tel) = (inp.ps, inp.tel);
    // JS: `null` → 0 in Vergleich und Summe (nur bei inkonsistenter Eingabe erreichbar)
    let import_w = tel.import_w.unwrap_or(0.0);
    let limit_w = ps.limit_w.unwrap_or(0.0);
    let target_w = ps.target_w.unwrap_or(0.0);
    if d.phase == Phase::Lifted {
        if superseded(d, inp.known, inp.last_write) {
            return DischargeAction::Superseded;
        }
        // Zurück zur Sperre nur, wenn sicher ist, dass im GX noch DVhubs Freigabe steht: eine Rücklesung (Abweichung
        // wäre oben „superseded“) – oder, wo das Gerät gar nicht rücklesbar ist, der eigene letzte Write.
        d.waiting = None;
        let confirmed = match inp.known.map(|k| k.from) {
            Some(KnownFrom::Readback | KnownFrom::OwnReadback) => true,
            Some(KnownFrom::OwnWrite) => !inp.readback_supported,
            None => false,
        };
        let reason = if inp.paused {
            Some(RestoreReason::EmergencyStop)
        } else if !ps.active {
            Some(RestoreReason::Inactive(ps.reason.unwrap_or(InactiveReason::Disabled)))
        } else if let Some(r) = tel.soc_reason {
            Some(RestoreReason::Soc(r))
        } else if !tel.meter_fresh {
            Some(RestoreReason::MeterStale)
        } else {
            None
        };
        if let Some(reason) = reason {
            return restore(d, confirmed, reason);
        }
        let demand_w = import_w + tel.battery_discharge_w;
        if import_w > limit_w {
            d.under = 0;
            let next = lift_value_w(demand_w - target_w, inp.cap_w);
            return if next > d.lifted_w.unwrap_or(f64::NAN) { DischargeAction::Raise { value_w: next } } else { DischargeAction::None };
        }
        d.under = if demand_w < target_w - ps.release_hysteresis_w { d.under.saturating_add(1) } else { 0 };
        if d.under >= DISCHARGE_RELEASE_TICKS {
            return restore(d, confirmed, RestoreReason::BelowLimit);
        }
        return DischargeAction::None;
    }
    // Eine 0 aus 2704 (ambiguousZero) zählt nur, wenn DVhub selbst zuletzt 0 geschrieben hat – sonst kann es die
    // Werkseinstellung −1 (unbegrenzt) sein: eine „Freigabe“ deckelte dann den Akku, und die Rückkehr schriebe eine
    // echte Sperre (0) ins GX.
    let own_zero = inp.last_write.is_some_and(|lw| lw.value == Some(0.0));
    let blocked = inp.known.is_some_and(|k| k.value == 0.0 && (!k.ambiguous_zero || own_zero));
    let over = !inp.paused && ps.active && blocked && tel.soc_ok && tel.meter_fresh && import_w > limit_w;
    d.over = if over { d.over.saturating_add(1) } else { 0 };
    if d.over >= DISCHARGE_ENTER_TICKS {
        d.over = 0;
        return DischargeAction::Lift { value_w: lift_value_w(import_w + tel.battery_discharge_w - target_w, inp.cap_w) };
    }
    DischargeAction::None
}

// --- Anzeige: Abrechnungszeiträume der Viertelstunden-Spitzen ------------------------------------------------------------

/// Abstand der Spitzen-Abfrage im Dienst (Node `PEAK_REFRESH_MS`).
pub const PEAK_REFRESH_MS: f64 = 300_000.0;

const HOUR_MS: f64 = 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;

/// Ein Abrechnungszeitraum `[start, end)` als ISO-Zeitpunkte (UTC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    pub start: String,
    pub end: String,
}

/// Laufender Monat und laufendes Kalenderjahr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeakPeriods {
    pub month: Period,
    pub year: Period,
}

/// JS TimeClip: gültiger Zeitwert (ganze ms) oder `None` (Invalid Date).
fn time_clip(ms: f64) -> Option<f64> {
    (ms.is_finite() && ms.abs() <= JS_TIME_MAX).then(|| ms.trunc() + 0.0)
}

/// tz-fast `zoneOffsetMs` für Europe/Berlin: Abstand je UTC-Stunde, bestimmt am Stundenbeginn. Ungültige Zeit →
/// `None` (Node: `RangeError` aus Intl).
pub(crate) fn zone_offset_ms(ts_ms: f64) -> Option<f64> {
    let hour_start = time_clip((ts_ms / HOUR_MS).floor() * HOUR_MS)?;
    Some(berlin_offset_ms(hour_start as i64) as f64)
}

/// `Date.UTC(year, month - 1, day)`; Jahre 0–99 liest JS als 1900–1999. Monat und Tag dürfen überlaufen (JS
/// rechnet sie in den Folgemonat bzw. das Folgejahr um).
fn date_utc(year: i64, month: i64, day: i64) -> Option<f64> {
    let y = if (0..=99).contains(&year) { year + 1900 } else { year };
    let m0 = month - 1;
    let (y, m) = (y + m0.div_euclid(12), m0.rem_euclid(12) as u32 + 1);
    time_clip((days_from_civil(y, m, 1) + day - 1) as f64 * DAY_MS)
}

/// UTC-Zeitpunkt (ms) von lokal y-m-d 00:00 (Node `localMidnightUtcMs`).
fn local_midnight_utc_ms(year: i64, month: i64, day: i64) -> Option<f64> {
    let as_utc = date_utc(year, month, day)?;
    let guess = as_utc - zone_offset_ms(as_utc)?;
    Some(as_utc - zone_offset_ms(guess)?)
}

/// tz-fast `localParts(ms)`: lokales Jahr und Monat (1–12).
fn local_year_month(ms: f64) -> Option<(i64, u32)> {
    if !ms.is_finite() {
        return None;
    }
    let local = time_clip(ms + zone_offset_ms(ms)?)?;
    let (y, m, _) = civil_from_days((local as i64).div_euclid(DAY_MS as i64));
    Some((y, m))
}

/// Abrechnungszeiträume in der Zeitzone der Anlage (nur Europe/Berlin, P5-3): laufender Monat und laufendes
/// Kalenderjahr, je `[start, end)`. Ungültige Zeit → `None` (Node wirft `RangeError`). Node `peakPeriods(nowMs, tz)`.
pub fn peak_periods(now_ms: f64) -> Option<PeakPeriods> {
    let (year, month) = local_year_month(now_ms)?;
    let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let iso = |y: i64, m: u32| local_midnight_utc_ms(y, i64::from(m), 1).and_then(iso_string);
    Some(PeakPeriods {
        month: Period { start: iso(year, month)?, end: iso(next_year, next_month)? },
        year: Period { start: iso(year, 1)?, end: iso(year + 1, 1)? },
    })
}

// --- EOS, Budget-Eingang, Leistungsentgelt ------------------------------------------------------------------------------

/// Regelziel für EOS (P2): aktiv → Grenze − Abstand, sonst `None`. EOS plant in Viertelstunden-Energie – das Ziel ist
/// zugleich das Budget-Mittel. Node `eosPeakShavingTargetW(cfg)`.
pub fn eos_peak_shaving_target_w(cfg: Option<&Value>) -> Option<f64> {
    let r = resolve_peak_shaving(cfg);
    if r.active { r.target_w } else { None }
}

/// Deutsche Kurztexte, warum DVhub gerade auf den Augenblickswert deckelt (Node `BUDGET_REASON_TEXT`).
pub const BUDGET_REASON_TEXT: [(&str, &str); 16] = [
    ("billing_instant", "Abrechnung nach Augenblickswert eingestellt"),
    ("no_data", "Viertelstunde noch ohne Messwerte"),
    ("clock_jump", "Uhrzeit gesprungen"),
    ("measurements_uncertain", "Messlücken in dieser Viertelstunde"),
    ("meter_stale", "Zählerwert nicht frisch"),
    ("slot_ending", "Viertelstunde endet gleich"),
    ("soc_unknown", "Ladestand unbekannt"),
    ("telemetry_frozen", "Messwerte eingefroren"),
    ("source_mismatch", "Messquellen widersprechen sich"),
    ("soc_floor", "Akku am Mindest-Ladestand"),
    ("soc_near_floor", "Akku nahe am Mindest-Ladestand"),
    ("discharge_unknown", "Entladeleistung des Akkus nicht eingetragen"),
    ("discharge_limited", "Akku entlädt schon nahe seiner Höchstleistung"),
    ("battery_power_unknown", "Akku-Leistung nicht frisch gemessen"),
    ("soc_energy", "Energie im Akku reicht nicht für den Rest der Viertelstunde"),
    ("budget_exceeded", "Budget der Viertelstunde verbraucht"),
];

/// Kurztext zu einem Budget-Grund, `None` bei unbekanntem Grund.
pub fn budget_reason_text(reason: &str) -> Option<&'static str> {
    BUDGET_REASON_TEXT.iter().find(|(k, _)| *k == reason).map(|(_, t)| *t)
}

/// Akku-Lage für das Viertelstunden-Budget (Node-Ergebnis von `budgetBatteryInput`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BudgetBattery {
    pub soc_ok: bool,
    pub soc_reason: Option<String>,
    pub soc: Option<f64>,
    pub floor_pct: f64,
    /// aktuelle Entladung (W), nur bei frisch gemessener Akku-Leistung
    pub discharge_w: Option<f64>,
    /// eingetragene Entladeleistung (kleinste Nennleistung, ggf. die stehende Entladegrenze)
    pub max_discharge_w: Option<f64>,
    /// eingetragene Kapazität (Wh)
    pub capacity_wh: Option<f64>,
}

/// Akku-Lage fürs Budget. Die Entladeleistung zählt nur, wenn der Betreiber sie eingetragen hat (Akku-Grenzen:
/// „Max. Entladeleistung“ bzw. „Wechselrichter-Nennleistung“, oder `system.power`) – sonst weiß DVhub nicht, ob der
/// Akku den Bezug zurückholen kann, und bleibt beim Augenblickswert. Eine gerade im Gerät stehende Entladegrenze unter
/// der Nennleistung zählt mit (nur, wenn es eine Nennleistung gibt). Node `budgetBatteryInput(cfg, tel, { liveLimitW })`.
pub fn budget_battery_input(cfg: Option<&Value>, tel: Option<&Telemetry>, live_limit_w: Option<f64>) -> BudgetBattery {
    let pos = |v: Option<&Value>| finite_value(v).filter(|x| x.abs() > 0.0).map(f64::abs);
    let sp = prop(prop(cfg, "system"), "power");
    let opt = prop(cfg, "optimizer");
    let rated: Vec<f64> = [
        pos(prop(sp, "batteryMaxDischargeDcW")).or_else(|| pos(prop(opt, "maxDischargeW"))),
        pos(prop(sp, "inverterMaxPowerW")).or_else(|| pos(prop(opt, "inverterMaxPowerW"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut caps = rated.clone();
    if let Some(l) = live_limit_w.filter(|l| !rated.is_empty() && l.is_finite() && *l > 0.0) {
        caps.push(l);
    }
    BudgetBattery {
        soc_ok: tel.is_some_and(|t| t.soc_ok),
        soc_reason: tel.and_then(|t| t.soc_reason).map(|r| r.as_str().to_string()),
        soc: tel.and_then(|t| t.soc),
        floor_pct: tel.map_or(0.0, |t| t.floor_pct),
        discharge_w: tel.filter(|t| t.battery_fresh).map(|t| max(0.0, or_zero(t.battery_discharge_w))),
        max_discharge_w: caps.iter().copied().reduce(min),
        capacity_wh: pos(prop(sp, "batteryCapacityWh")).or_else(|| pos(prop(opt, "batteryCapacityWh"))),
    }
}

/// Erster Schritt von Node `peakBillingReport(store, cfg, { view, date, nowMs })`: entweder schon die Antwort oder die
/// Abfrage der Monatswerte (`store.getPeakBillingMonths`), die der Dienst stellt und an [`peak_billing_report_finish`]
/// gibt.
#[derive(Debug, Clone, PartialEq)]
pub enum BillingReportStep {
    /// fertige Antwort `(status, body)`
    Done(u16, Value),
    Query(Box<BillingQuery>),
}

/// Abfrage der Monatswerte eines Kalenderjahres und was die Antwort danach braucht.
#[derive(Debug, Clone, PartialEq)]
pub struct BillingQuery {
    /// Jahr `[start, end)` als ISO-Zeitpunkte (UTC)
    pub start: String,
    pub end: String,
    pub time_zone: String,
    pub month_view: bool,
    pub local_year: i64,
    /// `YYYY-MM` des abgefragten Datums
    pub ym: String,
    pub limit_w: Option<f64>,
    pub now_ms: f64,
    start_ms: f64,
    end_ms: f64,
    tariff: billing::Tariff,
}

/// Node `peakBillingReport` bis zur Datenbank-Abfrage. `store_available` = der Laufzeit-Speicher hat
/// `getPeakBillingMonths`; `view` = `'month'` oder anders (Jahr); `date` = `YYYY-MM-DD` (Ortszeit) oder anders (jetzt).
/// Nur Europe/Berlin (P5-3): eine andere `schedule.timezone` liefert `Err`.
pub fn peak_billing_report_start(
    cfg: Option<&Value>,
    view: Option<&str>,
    date: Option<&Value>,
    now_ms: f64,
    store_available: bool,
) -> Result<BillingReportStep, String> {
    let r = resolve_peak_shaving(cfg);
    if !r.enabled {
        return Ok(BillingReportStep::Done(200, serde_json::json!({"ok": true, "enabled": false})));
    }
    if !store_available {
        return Ok(BillingReportStep::Done(503, serde_json::json!({"ok": false, "error": "internal telemetry store disabled"})));
    }
    let tz = match prop(prop(cfg, "schedule"), "timezone") {
        t if truthy(t) => to_js_string(t),
        _ => "Europe/Berlin".to_string(),
    };
    if tz != "Europe/Berlin" {
        return Err(format!("Zeitzone {tz} – Rust kennt nur Europe/Berlin (P5-3)"));
    }
    // `/^(\d{4})-(\d{2})-(\d{2})$/.exec(String(date || ''))`
    let text = if truthy(date) { to_js_string(date) } else { String::new() };
    let b = text.as_bytes();
    let parsed = (b.len() == 10 && b[4] == b'-' && b[7] == b'-' && [0, 1, 2, 3, 5, 6, 8, 9].iter().all(|&i| b[i].is_ascii_digit()))
        .then(|| (text[0..4].parse::<i64>().ok(), text[5..7].parse::<i64>().ok(), text[8..10].parse::<i64>().ok()));
    let at = match parsed {
        Some((Some(y), Some(m), Some(d))) => local_midnight_utc_ms(y, m, d).map_or(f64::NAN, |ms| ms + 12.0 * HOUR_MS),
        _ => now_ms,
    };
    if !at.is_finite() {
        return Ok(BillingReportStep::Done(400, serde_json::json!({"ok": false, "error": "invalid date"})));
    }
    let p = peak_periods(at).ok_or("ungültige Zeit (Node würfe RangeError)")?;
    let (y, m) = local_year_month(at).ok_or("ungültige Zeit")?;
    Ok(BillingReportStep::Query(Box::new(BillingQuery {
        start: p.year.start,
        end: p.year.end,
        time_zone: tz,
        month_view: view == Some("month"),
        local_year: y,
        ym: format!("{y}-{m:02}"),
        limit_w: r.limit_w,
        now_ms,
        // `Date.parse(p.year.start)` – dieselben Zeitpunkte, aus denen die ISO-Texte stammen
        start_ms: local_midnight_utc_ms(y, 1, 1).ok_or("ungültige Zeit")?,
        end_ms: local_midnight_utc_ms(y + 1, 1, 1).ok_or("ungültige Zeit")?,
        tariff: billing::resolve_tariff(cfg),
    })))
}

/// Zweiter Schritt: Antwort aus den Monatswerten der Datenbank (`months` wie `getPeakBillingMonths` sie liefert).
pub fn peak_billing_report_finish(q: &BillingQuery, months: &[Value]) -> (u16, Value) {
    let year = billing::compute_year_billing(months, &q.tariff, q.start_ms, q.end_ms, q.now_ms);
    let month = if q.month_view {
        year["months"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x.get("ym") == Some(&Value::String(q.ym.clone()))).cloned())
            .unwrap_or_else(|| serde_json::json!({"ym": q.ym, "energyKwh": 0, "peakW": null}))
    } else {
        Value::Null
    };
    let body = serde_json::json!({
        "ok": true, "enabled": true, "view": if q.month_view { "month" } else { "year" }, "year": q.local_year, "ym": q.ym,
        "limitW": q.limit_w, "model": q.tariff.model.as_str(), "tariffComplete": q.tariff.complete,
        "tariffMissing": q.tariff.missing, "billing": year, "month": month,
    });
    (200, body)
}

#[cfg(test)]
mod tests {
    //! Von Hand: Node-Fälle aus `test/peak-shaving-*.test.js`, die die Vektoren nicht (sicher) treffen, und Grenzwerte,
    //! die eine Mutation sonst nicht fängt. Erwartungen gegen Node @8c0f34ea geprüft (Sonde, nur lesend).
    use super::*;
    use serde_json::json;

    fn dev(ps: Value) -> Value {
        json!({"updateChannel": "dev", "manufacturer": "victron", "peakShaving": ps})
    }

    fn ps10k() -> PeakShaving {
        resolve_peak_shaving(Some(&dev(json!({"enabled": true, "gridImportLimitW": 10000}))))
    }

    #[test]
    fn konstanten_wie_node() {
        assert_eq!(
            PEAK_SHAVING_DEFAULTS,
            PeakShavingDefaults {
                enabled: false,
                grid_import_limit_w: None,
                margin_w: 300.0,
                release_hysteresis_w: 500.0,
                min_soc_pct: None,
                billing_15min: true,
                adapt_to_reached_peak: false,
            }
        );
        assert_eq!((MIN_LIMIT_W, DISCHARGE_ENTER_TICKS, DISCHARGE_RELEASE_TICKS), (1000.0, 2, 6));
        assert_eq!((MAX_DISCHARGE_INT32_ADDR, MAX_DISCHARGE_INT16_ADDR, PEAK_REFRESH_MS), (2720, 2704, 300_000.0));
    }

    /// Hebel nach Profil (P5), Lagebild-Boden/Akku-Frische, Budget-Eingang, Leistungsentgelt-Datum – Erwartungen per
    /// Sonde gegen Node @84694cce (08.12.2026, nur lesend).
    #[test]
    fn hebel_und_budget_eingang_wie_node_sonde() {
        let on = json!({"enabled": true, "gridImportLimitW": 30000});
        let mit = |extra: Value, ps: Value| {
            let mut c = dev(ps);
            for (k, v) in extra.as_object().expect("Objekt") {
                c[k] = v.clone();
            }
            resolve_peak_shaving(Some(&c))
        };
        let r = mit(json!({"manufacturer": "sungrow", "controlWrite": {"gridSetpointW": {"enabled": true, "address": 1}}}), on.clone());
        assert_eq!(
            (r.lever, r.supported, r.active, r.reason, r.lever_text.as_str()),
            (Lever::Native, true, true, None, "Akku zuerst über Netz-Sollwert")
        );
        let bi = json!({"manufacturer": "goodwe", "peakShavingBuiltin": {"limit": {"address": 47542}}});
        let r = mit(bi.clone(), on.clone());
        assert_eq!(
            (r.lever, r.supported, r.reason, r.builtin_available),
            (Lever::BuiltinOff, false, Some(InactiveReason::BuiltinDisabled), true)
        );
        assert_eq!(r.lever_text, BUILTIN_LEVER_TEXT);
        assert!(peak_shaving_status_text(Some(&r)).starts_with("Der Wechselrichter hat eine eingebaute Peak-Shaving-Funktion"));
        let r = mit(bi, json!({"enabled": true, "gridImportLimitW": 30000, "builtin": {"enabled": true}}));
        assert_eq!((r.lever, r.active), (Lever::Builtin, true));
        let r = mit(json!({"manufacturer": "goodwe", "peakShavingBuiltin": {"limit": {"address": 70000}}}), on.clone());
        assert_eq!((r.lever, r.reason, r.builtin_available), (Lever::None, Some(InactiveReason::ManufacturerUnsupported), false));
        assert_eq!(r.lever_text, "Akku nicht steuerbar — DVhub drosselt direkt die Lasten");
        assert_eq!(eos_peak_shaving_target_w(Some(&dev(on.clone()))), Some(29700.0));
        assert_eq!(eos_peak_shaving_target_w(Some(&dev(json!({"enabled": false, "gridImportLimitW": 30000})))), None);

        // Lagebild: eigener und Geräte-Boden, Akku-Leistung höchstens 30 s alt, eingefroren = nicht frisch
        let now = 1_800_000_000_000.0;
        let st = |bp_age: f64, freeze: bool| {
            json!({"victron": {"soc": 50, "batteryPowerW": -100, "freeze": {"active": freeze},
                "fieldUpdatedAt": {"soc": now - 1000.0, "batteryPowerW": now - bp_age}}, "meter": {}})
        };
        let mut ps = ps10k();
        (ps.min_soc_pct, ps.extra_floor_pct) = (Some(10.0), Some(20.0));
        let t = peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&st(31_000.0, false)), Some(&json!({}))), Some(&ps), now);
        assert_eq!((t.floor_pct, t.battery_fresh, t.soc_reason), (20.0, false, None));
        let t = peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&st(30_000.0, false)), Some(&json!({}))), None, now);
        assert!(t.battery_fresh, "genau 30 s gilt noch");
        let t = peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&st(30_000.0, true)), Some(&json!({}))), None, now);
        assert!(!t.battery_fresh, "eingefroren");

        // Budget-Eingang: Beträge, kleinste Nennleistung, stehende Grenze nur mit Nennleistung
        let tel = Telemetry { soc_ok: true, battery_fresh: false, battery_discharge_w: 500.0, ..t };
        let cfg = json!({"optimizer": {"maxDischargeW": -9000, "inverterMaxPowerW": 6000, "batteryCapacityWh": 20000}});
        let b = budget_battery_input(Some(&cfg), Some(&tel), Some(4000.0));
        assert_eq!((b.soc_ok, b.discharge_w, b.max_discharge_w, b.capacity_wh), (true, None, Some(4000.0), Some(20000.0)));
        let b = budget_battery_input(Some(&json!({})), None, Some(4000.0));
        assert_eq!((b.soc_ok, b.floor_pct, b.max_discharge_w), (false, 0.0, None));
        assert_eq!(budget_reason_text("soc_energy"), Some("Energie im Akku reicht nicht für den Rest der Viertelstunde"));

        // Leistungsentgelt: JS-Datum läuft über (Monat 13 → Januar des Folgejahres, 30.02. → März)
        let q = |date: &str| match peak_billing_report_start(Some(&dev(on.clone())), Some("month"), Some(&json!(date)), now, true) {
            Ok(BillingReportStep::Query(q)) => q,
            x => panic!("{x:?}"),
        };
        let a = q("2025-13-01");
        assert_eq!(
            (a.start.as_str(), a.end.as_str(), a.ym.as_str(), a.local_year),
            ("2025-12-31T23:00:00.000Z", "2026-12-31T23:00:00.000Z", "2026-01", 2026)
        );
        let (_, body) = peak_billing_report_finish(&a, &[]);
        assert_eq!(body["month"], json!({"ym": "2026-01", "energyKwh": 0, "peakW": null}));
        assert_eq!(q("2025-02-30").ym, "2025-03");
    }

    /// A24: Poll-Lesung gegen den eigenen Write monoton, wenn beide eine monotone Zeit haben.
    #[test]
    fn ueberholt_monoton_wenn_beide_marken() {
        let d = DischargeState { phase: Phase::Lifted, lifted_w: Some(4300.0), last_write_at: Some(T0), ..Default::default() };
        // Wanduhr sagt „lange danach, anderer Wert“ → überholt; monoton liegt die Lesung vor dem Write → nicht überholt
        let k = KnownMaxDischarge {
            value: 0.0,
            from: KnownFrom::Readback,
            at: T0 + 60_000.0,
            mono: Some(1_000.0),
            tick: None,
            ambiguous_zero: false,
            source: None,
        };
        assert!(superseded(&d, Some(&k), None));
        let dm = DischargeState { last_write_mono: Some(5_000.0), ..d };
        assert!(!superseded(&dm, Some(&k), None));
        assert!(superseded(&dm, Some(&KnownMaxDischarge { mono: Some(15_001.0), ..k.clone() }), None), "mehr als 10 s danach");
        assert!(!superseded(&dm, Some(&KnownMaxDischarge { mono: Some(15_000.0), ..k.clone() }), None), "Karenz eingeschlossen");
        // ohne Marke an der Lesung: Wanduhr
        assert!(superseded(&dm, Some(&KnownMaxDischarge { mono: None, ..k }), None));
        // knownMaxDischargeW: Alter monoton, `at` bleibt der Wanduhr-Stempel
        let mut view = MaxDischargeView::from_json(
            Some(&json!({"victron": {"maxDischargeW": 4300, "fieldUpdatedAt": {"maxDischargeW": T0 - 200_000.0}}})),
            Some(&json!({})),
        );
        assert_eq!(known_max_discharge_w(&view, T0), None, "per Wanduhr zu alt");
        view.point.mono_at_ms = Some(100.0);
        view.mono_now_ms = Some(1_100.0);
        let k = known_max_discharge_w(&view, T0).expect("monoton frisch");
        assert_eq!((k.at, k.mono), (T0 - 200_000.0, Some(100.0)));
    }

    // test/peak-shaving-config.test.js
    #[test]
    fn konfig_wie_node_tests() {
        // „Vorgabe: ab Werk aus und ohne Grenze“ – gegen Rusts `createDefaultConfig()` (dvhub-config)
        let d = dvhub_config::data::defaults();
        let vorgabe = json!({
            "enabled": false, "gridImportLimitW": null, "marginW": 300, "releaseHysteresisW": 500, "minSocPct": null,
            "billing15min": true, "adaptToReachedPeak": false,
            "tariff": {"model": "year", "lpLowEurPerKwYear": null, "apLowCtPerKwh": null, "lpHighEurPerKwYear": null,
                "apHighCtPerKwh": null, "lpMonthEurPerKwMonth": null, "apMonthCtPerKwh": null},
            "builtin": {"enabled": false, "reserveSocPct": null}
        });
        assert_eq!(d["peakShaving"], vorgabe);
        let r = resolve_peak_shaving(Some(&d));
        assert_eq!((r.enabled, r.active, r.reason), (false, false, Some(InactiveReason::Disabled)), "Vorgabe: ab Werk aus");
        let r =
            resolve_peak_shaving(Some(&json!({"manufacturer": "victron", "peakShaving": {"enabled": true, "gridImportLimitW": 30000}})));
        assert_eq!((r.enabled, r.active, r.reason), (false, false, Some(InactiveReason::BetaGateClosed)), "stable-Kanal");
        let r = resolve_peak_shaving(Some(&dev(json!({"enabled": true, "gridImportLimitW": 30000, "marginW": 500}))));
        assert_eq!(
            (r.enabled, r.active, r.limit_w, r.margin_w, r.target_w, r.release_hysteresis_w, r.reason),
            (true, true, Some(30000.0), 500.0, Some(29500.0), 500.0, None)
        );
        let r = resolve_peak_shaving(Some(&json!({"updateChannel": "dev", "peakShaving": {"enabled": true, "gridImportLimitW": 30000}})));
        assert!(r.active, "Hersteller fehlt = Victron");
        for limit in [json!(null), json!(""), json!(0), json!(-5), json!("abc"), json!(999)] {
            let r = resolve_peak_shaving(Some(&dev(json!({"enabled": true, "gridImportLimitW": limit}))));
            assert_eq!((r.enabled, r.active, r.reason), (true, false, Some(InactiveReason::LimitMissing)), "{limit}");
        }
        let r = resolve_peak_shaving(Some(&dev(json!({"enabled": true}))));
        assert_eq!(r.reason, Some(InactiveReason::LimitMissing), "undefined");
        for m in ["fronius", "deye-lv", "bridge-mqtt", "dvhub-mqtt"] {
            let mut cfg = dev(json!({"enabled": true, "gridImportLimitW": 30000}));
            cfg["manufacturer"] = json!(m);
            let r = resolve_peak_shaving(Some(&cfg));
            assert_eq!(
                (r.enabled, r.supported, r.active, r.reason),
                (true, false, false, Some(InactiveReason::ManufacturerUnsupported)),
                "{m}"
            );
            assert!(peak_shaving_status_text(Some(&r)).contains("Victron"));
        }
        let t = |ps: Value| resolve_peak_shaving(Some(&dev(ps))).target_w;
        assert_eq!(t(json!({"enabled": true, "gridImportLimitW": 2000, "marginW": 5000})), Some(1000.0), "höchstens die Hälfte");
        assert_eq!(t(json!({"enabled": true, "gridImportLimitW": 2000, "marginW": -100})), Some(2000.0), "nie negativ");
        assert_eq!(t(json!({"enabled": true, "gridImportLimitW": 20000})), Some(19700.0), "Vorgabe 300 W");
    }

    #[test]
    fn konfig_grenzfaelle_wie_node() {
        let with = |cfg: Value| resolve_peak_shaving(Some(&cfg));
        let on = json!({"enabled": true, "gridImportLimitW": 30000});
        assert!(with(json!({"updateChannel": " dev ", "peakShaving": on})).active, "Kanal getrimmt");
        assert_eq!(with(json!({"updateChannel": "DEV", "peakShaving": on})).reason, Some(InactiveReason::BetaGateClosed));
        assert_eq!(with(json!({"updateChannel": 5, "peakShaving": on})).reason, Some(InactiveReason::BetaGateClosed));
        assert_eq!(update_channel_of(Some(&json!({"updateChannel": "  "}))), "stable");
        let lim = |l: Value| with(dev(json!({"enabled": true, "gridImportLimitW": l}))).limit_w;
        assert_eq!(lim(json!("1500.5")), Some(1501.0), "Math.round");
        assert_eq!(lim(json!(1000)), Some(1000.0));
        assert_eq!(lim(json!(999.99)), None);
        assert_eq!(lim(json!(10_000_000)), Some(10_000_000.0));
        assert_eq!(lim(json!(10_000_001)), None);
        assert_eq!(lim(json!(" 2000 ")), Some(2000.0));
        assert_eq!(lim(json!(true)), None, "Number(true) = 1 < 1000");
        let r = with(dev(json!({"enabled": true, "gridImportLimitW": 6001, "marginW": 5000})));
        assert_eq!((r.margin_w, r.target_w), (3001.0, Some(3000.0)), "Math.round(6001 / 2)");
        let m = with(dev(json!({"enabled": true, "gridImportLimitW": 20000, "marginW": -0.4}))).margin_w;
        assert_eq!(m.to_bits(), 0.0f64.to_bits(), "Math.max(0, -0) = +0");
        assert_eq!(with(dev(json!({"enabled": true, "releaseHysteresisW": "abc"}))).release_hysteresis_w, 500.0);
        assert_eq!(with(dev(json!({"enabled": true, "releaseHysteresisW": -3}))).release_hysteresis_w, 0.0);
        let soc = |s: Value| with(dev(json!({"enabled": true, "minSocPct": s}))).min_soc_pct;
        assert_eq!(
            (soc(json!("40")), soc(json!(101)), soc(json!(-1)), soc(json!(0)), soc(json!(100))),
            (Some(40.0), None, None, Some(0.0), Some(100.0))
        );
        assert!(soc(json!(-0.0)).is_some_and(|p| p.to_bits() == (-0.0f64).to_bits()), "−0 bleibt −0");
        let mut cfg = dev(on.clone());
        cfg["manufacturer"] = json!(7);
        let r = with(cfg);
        assert_eq!((r.manufacturer.as_str(), r.reason), ("7", Some(InactiveReason::ManufacturerUnsupported)));
        cfg = dev(on.clone());
        cfg["manufacturer"] = json!("");
        assert!(with(cfg).active, "'' → victron");
        assert_eq!(with(json!({"updateChannel": "dev", "peakShaving": "x"})).reason, Some(InactiveReason::Disabled));
        assert_eq!(
            with(dev(json!({"enabled": "true", "gridImportLimitW": 30000}))).reason,
            Some(InactiveReason::Disabled),
            "nur echtes true"
        );
        let r = resolve_peak_shaving(None);
        assert_eq!((r.supported, r.limit_w, r.margin_w, r.target_w, r.reason), (true, None, 300.0, None, Some(InactiveReason::Disabled)));
    }

    #[test]
    fn statustext() {
        assert_eq!(peak_shaving_status_text(None), "Peak Shaving ist aus.");
        let r = resolve_peak_shaving(Some(&dev(json!({"enabled": true, "gridImportLimitW": 30000, "marginW": 500}))));
        assert_eq!(peak_shaving_status_text(Some(&r)), "Bezugsgrenze 30000 W aktiv (Regelziel 29500 W).");
        assert!(
            peak_shaving_status_text(Some(&PeakShaving { reason: Some(InactiveReason::LimitMissing), ..r }))
                .starts_with("Keine gültige Bezugsgrenze")
        );
    }

    // --- Lagebild ---

    const NOW: f64 = 1_800_000_000_000.0;

    fn state(vic: Value, meter: Value) -> Value {
        let mut v = json!({"soc": 60, "selfConsumptionW": 14000, "gridImportW": 14000, "batteryDischargeW": 0,
            "fieldUpdatedAt": {"soc": NOW - 1000.0, "selfConsumptionW": NOW - 1000.0}});
        let mut m = json!({"ok": true, "updatedAt": NOW - 1000.0});
        for (dst, src) in [(&mut v, vic), (&mut m, meter)] {
            if let (Some(d), Value::Object(s)) = (dst.as_object_mut(), src) {
                d.extend(s);
            }
        }
        json!({"victron": v, "meter": m})
    }

    fn tel_with(st: Value, cfg: Value, ps: Option<&PeakShaving>) -> Telemetry {
        peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&st), Some(&cfg)), ps, NOW)
    }

    fn tel(vic: Value, meter: Value) -> Telemetry {
        tel_with(state(vic, meter), json!({}), Some(&ps10k()))
    }

    #[test]
    fn lagebild_grundfall() {
        let t = tel(json!({}), json!({}));
        let want = Telemetry {
            soc_ok: true,
            soc_reason: None,
            soc: Some(60.0),
            floor_pct: 5.0,
            load_known: true,
            load_w: Some(14000.0),
            pv_w: 0.0,
            net_load_w: Some(14000.0),
            meter_fresh: true,
            import_w: Some(14000.0),
            battery_discharge_w: 0.0,
            battery_fresh: false,
        };
        assert_eq!(t, want);
        let leer = peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&json!({"victron": null, "meter": null})), None), None, NOW);
        assert_eq!(
            (leer.soc_reason, leer.load_known, leer.meter_fresh, leer.floor_pct, leer.battery_discharge_w),
            (Some(SocReason::SocUnknown), false, false, 5.0, 0.0)
        );
    }

    #[test]
    fn lagebild_mqtt_zaehler_zaehlt_der_empfang() {
        assert!(!tel(json!({}), json!({"sourceAt": NOW - 60_000.0})).meter_fresh, "Abfrage frisch, Wert alt");
        assert!(tel(json!({}), json!({"sourceAt": NOW - 2000.0})).meter_fresh);
    }

    #[test]
    fn lagebild_frische_grenzen() {
        // Feldfrische: Alter == Höchstalter ist frisch (`<=`), eine ms mehr nicht; Fehlermerker macht unbekannt.
        let cfg = json!({"victron": {"telemetryMaxAgeMs": 1000}});
        assert!(tel_with(state(json!({}), json!({})), cfg.clone(), None).soc_ok);
        let alt = state(json!({"fieldUpdatedAt": {"soc": NOW - 1001.0, "selfConsumptionW": NOW - 1000.0}}), json!({}));
        assert_eq!(tel_with(alt, cfg, None).soc_reason, Some(SocReason::SocUnknown));
        assert_eq!(tel(json!({"errors": {"soc": "timeout"}}), json!({})).soc_reason, Some(SocReason::SocUnknown));
        assert!(!tel(json!({"errors": {"selfConsumptionW": 1}}), json!({})).load_known);
        // „(d) SoC nie gelesen (kein Zeitstempel) zählt als unbekannt“
        assert_eq!(tel(json!({"fieldUpdatedAt": {"selfConsumptionW": NOW - 1000.0}}), json!({})).soc_reason, Some(SocReason::SocUnknown));
        assert_eq!(tel(json!({"soc": ""}), json!({})).soc_reason, Some(SocReason::SocUnknown));
        // Zähler: strenger 15 s, `<`
        assert!(tel(json!({}), json!({"updatedAt": NOW - 14_999.0})).meter_fresh);
        assert!(!tel(json!({}), json!({"updatedAt": NOW - 15_000.0})).meter_fresh);
        assert!(tel(json!({}), json!({"updatedAt": (NOW - 1000.0).to_string()})).meter_fresh, "Number('…')");
        assert!(!tel(json!({}), json!({"ok": "true"})).meter_fresh, "nur echtes true");
        // gridImportW: '' zählt als 0 (anders als `finite`), null als unbekannt
        let t = tel(json!({"gridImportW": ""}), json!({}));
        assert_eq!((t.meter_fresh, t.import_w), (true, Some(0.0)));
        assert!(!tel(json!({"gridImportW": null}), json!({})).meter_fresh);
        assert_eq!(tel(json!({"gridImportW": -500}), json!({})).import_w, Some(0.0), "Einspeisung → 0");
    }

    #[test]
    fn lagebild_unsicher_und_boden() {
        // „(c) eingefrorene Telemetrie / Quellen-Widerspruch: alle Werte unsicher“
        let t = tel(json!({"freeze": {"active": true}}), json!({}));
        assert_eq!((t.soc_reason, t.soc, t.load_known, t.net_load_w), (Some(SocReason::TelemetryFrozen), Some(60.0), false, None));
        let t = tel(json!({"sourceMismatch": {"active": true}}), json!({}));
        assert_eq!((t.soc_reason, t.load_known), (Some(SocReason::SourceMismatch), false));
        // „(c) SoC am harten Boden (5 %)“, „eigener Mindest-Ladestand 40 %: bei 35 % kein Entladen, bei 45 % schon“
        assert_eq!(tel(json!({"soc": 5}), json!({})).soc_reason, Some(SocReason::SocFloor));
        let ps40 = resolve_peak_shaving(Some(&dev(json!({"enabled": true, "gridImportLimitW": 10000, "minSocPct": 40}))));
        assert_eq!(tel_with(state(json!({"soc": 35}), json!({})), json!({}), Some(&ps40)).soc_reason, Some(SocReason::SocFloor));
        assert_eq!(tel_with(state(json!({"soc": 45}), json!({})), json!({}), Some(&ps40)).soc_reason, None);
        assert_eq!(
            tel_with(state(json!({}), json!({})), json!({"optimizer": {"hardFloorSocPct": null}}), None).floor_pct,
            5.0,
            "null ?? 5"
        );
        let t = tel_with(state(json!({"soc": 0}), json!({})), json!({"optimizer": {"hardFloorSocPct": ""}}), None);
        assert_eq!((t.floor_pct, t.soc_reason), (0.0, Some(SocReason::SocFloor)), "'' → 0, 0 <= 0");
        assert_eq!(tel(json!({"batteryDischargeW": "abc"}), json!({})).battery_discharge_w, 0.0);
        assert_eq!(tel(json!({"batteryDischargeW": -200}), json!({})).battery_discharge_w, 0.0);
    }

    #[test]
    fn lagebild_last_und_pv() {
        // „[P1] zweite GX: Boden aus der GEMESSENEN Last“
        assert_eq!(tel(json!({"selfConsumptionMeasuredW": 16000}), json!({})).load_w, Some(16000.0));
        assert!(!tel(json!({"selfConsumptionMeasuredW": ""}), json!({})).load_known, "?? nimmt '' – dann unbekannt");
        let pv_cfg = json!({"points": {"acPvL1W": {"enabled": true}, "acPvL2W": {"enabled": true}, "pvPowerW": {"enabled": false}}});
        let stamps = |l2: bool| {
            let mut s = json!({"soc": NOW - 1000.0, "selfConsumptionW": NOW - 1000.0, "acPvL1W": NOW - 1000.0});
            if l2 {
                s["acPvL2W"] = json!(NOW - 1000.0);
            }
            s
        };
        // „[P2] reine AC-Kopplung: frische AC-PV zählt“, „[P3] abgeschalteter PV-Punkt zählt nicht mit“
        let st = state(json!({"acPvL1W": 1000.25, "acPvL2W": 2000.5, "pvPowerW": 99999, "fieldUpdatedAt": stamps(true)}), json!({}));
        let t = tel_with(st, pv_cfg.clone(), None);
        assert_eq!((t.pv_w, t.net_load_w), (3000.75, Some(10999.25)));
        // „[P2] eingeschalteter AC-PV-Punkt ohne frischen Wert: PV zählt nicht (Boden = Last)“
        let st = state(json!({"acPvL1W": 1000, "acPvL2W": 2000, "fieldUpdatedAt": stamps(false)}), json!({}));
        assert_eq!(tel_with(st, pv_cfg.clone(), None).pv_w, 0.0);
        let st = state(json!({"acPvL1W": 10000, "acPvL2W": 8000, "fieldUpdatedAt": stamps(true)}), json!({}));
        assert_eq!(tel_with(st, pv_cfg, None).net_load_w, Some(0.0), "PV > Last → 0");
        assert_eq!(tel(json!({"pvPowerW": 5000}), json!({})).pv_w, 0.0, "kein PV-Punkt eingeschaltet");
    }

    // --- Hebel 1 ---

    fn t_ok() -> Telemetry {
        tel(json!({}), json!({}))
    }

    fn t_soc(reason: Option<SocReason>, net_load_w: Option<f64>) -> Telemetry {
        Telemetry { soc_ok: false, soc_reason: reason, load_known: net_load_w.is_some(), load_w: net_load_w, net_load_w, ..t_ok() }
    }

    fn clamp(v: f64, t: Option<&Telemetry>) -> (f64, bool, Option<&'static str>, Option<&'static str>) {
        let c = clamp_grid_setpoint(v, &ps10k(), t);
        (c.value, c.clamped, c.mode.map(ClampMode::as_str), c.reason.map(ClampReason::as_str))
    }

    // test/peak-shaving-setpoint.test.js (Kern der Rechnungen am Test)
    #[test]
    fn deckel_wie_node() {
        let ok = t_ok();
        assert_eq!(clamp(12000.0, Some(&ok)), (9700.0, true, Some("target"), None), "(a) Netzladen 12 kW → 9 700 W");
        assert_eq!(clamp(8000.0, Some(&ok)), (8000.0, false, None, None), "(a) unter dem Ziel");
        assert_eq!(clamp(9700.0, Some(&ok)), (9700.0, false, None, None), "(a) genau auf dem Ziel");
        assert_eq!(clamp(9700.5, Some(&ok)), (9700.0, true, Some("target"), None), "knapp darüber");
        assert_eq!(clamp(-3000.0, Some(&ok)), (-3000.0, false, None, None), "(a) Einspeisung unberührt");
        let unk = Some(SocReason::SocUnknown);
        assert_eq!(
            clamp(12000.0, Some(&t_soc(unk, Some(11000.0)))),
            (11000.0, true, Some("net_load"), Some("soc_unknown")),
            "(d) bis zur Netto-Last"
        );
        assert_eq!(
            clamp(12000.0, Some(&t_soc(unk, Some(9000.0)))),
            (9700.0, true, Some("net_load"), Some("soc_unknown")),
            "(d) Netto-Last klein"
        );
        assert_eq!(
            clamp(12000.0, Some(&t_soc(unk, None))),
            (12000.0, false, Some("held"), Some("soc_unknown")),
            "(d) SoC und Last veraltet"
        );
        let floor = Some(SocReason::SocFloor);
        assert_eq!(clamp(12000.0, Some(&t_soc(floor, Some(10000.2)))), (10001.0, true, Some("net_load"), Some("soc_floor")), "Math.ceil");
        assert_eq!(clamp(10001.0, Some(&t_soc(floor, Some(10000.2)))), (10001.0, false, Some("held"), Some("soc_floor")), "Decke = Wert");
        assert_eq!(clamp(12000.0, Some(&t_soc(None, None))), (12000.0, false, Some("held"), Some("telemetry_unknown")));
        assert_eq!(clamp(12000.0, None), (12000.0, false, Some("held"), Some("telemetry_unknown")));
        let (v, c, m, r) = clamp(f64::NAN, Some(&ok));
        assert!(v.is_nan() && (c, m, r) == (false, None, None));
        let aus = resolve_peak_shaving(Some(&json!({"peakShaving": {"enabled": true, "gridImportLimitW": 10000}})));
        assert!(!clamp_grid_setpoint(12000.0, &aus, Some(&ok)).clamped, "nicht aktiv → bitgenau wie vorher");
    }

    // --- Hebel 2 ---

    const T0: f64 = 1_800_000_000_000.0;

    fn own(value: f64, tick: Option<f64>) -> KnownMaxDischarge {
        KnownMaxDischarge { value, from: KnownFrom::OwnReadback, at: T0, mono: None, tick, ambiguous_zero: false, source: None }
    }

    fn poll(value: f64, at: f64, ambiguous_zero: bool) -> KnownMaxDischarge {
        KnownMaxDischarge { value, from: KnownFrom::Readback, at, mono: None, tick: None, ambiguous_zero, source: None }
    }

    fn lw(value: f64, source: &str) -> LastWrite {
        LastWrite { value: Some(value), at: T0 - 5000.0, source: Some(source.to_string()), mono_at: None }
    }

    fn lifted() -> DischargeState {
        DischargeState {
            phase: Phase::Lifted,
            lifted_w: Some(4300.0),
            prev_w: Some(0.0),
            last_write_at: Some(T0 - 3000.0),
            last_write_tick: Some(2.0),
            ..DischargeState::default()
        }
    }

    struct Takt {
        ps: PeakShaving,
        tel: Telemetry,
        known: Option<KnownMaxDischarge>,
        paused: bool,
        last_write: Option<LastWrite>,
        readback_supported: bool,
    }

    impl Takt {
        /// Gesperrt (eigene Rücklesung 0, Sperre vom Leitstand), Bezug 14 kW, SoC 60 % (wie `blockedHarness`).
        fn gesperrt() -> Self {
            Takt {
                ps: ps10k(),
                tel: t_ok(),
                known: Some(own(0.0, Some(3.0))),
                paused: false,
                last_write: Some(lw(0.0, "api_manual_write")),
                readback_supported: true,
            }
        }

        /// Freigabe 4 300 W steht, Rücklesung bestätigt.
        fn frei() -> Self {
            Takt { known: Some(own(4300.0, Some(3.0))), last_write: Some(lw(4300.0, "peak_shaving")), ..Self::gesperrt() }
        }

        fn flow(mut self, import_w: f64, battery_discharge_w: f64) -> Self {
            self.tel.import_w = Some(import_w);
            self.tel.battery_discharge_w = battery_discharge_w;
            self
        }

        fn step(&self, d: &mut DischargeState) -> DischargeAction {
            discharge_step(
                d,
                &DischargeInput {
                    ps: &self.ps,
                    tel: &self.tel,
                    known: self.known.as_ref(),
                    paused: self.paused,
                    cap_w: 10_000.0,
                    last_write: self.last_write.as_ref(),
                    readback_supported: self.readback_supported,
                },
            )
        }
    }

    fn lift(v: f64) -> DischargeAction {
        DischargeAction::Lift { value_w: v }
    }

    #[test]
    fn freigabe_einstieg() {
        // „gesperrt + Bezug 14 kW: nach 2 Takten Freigabe 4 300 W“, „Spitze nur einen Takt lang: keine Freigabe“
        let k = Takt::gesperrt();
        let mut d = DischargeState::default();
        assert_eq!(k.step(&mut d), DischargeAction::None);
        assert_eq!(d.over, 1);
        assert_eq!(k.step(&mut d), lift(4300.0));
        assert_eq!(d.over, 0);
        let mut d = DischargeState { over: 1, ..DischargeState::default() };
        assert_eq!(Takt::gesperrt().flow(10_000.0, 0.0).step(&mut d), DischargeAction::None, "an der Grenze: nicht darüber");
        assert_eq!(d.over, 0, "ein Takt darunter setzt die Entprellung zurück");
        let at = |imp: f64, bd: f64| Takt::gesperrt().flow(imp, bd).step(&mut DischargeState { over: 1, ..DischargeState::default() });
        assert_eq!(at(12_345.0, 0.0), lift(2700.0), "auf 100 W aufgerundet");
        assert_eq!(at(40_000.0, 0.0), lift(10_000.0), "nie über der Wechselrichter-Leistung");
        assert_eq!(at(12_000.0, 500.0), lift(2800.0), "Akku-Entladung zählt zum Bedarf");
        let mut k = Takt::gesperrt().flow(10_001.0, 0.0);
        k.ps.target_w = Some(10_000.0);
        assert_eq!(k.step(&mut DischargeState { over: 1, ..DischargeState::default() }), lift(100.0), "mindestens 100 W");
    }

    #[test]
    fn freigabe_nur_bei_sicherer_sperre() {
        let try_with = |f: &dyn Fn(&mut Takt)| {
            let mut k = Takt::gesperrt();
            f(&mut k);
            k.step(&mut DischargeState { over: 1, ..DischargeState::default() })
        };
        // „Werkseinstellung −1 W (2704 liest 0)“: mehrdeutige 0 ohne eigenen 0-Write zählt nicht
        assert_eq!(try_with(&|k| (k.known, k.last_write) = (Some(poll(0.0, T0, true)), None)), DischargeAction::None);
        assert_eq!(try_with(&|k| k.known = Some(poll(0.0, T0, true))), lift(4300.0), "mit eigenem 0-Write gilt 2704 = 0");
        assert_eq!(try_with(&|k| (k.known, k.last_write) = (Some(poll(0.0, T0, true)), Some(lw(20_000.0, "x")))), DischargeAction::None);
        // „nicht gesperrt (eigener Write 20 000 W)“, „Sperre unbekannt“
        assert_eq!(try_with(&|k| k.known = Some(own(20_000.0, Some(3.0)))), DischargeAction::None);
        assert_eq!(try_with(&|k| k.known = None), DischargeAction::None);
        // „(d) Zähler veraltet“, „(c) SoC am Boden“, „(c) Not-Halt“, Peak Shaving aus
        assert_eq!(try_with(&|k| (k.tel.meter_fresh, k.tel.import_w) = (false, None)), DischargeAction::None);
        assert_eq!(try_with(&|k| (k.tel.soc_ok, k.tel.soc_reason) = (false, Some(SocReason::SocFloor))), DischargeAction::None);
        assert_eq!(try_with(&|k| k.paused = true), DischargeAction::None);
        assert_eq!(try_with(&|k| (k.ps.active, k.ps.reason) = (false, Some(InactiveReason::Disabled))), DischargeAction::None);
        let own_write = KnownMaxDischarge {
            value: 0.0,
            from: KnownFrom::OwnWrite,
            at: T0,
            mono: None,
            tick: None,
            ambiguous_zero: false,
            source: Some("api".into()),
        };
        assert_eq!(try_with(&|k| k.known = Some(own_write.clone())), lift(4300.0), "eigener 0-Write ist eindeutig");
    }

    #[test]
    fn freigabe_anheben_und_rueckkehr() {
        let raise = |v: f64| DischargeAction::Raise { value_w: v };
        // „Freigabe wächst mit, wenn der Bezug trotzdem über der Grenze liegt“
        assert_eq!(Takt::frei().flow(11_000.0, 4300.0).step(&mut lifted()), raise(5600.0));
        assert_eq!(Takt::frei().flow(10_100.0, 3800.0).step(&mut lifted()), DischargeAction::None, "4 200 ≤ 4 300: nicht anheben");
        // „Rückkehr zur Sperre erst nach 6 Takten mit Bedarf < 9 200 W (Hysterese)“
        let k = Takt::frei().flow(4000.0, 5199.0);
        let mut d = lifted();
        for i in 1..DISCHARGE_RELEASE_TICKS {
            assert_eq!(k.step(&mut d), DischargeAction::None);
            assert_eq!(d.under, i);
        }
        assert_eq!(k.step(&mut d), DischargeAction::Restore { reason: RestoreReason::BelowLimit });
        let mut d = DischargeState { under: 5, ..lifted() };
        assert_eq!(Takt::frei().flow(4000.0, 5200.0).step(&mut d), DischargeAction::None, "9 200 W ist nicht darunter");
        assert_eq!(d.under, 0);
        // „ein Takt über dem Band setzt den Rückkehr-Zähler zurück“ (zwischen Band und Grenze ebenso)
        let mut d = DischargeState { under: 3, ..lifted() };
        assert_eq!(Takt::frei().flow(10_000.0, 0.0).step(&mut d), DischargeAction::None);
        assert_eq!(d.under, 0);
        let mut d = DischargeState { under: 3, ..lifted() };
        assert_eq!(Takt::frei().flow(10_001.0, 4300.0).step(&mut d), raise(4700.0));
        assert_eq!(d.under, 0);
    }

    #[test]
    fn freigabe_sofort_zurueck() {
        let restore = |r| DischargeAction::Restore { reason: r };
        let with = |f: &dyn Fn(&mut Takt)| {
            let mut k = Takt::frei();
            f(&mut k);
            k.step(&mut lifted())
        };
        // „(c) Not-Halt während der Freigabe: Sperre (0) wird trotzdem zurückgeschrieben“
        assert_eq!(with(&|k| k.paused = true), restore(RestoreReason::EmergencyStop));
        assert_eq!(
            with(&|k| (k.ps.active, k.ps.reason) = (false, Some(InactiveReason::BetaGateClosed))),
            restore(RestoreReason::Inactive(InactiveReason::BetaGateClosed))
        );
        assert_eq!(with(&|k| (k.ps.active, k.ps.reason) = (false, None)), restore(RestoreReason::Inactive(InactiveReason::Disabled)));
        assert_eq!(
            with(&|k| (k.tel.soc_ok, k.tel.soc_reason) = (false, Some(SocReason::TelemetryFrozen))),
            restore(RestoreReason::Soc(SocReason::TelemetryFrozen))
        );
        assert_eq!(with(&|k| (k.tel.meter_fresh, k.tel.import_w) = (false, None)), restore(RestoreReason::MeterStale));
        // „Rücklesung fällt aus: keine blinde Rückkehr zur Sperre“ → warten
        let mut k = Takt { paused: true, known: None, ..Takt::frei() };
        let mut d = lifted();
        assert_eq!(k.step(&mut d), DischargeAction::None);
        assert_eq!(d.waiting, Some(Waiting::Readback));
        // eigener Write bestätigt nur, wo das Gerät nicht rücklesbar ist
        k.known = Some(KnownMaxDischarge {
            value: 4300.0,
            from: KnownFrom::OwnWrite,
            at: T0,
            mono: None,
            tick: None,
            ambiguous_zero: false,
            source: None,
        });
        assert_eq!(k.step(&mut d), DischargeAction::None);
        k.readback_supported = false;
        assert_eq!(k.step(&mut d), restore(RestoreReason::EmergencyStop));
        assert_eq!(d.waiting, None, "Wartemerker verschwindet");
        // „[563da829 P3] Wartemerker verschwindet, wenn der Rückkehr-Grund entfällt“
        // (14 kW Bezug bei stehender Freigabe 4 300 W: Bedarf − Ziel = 4 300, kein Anheben)
        let mut d = DischargeState { waiting: Some(Waiting::Readback), ..lifted() };
        assert_eq!(Takt::frei().step(&mut d), DischargeAction::None);
        assert_eq!(d.waiting, None);
    }

    #[test]
    fn aenderung_von_aussen() {
        let sup = DischargeAction::Superseded;
        let with = |d: DischargeState, known: KnownMaxDischarge, last: Option<LastWrite>| {
            Takt { known: Some(known), last_write: last, ..Takt::frei() }.step(&mut d.clone())
        };
        let ps_lw = || Some(lw(4300.0, "peak_shaving"));
        // „Betreiber schreibt 2704 selbst während der Freigabe“: jüngster Write nicht von Peak Shaving
        assert_eq!(with(lifted(), own(4300.0, Some(3.0)), Some(lw(4300.0, "api_manual_write"))), sup);
        assert_eq!(with(lifted(), own(4300.0, Some(3.0)), Some(LastWrite { source: None, ..lw(4300.0, "") })), sup);
        // eigene Rücklesung: zählt erst NACH dem Write-Takt, dann ohne Karenz
        assert_eq!(with(lifted(), own(9999.0, Some(2.0)), ps_lw()), DischargeAction::None, "gleicher Takt wie der Write");
        assert_eq!(with(lifted(), own(9999.0, Some(3.0)), ps_lw()), sup, "[563da829] sofort erkannt");
        assert_eq!(with(lifted(), own(9999.0, None), ps_lw()), DischargeAction::None, "Taktnummer null → 0");
        // „[fa328b3a P2] der Wert vor dem Anheben zählt nur in der ersten Lesung danach“
        assert_eq!(with(lifted(), own(0.0, Some(3.0)), ps_lw()), DischargeAction::None);
        assert_eq!(with(lifted(), own(0.0, Some(4.0)), ps_lw()), sup);
        // Toleranz 50 W; −1 nur exakt
        assert_eq!(with(lifted(), own(4350.0, Some(4.0)), ps_lw()), DischargeAction::None);
        assert_eq!(with(lifted(), own(4351.0, Some(4.0)), ps_lw()), sup);
        assert_eq!(with(DischargeState { lifted_w: Some(40.0), ..lifted() }, own(-1.0, Some(4.0)), ps_lw()), sup);
        // Neustart: keine Taktnummer → jede Lesung liegt dahinter, nur der freigegebene Wert ist eigener
        let restart = DischargeState { last_write_tick: None, prev_w: Some(0.0), ..lifted() };
        assert_eq!(with(restart, own(0.0, Some(1.0)), None), sup);
        assert_eq!(with(restart, own(4300.0, Some(1.0)), None), DischargeAction::None);
        // Poll-Punkt: 10 s Karenz ab dem eigenen Write
        assert_eq!(with(lifted(), poll(9999.0, T0 - 3000.0 + 10_000.0, false), ps_lw()), DischargeAction::None);
        assert_eq!(with(lifted(), poll(9999.0, T0 - 3000.0 + 10_001.0, false), ps_lw()), sup);
        assert_eq!(
            with(DischargeState { last_write_at: None, ..lifted() }, poll(9999.0, 10_001.0, false), ps_lw()),
            sup,
            "ohne Write-Zeit: 0 + 10 s"
        );
    }

    /// Christins Regel: im Not-Halt nie eine eigene Freigabe oder Anhebung – höchstens die eigene Freigabe zurück.
    #[test]
    fn not_halt_nie_freigabe_oder_anheben() {
        for (name, base) in [("gesperrt", Takt::gesperrt as fn() -> Takt), ("frei", Takt::frei)] {
            for phase in [Phase::Idle, Phase::Lifted] {
                for import_w in [0.0, 9_000.0, 14_000.0, 40_000.0] {
                    for over in 0..3 {
                        let k = Takt { paused: true, ..base() }.flow(import_w, 0.0);
                        let mut d = DischargeState { phase, over, ..lifted() };
                        let a = k.step(&mut d);
                        assert!(
                            matches!(
                                a,
                                DischargeAction::None
                                    | DischargeAction::Superseded
                                    | DischargeAction::Restore { reason: RestoreReason::EmergencyStop }
                            ),
                            "{name} {phase:?} {import_w} {over}: {a:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn zustand_aus_node_json() {
        let d = DischargeState::from_json(Some(
            &json!({"phase": "lifted", "liftedW": null, "over": "2", "under": -1, "waiting": "readback", "lastWriteTick": 5}),
        ));
        assert_eq!(d.phase, Phase::Lifted);
        assert_eq!((d.over, d.under, d.waiting), (2, 0, Some(Waiting::Readback)));
        assert_eq!((d.lifted_w, d.prev_w, d.last_write_tick), (Some(0.0), None, Some(5.0)), "null → 0, fehlt → None");
        assert_eq!(DischargeState::from_json(Some(&json!({"phase": "irgendwas"}))).phase, Phase::Idle);
        assert_eq!(LastWrite::from_json(Some(&json!(0))), None);
        assert_eq!(
            LastWrite::from_json(Some(&json!({"value": null, "source": 7}))).map(|l| (l.value, l.source)),
            Some((None, Some("7".into())))
        );
    }

    // --- bekannte Entladegrenze ---

    fn known(vic: Value, ctrl: Value, last: Option<Value>, cfg: Value) -> Option<KnownMaxDischarge> {
        let mut vic = vic;
        if vic.get("fieldUpdatedAt").is_none() {
            vic["fieldUpdatedAt"] = json!({});
        }
        let st = json!({"victron": vic, "ctrl": ctrl, "schedule": {"lastWrite": last.map_or_else(|| json!({}), |l| json!({"maxDischargeW": l}))}});
        known_max_discharge_w(&MaxDischargeView::from_json(Some(&st), Some(&cfg)), T0)
    }

    fn rb(value: Value, extra: Value) -> Value {
        let mut r = json!({"value": value, "at": T0 - 1000.0, "tick": 7, "error": null, "ambiguousZero": false});
        if let (Some(r), Value::Object(e)) = (r.as_object_mut(), extra) {
            r.extend(e);
        }
        json!({"_peakShaving": {"readback": r}})
    }

    fn short(k: Option<KnownMaxDischarge>) -> Option<(f64, &'static str, f64, bool)> {
        k.map(|k| (k.value, k.from.as_str(), k.at, k.ambiguous_zero))
    }

    #[test]
    fn bekannte_entladegrenze_wie_node() {
        let pt = |v: Value, age: f64| json!({"maxDischargeW": v, "fieldUpdatedAt": {"maxDischargeW": T0 - age}});
        assert_eq!(short(known(pt(json!(4300), 2000.0), json!({}), None, json!({}))), Some((4300.0, "readback", T0 - 2000.0, false)));
        assert_eq!(
            short(known(pt(json!(4300), 90_000.0), json!({}), None, json!({}))),
            Some((4300.0, "readback", T0 - 90_000.0, false)),
            "Alter == Höchstalter"
        );
        assert_eq!(
            short(known(pt(json!(0), 2000.0), json!({}), None, json!({}))),
            Some((0.0, "readback", T0 - 2000.0, true)),
            "2704-0 mehrdeutig"
        );
        assert_eq!(short(known(pt(json!(""), 2000.0), json!({}), None, json!({}))), Some((0.0, "readback", T0 - 2000.0, true)), "'' → 0");
        // mehrdeutige 0 weicht der eindeutigen eigenen Rücklesung, nicht einer mehrdeutigen
        assert_eq!(
            short(known(pt(json!(0), 2000.0), rb(json!(-1), json!({})), None, json!({}))),
            Some((-1.0, "own_readback", T0 - 1000.0, false))
        );
        assert_eq!(
            short(known(pt(json!(0), 2000.0), rb(json!(0), json!({"ambiguousZero": true})), None, json!({}))),
            Some((0.0, "readback", T0 - 2000.0, true))
        );
        // eindeutig über MQTT oder 2720 als int32 mit zwei Registern (`readType` ohne Groß/klein)
        assert_eq!(
            short(known(pt(json!(0), 2000.0), rb(json!(-1), json!({})), None, json!({"victron": {"transport": "mqtt"}}))).map(|k| k.3),
            Some(false)
        );
        let p2720 = |q: u32| json!({"points": {"maxDischargeW": {"address": 2720, "readType": "INT32", "quantity": q}}});
        assert_eq!(
            short(known(pt(json!(0), 2000.0), rb(json!(-1), json!({})), None, p2720(2))).map(|k| (k.1, k.3)),
            Some(("readback", false))
        );
        assert_eq!(short(known(pt(json!(0), 2000.0), json!({}), None, p2720(1))).map(|k| k.3), Some(true), "nur oberes Wort");
        // Poll-Punkt veraltet oder mit Fehler → eigene Rücklesung
        assert_eq!(short(known(pt(json!(4300), 90_001.0), rb(json!(5000), json!({})), None, json!({}))).map(|k| k.1), Some("own_readback"));
        let mut err = pt(json!(4300), 2000.0);
        err["errors"] = json!({"maxDischargeW": "x"});
        assert_eq!(short(known(err, rb(json!(5000), json!({})), None, json!({}))).map(|k| k.1), Some("own_readback"));
        // eigene Rücklesung gescheitert oder zu alt → eigener Write
        let api0 = Some(json!({"value": 0, "at": T0 - 9000.0, "source": "api"}));
        assert_eq!(
            short(known(json!({}), rb(json!(5000), json!({"error": "timeout"})), api0.clone(), json!({}))),
            Some((0.0, "own_write", T0 - 9000.0, false))
        );
        assert_eq!(short(known(json!({}), rb(json!(5000), json!({"at": T0 - 90_001.0})), api0, json!({}))).map(|k| k.1), Some("own_write"));
        assert_eq!(short(known(json!({}), rb(json!(null), json!({})), None, json!({}))).map(|k| k.0), Some(0.0), "Number(null) = 0");
        assert_eq!(known(json!({}), rb(json!(5000), json!({"tick": null})), None, json!({})).and_then(|k| k.tick), None);
        assert_eq!(known(json!({}), json!({}), Some(json!({"value": null, "at": 5})), json!({})), None);
        let k = known(json!({}), json!({}), Some(json!({"value": "300", "source": "api"})), json!({}));
        assert_eq!(k.map(|k| (k.value, k.at, k.source)), Some((300.0, 0.0, Some("api".into()))), "at fehlt → 0");
        assert_eq!(known_max_discharge_w(&MaxDischargeView::from_json(Some(&json!({})), None), T0), None);
    }

    // test/peak-shaving-peaks.test.js „decodeMaxDischargeRaw: Victron-2704-Rohwerte wie beim Schreiben“ + Grenzen
    #[test]
    fn rohwert_wie_node() {
        let conf = RawDecode::from_json(Some(&json!({"scale": 10, "offset": 0, "rawSentinels": [0], "rawSentinelMap": {"-1": 32767}})));
        let dec = |r: f64| decode_max_discharge_raw(r, &conf);
        assert_eq!(
            (dec(0.0), dec(430.0), dec(32767.0), dec(65535.0), dec(f64::NAN)),
            (Some(0.0), Some(4300.0), Some(-1.0), Some(-1.0), None)
        );
        assert_eq!(dec(32768.0), Some(-327_680.0), "über 0x7fff vorzeichenbehaftet");
        assert_eq!(dec(-1.0), Some(-1.0));
        assert!(dec(-0.0).is_some_and(|x| x.to_bits() == (-0.0f64).to_bits()), "Sentinel liefert r selbst (−0)");
        assert_eq!(decode_max_discharge_raw(32767.0, &RawDecode::from_json(Some(&json!({"scale": 10})))), Some(327_670.0));
        assert_eq!(
            decode_max_discharge_raw(5.0, &RawDecode::from_json(Some(&json!({"rawSentinelMap": [7, 5]})))),
            Some(1.0),
            "Liste: Index"
        );
        let order = RawDecode::from_json(Some(&json!({"rawSentinelMap": {"b": 5, "2": 5, "1": 5}})));
        assert_eq!(decode_max_discharge_raw(5.0, &order), Some(1.0), "JS-Schlüsselreihenfolge");
        assert_eq!(
            decode_max_discharge_raw(-0.0, &RawDecode::from_json(None)).map(f64::to_bits),
            Some(0.0f64.to_bits()),
            "−0 · 1 + 0 = +0"
        );
        assert_eq!(decode_max_discharge_raw(3.0, &RawDecode::from_json(Some(&json!({"scale": "2", "offset": 0.5})))), Some(6.5));
        assert_eq!(decode_max_discharge_raw(3.0, &RawDecode::from_json(Some(&json!({"scale": null})))), Some(3.0), "null ?? 1");
    }

    // test/peak-shaving-peaks.test.js + Sommerzeit-Beginn, Schaltjahr, Monatswechsel in Ortszeit
    #[test]
    fn zeitraeume_wie_node() {
        let at = |iso: &str| {
            let ms =
                crate::tz::days_from_civil(iso[0..4].parse().unwrap_or(0), iso[5..7].parse().unwrap_or(0), iso[8..10].parse().unwrap_or(0))
                    as f64
                    * DAY_MS
                    + iso[11..13].parse::<f64>().unwrap_or(0.0) * HOUR_MS
                    + iso[14..16].parse::<f64>().unwrap_or(0.0) * 60_000.0
                    + iso[17..19].parse::<f64>().unwrap_or(0.0) * 1000.0
                    + iso[20..23].parse::<f64>().unwrap_or(0.0);
            let p = peak_periods(ms).expect("gültige Zeit");
            [p.month.start, p.month.end, p.year.start, p.year.end]
        };
        let z = "Z";
        let s = |v: [&str; 4]| v.map(|x| format!("{x}.000{z}"));
        assert_eq!(
            at("2026-10-26T10:00:00.000"),
            s(["2026-09-30T22:00:00", "2026-10-31T23:00:00", "2025-12-31T23:00:00", "2026-12-31T23:00:00"]),
            "Sommer → Winter"
        );
        assert_eq!(
            at("2026-12-31T23:30:00.000"),
            s(["2026-12-31T23:00:00", "2027-01-31T23:00:00", "2026-12-31T23:00:00", "2027-12-31T23:00:00"]),
            "Silvester"
        );
        assert_eq!(
            at("2026-03-29T00:30:00.000"),
            s(["2026-02-28T23:00:00", "2026-03-31T22:00:00", "2025-12-31T23:00:00", "2026-12-31T23:00:00"]),
            "Winter → Sommer"
        );
        assert_eq!(at("2026-03-31T22:30:00.000")[0], "2026-03-31T22:00:00.000Z", "01.04. 00:30 MESZ");
        assert_eq!(at("2028-02-15T12:00:00.000")[1], "2028-02-29T23:00:00.000Z", "Schaltjahr");
        assert_eq!(at("2026-07-31T22:30:00.000")[0], "2026-07-31T22:00:00.000Z");
        assert_eq!(at("2026-07-31T21:59:59.999")[0], "2026-06-30T22:00:00.000Z");
        assert_eq!(at("2026-12-31T22:59:59.999")[2], "2025-12-31T23:00:00.000Z");
        assert_eq!(at("1970-01-01T00:00:00.000")[0], "1969-12-31T23:00:00.000Z");
        assert_eq!(peak_periods(f64::NAN), None, "Node: RangeError");
        assert_eq!(peak_periods(9e15), None);
    }
}
