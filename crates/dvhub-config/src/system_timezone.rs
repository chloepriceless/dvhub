//! Eine Zeitzone für alles (Node `services/system-timezone.js` @84694cce) – Besitz `dvhub-api` (liegt in `dvhub-config`, damit auch `ConfigHandle` in `dvhub-core` sie anwenden kann).
//!
//! Maßgeblich ist `schedule.timezone`; ungültig oder leer → `Europe/Berlin`. Node stellt zusätzlich `process.env.TZ`
//! um, damit `new Date().getHours()` in der eingestellten Zone rechnet. Rust rechnet überall mit ausdrücklicher Zone
//! (`dvhub-control::tz`), deshalb setzt [`apply_system_time_zone`] keine Prozess-Umgebung (Abweichung A11) und meldet
//! nur, ob sich die Zone gegenüber dem vorigen Aufruf geändert hat.

use serde_json::Value;
use std::sync::Mutex;

pub const FALLBACK: &str = "Europe/Berlin";

/// Node `isUsableTimeZone(tz)`.
pub fn is_usable_time_zone(tz: Option<&Value>) -> bool {
    match tz {
        Some(Value::String(s)) if !crate::js::trim(s).is_empty() => {
            crate::sanitize::is_valid_time_zone(Some(&Value::String(crate::js::trim(s).to_string())))
        }
        _ => false,
    }
}

/// Ergebnis von [`apply_system_time_zone`] (Node `{ timeZone, changed, previous }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub time_zone: String,
    pub changed: bool,
    pub previous: Option<String>,
}

/// Die eingestellte Zone ohne Seiteneffekt.
pub fn effective_time_zone(cfg: &Value) -> String {
    let wanted = cfg.get("schedule").and_then(|s| s.get("timezone"));
    if is_usable_time_zone(wanted) {
        // Befund V-CFG1: die Validierung nimmt jede Groß-/Kleinschreibung an, die Rechnung (`dvhub-types`, `dvhub-prices`) vergleicht
        // exakt und fiele bei `europe/london` oder `utc` still auf Berlin zurück. Darum die kanonische Schreibweise weitergeben.
        wanted
            .and_then(Value::as_str)
            .map(|s| {
                let t = crate::js::trim(s);
                crate::data::canonical_timezone(t).unwrap_or_else(|| t.to_string())
            })
            .unwrap_or_else(|| FALLBACK.into())
    } else {
        FALLBACK.into()
    }
}

/// Node `applySystemTimeZone(cfg, env)`: schreibt die Zone nach `epex.timezone` und `optimizer.timezone` (falls diese
/// Objekte da sind) und merkt sie sich als Prozess-Zone.
pub fn apply_system_time_zone(cfg: &mut Value, process_tz: &Mutex<Option<String>>) -> Applied {
    let tz = effective_time_zone(cfg);
    if let Value::Object(m) = cfg {
        for key in ["epex", "optimizer"] {
            if let Some(Value::Object(o)) = m.get_mut(key) {
                o.insert("timezone".into(), Value::String(tz.clone()));
            }
        }
    }
    let mut cur = process_tz.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = cur.clone();
    let changed = previous.as_deref() != Some(tz.as_str());
    if changed {
        *cur = Some(tz.clone());
    }
    Applied { time_zone: tz, changed, previous }
}

/// Die Prozess-Zone (Node `process.env.TZ` nach dem Start).
pub fn process_time_zone() -> &'static Mutex<Option<String>> {
    static TZ: std::sync::OnceLock<Mutex<Option<String>>> = std::sync::OnceLock::new();
    TZ.get_or_init(|| Mutex::new(std::env::var("TZ").ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Befund V-CFG1: abweichende Groß-/Kleinschreibung wird kanonisch weitergegeben (sonst Berlin im Rechner).
    #[test]
    fn schreibweise_wird_kanonisch() {
        for (eingabe, soll) in [("europe/london", "Europe/London"), ("utc", "UTC"), (" EUROPE/LISBON ", "Europe/Lisbon")] {
            let mut cfg = json!({"schedule": {"timezone": eingabe}, "epex": {}, "optimizer": {}});
            let tz = Mutex::new(None);
            assert_eq!(apply_system_time_zone(&mut cfg, &tz).time_zone, soll);
            assert_eq!(cfg["epex"]["timezone"], soll);
            assert_eq!(cfg["optimizer"]["timezone"], soll);
        }
    }

    #[test]
    fn wie_node_tests() {
        // test/system-timezone.test.js
        assert!(is_usable_time_zone(Some(&json!("Europe/Berlin"))));
        assert!(is_usable_time_zone(Some(&json!(" UTC "))));
        assert!(!is_usable_time_zone(Some(&json!("Mars/Olympus"))));
        assert!(!is_usable_time_zone(Some(&json!(""))));
        assert!(!is_usable_time_zone(Some(&json!(12))));
        assert!(!is_usable_time_zone(None));
        let tz = Mutex::new(Some("UTC".to_string()));
        let mut cfg = json!({"schedule": {"timezone": "America/New_York"}, "epex": {}, "optimizer": {"x": 1}});
        let a = apply_system_time_zone(&mut cfg, &tz);
        assert_eq!(a, Applied { time_zone: "America/New_York".into(), changed: true, previous: Some("UTC".into()) });
        assert_eq!(cfg["epex"]["timezone"], "America/New_York");
        assert_eq!(cfg["optimizer"]["timezone"], "America/New_York");
        let mut bad = json!({"schedule": {"timezone": "Nirgendwo"}});
        let b = apply_system_time_zone(&mut bad, &tz);
        assert_eq!(b.time_zone, FALLBACK);
        assert!(b.changed);
        assert!(!apply_system_time_zone(&mut bad, &tz).changed);
        assert!(bad.get("epex").is_none(), "fehlende Bereiche werden nicht angelegt");
    }
}
