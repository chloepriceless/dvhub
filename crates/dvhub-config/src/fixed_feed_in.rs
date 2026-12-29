//! Eingetragene feste Einspeisevergütung (Issue #49, Rust-eigen): die eine Stelle, die sagt, ob und ab wann sie gilt.
//! Historie, „Erlös heute“, Karten und Planer fragen hier.
//!
//! Sie gilt nur, wenn der Einspeise-Modus ausdrücklich `fixed` ist **und** ein Satz eingetragen ist. Die Vorgabe des Planers
//! (kein Modus → fest, kein Satz → 7,78 ct) zählt bewusst nicht: Sie sagt nichts über den Vertrag der Anlage, und ein
//! Direktvermarkter ohne gesetzten Modus bekäme sonst falsche Erlöse.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct FixedFeedIn {
    /// Satz in ct/kWh.
    pub ct: f64,
    /// Erster Tag (JJJJ-MM-TT) in der Zone der Anlage; `None` = immer (eine EEG-Vergütung gilt ab Inbetriebnahme 20 Jahre).
    pub valid_from: Option<String>,
    /// Beginn dieses Tages in der Zone der Anlage (Unix-Zeit in ms).
    pub from_ms: Option<i64>,
}

/// Eingestellte Zeitzone der Anlage (`schedule.timezone`, Vorgabe Berlin).
pub fn plant_time_zone(cfg: &Value) -> &str {
    cfg.pointer("/schedule/timezone").and_then(Value::as_str).filter(|z| !z.is_empty()).unwrap_or(dvhub_types::zones::BERLIN)
}

impl FixedFeedIn {
    /// Aus der ganzen Konfiguration.
    pub fn from_config(cfg: &Value) -> Option<Self> {
        Self::from_optimizer(cfg.get("optimizer")?, plant_time_zone(cfg))
    }

    /// Aus dem Abschnitt `optimizer` und der Zone der Anlage.
    pub fn from_optimizer(optimizer: &Value, time_zone: &str) -> Option<Self> {
        let t = optimizer.get("tariff")?;
        if !t.get("feedInMode")?.as_str()?.eq_ignore_ascii_case("fixed") {
            return None;
        }
        let ct = t.get("feedInCtKwh")?.as_f64().filter(|c| c.is_finite())?;
        let valid_from = t.get("feedInValidFrom").and_then(Value::as_str).filter(|d| !d.is_empty()).map(str::to_string);
        // Ein unlesbares Datum lässt sich nicht einordnen: dann lieber gar kein fester Satz als einer für die falsche Zeit.
        let from_ms = match &valid_from {
            Some(day) => Some(dvhub_types::zones::local_midnight(day, time_zone)?.0),
            None => None,
        };
        Some(Self { ct, valid_from, from_ms })
    }

    /// Gilt die feste Vergütung zum Zeitpunkt `ms`?
    pub fn applies_at(&self, ms: i64) -> bool {
        self.from_ms.is_none_or(|from| ms >= from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nur_ausdruecklich_fest_mit_eingetragenem_satz() {
        let from = |t: Value| FixedFeedIn::from_config(&json!({ "optimizer": { "tariff": t } }));
        for t in [
            Value::Null,
            json!({}),
            json!({ "feedInMode": "spot" }),
            json!({ "feedInMode": "spot", "feedInCtKwh": 28.74 }),
            json!({ "feedInMode": "fixed" }),
            json!({ "feedInMode": "fixed", "feedInCtKwh": null }),
            json!({ "feedInCtKwh": 28.74 }),
            json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "gestern" }),
        ] {
            assert_eq!(from(t.clone()), None, "{t}");
        }
        assert_eq!(FixedFeedIn::from_config(&json!({})), None);
        assert!(from(json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74 })).is_some_and(|f| f.applies_at(0)));
    }

    /// Der Tag beginnt in der eingestellten Zone der Anlage: in Lissabon eine Stunde nach Berlin.
    #[test]
    fn gilt_ab_mitternacht_der_anlage() {
        let beginn = |zone: &str| {
            let t = json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "2026-04-16" });
            FixedFeedIn::from_config(&json!({ "schedule": { "timezone": zone }, "optimizer": { "tariff": t } })).and_then(|f| f.from_ms)
        };
        let berlin = beginn("Europe/Berlin").unwrap_or_default();
        assert_eq!(beginn("Europe/Lisbon"), Some(berlin + 3_600_000));
        let f = FixedFeedIn { ct: 1.0, valid_from: None, from_ms: Some(berlin) };
        assert!(!f.applies_at(berlin - 1) && f.applies_at(berlin));
    }
}
