//! Regressionstests aus dem Review für 1.1 mit simulierter Preisquelle und Testuhr.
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
    path: std::path::PathBuf,
    ctx: Ctx,
    rt: Arc<PricesRuntime>,
    store: Arc<MemStore>,
    answer: Arc<Mutex<Value>>,
    clock: Arc<FakeClock>,
    /// Antwort der öffentlichen Ersatzquelle (Energy Charts); `Null` = nicht erreichbar.
    charts: Arc<Mutex<Value>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

impl Rig {
    fn new() -> Self {
        Self::with_bands(json!([]))
    }

    fn with_bands(bands: Value) -> Self {
        Self::with_pricing(json!({"mode":"fixed", "fixedGrossImportCtKwh":30, "timeBands":bands}))
    }

    fn with_pricing(pricing: Value) -> Self {
        let path = std::env::temp_dir().join(format!("dvhub-review-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir(&path).unwrap();
        let mut cfg = dvhub_core::empty_config(path.join("config.json"));
        cfg.effective_config = json!({
            "epex":{"enabled":true, "timezone":"Europe/Berlin","bzn":"DE-LU"},
            "schedule":{"timezone":"Europe/Berlin"}, "gridPositiveMeans":"grid_import",
            "userEnergyPricing":pricing
        });
        let clock = Arc::new(FakeClock::new(NOW));
        let ctx = Ctx::for_tests(cfg, clock.clone(), Paths::for_tests(path.clone()));
        let answer = Arc::new(Mutex::new(Value::Null));
        let data = answer.clone();
        let charts = Arc::new(Mutex::new(Value::Null));
        let fallback = charts.clone();
        let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
            let source = if req.url.contains("dvhub.online") {
                &data
            } else if req.url.contains("energy-charts") {
                &fallback
            } else {
                return Err(FetchError::Network("offline".to_string()));
            };
            let body = source.lock().unwrap();
            if body.is_null() {
                return Err(FetchError::Network("offline".to_string()));
            }
            Ok(Response::json(200, &body))
        }));
        let store = Arc::new(MemStore::default());
        let rt = Arc::new(PricesRuntime::new(&ctx, fetch, Some(store.clone())));
        install_ports(&ctx, &rt);
        Self { path, ctx, rt, store, answer, clock, charts }
    }

    /// Eigene Quelle fällt aus, die Ersatzquelle liefert die Viertelstunden `slots` (100 EUR/MWh).
    async fn load_fallback(&self, slots: std::ops::Range<i64>) {
        *self.answer.lock().unwrap() = Value::Null;
        let (unix, price): (Vec<i64>, Vec<i64>) = slots.map(|i| ((START + i * Q) / 1000, 100)).unzip();
        *self.charts.lock().unwrap() = json!({"unix_seconds": unix, "price": price});
        self.rt.epex.fetch_epex_day().await;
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
    assert_eq!(em["price_timestamps"][56], "2026-12-16T13:00:00.000Z");
    assert_eq!(eos["prices"][56]["ts"], START + 56 * Q);
    assert_eq!(eos["prices"][56]["ct_kwh"], -5.0);
}

#[tokio::test]
async fn ersatzquelle_mit_aktuellem_preis_gewinnt_gegen_laengere_alte_teilreihe() {
    let r = Rig::new();
    // Die eigene Quelle hatte nur 00:00–11:45 geliefert. Um 14:05 fehlt damit der aktuelle Preis.
    r.load(rows(48)).await;
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), None);
    // Sie fällt aus, die Ersatzquelle liefert 14:00–24:00: weniger Zeilen, aber die einzigen, die jetzt gelten.
    r.load_fallback(56..96).await;
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), Some(10.0));
    let st = r.ctx.state.get(Slice::Epex);
    assert_eq!(st["activeSource"], "energy_charts");
    assert_eq!(st["data"].as_array().unwrap().len(), 40);
}

#[tokio::test]
async fn laengere_alte_teilreihe_bleibt_wenn_die_neue_den_jetzigen_preis_auch_nicht_hat() {
    let r = Rig::new();
    // Alt deckt 00:00–15:00 und damit 14:05; die Ersatzquelle liefert nur den Abend.
    r.load(rows(60)).await;
    r.load_fallback(80..96).await;
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), Some(-5.0));
    assert_eq!(r.ctx.state.get(Slice::Epex)["data"].as_array().unwrap().len(), 60);
}

#[tokio::test]
async fn einzelne_nachgelieferte_stunde_vervollstaendigt_den_stundentag() {
    let r = Rig::new();
    let hour = |h: i64| json!({"ts": START + h * 4 * Q, "price": 100});
    r.load((0..24).filter(|h| *h != 5).map(hour).collect()).await;
    assert_eq!(r.ctx.state.get(Slice::Epex)["data"].as_array().unwrap().len(), 23);
    r.load(vec![hour(5)]).await;
    let st = r.ctx.state.get(Slice::Epex);
    assert_eq!(st["data"].as_array().unwrap().len(), 24);
    assert!(day_complete(st["data"].as_array().unwrap(), "2026-12-16", "Europe/Berlin"));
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
    assert_eq!(s["exportKwh"], 1.0);
    assert!(s["priceNowCtKwh"].is_null());
    assert_eq!(s["revenueEur"], 0.0);
    assert_eq!(s["unpricedExportWh"], 1000.0);
}

#[tokio::test]
async fn null_ist_kein_nullpreis() {
    let r = Rig::new();
    let mut list = rows(96);
    for (i, invalid) in [Value::Null, json!("   "), json!(false), json!("NaN")].into_iter().enumerate() {
        list[56 + i]["price"] = invalid;
    }
    r.load(list).await;
    let st = r.rt.epex.state();
    assert_eq!(st["data"].as_array().unwrap().len(), 92);
}

#[tokio::test]
async fn teilantwort_verliert_keine_bekannten_preise() {
    let r = Rig::new();
    r.load(rows(192)).await;
    assert_eq!(r.rt.epex.state()["data"].as_array().unwrap().len(), 192);
    r.load(rows(97)).await;
    let s = r.rt.epex.state();
    let data = s["data"].as_array().unwrap();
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
    let mut previous = r.rt.epex.state();
    previous["updatedAt"] = json!(NOW - Q);
    r.rt.epex.set_state(previous);
    *r.answer.lock().unwrap() = Value::Null;
    r.rt.epex.fetch_epex_day().await;
    let s = r.rt.epex.state();
    assert_eq!(s["ok"], false);
    assert_eq!(s["updatedAt"], NOW - Q);
    assert_eq!(s["lastAttemptAt"], NOW);
    // Die schon bekannten Preise gelten weiter.
    assert!(!r.ctx.ports.prices.get().slots(NOW, NOW + Q).is_empty());
    assert!(r.ctx.ports.prices.get().current_price(NOW).is_some());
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
    assert!(samples.iter().all(|s| s["resolutionSeconds"] == 900), "Auflösung in Sekunden: {}", samples[100]["resolutionSeconds"]);
}

#[tokio::test]
async fn luecke_waehrend_des_betriebs_wird_geschaetzt() {
    // Christin 17.12.2026: Die Lücke wird aus der Leistung davor und danach geschätzt und ausgewiesen.
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, NOW - 8 * Q, true, 0).await;
    poll(&e, NOW - 7 * Q, false, 0).await;
    poll(&e, NOW - Q, false, 0).await;
    poll(&e, NOW, true, 5000).await;
    // Zwei Stunden von 0 auf 5 kW: im Mittel 2,5 kW. 12:05 bis 14:05 berührt neun Viertelstunden.
    assert_eq!(e.summary()["importWh"], 5000.0);
    assert_eq!(e.summary()["estimatedSlots"], 9);
    assert!(e.summary().get("missingSeconds").is_none(), "{}", e.summary());
    poll(&e, NOW + 2000, true, 3600).await;
    assert_eq!(e.summary()["importWh"], 5002.0);
    assert_eq!(e.summary()["estimatedSlots"], 9, "eine normale Messung ist keine Schätzung");
    e.persist();
    let restored = EnergyCosts::new(&r.ctx);
    assert_eq!(restored.summary()["estimatedSlots"], 9);
}

#[tokio::test]
async fn schaetzung_folgt_dem_vorzeichen_der_leistung() {
    // Eine Stunde von 3,6 kW Einspeisung zu 3,6 kW Bezug: je eine halbe Stunde mit im Mittel 1,8 kW.
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, NOW - 4 * Q, true, -3600).await;
    poll(&e, NOW, true, 3600).await;
    assert_eq!(e.summary()["exportWh"], 900.0, "{}", e.summary());
    assert_eq!(e.summary()["importWh"], 900.0, "{}", e.summary());
    assert_eq!(e.summary()["estimatedSlots"], 5);
}

#[tokio::test]
async fn schaetzung_ueber_mitternacht_trennt_die_tage() {
    let r = Rig::new();
    let midnight = dvhub_prices::js::date_parse("2026-12-16T23:00:00Z").unwrap();
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, midnight - 2 * Q, true, 3600).await;
    poll(&e, midnight + 2 * Q, true, 3600).await;
    assert_eq!(e.summary()["day"], "2026-12-17");
    assert_eq!(e.summary()["importWh"], 1800.0);
    assert_eq!(e.summary()["estimatedSlots"], 2);
    let ended = r.ctx.events.recent(50).into_iter().find(|e| e.event == "energy_day_end").unwrap();
    assert_eq!((&ended.details["importKwh"], &ended.details["estimatedSlots"]), (&json!(1.8), &json!(2)));
    assert!(ended.details.get("missingSeconds").is_none(), "{}", ended.details);
}

#[tokio::test]
async fn neustart_ueber_mitternacht_schaetzt_ab_mitternacht() {
    let r = Rig::new();
    let midnight = START + 96 * Q;
    let e = EnergyCosts::new(&r.ctx);
    e.update((midnight - 3 * Q) as f64, 3600.0);
    e.update((midnight - 2 * Q) as f64, 3600.0);
    e.persist();
    drop(e);
    r.clock.set(midnight + 2 * Q + 1);
    let e = EnergyCosts::new(&r.ctx);
    assert_eq!(e.summary()["importWh"], 0.0, "die Summen des Vortags gelten nicht");
    e.update((midnight + 2 * Q) as f64, 3600.0);
    assert_eq!(e.summary()["importWh"], 1800.0, "{}", e.summary());
    assert_eq!(e.summary()["estimatedSlots"], 2);
}

#[tokio::test]
async fn richtungswechsel_in_der_minute_trennt_bezug_und_einspeisung() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    let minute = NOW - NOW.rem_euclid(60_000);
    e.update(minute as f64, -3600.0);
    e.update(f64::NAN, 0.0);
    e.update((minute + 60_000) as f64, 3600.0);
    assert_eq!((&e.summary()["importWh"], &e.summary()["exportWh"]), (&json!(15), &json!(15)), "{}", e.summary());
}

#[tokio::test]
async fn geaenderte_vorzeichenregel_im_ausfall_bleibt_bezug() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, NOW - 4 * Q, true, 3600).await; // grid_import: positiv ist Bezug
    let mut next = (*r.ctx.config.current()).clone();
    next.effective_config["gridPositiveMeans"] = json!("feed_in");
    r.ctx.config.publish(next);
    poll(&e, NOW, true, -3600).await; // dieselben 3,6 kW Bezug, jetzt negativ gemeldet
    assert_eq!((&e.summary()["importWh"], &e.summary()["exportWh"]), (&json!(3600), &json!(0)), "{}", e.summary());
    assert_eq!(e.summary()["estimatedSlots"], 5);
}

#[tokio::test]
async fn laenger_als_ein_tag_wird_nicht_geschaetzt() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    let start = dvhub_prices::js::date_parse("2026-12-15T08:00:00Z").unwrap();
    poll(&e, start, true, 3600).await;
    poll(&e, start + 100 * Q, true, 3600).await;
    assert_eq!(e.summary()["importWh"], 0.0, "{}", e.summary());
    assert!(e.summary().get("estimatedSlots").is_none(), "{}", e.summary());
    assert!(e.summary()["missingSeconds"].as_f64().unwrap() > 0.0);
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
async fn neustart_schaetzt_die_messpause_mit_preis() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 9 * Q) as f64, 4000.0);
    e.update((NOW - 8 * Q) as f64, 4000.0);
    e.persist();
    drop(e);
    let e = EnergyCosts::new(&r.ctx);
    e.update(NOW as f64, 5000.0);
    // 1 kWh gemessen, dazu zwei Stunden geschätzt mit im Mittel 4,5 kW; alles zum Preis seiner Zeit bewertet.
    assert_eq!(e.summary()["importKwh"], 10.0);
    assert_eq!(e.summary()["costEur"], 3.0);
}

#[tokio::test]
async fn neustart_weist_die_ausfallzeit_als_geschaetzt_aus() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 9 * Q) as f64, 4000.0);
    e.update((NOW - 8 * Q) as f64, 4000.0);
    e.persist();
    drop(e);
    let e = EnergyCosts::new(&r.ctx);
    e.update(NOW as f64, 5000.0);
    // Die Leistung vor dem Ausfall kommt aus der Datei: 4 kW davor, 5 kW danach.
    assert_eq!(e.summary()["importKwh"], 10.0);
    assert_eq!(e.summary()["estimatedSlots"], 9, "{}", e.summary());
    assert!(e.summary().get("missingSeconds").is_none(), "{}", e.summary());
}

#[tokio::test]
async fn gespeicherter_zeitstempel_aus_der_zukunft_sperrt_die_zaehlung_nicht() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    // Die Uhr stand beim letzten Lauf vor (Box ohne Uhrenbaustein) und geht nach dem Neustart richtig.
    e.update((NOW + Q) as f64, 3600.0);
    e.persist();
    drop(e);
    let e = EnergyCosts::new(&r.ctx);
    e.update(NOW as f64, 3600.0);
    e.update((NOW + 60_000) as f64, 3600.0);
    assert_eq!(e.summary()["importWh"], 60.0, "{}", e.summary());
}

#[tokio::test]
async fn uebernommener_zeitstempel_nach_uhrkorrektur_sperrt_die_zaehlung_nicht() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 1000) as f64, 3600.0);
    e.persist();
    drop(e);
    // Beim Start ging die Uhr noch vor (der gespeicherte Stand wirkt gültig), vor dem ersten Messwert wird sie gestellt.
    let e = EnergyCosts::new(&r.ctx);
    r.clock.set(NOW - 8 * Q);
    e.update((NOW - 8 * Q) as f64, 3600.0);
    e.update((NOW - 8 * Q + 60_000) as f64, 3600.0);
    assert_eq!(e.summary()["importWh"], 60.0, "{}", e.summary());
}

#[tokio::test]
async fn doppelter_messwert_verbindet_kein_unterbrochenes_messpaar() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    e.update(NOW as f64, 3600.0);
    e.update(f64::NAN, 3600.0); // fehlgeschlagene Abfrage
    e.update(NOW as f64, 3600.0); // derselbe Messwert noch einmal
    e.update((NOW + 60_000) as f64, 3600.0);
    // Das Messpaar bleibt unterbrochen: Die Minute ist geschätzt, nicht gemessen.
    assert_eq!(e.summary()["importWh"], 60.0, "{}", e.summary());
    assert_eq!(e.summary()["estimatedSlots"], 1, "{}", e.summary());
}

#[tokio::test]
async fn verspaetete_meldung_nach_neustart_zaehlt_nicht_doppelt() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 120_000) as f64, 3600.0);
    e.update((NOW - 60_000) as f64, 3600.0);
    e.persist();
    drop(e);
    let e = EnergyCosts::new(&r.ctx);
    e.update((NOW - 120_000) as f64, 3600.0); // verspätet: liegt vor dem gespeicherten Stand, die Uhr stimmt
    e.update(NOW as f64, 3600.0);
    // 60 Wh gemessen, die Minute über den Neustart geschätzt; die verspätete Meldung zählt nichts.
    assert_eq!(e.summary()["importWh"], 120.0, "{}", e.summary());
    assert_eq!(e.summary()["estimatedSlots"], 1, "{}", e.summary());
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

#[tokio::test]
async fn mitternacht_teilt_messung_und_verspaetete_werte_bleiben_draussen() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    let midnight = START + 96 * Q;
    for offset in [-1000, 1000, -500] {
        poll(&e, midnight + offset, true, 3600).await;
    }
    assert_eq!(e.summary()["day"], "2026-12-17");
    assert_eq!(e.summary()["importWh"], 1.0);
    let ended = r.ctx.events.recent(50).into_iter().find(|e| e.event == "energy_day_end").unwrap();
    assert_eq!(ended.details["importKwh"], 0.001);
}

#[tokio::test]
async fn stundenlange_luecke_ohne_fehler_wird_geschaetzt_und_ausgewiesen() {
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, NOW - 4 * Q, true, 3600).await;
    poll(&e, NOW, true, 3600).await;
    assert_eq!(e.summary()["importWh"], 3600.0);
    assert_eq!(e.summary()["estimatedSlots"], 5, "13:05 bis 14:05 berührt fünf Viertelstunden");
    assert!(e.summary().get("missingSeconds").is_none(), "{}", e.summary());
}

#[tokio::test]
async fn langsamer_abfragetakt_ist_keine_messluecke() {
    // Der echte Takt hängt am Herstellerprofil, nicht an `meterPollMs`: SMA Speedwire fragt frühestens
    // alle 10 s, ein Durchgang mit Pausen je Anfrage dauert bis etwa 50 s. 3,6 kW = 1 Wh pro Sekunde.
    let r = Rig::new();
    let e = EnergyCosts::new(&r.ctx);
    for offset in [-110_000, -100_000, -50_000, 0] {
        poll(&e, NOW + offset, true, 3600).await;
    }
    assert_eq!(e.summary()["importWh"], 110.0);
    assert!(e.summary().get("missingSeconds").is_none(), "{}", e.summary());
    assert!(e.summary().get("estimatedSlots").is_none(), "{}", e.summary());
}

#[tokio::test]
async fn keine_uebernahme_aus_fremder_preiszone() {
    let r = Rig::new();
    r.load(rows(192)).await;
    let mut previous = r.rt.epex.state();
    previous["bzn"] = json!("FR");
    r.rt.epex.set_state(previous);
    r.load(rows(97)).await;
    assert_eq!(r.rt.epex.state()["data"].as_array().unwrap().len(), 97);
}

#[tokio::test]
async fn planung_erst_beim_ersten_vollstaendigen_folgetag() {
    let r = Rig::new();
    for (n, count) in [(97, 0), (192, 1), (192, 1)] {
        r.load(rows(n)).await;
        assert_eq!(r.ctx.events.recent(50).iter().filter(|e| e.event == "epex_dayahead_arrived").count(), count);
    }
}

#[tokio::test]
async fn dynamischer_bezug_ohne_preis_bleibt_offen() {
    let r = Rig::with_pricing(json!({"mode":"dynamic","components":{"energyMarkupCtKwh":7}}));
    let e = EnergyCosts::new(&r.ctx);
    poll(&e, NOW - 2000, true, 3600).await;
    poll(&e, NOW, true, 3600).await;
    let summary = e.summary();
    assert_eq!(summary["unpricedImportWh"], 2.0);
    assert_eq!(summary["costEur"], 0.0);
    assert_eq!(r.ctx.ports.prices.get().slot_price(NOW).and_then(|s| s.import_ct_kwh), None);
}

#[tokio::test]
async fn iso_preise_bleiben_lesbar_und_ungueltige_zeilen_entfallen() {
    let r = Rig::new();
    r.rt.epex.set_state(json!({"ok":true,"data":[
        {"ts":"2026-12-16T14:00:00+01:00","eur_mwh":0},
        {"ts":"2026-12-16T14:15:00+01:00","eur_mwh":null},
        {"ts":null,"eur_mwh":100}
    ]}));
    r.rt.epex.publish();
    let em = r.get("/api/integration/emhass").await;
    assert_eq!(em["price_timestamps"], json!(["2026-12-16T13:00:00.000Z"]));
    assert_eq!(em["load_cost_forecast"], json!([0]));
}

#[tokio::test]
async fn ausfall_ueber_mehrere_tage_trennt_die_tagesabschluesse() {
    // Lokaler Freitag vor der Umstellung bis zum folgenden Montag; je Fall ein frisches Gerät (ohne Stand des anderen).
    for (start, end, seconds) in
        [("2026-03-27T22:30:00Z", "2026-03-29T22:15:00Z", 47 * 3600), ("2026-10-23T21:30:00Z", "2026-10-25T23:15:00Z", 49 * 3600)]
    {
        let r = Rig::new();
        let e = EnergyCosts::new(&r.ctx);
        poll(&e, dvhub_prices::js::date_parse(start).unwrap(), true, 3600).await;
        poll(&e, dvhub_prices::js::date_parse(end).unwrap(), true, 3600).await;
        assert_eq!(e.summary()["missingSeconds"], 900.0);
        assert_eq!(e.summary()["importWh"], 0.0);
        let events = r.ctx.events.recent(50);
        assert!(events.iter().any(|ev| ev.event == "energy_days_missing" && ev.details["missingSeconds"] == seconds));
        let day = if seconds == 47 * 3600 { "2026-03-27" } else { "2026-10-23" };
        let last = events.iter().find(|ev| ev.event == "energy_day_end" && ev.details["day"] == day).unwrap();
        assert_eq!(last.details["missingSeconds"], 1800.0);
    }
}

#[tokio::test]
async fn teilantworten_des_gleichen_anbieters_ergaenzen_sich() {
    let r = Rig::new();
    let mut list = rows(96);
    list.remove(95);
    r.load(list).await;
    let mut second = rows(96);
    second[56]["price"] = json!(-80);
    second.remove(0);
    r.load(second).await;
    let data = r.rt.epex.state()["data"].clone();
    assert!(day_complete(data.as_array().unwrap(), "2026-12-16", "Europe/Berlin"));
    assert_eq!(data.as_array().unwrap().len(), 96);
    assert_eq!(r.ctx.ports.prices.get().current_price(NOW), Some(-8.0));
}

#[tokio::test]
async fn kurze_teilantwort_bei_ausfall_der_luox_quelle() {
    let r = Rig::new();
    let mut cfg = (*r.ctx.config.current()).clone();
    cfg.effective_config["epex"]["priceSource"] = json!("luox");
    r.ctx.config.publish(cfg);
    r.load(rows(95)).await;
    r.load(rows(96).split_off(95)).await;
    let state = r.rt.epex.state();
    assert_eq!(state["sourceByDay"]["2026-12-16"], "dvhub");
    assert!(day_complete(state["data"].as_array().unwrap(), "2026-12-16", "Europe/Berlin"));
}

struct Speicher;
impl dvhub_optimizer::eos_push::PushDeps for Speicher {
    fn grid_storage_series(&self, cfg: &Value, prices: &[Value], now: f64) -> Option<Value> {
        use dvhub_core::ports::GridStorageSeries;
        use dvhub_grid::grid_storage::{GridStorageView, StandbyEstimator};
        let view = GridStorageView { estimator: Arc::new(Mutex::new(StandbyEstimator::new())) };
        view.grid_storage_series(cfg, prices, now)
    }
    fn import_price_ct(&self, ts: &Value, ct: &Value, pricing: &Value, tz: &str) -> Option<f64> {
        let row = json!({"ts":ts,"ct_kwh":ct});
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(
            &dvhub_prices::price_store::ProviderStore::default(),
            Some(&row),
            pricing,
            tz,
        )
    }
}

#[tokio::test]
async fn erststart_speicher_ohne_pv_mit_dynamischen_preisen() {
    use dvhub_optimizer::eos_push::{BridgeMem, PushInput, push_once};
    use dvhub_optimizer::genetic_engine::GeneticEngine;
    let r = Rig::new();
    r.load(rows(96)).await;
    let prices: Vec<_> = r.get("/api/integration/eos").await["prices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| json!({"start":dvhub_optimizer::jsdate::iso(s["ts"].as_i64().unwrap()),"ctKwh":s["ct_kwh"]}))
        .collect();
    let inp = PushInput {
        now_ms: NOW as f64,
        forecast_service: true,
        forecast: Ok(json!({"price":{"slots":prices}})),
        stored_rows: Some(Ok(vec![])),
        outlook_current: None,
    };
    for grid in [false, true] {
        let cfg = json!({"timeZone":"Europe/Berlin","userEnergyPricing":{"mode":"dynamic"},
            "optimizer":{"gridStorageOnly":grid,"gridStorageStandbyW":70,"eosOptimizationIntervalSec":900,
            "timezone":"Europe/Berlin","tariff":{"feedInMode":"fixed","feedInCtKwh":7}}});
        let mut state = json!({"optimizer":{"eos":{"flavor":"upstream-genetic","supported":true}}});
        let engine = GeneticEngine::new(NOW);
        for (k, v) in [
            ("devices/max_batteries", json!(1)),
            ("devices/max_inverters", json!(1)),
            ("devices/batteries", json!({"bat":{"device_id":"bat","capacity_wh":10000,"max_charge_power_w":5000,"min_soc_percentage":5}})),
            ("devices/inverters", json!({"inv":{"device_id":"inv","max_power_w":10000,"battery_id":"bat"}})),
            ("optimization/genetic/interval_sec", json!(900)),
            ("optimization/genetic/horizon_hours", json!(4)),
            ("optimization/genetic/individuals", json!(10)),
            ("optimization/genetic/generations", json!(10)),
            ("optimization/genetic/seed", json!(7)),
            ("general/timezone_override", json!("Europe/Berlin")),
            ("prediction/hours", json!(8)),
            ("pvforecast/provider", json!("PVForecastImport")),
            ("load/provider", json!("LoadImport")),
            ("elecprice/provider", json!("ElecPriceImport")),
            ("feedintariff/provider", json!("FeedInTariffImport")),
        ] {
            assert_eq!(engine.handle("PUT", &format!("/v1/config/{k}"), Some(v), NOW).status, 200, "{k}");
        }
        let mut sent = json!({});
        let mut eos = |method: &str, path: &str, body: Option<Value>| {
            if let Some(key) = path.strip_prefix("/v1/prediction/import/") {
                sent[key.split('?').next().unwrap()] = body.clone().unwrap();
            }
            let res = engine.handle(method, path, body, NOW);
            (res.status, res.body.unwrap_or_default().to_string())
        };
        let res = push_once(&mut BridgeMem::new(NOW as f64), &cfg, &mut state, &inp, &Speicher, &mut eos, &mut vec![]);
        if !grid {
            assert!(res["errors"]["PVForecastImport"].is_string(), "{res}");
            assert!(sent["PVForecastImport"].is_null());
            continue;
        }
        assert_eq!(res["ok"], true, "{res}");
        for (k, col, expected) in [("PVForecastImport", "pvforecast_ac_power", 0.0), ("LoadImport", "loadforecast_power_w", 70.0)] {
            let data = sent[k]["data"].as_object().unwrap();
            assert!(data.len() >= 16 && data.values().all(|v| v[col].as_f64() == Some(expected)), "{k}");
        }
        let prices = sent["ElecPriceImport"]["data"].as_object().unwrap();
        let mut values = prices.values().map(|v| v["elecprice_marketprice_wh"].as_f64().unwrap());
        assert!(values.clone().any(|v| v < 0.) && values.any(|v| v > 0.));
        let opt = engine.handle("POST", "/v1/optimize", Some(json!({"soc":{"bat":50}})), NOW);
        assert_eq!(opt.status, 200, "{:?}", opt.body);
        let plan = engine.handle("GET", "/v1/energy-management/plan", None, NOW).body.unwrap();
        assert!(plan["instructions"].as_array().unwrap().iter().any(|r| r["resource_id"] == "bat"));
    }
}

/// Ohne PV- und Lastprognose vom Marktpreis bis zu den veröffentlichten Regeln.
mod ohmrakel {
    use super::*;
    use dvhub_core::Service;
    use dvhub_core::ports::{ForecastKind, ForecastSlot, ForecastSource, LicenseStatus, LicenseView};
    use dvhub_grid::grid_storage::{GridStorageView, StandbyEstimator};
    use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};

    struct Pro;
    impl LicenseView for Pro {
        fn status(&self) -> LicenseStatus {
            LicenseStatus { pro: true, ..Default::default() }
        }
    }

    struct NurPreise(Vec<Value>);
    #[async_trait::async_trait]
    impl ForecastSource for NurPreise {
        fn slots(&self, _: ForecastKind, _: i64, _: i64) -> Vec<ForecastSlot> {
            Vec::new()
        }
        async fn forecast_response(&self) -> Option<Value> {
            Some(json!({"price":{"slots":self.0}}))
        }
        fn version(&self) -> u64 {
            1
        }
    }

    async fn plan(pricing: Value, market: Vec<Value>, freigabe: bool, reserve: Option<i64>) -> (Vec<Value>, Vec<Value>) {
        let mut r = Rig::with_pricing(pricing);
        let mut cfg = (*r.ctx.config.current()).clone();
        let c = &mut cfg.effective_config;
        c["timeZone"] = json!("Europe/Berlin");
        c["manufacturer"] = json!("victron");
        c["optimizer"] = json!({
            "enabled":true,"primarySource":"eos","eosProxy":{"enabled":true},"timezone":"Europe/Berlin",
            "batteryCapacityWh":10000,"maxChargeW":5000,"maxDischargeW":5000,"inverterMaxPowerW":10000,
            "hardFloorSocPct":10,"maxSocPct":100,"roundTripEfficiency":0.9,
            "gridStorageOnly":true,"gridStorageStandbyW":70,"allowGridCharge":freigabe,
            "eosOptimizationIntervalSec":900,"tariff":{"feedInMode":"fixed","feedInCtKwh":0}
        });
        if let Some(pct) = reserve {
            c["optimizer"]["eosReserveSocPct"] = json!(pct);
            c["optimizer"]["eosReserveWindows"] = json!([{"start":"19:00", "end":"22:00"}]);
        }
        r.ctx.config.publish(cfg);
        r.load(market).await;
        let prices: Vec<_> = r.get("/api/integration/eos").await["prices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| json!({"start":dvhub_optimizer::jsdate::iso(s["ts"].as_i64().unwrap()),"ctKwh":s["ct_kwh"]}))
            .collect();
        assert_eq!(prices.len(), 96);
        r.ctx.license = Arc::new(Pro);
        r.ctx.ports.forecast.install(Arc::new(NurPreise(prices)));
        r.ctx.ports.grid_storage.install(Arc::new(GridStorageView { estimator: Arc::new(Mutex::new(StandbyEstimator::new())) }));
        r.ctx.state.writer(Slice::Victron).unwrap().set(json!({"soc":50}));
        let mut inbox = r.ctx.bus.register("scheduler", 8).unwrap();
        let rules = Arc::new(Mutex::new(None));
        let written = rules.clone();
        let receiver = tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                assert_eq!(env.cmd.name, "plan_rules_replace");
                let list = env.cmd.payload["body"]["rules"].as_array().unwrap().clone();
                let n = list.len();
                *written.lock().unwrap() = Some(list);
                if let Some(tx) = env.reply {
                    let _ = tx.send(Ok(json!({"body":{"ok":true,"count":n}})));
                }
            }
        });
        let svc = Arc::new(OptimizerService::new());
        svc.timer_loop.store(false, Ordering::SeqCst);
        let handle = Arc::new(OptimizerHandle(svc.clone()));
        handle.clone().start(r.ctx.clone()).await.unwrap();
        let eos = svc.eos_service().unwrap();
        assert!(!eos.genetic_active());
        assert!(eos.boot_attempt(1).await, "{}", eos.optimizer_state()["lastEosPush"]);
        let result = eos.trigger.kick("no_plan", &*eos).await;
        assert_eq!(result["ok"], true, "{result}");
        eos.on_new_eos_plan().await;
        let opt = eos.optimizer_state();
        assert_eq!(opt["eos"]["flavor"], "ohmrakel42");
        assert_eq!(opt["source"], "eos", "push={} run={} ohm={}", opt["lastEosPush"], opt["eosRun"], opt["eosOhm"]);
        assert!(opt["eosOhm"]["approved"].is_object());
        let health = eos.genetic.handle("GET", "/v1/health", None, NOW).body.unwrap();
        assert!(health["energy-management"]["last_run_datetime"].is_null());
        let solution = r.ctx.ports.eos_solution.get().latest_solution().await.unwrap();
        let slots = solution["rows"].as_array().unwrap();
        assert_eq!(opt["gridStorage"]["standbyW"].as_f64(), Some(70.0));
        assert_eq!(opt["gridStorage"]["samples"], 0);
        handle.stop().await;
        receiver.abort();
        let published = rules.lock().unwrap().take().expect("Regelübergabe an Scheduler");
        (slots.clone(), published)
    }

    async fn erststart(ab: i64, freigabe: bool) {
        let mut market = rows(96);
        for (i, p) in market.iter_mut().enumerate() {
            p["price"] = if (ab..ab + 4).contains(&(i as i64)) { json!(-100) } else { json!(300) };
        }
        let pricing = json!({"mode":"dynamic","costs":{"batteryBaseCtKwh":0}});
        let (slots, published) = plan(pricing, market, freigabe, None).await;
        let mut planned = Vec::new();
        let mut cheap_slots = 0;
        for row in slots {
            let ts = dvhub_optimizer::jsdate::date_parse(row["ts_utc"].as_str().unwrap()).unwrap();
            let i = (ts - START) / Q;
            let cheap = (ab..ab + 4).contains(&i);
            assert_eq!(row["pvWh"].as_f64(), Some(0.0));
            assert_eq!(row["loadWh"].as_f64(), Some(17.5));
            assert_eq!(row["priceCtKwh"].as_f64(), Some(if cheap { -10.0 } else { 30.0 }));
            if cheap {
                cheap_slots += 1;
                assert_eq!(row["gridFeedinWh"].as_f64(), Some(0.0));
            }
            if row["gridCharge"] == true {
                planned.push(i);
            }
        }
        assert_eq!(cheap_slots, 4, "Das Preisfenster muss vollständig im Plan enthalten sein");
        let expected: Vec<_> = if freigabe { (ab..ab + 4).collect() } else { vec![] };
        assert_eq!(planned, expected);
        let mut charge = Vec::new();
        for v in published.iter().filter(|v| v["target"] == "gridSetpointW") {
            let i = (v["slotTs"].as_i64().unwrap() - START) / Q;
            let w = v["value"].as_f64().unwrap();
            if w > 0.0 && v["closedLoopHold"] != true {
                // 5 kW Ladeleistung plus 70 W Ruhebedarf am Netzanschluss.
                assert_eq!(w, 5070.0);
                charge.push(i);
            }
            if (ab..ab + 4).contains(&i) {
                assert!(w >= 0.0, "Einspeisung bei Negativpreis: {v}");
            }
        }
        assert_eq!(charge, expected);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn netzspeicher_ohne_pv_folgt_dem_preisfenster() {
        // Je vier Viertelstunden ab 15 bzw. 18 Uhr Ortszeit.
        erststart(15 * 4, true).await;
        erststart(18 * 4, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn netzspeicher_ohne_freigabe_laesst_negativpreisfenster_aus() {
        erststart(15 * 4, false).await;
    }

    /// Bei positivem Preis reicht der Startstand für die Last. Erst die weiche Reserve veranlasst die Ladung.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reserve_folgt_zeitband_und_boersenpreis() {
        for (fixed, hour) in [(true, 15), (false, 15), (false, 18)] {
            let pricing = if fixed {
                json!({"mode":"fixed", "fixedGrossImportCtKwh":30, "costs":{"batteryBaseCtKwh":0},
                    "timeBands":[{"id":"test","label":"Nachmittag","start":"15:00","end":"16:00","priceCtKwh":10}]})
            } else {
                json!({"mode":"dynamic","costs":{"batteryBaseCtKwh":0}})
            };
            let cheap = hour * 4..hour * 4 + 4;
            let mut market = rows(96);
            for (i, p) in market.iter_mut().enumerate() {
                // Im festen Tarif ist der Börsenpreis absichtlich gegenläufig.
                p["price"] = if cheap.contains(&(i as i64)) != fixed { json!(100) } else { json!(300) };
            }
            for (reserve, permit) in [(None, true), (Some(75), true), (Some(75), false)] {
                let (slots, rules) = plan(pricing.clone(), market.clone(), permit, reserve).await;
                let should_charge = reserve.is_some() && permit;
                let mut charges = vec![];
                let mut low = 100.0_f64;
                let mut covered = 0;
                for row in slots {
                    let ts = dvhub_optimizer::jsdate::date_parse(row["ts_utc"].as_str().unwrap()).unwrap();
                    let i = (ts - START) / Q;
                    assert_eq!(row["priceCtKwh"].as_f64(), Some(if cheap.contains(&i) { 10.0 } else { 30.0 }));
                    if row["gridCharge"] == true {
                        charges.push(i);
                    }
                    if (76..88).contains(&i) {
                        covered += 1;
                        low = low.min(row["socPct"].as_f64().unwrap());
                    }
                }
                assert_eq!(covered, 12, "Das Reservefenster muss vollständig im Plan stehen");
                assert_eq!(!charges.is_empty(), should_charge, "{fixed}/{hour}/{reserve:?}/{permit} {charges:?}");
                assert!(charges.iter().all(|i| cheap.contains(i)), "{charges:?}");
                assert_eq!(low >= 74.0, should_charge, "{fixed}/{hour}/{reserve:?}/{permit} SoC {low}");
                let loads: Vec<_> = rules
                    .iter()
                    .filter(|v| v["target"] == "gridSetpointW" && v["value"].as_f64().unwrap() > 70.0)
                    .map(|v| (v["slotTs"].as_i64().unwrap() - START) / Q)
                    .collect();
                assert_eq!(loads, charges);
            }
        }
    }
}

#[tokio::test]
async fn neustart_nach_einem_ganzen_fehlenden_tag_schaetzt_nicht() {
    // Zeitumstellung: 28.03.2026 23:45 bis 30.03. 00:15 (Berlin) sind nur 23,5 h, der 29.03. fehlt ganz.
    let r = Rig::new();
    let last = dvhub_prices::js::date_parse("2026-03-28T22:45:00Z").unwrap();
    let first = dvhub_prices::js::date_parse("2026-03-29T22:15:00Z").unwrap();
    r.clock.set(last);
    let e = EnergyCosts::new(&r.ctx);
    e.update((last - Q) as f64, 3600.0);
    e.update(last as f64, 3600.0);
    e.persist();
    drop(e);
    r.clock.set(first + 1);
    let e = EnergyCosts::new(&r.ctx);
    e.update(first as f64, 3600.0);
    assert_eq!(e.summary()["importWh"], 0.0, "{}", e.summary());
    assert!(e.summary().get("estimatedSlots").is_none(), "{}", e.summary());
    assert_eq!(e.summary()["missingSeconds"], 900.0, "00:00 bis 00:15 offen: {}", e.summary());
}

#[tokio::test]
async fn neustart_nach_langem_ausfall_meldet_die_zeit_seit_mitternacht() {
    // Letzter Messwert vor zwei Tagen: nichts wird geschätzt, aber heute seit Mitternacht fehlt die Messung, egal wann
    // der Dienst wieder startet.
    for restart_after in [Q, 3 * Q] {
        let r = Rig::new();
        let midnight = START + 96 * Q;
        let last = midnight - 30 * 4 * Q;
        r.clock.set(last);
        let e = EnergyCosts::new(&r.ctx);
        e.update((last - Q) as f64, 3600.0);
        e.update(last as f64, 3600.0);
        e.persist();
        drop(e);
        r.clock.set(midnight + restart_after);
        let e = EnergyCosts::new(&r.ctx);
        e.update((midnight + 4 * Q) as f64, 3600.0);
        assert_eq!(e.summary()["importWh"], 0.0, "{}", e.summary());
        assert_eq!(e.summary()["missingSeconds"], 3600.0, "{}", e.summary());
    }
}
