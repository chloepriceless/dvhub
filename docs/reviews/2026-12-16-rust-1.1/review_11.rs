//! Zusatzprüfungen für den Rust-Stand 77abf1c2. Nur mit simulierten Preisantworten und Testuhr.
//! Als crates/dvhub/tests/review_11.rs in einer Testkopie ausführen.
#![allow(clippy::unwrap_used)]
use dvhub_core::ports::{PollCycle, PollCycleListener};
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_history::energy_costs::EnergyCosts;
use dvhub_prices::epex_fetch::{day_complete, epex_refresh_due};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::runtime::{PricesRuntime, install_ports};
use dvhub_prices::store::MemStore;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const Q: i64 = 900_000;
const NOW: i64 = 1_797_426_300_000; // 16.12.2026 14:05 Berlin
const START: i64 = NOW - 56 * Q - 300_000;
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn rows(count: i64) -> Vec<Value> {
    (0..count).map(|i| json!({"ts": START + i * Q, "price": if i == 56 { -50 } else { 100 }})).collect()
}

struct Rig {
    ctx: Ctx,
    rt: Arc<PricesRuntime>,
    store: Arc<MemStore>,
    answer: Arc<Mutex<Value>>,
}

impl Rig {
    fn new() -> Self {
        Self::with_bands(json!([]))
    }

    fn with_bands(bands: Value) -> Self {
        let path = std::env::temp_dir().join(format!("dvhub-review-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir(&path).unwrap();
        let mut cfg = dvhub_core::empty_config(path.join("config.json"));
        cfg.effective_config = json!({
            "epex":{"enabled":true, "timezone":"Europe/Berlin","bzn":"DE-LU"},
            "schedule":{"timezone":"Europe/Berlin"}, "gridPositiveMeans":"grid_import",
            "userEnergyPricing":{"mode":"fixed", "fixedGrossImportCtKwh":30, "timeBands":bands}
        });
        let ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(NOW)), Paths::for_tests(path));
        let answer = Arc::new(Mutex::new(Value::Null));
        let data = answer.clone();
        let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
            let body = data.lock().unwrap();
            if body.is_null() || !req.url.contains("dvhub.online") {
                return Err(FetchError::Network("offline".to_string()));
            }
            Ok(Response::json(200, &body))
        }));
        let store = Arc::new(MemStore::default());
        let rt = Arc::new(PricesRuntime::new(&ctx, fetch, Some(store.clone())));
        install_ports(&ctx, &rt);
        Self { ctx, rt, store, answer }
    }

    async fn load(&self, data: Vec<Value>) {
        *self.answer.lock().unwrap() = json!({"data": data});
        self.rt.epex.fetch_epex_day().await;
    }

    async fn get(&self, path: &str) -> Value {
        let defs = dvhub_optimizer::routes(&self.ctx);
        let d = defs.iter().find(|r| r.meta.path.as_str() == path && r.meta.method == http::Method::GET).unwrap();
        let req = http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap();
        let res = d.handler.call(req, self.ctx.clone()).await;
        assert_eq!(res.status(), 200);
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap()
    }
}

#[tokio::test]
async fn export_von_96_viertelstunden() {
    let r = Rig::new();
    r.load(rows(96)).await;
    let input = r.ctx.state.get(Slice::Epex);
    assert_eq!(input["data"].as_array().unwrap().len(), 96);
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), Some(-5.0));
    let eos = r.get("/api/integration/eos").await;
    let em = r.get("/api/integration/emhass").await;
    let counts = [&eos["prices"], &em["load_cost_forecast"], &em["price_timestamps"], &em["prod_price_forecast"]]
        .map(|v| v.as_array().unwrap().len());
    assert_eq!(counts, [96; 4]);
    assert_eq!(em["load_cost_forecast"][56], -0.05);
}

#[tokio::test]
async fn kein_erloes_mit_morgigem_preis() {
    let r = Rig::new();
    r.load(vec![json!({"ts":START+96*Q,"price":180})]).await;
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), None);
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - Q) as f64, -4000.0);
    e.update(NOW as f64, -4000.0);
    let s = e.summary();
    println!("Tagesbilanz {s}");
    assert_eq!(s["exportKwh"], 1.0);
    assert!(s["priceNowCtKwh"] != 18.0 && s["revenueEur"] != 0.18, "Preis oder Erlös stammt aus der Zukunft: {s}");
}

#[tokio::test]
async fn null_ist_kein_nullpreis() {
    let r = Rig::new();
    let mut list = rows(96);
    list[56]["price"] = Value::Null;
    r.load(list).await;
    let st = r.rt.epex.state();
    println!("Zeile 56 {:?}", st["data"][56]);
    assert!(!st["data"].as_array().unwrap().iter().any(|v| v["ts"] == START + 56 * Q && v["eur_mwh"] == 0.0));
}

#[tokio::test]
async fn teilantwort_verliert_keine_bekannten_preise() {
    let r = Rig::new();
    r.load(rows(192)).await;
    assert_eq!(r.rt.epex.state()["data"].as_array().unwrap().len(), 192);
    r.load(rows(97)).await;
    let s = r.rt.epex.state();
    let data = s["data"].as_array().unwrap();
    println!("Rest={}, neuer Abruf fällig={}", data.len(), epex_refresh_due(Some(&s), &r.ctx.config.effective(), NOW + Q));
    assert_eq!(data.len(), 192);
}

#[tokio::test]
async fn ein_morgenwert_reicht_nicht() {
    let r = Rig::new();
    r.load(rows(97)).await;
    let s = r.rt.epex.state();
    assert!(!day_complete(&s["data"].as_array().unwrap()[96..], "2026-12-17", "Europe/Berlin"));
    assert!(epex_refresh_due(Some(&s), &r.ctx.config.effective(), NOW + Q));
}

#[tokio::test]
async fn erneuter_versuch_nach_ausfall() {
    let r = Rig::new();
    r.load(rows(192)).await;
    *r.answer.lock().unwrap() = Value::Null;
    r.rt.epex.fetch_epex_day().await;
    let s = r.rt.epex.state();
    assert_eq!(s["ok"], false);
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), None);
    println!(
        "Stand bei Ausfall: {} Slots, Abruf nach 6 h={}",
        s["data"].as_array().unwrap().len(),
        epex_refresh_due(Some(&s), &r.ctx.config.effective(), NOW + 24 * Q)
    );
    assert!(epex_refresh_due(Some(&s), &r.ctx.config.effective(), NOW + 25 * Q));
    assert!(epex_refresh_due(Some(&s), &r.ctx.config.effective(), NOW + Q));
}

#[tokio::test]
async fn luecke_veraendert_den_takt_nicht() {
    let r = Rig::new();
    let mut list = rows(96);
    list.remove(1);
    r.load(list).await;
    for _ in 0..50 {
        if !r.store.samples.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let samples = r.store.samples.lock().unwrap();
    assert_eq!(samples.len(), 190);
    println!("1800 Sekunden bei {} von 190 Samples", samples.iter().filter(|s| s["resolutionSeconds"] == 1800).count());
    assert!(samples.iter().all(|s| s["resolutionSeconds"] == 900), "Auflösung in Sekunden: {}", samples[100]["resolutionSeconds"]);
}

#[tokio::test]
async fn luecke_waehrend_des_betriebs() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, NOW - 8 * Q, true, 0).await;
    poll(&e, NOW - 7 * Q, false, 0).await;
    poll(&e, NOW - Q, false, 0).await;
    poll(&e, NOW, true, 5000).await;
    println!("Messpause {}", e.summary());
    assert!(e.energy().import_wh < 10_000.0, "zwei Stunden ohne Messung vollständig zum letzten Leistungswert integriert");
}

#[tokio::test]
async fn sechs_stunden_luecke_ist_kein_bestaetigter_slot() {
    let r = Rig::new();
    r.load(vec![json!({"ts": NOW-8*Q, "price":100}), json!({"ts":NOW+16*Q,"price":180})]).await;
    let src = r.ctx.ports.prices.get();
    assert_eq!(src.current_price(NOW), None);
    let spans = src.slots(NOW, NOW + 1);
    assert!(spans.iter().all(|s| s.estimated), "Abschnitte {spans:?}");
}

#[tokio::test]
async fn echte_null_und_negative_preise_sind_gueltig() {
    let r = Rig::new();
    let mut list = rows(96);
    list[57]["price"] = json!(0);
    r.load(list).await;
    let src = r.ctx.ports.prices.get();
    assert_eq!(src.current_price(NOW), Some(-5.0));
    assert_eq!(src.current_price(NOW + Q), Some(0.0));
    assert_eq!(src.current_price(START - 1), None);
    assert_eq!(src.current_price(START + 100 * Q), None);
    assert_eq!(src.slots(START, START + 96 * Q).len(), 96);
}

#[tokio::test]
async fn neustart_ueberbrueckt_keine_messpause() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 9 * Q) as f64, 4000.0);
    e.update((NOW - 8 * Q) as f64, 4000.0);
    e.persist();
    drop(e);
    let e = EnergyCosts::new(&r.ctx);
    e.update(NOW as f64, 5000.0);
    assert_eq!(e.summary()["importKwh"], 1.0);
    assert_eq!(e.summary()["costEur"], 0.30);
}

fn band() -> Rig {
    Rig::with_bands(json!([{"id":"test","label":"Mittag","start":"14:00","end":"15:00","priceCtKwh":10}]))
}

#[tokio::test]
async fn festpreisband_ohne_boersenpreis() {
    let r = band();
    let s = r.rt.user_energy_pricing_summary();
    assert_eq!(s["current"]["importPriceCtKwh"], 10.0, "Status {s}");
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 300_000) as f64, 12000.0);
    e.update(NOW as f64, 12000.0);
    assert_eq!(e.summary()["costEur"], 0.10);
    let src = r.ctx.ports.prices.get();
    assert_eq!(src.slot_price(NOW).and_then(|p| p.import_ct_kwh), Some(10.0));
}

#[tokio::test]
async fn wechsel_bei_konstanter_leistung() {
    let r = band();
    r.load(rows(96)).await;
    let src = r.ctx.ports.prices.get();
    let change = START + 56 * Q;
    assert_eq!(src.slot_price(change - 1).unwrap().import_ct_kwh, Some(30.0));
    assert_eq!(src.slot_price(change).unwrap().import_ct_kwh, Some(10.0));
    let e = EnergyCosts::new(&r.ctx);
    // 13:55–14:05 bei konstant 6 kW, je 0,5 kWh vor und nach dem Wechsel.
    e.update((NOW - 600_000) as f64, 6000.0);
    e.update(NOW as f64, 6000.0);
    assert_eq!(e.summary()["importKwh"], 1.0);
    assert_eq!(e.summary()["costEur"], 0.20);
}

#[tokio::test]
async fn komplette_tage_auch_bei_zeitumstellung() {
    for (date, start, n) in [("2026-03-29", "2026-03-28T23:00:00Z", 92), ("2026-10-25", "2026-10-24T22:00:00Z", 100)] {
        let start = dvhub_prices::js::date_parse(start).unwrap();
        let data: Vec<_> = (0..n).map(|i| json!({"ts": start+i*Q,"day":date,"ct_kwh":10})).collect();
        assert!(day_complete(&data, date, "Europe/Berlin"));
        assert!(!day_complete(&data[1..], date, "Europe/Berlin"));
    }
}

async fn poll(e: &EnergyCosts, at: i64, valid: bool, watts: i64) {
    e.after_poll(&PollCycle {
        wall_ms: at,
        mono: std::time::Instant::now(),
        meter: json!({"ok":valid, "updatedAt":at, "grid_total_w":watts}),
        victron: Value::Null,
        dv_regs: [0; 5],
    })
    .await;
}

#[tokio::test]
async fn ruecksprung_zaehlt_nicht_doppelt() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    // 3,6 kW = 1 Wh pro Sekunde. Eine verspätete Meldung darf den letzten Stand nicht zurücksetzen.
    for offset in [-6000, -2000, -4000, 0] {
        poll(&e, NOW + offset, true, 3600).await;
    }
    assert_eq!(e.summary()["importWh"], 6.0);
}

#[tokio::test]
async fn wiederholter_zeitstempel_zaehlt_einmal() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    for offset in [-6000, -2000, -2000, 0] {
        poll(&e, NOW + offset, true, 3600).await;
    }
    assert_eq!(e.summary()["importWh"], 6.0);
}

#[tokio::test]
async fn zwei_sekunden_an_der_tarifgrenze() {
    let r = band();
    let e = EnergyCosts::new(&r.ctx);
    let change = START + 56 * Q;
    // 2 Sekunden bis genau 14 Uhr, 18 kW entsprechen 10 Wh, durchgehend im alten 30-ct-Band.
    poll(&e, change - 2000, true, 18000).await;
    poll(&e, change, true, 18000).await;
    assert_eq!(e.summary()["importWh"], 10.0);
    assert_eq!(e.summary()["costEur"], 0.003);
}
