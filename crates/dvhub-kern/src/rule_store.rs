//! Hand-Regeln des Zeitplans in `schedule-rules.json` (eigene Datei, nicht `config.json`).
//!
//! Port von Node `services/optimizer/rule-store.js` (`readScheduleRules`, `createScheduleRuleStore`) und
//! `server.js` `normalizeManualScheduleRules` @84694cce. Datei: `{"savedAt": ISO, "rules": [...]}`, atomar über
//! `.tmp` + `rename`; Plan-Regeln (`source: forecast_optimizer`) und Laufzeit-Felder (`_…`) bleiben draußen.

use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Mutex;

pub const SCHEDULE_RULES_FILE: &str = "schedule-rules.json";
/// Ablage der Plan-Regeln für einen Neustart (Node `OPTIMIZER_RULES_FILE`, `rule-store.js`).
pub const OPTIMIZER_RULES_FILE: &str = "optimizer-rules.json";

use dvhub_control::schedule_eval::{RAN, RAN_UNTIL};

fn is_optimizer_rule(r: &Value) -> bool {
    r.get("source").and_then(Value::as_str) == Some("forecast_optimizer")
}

/// Node `stripRuntime`: alle Schlüssel mit `_` am Anfang weg.
pub fn strip_runtime(r: &Value) -> Value {
    match r {
        Value::Object(m) => {
            Value::Object(m.iter().filter(|(k, _)| !k.starts_with('_')).map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>())
        }
        other => other.clone(),
    }
}

/// Hand-Regeln für die Datei: ohne Laufzeit-Felder, aber mit dem Merker „lief schon“. Ohne ihn liefe eine Einmal-Regel, deren Fenster
/// während eines Neustarts endet, am nächsten Tag noch einmal. Ältere Versionen lassen den Merker beim Lesen weg.
fn manual(rules: &[Value]) -> Vec<Value> {
    let ran = |r: &Value| dvhub_config::js::truthy(r.get(RAN)) && r.get("enabled") != Some(&Value::Bool(false));
    rules
        .iter()
        .filter(|r| r.is_object() && !is_optimizer_rule(r))
        .map(|r| {
            let mut out = strip_runtime(r);
            if let (true, Some(m)) = (ran(r), out.as_object_mut()) {
                for k in [RAN, RAN_UNTIL] {
                    if let Some(v) = r.get(k) {
                        m.insert(k.into(), v.clone());
                    }
                }
            }
            out
        })
        .collect()
}

/// Node `readScheduleRules(file)`: `None` = Datei fehlt, `Some(Err)` = unlesbar oder ohne Liste `rules`.
pub fn read(file: &Path) -> Option<Result<Vec<Value>, String>> {
    if !file.exists() {
        return None;
    }
    let r =
        std::fs::read_to_string(file).map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()));
    Some(r.and_then(|d| d.get("rules").and_then(Value::as_array).map(|a| manual(a)).ok_or_else(|| "Liste rules fehlt".into())))
}

/// Node `normalizeManualScheduleRules(rules)`: wie früher in der Config geprüft, ohne Plan-Regeln.
pub fn normalize_manual_rules(rules: &[Value], now_ms: i64) -> Vec<Value> {
    let sanitized = dvhub_control::schedule_runtime::sanitize_persisted_schedule_rules(Some(&Value::Array(rules.to_vec())));
    match dvhub_config::normalize::normalize_config_input(&json!({"schedule": {"rules": sanitized}}), now_ms) {
        Ok(n) => n.persisted_config.get("schedule").and_then(|s| s.get("rules")).and_then(Value::as_array).cloned().unwrap_or_default(),
        Err(_) => sanitized,
    }
}

/// Merker des zuletzt geschriebenen Stands (Node `lastJson`).
pub type LastSaved = Mutex<Option<String>>;

/// Node `store.save(allRules)`: `Ok(true)` = geschrieben, `Ok(false)` = unverändert.
pub fn save(file: &Path, all: &[Value], now_ms: i64, last: &LastSaved) -> Result<bool, String> {
    write_rules(file, manual(all), now_ms, last, false)
}

/// Node `store.save(allRules, {force: true})` des Hand-Regel-Speichers (einmalige Übernahme aus der Config).
pub fn save_forced(file: &Path, all: &[Value], now_ms: i64, last: &LastSaved) -> Result<bool, String> {
    write_rules(file, manual(all), now_ms, last, true)
}

/// Node `createOptimizerRuleStore().save(allRules)`: nur Plan-Regeln (`source: forecast_optimizer`), Laufzeitfelder
/// (`_…`) weg; `Ok(true)` = geschrieben, `Ok(false)` = unverändert.
pub fn save_optimizer(file: &Path, all: &[Value], now_ms: i64, last: &LastSaved) -> Result<bool, String> {
    let rules = all.iter().filter(|r| is_optimizer_rule(r)).map(strip_runtime).collect();
    write_rules(file, rules, now_ms, last, false)
}

fn write_rules(file: &Path, rules: Vec<Value>, now_ms: i64, last: &LastSaved, force: bool) -> Result<bool, String> {
    let text = dvhub_core::http::json_text(&Value::Array(rules.clone()));
    let mut l = last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use dvhub_core::durable::{HALT_WAIT, HANGS, Saved, outcome, save};
    // Scheiterte der vorige Stand erst im Hintergrund (träge und kaputte Platte), zählt das jetzt als gescheitertes Speichern.
    let failed = || outcome(file, std::time::Duration::ZERO).err().filter(|e| e != HANGS);
    let before = failed();
    if !force && before.is_none() && l.as_deref() == Some(text.as_str()) {
        return Ok(false);
    }
    let iso = dvhub_types::tz::iso_string(now_ms as f64).unwrap_or_default();
    let body = json!({"savedAt": iso, "rules": rules});
    // Der Aufrufer hält die Kern-Sperre: Hängt die Platte, warten Takt und Not-Halt sonst mit. Den Rest schreibt der Hintergrundfaden, der
    // jüngste Stand gewinnt; ob es gelang, sagt [`dvhub_core::durable::outcome`].
    // Scheitert es, gilt nichts als gespeichert: Auch der vorige Stand muss dann neu geschrieben werden, der Hintergrundfaden hält diesen.
    *l = None;
    let r = save(file, Some(dvhub_core::http::json_text(&body).into_bytes()), false, &|| Some(HALT_WAIT)).map_err(|e| e.to_string())?;
    if r == Saved::Later
        && let Some(e) = failed().or(before)
    {
        return Err(e);
    }
    *l = Some(text);
    Ok(true)
}

/// Node `store.prime(rules)`.
pub fn prime(rules: &[Value], last: &LastSaved) {
    *last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dvhub_core::http::json_text(&Value::Array(manual(rules))));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wartet, bis der Hintergrundfaden den ausstehenden Stand geschrieben hat (auf einem vollen Rechner nach dem Aufruf).
    fn liegt(f: &Path) -> Result<(), String> {
        dvhub_core::durable::outcome(f, std::time::Duration::from_secs(60))
    }

    #[test]
    fn rundlauf_ohne_plan_und_laufzeitfelder() {
        let d = std::env::temp_dir().join(format!("dvhub-kern-rules-{}", std::process::id()));
        std::fs::create_dir_all(&d).expect("Ordner");
        let f = d.join(SCHEDULE_RULES_FILE);
        let _ = std::fs::remove_file(&f);
        assert!(read(&f).is_none(), "fehlt");
        let last = LastSaved::default();
        let rules = vec![
            json!({"id": "a", "target": "gridSetpointW", "value": 5, "_wasActive": true}),
            json!({"id": "opt-1", "source": "forecast_optimizer", "target": "gridSetpointW", "value": 1}),
        ];
        assert_eq!(save(&f, &rules, 0, &last), Ok(true));
        assert_eq!(save(&f, &rules, 0, &last), Ok(false), "unverändert");
        liegt(&f).expect("gespeichert");
        let back = read(&f).expect("da").expect("lesbar");
        assert_eq!(back, vec![json!({"id": "a", "target": "gridSetpointW", "value": 5, "_wasActive": true})]);
        std::fs::write(&f, "kaputt").expect("schreiben");
        assert!(read(&f).expect("da").is_err());
    }

    /// Volle Platte: Regel angelegt (nicht gespeichert), wieder gelöscht. Sobald Platz ist, darf nicht die gelöschte Regel in der Datei stehen.
    #[test]
    fn geloeschte_regel_kommt_nach_voller_platte_nicht_wieder() {
        let d = std::env::temp_dir().join(format!("dvhub-kern-rules-voll-{}", std::process::id()));
        let _ = std::fs::remove_file(&d);
        std::fs::create_dir_all(&d).expect("Ordner");
        let f = d.join(SCHEDULE_RULES_FILE);
        let last = LastSaved::default();
        let night = [json!({"id": "nacht", "target": "gridSetpointW", "value": 5000})];
        assert_eq!(save(&f, &[], 0, &last), Ok(true));
        liegt(&f).expect("gespeichert");
        std::fs::remove_dir_all(&d).expect("weg");
        std::fs::write(&d, "kein Ordner").expect("schreiben");
        assert!(save(&f, &night, 0, &last).and_then(|_| liegt(&f)).is_err(), "nicht gespeichert");
        assert!(save(&f, &[], 0, &last).and_then(|_| liegt(&f)).is_err(), "gelöscht, auch das noch nicht gespeichert");
        std::fs::remove_file(&d).expect("Platz");
        std::fs::create_dir_all(&d).expect("Ordner");
        // Ein noch ausstehender Stand wird alle 5 s wiederholt.
        let t = std::time::Instant::now();
        while liegt(&f).is_err() && t.elapsed() < std::time::Duration::from_secs(60) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        save(&f, &[], 0, &last).expect("gespeichert");
        assert_eq!(liegt(&f), Ok(()));
        assert_eq!(read(&f), Some(Ok(vec![])));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Datei und Vergleichsmerker mit Zahlen wie `JSON.stringify` (ganze Doubles ohne `.0`, `1e+21`).
    #[test]
    fn zahlen_wie_json_stringify() {
        let d = std::env::temp_dir().join(format!("dvhub-kern-rules-zahlen-{}", std::process::id()));
        std::fs::create_dir_all(&d).expect("Ordner");
        let f = d.join(SCHEDULE_RULES_FILE);
        let last = LastSaved::default();
        let rules = vec![json!({"id": "a", "target": "gridSetpointW", "value": 1500.0, "big": 1e21})];
        assert_eq!(save(&f, &rules, 0, &last), Ok(true));
        liegt(&f).expect("gespeichert");
        let text = std::fs::read_to_string(&f).expect("Datei");
        assert!(text.contains(r#""value":1500,"big":1e+21"#), "{text}");
        assert_eq!(last.lock().expect("Sperre").as_deref(), Some(r#"[{"id":"a","target":"gridSetpointW","value":1500,"big":1e+21}]"#));
        // Ein Node-Stand mit derselben Regel als Ganzzahl gilt als unverändert.
        let gleich = vec![json!({"id": "a", "target": "gridSetpointW", "value": 1500, "big": 1e21})];
        assert_eq!(save(&f, &gleich, 0, &last), Ok(false));
        prime(&rules, &last);
        assert_eq!(last.lock().expect("Sperre").as_deref(), Some(r#"[{"id":"a","target":"gridSetpointW","value":1500,"big":1e+21}]"#));
    }
}
