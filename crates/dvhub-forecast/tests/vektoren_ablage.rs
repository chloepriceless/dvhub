//! Prognose-Ablage gegen die Node-Sitzungen (`createForecastStore`): SQL-Text (Leerraum egal), Parameter und
//! Ergebnis je Methodenaufruf.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::env::Env;
use dvhub_forecast::forecast_store::{ForecastStore, rows_json};
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

/// Gewollte Abweichung von Node: Eine Wetterzeile ohne Einstrahlung überschreibt die gespeicherte nicht.
fn keep_radiation(feed: &Feed) {
    const NODE: &str = "ghi_wm2 = EXCLUDED.ghi_wm2, dni_wm2 = EXCLUDED.dni_wm2, dhi_wm2 = EXCLUDED.dhi_wm2,";
    const HERE: &str = "ghi_wm2 = COALESCE(EXCLUDED.ghi_wm2, weather_forecasts.ghi_wm2), dni_wm2 = CASE WHEN EXCLUDED.ghi_wm2 IS NULL THEN COALESCE(EXCLUDED.dni_wm2, weather_forecasts.dni_wm2) ELSE EXCLUDED.dni_wm2 END, dhi_wm2 = CASE WHEN EXCLUDED.ghi_wm2 IS NULL THEN COALESCE(EXCLUDED.dhi_wm2, weather_forecasts.dhi_wm2) ELSE EXCLUDED.dhi_wm2 END,";
    const NODE_SEEN: &str = "ghi_wm2 = EXCLUDED.ghi_wm2, temperature_c = EXCLUDED.temperature_c, resolution_seconds";
    const HERE_SEEN: &str =
        "ghi_wm2 = COALESCE(EXCLUDED.ghi_wm2, weather_observed.ghi_wm2), temperature_c = EXCLUDED.temperature_c, resolution_seconds";
    for (_, args, _) in feed.callbacks.lock().unwrap().iter_mut() {
        if let Some(Value::String(sql)) = args.first_mut() {
            *sql = squash(sql).replace(NODE, HERE).replace(NODE_SEEN, HERE_SEEN);
        }
    }
}

#[tokio::test]
async fn ablage_wie_node() {
    let list = load("services/forecast/forecast-store.js", "createForecastStore");
    let mut n = 0;
    for v in list.iter().filter(|v| v.replayable()) {
        let all_ext: Vec<_> = v.events.as_ref().unwrap().iter().flat_map(|e| e.ext.clone()).collect();
        let feed = Feed::of(&all_ext);
        let cfg = support::arg(v, 0).and_then(|c| c.get("getCfg")).cloned();
        let _ = cfg;
        keep_radiation(&feed);
        let f2 = Arc::clone(&feed);
        let f3 = Arc::clone(&feed);
        let store = ForecastStore::new(Env {
            get_cfg: Arc::new(move || f3.next_cb("getCfg", &[]).and_then(Result::ok).unwrap_or(Value::Null)),
            now: Arc::new(move || f2.now(0.0) as i64),
            log: Arc::new(|_, _, _| {}),
            mqtt_tunnel: Arc::new(|| -> Arc<dyn dvhub_core::ports::MqttTunnelPort> { Arc::new(dvhub_core::ports::NoMqttTunnel) }),
        });
        for e in v.events.as_ref().unwrap() {
            let a = |i: usize| e.args.get(i).cloned().unwrap_or(Value::Null);
            let got: Value = match e.method.as_str() {
                "isReady" => json!(store.is_ready()),
                "close" => {
                    store.close();
                    json!({"$undefined": true})
                }
                "ensureSchema" => {
                    store.ensure_schema(Arc::new(FeedSql(Arc::clone(&feed)))).await.unwrap();
                    json!({"$undefined": true})
                }
                "insertSnapshotBatch" => store
                    .insert_snapshot_batch(a(0).as_array().unwrap())
                    .await
                    .unwrap()
                    .map_or(json!({"$undefined": true}), |r| rows_json(&r)),
                "insertPvForecast" => rows_json(&store.insert_pv_forecast(&a(0)).await.unwrap()),
                "insertLoadForecast" => rows_json(&store.insert_load_forecast(&a(0)).await.unwrap()),
                "insertWeather" => rows_json(&store.insert_weather(&a(0)).await.unwrap()),
                "insertAccuracy" => rows_json(&store.insert_accuracy(&a(0)).await.unwrap()),
                "getLatestWeather" => {
                    let o = a(0);
                    Value::Array(store.get_latest_weather(&o["start"], &o["end"], o.get("provider").and_then(Value::as_str)).await.unwrap())
                }
                "runSmartRetention" => {
                    let want = match &e.outcome {
                        Outcome::Returns(w) => w.clone(),
                        _ => Value::Null,
                    };
                    let free = want.get("freePct").and_then(Value::as_f64);
                    let mut s2 = ForecastStore::new(Env::fixed(json!({}), 0));
                    s2.free_disk_pct = Arc::new(move || free);
                    s2.ensure_schema(Arc::new(FeedSql(Arc::new(Feed::default())))).await.ok();
                    s2.run_smart_retention().await.unwrap()
                }
                m => panic!("Methode {m} fehlt im Test"),
            };
            if let Outcome::Returns(want) = &e.outcome {
                let want = settle(want).unwrap();
                // Rohantwort des Pools reicht Node durch; die Attrappe kennt nur rows/rowCount.
                let got = match (&want, &got) {
                    (Value::Object(w), Value::Object(g)) if w.contains_key("rows") && !w.contains_key("rowCount") => {
                        json!({ "rows": g.get("rows").cloned().unwrap_or(Value::Null) })
                    }
                    _ => got,
                };
                assert!(
                    dvhub_vectors::same(&strip_undefined(&want), &strip_undefined(&got)),
                    "{} {}: soll {want} ist {got}",
                    v.src,
                    e.method
                );
            }
            n += 1;
        }
        let mm = feed.mismatches.lock().unwrap();
        assert!(mm.is_empty(), "{}: {}", v.src, mm.join("\n"));
    }
    assert!(n >= 25, "{n}");
}
