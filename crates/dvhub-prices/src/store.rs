//! Datenbank-Zugriff der Preis-Module (Node `ctx.telemetryStore`: `writeSamples`, `listSeriesSamples`,
//! `listPriceSlots`, `listMaterializedEnergySlots`).
//!
//! Der Port selbst liegt in `dvhub_core::ports::store` (`dvhub`), die Postgres-Umsetzung baut `dvhub-store`. Ohne Datenbank
//! (`ctx.db` leer) verhält sich `dvhub-prices` wie Node ohne `telemetryStore` (Takt und Abruf laufen, nichts wird gespeichert
//! oder nachgeladen). Zeilen in Node-Form (`{seriesKey, scope, source, quality,
//! ts, resolutionSeconds, value, unit, meta}` bzw. `{ts, source, resolutionSeconds, value}`).

use async_trait::async_trait;
pub use dvhub_core::ports::{PortError, PortResult, PriceStore};
use dvhub_core::{Ctx, Slot};
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};

/// `None` = keine Datenbank (Node `ctx.telemetryStore === null`).
pub type Store = Option<Arc<dyn PriceStore>>;

/// Ablage aus dem `Ctx`: mit Datenbank (`ctx.db`, Node `telemetryStore` angelegt) der Port `ctx.ports.price_store`
/// (`dvhub-store`), bei jedem Zugriff neu gelesen; ohne Datenbank `None`.
pub fn store_from_ctx(ctx: &Ctx) -> Store {
    ctx.db.as_ref().map(|_| Arc::new(SlotPriceStore(ctx.ports.price_store.clone())) as Arc<dyn PriceStore>)
}

/// Reicht an die jeweils eingesetzte Umsetzung des Ports weiter (`dvhub-store` setzt sie beim Verdrahten).
pub struct SlotPriceStore(pub Slot<dyn PriceStore>);

#[async_trait]
impl PriceStore for SlotPriceStore {
    async fn write_samples(&self, rows: Vec<Value>) -> PortResult<()> {
        self.0.get().write_samples(rows).await
    }
    async fn list_series_samples(
        &self,
        series_key: &str,
        scope: Option<&str>,
        start: Option<&str>,
        end: Option<&str>,
    ) -> PortResult<Vec<Value>> {
        self.0.get().list_series_samples(series_key, scope, start, end).await
    }
    async fn list_price_slots(&self, start: &str, end: &str, bucket_seconds: i64) -> PortResult<Vec<Value>> {
        self.0.get().list_price_slots(start, end, bucket_seconds).await
    }
    async fn list_materialized_energy_slots(&self, start: &str, end: &str) -> PortResult<Vec<Value>> {
        self.0.get().list_materialized_energy_slots(start, end).await
    }
    async fn telemetry_bounds(&self) -> PortResult<Value> {
        self.0.get().telemetry_bounds().await
    }
}

/// In-Memory-Stub des Ports (Tests; Abfragen wie die Node-Ablage auf dieser Datenmenge). Die Postgres-Seite baut `dvhub-store`.
#[derive(Default)]
pub struct MemStore {
    pub samples: Mutex<Vec<Value>>,
    pub price_slots: Mutex<Vec<Value>>,
    pub energy_slots: Mutex<Vec<Value>>,
    pub fail_writes: std::sync::atomic::AtomicBool,
    /// Antwort für `telemetry_bounds` (`{earliest, latest}`); `None` = wie eine leere Ablage (`null`/`null`).
    pub bounds: Mutex<Option<Value>>,
}

fn ms(v: Option<&Value>) -> i64 {
    crate::js::ts_of(v).unwrap_or(i64::MIN)
}

#[async_trait]
impl PriceStore for MemStore {
    async fn write_samples(&self, rows: Vec<Value>) -> PortResult<()> {
        if self.fail_writes.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(PortError::Other("Datenbank nicht erreichbar".into()));
        }
        let mut s = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
        for r in rows {
            let key = |x: &Value| (x.get("seriesKey").cloned(), x.get("scope").cloned(), x.get("source").cloned(), ms(x.get("ts")));
            let k = key(&r);
            match s.iter_mut().find(|x| key(x) == k) {
                Some(x) => *x = r,
                None => s.push(r),
            }
        }
        Ok(())
    }
    async fn list_series_samples(
        &self,
        series_key: &str,
        scope: Option<&str>,
        start: Option<&str>,
        end: Option<&str>,
    ) -> PortResult<Vec<Value>> {
        let (a, b) = (start.and_then(crate::js::date_parse), end.and_then(crate::js::date_parse));
        let s = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<Value> = s
            .iter()
            .filter(|x| x.get("seriesKey").and_then(Value::as_str) == Some(series_key))
            .filter(|x| scope.is_none_or(|sc| x.get("scope").and_then(Value::as_str) == Some(sc)))
            .filter(|x| a.is_none_or(|a| ms(x.get("ts")) >= a) && b.is_none_or(|b| ms(x.get("ts")) < b))
            .filter(|x| x.get("value").is_some_and(Value::is_number))
            .map(|x| {
                serde_json::json!({
                    "ts": crate::js::iso(ms(x.get("ts"))),
                    "source": x.get("source").cloned().unwrap_or(Value::Null),
                    "resolutionSeconds": x.get("resolutionSeconds").cloned().unwrap_or(Value::Null),
                    "value": x.get("value").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        out.sort_by_key(|x| ms(x.get("ts")));
        Ok(out)
    }
    async fn list_price_slots(&self, start: &str, end: &str, _bucket_seconds: i64) -> PortResult<Vec<Value>> {
        let (a, b) = (crate::js::date_parse(start).unwrap_or(i64::MIN), crate::js::date_parse(end).unwrap_or(i64::MAX));
        let s = self.price_slots.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(s.iter().filter(|x| (a..b).contains(&ms(x.get("ts")))).cloned().collect())
    }
    async fn list_materialized_energy_slots(&self, start: &str, end: &str) -> PortResult<Vec<Value>> {
        let (a, b) = (crate::js::date_parse(start).unwrap_or(i64::MIN), crate::js::date_parse(end).unwrap_or(i64::MAX));
        let s = self.energy_slots.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(s.iter().filter(|x| (a..b).contains(&ms(x.get("ts")))).cloned().collect())
    }
    async fn telemetry_bounds(&self) -> PortResult<Value> {
        let b = self.bounds.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Ok(b.unwrap_or_else(|| serde_json::json!({ "earliest": null, "latest": null })))
    }
}

/// `buildPriceTelemetrySamples(rows, {source, scope, resolutionSeconds})` (telemetry-runtime.js).
pub fn build_price_telemetry_samples(rows: &[Value], source: &str, scope: &str, resolution_seconds: i64) -> Vec<Value> {
    let mut out = Vec::new();
    for row in rows {
        let ts = crate::js::iso(crate::js::number(row.get("ts")) as i64);
        let res = {
            let r = crate::js::number(row.get("resolutionSeconds"));
            if r.is_finite() && r != 0.0 { r } else { resolution_seconds as f64 }
        };
        for (key, field, unit) in [("price_eur_mwh", "eur_mwh", "EUR/MWh"), ("price_ct_kwh", "ct_kwh", "ct/kWh")] {
            let v = crate::js::number(row.get(field));
            if row.get(field).is_some_and(|x| !x.is_null()) && v.is_finite() {
                out.push(serde_json::json!({
                    "seriesKey": key, "ts": ts, "resolutionSeconds": crate::js::jnum(res), "scope": scope, "source": source,
                    "quality": "raw", "value": crate::js::jnum(v), "unit": unit
                }));
            }
        }
    }
    out
}
