//! VRM-Prognose: Lesen/Spiegeln gegen die Node-Sitzungen, Abruf `fetchVrmForecast` gegen eine aufgezeichnete
//! VRM-Antwort.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::env::{DbFn, initial_forecast_state};
use dvhub_forecast::fetch::{Response, ScriptedFetch};
use dvhub_forecast::sql::Sql;
use dvhub_forecast::vrm_forecast as vf;
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::*;

#[tokio::test]
async fn lesen_wie_node() {
    let list = load("services/forecast/vrm-forecast.js", "createVrmForecast");
    let mut n = 0;
    for v in list.iter().filter(|v| v.replayable()) {
        let all: Vec<_> = v.events.as_ref().unwrap().iter().flat_map(|e| e.ext.clone()).collect();
        let feed = Feed::of(&all);
        let f2 = Arc::clone(&feed);
        let db: DbFn = Arc::new(move || Some(Arc::new(FeedSql(Arc::clone(&f2))) as Arc<dyn Sql>));
        let sink = Arc::new(vf::DbPointsSink(Arc::clone(&db), dvhub_forecast::forecast::no_slot_store()));
        let fetch = Arc::new(ScriptedFetch::new(|_, _| panic!("kein Abruf")));
        let state = Arc::new(Mutex::new(initial_forecast_state(0)));
        let vrm = vf::VrmForecast::new(
            feed_env(&feed),
            db,
            Arc::new(FeedWriter(Arc::clone(&feed))),
            fetch,
            state,
            Arc::new(vf::NumericSiteOnly),
            sink,
        );
        for e in v.events.as_ref().unwrap() {
            let got = match e.method.as_str() {
                "readPvForecast" => vrm.read_pv_forecast().await.map_or(Value::Null, Value::Array),
                "readLoadForecast" => vrm.read_load().await.map_or(Value::Null, Value::Array),
                m => panic!("{m}"),
            };
            if let Outcome::Returns(w) = &e.outcome {
                let w = settle(w).unwrap();
                assert!(dvhub_vectors::same(&w, &got), "{} {}: soll {w} ist {got}", v.src, e.method);
            }
            n += 1;
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{}: {:?}", v.src, feed.mismatches.lock().unwrap());
        assert!(
            feed.callbacks.lock().unwrap().is_empty(),
            "{}: übrig {:?}",
            v.src,
            feed.callbacks.lock().unwrap().iter().map(|x| &x.0).collect::<Vec<_>>()
        );
    }
    assert!(n >= 9, "{n}");
}

/// `fetchVrmForecast`: drei Tage (Ortszeit Berlin), Punkte nach `vrm_forecasts`, HTTP-Fehler einmal je Lauf.
#[tokio::test]
async fn abruf_drei_tage() {
    let cfg = json!({ "telemetry": { "historyImport": { "enabled": true, "vrmPortalId": "123456", "vrmToken": "tok" } } });
    // 08.12.2026 18:11 Berlin
    let (env, logs) = test_env(cfg, 1_796_749_875_595);
    let sql = RecordSql::with(vec![]);
    let s2 = Arc::clone(&sql);
    let db: DbFn = Arc::new(move || Some(s2.clone() as Arc<dyn Sql>));
    let store = test_store(&env, RecordSql::with(vec![])).await;
    let body = json!({ "success": true, "records": {
        "solar_yield_forecast": [[1796800000000i64, 1234.56], [1796800900000i64, null]],
        "vrm_consumption_fc": [[1796800000000i64, 400]] } });
    let fetch = Arc::new(ScriptedFetch::new(move |_, n| if n == 3 { Ok(Response::new(502, "")) } else { Ok(Response::json(200, &body)) }));
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let vrm = vf::VrmForecast::new(
        env,
        Arc::clone(&db),
        store,
        fetch.clone(),
        Arc::clone(&state),
        Arc::new(vf::NumericSiteOnly),
        Arc::new(vf::DbPointsSink(db, dvhub_forecast::forecast::no_slot_store())),
    );
    vrm.fetch_vrm_forecast().await;
    let calls = fetch.calls();
    assert_eq!(calls.len(), 3);
    // heute 00:00 Berlin = 07.12. 23:00 UTC
    assert_eq!(
        calls[0].url,
        "https://vrmapi.victronenergy.com/v2/installations/123456/stats?type=forecast&start=1796684400&end=1796770799"
    );
    assert_eq!(calls[0].header_value("x-authorization"), Some("Token tok"));
    let w = sql.calls_with("INSERT INTO vrm_forecasts");
    assert_eq!(w.len(), 4);
    assert_eq!(
        w[0],
        vec![
            json!("solar_yield"),
            json!("2026-12-09T07:06:40.000Z"),
            json!(1234.6),
            json!("2026-12-08T17:11:15.595Z"),
            json!("2026-12-07"),
            json!("vrm"),
            Value::Null
        ]
    );
    assert_eq!(w[2][4], json!("2026-12-08"), "zweiter Tag");
    let l = logs.lock().unwrap();
    assert!(l.iter().any(|(e, d)| e == "vrm_forecast_ok" && d == &json!({ "upserted": 4 })));
    assert!(l.iter().any(|(e, d)| e == "vrm_forecast_error" && d == &json!({ "stage": "stats", "dayOffset": 2, "error": "VRM HTTP 502" })));
    assert_eq!(state.lock().unwrap()["lastUpserted"], json!(4));
}
