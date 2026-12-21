//! Datierte Akku-Kapazitätsstufen (Ausbau und Rückbau).
//!
//! Port von Node `battery-stages.js` @ `feat/vcl-tor` 8c0f34ea. Jede Stufe gilt ab `startDate` 00:00 Berliner Zeit bis
//! zum Beginn der nächsten. Vor der ersten Stufe gilt deren Kapazität rückwärts weiter; eine leere Liste fällt auf
//! den manuell gepflegten Einzelwert zurück (Bestand verhält sich wie vorher). Ort der Wahrheit ist die Config
//! (`optimizer.batteryStages`).
//!
//! Keine Sicherheitsregel (STEUERLOGIK-INVENTAR §3.5): liefert die datierte Kapazität für Zyklenrechnung, EOS und
//! Optimierer. Zeitzone: nur Europe/Berlin (alle Node-Aufrufer); siehe [`crate::tz`].

use crate::tz::{days_in_month, local_date_berlin};
use dvhub_config::js::{to_js_string, to_number};
use serde_json::Value;

/// Eine geprüfte Stufe (Node: `{id, label, startDate, capacityWh}`).
#[derive(Debug, Clone, PartialEq)]
pub struct BatteryStage {
    pub id: String,
    pub label: String,
    /// `YYYY-MM-DD`, als Kalenderdatum gültig.
    pub start_date: String,
    /// > 0
    pub capacity_wh: f64,
}

/// `YYYY-MM-DD` und als Kalenderdatum vorhanden (2026-13-01 und 2026-02-29 sind ungültig). Wie Node über
/// `Date.UTC`: Jahre 0000–0099 bildet JS auf 1900–1999 ab und gelten daher als ungültig.
pub fn is_iso_date_only(value: &str) -> bool {
    let b = value.as_bytes();
    let shape = b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !shape {
        return false;
    }
    let n = |r: std::ops::Range<usize>| value[r].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (n(0..4), n(5..7), n(8..10));
    if !(1..=12).contains(&month) || day < 1 || year <= 99 {
        return false;
    }
    day <= days_in_month(i64::from(year), month)
}

fn is_plain_object(v: &Value) -> bool {
    v.is_object()
}

/// Stufenliste prüfen und normalisieren. Verworfen wird eine Stufe bei fehlendem/ungültigem Datum, nicht-positiver
/// Kapazität oder doppeltem Startdatum (die frühere bleibt) – nie die ganze Liste. Ergebnis nach Datum sortiert;
/// Warnungen wie Node in `warnings`. Node `sanitizeBatteryStages(value, warnings)`.
pub fn sanitize_battery_stages(value: Option<&Value>, warnings: &mut Vec<String>) -> Vec<BatteryStage> {
    let Some(Value::Array(list)) = value else { return Vec::new() };
    let mut normalized: Vec<BatteryStage> = Vec::new();
    for (index, entry) in list.iter().enumerate() {
        if !is_plain_object(entry) {
            warnings.push(format!("optimizer.batteryStages.{index}: invalid entry ignored"));
            continue;
        }
        let field = |k: &str| entry.get(k).filter(|v| !v.is_null());
        let id = match field("id") {
            None => format!("stage-{}", index + 1),
            Some(Value::String(s)) if s.is_empty() => format!("stage-{}", index + 1),
            Some(v) => to_js_string(Some(v)),
        };
        let label = field("label").map_or_else(String::new, |v| to_js_string(Some(v)));
        let start_date = field("startDate").map_or_else(String::new, |v| to_js_string(Some(v)));
        let capacity_wh = to_number(entry.get("capacityWh"));
        if !is_iso_date_only(&start_date) {
            warnings.push(format!("optimizer.batteryStages.{id}: startDate must use YYYY-MM-DD"));
            continue;
        }
        if !capacity_wh.is_finite() || capacity_wh <= 0.0 {
            warnings.push(format!("optimizer.batteryStages.{id}: capacityWh must be a positive number"));
            continue;
        }
        normalized.push(BatteryStage { id, label, start_date, capacity_wh });
    }
    // stabil wie Array#sort; für gültige YYYY-MM-DD ist localeCompare die Zeichenfolge
    normalized.sort_by(|a, b| a.start_date.cmp(&b.start_date));
    let mut accepted: Vec<BatteryStage> = Vec::new();
    for stage in normalized {
        if let Some(prev) = accepted.last()
            && prev.start_date == stage.start_date
        {
            warnings.push(format!("optimizer.batteryStages.{}: duplicate startDate {} (kept {})", stage.id, stage.start_date, prev.id));
            continue;
        }
        accepted.push(stage);
    }
    accepted
}

/// Kapazität (Wh), die an einem lokalen Kalendertag galt. `fallback_wh` gilt ohne Stufen oder bei ungültigem Datum.
pub fn resolve_capacity_wh_for_date(stages: &[BatteryStage], local_date: Option<&str>, fallback_wh: Option<f64>) -> Option<f64> {
    let fallback = fallback_wh.filter(|v| v.is_finite() && *v > 0.0);
    let Some(first) = stages.first() else { return fallback };
    let Some(date) = local_date.filter(|d| is_iso_date_only(d)) else { return fallback };
    if date < first.start_date.as_str() {
        return Some(first.capacity_wh);
    }
    let mut matched = first;
    for s in stages {
        if s.start_date.as_str() <= date {
            matched = s;
        } else {
            break;
        }
    }
    Some(matched.capacity_wh)
}

/// Wie [`resolve_capacity_wh_for_date`] für einen Zeitstempel (UTC-ms; NaN = ungültig), Tag in Europe/Berlin.
pub fn resolve_capacity_wh_for_timestamp(stages: &[BatteryStage], ts_ms: f64, fallback_wh: Option<f64>) -> Option<f64> {
    resolve_capacity_wh_for_date(stages, local_date_berlin(ts_ms).as_deref(), fallback_wh)
}

/// Heute gültige Kapazität (EOS, Optimierer, Wächter); `now_ms` ist die Uhr der Schale.
pub fn resolve_current_capacity_wh(stages: &[BatteryStage], fallback_wh: Option<f64>, now_ms: f64) -> Option<f64> {
    resolve_capacity_wh_for_timestamp(stages, now_ms, fallback_wh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stages() -> Vec<BatteryStage> {
        let mut w = Vec::new();
        sanitize_battery_stages(
            Some(&json!([
                {"capacityWh": 43000, "label": "Start", "startDate": "2025-11-01"},
                {"capacityWh": 60000, "label": "Ausbau 2", "startDate": "2026-03-15"},
                {"capacityWh": 77000, "label": "Ausbau 3", "startDate": "2026-08-01"},
            ])),
            &mut w,
        )
    }

    #[test]
    fn stufe_gilt_ab_ihrem_tag_und_rueckwaerts() {
        let s = stages();
        let at = |d: &str| resolve_capacity_wh_for_date(&s, Some(d), None);
        assert_eq!(at("2025-06-01"), Some(43000.0), "vor der ersten Stufe gilt deren Kapazität");
        assert_eq!(at("2026-03-14"), Some(43000.0));
        assert_eq!(at("2026-03-15"), Some(60000.0));
        assert_eq!(at("2026-07-31"), Some(60000.0));
        assert_eq!(at("2026-08-01"), Some(77000.0));
        assert_eq!(resolve_capacity_wh_for_date(&[], Some("2026-01-01"), Some(43000.0)), Some(43000.0));
        assert_eq!(resolve_capacity_wh_for_date(&[], Some("2026-01-01"), Some(0.0)), None);
    }

    #[test]
    fn pruefung_verwirft_einzeln() {
        let mut w = Vec::new();
        let out = sanitize_battery_stages(
            Some(&json!([
                {"capacityWh": 10000, "id": "kein-schaltjahr", "startDate": "2026-02-29"},
                {"capacityWh": 88000, "id": "schaltjahr", "startDate": "2028-02-29"},
                {"capacityWh": 1000, "id": "tippfehler", "startDate": "2026-13-01"},
                {"capacityWh": 0, "id": "leer", "startDate": "2026-01-01"},
                {"capacityWh": 5, "id": "zweite", "startDate": "2028-02-29"},
                7,
            ])),
            &mut w,
        );
        assert_eq!(out.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["schaltjahr"]);
        assert_eq!(w.len(), 5, "{w:?}");
        assert!(w.contains(&"optimizer.batteryStages.zweite: duplicate startDate 2028-02-29 (kept schaltjahr)".to_string()));
        assert!(w.contains(&"optimizer.batteryStages.5: invalid entry ignored".to_string()));
    }

    #[test]
    fn jahre_unter_100_ungueltig_wie_js() {
        assert!(!is_iso_date_only("0050-01-01"));
        assert!(is_iso_date_only("0100-01-01"));
        assert!(!is_iso_date_only("2026-1-01"));
    }
}
