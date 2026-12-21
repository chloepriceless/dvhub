//! S13-Historie P1: Datenbankfehler bei `/api/history/mispel` werden gemeldet statt als leere Monate verrechnet.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::ports::TariffModel;
use dvhub_history::history_runtime::{HistoryDeps, HistoryRuntime};
use dvhub_history::pg::{DbError, DbResult};
use dvhub_history::store::{CacheEntry, HistoryStore, SectionFp};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

struct Tarif;
impl TariffModel for Tarif {}

/// Ablage mit festen Zeilen (für die Preis-Tests unten).
struct Fest {
    energy: Vec<Value>,
    prices: Vec<Value>,
}

#[async_trait]
impl HistoryStore for Fest {
    async fn list_materialized_energy_slots(&self, _s: &str, _e: &str) -> DbResult<Vec<Value>> {
        Ok(self.energy.clone())
    }
    async fn list_price_slots(&self, _s: &str, _e: &str) -> DbResult<Vec<Value>> {
        Ok(self.prices.clone())
    }
    async fn history_section_fingerprints(&self, _b: &[String]) -> DbResult<Vec<SectionFp>> {
        Ok(vec![])
    }
    async fn get_history_cache_entries(&self, _p: &str) -> DbResult<HashMap<String, CacheEntry>> {
        Ok(HashMap::new())
    }
    async fn put_history_cache_entry(&self, _k: &str, _f: &str, _p: &[u8]) -> DbResult<()> {
        Ok(())
    }
    async fn get_series_boundary_values(&self, _k: &str, _s: &str, _e: &str) -> DbResult<(Option<f64>, Option<f64>)> {
        Ok((None, None))
    }
}

/// Ablage, deren Preisabfrage (oder Energieabfrage) scheitert.
struct Kaputt {
    preise_kaputt: bool,
}

#[async_trait]
impl HistoryStore for Kaputt {
    async fn list_materialized_energy_slots(&self, _s: &str, _e: &str) -> DbResult<Vec<Value>> {
        if self.preise_kaputt { Ok(vec![]) } else { Err(DbError::msg("Verbindung weg")) }
    }
    async fn list_price_slots(&self, _s: &str, _e: &str) -> DbResult<Vec<Value>> {
        if self.preise_kaputt { Err(DbError::msg("Verbindung weg")) } else { Ok(vec![]) }
    }
    async fn history_section_fingerprints(&self, _b: &[String]) -> DbResult<Vec<SectionFp>> {
        Ok(vec![])
    }
    async fn get_history_cache_entries(&self, _p: &str) -> DbResult<HashMap<String, CacheEntry>> {
        Ok(HashMap::new())
    }
    async fn put_history_cache_entry(&self, _k: &str, _f: &str, _p: &[u8]) -> DbResult<()> {
        Ok(())
    }
    async fn get_series_boundary_values(&self, _k: &str, _s: &str, _e: &str) -> DbResult<(Option<f64>, Option<f64>)> {
        Ok((None, None))
    }
}

fn runtime(preise_kaputt: bool) -> HistoryRuntime {
    let mut d = HistoryDeps::new(Arc::new(Kaputt { preise_kaputt }), Arc::new(Tarif));
    d.optimizer = Arc::new(|| json!({ "mispel": { "mode": "pauschal", "kwp": 10, "startDate": "2026-01-01" } }));
    d.current_date = Arc::new(|| "2026-06-15".to_string());
    HistoryRuntime::new(d)
}

#[tokio::test]
async fn mispel_meldet_datenbankfehler() {
    for preise_kaputt in [false, true] {
        let r = runtime(preise_kaputt).get_mispel_overview(2026).await;
        assert!(r.is_err(), "preise_kaputt={preise_kaputt}: Fehler muss durchgereicht werden, nicht leere Monate: {r:?}");
    }
}

/// S13-Historie P1: nur `priceEurMwh` gespeichert (manueller Import) → Einspeisung wird mit EUR/MWh / 10 bewertet.
#[tokio::test]
async fn nur_eur_mwh_preis_wird_als_markt_preis_bewertet() {
    let energy = vec![json!({ "ts": "2026-11-02T10:00:00.000Z", "importKwh": 0, "exportKwh": 1, "solarToGridKwh": 1, "pvKwh": 1 })];
    let prices = vec![json!({ "ts": "2026-11-02T10:00:00.000Z", "priceCtKwh": null, "priceEurMwh": 100 })];
    let mut d = HistoryDeps::new(Arc::new(Fest { energy, prices }), Arc::new(Tarif));
    d.current_date = Arc::new(|| "2026-11-15".to_string());
    let rt = HistoryRuntime::new(d);
    let args = dvhub_history::history_runtime::SummaryArgs {
        view: "day".into(),
        date: "2026-11-02".into(),
        include_slots: true,
        ..Default::default()
    };
    let v = rt.get_summary(args).await.unwrap();
    let slot = &v["slots"][0];
    assert_eq!(slot["marketPriceCtKwh"].as_f64(), Some(10.0), "{slot}");
    assert_eq!(slot["exportRevenueEur"].as_f64(), Some(0.1));
}

/// S13-Historie P1: eine Stunde ohne Energiewert (positiver Preis) unterbricht die Folge negativer Stunden.
#[tokio::test]
async fn messluecke_unterbricht_negativpreisfolge() {
    let slot =
        |h: u32| json!({ "ts": format!("2026-06-02T{h:02}:00:00.000Z"), "importKwh": 0, "exportKwh": 1, "solarToGridKwh": 1, "pvKwh": 1 });
    let preis = |h: u32, q: u32, ct: f64| json!({ "ts": format!("2026-06-02T{h:02}:{:02}:00.000Z", q * 15), "priceCtKwh": ct, "priceEurMwh": ct * 10.0 });
    let mut prices = vec![];
    for h in 0..5u32 {
        for q in 0..4u32 {
            prices.push(preis(h, q, if h == 2 { 5.0 } else { -5.0 }));
        }
    }
    let energy = vec![slot(0), slot(1), slot(3), slot(4)];
    let mut d = HistoryDeps::new(Arc::new(Fest { energy, prices }), Arc::new(Tarif));
    d.current_date = Arc::new(|| "2026-06-15".to_string());
    d.pricing = Arc::new(|| json!({ "pvPlants": [{ "kwp": 450, "commissionedAt": "2021-06-01" }] }));
    let rt = HistoryRuntime::new(d);
    let args = dvhub_history::history_runtime::SummaryArgs {
        view: "day".into(),
        date: "2026-06-02".into(),
        include_slots: true,
        ..Default::default()
    };
    let v = rt.get_summary(args).await.unwrap();
    let affected: Vec<bool> = v["slots"].as_array().unwrap().iter().map(|s| s["isNegPriceAffected"].as_bool().unwrap()).collect();
    assert_eq!(affected, [false, false, false, false], "{}", v["kpis"]["negPriceRule"]);
}
