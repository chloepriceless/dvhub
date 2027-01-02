//! PV-Prognose (Orchestrierung) gegen die Node-Vektoren: buildPvlibInput, mergePvForecastsWeighted und die
//! Sitzungen runForecast/refreshPvnodeOnly.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::pv_forecast as pf;
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::*;

const M: &str = "services/forecast/pv-forecast.js";

fn err_msg(e: &Value) -> String {
    e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").to_string()
}
fn rows_of(r: Option<Result<Value, Value>>) -> Result<Option<Vec<Value>>, String> {
    match r {
        None => Ok(None),
        Some(Ok(Value::Array(a))) => Ok(Some(a)),
        Some(Ok(_)) => Ok(None),
        Some(Err(e)) => Err(err_msg(&e)),
    }
}

struct FeedProvider(Arc<Feed>, &'static str);
#[async_trait::async_trait]
impl pf::PvProvider for FeedProvider {
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
        rows_of(self.0.next_cb(self.1, &[]))
    }
}

struct FeedPvlib(Arc<Feed>);
#[async_trait::async_trait]
impl pf::PvlibEngine for FeedPvlib {
    async fn call(&self, input: &Value) -> Result<Option<Vec<Value>>, String> {
        let path = self
            .0
            .callbacks
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.0.ends_with("pythonBridge.call"))
            .map(|c| c.1[0].clone())
            .unwrap_or(Value::Null);
        // Strahlung auf ganze W/m², wie die Erwartung in `quarter_weather`.
        let mut seen = input.clone();
        for w in seen.get_mut("weather").and_then(Value::as_array_mut).into_iter().flatten() {
            for k in ["ghi", "dni", "dhi"] {
                if let Some(v) = w[k].as_f64() {
                    w[k] = json!(v.round() as i64);
                }
            }
        }
        // Die Verluste (Einfallswinkel, System, Wechselstrom-Grenze) kennt Node hier nicht.
        for k in ["aoi", "lossPct", "acLimitKw"] {
            seen.as_object_mut().into_iter().for_each(|o| {
                o.remove(k);
            });
        }
        rows_of(self.0.next_cb("pythonBridge.call", &[path, seen]))
    }
}

struct FeedStore(Arc<Feed>, Value);
#[async_trait::async_trait]
impl pf::PvStore for FeedStore {
    async fn get_forecast_accuracy_row(&self, date: &str) -> Option<Result<Option<Value>, String>> {
        self.1.get("getForecastAccuracyRow")?;
        Some(match self.0.next_cb("store.getForecastAccuracyRow", &[json!(date)]) {
            Some(Ok(v)) => Ok((!v.is_null() && v.get("$undefined").is_none()).then_some(v)),
            Some(Err(e)) => Err(err_msg(&e)),
            None => Ok(None),
        })
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        self.1.get("getLatestAccuracyRow")?;
        Some(match self.0.next_cb("store.getLatestAccuracyRow", &[]) {
            Some(Ok(v)) => Ok((!v.is_null() && v.get("$undefined").is_none()).then_some(v)),
            Some(Err(e)) => Err(err_msg(&e)),
            None => Ok(None),
        })
    }
    async fn insert_pv_forecast_batch(&self, rows: &[Value]) -> Result<(), String> {
        match self.0.next_cb("store.insertPvForecastBatch", &[Value::Array(rows.to_vec())]) {
            Some(Err(e)) => Err(err_msg(&e)),
            _ => Ok(()),
        }
    }
    async fn get_latest_weather(&self, start: &str, end: &str) -> Result<Vec<Value>, String> {
        // Abweichung A-P13-45: 1.1 liest ab Beginn der laufenden Stunde, Node ab „jetzt“ (= Ende − 72 h).
        let now = dvhub_forecast::js::ts_of(Some(&json!(end))).unwrap() - 72 * 3_600_000;
        assert_eq!(start, dvhub_forecast::js::iso(pf::hour_start(now)), "ab Stundenbeginn");
        let start = dvhub_forecast::js::iso(now);
        match self.0.next_cb("store.getLatestWeather", &[json!({ "start": start, "end": end })]) {
            Some(Ok(Value::Array(a))) => Ok(a),
            Some(Err(e)) => Err(err_msg(&e)),
            _ => Ok(Vec::new()),
        }
    }
}

struct FeedSnap(Arc<Feed>);
#[async_trait::async_trait]
impl pf::SnapshotSink for FeedSnap {
    async fn write_snapshot(&self, layers: Value) -> Result<(), String> {
        match self.0.next_cb("forecastSnapshots.writeSnapshot", &[layers]) {
            Some(Err(e)) => Err(err_msg(&e)),
            _ => Ok(()),
        }
    }
}

#[test]
fn pvlib_eingabe_wie_node() {
    replay(M, "buildPvlibInput", 10, |v| {
        let now = v.ext.iter().find_map(|e| match e {
            dvhub_vectors::Ext::Clock { value, .. } => dvhub_vectors::as_f64(value),
            _ => None,
        });
        let r = pf::build_pvlib_input(arg(v, 0).unwrap(), now.unwrap() as i64);
        match r {
            Ok(x) => ok(x),
            Err(e) => Some(Got::Throws(e)),
        }
    });
}

#[tokio::test]
async fn gewichtetes_mischen_wie_node() {
    let mut n = 0;
    for v in load(M, "mergePvForecastsWeighted").iter().filter(|v| v.replayable()) {
        let feed = Feed::of(&v.ext);
        let a = arg(v, 0).unwrap();
        let store = a.get("store").filter(|s| s.is_object()).map(|s| FeedStore(Arc::clone(&feed), s.clone()));
        let env = feed_env(&feed);
        let (merged, weights) =
            pf::merge_pv_forecasts_weighted(&a["providersBySlot"], store.as_ref().map(|s| s as &dyn pf::PvStore), Some(&env)).await;
        let got = json!({ "merged": merged, "weights": weights });
        if let Outcome::Returns(w) = &v.outcome {
            let w = settle(w).unwrap();
            assert!(dvhub_vectors::same(&w, &got), "{}: soll {w} ist {got}", v.src);
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{}: {:?}", v.src, feed.mismatches.lock().unwrap());
        assert!(feed.callbacks.lock().unwrap().is_empty(), "{}: übrig", v.src);
        n += 1;
    }
    assert!(n >= 4, "{n}");
}

/// Gewollte Abweichung von Node: pvlib bekommt die Stunde als vier Viertelstunden. Die einzige Wetterzeile der Vektoren
/// (3.4.2026 ab 10:00 UTC, Standort wie in den Vektoren; global 500, direkt 400, diffus 100 W/m²) mit getrennt gerechneten Werten:
/// Sonnenstand nach den NOAA-Reihen in der Mitte der Viertelstunde, global und diffus nach Haurwitz, direkt nach Meinel mit
/// Luftmasse nach Kasten-Young, je auf das Stundenmittel gebracht, auf ganze W/m² gerundet.
fn quarter_weather(feed: &Feed) {
    const QUARTERS: [(&str, &str, u32, u32, u32); 4] = [
        ("10:00", "10:07:30", 487, 397, 97),
        ("10:15", "10:22:30", 497, 399, 99),
        ("10:30", "10:37:30", 505, 401, 101),
        ("10:45", "10:52:30", 511, 402, 102),
    ];
    for (label, args, _) in feed.callbacks.lock().unwrap().iter_mut() {
        let Some(input) = args.get_mut(1).filter(|_| label.ends_with("pythonBridge.call")) else { continue };
        let Some(weather) = input.get_mut("weather").and_then(Value::as_array_mut).filter(|w| !w.is_empty()) else { continue };
        assert_eq!(
            *weather,
            [json!({ "timestamp": "2026-04-03T10:00:00Z", "ghi": 500, "dni": 400, "dhi": 100, "temperature": 15, "wind_speed": 3 })]
        );
        *weather = QUARTERS
            .iter()
            .map(|(from, sun, ghi, dni, dhi)| {
                json!({ "timestamp": format!("2026-04-03T{from}:00.000Z"), "sun_timestamp": format!("2026-04-03T{sun}.000Z"),
                        "ghi": ghi, "dni": dni, "dhi": dhi, "temperature": 15, "wind_speed": 3 })
            })
            .collect();
    }
}

#[tokio::test]
async fn sitzungen_wie_node() {
    let mut n = 0;
    for v in load(M, "createPvForecast").iter().filter(|v| v.replayable()) {
        let all: Vec<_> = v.events.as_ref().unwrap().iter().flat_map(|e| e.ext.clone()).collect();
        let feed = Feed::of(&all);
        multi_plane_allowed_in_logs(&feed); // gewollte Abweichung, siehe tests/support
        quarter_weather(&feed);
        let ctx = arg(v, 0).unwrap();
        let deps = arg(v, 1).unwrap();
        let has = |k: &str| deps.get(k).is_some_and(|x| x.is_object());
        let prov = |k: &str, cb: &'static str| has(k).then(|| Arc::new(FeedProvider(Arc::clone(&feed), cb)) as Arc<dyn pf::PvProvider>);
        let providers = pf::PvProviders {
            pvnode: prov("pvnodeClient", "pvnodeClient.fetchForecast"),
            solcast: prov("solcastClient", "solcastClient.fetchPvForecast"),
            vrm: prov("vrmForecast", "vrmForecast.readPvForecast"),
            forecast_solar: prov("forecastSolar", "forecastSolar.fetchForecast"),
            open_meteo: prov("openMeteoSolar", "openMeteoSolar.generateForecast"),
            pvlib: has("pythonBridge").then(|| Arc::new(FeedPvlib(Arc::clone(&feed))) as Arc<dyn pf::PvlibEngine>),
        };
        let state = Arc::new(Mutex::new(ctx.pointer("/state/forecast").cloned().unwrap_or(json!({}))));
        let bump: Option<dvhub_forecast::env::Bump> = ctx.get("bumpForecastVersion").filter(|b| b.is_object()).map(|_| {
            let f = Arc::clone(&feed);
            Arc::new(move || {
                f.next_cb("bumpForecastVersion", &[]);
            }) as dvhub_forecast::env::Bump
        });
        let store = Arc::new(FeedStore(Arc::clone(&feed), deps.get("store").cloned().unwrap_or(json!({}))));
        let pv = pf::PvForecast::new(feed_env(&feed), state, bump, store, providers);
        if ctx.pointer("/forecastSnapshots/writeSnapshot").is_some() {
            pv.set_snapshots(Arc::new(FeedSnap(Arc::clone(&feed))));
        }
        for e in v.events.as_ref().unwrap() {
            let r = match e.method.as_str() {
                "runForecast" => pv.run_forecast().await,
                "refreshPvnodeOnly" => pv.refresh_pvnode_only().await,
                "close" => {
                    pv.close();
                    Ok(())
                }
                m => panic!("{m}"),
            };
            match (&e.outcome, r) {
                (Outcome::Returns(_), Ok(())) => {}
                (Outcome::Returns(w), Err(x)) => match settle(w) {
                    Err(we) => assert_eq!(err_msg(&we), x, "{}", v.src),
                    Ok(_) => panic!("{} {}: Fehler {x}", v.src, e.method),
                },
                (o, r) => panic!("{} {}: {o:?} {r:?}", v.src, e.method),
            }
            n += 1;
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{}: {:#?}", v.src, feed.mismatches.lock().unwrap());
        assert!(
            feed.callbacks.lock().unwrap().is_empty(),
            "{}: übrig {:?}",
            v.src,
            feed.callbacks.lock().unwrap().iter().map(|x| &x.0).collect::<Vec<_>>()
        );
    }
    assert!(n >= 30, "{n}");
}
