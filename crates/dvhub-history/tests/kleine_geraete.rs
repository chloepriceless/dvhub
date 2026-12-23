//! Historie auf kleinen Geräten: jede Viertelstunde wird je Anfrage nur einmal geladen, abgeschlossene Monate kommen aus
//! der Monatsablage, und wo schwere Abfragen einzeln laufen, folgt ein Monat erst auf den vorigen.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_history::history_runtime::{HistoryDeps, HistoryRuntime, SummaryArgs};
use dvhub_history::pg::DbResult;
use dvhub_history::store::{CacheEntry, HistoryStore, SectionFp};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::runtime::{PricesRuntime, RuntimeTariffModel, install_ports};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const TAG: i64 = 86_400_000;

fn ms(ts: &str) -> i64 {
    dvhub_history::pg::parse_iso_ms(ts).unwrap()
}

fn iso(ms: i64) -> String {
    dvhub_types::jsdate::iso(ms)
}

#[derive(Default)]
struct Speicher {
    energy: Vec<Value>,
    prices: Vec<Value>,
    cache: Mutex<HashMap<String, CacheEntry>>,
    /// Zeiträume der Energie-Abfragen und wie viele Monate da schon abgelegt waren.
    geladen: Mutex<Vec<(i64, i64, usize)>>,
    preise_geladen: Mutex<Vec<(i64, i64)>>,
    stand: Mutex<String>,
    einzeln: AtomicBool,
}

fn between(list: &[Value], s: i64, e: i64) -> Vec<Value> {
    list.iter().filter(|r| (s..e).contains(&ms(r["ts"].as_str().unwrap()))).cloned().collect()
}

#[async_trait]
impl HistoryStore for Speicher {
    async fn list_materialized_energy_slots(&self, s: &str, e: &str) -> DbResult<Vec<Value>> {
        let abgelegt = self.cache.lock().unwrap().len();
        self.geladen.lock().unwrap().push((ms(s), ms(e), abgelegt));
        Ok(between(&self.energy, ms(s), ms(e)))
    }
    async fn list_price_slots(&self, s: &str, e: &str) -> DbResult<Vec<Value>> {
        self.preise_geladen.lock().unwrap().push((ms(s), ms(e)));
        Ok(between(&self.prices, ms(s), ms(e)))
    }
    async fn history_section_fingerprints(&self, b: &[String]) -> DbResult<Vec<SectionFp>> {
        let stand = self.stand.lock().unwrap().clone();
        Ok(b.windows(2)
            .map(|w| SectionFp {
                slot_rows: between(&self.energy, ms(&w[0]), ms(&w[1])).len() as f64,
                fp: format!("{}|{}|{stand}", w[0], w[1]),
            })
            .collect())
    }
    async fn get_history_cache_entries(&self, p: &str) -> DbResult<HashMap<String, CacheEntry>> {
        Ok(self.cache.lock().unwrap().iter().filter(|(k, _)| k.starts_with(p)).map(|(k, v)| (k.clone(), v.clone())).collect())
    }
    async fn put_history_cache_entry(&self, k: &str, f: &str, p: &[u8]) -> DbResult<()> {
        self.cache.lock().unwrap().insert(k.to_string(), CacheEntry { fingerprint: f.to_string(), payload: p.to_vec() });
        Ok(())
    }
    async fn get_series_boundary_values(&self, _k: &str, _s: &str, _e: &str) -> DbResult<(Option<f64>, Option<f64>)> {
        Ok((None, None))
    }
    fn heavy_one_at_a_time(&self) -> bool {
        self.einzeln.load(Ordering::SeqCst)
    }
}

/// 28.02. bis 10.05.2026 stündlich, jede sechste Nacht sieben Stunden negative Preise über Mitternacht (auch am
/// Monatswechsel). `kwp` 500 von 2022: Regel „4 Stunden am Stück“, 10 kWp von 2025-03: jede Viertelstunde.
fn lauf(plants: Value) -> (HistoryRuntime, Arc<Speicher>, Arc<PricesRuntime>) {
    use std::sync::atomic::AtomicU64;
    static N: AtomicU64 = AtomicU64::new(0);
    let start = ms("2026-02-27T23:00:00.000Z");
    let (mut energy, mut prices) = (Vec::new(), Vec::new());
    for h in 0..(71 * 24) {
        let t = start + h * 3_600_000;
        let ts = iso(t);
        let neg = (h / 24) % 6 == 0 && h % 24 >= 20 || (h / 24) % 6 == 1 && h % 24 < 3;
        energy.push(json!({ "ts": ts, "importKwh": 0.2, "exportKwh": 0.7, "pvKwh": 0.9, "solarToGridKwh": 0.7, "loadKwh": 0.4 }));
        prices.push(json!({ "ts": ts, "priceCtKwh": if neg { -2.5 } else { 8.1 }, "priceEurMwh": if neg { -25.0 } else { 81.0 } }));
    }
    let jetzt = ms("2026-05-08T10:00:00.000Z");
    let dir = std::env::temp_dir().join(format!("dvhub-klein-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(FakeClock::new(jetzt)), Paths::for_tests(dir));
    let no_net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("kein Netz: {}", r.url)))));
    let prt = Arc::new(PricesRuntime::new(&ctx, no_net, None));
    install_ports(&ctx, &prt);
    let store = Arc::new(Speicher { energy, prices, ..Speicher::default() });
    let mut d = HistoryDeps::new(store.clone(), Arc::new(RuntimeTariffModel(Arc::downgrade(&prt))));
    let pricing = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30.0, "pvPlants": plants });
    d.pricing = Arc::new(move || pricing.clone());
    d.now_ms = Arc::new(move || jetzt);
    d.current_date = Arc::new(|| "2026-05-08".into());
    (HistoryRuntime::new(d), store, prt)
}

fn stundenregel() -> Value {
    json!([{ "kwp": 500, "commissionedAt": "2022-01-01" }])
}

async fn summary(rt: &HistoryRuntime, view: &str, date: &str) -> Value {
    rt.get_summary(SummaryArgs { view: view.into(), date: date.into(), include_slots: true, ..Default::default() }).await.unwrap()
}

/// Keine Viertelstunde und kein Preis zweimal in derselben Anfrage, auch wenn die Stundenregel den Vortag braucht.
#[tokio::test]
async fn stundenregel_laedt_jede_viertelstunde_nur_einmal() {
    for (view, date) in [("day", "2026-04-02"), ("week", "2026-04-02"), ("month", "2026-05-01")] {
        let (rt, s, _p) = lauf(stundenregel());
        let v = summary(&rt, view, date).await;
        assert_eq!(v["kpis"]["negPriceRule"], "4h");
        let doppelt = |mut l: Vec<(i64, i64)>| {
            l.sort_unstable();
            l.windows(2).any(|w| w[1].0 < w[0].1)
        };
        let energie: Vec<(i64, i64)> = s.geladen.lock().unwrap().iter().map(|g| (g.0, g.1)).collect();
        assert!(!doppelt(energie.clone()), "{view}: {energie:?}");
        let preise = s.preise_geladen.lock().unwrap().clone();
        assert!(!doppelt(preise.clone()), "{view}: {preise:?}");
    }
}

/// Abgeschlossener Monat: beim zweiten Mal aus der Ablage, mit genau derselben Antwort. Geänderte Daten rechnen neu.
#[tokio::test]
async fn abgeschlossener_monat_kommt_aus_der_ablage() {
    for plants in [stundenregel(), json!([{ "kwp": 10, "commissionedAt": "2025-03-01" }]), json!([])] {
        let (rt, s, _p) = lauf(plants);
        let erst = summary(&rt, "month", "2026-04-01").await;
        assert!(erst["slots"].as_array().unwrap().len() == 720);
        s.geladen.lock().unwrap().clear();
        let wieder = summary(&rt, "month", "2026-04-01").await;
        assert_eq!(s.geladen.lock().unwrap().len(), 0, "abgeschlossener Monat wurde neu geladen");
        assert_eq!(dvhub_config::js::stringify(Some(&erst)), dvhub_config::js::stringify(Some(&wieder)));
        *s.stand.lock().unwrap() = "neu".into();
        let _ = summary(&rt, "month", "2026-04-01").await;
        assert!(!s.geladen.lock().unwrap().is_empty(), "geänderte Daten müssen neu gerechnet werden");
    }
}

/// Der laufende Monat wird nie abgelegt.
#[tokio::test]
async fn laufender_monat_wird_nicht_abgelegt() {
    let (rt, s, _p) = lauf(json!([]));
    let _ = summary(&rt, "month", "2026-05-01").await;
    assert_eq!(s.cache.lock().unwrap().len(), 0);
}

/// Kleines Gerät: Monate nacheinander – beim Laden des nächsten ist der vorige gerechnet und abgelegt.
#[tokio::test]
async fn kleines_geraet_laedt_monate_nacheinander() {
    let (rt, s, _p) = lauf(json!([]));
    s.einzeln.store(true, Ordering::SeqCst);
    let klein = summary(&rt, "year", "2026-01-01").await;
    let monate: Vec<(i64, usize)> = s.geladen.lock().unwrap().iter().filter(|g| g.1 - g.0 > 27 * TAG).map(|g| (g.0, g.2)).collect();
    for start in ["2026-03-31T22:00:00.000Z", "2026-04-30T22:00:00.000Z"] {
        let i = monate.iter().position(|m| m.0 == ms(start)).expect(start);
        // Januar ist leer (keine Ablage); Februar, März … sind vor dem nächsten Laden abgelegt.
        assert_eq!(monate[i].1, i - 1, "{monate:?}");
    }
    let (rt2, _s2, _p2) = lauf(json!([]));
    assert_eq!(dvhub_config::js::stringify(Some(&klein)), dvhub_config::js::stringify(Some(&summary(&rt2, "year", "2026-01-01").await)));
}
