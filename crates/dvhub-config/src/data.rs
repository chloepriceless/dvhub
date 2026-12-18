//! Aus Node erzeugte Daten (`data/`, siehe `data/SOURCE.txt` und `tools/node-oracle/export-data.mjs`):
//! Vorgaben (`createDefaultConfig()`), Felddefinitionen, Konstanten, Zeitzonen.

use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Eine Felddefinition, soweit `sanitizeRawConfig` sie liest.
#[derive(Debug, Clone, Deserialize)]
pub struct FieldDef {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub empty: Option<String>,
    #[serde(default)]
    pub options: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct Constants {
    #[serde(rename = "REDACTED")]
    pub redacted: String,
    pub redacted_paths: Vec<String>,
    pub provider_names: Vec<String>,
    pub price_bases: Vec<String>,
}

const DEFAULTS_JSON: &str = include_str!("../data/defaults.json");
const FIELDS_JSON: &str = include_str!("../data/fields.json");
const CONSTANTS_JSON: &str = include_str!("../data/constants.json");
const TIMEZONES_JSON: &str = include_str!("../data/timezones.json");
/// Herkunft der Daten (Commit der Node-Referenz).
pub const SOURCE_TXT: &str = include_str!("../data/SOURCE.txt");

#[allow(clippy::expect_used)]
fn parse<T: serde::de::DeserializeOwned>(name: &str, text: &str) -> T {
    // Eingebettete, erzeugte Daten: ein Fehler ist ein Baufehler, kein Laufzeitfall.
    serde_json::from_str(text).unwrap_or_else(|e| panic!("data/{name} ungültig: {e}"))
}

/// `createDefaultConfig()` (frische Kopie je Aufruf, wie in Node).
pub fn defaults() -> Value {
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| {
        let mut v: Value = parse("defaults.json", DEFAULTS_JSON);
        crate::js::normalize_numbers(&mut v);
        v
    })
    .clone()
}

/// Felder, die es nur in Rust gibt (nicht aus Node erzeugt, deshalb nicht in `fields.json`, das
/// `tools/node-oracle/export-data.mjs` überschreibt). Ohne Vorgabewert in `defaults.json`: fehlt das Feld, bleibt
/// alles wie in Node.
/// - `optimizer.eosReserveSocPct` (0–100), `optimizer.eosReserveWindows` (Liste `{start, end, dayOfWeek?, month?,
///   date?, value?}`, höchstens 64, Reihenfolge = Vorrang): Reserve des OHMRAKEL-Kerns für ungeplanten Verbrauch
///   (Abweichung A-P09-2). `value` = eigener Prozentwert des Fensters, `month` 1–12, `date` YYYY-MM-DD. Leer/ungültig →
///   Feld bzw. Fenster weg (mit Warnung).
/// - `optimizer.eosReserveMode`: `soft` (weich, Vorgabe auch ohne das Feld) oder `window` (feste Untergrenze im Fenster);
///   wirkt nur mit `eosReserveSocPct` (A-P09-46).
/// - `optimizer.eosReserveValueCtKwh`: optionaler Wert der weichen Reserve in ct/kWh. Fehlt = automatisch.
/// - `optimizer.eosExportForPvRoom`: bei fester Vergütung aus dem Akku einspeisen, damit die Mittagsspitze Platz hat
///   (A-P09-40). Fehlt = an (Christin 13.12.2026); wirkt nur mit `allowGridDischarge`. Keine Oberfläche.
/// - `optimizer.eosChargeEqualizeCtKwh` (0–5): Netzladen gleichmäßig verteilen, wo die Viertelstundenpreise höchstens so
///   viele ct/kWh auseinander liegen (OHMRAKEL-Kern, nach der Suche). Fehlt = 0 = aus (Opt-in, Vorschlag 0,5; 18.12.2026).
/// - `userEnergyPricing.timeBands` (Liste `{id, label, start, end, priceCtKwh, days?, months?}`, auch je
///   `periods[]`): zeitvariabler Festpreis (Octopus Heat/Go), nur im Modus `fixed`, höchstens 24 (A-P14-22).
const RUST_FIELDS_JSON: &str = r#"[
  {"path": "optimizer.eosReserveSocPct", "type": "number", "min": 0, "max": 100},
  {"path": "optimizer.eosReserveMode", "type": "select", "options": ["soft", "window"]},
  {"path": "optimizer.eosReserveValueCtKwh", "type": "number", "min": 0},
  {"path": "optimizer.eosReserveWindows", "type": "array"},
  {"path": "optimizer.eosExportForPvRoom", "type": "boolean"},
  {"path": "optimizer.eosChargeEqualizeCtKwh", "type": "number", "min": 0, "max": 5},
  {"path": "userEnergyPricing.timeBands", "type": "array"}
]"#;

/// `FIELD_DEFINITIONS` in Node-Reihenfolge, danach die Rust-eigenen Felder.
pub fn fields() -> &'static [FieldDef] {
    static V: OnceLock<Vec<FieldDef>> = OnceLock::new();
    V.get_or_init(|| {
        let mut v: Vec<FieldDef> = parse("fields.json", FIELDS_JSON);
        v.extend(parse::<Vec<FieldDef>>("RUST_FIELDS_JSON", RUST_FIELDS_JSON));
        v
    })
}

pub fn constants() -> &'static Constants {
    static V: OnceLock<Constants> = OnceLock::new();
    V.get_or_init(|| parse("constants.json", CONSTANTS_JSON))
}

/// Zeitzonen-Namen (klein geschrieben), die `Intl.DateTimeFormat` annimmt.
pub fn timezones_lower() -> &'static HashSet<String> {
    static V: OnceLock<HashSet<String>> = OnceLock::new();
    V.get_or_init(|| {
        let list: Vec<String> = parse("timezones.json", TIMEZONES_JSON);
        list.into_iter().map(|s| s.to_lowercase()).collect()
    })
}

/// Kanonische Schreibweise eines Zeitzonen-Namens aus der mitgelieferten Tabelle (`europe/london` → `Europe/London`).
pub fn canonical_timezone(name: &str) -> Option<String> {
    static V: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    let m = V.get_or_init(|| {
        let list: Vec<String> = parse("timezones.json", TIMEZONES_JSON);
        list.into_iter().map(|s| (s.to_lowercase(), s)).collect()
    });
    m.get(&name.to_lowercase()).cloned()
}
