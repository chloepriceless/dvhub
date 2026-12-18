//! Tarif-Funktionen (Port `ctx.ports.tariff_model`, `dvhub-prices` → `dvhub-history`) und anzulegende Werte für die Historie.

use serde_json::Value;

/// Anzulegende Werte (Node `getApplicableValueSummary({year, pvPlants})`; die Zusammenfassung kann eine Funktion
/// `getApplicableValueCtKwh({commissionedAt, kwp, feedType})` tragen).
pub trait ApplicableValues: Send + Sync {
    /// Zusammenfassung (JSON-Teil: `applicableValueCtKwhByMonth`, `updatedAt`, …).
    fn summary(&self, year: Option<i64>, pv_plants: &Value) -> Value;
    /// Gibt es `getApplicableValueCtKwh`?
    fn has_lookup(&self) -> bool {
        false
    }
    /// `getApplicableValueCtKwh({commissionedAt, kwp, feedType})` (JS-Wert, `null`/`undefined` → `Value::Null`).
    fn lookup(&self, _summary: &Value, _commissioned_at: &Value, _kwp: f64, _feed_type: Option<&str>) -> Value {
        Value::Null
    }
}

/// Feste Zusammenfassung ohne Nachschlage-Funktion (Node-Vorgabe `() => ({ applicableValueCtKwhByMonth: {} })`).
pub struct StaticApplicableValues(pub Value);

impl ApplicableValues for StaticApplicableValues {
    fn summary(&self, _year: Option<i64>, _pv_plants: &Value) -> Value {
        self.0.clone()
    }
}

/// Zukunft ohne Lebensdauer-Bindung.
pub type BoxFut<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>>;

/// Lader je Anfrage: `(year, pvPlants)` → anzulegende Werte mit vorab nachgeschlagenen Werten.
pub type ApplicableLoader = std::sync::Arc<dyn Fn(Option<i64>, Value) -> BoxFut<std::sync::Arc<dyn ApplicableValues>> + Send + Sync>;

/// `capacityKwhForDay(day)` (kWh oder `None`).
pub type CapacityForDay = std::sync::Arc<dyn Fn(&str) -> Option<f64> + Send + Sync>;

/// `getStorageEfficiency({from, toExclusive, capacityKwhForDay})` → `{capability, totals}`; `None` = Fehler/kein Wert.
pub type StorageEfficiencyFn = std::sync::Arc<dyn Fn(String, String, CapacityForDay) -> BoxFut<Option<Value>> + Send + Sync>;

/// Anzulegende Werte über den Port `MarketValues` (`dvhub-prices`), je Anfrage vorab geladen: die Zusammenfassung und für jede
/// Anlage die Werte für `feedType` ohne Angabe (Vorgabe der Zusammenfassung `partial`), `full` und `partial`.
pub struct PortApplicable {
    summary: Value,
    lookups: Vec<(String, u64, String, Option<f64>)>,
}

impl PortApplicable {
    /// Lädt über `ctx.ports.market_values`; ohne Dienst (`Null`) die Node-Vorgabe ohne Nachschlage-Funktion.
    pub async fn load(
        mv: std::sync::Arc<dyn dvhub_core::ports::MarketValues>,
        year: Option<i64>,
        plants: Value,
    ) -> std::sync::Arc<dyn ApplicableValues> {
        let y = year.unwrap_or(0) as i32;
        let summary = mv.applicable_values_by_month(y, &plants).await;
        if summary.is_null() {
            return std::sync::Arc::new(StaticApplicableValues(serde_json::json!({ "applicableValueCtKwhByMonth": {} })));
        }
        let mut lookups = Vec::new();
        for p in plants.as_array().map(Vec::as_slice).unwrap_or_default() {
            let kwp = crate::jsv::number(dvhub_config::effective_pv::premium_kwp_of(p));
            if !kwp.is_finite() || kwp <= 0.0 {
                continue;
            }
            let at = p.get("commissionedAt").and_then(Value::as_str).unwrap_or_default().to_string();
            for feed in ["partial", "full"] {
                let v = mv.applicable_value_ct_kwh(y, &at, kwp, feed).await;
                lookups.push((at.clone(), kwp.to_bits(), feed.to_string(), v));
            }
        }
        std::sync::Arc::new(Self { summary, lookups })
    }
}

impl ApplicableValues for PortApplicable {
    fn summary(&self, _year: Option<i64>, _pv_plants: &Value) -> Value {
        self.summary.clone()
    }
    fn has_lookup(&self) -> bool {
        true
    }
    fn lookup(&self, _summary: &Value, commissioned_at: &Value, kwp: f64, feed_type: Option<&str>) -> Value {
        let at = commissioned_at.as_str().unwrap_or_default();
        let feed = feed_type.unwrap_or("partial");
        self.lookups
            .iter()
            .find(|(a, k, f, _)| a == at && *k == kwp.to_bits() && f == feed)
            .and_then(|(_, _, _, v)| *v)
            .map_or(Value::Null, crate::jsv::jn)
    }
}
