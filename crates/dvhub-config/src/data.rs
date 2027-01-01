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
        for (group, key, n) in RUST_DEFAULTS {
            v[*group][*key] = Value::from(*n);
        }
        v
    })
    .clone()
}

/// Vorgaben, die in Rust anders sind als in Node (`defaults.json` wird aus Node erzeugt): Gruppe, Feld, Wert.
/// - `optimizer.eosGridHoldMarginW`: beim Halten trägt der Akku 50 W der Last statt 300 W.
pub const RUST_DEFAULTS: &[(&str, &str, i64)] = &[("optimizer", "eosGridHoldMarginW", 50)];

/// Felder, die es nur in Rust gibt (nicht aus Node erzeugt, deshalb nicht in `fields.json`, das
/// `tools/node-oracle/export-data.mjs` überschreibt). Ohne Vorgabewert in `defaults.json`: fehlt das Feld, bleibt
/// alles wie in Node.
/// - `optimizer.eosReserveSocPct` (0–100), `optimizer.eosReserveWindows` (Liste `{start, end, dayOfWeek?, month?,
///   date?, value?}`, höchstens 64, Reihenfolge = Vorrang): Reserve des OHMRAKEL-Kerns für ungeplanten Verbrauch
///   (Abweichung A-P09-2). `value` = eigener Prozentwert des Fensters, `month` 1–12, `date` YYYY-MM-DD. Leer/ungültig →
///   Feld bzw. Fenster weg (mit Warnung).
/// - `optimizer.eosReserveMode`: `soft` (weich, Vorgabe auch ohne das Feld), `window` (feste Untergrenze im Fenster) oder
///   `load_margin` (Aufschlag auf die Lastprognose vor jedem Fenster, EOS #1761, A-P09-52); wirkt nur mit
///   `eosReserveSocPct` (A-P09-46).
/// - `optimizer.eosReserveValueCtKwh`: optionaler Wert der weichen Reserve in ct/kWh. Fehlt = automatisch.
/// - (`optimizer.eosExportForPvRoom` gibt es nicht mehr: Platz schaffen, A-P09-40, ist seit 20.12.2026 durch die PV-Ladegrenze des
///   Planers #1692 ersetzt. Alte Configs mit dem Schlüssel bleiben gültig, er wird ignoriert.)
/// - `userEnergyPricing.timeBands` (Liste `{id, label, start, end, priceCtKwh, days?, months?}`, auch je
///   `periods[]`): zeitvariabler Festpreis (Octopus Heat/Go), nur im Modus `fixed`, höchstens 24 (A-P14-22).
/// - `forecast.pv.fogMode`: `auto` (Vorgabe auch ohne das Feld) oder `off`: Nebelmodus der PV-Prognose (A-P13-51).
/// - `userEnergyPricing.dynamicComponents.energyMarkupPct` (0–100, auch je `periods[]`): Aufschlag auf den Börsenpreis
///   in Prozent beim eigenen dynamischen Tarif. Fehlt = 0.
/// - `optimizer.tariff.feedInCtKwh` (0–100): feste Einspeisevergütung für Planer und Historie. Fehlt sie, rechnet der Planer mit
///   7,78 ct und die Historie mit dem Börsenpreis.
/// - `optimizer.tariff.feedInValidFrom` (JJJJ-MM-TT): ab wann die Historie den Satz benutzt. Fehlt = immer.
/// - `foxess.controlEnabled` und `foxess.alleinigerSteuerer`: die zwei Schalter der FoxESS-Akkusteuerung (Beta, Treiber `foxess-h1`,
///   Profil `foxess-h1-steuerung`), beide ab Werk aus. Typ `strictBoolean`: beim Laden wird alles außer einem echten JSON-`true` zu
///   `false` (keine Node-Wandlung von "ja"/1/Text). Der Treiber schreibt nur, wenn beide an sind.
/// - `lgEss.*`: LG ESS Home über HTTPS (Beta, Treiber `lg-ess-home-http`): `controlEnabled` (Schalter) und
///   `alleinigerSteuerer` (Bestätigung, dass kein anderes Energiemanagement und keine App-Automatik den Akku steuert), beide Typ
///   `strictBoolean` und ab Werk aus: ohne beide echten `true` liest und schreibt der Treiber nichts über HTTPS; `password` (Geheimnis, siehe [`RUST_REDACTED_PATHS`]), `httpsPort`
///   (Vorgabe 443), `certSha256` (Fingerabdruck des Gerätezertifikats; leer = beim ersten Kontakt merken), `chargeSocPct`
///   (Ladeziel beim Netzladen, 20–100, Vorgabe 95). Keine Vorgabewerte.
/// - `sma.controlEnabled`: Schalter der SMA-Akkusteuerung (Beta, Treiber `sma-speedwire`, Profil
///   `sma-speedwire-steuerung`). Fehlt = aus: ohne ein ausdrückliches `true` schreibt der Treiber nie. Typ `strictBoolean`: beim Laden
///   wird alles außer einem echten JSON-`true` zu `false` (keine Node-Wandlung von "ja"/1/Text).
/// - `sma.alleinigerSteuerer`: Bestätigung des Betreibers, dass kein anderes Energiemanagement den SMA-Akku steuert
///   (zweiter Schalter, ebenfalls `strictBoolean`). Erst beide echten `true` geben Writes frei.
/// - `goodwe.controlEnabled`: Schalter der GoodWe-Akkusteuerung (Beta, Treiber `goodwe-et`), `strictBoolean`, ab Werk aus: Manche
///   Geräte bleiben stehen, sobald DVhub nach einem Write ausfällt.
const RUST_FIELDS_JSON: &str = r#"[
  {"path": "optimizer.eosReserveSocPct", "type": "number", "min": 0, "max": 100},
  {"path": "optimizer.eosReserveMode", "type": "select", "options": ["soft", "window", "load_margin"]},
  {"path": "optimizer.eosReserveValueCtKwh", "type": "number", "min": 0},
  {"path": "optimizer.eosReserveWindows", "type": "array"},
  {"path": "userEnergyPricing.timeBands", "type": "array"},
  {"path": "forecast.pv.fogMode", "type": "select", "options": ["auto", "off"]},
  {"path": "userEnergyPricing.dynamicComponents.energyMarkupPct", "type": "number", "min": 0, "max": 100},
  {"path": "optimizer.tariff.feedInCtKwh", "type": "number", "min": 0, "max": 100},
  {"path": "optimizer.tariff.feedInValidFrom", "type": "date", "empty": "delete"},
  {"path": "foxess.controlEnabled", "type": "strictBoolean"},
  {"path": "foxess.alleinigerSteuerer", "type": "strictBoolean"},
  {"path": "lgEss.controlEnabled", "type": "strictBoolean"},
  {"path": "lgEss.alleinigerSteuerer", "type": "strictBoolean"},
  {"path": "lgEss.password", "type": "password"},
  {"path": "lgEss.httpsPort", "type": "number", "min": 1, "max": 65535},
  {"path": "lgEss.certSha256", "type": "text"},
  {"path": "lgEss.chargeSocPct", "type": "number", "min": 20, "max": 100},
  {"path": "sma.controlEnabled", "type": "strictBoolean"},
  {"path": "sma.alleinigerSteuerer", "type": "strictBoolean"},
  {"path": "goodwe.controlEnabled", "type": "strictBoolean"}
]"#;

/// Geheimnis-Pfade, die es nur in Rust gibt (hinter `REDACTED_PATHS` aus Node; `constants.json` wird erzeugt und bleibt
/// unberührt). Gleiche Behandlung wie die Node-Pfade: geschwärzt, in der Sicherung verschlüsselt, beim Adresswechsel verworfen.
pub const RUST_REDACTED_PATHS: &[&str] = &["lgEss.password"];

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
    V.get_or_init(|| {
        let mut c: Constants = parse("constants.json", CONSTANTS_JSON);
        c.redacted_paths.extend(RUST_REDACTED_PATHS.iter().map(|p| (*p).to_string()));
        c
    })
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
