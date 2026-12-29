//! Was ist eingespeister Strom wert? (Issue #49, Rust-eigen)
//!
//! Diese eine Stelle beantwortet das für Historie, entgangene Einspeisung, „Erlös heute“ und die Karten:
//! - Gilt eine eingetragene feste Vergütung ([`FixedFeedIn`]), zählt ihr Satz. Streicht §51 EEG die Vergütung, zählt 0;
//!   fehlt der Börsenpreis und könnte §51 streichen, ist der Wert unbekannt.
//! - Sonst zählt der Börsenpreis, wie immer je Viertelstunde auf Cent gerundet; fehlt er, ist der Wert unbekannt.

use crate::eeg_rules::{NegPriceRule, get_eeg_negative_price_rule, is_negative_price_slot_affected};
use crate::history_runtime::{earliest_commissioning, summarize_premium_capacity};
use crate::jsv::round2;
use dvhub_config::fixed_feed_in::{FixedFeedIn, plant_time_zone};
use serde_json::{Map, Value, json};

/// Feld der Viertelstunde, solange die feste Vergütung gilt: ihr Satz (0 = nach §51 gestrichen, `null` = Börsenpreis fehlt).
/// Ohne das Feld gilt der Börsenpreis.
pub(crate) const SLOT_FIELD: &str = "fixedFeedInCtKwh";
/// Summenfelder, nur bei eingetragener fester Vergütung: fest bewertete kWh und kWh aus der Zeit davor.
pub(crate) const FIXED_KWH: &str = "fixedFeedInKwh";
pub(crate) const BEFORE_KWH: &str = "beforeFixedFeedInKwh";

/// Woher der Wert einer Einspeisung stammt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Fixed,
    Market,
    Unknown,
}

/// Wert einer Einspeisung zu einem Zeitpunkt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Price {
    /// ct/kWh; `None` = unbekannt.
    pub ct: Option<f64>,
    /// Die feste Vergütung gilt zu diesem Zeitpunkt (auch wenn der Wert unbekannt ist).
    pub fixed_applies: bool,
}

impl Price {
    pub fn kind(&self) -> Kind {
        match (self.ct, self.fixed_applies) {
            (None, _) => Kind::Unknown,
            (Some(_), true) => Kind::Fixed,
            (Some(_), false) => Kind::Market,
        }
    }

    /// Beträge am Börsenpreis runden wie bisher je Viertelstunde; mit fester Vergütung rundet erst die Summe
    /// (0,02 kWh × 28,74 ct sind 0,57 ct).
    pub fn round(&self, x: f64) -> f64 {
        if self.fixed_applies { x } else { round2(x) }
    }

    /// Wert von `kwh` in Euro; `None` = unbekannt.
    pub fn eur(&self, kwh: f64) -> Option<f64> {
        self.ct.map(|ct| self.round((kwh * ct) / 100.0))
    }

    /// Wie [`Self::eur`] für eine selbst verbrauchte Menge: ohne Menge 0, auch wenn der Preis fehlt.
    pub fn eur_of_share(&self, kwh: f64) -> Option<f64> {
        if kwh > 0.0 { self.eur(kwh) } else { Some(0.0) }
    }
}

/// Bewertung der Einspeisung einer Anlage.
#[derive(Debug, Clone)]
pub(crate) struct FeedIn {
    pub fixed: Option<FixedFeedIn>,
    pub neg_rule: NegPriceRule,
}

impl FeedIn {
    pub fn new(fixed: Option<FixedFeedIn>, plants: Option<&Value>) -> Self {
        Self { fixed, neg_rule: neg_price_rule(plants) }
    }

    pub fn from_config(cfg: &Value) -> Self {
        Self::new(FixedFeedIn::from_config(cfg), cfg.pointer("/userEnergyPricing/pvPlants"))
    }

    /// Wert zum Zeitpunkt `ms`; `neg_affected`: §51 streicht die Vergütung.
    pub fn price(&self, ms: i64, market: Option<f64>, neg_affected: bool) -> Price {
        match self.fixed.as_ref().filter(|f| f.applies_at(ms)) {
            None => Price { ct: market, fixed_applies: false },
            Some(f) => {
                let ct = match market {
                    None if self.neg_rule.rule != "none" => None,
                    _ if neg_affected => Some(0.0),
                    _ => Some(f.ct),
                };
                Price { ct, fixed_applies: true }
            }
        }
    }

    /// Wie [`Self::price`], wo nur der eine Preis bekannt ist („Erlös heute“, Karten): Von den §51-Regeln zählt hier nur die je
    /// Viertelstunde. Die Stundenregeln gelten ab 400 kWp, und dort gibt es keine feste Vergütung mehr.
    pub fn price_alone(&self, ms: i64, market: Option<f64>) -> Price {
        self.price(ms, market, market.is_some_and(|m| is_negative_price_slot_affected(&self.neg_rule, m, 0.0, None)))
    }

    /// [`Self::price_alone`] als SQL-Ausdruck (ct/kWh, unbekannt = 0 wie bisher in den Karten); `ts` und `market` sind Spalten.
    pub fn sql_ct(&self, ts: &str, market: &str) -> String {
        let spot = format!("COALESCE({market}, 0)");
        let Some(f) = &self.fixed else { return spot };
        let ct = f.ct.to_string();
        let fixed = match self.neg_rule.rule {
            "none" => ct,
            "15min" => format!("CASE WHEN {market} >= 0 THEN {ct} ELSE 0 END"),
            _ => format!("CASE WHEN {market} IS NULL THEN 0 ELSE {ct} END"),
        };
        match f.from_ms {
            None => fixed,
            Some(from) => format!("CASE WHEN {ts} >= TIMESTAMPTZ '{}' THEN {fixed} ELSE {spot} END", crate::jsv::iso(from)),
        }
    }

    /// Kennung für Zwischenspeicher: leer ohne feste Vergütung, sonst alles, wovon der Wert abhängt.
    pub fn cache_tag(&self) -> String {
        self.fixed.as_ref().map_or_else(String::new, |f| format!("~{}~{:?}~{}", f.ct, f.from_ms, self.neg_rule.rule))
    }
}

/// Satz und Datum für die Antwort.
pub(crate) fn fixed_to_json(f: &FixedFeedIn) -> Value {
    json!({ "ctKwh": crate::jsv::jn(f.ct), "validFrom": f.valid_from })
}

/// Satz und Beginn (Zeitpunkt, also samt Zeitzone) für den Prüfwert der Monatsablage.
pub(crate) fn fixed_fingerprint(f: &FixedFeedIn) -> Value {
    json!({ "ctKwh": crate::jsv::jn(f.ct), "fromMs": f.from_ms })
}

/// Zeitzone der Anlage aus der Konfiguration.
pub(crate) fn time_zone(cfg: &Value) -> String {
    plant_time_zone(cfg).to_string()
}

/// Einspeisepreis einer bewerteten Viertelstunde: fester Satz, sonst Börsenpreis.
pub(crate) fn slot_price(slot: &Map<String, Value>) -> Option<&Value> {
    slot.get(SLOT_FIELD).or_else(|| slot.get("marketPriceCtKwh"))
}

/// Nur feste Vergütung in dieser Summe: Sie galt, und davor wurde nichts eingespeist.
pub(crate) fn only_fixed(sum: &Map<String, Value>) -> bool {
    sum.contains_key(FIXED_KWH) && !sum.contains_key(BEFORE_KWH)
}

/// §51-Regel der Anlage (`userEnergyPricing.pvPlants`): früheste Inbetriebnahme und Größe.
pub(crate) fn neg_price_rule(plants: Option<&Value>) -> NegPriceRule {
    get_eeg_negative_price_rule(Some(&earliest_commissioning(plants)), summarize_premium_capacity(plants))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wert_nach_vertrag_paragraf_51_und_boersenpreis() {
        let fixed = || Some(FixedFeedIn { ct: 28.74, valid_from: None, from_ms: Some(1_000) });
        let ohne = FeedIn::new(fixed(), None);
        let mit = FeedIn::new(fixed(), Some(&json!([{ "kwp": 10, "commissionedAt": "2025-03-01" }])));
        for (f, ms, market, kind, ct) in [
            (&ohne, 999, Some(5.0), Kind::Market, Some(5.0)),
            (&ohne, 999, None, Kind::Unknown, None),
            (&ohne, 1_000, None, Kind::Fixed, Some(28.74)),
            (&ohne, 1_000, Some(-5.0), Kind::Fixed, Some(28.74)),
            (&mit, 1_000, Some(5.0), Kind::Fixed, Some(28.74)),
            (&mit, 1_000, Some(-5.0), Kind::Fixed, Some(0.0)),
            (&mit, 1_000, None, Kind::Unknown, None),
            (&mit, 999, Some(-5.0), Kind::Market, Some(-5.0)),
        ] {
            let p = f.price_alone(ms, market);
            assert_eq!((p.kind(), p.ct), (kind, ct), "{ms} {market:?} {}", f.neg_rule.rule);
        }
        // Gerundet wird je Viertelstunde nur am Börsenpreis.
        assert_eq!(ohne.price_alone(0, Some(28.74)).eur(0.02), Some(0.01));
        assert!(ohne.price_alone(1_000, None).eur(0.02).is_some_and(|e| (e - 0.005_748).abs() < 1e-12));
    }

    #[test]
    fn ohne_feste_verguetung_bleiben_sql_und_kennung_wie_sie_waren() {
        let spot = FeedIn::new(None, None);
        assert_eq!((spot.sql_ct("f.ts", "p.x").as_str(), spot.cache_tag().as_str()), ("COALESCE(p.x, 0)", ""));
    }
}
