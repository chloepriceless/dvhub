//! Zeitplan-Regeln: Fenster, Neuladen, Speichern, Selbst-Abschaltung.
//!
//! Port von Node `schedule-runtime.js` @84694cce: [`parse_hhmm`] (`parseHHMM`), [`schedule_match`]
//! (`scheduleMatch`), [`adopt_was_active_markers`] (`adoptWasActiveMarkers`), [`merge_loaded_schedule_rules`]
//! (`mergeLoadedScheduleRules`), [`sanitize_persisted_schedule_rules`] (`sanitizePersistedScheduleRules`),
//! [`auto_disable_expired_schedule_rules`] (`autoDisableExpiredScheduleRules`) und
//! [`auto_disable_stop_soc_schedule_rules`] (`autoDisableStopSocScheduleRules`).
//!
//! Regeln bleiben JSON in Node-Form (`{ id, target, start, end, value, enabled, source, _wasActive, … }`), damit
//! `config.json` und `/api/schedule` wortgleich bleiben. Unbekannte Felder bleiben erhalten, die Reihenfolge der
//! Schlüssel folgt dem JS-Objekt-Spread (`{...r, enabled: false}`: vorhandener Schlüssel bleibt an seiner Stelle).

use crate::schedule_eval::rule_window_open;
use crate::schedule_eval::{RAN, RAN_UNTIL, run_over};
use dvhub_config::js::{number_to_string, to_number};
use serde_json::{Map, Value};

/// Plan-Regel (Quelle `forecast_optimizer`) – steht nie in der Config.
fn is_plan(r: &Value) -> bool {
    r.get("source").and_then(Value::as_str) == Some("forecast_optimizer")
}

/// `r && typeof r === 'object' && !Array.isArray(r)`
fn is_obj(r: &Value) -> bool {
    r.is_object()
}

/// JS-Wahrheitswert eines Felds.
fn truthy_field(r: &Value, k: &str) -> bool {
    dvhub_config::js::truthy(r.get(k))
}

/// `"HH:MM"` (Stunde ein- oder zweistellig) → Minuten des Tages; sonst `None`. Node `parseHHMM`.
pub fn parse_hhmm(value: Option<&Value>) -> Option<u32> {
    let s = value?.as_str()?;
    let (h, m) = s.split_once(':')?;
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    if !(1..=2).contains(&h.len()) || m.len() != 2 || !digits(h) || !digits(m) {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 23 && m <= 59).then_some(h * 60 + m)
}

/// Liegt `now_min` im Fenster der Regel? Aus (`enabled === false`), fehlende/ungültige Zeiten → nein. Über
/// Mitternacht (`start > end`) gilt `now ≥ start || now < end`. Node `scheduleMatch`.
pub fn schedule_match(rule: &Value, now_min: u32) -> bool {
    if !dvhub_config::js::truthy(Some(rule)) || rule.get("enabled") == Some(&Value::Bool(false)) {
        return false;
    }
    let (Some(start), Some(end)) = (parse_hhmm(rule.get("start")), parse_hhmm(rule.get("end"))) else {
        return false;
    };
    if start <= end { now_min >= start && now_min < end } else { now_min >= start || now_min < end }
}

/// `JSON.stringify` mit JS-Zahlenformat (`1.0` → `1`), Schlüssel in Einfügereihenfolge – nur zum Vergleichen.
fn js_stringify(v: &Value, out: &mut String) {
    match v {
        Value::Number(n) => out.push_str(&n.as_f64().map_or_else(|| n.to_string(), number_to_string)),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                js_stringify(x, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                js_stringify(x, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Inhalt einer Regel ohne Laufzeit-Felder (`_…`), ohne `days`/`oneTime`; fehlendes `enabled` heißt „an“.
/// Node `ruleContentKey` (modulintern).
pub fn rule_content_key(r: &Value) -> String {
    let Some(m) = r.as_object() else {
        let mut s = String::new();
        js_stringify(r, &mut s);
        return s;
    };
    let mut keys: Vec<&String> = m.keys().filter(|k| !k.starts_with('_') && *k != "days" && *k != "oneTime").collect();
    let add_enabled = !m.contains_key("enabled");
    let enabled_key = "enabled".to_string();
    if add_enabled {
        keys.push(&enabled_key);
    }
    // Array.prototype.sort ohne Vergleich: nach UTF-16-Codeeinheiten
    keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut s = String::from("[");
    for (i, k) in keys.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('[');
        s.push_str(&Value::String((*k).clone()).to_string());
        s.push(',');
        match m.get(k.as_str()) {
            Some(x) => js_stringify(x, &mut s),
            None => s.push_str("true"),
        }
        s.push(']');
    }
    s.push(']');
    s
}

/// Inhaltsschlüssel und Merker der laufenden, aktiven Regeln von Hand (nicht Plan, `_wasActive` wahr).
fn was_active_keys(live: &[Value]) -> Vec<(String, Map<String, Value>)> {
    live.iter()
        .filter(|r| is_obj(r) && !is_plan(r) && truthy_field(r, "_wasActive"))
        .map(|r| {
            // Ein Zeitpunkt (ms) bleibt erhalten, jeder andere wahre Wert wird `true` wie in Node.
            let at = r["_wasActive"].as_f64().is_some_and(|at| at > 1e11);
            let mut marker = Map::new();
            marker.insert(RAN.into(), if at { r[RAN].clone() } else { Value::Bool(true) });
            if r[RAN_UNTIL].is_number() {
                marker.insert(RAN_UNTIL.into(), r[RAN_UNTIL].clone());
            }
            (rule_content_key(r), marker)
        })
        .collect()
}

/// `POST /api/schedule/rules`: Die Markierung `_wasActive` bestimmt nur der Server – eine inhaltlich unveränderte
/// Regel behält sie aus dem laufenden Zustand, eine geänderte gilt als neu. Node `adoptWasActiveMarkers`.
pub fn adopt_was_active_markers(live: &[Value], incoming: &[Value]) -> Vec<Value> {
    let mut active = was_active_keys(live);
    incoming
        .iter()
        .map(|r| {
            let Some(m) = r.as_object() else { return r.clone() };
            let mut clean = m.clone();
            clean.shift_remove(RAN);
            clean.shift_remove(RAN_UNTIL);
            let clean = Value::Object(clean);
            let key = rule_content_key(&clean);
            let Some(i) = active.iter().position(|(k, _)| *k == key) else { return clean };
            let (_, marker) = active.remove(i);
            let mut out = clean.as_object().cloned().unwrap_or_default();
            out.extend(marker);
            Value::Object(out)
        })
        .collect()
}

/// Config neu geladen: Regeln von Hand aus der Config, Plan-Regeln aus dem laufenden Zustand; die Config-Regeln
/// stehen dort, wo im Zustand die erste Nicht-Plan-Regel stand (sonst am Ende). Unveränderte Regeln behalten
/// `_wasActive`. Node `mergeLoadedScheduleRules`.
pub fn merge_loaded_schedule_rules(live: &[Value], config_rules: &[Value]) -> Vec<Value> {
    let mut was_active = was_active_keys(live);
    let from_config: Vec<Value> = config_rules
        .iter()
        .filter(|r| !is_plan(r))
        .map(|r| {
            if !dvhub_config::js::truthy(Some(r)) || !r.is_object() && !r.is_array() || was_active.is_empty() {
                return r.clone();
            }
            let key = rule_content_key(r);
            let Some(i) = was_active.iter().position(|(k, _)| *k == key) else { return r.clone() };
            let (_, marker) = was_active.remove(i);
            match r {
                Value::Object(m) => {
                    let mut out = m.clone();
                    out.extend(marker);
                    Value::Object(out)
                }
                // `{...array, _wasActive: true}`: Indizes als Schlüssel
                Value::Array(a) => {
                    let mut out: Map<String, Value> = a.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect();
                    out.extend(marker);
                    Value::Object(out)
                }
                other => other.clone(),
            }
        })
        .collect();
    let mut out = Vec::new();
    let mut placed = false;
    let mut from_config = Some(from_config);
    for r in live {
        if is_plan(r) {
            out.push(r.clone());
        } else if !placed {
            out.extend(from_config.take().unwrap_or_default());
            placed = true;
        }
    }
    if !placed {
        out.extend(from_config.take().unwrap_or_default());
    }
    out
}

/// Regeln für `config.json`: nur Objekte, ohne Plan-Regeln, ohne `_wasActive`/`days`/`oneTime`.
/// Node `sanitizePersistedScheduleRules`.
pub fn sanitize_persisted_schedule_rules(rules: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(rules)) = rules else { return Vec::new() };
    rules
        .iter()
        .filter(|r| r.is_object() && !is_plan(r))
        .map(|r| {
            let mut m = r.as_object().cloned().unwrap_or_default();
            for k in [RAN, RAN_UNTIL, "days", "oneTime"] {
                m.shift_remove(k);
            }
            Value::Object(m)
        })
        .collect()
}

/// Ergebnis der Selbst-Abschaltung.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoDisable {
    pub changed: bool,
    pub rules: Vec<Value>,
    /// Nur bei [`auto_disable_stop_soc_schedule_rules`]: Kennungen der abgeschalteten Regeln (`undefined` → `null`).
    pub disabled_rule_ids: Vec<Value>,
}

/// `{...rule, enabled: false}` (ohne `_wasActive`, wenn `drop_was_active`).
fn disabled(rule: &Map<String, Value>, drop_was_active: bool) -> Value {
    let mut m = rule.clone();
    if drop_was_active {
        m.shift_remove(RAN);
        m.shift_remove(RAN_UNTIL);
    }
    m.insert("enabled".into(), Value::Bool(false));
    Value::Object(m)
}

/// So weit darf der Merker „lief schon“ vor der Uhr liegen, ohne dass sie als falsch gilt.
const CLOCK_SLACK_MS: f64 = 300_000.0;

/// Regeln, die im letzten Takt aktiv waren (`_wasActive`) und deren Fenster vorbei ist, werden abgeschaltet
/// (`enabled: false`, Markierung weg). Node `autoDisableExpiredScheduleRules`.
pub fn auto_disable_expired_schedule_rules(rules: Option<&Value>, now_min: u32, now_ms: f64) -> AutoDisable {
    let Some(Value::Array(rules)) = rules else {
        return AutoDisable { changed: false, rules: Vec::new(), disabled_rule_ids: Vec::new() };
    };
    let mut changed = false;
    let next = rules
        .iter()
        .map(|r| {
            let Some(m) = r.as_object() else { return r.clone() };
            if !truthy_field(r, RAN) || m.get("enabled") == Some(&Value::Bool(false)) {
                return r.clone();
            }
            // Mit gemerktem Ende zählt nur dieses; sonst das Fenster. Ein Merker in der Zukunft: Die Uhr geht (noch) falsch.
            let expired = run_over(r, now_ms).unwrap_or_else(|| {
                let ahead = |k: &str| m.get(k).and_then(Value::as_f64).is_some_and(|at| at > now_ms + CLOCK_SLACK_MS);
                !rule_window_open(r, now_min, now_ms) && !ahead(RAN) && !ahead(RAN_UNTIL)
            });
            if !expired {
                return r.clone();
            }
            changed = true;
            disabled(m, true)
        })
        .collect();
    AutoDisable { changed, rules: next, disabled_rule_ids: Vec::new() }
}

/// SoC-Stopp der Netz-Sollwert-Regeln (T-0075): im Fenster, mit `stopSocPct`, SoC darunter → aus. Bei veraltetem SoC
/// (`soc_stale`) wird jede solche Regel fail-safe abgeschaltet. Ohne brauchbaren SoC und ohne Veraltung bleibt alles
/// (Kaltstart). `battery_soc_pct` = Rohwert (`null`/`""`/keine Zahl = unbrauchbar). Node
/// `autoDisableStopSocScheduleRules`.
pub fn auto_disable_stop_soc_schedule_rules(
    rules: Option<&Value>,
    now_min: u32,
    now_ms: f64,
    battery_soc_pct: Option<&Value>,
    soc_stale: bool,
) -> AutoDisable {
    let Some(Value::Array(rules)) = rules else {
        return AutoDisable { changed: false, rules: Vec::new(), disabled_rule_ids: Vec::new() };
    };
    let soc_usable = match battery_soc_pct {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s.is_empty() => false,
        Some(v) => to_number(Some(v)).is_finite(),
    };
    if !soc_usable && !soc_stale {
        return AutoDisable { changed: false, rules: rules.clone(), disabled_rule_ids: Vec::new() };
    }
    let soc = battery_soc_pct.map_or(f64::NAN, |v| to_number(Some(v)));
    let mut changed = false;
    let mut ids = Vec::new();
    let next = rules
        .iter()
        .map(|r| {
            let Some(m) = r.as_object() else { return r.clone() };
            if m.get("enabled") == Some(&Value::Bool(false))
                || m.get("target").and_then(Value::as_str) != Some("gridSetpointW")
                || !rule_window_open(r, now_min, now_ms)
            {
                return r.clone();
            }
            let stop = to_number(m.get("stopSocPct"));
            if !stop.is_finite() {
                return r.clone();
            }
            if !soc_stale && soc >= stop {
                return r.clone();
            }
            changed = true;
            ids.push(m.get("id").cloned().unwrap_or(Value::Null));
            disabled(m, false)
        })
        .collect();
    AutoDisable { changed, rules: next, disabled_rule_ids: ids }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hhmm_und_fenster() {
        assert_eq!(parse_hhmm(Some(&json!("7:05"))), Some(425));
        assert_eq!(parse_hhmm(Some(&json!("23:59"))), Some(1439));
        for bad in [json!("24:00"), json!("7:5"), json!("007:00"), json!(" 7:00"), json!(700), json!("7:60")] {
            assert_eq!(parse_hhmm(Some(&bad)), None, "{bad}");
        }
        let r = json!({"start": "22:00", "end": "06:00"});
        assert!(schedule_match(&r, 23 * 60) && schedule_match(&r, 0) && !schedule_match(&r, 6 * 60));
        assert!(!schedule_match(&json!({"start": "10:00", "end": "10:00"}), 600), "leeres Fenster");
        assert!(!schedule_match(&json!({"start": "1:00", "end": "2:00", "enabled": false}), 70));
    }

    #[test]
    fn inhalt_ohne_laufzeit_und_enabled_vorgabe() {
        let a = json!({"id": "x", "value": 1.0, "_wasActive": true, "days": [1]});
        let b = json!({"value": 1, "id": "x", "enabled": true});
        assert_eq!(rule_content_key(&a), rule_content_key(&b));
        assert_eq!(rule_content_key(&b), r#"[["enabled",true],["id","x"],["value",1]]"#);
    }
}
