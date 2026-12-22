//! Kachel-Heuristik der Familienansicht – `services/family/tile-meta.js` @84694cce (rein, ohne Seiteneffekte).
//!
//! Einheit (bevorzugt) bzw. Topic → Symbol + Akzentfarbe; ausdrücklich gesetzte `icon`/`color` gewinnen je Feld.
//! Node nutzt das Modul nur in Tests und im Browser (`family.js`/`integrations.js` tragen dieselbe Tabelle); Rust
//! führt es für Prüfwerte und Nutzer im Server.

use serde_json::Value;

const FALLBACK: (&str, &str) = ("📡", "#78909c");

/// `RULES`: erst alle Einheiten-Regeln, dann die Topic-Regeln (erster Treffer gewinnt).
const UNIT_RULES: &[(&[&str], &str, &str)] = &[
    (&["w", "kw", "mw"], "⚡", "#F7B731"),
    (&["wh", "kwh"], "🔋", "#26de81"),
    (&["°c", "°f", "c", "k"], "🌡️", "#ff6b6b"),
    (&["%"], "💧", "#4b7bec"),
    (&["v", "a", "hz"], "🔌", "#22d3ee"),
    (&["ct", "ct/kwh", "eur", "€"], "💡", "#fd9644"),
    (&["lx", "lux"], "💡", "#F7B731"),
    (&["ppm", "µg/m³"], "💨", "#4b7bec"),
];
const TOPIC_RULES: &[(&[&str], &str, &str)] = &[(&["tesla", "car", "ev"], "🚗", "#a55eea"), (&["temp", "klima"], "🌡️", "#ff6b6b")];

/// `String(x || '')`.
fn str_or_empty(v: Option<&Value>) -> String {
    match v {
        Some(x) if dvhub_config::js::truthy(Some(x)) => dvhub_config::js::to_js_string(Some(x)),
        _ => String::new(),
    }
}

fn auto_meta(tile: &Value) -> (&'static str, &'static str) {
    let unit = dvhub_config::js::trim(&str_or_empty(tile.get("unit"))).to_lowercase();
    let topic = str_or_empty(tile.get("topic")).to_lowercase();
    if !unit.is_empty()
        && let Some(r) = UNIT_RULES.iter().find(|r| r.0.contains(&unit.as_str()))
    {
        return (r.1, r.2);
    }
    if let Some(r) = TOPIC_RULES.iter().find(|r| r.0.iter().any(|t| topic.contains(t))) {
        return (r.1, r.2);
    }
    FALLBACK
}

fn explicit(tile: &Value, k: &str) -> Option<String> {
    tile.get(k).and_then(Value::as_str).filter(|s| !dvhub_config::js::trim(s).is_empty()).map(str::to_string)
}

/// `resolveTileIconColor(tile)` → `(icon, color)`.
pub fn resolve_tile_icon_color(tile: &Value) -> (String, String) {
    let (ai, ac) = auto_meta(tile);
    (explicit(tile, "icon").unwrap_or_else(|| ai.into()), explicit(tile, "color").unwrap_or_else(|| ac.into()))
}

/// `isPowerUnit(unit)`: W/kW/MW, Groß-/Kleinschreibung egal.
pub fn is_power_unit(unit: Option<&Value>) -> bool {
    matches!(dvhub_config::js::trim(&str_or_empty(unit)).to_lowercase().as_str(), "w" | "kw" | "mw")
}
