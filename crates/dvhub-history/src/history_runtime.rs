//! `history-runtime.js` @84694cce – Historie Tag/Woche/Monat/Jahr/Alle mit Monatsablage, Tarif-Auswertung,
//! Marktprämie, §51-Verlängerung, DV-Vergleich, Ladestand-Randkorrektur; dazu die API-Handler
//! (`createHistoryApiHandlers`: Zusammenfassung, Tarif-Streuung, CSV, MiSpeL).
//!
//! Die Objekte (Slots, Zeilen, Summen) sind wie in Node JSON-Objekte mit denselben Feldnamen: so bleibt die
//! Monatsablage (`history_summary_cache`, `SUMMARY_CACHE_VERSION`) zwischen Node und Rust austauschbar, und die
//! Antworten sind feldgleich. Additionen laufen in derselben Reihenfolge wie in Node (bitgleiche Summen).

use crate::eeg_extension::{extension_from_vollast, vollast_viertelstunden};
use crate::eeg_rules::{NegPriceRule, get_feed_in_compensation_ct_kwh, is_negative_price_slot_affected};
use crate::feed_in::{self, FeedIn, Kind};
use crate::history_tariff::{self as ht, TariffSums};
use crate::jsv::{
    add_days, date_utc_ms, days_in_month, fin, fin_strict, is_date_only, iso, jn, jo, local_date, local_midnight_iso, local_month,
    local_time_label, local_year, num0, number, parse_date_only, parse_ms, round2, start_of_month, start_of_week, start_of_year, truthy,
};
use crate::market_premium::{MonthKwh, compute_market_premium, merge_market_value_summaries};
use crate::store::HistoryStore;
use crate::tariff_model::ApplicableValues;
use dvhub_config::effective_pv::{control_plants_kwp, premium_kwp_of, premium_plants_kwp, visible_plants};
use dvhub_config::fixed_feed_in::FixedFeedIn;
use dvhub_config::js::{stringify, to_js_string};
use dvhub_core::ports::TariffModel;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::io::{Read, Write};
use std::pin::Pin;
use std::sync::Arc;

mod calc;
mod charts;
mod common;
mod deps;
mod month_cache;
mod months;
mod premium;
mod price_index;
mod range;
mod rows;
mod summary;
mod values;

use self::calc::*;
use self::charts::*;
pub use self::common::*;
pub use self::deps::*;
use self::month_cache::*;
use self::premium::*;
pub(crate) use self::price_index::*;
pub use self::range::*;
use self::rows::*;
pub(crate) use self::summary::earliest_commissioning;
pub use self::values::*;

/// Fehler von `getSummary` (Node wirft).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct HistoryError(pub String);

impl From<crate::pg::DbError> for HistoryError {
    fn from(e: crate::pg::DbError) -> Self {
        HistoryError(e.message)
    }
}

/// Node `createHistoryRuntime(...)`.
pub struct HistoryRuntime {
    pub deps: HistoryDeps,
}

impl HistoryRuntime {
    pub fn new(deps: HistoryDeps) -> Self {
        Self { deps }
    }

    fn current_berlin_date(&self) -> String {
        local_date((self.deps.now_ms)())
    }

    pub(crate) async fn list_energy_slots_pub(&self, start: &str, end: &str) -> Result<Vec<Value>, HistoryError> {
        self.list_energy_slots_for_range(start, end).await
    }

    async fn list_energy_slots_for_range(&self, start: &str, end: &str) -> Result<Vec<Value>, HistoryError> {
        let m = self.deps.store.list_materialized_energy_slots(start, end).await?;
        if !m.is_empty() {
            return Ok(m);
        }
        Ok(self.deps.store.list_aggregated_energy_slots(start, end).await?.unwrap_or(m))
    }
}

impl HistoryRuntime {
    /// `mispelKwp(mispel)`.
    fn mispel_kwp(&self, mispel: &Value) -> Option<f64> {
        let own = number(mispel.get("pvKwp"));
        if own.is_finite() && own > 0.0 {
            return Some(own);
        }
        let fc = number((self.deps.forecast_config)().get("pv").and_then(|p| p.get("totalKwp")));
        if fc.is_finite() && fc > 0.0 {
            return Some(fc);
        }
        let plants = (self.deps.pricing)().get("pvPlants").and_then(Value::as_array).cloned().unwrap_or_default();
        let fixed: Vec<Value> = plants.into_iter().filter(|p| p.get("kwpSource").and_then(Value::as_str) != Some("plant")).collect();
        let sum = control_plants_kwp(Some(&Value::Array(fixed)));
        (sum > 0.0).then_some(sum)
    }

    /// `getMispelOverview({year})`. Ohne MiSpeL-Option (`mode` none) vollständig; Pauschal/Abgrenzung: offen (P12.md).
    pub async fn get_mispel_overview(&self, year: i64) -> Result<Value, HistoryError> {
        let opt_cfg = (self.deps.optimizer)();
        let mispel = opt_cfg.get("mispel").cloned().unwrap_or(json!({}));
        let mode = mispel.get("mode").and_then(Value::as_str).filter(|m| matches!(*m, "pauschal" | "abgrenzung")).unwrap_or("none");
        let changes = mispel.get("changes").filter(|v| v.is_array()).cloned().unwrap_or(json!([]));
        let kwp = self.mispel_kwp(&mispel);
        let start = mispel.get("startDate").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
        let mut base = json!({ "ok": true, "festlegung": crate::mispel_calc::FESTLEGUNG, "mode": mode, "year": year,
                               "startDate": start, "kwp": opt(kwp), "changes": changes });
        if mode == "none" {
            base["perioden"] = json!([]);
            return Ok(base);
        }
        crate::mispel_calc::overview(self, &mut base, &opt_cfg, &mispel, mode, year, kwp).await?;
        Ok(base)
    }
}

/// Unbenutzte Helfer bewusst behalten (Node-Gegenstücke für spätere Teile).
#[allow(dead_code)]
fn unused(_: &HashSet<String>) -> i64 {
    date_utc_ms(2026, 1, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// S13-Historie P0: Monat 13 darf nicht abstürzen (Node: `distArr[12] || 0`).
    #[test]
    fn expected_pv_kwh_mit_ungueltigem_monat_stuerzt_nicht_ab() {
        let range = ViewRange { start_date: "2026-13-01".into(), end_date_exclusive: "2026-13-02".into() };
        let pricing = json!({ "pvPotentialKwhAnnual": 9000 });
        assert_eq!(compute_expected_pv_kwh("day", &range, &pricing, None), Some(0.0));
        // Monat 0: Node-Zeichenvergleich läuft in den echten Dezember; nur ohne Absturz.
        let r0 = ViewRange { start_date: "2026-00-10".into(), end_date_exclusive: "2026-00-11".into() };
        assert!(compute_expected_pv_kwh("day", &r0, &pricing, Some(vec![1.0; 12])).is_some());
    }
}
