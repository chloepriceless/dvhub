//! Feste Einspeisevergütung in der Historie (Issue #49, Rust-eigen).
//!
//! Regel: Ist der Einspeise-Modus ausdrücklich `fixed` **und** ein Satz eingetragen (`optimizer.tariff.feedInCtKwh`, dasselbe
//! Feld wie im Planer), bewertet DVhub die Einspeisung ab `feedInValidFrom` mit diesem Satz, sonst mit dem Börsenpreis.
//!
//! Die Vorgabe des Planers (kein Modus → fest, kein Satz → 7,78 ct) gilt hier bewusst nicht: Sie sagt nichts über den Vertrag
//! der Anlage, und ein Direktvermarkter ohne gesetzten Modus bekäme sonst falsche Erlöse.

use crate::eeg_rules::{NegPriceRule, get_eeg_negative_price_rule};
use crate::history_runtime::{earliest_commissioning, summarize_premium_capacity};
use serde_json::{Map, Value, json};

/// Feld der Viertelstunde mit dem Satz der festen Vergütung (0 = nach §51 EEG ohne Vergütung). Fehlt es, gilt der Börsenpreis.
pub(crate) const SLOT_FIELD: &str = "fixedFeedInCtKwh";

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FixedFeedIn {
    pub ct: f64,
    /// Erster Tag (JJJJ-MM-TT); `None` = immer (eine EEG-Vergütung gilt ab Inbetriebnahme 20 Jahre).
    pub valid_from: Option<String>,
}

impl FixedFeedIn {
    /// Aus der `optimizer`-Konfiguration.
    pub fn from_optimizer(optimizer: Option<&Value>) -> Option<Self> {
        let t = optimizer?.get("tariff")?;
        if !t.get("feedInMode")?.as_str()?.eq_ignore_ascii_case("fixed") {
            return None;
        }
        let ct = t.get("feedInCtKwh")?.as_f64().filter(|c| c.is_finite())?;
        let valid_from = t.get("feedInValidFrom").and_then(Value::as_str).filter(|d| !d.is_empty()).map(str::to_string);
        Some(Self { ct, valid_from })
    }

    /// Satz am örtlichen Tag `date`; `None` = noch nicht gültig.
    pub fn ct_at(&self, date: &str, neg_price_affected: bool) -> Option<f64> {
        if self.valid_from.as_deref().is_some_and(|from| date < from) {
            return None;
        }
        Some(if neg_price_affected { 0.0 } else { self.ct })
    }

    /// Für den Prüfwert der Monatsablage und die Antwort.
    pub fn to_json(&self) -> Value {
        json!({ "ctKwh": crate::jsv::jn(self.ct), "validFrom": self.valid_from })
    }
}

/// Einspeisepreis der Viertelstunde: fester Satz, sonst Börsenpreis.
pub(crate) fn slot_price(slot: &Map<String, Value>) -> Option<&Value> {
    slot.get(SLOT_FIELD).or_else(|| slot.get("marketPriceCtKwh"))
}

/// §51-Regel der Anlage (`userEnergyPricing.pvPlants`): früheste Inbetriebnahme und Größe.
pub(crate) fn neg_price_rule(plants: Option<&Value>) -> NegPriceRule {
    get_eeg_negative_price_rule(Some(&earliest_commissioning(plants)), summarize_premium_capacity(plants))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nur_ausdruecklich_fest_mit_eingetragenem_satz() {
        let from = |t: Value| FixedFeedIn::from_optimizer(Some(&json!({ "tariff": t })));
        for t in [
            Value::Null,
            json!({}),
            json!({ "feedInMode": "spot" }),
            json!({ "feedInMode": "spot", "feedInCtKwh": 28.74 }),
            json!({ "feedInMode": "fixed" }),
            json!({ "feedInMode": "fixed", "feedInCtKwh": null }),
            json!({ "feedInCtKwh": 28.74 }),
        ] {
            assert_eq!(from(t.clone()), None, "{t}");
        }
        assert_eq!(FixedFeedIn::from_optimizer(None), None);
        let ab = from(json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "2026-04-16" })).expect("fester Satz");
        assert_eq!(
            (ab.ct_at("2026-04-15", false), ab.ct_at("2026-04-16", false), ab.ct_at("2026-04-16", true)),
            (None, Some(28.74), Some(0.0))
        );
    }
}
