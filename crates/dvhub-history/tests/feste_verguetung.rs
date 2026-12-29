//! Issue #49: feste Einspeisevergütung (`optimizer.tariff.feedInMode` = `fixed` und eingetragener Satz `feedInCtKwh`, ab
//! `feedInValidFrom`) gilt auch in der Historie. Ohne beides bleibt jede Zahl, wie sie war.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::ports::TariffModel;
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_history::energy_costs::EnergyCosts;
use dvhub_history::history_runtime::{HistoryDeps, HistoryRuntime, SummaryArgs};
use dvhub_history::pg::{DbResult, parse_iso_ms};
use dvhub_history::store::{CacheEntry, HistoryStore, SectionFp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn ms(ts: &str) -> i64 {
    parse_iso_ms(ts).unwrap()
}

#[derive(Default)]
struct Speicher {
    energy: Vec<Value>,
    prices: Vec<Value>,
    cache: Mutex<HashMap<String, CacheEntry>>,
    abfragen: Mutex<usize>,
}

fn between(list: &[Value], s: i64, e: i64) -> Vec<Value> {
    list.iter().filter(|r| (s..e).contains(&ms(r["ts"].as_str().unwrap()))).cloned().collect()
}

#[async_trait]
impl HistoryStore for Speicher {
    async fn list_materialized_energy_slots(&self, s: &str, e: &str) -> DbResult<Vec<Value>> {
        *self.abfragen.lock().unwrap() += 1;
        Ok(between(&self.energy, ms(s), ms(e)))
    }
    async fn list_price_slots(&self, s: &str, e: &str) -> DbResult<Vec<Value>> {
        Ok(between(&self.prices, ms(s), ms(e)))
    }
    async fn history_section_fingerprints(&self, b: &[String]) -> DbResult<Vec<SectionFp>> {
        Ok(b.windows(2)
            .map(|w| SectionFp { slot_rows: between(&self.energy, ms(&w[0]), ms(&w[1])).len() as f64, fp: format!("{}|{}", w[0], w[1]) })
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
}

struct Festpreis;
impl TariffModel for Festpreis {
    fn resolve_user_import_price_ct_kwh_for_slot(&self, _ts: &str, _m: Option<f64>, _p: &Value) -> Option<f64> {
        Some(30.0)
    }
    fn resolve_user_import_price_ct_kwh_for_slot_with_tz(&self, _t: &str, _m: Option<f64>, _z: &str, _p: &Value) -> Option<f64> {
        Some(30.0)
    }
}

/// Anlage von 2025-03 über 2 kWp: §51 kürzt jede negative Viertelstunde.
fn anlage_51() -> Value {
    json!([{ "kwp": 10, "commissionedAt": "2025-03-01" }])
}

/// März bis Mai 2026 in Viertelstunden mit kleinen Mengen; mittags negative Preise.
fn lauf(plants: Value, tariff: Value) -> (HistoryRuntime, Arc<Speicher>, Arc<Mutex<Value>>) {
    let start = ms("2026-02-27T23:00:00.000Z");
    let (mut energy, mut prices) = (Vec::new(), Vec::new());
    for q in 0..(71 * 96) {
        let ts = dvhub_types::jsdate::iso(start + q * 900_000);
        let (pv, batt) = (0.0213 + (q % 7) as f64 * 0.0031, 0.0047 * (q % 3) as f64);
        energy.push(json!({ "ts": ts, "importKwh": 0.05, "exportKwh": pv + batt, "pvKwh": pv + 0.04, "solarToGridKwh": pv,
            "batteryToGridKwh": batt, "solarDirectUseKwh": 0.04, "gridDirectUseKwh": 0.05, "loadKwh": 0.09 }));
        let ct = if q % 96 / 4 == 12 { -2.5 } else { 6.0 + (q % 11) as f64 * 0.37 };
        prices.push(json!({ "ts": ts, "priceCtKwh": ct, "priceEurMwh": ct * 10.0 }));
    }
    let store = Arc::new(Speicher { energy, prices, ..Speicher::default() });
    let mut d = HistoryDeps::new(store.clone(), Arc::new(Festpreis));
    let pricing = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30.0, "dvCostMonthlyEur": 5, "applicableValueOverrideCtKwh": 8.0,
        "costs": { "pvCtKwh": 6.0, "batteryBaseCtKwh": 2.0 }, "pvPlants": plants });
    d.pricing = Arc::new(move || pricing.clone());
    let tariff = Arc::new(Mutex::new(tariff));
    let t = tariff.clone();
    d.optimizer = Arc::new(move || json!({ "tariff": t.lock().unwrap().clone() }));
    d.solar_summary =
        Arc::new(|_| json!({ "monthlyCtKwhByMonth": { "2026-03": 5.0, "2026-04": 4.0 }, "annualCtKwhByYear": { "2026": 4.5 } }));
    d.now_ms = Arc::new(|| ms("2026-05-08T10:00:00.000Z"));
    d.current_date = Arc::new(|| "2026-05-08".into());
    (HistoryRuntime::new(d), store, tariff)
}

async fn summary(rt: &HistoryRuntime, view: &str, date: &str) -> Value {
    rt.get_summary(SummaryArgs { view: view.into(), date: date.into(), include_slots: true, ..Default::default() }).await.unwrap()
}

fn fest(ct: f64) -> Value {
    json!({ "feedInMode": "fixed", "feedInCtKwh": ct })
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("keine Zahl: {v}"))
}

const ANSICHTEN: [(&str, &str); 5] =
    [("day", "2026-04-02"), ("week", "2026-04-02"), ("month", "2026-04-01"), ("year", "2026-01-01"), ("all", "2026-01-01")];

/// Fingerabdruck aller Ansichten, erzeugt auf dem Stand vor Issue #49 (ea633f3d9).
const VORHER: &str = "3507fe42e83309f653d067b5eb6403c5d6939d4d2570929946bdbe46123cc6f1";

#[tokio::test]
async fn ohne_bewussten_festen_satz_bleibt_jede_zahl_bitgleich() {
    // Die übrigen Fälle (kein Tarif, kein Modus, leerer Satz) prüft `feed_in::tests`: Dort entsteht kein fester Satz.
    for tariff in [json!({ "feedInMode": "spot", "feedInCtKwh": 28.74, "feedInValidFrom": "2020-01-01" }), json!({ "feedInMode": "fixed" })]
    {
        let mut h = Sha256::new();
        for plants in [anlage_51(), json!([]), json!([{ "kwp": 500, "commissionedAt": "2022-01-01" }])] {
            let (rt, _s, _t) = lauf(plants, tariff.clone());
            for (view, date) in ANSICHTEN {
                h.update(dvhub_config::js::stringify(Some(&summary(&rt, view, date).await)));
            }
        }
        assert_eq!(hex::encode(h.finalize()), VORHER, "{tariff}");
    }
}

#[tokio::test]
async fn fester_satz_bewertet_jede_ansicht_und_rundet_erst_am_ende() {
    for (view, date) in ANSICHTEN {
        let (rt, s, _t) = lauf(json!([]), fest(28.74));
        let v = summary(&rt, view, date).await;
        let (von, bis) = (ms(v["range"]["start"].as_str().unwrap()), ms(v["range"]["end"].as_str().unwrap()));
        let kwh: f64 = between(&s.energy, von, bis).iter().map(|x| f(&x["exportKwh"])).sum();
        let k = &v["kpis"];
        assert!(
            (f(&k["exportRevenueEur"]) - kwh * 0.2874).abs() <= 0.005 + 1e-9,
            "{view}: {} statt {}",
            k["exportRevenueEur"],
            kwh * 0.2874
        );
        assert!((f(&k["netEur"]) - (f(&k["exportRevenueEur"]) - f(&k["selfConsumptionCostEur"]))).abs() < 0.006, "{view}");
        // Zur festen Vergütung gibt es keine Marktprämie und keinen Vergleich „Direktvermarktung lohnt sich“.
        let ohne_praemie = |v: &Value| v.is_null() || f(v) == 0.0;
        assert!(ohne_praemie(&k["marketPremiumEur"]), "{view}: {}", k["marketPremiumEur"]);
        for x in ["dvExcessEur", "dvCostEur", "dvNetAdvantageEur"] {
            assert!(k[x].is_null(), "{view}: {x} = {}", k[x]);
        }
        if view != "day" {
            assert_eq!(k["dvRevenueEur"], k["exportRevenueEur"], "{view}");
        }
        assert_eq!(k["fixedFeedIn"]["ctKwh"], json!(28.74), "{view}");
        for r in v["rows"].as_array().unwrap() {
            assert!(ohne_praemie(&r["marketPremiumEur"]), "{view}: {r}");
        }
        if view == "day" {
            // Die Apps zählen für „bis jetzt“ die Viertelstunden zusammen.
            let summe: f64 = v["rows"].as_array().unwrap().iter().map(|r| f(&r["exportRevenueEur"])).sum();
            assert!((summe - kwh * 0.2874).abs() < 1e-9, "Viertelstunden gerundet: {summe} statt {}", kwh * 0.2874);
        }
    }
}

#[tokio::test]
async fn satz_gilt_erst_ab_dem_eingetragenen_tag() {
    let (alt, _s, _t) = lauf(json!([]), json!({ "feedInMode": "spot" }));
    let vorher = summary(&alt, "month", "2026-04-01").await;
    let (rt, _s, _t) = lauf(json!([]), json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "2026-04-16" }));
    let v = summary(&rt, "month", "2026-04-01").await;
    let (a, n) = (vorher["slots"].as_array().unwrap(), v["slots"].as_array().unwrap());
    assert_eq!(a.len(), n.len());
    // 16.04. 00:00 Uhr in Berlin.
    let grenze = ms("2026-04-15T22:00:00.000Z");
    for (x, y) in a.iter().zip(n) {
        if ms(y["ts"].as_str().unwrap()) < grenze {
            assert_eq!(x, y, "vor dem Datum gilt der Börsenpreis");
        } else {
            assert!((f(&y["exportRevenueEur"]) - f(&y["exportKwh"]) * 0.2874).abs() < 1e-12, "{y}");
        }
    }
    // Die Marktprämie zählt nur die Tage davor.
    assert!(f(&v["kpis"]["premiumEligibleExportKwh"]) < 0.55 * f(&vorher["kpis"]["premiumEligibleExportKwh"]));
    assert!(f(&v["kpis"]["marketPremiumEur"]) > 0.0);
}

/// §51 EEG: dieselbe Regel, mit der DVhub schon die hypothetische Festvergütung rechnet.
#[tokio::test]
async fn negative_preise_nur_mit_der_51er_regel_ohne_verguetung() {
    for (plants, gekuerzt) in [(anlage_51(), true), (json!([]), false), (json!([{ "kwp": 10, "commissionedAt": "2020-03-01" }]), false)] {
        let (rt, _s, _t) = lauf(plants, fest(10.0));
        let v = summary(&rt, "day", "2026-04-02").await;
        let neg: Vec<&Value> = v["slots"].as_array().unwrap().iter().filter(|s| f(&s["marketPriceCtKwh"]) < 0.0).collect();
        assert_eq!(neg.len(), 4);
        for s in neg {
            let soll = if gekuerzt { 0.0 } else { f(&s["exportKwh"]) * 0.1 };
            assert!((f(&s["exportRevenueEur"]) - soll).abs() < 1e-12, "{s}");
        }
    }
}

#[tokio::test]
async fn geaenderter_satz_oder_tag_rechnet_abgelegte_monate_neu_sonst_nichts() {
    for (view, date) in [("month", "2026-04-01"), ("year", "2026-01-01")] {
        let (rt, s, t) = lauf(json!([]), fest(28.74));
        let erst = summary(&rt, view, date).await;
        let zaehle = || std::mem::take(&mut *s.abfragen.lock().unwrap());
        let alles = zaehle();
        let wieder = summary(&rt, view, date).await;
        assert_eq!(dvhub_config::js::stringify(Some(&erst)), dvhub_config::js::stringify(Some(&wieder)), "{view}");
        assert!(zaehle() < alles, "{view}: ohne Änderung neu gerechnet");
        let mut letzter = f(&erst["kpis"]["exportRevenueEur"]);
        for neu in [
            fest(28.75),
            json!({ "feedInMode": "fixed", "feedInCtKwh": 28.75, "feedInValidFrom": "2026-04-10" }),
            json!({ "feedInMode": "spot" }),
        ] {
            *t.lock().unwrap() = neu.clone();
            zaehle();
            let v = f(&summary(&rt, view, date).await["kpis"]["exportRevenueEur"]);
            assert!(zaehle() >= alles, "{view} {neu}: aus der alten Ablage");
            assert!(v != letzter, "{view} {neu}");
            letzter = v;
        }
    }
}

/// Leitstand „Erlös heute“: gleicher Satz wie die Historie.
#[test]
fn erloes_heute_nutzt_den_festen_satz() {
    let t0 = ms("2026-04-02T10:00:00.000Z");
    for (tariff, plants, markt, soll) in [
        (json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74 }), json!([]), 5.0, 0.2874),
        (json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "2026-04-03" }), json!([]), 5.0, 0.05),
        (json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74 }), anlage_51(), -5.0, 0.0),
        (json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74 }), json!([]), -5.0, 0.2874),
        (json!({ "feedInMode": "fixed" }), json!([]), 5.0, 0.05),
        (json!({ "feedInMode": "spot", "feedInCtKwh": 28.74 }), json!([]), 5.0, 0.05),
    ] {
        let dir = std::env::temp_dir().join(format!("dvhub-fest-{}-{:?}-{markt}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.effective_config =
            json!({ "gridPositiveMeans": "grid_import", "userEnergyPricing": { "pvPlants": plants }, "optimizer": { "tariff": tariff } });
        let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(t0)), Paths::for_tests(dir));
        ctx.ports.tariff_model.install(Arc::new(Festpreis));
        let rows: Vec<Value> = (0..8).map(|q| json!({ "ts": t0 + q * 900_000, "ct_kwh": markt })).collect();
        ctx.state.writer(Slice::Epex).unwrap().set(json!({ "ok": true, "data": rows }));
        let kosten = EnergyCosts::new(&ctx);
        kosten.update(t0 as f64, -1000.0);
        kosten.update((t0 + 3_600_000) as f64, -1000.0);
        assert!((kosten.energy().revenue_eur - soll).abs() < 1e-9, "{tariff} {markt}: {}", kosten.energy().revenue_eur);
    }
}
