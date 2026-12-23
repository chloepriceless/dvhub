//! Erststart: Die PV-Prognose rechnet, bevor Wetterdaten da sind. Kommen sie, rechnet sie neu und stößt einen Plan an, ohne die
//! Wetter- und Prognosedienste ein zweites Mal zu fragen.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use async_trait::async_trait;
use dvhub_forecast::env::initial_forecast_state;
use dvhub_forecast::fetch::{Fetch, FetchError, Request, Response};
use dvhub_forecast::forecast::{ForecastRuntime, Hooks};
use dvhub_forecast::pv_forecast as pf;
use dvhub_forecast::sql::{DbResult, Rows, Sql};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::*;

const NOW: i64 = 1_796_749_200_000; // 2026-12-08 17:00:00 UTC
const H: i64 = 3_600_000;

fn iso(ms: i64) -> String {
    dvhub_forecast::js::iso(ms)
}

fn hours(n: i64, w: i64) -> Vec<Value> {
    (0..n).map(|i| json!({ "ts_utc": iso(NOW + i * H), "power_w": w })).collect()
}

/// Zählt seine Abrufe.
struct Prov {
    rows: Mutex<Vec<Value>>,
    calls: AtomicUsize,
}
impl Prov {
    fn new(rows: Vec<Value>) -> Arc<Self> {
        Arc::new(Self { rows: Mutex::new(rows), calls: AtomicUsize::new(0) })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
#[async_trait]
impl pf::PvProvider for Prov {
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(self.rows.lock().unwrap().clone()))
    }
}

struct NoStore;
#[async_trait]
impl pf::PvStore for NoStore {
    async fn get_forecast_accuracy_row(&self, _d: &str) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn insert_pv_forecast_batch(&self, _r: &[Value]) -> Result<(), String> {
        Ok(())
    }
    async fn get_latest_weather(&self, _s: &str, _e: &str) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}

fn cfg() -> Value {
    json!({ "forecast": { "enabled": true, "location": { "latitude": 52.5, "longitude": 13.4 }, "pv": { "totalKwp": 10 },
        "pvnode": { "apiKey": "k", "siteId": "s" } } })
}

#[tokio::test]
async fn nur_die_wetterbasierten_dienste_rechnen_neu() {
    let (env, _l) = test_env(cfg(), NOW);
    let (om, node) = (Prov::new(vec![]), Prov::new(hours(6, 1000)));
    let p = pf::PvProviders { pvnode: Some(node.clone()), open_meteo: Some(om.clone()), ..Default::default() };
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let pv = pf::PvForecast::new(env, state.clone(), None, Arc::new(NoStore), p);
    pv.run_forecast().await.unwrap();
    assert!(!pv.rerun_after_weather().await, "ohne Wetterwerte nichts Neues");

    *om.rows.lock().unwrap() = hours(48, 2000);
    assert!(pv.rerun_after_weather().await, "vorher 5 h, jetzt über einen Tag");
    let s = state.lock().unwrap().clone();
    assert_eq!(s.pointer("/pv/model"), Some(&json!("combined")));
    let data = s.pointer("/pv/data").and_then(Value::as_array).unwrap();
    assert_eq!(data.last().unwrap()["ts_utc"], json!(iso(NOW + 47 * H)));
    assert_eq!(data[0]["power_w"], json!(1500), "pvnode bleibt in der Mischung");
    assert_eq!(node.calls(), 1, "keine neue Anfrage an pvnode");

    // Der stündliche Wetterabruf ändert danach nichts mehr am 6-h-Takt.
    let before = om.calls();
    assert!(!pv.rerun_after_weather().await);
    assert_eq!(om.calls(), before);
}

/// Ablage im Speicher: Wetterzeilen sind erst nach dem Abruf da.
struct Db(AtomicBool);
#[async_trait]
impl Sql for Db {
    async fn query(&self, sql: &str, _p: &[Value]) -> DbResult<Rows> {
        if sql.contains("INSERT INTO weather_forecasts") {
            self.0.store(true, Ordering::SeqCst);
        }
        if sql.contains("SELECT * FROM weather_forecasts") && self.0.load(Ordering::SeqCst) {
            let row = |i: i64| {
                json!({ "provider": "open_meteo", "ts_utc": iso(NOW + i * H), "ghi_wm2": 500, "dni_wm2": 300, "dhi_wm2": 200, "temperature_c": 10 })
            };
            return Ok(Rows { rows: (0..72).map(|i| row(i).as_object().unwrap().clone()).collect(), ..Rows::default() });
        }
        Ok(Rows::default())
    }
    async fn batch(&self, _s: &str) -> DbResult<()> {
        Ok(())
    }
}

/// Der Wetterdienst antwortet erst, wenn die erste PV-Rechnung längst fertig ist.
struct Slow(Mutex<Vec<String>>);
#[async_trait]
impl Fetch for Slow {
    async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
        self.0.lock().unwrap().push(req.url.clone());
        if !req.url.contains("api.open-meteo.com") {
            return Err(FetchError::Network("im Test kein Netz".into()));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let time: Vec<i64> = (0..72).map(|i| (NOW + i * H) / 1000).collect();
        Ok(Response::new(200, json!({ "hourly": { "time": time } }).to_string()))
    }
}

#[tokio::test]
async fn erststart_prognose_und_plan_folgen_auf_die_wetterdaten() {
    let mut c = cfg();
    c["forecast"].as_object_mut().unwrap().remove("pvnode");
    let (env, _l) = test_env(c, NOW);
    let (db, fetch) = (Arc::new(Db(AtomicBool::new(false))), Arc::new(Slow(Mutex::new(Vec::new()))));
    let replans = Arc::new(Mutex::new(Vec::<String>::new()));
    let r2 = replans.clone();
    let hooks = Hooks { replan: Arc::new(move |r: &str| r2.lock().unwrap().push(r.into())), ..Hooks::default() };
    let sites = Arc::new(dvhub_forecast::vrm_forecast::NumericSiteOnly);
    let d2: Arc<dyn Sql> = db.clone();
    let rt = ForecastRuntime::new(env, Arc::new(move || Some(d2.clone())), fetch.clone(), 1, sites, hooks);
    rt.start().await;
    let filled = |rt: &ForecastRuntime| rt.state.lock().unwrap().pointer("/pv/data").and_then(Value::as_array).map_or(0, Vec::len);
    assert_eq!(filled(&rt), 0, "Ausgangslage: erste Rechnung ohne Wetterdaten");
    for _ in 0..100 {
        if !replans.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(filled(&rt) > 24 * 4, "{}", filled(&rt));
    assert_eq!(*replans.lock().unwrap(), ["pv_forecast"]);
    let asked = fetch.0.lock().unwrap().iter().filter(|u| u.contains("api.open-meteo.com")).count();
    assert_eq!(asked, 1, "eine Wetteranfrage wie bisher");
    rt.close();
}
