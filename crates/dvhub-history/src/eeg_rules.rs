//! `eeg-rules.js` @84694cce – §51 EEG Negativpreis-Regel, Einspeisevergütung (AW − Abzug).

use serde_json::{Value, json};

/// Node `EV_DEDUCTION_CT_KWH`.
pub const EV_DEDUCTION_CT_KWH: f64 = 0.4;
/// Node `EV_DEDUCTION_ISMS_CT_KWH`.
pub const EV_DEDUCTION_ISMS_CT_KWH: f64 = 0.2;

/// Ergebnis von [`get_eeg_negative_price_rule`] (Node-Objekt `{rule, minKwp?, tiers?, description?}`).
#[derive(Debug, Clone, PartialEq)]
pub struct NegPriceRule {
    pub rule: &'static str,
    pub min_kwp: Option<f64>,
    /// Jahr → Stunden (nur `tiered`).
    pub tiers: Option<&'static [(i64, f64)]>,
    pub description: &'static str,
}

impl NegPriceRule {
    /// Wie das Node-Objekt (Schlüsselreihenfolge für `JSON.stringify` im Prüfwert der Ablage).
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("rule".into(), json!(self.rule));
        if let Some(k) = self.min_kwp {
            m.insert("minKwp".into(), crate::jsv::jn(k));
        }
        if let Some(t) = self.tiers {
            m.insert("tiers".into(), Value::Object(t.iter().map(|(y, h)| (y.to_string(), crate::jsv::jn(*h))).collect()));
        }
        m.insert("description".into(), json!(self.description));
        Value::Object(m)
    }

    /// Stundenregel (6h/4h/gestaffelt).
    pub fn hour_based(&self) -> bool {
        self.rule != "none" && self.rule != "15min"
    }
}

const TIERS_2023: &[(i64, f64)] = &[(2023, 4.0), (2024, 3.0)];

struct Entry {
    from: &'static str,
    before: Option<&'static str>,
    min_kwp: f64,
    rule: &'static str,
    tiers: Option<&'static [(i64, f64)]>,
    description: &'static str,
}

/// Node `NEGATIVE_PRICE_RULES` (neueste zuerst).
const RULES: &[Entry] = &[
    Entry {
        from: "2025-02-25",
        before: None,
        min_kwp: 2.0,
        rule: "15min",
        tiers: None,
        description: "§51/51a/51b EEG 2023 (Solarspitzengesetz): Kürzung bei jeder negativen Viertelstunde",
    },
    Entry {
        from: "2023-01-01",
        before: Some("2025-02-25"),
        min_kwp: 400.0,
        rule: "tiered",
        tiers: Some(TIERS_2023),
        description: "§51 EEG 2023 (Übergangsstufen): 4h/3h abgestufte Kürzungsregel",
    },
    Entry {
        from: "2021-01-01",
        before: Some("2023-01-01"),
        min_kwp: 400.0,
        rule: "4h",
        tiers: None,
        description: "§51 EEG 2021: Kürzung ab 4 aufeinanderfolgenden negativen Stunden",
    },
    Entry {
        from: "2016-01-01",
        before: Some("2021-01-01"),
        min_kwp: 500.0,
        rule: "6h",
        tiers: None,
        description: "§51 EEG 2017: Kürzung ab 6 aufeinanderfolgenden negativen Stunden",
    },
];

/// `getEegNegativePriceRule({commissionedAt, kwp})`; `kwp` als JS-Wert (`Number(kwp)`).
pub fn get_eeg_negative_price_rule(commissioned_at: Option<&Value>, kwp: Option<f64>) -> NegPriceRule {
    let none = |d: &'static str| NegPriceRule { rule: "none", min_kwp: None, tiers: None, description: d };
    let at = match commissioned_at {
        Some(Value::String(s)) if !s.is_empty() => s.as_str(),
        _ => return none("Keine Kürzung: kein Inbetriebnahmedatum angegeben"),
    };
    let kwp = kwp.unwrap_or(0.0);
    if !kwp.is_finite() || kwp <= 0.0 {
        return none("Keine Kürzung: ungültige Anlagengröße");
    }
    for e in RULES {
        if at >= e.from && e.before.is_none_or(|b| at < b) && kwp >= e.min_kwp {
            return NegPriceRule { rule: e.rule, min_kwp: Some(e.min_kwp), tiers: e.tiers, description: e.description };
        }
    }
    none("Keine Kürzung: Anlage vor 2016 in Betrieb genommen oder unter Schwellenwert")
}

/// `getFeedInCompensationCtKwh({applicableValueCtKwh, hasSmartMeter})`.
pub fn get_feed_in_compensation_ct_kwh(applicable_value_ct_kwh: Option<f64>, has_smart_meter: bool) -> Option<f64> {
    let aw = applicable_value_ct_kwh?;
    if !aw.is_finite() {
        return None;
    }
    let d = if has_smart_meter { EV_DEDUCTION_ISMS_CT_KWH } else { EV_DEDUCTION_CT_KWH };
    Some(crate::jsv::round2(aw - d))
}

/// `isNegativePriceSlotAffected({rule, marketPriceCtKwh, consecutiveNegativeHours, year, tiers})`.
pub fn is_negative_price_slot_affected(rule: &NegPriceRule, market_price_ct_kwh: f64, consecutive_hours: f64, year: Option<i64>) -> bool {
    match rule.rule {
        "6h" => consecutive_hours >= 6.0,
        "4h" => consecutive_hours >= 4.0,
        "15min" => market_price_ct_kwh < 0.0,
        "tiered" => {
            let threshold = match (rule.tiers, year) {
                (Some(t), Some(y)) => t.iter().find(|(ty, _)| *ty == y).map_or(4.0, |(_, h)| *h),
                _ => 4.0,
            };
            consecutive_hours >= threshold
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regeln_wie_node() {
        let r = get_eeg_negative_price_rule(Some(&json!("2024-03-01")), Some(29.7));
        assert_eq!(r.rule, "none");
        assert_eq!(r.to_json()["description"], "Keine Kürzung: Anlage vor 2016 in Betrieb genommen oder unter Schwellenwert");
        let r = get_eeg_negative_price_rule(Some(&json!("2025-03-01")), Some(10.0));
        assert_eq!(r.to_json(), json!({"rule": "15min", "minKwp": 2, "description": RULES[0].description}));
        let r = get_eeg_negative_price_rule(Some(&json!("2023-05-01")), Some(500.0));
        assert_eq!(r.to_json()["tiers"], json!({"2023": 4, "2024": 3}));
        assert!(is_negative_price_slot_affected(&r, 0.0, 3.0, Some(2024)));
        assert!(!is_negative_price_slot_affected(&r, 0.0, 3.0, Some(2025)));
        assert_eq!(get_feed_in_compensation_ct_kwh(Some(8.2), false), Some(7.8));
        assert_eq!(get_feed_in_compensation_ct_kwh(None, false), None);
    }
}
