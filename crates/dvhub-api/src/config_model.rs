//! Teile von `config-model.js` @84694cce, die die Konfig-Routen brauchen und nicht in `dvhub-config` (Laden/
//! Speichern) liegen: `getConfigDefinition`, `collectChangedPaths`, `detectRestartRequired`; dazu aus
//! `routes-api.js` `ALLOWED_CONFIG_ROOTS`, `validateApiTokenStrength`, `configChangeNeedsEosReplan`.

use serde_json::Value;
use std::sync::OnceLock;

const DEFINITION_JSON: &str = include_str!("../data/config-definition.json");

fn data() -> &'static Value {
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| {
        // Eingebettete, erzeugte Daten (tools/node-oracle/config-definition.mjs): ein Fehler ist ein Baufehler.
        let mut v: Value = serde_json::from_str(DEFINITION_JSON).unwrap_or_else(|e| panic!("data/config-definition.json: {e}"));
        dvhub_config::js::normalize_numbers(&mut v);
        v
    })
}

/// `getConfigDefinition()` (frische Kopie).
pub fn config_definition() -> Value {
    data()["definition"].clone()
}

/// `ALLOWED_CONFIG_ROOTS`.
pub fn is_allowed_config_root(k: &str) -> bool {
    data()["allowedConfigRoots"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(k)))
}

/// `restartSensitivePrefixes`.
pub fn restart_sensitive_prefixes() -> Vec<String> {
    data()["definition"]["restartSensitivePrefixes"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn is_plain(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_)))
}

/// `collectChangedPaths(prev, next)`.
pub fn collect_changed_paths(prev: Option<&Value>, next: Option<&Value>, prefix: &str) -> Vec<String> {
    if dvhub_config::js::strict_eq(prev, next) && !matches!(prev, Some(Value::Object(_) | Value::Array(_))) {
        return Vec::new();
    }
    if !is_plain(prev) || !is_plain(next) {
        // Zwei verschiedene Objekte/Arrays sind in JS nie `===`; gleiche Skalare schon (oben).
        return if prefix.is_empty() { Vec::new() } else { vec![prefix.to_string()] };
    }
    let (p, n) = (prev.and_then(Value::as_object), next.and_then(Value::as_object));
    let mut keys: Vec<&String> = Vec::new();
    for k in p.into_iter().flat_map(|m| m.keys()).chain(n.into_iter().flat_map(|m| m.keys())) {
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let mut out = Vec::new();
    for k in keys {
        let np = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        let a = p.and_then(|m| m.get(k));
        let b = n.and_then(|m| m.get(k));
        if matches!(a, Some(Value::Array(_))) || matches!(b, Some(Value::Array(_))) {
            if dvhub_config::js::stringify(a) != dvhub_config::js::stringify(b) || a.is_some() != b.is_some() {
                out.push(np);
            }
            continue;
        }
        out.extend(collect_changed_paths(a, b, &np));
    }
    out
}

/// `detectRestartRequired(changedPaths)` → `(required, paths)`.
pub fn detect_restart_required(changed: &[String]) -> (bool, Vec<String>) {
    let pre = restart_sensitive_prefixes();
    let m: Vec<String> = changed.iter().filter(|p| pre.iter().any(|x| *p == x || p.starts_with(&format!("{x}.")))).cloned().collect();
    (!m.is_empty(), m)
}

const EOS_REPLAN_PREFIXES: &[&str] = &[
    "optimizer.",
    "userEnergyPricing.",
    "wallbox.",
    "forecast.pv.",
    "forecast.location.",
    "paragraph14a.",
    "epex.priceOutlook",
    "peakShaving.",
];
const EOS_REPLAN_IGNORE: &[&str] = &[
    "optimizer.eosEmsIntervalSec",
    "optimizer.eosGeneticGenerations",
    "optimizer.eosFitnessCacheMaxEntries",
    "optimizer.eosStartAfterPreviousRun",
    "optimizer.ruleHorizonHours",
    "optimizer.eosProxy.timeoutMs",
    "optimizer.eosFallbackSma",
    "peakShaving.tariff.lpLowEurPerKwYear",
    "peakShaving.tariff.apLowCtPerKwh",
    "peakShaving.tariff.lpHighEurPerKwYear",
    "peakShaving.tariff.apHighCtPerKwh",
    "peakShaving.tariff.lpMonthEurPerKwMonth",
    "peakShaving.tariff.apMonthCtPerKwh",
    "peakShaving.releaseHysteresisW",
    "peakShaving.minSocPct",
];

/// `configChangeNeedsEosReplan(changedPaths)`.
pub fn config_change_needs_eos_replan(changed: &[String]) -> bool {
    changed.iter().any(|p| {
        EOS_REPLAN_PREFIXES.iter().any(|x| p.starts_with(x)) && !EOS_REPLAN_IGNORE.iter().any(|s| p == s || p.starts_with(&format!("{s}.")))
    })
}

pub const MIN_API_TOKEN_LENGTH: usize = 32;
pub const MIN_API_TOKEN_ENTROPY_BITS_PER_CHAR: f64 = 3.5;

/// `shannonEntropyBitsPerChar(s)` (Zeichen = Codepunkte, Länge = UTF-16-Einheiten wie JS).
pub fn shannon_entropy_bits_per_char(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts: Vec<(char, usize)> = Vec::new();
    for c in s.chars() {
        match counts.iter_mut().find(|(x, _)| *x == c) {
            Some(e) => e.1 += 1,
            None => counts.push((c, 1)),
        }
    }
    let len = dvhub_config::js::utf16_len(s) as f64;
    counts.iter().fold(0.0, |h, (_, c)| {
        let p = *c as f64 / len;
        h - p * p.log2()
    })
}

/// `validateApiTokenStrength(token)` → `Err(code)`.
pub fn validate_api_token_strength(token: &str) -> Result<(), &'static str> {
    if dvhub_config::js::utf16_len(token) < MIN_API_TOKEN_LENGTH {
        return Err("token_too_short");
    }
    if shannon_entropy_bits_per_char(token) < MIN_API_TOKEN_ENTROPY_BITS_PER_CHAR {
        return Err("token_low_entropy");
    }
    Ok(())
}

/// Neues Zufalls-Token (32 Byte als Hex), wie es „Token neu erzeugen“ und `dvhub token new` setzen.
pub fn new_api_token() -> Option<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).ok()?;
    Some(hex::encode(b))
}

/// SHA-256-Fingerabdruck des Tokens, 16 Hex-Zeichen (`tokenFingerprint`).
pub fn token_fingerprint(token: &str) -> Option<String> {
    use sha2::Digest;
    if token.is_empty() {
        return None;
    }
    Some(hex::encode(sha2::Sha256::digest(token.as_bytes()))[..16].to_string())
}

/// Prüfung von `optimizer.evCars` (weitere E-Autos, 1.1) beim Speichern: Fehlercode + Klartext oder `None`.
/// Jeder Eintrag braucht einen ganzen Ladepunkt >= 1; keiner doppelt, keiner wie der des ersten Autos
/// (`optimizer.evEvccLoadpoint`, ohne Angabe 1). Ohne den Schlüssel (oder `null`) gibt es nichts zu prüfen.
pub fn ev_cars_save_error(next_raw: &serde_json::Value) -> Option<(&'static str, String)> {
    let list = next_raw.pointer("/optimizer/evCars").filter(|v| !v.is_null())?;
    let Some(list) = list.as_array() else {
        return Some(("ev_cars_not_a_list", "Die weiteren Autos müssen eine Liste sein.".into()));
    };
    if list.len() > dvhub_config::MAX_EXTRA_CARS {
        return Some(("ev_cars_too_many", format!("Höchstens {} weitere Autos werden mitgeplant.", dvhub_config::MAX_EXTRA_CARS)));
    }
    let whole = |v: Option<&serde_json::Value>| v.and_then(serde_json::Value::as_f64).filter(|n| n.fract() == 0.0 && *n >= 1.0);
    let first = whole(next_raw.pointer("/optimizer/evEvccLoadpoint")).unwrap_or(1.0);
    let mut seen: Vec<f64> = Vec::new();
    for entry in list {
        let Some(m) = entry.as_object() else {
            return Some(("ev_cars_entry_invalid", "Jedes weitere Auto braucht eine Ladepunkt-Nummer.".into()));
        };
        let Some(lp) = whole(m.get("loadpoint")) else {
            return Some(("ev_cars_loadpoint_invalid", "Der Ladepunkt eines weiteren Autos muss eine ganze Zahl ab 1 sein.".into()));
        };
        if lp == first {
            return Some((
                "ev_cars_loadpoint_is_first",
                format!("Ladepunkt {lp} gehört schon dem ersten Auto. Ein weiteres Auto braucht einen anderen Ladepunkt."),
            ));
        }
        if seen.contains(&lp) {
            return Some(("ev_cars_loadpoint_duplicate", format!("Ladepunkt {lp} ist mehrfach eingetragen.")));
        }
        // Das Feld des ersten Autos hat in einem Eintrag nichts zu suchen; widerspricht es, ist unklar, welches Auto gemeint ist.
        if m.get("evEvccLoadpoint").is_some_and(|v| !v.is_null() && whole(Some(v)) != Some(lp)) {
            return Some((
                "ev_cars_loadpoint_conflict",
                format!("Beim Auto an Ladepunkt {lp} steht zusätzlich ein anderer Ladepunkt (evEvccLoadpoint)."),
            ));
        }
        seen.push(lp);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Die Oberfläche zeichnet nur Gruppen, die ein Bereich in `groups` oder `advanced` nennt. Eine vergessene Gruppe ist unsichtbar.
    #[test]
    fn jede_feldgruppe_steht_in_einem_bereich() {
        let d = config_definition();
        let listed: Vec<&Value> = d["areas"]
            .as_array()
            .expect("areas")
            .iter()
            .flat_map(|a| ["groups", "advanced"].into_iter().filter_map(|k| a[k].as_array()))
            .flatten()
            .collect();
        let missing: std::collections::BTreeSet<&str> = d["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .filter(|f| f["hidden"] != true && !listed.contains(&&f["group"]))
            .map(|f| f["group"].as_str().unwrap_or("(ohne Gruppe)"))
            .collect();
        assert!(missing.is_empty(), "Gruppen in keinem Bereich: {missing:?}");
    }

    /// Jedes Feld der SMA-Akkusteuerung ist in der Oberfläche erreichbar (Gruppe in einem Bereich), und `sma` ist als
    /// Wurzel erlaubt (sonst verwirft das Speichern den Schalter).
    #[test]
    fn sma_schalter_in_der_oberflaeche() {
        let d = config_definition();
        let f = d["fields"].as_array().expect("fields").iter().find(|f| f["path"] == "sma.controlEnabled").expect("Feld");
        // Ohne `beta`: die Schalter bleiben für das gewählte Profil sichtbar, auch nach einem Wechsel vom dev-Kanal auf
        // stable (sonst liefe die Steuerung weiter, aber die Schalter zum Ausschalten wären verborgen; Codex 553a91ed).
        assert_eq!((f["type"].clone(), f["default"].clone(), f.get("beta")), (json!("boolean"), json!(false), None));
        let g = f["group"].as_str().expect("group");
        let listed = d["areas"]
            .as_array()
            .expect("areas")
            .iter()
            .any(|a| ["groups", "advanced"].iter().any(|k| a[*k].as_array().is_some_and(|l| l.iter().any(|x| x == g))));
        assert!(listed, "Gruppe {g} in keinem Bereich");
        assert!(is_allowed_config_root("sma"));
        // Zweiter Schalter: ausdrückliche Bestätigung, dass kein anderes Energiemanagement den Akku steuert.
        let b = d["fields"].as_array().expect("fields").iter().find(|f| f["path"] == "sma.alleinigerSteuerer").expect("Bestätigung");
        assert_eq!(
            (b["type"].clone(), b["default"].clone(), b.get("beta"), b["group"].clone()),
            (json!("boolean"), json!(false), None, json!(g))
        );
        assert_eq!(
            b["label"],
            "Ich bestätige: Kein anderes Energiemanagement (z. B. Sunny Home Manager, evcc, Hersteller-App-Automatik) steuert diesen Akku."
        );
    }

    #[test]
    fn geaenderte_pfade() {
        let a = json!({"a": 1, "b": {"c": [1], "d": "x"}, "e": null});
        let b = json!({"a": 2, "b": {"c": [1], "d": "x"}, "f": {"g": 1}});
        assert_eq!(collect_changed_paths(Some(&a), Some(&b), ""), vec!["a", "e", "f"]);
        assert_eq!(
            detect_restart_required(&["victron.host".into(), "mqtt.port".into(), "x".into()]),
            (true, vec!["victron.host".to_string(), "mqtt.port".to_string()])
        );
        assert!(config_change_needs_eos_replan(&["optimizer.batteryCapacityWh".into()]));
        assert!(!config_change_needs_eos_replan(&["optimizer.eosProxy.timeoutMs".into()]));
        assert!(is_allowed_config_root("victron") && is_allowed_config_root("clockCheck") && !is_allowed_config_root("boese"));
        assert_eq!(validate_api_token_strength("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), Err("token_low_entropy"));
        assert_eq!(validate_api_token_strength("kurz"), Err("token_too_short"));
    }
}
