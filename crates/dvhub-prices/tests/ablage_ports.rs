//! Ablage und Marktwerte über die `dvhub`-Ports (`ctx.ports.price_store`, `market_value_store`, `market_values`):
//! In-Memory-Stub statt Postgres (die Postgres-Seite baut `dvhub-store`). Mit `ctx.db` gilt die Ablage als vorhanden (Node:
//! `telemetryStore` angelegt), ohne bleibt es bei `no_store` wie in Node.
#![allow(clippy::unwrap_used)] // Testfälle

use async_trait::async_trait;
use axum::body::to_bytes;
use dvhub_core::ports::{MarketValueStore, MarketValues, NoDb, PortError};
use dvhub_core::{Ctx, FakeClock, Paths, Severity};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::runtime::{BoundsFn, PricesRuntime, RuntimeMarketValues, historical_market_value_backfill_years, runtime};
use dvhub_prices::store::{MemStore, store_from_ctx};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const T0: &str = "2026-11-11T10:00:00Z";

fn ctx(cfg: Value, with_db: bool) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p14-port-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    let mut ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(date_parse(T0).unwrap())), Paths::for_tests(dir));
    if with_db {
        ctx.db = Some(Arc::new(NoDb));
    }
    ctx
}

async fn get(ctx: &Ctx, path: &str) -> (StatusCode, Value) {
    let defs = dvhub_prices::routes(ctx);
    let def = defs.iter().find(|d| d.meta.method == Method::GET && d.meta.path.as_str() == path).unwrap();
    let req = http::Request::builder().method(Method::GET).uri(path).body(axum::body::Body::empty()).unwrap();
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    (s, serde_json::from_slice(&to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap_or(Value::Null))
}

fn tibber() -> Value {
    json!({ "userEnergyPricing": { "mode": "provider", "provider": { "name": "tibber", "tibber": { "token": "t" } } } })
}

fn seeded_store() -> Arc<MemStore> {
    let s = Arc::new(MemStore::default());
    let t0 = date_parse(T0).unwrap();
    for i in 1..=8 {
        let ts = iso(t0 - i * 900_000);
        s.samples.lock().unwrap().push(json!({ "seriesKey": "tariff_import_ct_kwh", "scope": "tariff", "source": "tibber",
            "ts": ts, "resolutionSeconds": 900, "value": 30.0 + i as f64 }));
        s.price_slots.lock().unwrap().push(json!({ "ts": ts, "priceCtKwh": 10.0 + i as f64, "priceEurMwh": 100.0 + 10.0 * i as f64 }));
    }
    s
}

#[tokio::test]
async fn ablage_ueber_den_port_statt_no_store() {
    // ohne Datenbank: wie Node ohne telemetryStore
    let c = ctx(tibber(), false);
    assert!(store_from_ctx(&c).is_none());
    assert_eq!(get(&c, "/api/tariff-provider/stats").await.1["code"], "no_store");
    assert_eq!(get(&c, "/api/luox/settlement").await.1["code"], "no_store");

    // mit Datenbank: Betriebs-Laufzeit (runtime), der Stub kommt erst danach in den Port – gelesen wird je Zugriff
    let c = ctx(tibber(), true);
    let _rt = runtime(&c);
    c.ports.price_store.install(seeded_store());
    let (s, st) = get(&c, "/api/tariff-provider/stats").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!((st["ok"].clone(), st["provider"].clone(), st["providerSlots"].clone()), (json!(true), json!("tibber"), json!(8)), "{st}");
    let (s, se) = get(&c, "/api/luox/settlement").await;
    assert_eq!(s, StatusCode::OK);
    assert_ne!(se["code"], "no_store", "{se}");
    assert_eq!(se["ok"], true, "{se}");
}

/// Zählt mit, wie viele Tage ein Abruf höchstens umfasst. Mit `true` scheitert der zweite Abruf der Energiewerte.
struct Fenster(MemStore, std::sync::atomic::AtomicI64, bool, std::sync::atomic::AtomicI64);

#[async_trait]
impl dvhub_core::ports::PriceStore for Fenster {
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), PortError> {
        self.0.write_samples(rows).await
    }
    async fn list_series_samples(&self, k: &str, s: Option<&str>, a: Option<&str>, b: Option<&str>) -> Result<Vec<Value>, PortError> {
        let tage = (date_parse(b.unwrap()).unwrap() - date_parse(a.unwrap()).unwrap()) / 86_400_000;
        self.1.fetch_max(tage, std::sync::atomic::Ordering::SeqCst);
        self.0.list_series_samples(k, s, a, b).await
    }
    async fn list_price_slots(&self, a: &str, b: &str, n: i64) -> Result<Vec<Value>, PortError> {
        self.0.list_price_slots(a, b, n).await
    }
    async fn list_materialized_energy_slots(&self, a: &str, b: &str) -> Result<Vec<Value>, PortError> {
        if self.3.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 && self.2 {
            return Err(PortError::Unavailable("Datenbank antwortet nicht".into()));
        }
        self.0.list_materialized_energy_slots(a, b).await
    }
    async fn telemetry_bounds(&self) -> Result<Value, PortError> {
        self.0.telemetry_bounds().await
    }
}

/// Der Abgleich liest lange Zeiträume in Abschnitten, sonst reicht der Speicher kleiner Geräte nicht. Jeder Tag zählt genau einmal.
#[tokio::test]
async fn abgleich_ueber_ein_jahr_liest_in_abschnitten() {
    let mem = MemStore::default();
    let t0 = date_parse("2026-11-10T11:00:00Z").unwrap();
    for i in 0..365 {
        let ts = iso(t0 - i * 86_400_000);
        for (k, v) in [("luox_settlement_feed_wh", 2000.0), ("luox_settlement_revenue_eur", 0.25)] {
            mem.samples.lock().unwrap().push(json!({ "seriesKey": k, "scope": "settlement", "source": "luox", "ts": ts,
                "resolutionSeconds": 900, "value": v }));
        }
        mem.energy_slots.lock().unwrap().push(json!({ "ts": ts, "exportKwh": 3.0 }));
        mem.price_slots.lock().unwrap().push(json!({ "ts": ts, "priceCtKwh": 10.0 }));
    }
    let store = Arc::new(Fenster(mem, 0.into(), false, 0.into()));
    let c = ctx(tibber(), true);
    let rt = runtime(&c);
    c.ports.price_store.install(store.clone());
    let r = rt.luox.settlement_report(Some(&json!(365))).await.unwrap();
    assert_eq!(r["days"].as_array().unwrap().len(), 365);
    assert_eq!(r["totals"], json!({ "luoxFeedKwh": 730, "luoxRevenueEur": 91.25, "dvhubExportKwh": 1095, "dvhubRevenueEur": 109.5 }));
    let max = store.1.load(std::sync::atomic::Ordering::SeqCst);
    assert!((1..=14).contains(&max), "ein Abruf umfasst {max} Tage");
}

/// Fehlt ein Abschnitt, meldet der Abgleich den Fehler. Sonst stünden 28 Tage LUOX neben 14 Tagen DVhub, als wäre alles da.
#[tokio::test]
async fn abgleich_ohne_einen_abschnitt_ist_ein_fehler() {
    let store = Arc::new(Fenster(MemStore::default(), 0.into(), true, 0.into()));
    let c = ctx(tibber(), true);
    let rt = runtime(&c);
    c.ports.price_store.install(store);
    assert!(rt.luox.settlement_report(Some(&json!(28))).await.is_err());
}

#[derive(Default)]
struct RecordingMvStore {
    upserts: Mutex<Vec<Value>>,
    attempts: Mutex<Vec<Value>>,
}

#[async_trait]
impl MarketValueStore for RecordingMvStore {
    async fn list_solar_market_values_for_year(&self, _year: i64) -> Option<Value> {
        None
    }
    async fn upsert_solar_market_value(&self, row: Value) {
        self.upserts.lock().unwrap().push(row);
    }
    async fn mark_solar_market_value_attempt(&self, row: Value) {
        self.attempts.lock().unwrap().push(row);
    }
}

fn central_fetch() -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(|req, _| {
        if req.url.starts_with("https://dvhub.online/v1/pv/solar-market-values?year=2025") {
            let monthly: serde_json::Map<String, Value> = (1..=12).map(|m| (format!("2025-{m:02}"), json!(5.0))).collect();
            return Ok(dvhub_prices::fetch::Response::json(
                200,
                &json!({ "year": 2025, "monthlyCtKwhByMonth": monthly, "monthlySource": "netztransparenz", "annualCtKwh": 4.508,
                         "annualCtKwhByYear": { "2025": 4.508 }, "runningAnnualCtKwh": null }),
            ));
        }
        Err(FetchError::Network("ENOTFOUND".into()))
    }))
}

#[tokio::test]
async fn marktwert_port_liest_und_schreibt_ueber_die_ablage() {
    let c = ctx(json!({}), true);
    let mv = Arc::new(RecordingMvStore::default());
    c.ports.market_value_store.install(mv.clone());
    let f = central_fetch();
    let rt = Arc::new(PricesRuntime::new(&c, f.clone(), None));
    dvhub_prices::runtime::install_ports(&c, &rt);
    assert!(c.ports.market_values.get().applicable_value_status().is_object(), "Port eingesetzt");
    let port = RuntimeMarketValues(Arc::downgrade(&rt));
    let s = port.solar_market_values(2025).await;
    assert_eq!(s["monthlyCtKwhByMonth"]["2025-07"], 5.0, "{s}");
    assert!(!mv.upserts.lock().unwrap().is_empty(), "Monatswerte in die Ablage");
    assert_eq!(mv.attempts.lock().unwrap().len(), 1);
    // anzulegende Werte: Status immer ein Objekt, Monatswerte in Node-Form
    assert!(port.applicable_value_status().is_object());
    assert!(port.applicable_values_by_month(2026, &json!([])).await.get("applicableValueCtKwhByMonth").is_some());
    // Fehlschlag ohne Ablage → Null (Node lehnt ab)
    let c2 = ctx(json!({}), false);
    let rt2 = Arc::new(PricesRuntime::new(&c2, central_fetch(), None));
    assert_eq!(RuntimeMarketValues(Arc::downgrade(&rt2)).solar_market_values(2019).await, Value::Null);
}

fn bounds(v: Result<Value, PortError>) -> BoundsFn {
    Arc::new(move || {
        let v = v.clone();
        Box::pin(async move { v })
    })
}

fn central_years(f: &ScriptedFetch) -> Vec<String> {
    f.calls()
        .iter()
        .filter(|c| c.url.contains("solar-market-values?year="))
        .map(|c| c.url.rsplit('=').next().unwrap().to_string())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn nachholtakt_jahre_aus_den_grenzen_nur_mit_ablage() {
    let b = json!({ "earliest": "2024-02-03T10:00:00.000Z", "latest": "2026-11-11T09:59:00.000Z" });
    // ohne Ablage: nichts (Node: `!telemetryStore`)
    let c = ctx(json!({}), false);
    let f = central_fetch();
    let rt = PricesRuntime::new(&c, f.clone(), None).with_telemetry_bounds(bounds(Ok(b.clone())));
    assert_eq!(rt.market_value_backfill_tick().await, Value::Null);
    assert!(f.calls().is_empty());

    // mit Ablage: 2024 und 2025 (nicht das laufende Jahr)
    let c = ctx(json!({}), true);
    let f = central_fetch();
    let rt = PricesRuntime::new(&c, f.clone(), store_from_ctx(&c)).with_telemetry_bounds(bounds(Ok(b)));
    rt.market_value_backfill_tick().await;
    let years = central_years(&f);
    assert!(years.contains(&"2024".to_string()) && years.contains(&"2025".to_string()), "{years:?}");
    assert!(!years.contains(&"2026".to_string()));

    // Port fehlt noch: still; anderer Fehler: market_value_backfill_error
    let c = ctx(json!({}), true);
    let f = central_fetch();
    let rt = PricesRuntime::new(&c, f.clone(), store_from_ctx(&c)).with_telemetry_bounds(bounds(Err(PortError::NotYet("x"))));
    rt.market_value_backfill_tick().await;
    assert!(f.calls().is_empty() && c.events.recent(50).iter().all(|e| e.event != "market_value_backfill_error"));
    let rt = PricesRuntime::new(&c, f.clone(), store_from_ctx(&c)).with_telemetry_bounds(bounds(Err(PortError::Other("db weg".into()))));
    rt.market_value_backfill_tick().await;
    let e = c.events.recent(50).into_iter().find(|e| e.event == "market_value_backfill_error").unwrap();
    assert_eq!((e.details["error"].clone(), e.severity), (json!("db weg"), Severity::Error));
}

/// Ohne Haken: der Takt liest die Grenzen über den eingesetzten Port `ctx.ports.price_store` (`dvhub-store`; hier der Stub).
#[tokio::test(start_paused = true)]
async fn nachholtakt_grenzen_aus_dem_port() {
    let c = ctx(json!({}), true);
    let mem = Arc::new(MemStore::default());
    *mem.bounds.lock().unwrap() = Some(json!({ "earliest": "2024-02-03T10:00:00.000Z", "latest": "2026-11-11T09:59:00.000Z" }));
    c.ports.price_store.install(mem.clone());
    let f = central_fetch();
    let rt = PricesRuntime::new(&c, f.clone(), store_from_ctx(&c));
    rt.market_value_backfill_tick().await;
    let years = central_years(&f);
    assert!(years.contains(&"2024".to_string()) && years.contains(&"2025".to_string()), "{years:?}");
    assert!(!years.contains(&"2026".to_string()));
    assert!(c.events.recent(50).iter().all(|e| e.event != "market_value_backfill_error"));

    // Leer-Port (noch nicht eingesetzt) → still, kein Abruf, kein Fehler-Ereignis
    let c = ctx(json!({}), true);
    let f = central_fetch();
    let rt = PricesRuntime::new(&c, f.clone(), store_from_ctx(&c));
    rt.market_value_backfill_tick().await;
    assert!(f.calls().is_empty() && c.events.recent(50).iter().all(|e| e.event != "market_value_backfill_error"));
}

#[test]
fn jahre_wie_node() {
    let now = date_parse(T0).unwrap();
    let y = |e: Value, l: Value| historical_market_value_backfill_years(&json!({ "earliest": e, "latest": l }), now);
    assert_eq!(y(json!("2023-05-01T00:00:00.000Z"), json!("2026-01-01T00:00:00.000Z")), vec![2023, 2024, 2025]);
    assert_eq!(y(json!("2026-01-01T00:00:00.000Z"), json!("2026-11-01T00:00:00.000Z")), Vec::<i64>::new());
    // Node: `Number('')` = 0 → beide Grenzen leer ergibt [0]
    assert_eq!(y(Value::Null, Value::Null), vec![0]);
    assert_eq!(y(json!("abcd"), json!("2025")), Vec::<i64>::new());
    assert_eq!(historical_market_value_backfill_years(&Value::Null, now), vec![0]);
}
