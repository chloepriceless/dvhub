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
    laufzeit(energy, prices, plants, tariff)
}

/// Historie über erfundenen Viertelstunden (`energy`, `prices`); „heute“ ist der 08.05.2026.
fn laufzeit(energy: Vec<Value>, prices: Vec<Value>, plants: Value, tariff: Value) -> (HistoryRuntime, Arc<Speicher>, Arc<Mutex<Value>>) {
    // `schedule.timezone` steht zum Prüfen mit im Tarif-Objekt; ohne sie gilt Berlin.
    let store = Arc::new(Speicher { energy, prices, ..Speicher::default() });
    let mut d = HistoryDeps::new(store.clone(), Arc::new(Festpreis));
    let pricing = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30.0, "dvCostMonthlyEur": 5, "applicableValueOverrideCtKwh": 8.0,
        "costs": { "pvCtKwh": 6.0, "batteryBaseCtKwh": 2.0 }, "pvPlants": plants });
    d.pricing = Arc::new(move || pricing.clone());
    let tariff = Arc::new(Mutex::new(tariff));
    let t = tariff.clone();
    let z = tariff.clone();
    d.time_zone = Arc::new(move || z.lock().unwrap()["zone"].as_str().unwrap_or("Europe/Berlin").to_string());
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

/// `n` gleiche Viertelstunden ab dem 02.04.2026 00:00 Uhr mit Börsenpreis 5 ct (`None`: Preis fehlt).
fn gleiche(n: i64, slot: &Value, preis: Option<f64>, plants: Value, tariff: Value) -> HistoryRuntime {
    let ts = |q: i64| dvhub_types::jsdate::iso(ms("2026-04-01T22:00:00.000Z") + q * 900_000);
    let energy = (0..n)
        .map(|q| {
            let mut s = slot.clone();
            s["ts"] = json!(ts(q));
            s
        })
        .collect();
    let prices =
        preis.map_or_else(Vec::new, |ct| (0..n).map(|q| json!({ "ts": ts(q), "priceCtKwh": ct, "priceEurMwh": ct * 10.0 })).collect());
    laufzeit(energy, prices, plants, tariff).0
}

fn solar(kwh: f64) -> Value {
    json!({ "importKwh": 0, "exportKwh": kwh, "pvKwh": kwh, "solarToGridKwh": kwh, "loadKwh": 0 })
}

/// Ohne Börsenpreis ist offen, ob §51 die Vergütung streicht: „Preis fehlt“. Ohne §51-Regel zählt der Satz auch ohne Marktdaten.
#[tokio::test]
async fn fehlender_boersenpreis_zaehlt_nur_ohne_51er_regel_den_satz() {
    for (plants, fehlend, erloes) in [(anlage_51(), 4.0, 0.0), (json!([]), 0.0, 1.15)] {
        for view in ["day", "month"] {
            let v = summary(&gleiche(4, &solar(1.0), None, plants.clone(), fest(28.74)), view, "2026-04-02").await;
            assert_eq!(f(&v["meta"]["unresolved"]["missingMarketPriceSlots"]), fehlend, "{view} {plants}");
            assert_eq!(f(&v["kpis"]["exportRevenueEur"]), erloes, "{view} {plants}");
        }
    }
}

/// Sätze entstehen aus den ungerundeten Summen, sonst werden aus 0,02 kWh zu 28,74 ct „50 ct/kWh“.
#[tokio::test]
async fn saetze_kommen_aus_ungerundeten_summen() {
    for (n, kwh, ct) in [(1, 0.02, 28.74), (100, 0.024, 25.0)] {
        for (view, date) in ANSICHTEN {
            let v = summary(&gleiche(n, &solar(kwh), Some(5.0), json!([]), fest(ct)), view, date).await;
            let k = &v["kpis"];
            for x in ["exportPvCtKwh", "avgSpotPriceCtKwh"] {
                assert_eq!(f(&k[x]), ct, "{view} {n}: {x}");
            }
            for r in v["rows"].as_array().unwrap().iter().filter(|r| f(&r["exportKwh"]) > 0.0) {
                assert_eq!((f(&r["exportPvCtKwh"]), f(&r["exportSpotCtKwh"])), (ct, ct), "{view} {n}: {r}");
            }
        }
    }
}

/// Menge und Durchschnittssatz zählen ab der ersten Viertelstunde, aber nur, was einen Preis hat. „Null“ aus §51 ist einer.
#[tokio::test]
async fn menge_und_durchschnitt_nur_ueber_bewertete_einspeisung() {
    let ab = |tag: &str| json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": tag });
    let ts = ["2026-04-01T21:30:00.000Z", "2026-04-01T21:45:00.000Z", "2026-04-01T22:00:00.000Z", "2026-04-01T22:15:00.000Z"];
    // Je Viertelstunde 1 kWh; die ersten beiden liegen vor dem 02.04. (Berlin). `None`: Preis fehlt.
    for (preise, tag, menge, satz) in [
        (vec![(2, Some(5.0))], "2026-01-01", 1.0, Some(28.74)),
        (vec![(2, Some(5.0)), (3, None)], "2026-01-01", 1.0, Some(28.74)),
        (vec![(2, Some(5.0)), (3, Some(-1.0))], "2026-01-01", 2.0, Some(14.37)),
        (vec![(2, None), (3, None)], "2026-01-01", 0.0, None),
        (vec![(0, Some(0.0)), (1, None), (2, Some(5.0))], "2026-04-02", 1.0, Some(14.37)),
    ] {
        let energy = preise.iter().map(|(i, _)| {
            let mut s = solar(1.0);
            s["ts"] = json!(ts[*i]);
            s
        });
        let prices = preise.iter().filter_map(|(i, ct)| ct.map(|ct| json!({ "ts": ts[*i], "priceCtKwh": ct, "priceEurMwh": ct * 10.0 })));
        let rt = laufzeit(energy.collect(), prices.collect(), anlage_51(), ab(tag)).0;
        for (view, date) in &ANSICHTEN[1..] {
            let k = &summary(&rt, view, date).await["kpis"];
            assert_eq!(f(&k["fixedFeedIn"]["exportKwh"]), menge, "{view} {preise:?}");
            assert_eq!(k["avgSpotPriceCtKwh"].as_f64(), satz, "{view} {preise:?}");
            // Nur der rein feste Zeitraum nennt den Apps den Satz, der gemischte behält die Direktvermarktung.
            let gemischt = tag == "2026-04-02";
            assert_eq!(k["dvRevenueEur"].is_number(), gemischt, "{view} {preise:?}");
            assert_eq!(k["fixedFeedInCtKwh"].as_f64(), satz.filter(|_| !gemischt), "{view} {preise:?}");
        }
    }
}

/// Entgangene Einspeisung: 100 × 0,02 kWh zu 28,74 ct sind 0,57 €, nicht 100 × 0,01 €.
#[tokio::test]
async fn entgangene_einspeisung_rundet_erst_am_ende() {
    let slot = json!({ "importKwh": 0, "exportKwh": 0, "pvKwh": 0.02, "solarDirectUseKwh": 0.02, "loadKwh": 0.02 });
    let v = summary(&gleiche(100, &slot, Some(5.0), json!([]), fest(28.74)), "month", "2026-04-01").await;
    for x in ["opportunityCostEur", "opportunityCostPvEur"] {
        assert_eq!(f(&v["kpis"][x]), 0.57, "{x}");
    }
}

/// Felder, an denen Apps und Oberfläche Direktvermarktung erkennen.
const DV_FELDER: [&str; 13] = [
    "dvRevenueEur",
    "dvRevenueCtKwh",
    "hypFullFeedInEur",
    "hypSurplusFeedInEur",
    "dvExcessEur",
    "dvCostEur",
    "dvNetAdvantageEur",
    "marketPremiumEur",
    "marketPremiumCtKwh",
    "marketPremium",
    "weightedApplicableValueCtKwh",
    "periodMarketValueCtKwh",
    "annualMarketValueCtKwh",
];

#[tokio::test]
async fn rein_fester_zeitraum_traegt_keine_direktvermarktung_gemischter_schon() {
    let ab = |tag: &str| json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": tag });
    for (view, date) in ANSICHTEN {
        let v = summary(&lauf(anlage_51(), fest(28.74)).0, view, date).await;
        for x in DV_FELDER {
            assert!(v["kpis"][x].is_null(), "{view}: {x} = {}", v["kpis"][x]);
        }
        for x in ["marketPremiumEur", "marketPremiumCtKwh", "premiumCtKwhExact"] {
            assert!(v["meta"]["marketPremium"][x].is_null(), "{view}: meta {x}");
        }
        for r in v["rows"].as_array().unwrap() {
            assert!(r["marketPremiumEur"].is_null() && r["marketPremiumCtKwh"].is_null(), "{view}: {r}");
        }
        if view != "day" {
            assert!(f(&v["kpis"]["fixedFeedInCtKwh"]) > 20.0, "{view}: Durchschnittssatz für die Apps");
        }
    }
    // Der März vor dem Datum gehört nicht zum April: Der ist rein fest, das Jahr gemischt.
    let (rt, _s, _t) = lauf(json!([]), ab("2026-04-01"));
    assert!(summary(&rt, "month", "2026-04-01").await["kpis"]["dvRevenueEur"].is_null());
    let jahr = summary(&rt, "year", "2026-01-01").await;
    for x in ["dvRevenueEur", "marketPremiumEur", "marketPremiumCtKwh", "hypSurplusFeedInEur"] {
        assert!(jahr["kpis"][x].is_number(), "gemischtes Jahr behält {x}");
    }
    assert!(jahr["kpis"].get("fixedFeedInCtKwh").is_none());
    for r in jahr["rows"].as_array().unwrap() {
        assert_eq!(r["marketPremiumCtKwh"].is_number(), r["key"].as_str().unwrap() < "2026-04", "{}", r["key"]);
    }
}

/// „Erlös heute“ ohne Börsenpreis: mit §51-Regel unbewertet, ohne sie zum festen Satz.
#[test]
fn erloes_heute_ohne_boersenpreis() {
    let t0 = ms("2026-04-02T10:00:00.000Z");
    for (i, (plants, erloes, offen)) in [(json!([]), 0.2874, 0.0), (anlage_51(), 0.0, 1000.0)].into_iter().enumerate() {
        let dir = std::env::temp_dir().join(format!("dvhub-fest-ohne-{}-{i}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.effective_config = json!({ "gridPositiveMeans": "grid_import", "userEnergyPricing": { "pvPlants": plants }, "optimizer": { "tariff": fest(28.74) } });
        let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(t0)), Paths::for_tests(dir));
        ctx.ports.tariff_model.install(Arc::new(Festpreis));
        let kosten = EnergyCosts::new(&ctx);
        kosten.update(t0 as f64, -1000.0);
        kosten.update((t0 + 3_600_000) as f64, -1000.0);
        let e = kosten.energy();
        assert!((e.revenue_eur - erloes).abs() < 1e-9 && (e.unpriced_export_wh - offen).abs() < 1e-6, "{e:?}");
    }
}

/// „gilt ab“ beginnt in Historie und „Erlös heute“ um Mitternacht der Anlage; eine andere Zone rechnet abgelegte Monate neu.
#[tokio::test]
async fn gilt_ab_in_der_zone_der_anlage() {
    let ab = |zone: &str| json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "2026-04-16", "zone": zone });
    let (rt, _s, t) = lauf(json!([]), ab("Europe/Berlin"));
    let mut erloese = Vec::new();
    // 00:30 Uhr in Berlin ist in Lissabon noch der 15.
    for (zone, fest_ab) in [("Europe/Berlin", "2026-04-15T22:00:00.000Z"), ("Europe/Lisbon", "2026-04-15T23:00:00.000Z")] {
        *t.lock().unwrap() = ab(zone);
        let v = summary(&rt, "month", "2026-04-01").await;
        let erster = v["slots"].as_array().unwrap().iter().find(|s| s.get("fixedFeedInCtKwh").is_some());
        assert_eq!(erster.map(|s| s["ts"].clone()), Some(json!(fest_ab)), "{zone}");
        erloese.push(f(&v["kpis"]["exportRevenueEur"]));

        let t0 = ms("2026-04-15T22:30:00.000Z");
        let dir = std::env::temp_dir().join(format!("dvhub-fest-zone-{}-{}", std::process::id(), zone.replace('/', "-")));
        std::fs::create_dir_all(&dir).unwrap();
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.effective_config =
            json!({ "gridPositiveMeans": "grid_import", "schedule": { "timezone": zone }, "optimizer": { "tariff": ab(zone) } });
        let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(t0)), Paths::for_tests(dir));
        ctx.ports.tariff_model.install(Arc::new(Festpreis));
        ctx.state.writer(Slice::Epex).unwrap().set(json!({ "ok": true, "data": [{ "ts": t0 - 1_800_000, "ct_kwh": 5.0 },
            { "ts": t0 - 900_000, "ct_kwh": 5.0 }, { "ts": t0, "ct_kwh": 5.0 }] }));
        let kosten = EnergyCosts::new(&ctx);
        kosten.update(t0 as f64, -4000.0);
        kosten.update((t0 + 900_000) as f64, -4000.0);
        let soll = if zone == "Europe/Berlin" { 0.2874 } else { 0.05 };
        assert!((kosten.energy().revenue_eur - soll).abs() < 1e-9, "{zone}: {}", kosten.energy().revenue_eur);
    }
    assert!(erloese[0] != erloese[1], "aus der alten Ablage");
}
