//! Ungültige Werte (T9-1/T13-1): Speichern lehnt sie ab, Laden bereinigt sie sichtbar. Schutzgrenzen fallen beim Laden
//! nie auf „keine Grenze“ bzw. „offen“: außerhalb des Bereichs gilt der nächste erlaubte Wert, unlesbar der strengste.
//! Abweichung von Node (dort: Feld gelöscht, Warnung beim Speichern verworfen), siehe `docs/ABWEICHUNGEN.md` A21.

use crate::data::FieldDef;
use crate::js::{self, is_empty_str, nullish, num, to_js_string, to_number, truthy};
use serde_json::{Map, Value, json};

/// Ein ungültiger Wert der Eingabe.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    /// Pfad in der Konfiguration (`peakShaving.gridImportLimitW`).
    pub path: String,
    /// Eingegebener Wert, nur bei Zahl- und Auswahlfeldern (nie ein Geheimnis).
    pub value: Option<Value>,
    /// Grund aus der Bereinigung (englischer Kurztext wie in `warnings`).
    pub reason: String,
    /// Schutzgrenze: beim Laden durch einen strengeren Ersatzwert erhalten.
    pub protected: bool,
}

impl Violation {
    /// Aus einer Warnung `pfad: grund` bzw. `config.pfad (…) grund`.
    pub(crate) fn from_warning(w: &str) -> Self {
        let end = w.find([':', ' ']).unwrap_or(w.len());
        let (path, rest) = w.split_at(end);
        Self {
            path: path.strip_prefix("config.").unwrap_or(path).to_string(),
            value: None,
            reason: rest.trim_start_matches([':', ' ']).to_string(),
            protected: false,
        }
    }
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)
    }
}

/// Warnungen der Sondersanierer, bei denen nichts verloren geht oder der Wegfall gewollt ist.
pub(crate) fn is_loss(warning: &str) -> bool {
    const HARMLESS: &[&str] = &[
        "please check",
        "time bands only apply to mode fixed",
        "kept as is",
        // Geleert bzw. ausdrücklich abgeschaltet (`httpsPort: 0`).
        " (null) is not a valid",
        " (\"\") is not a valid",
        "config.httpsPort (0) ",
    ];
    !HARMLESS.iter().any(|k| warning.contains(k))
}

/// Zahlfelder, die schützen. `true` = Obergrenze ohne Vorgabewert (unlesbar → strengster Wert); `false` = Untergrenze
/// des Ladestands mit Vorgabewert (unlesbar → Vorgabe).
const PROTECTED_NUMBERS: &[(&str, bool)] = &[
    ("gridConnection.limitKw", true),
    ("gridConnection.phaseLimitA", true),
    ("peakShaving.gridImportLimitW", true),
    ("feedInCap.watts", true),
    ("feedInCap.percent", true),
    ("optimizer.hardFloorSocPct", false),
    ("schedule.manualOverrideMinSocPct", false),
    ("schedule.smallMarketAutomation.minSocPct", false),
    ("multiGx.minSocPct", false),
    ("peakShaving.minSocPct", false),
];

/// Abschnitte mit Schutzgrenzen: ein fremder Typ darf sie nicht unbemerkt auflösen.
pub(crate) const PROTECTED_SECTIONS: &[&str] = &["security", "gridConnection", "peakShaving", "feedInCap"];

const LAN_TRUST: &str = "security.lanTrust";
const FEED_IN_MODE: &str = "feedInCap.mode";

pub(crate) fn is_protected(path: &str) -> bool {
    path == LAN_TRUST || path == FEED_IN_MODE || PROTECTED_NUMBERS.iter().any(|(p, _)| *p == path)
}

/// Ersatzwert einer geschützten Zahl beim Laden; `None` = kein Schutzfeld bzw. die Vorgabe schützt.
pub(crate) fn number_fallback(field: &FieldDef, cur: Option<&Value>) -> Option<Value> {
    let (_, limit) = PROTECTED_NUMBERS.iter().find(|(p, _)| *p == field.path)?;
    let (lo, hi) = (field.min?, field.max?);
    let mut n = to_number(cur);
    if !n.is_finite()
        && let Some(Value::String(s)) = cur
    {
        n = to_number(Some(&Value::String(s.replace(',', ".")))); // „29,5“
    }
    if n.is_finite() { Some(num(n.clamp(lo, hi))) } else { limit.then(|| num(lo)) }
}

/// Ersatzwert einer geschützten Auswahl beim Laden.
pub(crate) fn select_fallback(raw: &Map<String, Value>, field: &FieldDef, cur: Option<&Value>) -> Option<Value> {
    let text = if nullish(cur) { String::new() } else { js::trim(&to_js_string(cur)).to_lowercase() };
    let same = field.options.iter().flatten().find(|o| o.as_str() == Some(text.as_str()) && !text.is_empty()).cloned();
    match field.path.as_str() {
        LAN_TRUST => Some(same.unwrap_or_else(|| strict_lan_trust(raw))),
        FEED_IN_MODE => Some(same.unwrap_or_else(|| {
            let has = |k: &str| {
                let v = raw.get("feedInCap").and_then(|c| c.get(k));
                !nullish(v) && !is_empty_str(v)
            };
            json!(if has("watts") {
                "watts"
            } else if has("percent") {
                "pct"
            } else {
                "pct60"
            })
        })),
        _ => None,
    }
}

/// Strengste Stufe, mit der die Box noch erreichbar ist: ohne API-Token ließe `strict` niemanden mehr hinein, dann nur
/// Lesen (`restricted`).
pub(crate) fn strict_lan_trust(raw: &Map<String, Value>) -> Value {
    json!(if truthy(raw.get("apiToken")) { "strict" } else { "restricted" })
}
