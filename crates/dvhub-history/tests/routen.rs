//! Routen `dvhub-history` ohne Datenbank: Pro-Sperre je Ansicht, 503 ohne Ablage, `/api/costs` (Node
//! `test/pricing-periods-live.test.js`), `/api/eeg/extension` (Node `test/eeg-extension.test.js`), Importstand.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::ports::{LicenseStatus, LicenseView, PeakStore, PortResult, TelemetryQuery};
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_history::routes::{HistoryPackage, Query, routes_of};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::runtime::{PricesRuntime, install_ports};
use serde_json::{Value, json};
use std::sync::Arc;

fn ctx_at(cfg: Value, iso: &str) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p12-routen-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    let ms = dvhub_history::pg::parse_iso_ms(iso).unwrap();
    Ctx::for_tests(c, Arc::new(FakeClock::new(ms)), Paths::for_tests(dir))
}

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..Default::default() }
    }
}

async fn get(pkg: &Arc<HistoryPackage>, uri: &str) -> (u16, Value) {
    let path = uri.split('?').next().unwrap();
    let defs = routes_of(pkg);
    let def = defs.iter().find(|d| d.meta.path.as_str() == path).expect("Route");
    let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
    let r = def.handler.call(req, pkg.ctx.clone()).await;
    let status = r.status().as_u16();
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[test]
fn query_wie_url_search_params() {
    let q = Query::parse(Some("view=month&date=2026-11-01&view=year&x=a+b%20c&leer="));
    assert_eq!(q.get("view"), Some("month"), "get liefert den ersten Wert");
    assert_eq!(q.get("x"), Some("a b c"));
    assert_eq!(q.get("leer"), Some(""));
    assert_eq!(q.get("fehlt"), None);
    let m = q.pick(&["view", "fehlt"]);
    assert_eq!(m["fehlt"], Value::Null);
}

#[tokio::test]
async fn pro_sperre_je_ansicht_und_503_ohne_ablage() {
    let ctx = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    let pkg = HistoryPackage::new(&ctx);
    // Woche/Monat/Jahr/Alle nur mit Pro – vor dem 503 (Node: Gate VOR dem Null-Check).
    for v in ["week", "month", "year", "all"] {
        let (s, b) = get(&pkg, &format!("/api/history/summary?view={v}&date=2026-11-01")).await;
        assert_eq!((s, b), (403, json!({ "error": "pro_required", "feature": "history-multiperiod" })), "{v}");
        let (s, _) = get(&pkg, &format!("/api/history/export?view={v}&date=2026-11-01")).await;
        assert_eq!(s, 403, "export {v}");
    }
    // Tag ist frei → ohne Datenbank 503.
    let (s, b) = get(&pkg, "/api/history/summary?view=day&date=2026-11-01").await;
    assert_eq!((s, b), (503, json!({ "ok": false, "error": "internal telemetry store disabled" })));
    let (s, _) = get(&pkg, "/api/history/summary").await;
    assert_eq!(s, 503, "ohne view: frei (Node prüft String(null))");
    // Streuung rechnet ohne view den Monat → immer Pro.
    let (s, _) = get(&pkg, "/api/history/tariff-scatter").await;
    assert_eq!(s, 403);
    let (s, _) = get(&pkg, "/api/history/mispel?year=2026").await;
    assert_eq!(s, 503);
    // Mit Pro: 503 statt 403.
    let mut ctx2 = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    ctx2.license = Arc::new(Pro);
    let pkg2 = HistoryPackage::new(&ctx2);
    let (s, _) = get(&pkg2, "/api/history/summary?view=year&date=2026-01-01").await;
    assert_eq!(s, 503);
    let (s, _) = get(&pkg2, "/api/history/tariff-scatter").await;
    assert_eq!(s, 503);
}

#[tokio::test]
async fn importstand_ohne_ablage() {
    let ctx = ctx_at(json!({ "telemetry": { "enabled": true } }), "2026-11-15T10:00:00Z");
    let pkg = HistoryPackage::new(&ctx);
    let (s, b) = get(&pkg, "/api/history/import/status").await;
    assert_eq!((s, b), (200, json!({ "ok": true, "telemetryEnabled": true, "historyImport": null })));
}

/// Grundtarif 30 ct, im November 40 ct (Node `test/pricing-periods-live.test.js`).
fn pricing() -> Value {
    json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30, "costs": { "pvCtKwh": 5 },
            "periods": [{ "id": "nov", "label": "November", "startDate": "2026-11-01", "endDate": "2026-11-30", "mode": "fixed",
                          "fixedGrossImportCtKwh": 40, "costs": { "pvCtKwh": 8 } }] })
}

fn costs_ctx(at: &str, day: &str, cfg_extra: Value) -> (Ctx, i64) {
    let mut cfg = json!({ "epex": { "timezone": "Europe/Berlin" }, "schedule": { "timezone": "Europe/Berlin" },
                          "gridPositiveMeans": "grid_import", "userEnergyPricing": pricing() });
    if let (Some(c), Some(e)) = (cfg.as_object_mut(), cfg_extra.as_object()) {
        c.extend(e.clone());
    }
    let ctx = ctx_at(cfg, at);
    let t0 = dvhub_history::pg::parse_iso_ms(at).unwrap();
    std::fs::write(
        ctx.paths.data_dir.join("energy_state.json"),
        json!({ "day": day, "importWh": 0, "exportWh": 0, "costEur": 0, "revenueEur": 0, "lastTs": t0 }).to_string(),
    )
    .unwrap();
    // Börsenpreis 10 ct (Node-Test `epexNowNext: () => ({current: {ct_kwh: 10}})`); `dvhub-prices` baut danach seine Laufzeit.
    ctx.state.writer(Slice::Epex).unwrap().set(json!({ "ok": true, "data": [{ "ts": t0 - 900_000, "ct_kwh": 10 }] }));
    let no_net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("kein Netz: {}", r.url)))));
    let prt = Arc::new(PricesRuntime::new(&ctx, no_net, None));
    install_ports(&ctx, &prt);
    std::mem::forget(prt); // die Ports halten nur eine schwache Referenz
    (ctx, t0)
}

fn fixed6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

#[tokio::test]
async fn laufende_kosten_beachten_preis_zeitraum() {
    let (ctx, t0) = costs_ctx("2026-11-02T10:00:00Z", "2026-11-02", json!({}));
    let pkg = HistoryPackage::new(&ctx);
    pkg.costs.update(t0 as f64, 0.0); // seit S13 setzt der erste Wert nach dem Start nur den Zeitstempel
    pkg.costs.update((t0 + 3_600_000) as f64, 1000.0); // 1000 W Bezug über 1 h
    let e = pkg.costs.energy();
    assert_eq!(fixed6(e.import_wh), 1000.0);
    assert_eq!(fixed6(e.cost_eur), 0.4, "November 40 ct, nicht 30 ct");

    let (ctx, t0) = costs_ctx("2026-10-31T10:00:00Z", "2026-10-31", json!({}));
    let pkg = HistoryPackage::new(&ctx);
    pkg.costs.update(t0 as f64, 0.0);
    pkg.costs.update((t0 + 3_600_000) as f64, 1000.0);
    assert_eq!(fixed6(pkg.costs.energy().cost_eur), 0.3, "außerhalb des Zeitraums der Grundtarif");
}

#[tokio::test]
async fn laufende_kosten_einspeisung_tageswechsel_und_route() {
    // gridPositiveMeans feed_in: +2000 W = Einspeisung, Erlös zum Börsenpreis 10 ct.
    let (ctx, t0) = costs_ctx("2026-11-02T10:00:00Z", "2026-11-02", json!({ "gridPositiveMeans": "feed_in" }));
    let pkg = HistoryPackage::new(&ctx);
    pkg.costs.update(t0 as f64, 0.0);
    pkg.costs.update((t0 + 1_800_000) as f64, 2000.0);
    let e = pkg.costs.energy();
    assert_eq!(fixed6(e.export_wh), 1000.0);
    assert_eq!(fixed6(e.revenue_eur), 0.1);
    assert_eq!(e.import_wh, 0.0);
    let (s, b) = get(&pkg, "/api/costs").await;
    assert_eq!(s, 200);
    assert_eq!(b["exportKwh"], json!(1));
    assert_eq!(b["netEur"], json!(0.1));
    assert_eq!(b["priceNowCtKwh"], json!(10));
    assert_eq!(b["day"], json!("2026-11-02"));
    assert_eq!(ctx.state.get(Slice::Costs)["exportKwh"], json!(1), "Scheibe costs folgt");
    // Neuer Tag (Berlin): Zähler zurück, Ereignis energy_day_end, Ablage geschrieben. Die 13 Stunden ohne Messwert
    // sind geschätzt (Christin 17.12.2026): Der neue Tag trägt nur seine halbe Stunde seit Mitternacht.
    let next = dvhub_history::pg::parse_iso_ms("2026-11-02T23:30:00Z").unwrap();
    pkg.costs.update(next as f64, 2000.0);
    let e = pkg.costs.energy();
    assert_eq!((e.day.as_deref(), fixed6(e.export_wh), e.last_ts), (Some("2026-11-03"), 1000.0, next as f64));
    assert_eq!(e.estimated_quarters.len(), 2);
    let ended = ctx.events.recent(10).into_iter().find(|l| l.event == "energy_day_end").expect("Tagesabschluss");
    assert_eq!((&ended.details["exportKwh"], &ended.details["estimatedSlots"]), (&json!(26), &json!(50)));
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(ctx.paths.data_dir.join("energy_state.json")).unwrap()).unwrap();
    assert_eq!(disk["day"], json!("2026-11-03"));
}

#[tokio::test]
async fn laufende_kosten_aus_altem_tag_starten_leer() {
    let (ctx, _) = costs_ctx("2026-11-02T10:00:00Z", "2026-11-01", json!({}));
    let pkg = HistoryPackage::new(&ctx);
    assert_eq!(pkg.costs.energy().day, None, "Ablage von gestern wird nicht übernommen");
}

struct Prices(Vec<Value>);

#[async_trait]
impl TelemetryQuery for Prices {
    async fn query_series(&self, keys: &[String], _s: &str, _e: &str, max: Option<i64>, _b: Option<i64>) -> PortResult<Vec<Value>> {
        assert_eq!(keys, ["price_ct_kwh", "spot_price_ct_kwh"]);
        assert_eq!(max, Some(3600));
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn eeg_verlaengerung_wie_node() {
    let rows = vec![
        json!({ "key": "price_ct_kwh", "ts": "2026-06-01T11:00:00Z", "value": 4 }),
        json!({ "key": "price_ct_kwh", "ts": "2026-06-01T12:00:00Z", "value": -1 }),
        json!({ "key": "price_ct_kwh", "ts": "2026-06-01T12:15:00Z", "value": -2 }),
        json!({ "key": "price_ct_kwh", "ts": "2026-06-01T12:30:00Z", "value": -0.5 }),
        json!({ "key": "spot_price_ct_kwh", "ts": "2026-06-01T13:00:00Z", "value": -9 }),
    ];
    let ctx =
        ctx_at(json!({ "userEnergyPricing": { "pvPlants": [{ "kwp": 30, "commissionedAt": "2025-06-01" }] } }), "2026-11-15T10:00:00Z");
    ctx.ports.telemetry_query.install(Arc::new(Prices(rows)));
    let pkg = HistoryPackage::new(&ctx);
    let (s, b) = get(&pkg, "/api/eeg/extension").await;
    assert_eq!(s, 200);
    assert_eq!(b["applicable"], json!(true));
    assert_eq!(b["rule"], json!("15min"));
    assert_eq!(b["negQuarterSlots"], json!(3), "spot_* nur, wenn price_ct_kwh leer ist");
    assert_eq!(b["vollastViertelstunden"], json!(2));
    assert_eq!(b["extension"]["legalMonths"], json!(1));
    assert!((b["extension"]["accruedMonths"].as_f64().unwrap() - 2.0 / 87.0).abs() < 0.01);
    assert_eq!(b["coverage"], json!({ "firstPriceTs": "2026-06-01T11:00:00Z", "lastPriceTs": "2026-06-01T12:30:00Z", "priceRows": 4 }));
    assert!(b.get("cached").is_none());
    let (_, b2) = get(&pkg, "/api/eeg/extension").await;
    assert_eq!(b2["cached"], json!(true), "zweiter Aufruf aus dem 15-min-Speicher");

    // ohne Inbetriebnahme
    let ctx = ctx_at(json!({ "userEnergyPricing": { "pvPlants": [] } }), "2026-11-15T10:00:00Z");
    ctx.ports.telemetry_query.install(Arc::new(Prices(Vec::new())));
    let (s, b) = get(&HistoryPackage::new(&ctx), "/api/eeg/extension").await;
    assert_eq!(s, 200);
    assert_eq!(b["applicable"], json!(false));
    assert!(b["reason"].as_str().unwrap().contains("Inbetriebnahmedatum"));
    assert_eq!(b["commissionedAt"], Value::Null);

    // Anlage 2024 mit 30 kWp: keine Kürzung (Node-Test: nur `rule !== '15min'`), Grund = Beschreibung der Regel.
    let ctx =
        ctx_at(json!({ "userEnergyPricing": { "pvPlants": [{ "kwp": 30, "commissionedAt": "2024-01-01" }] } }), "2026-11-15T10:00:00Z");
    ctx.ports.telemetry_query.install(Arc::new(Prices(Vec::new())));
    let (s, b) = get(&HistoryPackage::new(&ctx), "/api/eeg/extension").await;
    assert_eq!(s, 200);
    assert_eq!(b["applicable"], json!(false));
    assert_eq!(b["rule"], json!("none"));
    assert_eq!(b["reason"], json!("Keine Kürzung: Anlage vor 2016 in Betrieb genommen oder unter Schwellenwert"));
    assert_eq!(b["commissionedAt"], json!("2024-01-01"));
    // Bestandsanlage unter Stunden-Regeln (500 kWp, 2024 → abgestuft)
    let ctx =
        ctx_at(json!({ "userEnergyPricing": { "pvPlants": [{ "kwp": 500, "commissionedAt": "2024-01-01" }] } }), "2026-11-15T10:00:00Z");
    ctx.ports.telemetry_query.install(Arc::new(Prices(Vec::new())));
    let (s, b) = get(&HistoryPackage::new(&ctx), "/api/eeg/extension").await;
    assert_eq!(s, 200);
    assert_eq!(b["rule"], json!("tiered"));
    assert_eq!(
        b["reason"],
        json!(
            "Bestandsanlage (§51 EEG 2023 (Übergangsstufen): 4h/3h abgestufte Kürzungsregel) — der Lebenszeit-Zähler unterstützt aktuell die 15-min-Regel (Inbetriebnahme ab 25.02.2025)."
        )
    );

    // ohne Ablage
    let ctx = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    let (s, b) = get(&HistoryPackage::new(&ctx), "/api/eeg/extension").await;
    assert_eq!((s, b), (503, json!({ "ok": false, "error": "telemetry store not available" })));
}

/// Node `test/peak-shaving-billing-report.test.js` über die Route.
struct Months(std::sync::Mutex<Vec<Value>>);

#[async_trait]
impl PeakStore for Months {
    async fn peak_billing_months(&self, q: Value) -> Result<Value, String> {
        self.0.lock().unwrap().push(q);
        Ok(json!([
            { "ym": "2025-01", "energyKwh": 75_000, "peakW": 50_000, "peakSlot": "2025-01-15T10:00:00.000Z", "uncappedPeakW": 60_000, "slots": 2976, "batterySlots": 2976 },
            { "ym": "2025-07", "energyKwh": 75_000, "peakW": 42_000, "peakSlot": null, "uncappedPeakW": 55_000, "slots": 2976, "batterySlots": 2976 }
        ]))
    }
}

fn peak_cfg(channel: &str) -> Value {
    json!({ "updateChannel": channel, "manufacturer": "victron", "schedule": { "timezone": "Europe/Berlin" },
            "peakShaving": { "enabled": true, "gridImportLimitW": 50000, "marginW": 300,
                             "tariff": { "model": "year", "lpLowEurPerKwYear": 19.17, "apLowCtPerKwh": 5.96, "lpHighEurPerKwYear": 82.02, "apHighCtPerKwh": 3.44 } } })
}

#[tokio::test]
async fn leistungsentgelt_wie_node() {
    let mut ctx = ctx_at(peak_cfg("dev"), "2026-06-01T00:00:00Z");
    ctx.license = Arc::new(Pro);
    let store = Arc::new(Months(std::sync::Mutex::new(Vec::new())));
    ctx.ports.peak_store.install(store.clone());
    let pkg = HistoryPackage::new(&ctx);
    let (s, b) = get(&pkg, "/api/history/peak-billing?view=year&date=2025-07-01").await;
    assert_eq!(s, 200);
    assert_eq!(
        store.0.lock().unwrap()[0],
        json!({ "start": "2024-12-31T23:00:00.000Z", "end": "2025-12-31T23:00:00.000Z", "timeZone": "Europe/Berlin" })
    );
    assert_eq!(b["billing"]["totalEur"], json!(9261));
    assert_eq!(b["billing"]["avoidedEur"], json!(820.2));
    assert_eq!(b["month"], Value::Null);
    let (_, b) = get(&pkg, "/api/history/peak-billing?view=month&date=2025-07-15").await;
    assert_eq!(b["ym"], json!("2025-07"));
    assert_eq!(b["month"]["peakW"], json!(42000));
    assert_eq!(b["month"]["energyChargeEur"], json!(2580));

    // Peak Shaving aus (stable): keine Abfrage
    let mut ctx = ctx_at(peak_cfg("stable"), "2026-06-01T00:00:00Z");
    ctx.license = Arc::new(Pro);
    let store = Arc::new(Months(std::sync::Mutex::new(Vec::new())));
    ctx.ports.peak_store.install(store.clone());
    let (s, b) = get(&HistoryPackage::new(&ctx), "/api/history/peak-billing?view=year&date=2025-07-01").await;
    assert_eq!((s, b), (200, json!({ "ok": true, "enabled": false })));
    assert!(store.0.lock().unwrap().is_empty());

    // ohne Datenbank 503, ohne Pro 403
    let mut ctx = ctx_at(peak_cfg("dev"), "2026-06-01T00:00:00Z");
    let (s, _) = get(&HistoryPackage::new(&ctx), "/api/history/peak-billing?view=year").await;
    assert_eq!(s, 403);
    ctx.license = Arc::new(Pro);
    let (s, _) = get(&HistoryPackage::new(&ctx), "/api/history/peak-billing?view=year").await;
    assert_eq!(s, 503);
}

async fn viz(pkg: &Arc<HistoryPackage>, uri: &str) -> (u16, Value) {
    let defs = routes_of(pkg);
    let def = defs.iter().find(|d| d.meta.path.as_str() == "/api/history/viz/").expect("Route viz");
    let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
    let r = def.handler.call(req, pkg.ctx.clone()).await;
    let status = r.status().as_u16();
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// `/api/history/viz/*` ohne Datenbank (Node: `db`/`telemetryStore` null – Abfragen fallen weg, Karten leer;
/// `queryBucketedSeries` auf null → 500; Wirkungsgrad 503), Pro je Ansicht, 404/400, Zwischenspeicher-Treffer.
#[tokio::test]
async fn viz_karten_ohne_datenbank_wie_node() {
    let ctx = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    let pkg = HistoryPackage::new(&ctx);
    let (s, b) = viz(&pkg, "/api/history/viz/sankey?view=week&date=2026-11-01").await;
    assert_eq!((s, b), (403, json!({ "error": "pro_required", "feature": "history-multiperiod" })));
    let (s, b) = viz(&pkg, "/api/history/viz/unbekannt?view=day&date=2026-11-01").await;
    assert_eq!((s, b), (404, json!({ "ok": false, "error": "unknown viz card: unbekannt" })));
    let (s, b) = viz(&pkg, "/api/history/viz/sankey?view=hour&date=2026-11-01").await;
    assert_eq!((s, b), (400, json!({ "ok": false, "error": "invalid view" })));
    let (s, b) = viz(&pkg, "/api/history/viz/sankey?view=day&date=2026-02-30").await;
    assert_eq!((s, b), (400, json!({ "ok": false, "error": "invalid date" })));
    let (s, b) = viz(&pkg, "/api/history/viz/heatmap?view=day&date=2026-11-01").await;
    assert_eq!((s, b["error"].clone()), (400, json!("view not supported (heatmap is week|month|year only)")));
    // Tag ist frei; ohne DB leer.
    let (s, b) = viz(&pkg, "/api/history/viz/sankey?view=day&date=2026-11-01").await;
    assert_eq!(s, 200);
    assert_eq!(b["flows"], json!([]));
    assert_eq!(b["totals"], json!({ "pvKwh": 0, "eigenverbrauchKwh": 0, "einspeisungKwh": 0 }));
    assert_eq!(b["cached"], json!(false));
    let keys: Vec<&String> = b.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["ok", "card", "view", "date", "generatedAt", "cached", "flows", "breakdown", "totals"]);
    // Zweiter Aufruf aus dem Speicher: `cached: true`, sonst gleich (Kamel-Schreibweise trifft dieselbe Karte).
    let (s2, b2) = viz(&pkg, "/api/history/viz/Sankey?view=day&date=2026-11-01").await;
    assert_eq!((s2, &b2["cached"]), (200, &json!(true)));
    assert_eq!(b2["generatedAt"], b["generatedAt"]);
    let (s, b) = viz(&pkg, "/api/history/viz/stack?view=day&date=2026-11-01").await;
    assert_eq!((s, b["buckets"].clone(), b["pvDirectKwh"][23].clone()), (200, json!(24), json!(0)));
    let (s, b) = viz(&pkg, "/api/history/viz/inverter-efficiency?view=day&date=2026-11-01").await;
    assert_eq!((s, b), (503, json!({ "ok": false, "error": "database unavailable" })));
    let (s, b) = viz(&pkg, "/api/history/viz/day-profile?view=day&date=2026-11-01").await;
    assert_eq!((s, b["pv"][5].clone()), (200, json!({ "h": 5, "w": 0 })));
    // Mit Pro: Woche frei; Ladestand über queryBucketedSeries → ohne Ablage 500 wie Node (TypeError).
    let mut ctx2 = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    ctx2.license = Arc::new(Pro);
    let pkg2 = HistoryPackage::new(&ctx2);
    let (s, b) = viz(&pkg2, "/api/history/viz/spaghetti?view=week&date=2026-11-01").await;
    assert_eq!((s, b["ok"].clone()), (500, json!(false)));
    let (s, b) = viz(&pkg2, "/api/history/viz/cycles?view=week&date=2026-11-01").await;
    assert_eq!((s, b["totals"]["cycles"].clone()), (200, json!(0)));
}

/// Import-Routen ohne Ablage: 503 wie Node (`!ctx.historyImportManager` bzw. `!historyApi.postPriceBackfill`), POST,
/// LanOrToken ohne LAN-Gruppe und ohne Pro (Schema).
#[tokio::test]
async fn import_routen_ohne_ablage_503() {
    let ctx = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    let pkg = HistoryPackage::new(&ctx);
    let defs = routes_of(&pkg);
    for path in ["/api/history/import", "/api/history/backfill/vrm", "/api/history/backfill/prices"] {
        let def = defs.iter().find(|d| d.meta.path.as_str() == path).expect("Route");
        assert_eq!(def.meta.method, http::Method::POST, "{path}");
        let req = http::Request::builder().method(http::Method::POST).uri(path).body(axum::body::Body::from("{}")).unwrap();
        let r = def.handler.call(req, pkg.ctx.clone()).await;
        assert_eq!(r.status().as_u16(), 503, "{path}");
        let b: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(b, json!({ "ok": false, "error": "internal telemetry store disabled" }));
    }
}

/// `GET /api/inverter-efficiency/curve` (Node `routes-api.js` 5966): ohne Datei `curve: null`; die gespeicherte Kurve gilt
/// sofort nach dem Start; `applied` nur mit `status: 'ok'` und eingeschalteter Automatik.
#[tokio::test]
async fn wechselrichter_kurve_route() {
    let ctx = ctx_at(json!({}), "2026-11-15T10:00:00Z");
    let pkg = HistoryPackage::new(&ctx);
    let (s, b) = get(&pkg, "/api/inverter-efficiency/curve").await;
    assert_eq!((s, b), (200, json!({ "ok": true, "auto": true, "applied": false, "curve": null })));

    for (cfg, status, applied) in [
        (json!({}), "ok", true),
        (json!({ "optimizer": { "inverterEfficiencyAuto": false } }), "ok", false),
        (json!({ "optimizer": { "inverterEfficiencyAuto": 0 } }), "ok", true),
        (json!({}), "insufficient_data", false),
    ] {
        let ctx = ctx_at(cfg.clone(), "2026-11-15T10:00:00Z");
        let curve = json!({ "status": status, "points": [[0.05, 0.9], [0.4, 0.95]], "curveHash": "abc" });
        std::fs::write(ctx.paths.state_file("inverter-curve.json"), curve.to_string()).unwrap();
        let pkg = HistoryPackage::new(&ctx);
        let (s, b) = get(&pkg, "/api/inverter-efficiency/curve").await;
        let auto = cfg.pointer("/optimizer/inverterEfficiencyAuto") != Some(&json!(false));
        assert_eq!((s, b), (200, json!({ "ok": true, "auto": auto, "applied": applied, "curve": curve })), "{cfg} {status}");
    }
}

/// `dvhub-history` (Doku-Nr. 5): Abregel-Schätzung im Vergleichslauf – mit Haken (`dvhub-actuators` `curtailment_compute`) gültigem
/// Ergebnis (`ok`, `curtailedKwh`, gerechnete Slots) → `curtailmentSource: "calibrated"` und `curtailedPvKwh`
/// aus dem Dienst; Dienst ablehnend (`ok: false`) oder ohne Haken → Rückfall `"pvgis"` (Node
/// `history-runtime.js:1186-1219`, Anschluss `server.js:2860`). Ohne Datenbank: `NoDb` hebt nur das Laufzeit-Gate
/// (`HistoryPackage::new_with`), der leere Speicher beantwortet die Abfragen.
struct LeererSpeicher(bool);

#[async_trait]
impl dvhub_history::store::HistoryStore for LeererSpeicher {
    async fn list_materialized_energy_slots(&self, _start: &str, _end: &str) -> dvhub_history::pg::DbResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn list_price_slots(&self, _start: &str, _end: &str) -> dvhub_history::pg::DbResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn history_section_fingerprints(
        &self,
        boundaries: &[String],
    ) -> dvhub_history::pg::DbResult<Vec<dvhub_history::store::SectionFp>> {
        // Mit `.0`: je Grenze ein Prüfwert (leerer Monat), wie ihn die Ablage der Jahresansicht liefert.
        Ok(if self.0 {
            boundaries.iter().map(|b| dvhub_history::store::SectionFp { slot_rows: 0.0, fp: format!("fp-{b}") }).collect()
        } else {
            Vec::new()
        })
    }
    async fn get_history_cache_entries(
        &self,
        _prefix: &str,
    ) -> dvhub_history::pg::DbResult<std::collections::HashMap<String, dvhub_history::store::CacheEntry>> {
        Ok(std::collections::HashMap::new())
    }
    async fn put_history_cache_entry(&self, _key: &str, _fingerprint: &str, _payload: &[u8]) -> dvhub_history::pg::DbResult<()> {
        Ok(())
    }
    async fn get_series_boundary_values(
        &self,
        _series_key: &str,
        _start: &str,
        _end: &str,
    ) -> dvhub_history::pg::DbResult<(Option<f64>, Option<f64>)> {
        Ok((None, None))
    }
}

/// Paket mit Schätz-Haken: leere Ablage, 9000 kWh/Jahr PV-Potenzial (PVGIS-Erwartung 06/2026 =
/// 9000·14,5 % / 30 = 43,5 kWh als Rückfall-Lücke bei PV 0).
fn histpaket(hook: Option<dvhub_history::history_runtime::CurtailmentEstimateFn>) -> Arc<HistoryPackage> {
    histpaket_fp(hook, false)
}

fn histpaket_fp(hook: Option<dvhub_history::history_runtime::CurtailmentEstimateFn>, fps: bool) -> Arc<HistoryPackage> {
    let mut ctx = ctx_at(json!({}), "2026-06-15T10:00:00Z");
    ctx.db = Some(Arc::new(dvhub_core::ports::NoDb));
    ctx.license = Arc::new(Pro);
    HistoryPackage::new_with(&ctx, move |d| {
        d.store = Arc::new(LeererSpeicher(fps));
        d.pricing = Arc::new(|| json!({ "pvPotentialKwhAnnual": 9000 }));
        d.curtailment_estimate = hook;
        d.current_date = Arc::new(|| "2026-06-15".to_string());
    })
}

#[tokio::test]
async fn abgelgelte_energie_dienst_oder_pvgis_rueckfall() {
    // Dienst mit gültigem Ergebnis → kalibrierte Schätzung statt der PVGIS-Lücke.
    let seen: Arc<std::sync::Mutex<Vec<(String, String)>>> = Arc::default();
    let hook: dvhub_history::history_runtime::CurtailmentEstimateFn = {
        let (s, r) = (seen.clone(), json!({ "ok": true, "curtailedKwh": 12.5, "negSlots": 3, "computedSlots": 2, "fallbackSlots": 0 }));
        Arc::new(move |from: String, to: String, _s: Option<Value>| {
            let (s, r) = (s.clone(), r.clone());
            Box::pin(async move {
                s.lock().unwrap().push((from, to));
                Some(r)
            })
        })
    };
    let pkg = histpaket(Some(hook));
    let (s, b) = get(&pkg, "/api/history/summary?view=day&date=2026-06-15").await;
    assert_eq!(s, 200);
    let k = &b["kpis"];
    assert_eq!(k["expectedPvKwh"], json!(43.5));
    assert_eq!(k["curtailmentSource"], json!("calibrated"));
    assert_eq!(k["curtailedPvKwh"], json!(12.5), "Abgeregeltes aus dem Dienst, nicht die PVGIS-Lücke");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![("2026-06-14T22:00:00.000Z".to_string(), "2026-06-15T22:00:00.000Z".to_string())],
        "Fenster wie Node localDateTimeToUtcIso(range.startDate/endDateExclusive, 0, 0)"
    );

    // Dienst ablehnend (`ok: false`, z. B. fehlende Kalibrierung) → Rückfall `"pvgis"` bleibt.
    let abgelehnt: dvhub_history::history_runtime::CurtailmentEstimateFn = Arc::new(|_from: String, _to: String, _s: Option<Value>| {
        Box::pin(async { Some(json!({ "ok": false, "error": "missing_kwp_or_location" })) })
    });
    let pkg = histpaket(Some(abgelehnt));
    let (s, b) = get(&pkg, "/api/history/summary?view=day&date=2026-06-15").await;
    assert_eq!(s, 200);
    let k = &b["kpis"];
    assert_eq!(k["expectedPvKwh"], json!(43.5));
    assert_eq!(k["curtailmentSource"], json!("pvgis"));
    assert_eq!(k["curtailedPvKwh"], json!(43.5), "PVGIS-Lücke wie bisher (Soll − Ist)");

    // Ohne Dienst (Haken nicht gesetzt) unverändert PVGIS (Node: `getCurtailmentService = () => null`).
    let pkg = histpaket(None);
    let (s, b) = get(&pkg, "/api/history/summary?view=day&date=2026-06-15").await;
    assert_eq!(s, 200);
    let k = &b["kpis"];
    assert_eq!((k["curtailmentSource"].clone(), k["curtailedPvKwh"].clone()), (json!("pvgis"), json!(43.5)));

    // Node-treuer Negativfall (Bedingung Node `history-runtime.js:1211`):
    // `if (r && r.ok && (r.negSlots === 0 || r.computedSlots > 0 || r.fallbackSlots > 0))` →
    // Haken liefert `ok: true`, aber das Fenster hat Neg-Preis-Slots (`negSlots: 2`) und es wurde kein einziger
    // Slot gerechnet (`computedSlots: 0`, `fallbackSlots: 0`) → keine kalibrierte Schätzung möglich,
    // KPI muss `"pvgis"` bleiben und die PVGIS-Lücke (Soll − Ist) zeigen, nicht den Dienstwert 99.
    let hook_wert = json!({ "ok": true, "curtailedKwh": 99.0, "negSlots": 2, "computedSlots": 0, "fallbackSlots": 0 });
    let neg_alle: dvhub_history::history_runtime::CurtailmentEstimateFn = Arc::new(move |_from: String, _to: String, _s: Option<Value>| {
        let value = hook_wert.clone();
        Box::pin(async move { Some(value) })
    });
    let pkg = histpaket(Some(neg_alle));
    let (s, b) = get(&pkg, "/api/history/summary?view=day&date=2026-06-15").await;
    assert_eq!(s, 200);
    let k = &b["kpis"];
    assert_eq!(k["expectedPvKwh"], json!(43.5));
    assert_eq!(k["curtailmentSource"], json!("pvgis"), "negSlots > 0 mit computedSlots == fallbackSlots == 0 → nicht 'calibrated'");
    assert_eq!(k["curtailedPvKwh"], json!(43.5), "PVGIS-Lücke wie bisher (Soll − Ist), nicht der Dienstwert 99.0");
}

/// S13-7 (Node `history-runtime.js:1203–1208`, `curtailSections`): In der Jahresansicht bekommt der Abregel-Dienst die
/// abgeschlossenen Monate (`sections`) mit dem Prüfwert der Historie, damit er sie aus der Monatsablage nimmt, statt
/// das ganze Jahr zu rechnen. Tageswerte bekommen keine. Rot davor: der Haken bekam nur `from`/`to`.
#[tokio::test]
async fn jahresansicht_reicht_abgeschlossene_monate_an_den_abregel_dienst() {
    let seen: Arc<std::sync::Mutex<Vec<Option<Value>>>> = Arc::default();
    let hook: dvhub_history::history_runtime::CurtailmentEstimateFn = {
        let s = seen.clone();
        Arc::new(move |_from: String, _to: String, sections: Option<Value>| {
            let s = s.clone();
            Box::pin(async move {
                s.lock().unwrap().push(sections);
                Some(json!({ "ok": true, "curtailedKwh": 1.0, "negSlots": 0, "computedSlots": 0, "fallbackSlots": 0 }))
            })
        })
    };
    let pkg = histpaket_fp(Some(hook), true);
    let (s, _) = get(&pkg, "/api/history/summary?view=year&date=2026-06-15").await;
    assert_eq!(s, 200);
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let sections = calls[0].clone().expect("Abschnitte für die Jahresansicht");
    let list = sections.as_array().expect("Liste");
    assert_eq!(list.len(), 5, "Januar bis Mai sind abgeschlossen, Juni läuft: {sections}");
    assert_eq!(list[0]["startUtc"], json!("2025-12-31T23:00:00.000Z"));
    assert_eq!(list[0]["endUtc"], json!("2026-01-31T23:00:00.000Z"));
    assert_eq!(list[4]["endUtc"], json!("2026-05-31T22:00:00.000Z"));
    assert_eq!(list[4]["dataFp"], json!("fp-2026-04-30T22:00:00.000Z"), "Prüfwert des Mai allein, ohne Tarif und Vormonate");
    // Ein abgeschlossener Monat nennt denselben Abschnitt und teilt sich so die Ablage mit der Jahresansicht.
    seen.lock().unwrap().clear();
    let (s, _) = get(&pkg, "/api/history/summary?view=month&date=2026-05-10").await;
    assert_eq!(s, 200);
    assert_eq!(*seen.lock().unwrap(), vec![Some(json!([list[4]]))]);
    // Laufender Monat und Tag: keine Abschnitte.
    seen.lock().unwrap().clear();
    let (s, _) = get(&pkg, "/api/history/summary?view=month&date=2026-06-15").await;
    assert_eq!(s, 200);
    let (s, _) = get(&pkg, "/api/history/summary?view=day&date=2026-06-15").await;
    assert_eq!(s, 200);
    assert_eq!(*seen.lock().unwrap(), vec![None, None]);
}
