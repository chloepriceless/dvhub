//! Z5 (Plan `.planning/pakete/ZEITVARIABLE-TARIFE.md`, A-P14-23): Zeitzonen-Tarif (`timeBands`, Octopus Heat) in der
//! Historie. Ein Festpreis-Zeitraum mit Bändern zählt als variabel (`tariffKind: "tou"`), wird mit seinem eigenen
//! Standard-Preis verglichen und liefert kWh und Kosten je Zone (Tag, Monat, je Monat im Jahr). Gerechnet wird mit dem
//! echten Auflöser (`dvhub-prices` `RuntimeTariffModel`) beim Abruf; geänderte Bänder wirken rückwirkend, auch über die
//! Monatsablage. Live-Tageskosten laufen über denselben Auflöser.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_history::energy_costs::EnergyCosts;
use dvhub_history::history_runtime::{HistoryDeps, HistoryRuntime, SummaryArgs};
use dvhub_history::pg::DbResult;
use dvhub_history::store::{CacheEntry, HistoryStore, SectionFp};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::runtime::{PricesRuntime, RuntimeTariffModel, install_ports};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const NIEDRIG: f64 = 25.91;
const STANDARD: f64 = 32.92;
const HOCH: f64 = 37.91;

fn heat_bands(niedrig: f64) -> Value {
    json!([
        { "id": "n1", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": niedrig },
        { "id": "n2", "label": "Niedrig", "start": "12:00", "end": "16:00", "priceCtKwh": niedrig },
        { "id": "h1", "label": "Hoch", "start": "18:00", "end": "21:00", "priceCtKwh": HOCH },
    ])
}

/// LichtBlick (Anbieterpreis) bis 08.01.2027, ab 09.01. Octopus Heat mit drei Zonen.
fn pricing(niedrig: f64) -> Value {
    json!({
        "mode": "fixed",
        "fixedGrossImportCtKwh": 30.0,
        "periods": [
            { "id": "lb", "label": "LichtBlick", "startDate": "2027-01-01", "endDate": "2027-01-08", "mode": "provider" },
            { "id": "heat", "label": "Octopus Heat", "startDate": "2027-01-09", "endDate": "2027-12-31", "mode": "fixed",
              "fixedGrossImportCtKwh": STANDARD, "baseFeeEurMonth": 17.75, "timeBands": heat_bands(niedrig) },
        ],
    })
}

/// Ablage im Speicher: Zeilen nach Zeitraum, Monatsablage wie die Datenbank (Fingerabdruck je Abschnitt fest).
#[derive(Default)]
struct Speicher {
    energy: Vec<Value>,
    prices: Vec<Value>,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

fn ms(ts: &str) -> i64 {
    dvhub_history::pg::parse_iso_ms(ts).unwrap()
}

fn between(list: &[Value], s: &str, e: &str) -> Vec<Value> {
    let (s, e) = (ms(s), ms(e));
    list.iter().filter(|r| (s..e).contains(&ms(r["ts"].as_str().unwrap()))).cloned().collect()
}

#[async_trait]
impl HistoryStore for Speicher {
    async fn list_materialized_energy_slots(&self, s: &str, e: &str) -> DbResult<Vec<Value>> {
        Ok(between(&self.energy, s, e))
    }
    async fn list_price_slots(&self, s: &str, e: &str) -> DbResult<Vec<Value>> {
        Ok(between(&self.prices, s, e))
    }
    async fn history_section_fingerprints(&self, b: &[String]) -> DbResult<Vec<SectionFp>> {
        Ok(b.windows(2).map(|w| SectionFp { slot_rows: 1.0, fp: format!("{}|{}", w[0], w[1]) }).collect())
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

/// Bezug `kwh` in der Viertelstunde ab `ts` (UTC), Spot 10 ct.
fn bezug(ts: &str, kwh: f64) -> (Value, Value) {
    (
        json!({ "ts": ts, "importKwh": kwh, "exportKwh": 0, "gridDirectUseKwh": kwh, "loadKwh": kwh }),
        json!({ "ts": ts, "priceCtKwh": 10.0, "priceEurMwh": 100.0 }),
    )
}

fn ctx_mit(effective: Value, now_ms: i64) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-z5-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = effective;
    Ctx::for_tests(lc, Arc::new(FakeClock::new(now_ms)), Paths::for_tests(dir))
}

/// Laufzeit der Preise (echter Auflöser) mit Anbieter-Slots für LichtBlick.
fn preise(ctx: &Ctx, anbieter: &[(&str, f64)]) -> Arc<PricesRuntime> {
    let no_net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("kein Netz: {}", r.url)))));
    let prt = Arc::new(PricesRuntime::new(ctx, no_net, None));
    install_ports(ctx, &prt);
    let slots: Vec<Value> = anbieter.iter().map(|(ts, ct)| json!({ "ts": ts, "ctKwh": ct })).collect();
    prt.prices.put_slots("lichtblick", &slots);
    prt
}

struct Lauf {
    rt: HistoryRuntime,
    _prt: Arc<PricesRuntime>,
    pricing: Arc<Mutex<Value>>,
    store: Arc<Speicher>,
}

fn lauf(rows: &[(Value, Value)], anbieter: &[(&str, f64)], heute: &str) -> Lauf {
    let ctx = ctx_mit(json!({}), ms(&format!("{heute}T12:00:00.000Z")));
    let prt = preise(&ctx, anbieter);
    let store = Arc::new(Speicher {
        energy: rows.iter().map(|r| r.0.clone()).collect(),
        prices: rows.iter().map(|r| r.1.clone()).collect(),
        ..Speicher::default()
    });
    let mut d = HistoryDeps::new(store.clone(), Arc::new(RuntimeTariffModel(Arc::downgrade(&prt))));
    let pricing = Arc::new(Mutex::new(pricing(NIEDRIG)));
    let p = pricing.clone();
    d.pricing = Arc::new(move || p.lock().unwrap().clone());
    let jetzt = ms(&format!("{heute}T12:00:00.000Z"));
    d.now_ms = Arc::new(move || jetzt);
    let heute = heute.to_string();
    d.current_date = Arc::new(move || heute.clone());
    Lauf { rt: HistoryRuntime::new(d), _prt: prt, pricing, store }
}

async fn summary(l: &Lauf, view: &str, date: &str) -> Value {
    let args = SummaryArgs { view: view.into(), date: date.into(), include_slots: true, ..Default::default() };
    l.rt.get_summary(args).await.unwrap()
}

fn close(a: &Value, b: f64) -> bool {
    a.as_f64().is_some_and(|a| (a - b).abs() < 1e-9)
}

fn zone<'a>(tariff: &'a Value, label: &str) -> &'a Value {
    tariff["zones"]
        .as_array()
        .unwrap_or_else(|| panic!("keine Zonen: {tariff}"))
        .iter()
        .find(|z| z["label"] == label)
        .unwrap_or_else(|| panic!("Zone {label} fehlt: {}", tariff["zones"]))
}

/// Tag mit Bezug in allen drei Zonen (Januar: Berlin = UTC+1): Preis je Viertelstunde aus dem Band, Tag variabel,
/// Vergleich mit dem Standard-Preis des Zeitraums, Summe der Zonen = Summe der Viertelstunden.
#[tokio::test]
async fn tag_mit_bezug_in_allen_drei_zonen() {
    let rows = [
        bezug("2027-01-10T02:00:00.000Z", 1.0), // 03:00 Niedrig
        bezug("2027-01-10T07:00:00.000Z", 2.0), // 08:00 Standard
        bezug("2027-01-10T12:00:00.000Z", 1.0), // 13:00 Niedrig (zweites Band)
        bezug("2027-01-10T18:00:00.000Z", 0.5), // 19:00 Hoch
    ];
    let l = lauf(&rows, &[], "2027-01-20");
    let v = summary(&l, "day", "2027-01-10").await;
    let slots = v["slots"].as_array().unwrap();
    let preis: Vec<f64> = slots.iter().map(|s| s["userImportPriceCtKwh"].as_f64().unwrap()).collect();
    assert_eq!(preis, [NIEDRIG, STANDARD, NIEDRIG, HOCH]);
    for s in slots {
        assert_eq!(s["variableTariff"], json!(true), "Zeitzonen-Tarif zählt als variabel: {s}");
        assert_eq!(s["tariffPriced"], json!(true), "{s}");
        assert_eq!(s["priceSource"], json!("tou"), "{s}");
        assert_eq!(s["tariffKind"], json!("tou"), "{s}");
        assert_eq!(s["tariffCompareCtKwh"].as_f64(), Some(STANDARD), "Vergleich mit dem Standard-Preis: {s}");
    }
    assert_eq!(slots[0]["tariffBandLabel"], json!("Niedrig"));
    assert_eq!(slots[1]["tariffBandLabel"], Value::Null);
    let t = &v["kpis"]["tariff"];
    let kosten_ct = 1.0 * NIEDRIG + 2.0 * STANDARD + 1.0 * NIEDRIG + 0.5 * HOCH;
    assert!(close(&t["importKwh"], 4.5), "{t}");
    assert!(close(&t["importCostEur"], (kosten_ct / 100.0 * 100.0).round() / 100.0), "{t}");
    let fc = &t["fixedCompare"];
    assert!(close(&fc["ctKwh"], STANDARD), "{fc}");
    assert!(close(&fc["fixedEur"], (4.5 * STANDARD).round() / 100.0), "{fc}");
    let sources = &v["kpis"]["fixedCompareSources"];
    let src = &sources[0];
    assert_eq!(src["source"], json!("period"), "{sources}");
    assert_eq!(src["label"], json!("Octopus Heat"), "{sources}");
    // Zonen
    let n = zone(t, "Niedrig");
    assert!(close(&n["importKwh"], 2.0) && close(&n["importCostEur"], 0.52) && close(&n["avgCtKwh"], NIEDRIG), "{n}");
    assert!(close(&n["slots"], 2.0) && n["bandIds"] == json!(["n1", "n2"]), "{n}");
    let s = zone(t, "Standard");
    assert!(close(&s["importKwh"], 2.0) && close(&s["importCostEur"], 0.66) && s["bandIds"] == json!([]), "{s}");
    let h = zone(t, "Hoch");
    assert!(close(&h["importKwh"], 0.5) && close(&h["importCostEur"], 0.19), "{h}");
    let summe: f64 = t["zones"].as_array().unwrap().iter().map(|z| z["importCostCt"].as_f64().unwrap()).sum();
    assert!((summe - kosten_ct).abs() < 1e-6, "Σ Zonen {summe} = Σ Slots {kosten_ct}");
    assert!(close(&n["sharePct"], 44.44), "Anteil Niedrig an der Menge: {n}");
}

/// Januar 2027: Zeitraumwechsel LichtBlick → Heat um Mitternacht 08./09.01. Ortszeit. Die Zonen zählen nur die
/// Heat-Viertelstunden; LichtBlick bleibt variabel (Anbieterpreis), ohne Zone. Monatsgrenze 31.01./01.02.: jede
/// Viertelstunde im richtigen Monat (Jahr: Zeilen je Monat; Alle: Monatssummen).
#[tokio::test]
async fn zeitraumwechsel_im_januar_und_monatsgrenze() {
    let rows = [
        bezug("2027-01-08T22:45:00.000Z", 1.0), // 08.01. 23:45 LichtBlick
        bezug("2027-01-08T23:00:00.000Z", 1.0), // 09.01. 00:00 Heat Standard (21–02)
        bezug("2027-01-09T01:00:00.000Z", 1.0), // 09.01. 02:00 Heat Niedrig
        bezug("2027-01-31T22:45:00.000Z", 1.0), // 31.01. 23:45 Standard
        bezug("2027-01-31T23:00:00.000Z", 3.0), // 01.02. 00:00 Standard (Februar)
        bezug("2027-02-01T03:00:00.000Z", 2.0), // 01.02. 04:00 Niedrig
    ];
    let l = lauf(&rows, &[("2027-01-08T22:45:00.000Z", 28.0)], "2027-03-15");
    let jan = summary(&l, "month", "2027-01-01").await;
    let t = &jan["kpis"]["tariff"];
    assert!(close(&t["importKwh"], 4.0), "alle vier Januar-Viertelstunden variabel: {t}");
    assert!(close(&t["importCostEur"], ((28.0 + STANDARD + NIEDRIG + STANDARD) / 100.0 * 100.0_f64).round() / 100.0), "{t}");
    let zsum: f64 = t["zones"].as_array().unwrap().iter().map(|z| z["importKwh"].as_f64().unwrap()).sum();
    assert!((zsum - 3.0).abs() < 1e-9, "nur Heat in den Zonen: {}", t["zones"]);
    assert!(close(&zone(t, "Standard")["importKwh"], 2.0) && close(&zone(t, "Niedrig")["importKwh"], 1.0), "{}", t["zones"]);

    for view in ["year", "all"] {
        let y = summary(&l, view, "2027-01-01").await;
        let rows = y["tariffMonthRows"].as_array().unwrap();
        let month = |k: &str| rows.iter().find(|r| r["key"] == k).unwrap_or_else(|| panic!("{view}: Monat {k} fehlt: {rows:?}"));
        let j = month("2027-01");
        let f = month("2027-02");
        assert!(close(&zone(j, "Standard")["importKwh"], 2.0), "{view} Januar: {}", j["zones"]);
        assert!(close(&zone(f, "Standard")["importKwh"], 3.0), "{view} Februar: {}", f["zones"]);
        assert!(close(&zone(f, "Niedrig")["importCostEur"], (2.0 * NIEDRIG).round() / 100.0), "{view} Februar: {}", f["zones"]);
    }
}

/// Rückwirkung (Plan F3): die Historie rechnet beim Abruf; ein geänderter Bandpreis ändert auch schon abgelegte,
/// abgeschlossene Monate (die Preis-Einstellung steht im Fingerabdruck der Monatsablage).
#[tokio::test]
async fn geaenderte_baender_wirken_rueckwirkend_auch_ueber_die_monatsablage() {
    let rows = [bezug("2027-01-10T02:00:00.000Z", 1.0), bezug("2027-02-10T02:00:00.000Z", 1.0)];
    let l = lauf(&rows, &[], "2027-03-15");
    let erst = summary(&l, "year", "2027-01-01").await;
    assert!(!l.store.cache.lock().unwrap().is_empty(), "abgeschlossene Monate liegen in der Ablage");
    let jan = |v: &Value| v["tariffMonthRows"].as_array().unwrap().iter().find(|r| r["key"] == "2027-01").unwrap().clone();
    assert!(close(&jan(&erst)["importCostEur"], 0.26), "{}", jan(&erst));
    // Gleiche Einstellung: aus der Ablage, gleiches Ergebnis.
    let wieder = summary(&l, "year", "2027-01-01").await;
    assert_eq!(jan(&wieder), jan(&erst));
    *l.pricing.lock().unwrap() = pricing(20.0);
    let neu = summary(&l, "year", "2027-01-01").await;
    assert!(close(&jan(&neu)["importCostEur"], 0.2), "neuer Bandpreis gilt rückwirkend: {}", jan(&neu));
    assert!(close(&zone(&jan(&neu), "Niedrig")["avgCtKwh"], 20.0), "{}", jan(&neu));
}

/// Live-Tageskosten: der Zählerschritt rechnet mit dem Bandpreis aus dem echten Auflöser (Zeit der Messung).
#[test]
fn live_kosten_nutzen_den_bandpreis() {
    // 10.01.2027 03:00 Berlin (Niedrig) und 19:00 Berlin (Hoch).
    for (t, ct) in [(ms("2027-01-10T02:00:00.000Z"), NIEDRIG), (ms("2027-01-10T18:00:00.000Z"), HOCH)] {
        let t0 = t - 3_600_000;
        let ctx = ctx_mit(json!({ "gridPositiveMeans": "grid_import", "userEnergyPricing": pricing(NIEDRIG) }), t0);
        let _prt = preise(&ctx, &[]);
        let kosten = EnergyCosts::new(&ctx);
        kosten.update(t0 as f64, 0.0);
        kosten.update(t as f64, 1000.0);
        assert!((kosten.energy().cost_eur - ct / 100.0).abs() < 1e-9, "{ct}: {:?}", kosten.energy());
    }
}

/// Codex-Runde 1 (P2): Die Streuung Preis gegen Spot zeigt keine Zeitzonen-Viertelstunden (wie Formel und Bins).
#[tokio::test]
async fn streuung_ohne_zeitzonen_punkte() {
    let rows = [bezug("2027-01-10T02:00:00.000Z", 1.0), bezug("2027-01-10T07:00:00.000Z", 2.0)];
    let l = lauf(&rows, &[], "2027-01-20");
    let args = SummaryArgs { view: "day".into(), date: "2027-01-10".into(), include_tariff_scatter: true, ..Default::default() };
    let v = l.rt.get_summary(args).await.unwrap();
    assert_eq!(v["tariffScatter"]["points"], json!([]), "{}", v["tariffScatter"]);
}

/// Fingerabdrücke der Monatsablage vor Z5 (Kopf ohne `touRev`, `SUMMARY_CACHE_VERSION` 17) für den Lauf in
/// `alte_monatsablage_vor_z5_wird_neu_gerechnet`, einmal mit dem alten `months.rs` (Stand 55abbc2a^) erzeugt.
const ALTE_FPS: [(&str, &str); 2] = [
    ("v17|year|2027-01-01|2027-01", "1642d95c29a2601ea57f9c1c1858c36d49c1eac0cf884a73f4956fbce93bb253"),
    ("v17|year|2027-01-01|2027-02", "462b3719977b2c5dda7aec212353b868b575a45c709c25f0d152ab077d0b15ad"),
];

/// Coordinator/Codex (P2 zu fbccbba1): Ein vor Z5 abgelegter abgeschlossener Monat (Bänder als Festpreis, „nicht
/// variabel“, ohne Zonen) darf nicht wiederverwendet werden, sonst zeigen Jahr/Gesamt 0 variablen Verbrauch und keine
/// Zonen. Die Ablage wird mit den alten Fingerabdrücken und einem Vor-Z5-Inhalt vorbelegt.
#[tokio::test]
async fn alte_monatsablage_vor_z5_wird_neu_gerechnet() {
    use std::io::{Read, Write};
    let rows = [bezug("2027-01-10T02:00:00.000Z", 1.0), bezug("2027-02-10T07:00:00.000Z", 2.0)];
    let l = lauf(&rows, &[], "2027-03-15");
    summary(&l, "year", "2027-01-01").await;
    {
        let mut cache = l.store.cache.lock().unwrap();
        assert_eq!(cache.len(), 2, "{:?}", cache.keys());
        for (key, fp) in ALTE_FPS {
            let e = cache.get_mut(key).unwrap_or_else(|| panic!("{key} fehlt"));
            let mut text = String::new();
            flate2::read::GzDecoder::new(&e.payload[..]).read_to_string(&mut text).unwrap();
            let mut p: Value = serde_json::from_str(&text).unwrap();
            // Stand vor Z5: keine Zonen in den Summen, Bänder als Festpreis gerechnet.
            strip_zones(&mut p);
            for s in p["slots"].as_array_mut().unwrap() {
                let s = s.as_object_mut().unwrap();
                for k in ["tariffKind", "tariffBandId", "tariffBandLabel"] {
                    s.remove(k);
                }
                if s.contains_key("tariffVariable") {
                    s.insert("tariffVariable".into(), json!(false));
                }
            }
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gz.write_all(serde_json::to_string(&p).unwrap().as_bytes()).unwrap();
            *e = CacheEntry { fingerprint: fp.to_string(), payload: gz.finish().unwrap() };
        }
    }
    let y = summary(&l, "year", "2027-01-01").await;
    let rows = y["tariffMonthRows"].as_array().unwrap();
    for (k, label, kwh) in [("2027-01", "Niedrig", 1.0), ("2027-02", "Standard", 2.0)] {
        let m = rows.iter().find(|r| r["key"] == k).unwrap_or_else(|| panic!("Monat {k}: {rows:?}"));
        assert!(m.get("zones").is_some_and(|z| z.is_array()), "{k}: alte Ablage wiederverwendet: {m}");
        assert!(close(&zone(m, label)["importKwh"], kwh), "{k}: {}", m["zones"]);
    }
}

fn strip_zones(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("zones");
            m.values_mut().for_each(strip_zones);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_zones),
        _ => {}
    }
}

/// Codex-Runde 2 (P2): Ein Band mit der Beschriftung „Standard“ bleibt eine eigene Zone neben dem Standard-Preis
/// außerhalb der Bänder.
#[tokio::test]
async fn band_namens_standard_bleibt_getrennt_vom_standard_preis() {
    let rows = [bezug("2027-01-10T02:00:00.000Z", 1.0), bezug("2027-01-10T07:00:00.000Z", 2.0)];
    let l = lauf(&rows, &[], "2027-01-20");
    let mut p = pricing(NIEDRIG);
    p["periods"][1]["timeBands"][0]["label"] = json!("Standard");
    *l.pricing.lock().unwrap() = p;
    let v = summary(&l, "day", "2027-01-10").await;
    let zones = v["kpis"]["tariff"]["zones"].as_array().unwrap().clone();
    let std: Vec<&Value> = zones.iter().filter(|z| z["label"] == "Standard").collect();
    assert_eq!(std.len(), 2, "{zones:?}");
    let band = std.iter().find(|z| z["bandIds"] == json!(["n1"])).unwrap_or_else(|| panic!("{zones:?}"));
    let rest = std.iter().find(|z| z["bandIds"] == json!([])).unwrap_or_else(|| panic!("{zones:?}"));
    assert!(close(&band["importKwh"], 1.0) && close(&band["avgCtKwh"], NIEDRIG), "{band}");
    assert!(close(&rest["importKwh"], 2.0) && close(&rest["avgCtKwh"], STANDARD), "{rest}");
}

/// Codex-Runde 2 (P3): Zwei Zeitzonen-Zeiträume mit gleicher Kennung und gleichem Standard-Preis, aber eigener
/// Beschriftung: jeder Zeitraum behält im Vergleich seine eigene Quelle.
#[tokio::test]
async fn vergleichsquellen_je_zeitraum_trotz_gleicher_kennung() {
    let rows = [bezug("2027-01-10T07:00:00.000Z", 1.0), bezug("2027-02-10T07:00:00.000Z", 2.0)];
    let l = lauf(&rows, &[], "2027-03-15");
    let mut p = pricing(NIEDRIG);
    let mut feb = p["periods"][1].clone();
    p["periods"][1]["endDate"] = json!("2027-01-31");
    feb["label"] = json!("Octopus Heat Februar");
    feb["startDate"] = json!("2027-02-01");
    p["periods"].as_array_mut().unwrap().push(feb);
    *l.pricing.lock().unwrap() = p;
    let v = summary(&l, "year", "2027-01-01").await;
    let sources = v["kpis"]["fixedCompareSources"].as_array().unwrap();
    let labels: Vec<&Value> = sources.iter().map(|s| &s["label"]).collect();
    assert!(labels.contains(&&json!("Octopus Heat")) && labels.contains(&&json!("Octopus Heat Februar")), "{sources:?}");
}

#[tokio::test]
async fn neg_preisfolge_mit_luecke_nach_wiederherstellung_des_januars() {
    // Drei negative Stunden im Januar. Mit einer fehlenden Stunde
    // bis zur ersten Februar-Messung dürfen sie nicht als vier zählen.
    let rows: Vec<_> = [
        "2026-01-31T20:00:00.000Z",
        "2026-01-31T21:00:00.000Z",
        "2026-01-31T22:00:00.000Z",
        "2026-02-01T00:00:00.000Z",
        "2026-02-01T01:00:00.000Z",
        "2026-02-01T02:00:00.000Z",
        "2026-02-01T03:00:00.000Z",
    ]
    .iter()
    .map(|t| (bezug(t, 1.0).0, json!({"ts":t,"priceCtKwh":-5.0,"priceEurMwh":-50.0})))
    .collect();
    let l = lauf(&rows, &[], "2026-02-07");
    l.pricing.lock().unwrap()["pvPlants"] = json!([{"kwp":500,"commissionedAt":"2022-01-01"}]);
    let first = summary(&l, "year", "2026-01-01").await;
    assert_eq!(l.store.cache.lock().unwrap().len(), 1);
    let restored = summary(&l, "year", "2026-01-01").await;
    assert_eq!(first["kpis"]["negPriceAffectedSlots"], 1.0);
    assert_eq!(restored["kpis"]["negPriceAffectedSlots"], first["kpis"]["negPriceAffectedSlots"]);
}
