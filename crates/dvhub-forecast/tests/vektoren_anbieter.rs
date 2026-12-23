//! Prognose-Anbieter: reine Funktionen gegen Golden-Vektoren, Abrufe gegen aufgezeichnete Antworten.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use serde_json::{Value, json};
use support::*;

#[test]
fn wetter_open_meteo() {
    use dvhub_forecast::weather_fetch as wf;
    const M: &str = "services/forecast/weather-fetch.js";
    replay(M, "buildOpenMeteoUrl", 1, |v| ok(json!(wf::build_open_meteo_url(arg(v, 0), arg(v, 1)))));
    replay(M, "parseOpenMeteoResponse", 3, |v| ok(Value::Array(wf::parse_open_meteo_response(arg(v, 0).unwrap_or(&Value::Null)).unwrap())));
    replay(M, "resolveWeatherLocation", 22, |v| ok(wf::resolve_weather_location(arg(v, 0).unwrap_or(&Value::Null)).unwrap_or(Value::Null)));
}

#[test]
fn open_meteo_archiv_und_solar() {
    use dvhub_forecast::open_meteo_archive as oa;
    const M: &str = "services/forecast/open-meteo-archive.js";
    let s = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").to_string();
    replay(M, "addDaysUtc", 6, |v| ok(json!(oa::add_days_utc(&s(arg(v, 0)), arg(v, 1).and_then(Value::as_i64).unwrap()).unwrap())));
    replay(M, "buildArchiveUrl", 1, |v| {
        let a = arg(v, 0).unwrap();
        ok(json!(oa::build_archive_url(a.get("lat"), a.get("lon"), &s(a.get("startDate")), &s(a.get("endDate")))))
    });
    replay(M, "chunkDateRange", 3, |v| {
        let n = arg(v, 2).and_then(Value::as_i64).unwrap_or(oa::CHUNK_DAYS);
        ok(oa::chunks_json(&oa::chunk_date_range(&s(arg(v, 0)), &s(arg(v, 1)), n).unwrap()))
    });
    replay(M, "computeBackfillWindows", 3, |v| {
        ok(oa::chunks_json(&oa::compute_backfill_windows(arg(v, 0), &s(arg(v, 1)), &s(arg(v, 2))).unwrap()))
    });
    replay(M, "parseArchiveResponse", 4, |v| ok(Value::Array(oa::parse_archive_response(arg(v, 0).unwrap_or(&Value::Null)))));
    replay("services/forecast/open-meteo-solar.js", "openMeteoSolarKwp", 37, |v| {
        ok(dvhub_forecast::js::jopt(dvhub_forecast::open_meteo_solar::open_meteo_solar_kwp(arg(v, 0).unwrap_or(&Value::Null))))
    });
}

/// `backfillObservedGhi` gegen die Node-Sitzung (Abruf 503 → Teil fehlgeschlagen).
#[tokio::test]
async fn ghi_nachladen_wie_node() {
    use dvhub_forecast::fetch::{Response, ScriptedFetch};
    use std::sync::Arc;
    let list = load("services/forecast/open-meteo-archive.js", "backfillObservedGhi");
    let mut n = 0;
    for v in list.iter().filter(|v| v.replayable()) {
        let feed = Feed::of(&v.ext);
        let f2 = Arc::clone(&feed);
        let fetch = ScriptedFetch::new(move |req, _| {
            let r = f2.next_cb("fetchImpl", &[json!(req.url), json!({"signal": {"$class": "AbortSignal", "props": {}}})]).unwrap().unwrap();
            Ok(Response::new(r["status"].as_u64().unwrap() as u16, serde_json::to_vec(r.get("json").unwrap_or(&Value::Null)).unwrap()))
        });
        let env = feed_env(&feed);
        let store = dvhub_forecast::forecast_store::ForecastStore::new(env.clone());
        store.ensure_schema(Arc::new(FeedSql(Arc::new(Feed::default())))).await.ok();
        let a = arg(v, 1).unwrap();
        let got = dvhub_forecast::open_meteo_archive::backfill_observed_ghi(
            &env,
            &fetch,
            &store,
            a.get("lat"),
            a.get("lon"),
            a["startDate"].as_str().unwrap(),
            a["endDate"].as_str().unwrap(),
        )
        .await
        .unwrap();
        if let dvhub_vectors::Outcome::Returns(w) = &v.outcome {
            assert!(dvhub_vectors::same(&settle(w).unwrap(), &got), "soll {w} ist {got}");
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{:?}", feed.mismatches.lock().unwrap());
        assert!(feed.callbacks.lock().unwrap().is_empty(), "nicht verbraucht");
        n += 1;
    }
    assert!(n >= 1);
}

#[test]
fn forecast_solar_parameter() {
    use dvhub_forecast::forecast_solar as fs;
    const M: &str = "services/forecast/forecast-solar.js";
    replay(M, "forecastSolarLocation", 30, |v| ok(fs::forecast_solar_location(arg(v, 0).unwrap_or(&Value::Null)).unwrap_or(Value::Null)));
    replay(M, "forecastSolarKwp", 29, |v| ok(dvhub_forecast::js::jopt(fs::forecast_solar_kwp(arg(v, 0).unwrap_or(&Value::Null)))));
    // Gewollte Abweichung: Node antwortet bei verschieden ausgerichteten Flächen mit `skip` (kostenloser Zugang: eine
    // Fläche je Abruf). DVhub liefert stattdessen je Fläche eine Abfrage, die kWp-Summe bleibt die der Anlage.
    let mut split = 0;
    replay(M, "resolveForecastSolarParams", 5, |v| {
        let cfg = arg(v, 0).unwrap_or(&Value::Null);
        let got = fs::resolve_forecast_solar_params(cfg).unwrap_or(Value::Null);
        if matches!(&v.outcome, dvhub_vectors::Outcome::Returns(w) if w.get("skip").is_some()) {
            let planes = got["planes"].as_array().unwrap_or_else(|| panic!("{}: {got}", v.src));
            let sum: f64 = planes.iter().map(|p| dvhub_forecast::js::number(p.get("kwp"))).sum();
            assert!((sum - fs::forecast_solar_kwp(cfg).unwrap()).abs() < 0.01, "{}: {got}", v.src);
            split += 1;
            return None;
        }
        ok(got)
    });
    assert!(split >= 10, "{split}");
}

/// Antwortformen: `watts` direkt, sonst `watt_hours_period` (Wh je Abstand → W); Zeiten ohne Zone = Ortszeit.
#[test]
fn forecast_solar_antwort() {
    use dvhub_forecast::forecast_solar as fs;
    let w = fs::parse_forecast_solar(
        &json!({ "result": { "watts": { "2026-06-01 05:30:00": 12.34, "2026-06-01 06:00:00": "x", "kaputt": 3 } } }),
    );
    assert_eq!(w, vec![json!({ "ts_utc": "2026-06-01T03:30:00.000Z", "power_w": 12.3 })]);
    let p =
        fs::parse_forecast_solar(&json!({ "result": { "watt_hours_period": { "2026-06-01 06:00:00": 100, "2026-06-01 05:30:00": 50 } } }));
    assert_eq!(
        p,
        vec![
            json!({ "ts_utc": "2026-06-01T03:30:00.000Z", "power_w": 50 }),
            json!({ "ts_utc": "2026-06-01T04:00:00.000Z", "power_w": 200 })
        ]
    );
}

#[test]
fn solcast_reine_funktionen() {
    use dvhub_forecast::solcast_client as sc;
    const M: &str = "services/forecast/solcast-client.js";
    replay(M, "computeSolcastConfidence", 6, |v| ok(json!(sc::compute_solcast_confidence(arg(v, 0).unwrap()))));
    replay(M, "parseSolcastResponse", 4, |v| ok(sc::parse_solcast_response(arg(v, 0).unwrap_or(&Value::Null)).unwrap().to_json()));
    // Node-Tests 26-03 A–D (per Hand übertragen)
    let p = |f: Value| sc::solcast_period_start_iso(&f);
    assert_eq!(p(json!({"period_end": "2026-05-21T12:00:00.0000000Z", "period": "PT30M"})).unwrap(), "2026-05-21T11:30:00.000Z");
    assert_eq!(p(json!({"period_end": "2026-05-21T12:00:00Z", "period": "PT15M"})).unwrap(), "2026-05-21T11:45:00.000Z");
    assert_eq!(p(json!({"period_end": "2026-05-21T12:00:00Z"})).unwrap(), "2026-05-21T11:30:00.000Z");
    assert_eq!(p(json!({"period_end": "2026-05-21T12:07:00Z", "period": "PT30M"})).unwrap(), "2026-05-21T11:30:00.000Z");
    assert_eq!(sc::parse_iso_duration_ms(Some(&json!("PT1H30M"))), 5_400_000);
    assert_eq!(sc::parse_iso_duration_ms(Some(&json!("PT0M"))), 1_800_000);
    assert_eq!(sc::parse_iso_duration_ms(Some(&json!("P1D"))), 1_800_000);
    assert_eq!(sc::parse_iso_duration_ms(Some(&json!(" PT5M "))), 300_000);
}

/// Abruf wie Node-Test „18-01i … solcast_persist_diag“ und Tagesgrenze 10 Abrufe.
#[tokio::test]
async fn solcast_abruf() {
    use dvhub_forecast::env::initial_forecast_state;
    use dvhub_forecast::fetch::{Response, ScriptedFetch};
    use dvhub_forecast::solcast_client as sc;
    use std::sync::{Arc, Mutex};
    let cfg = json!({ "forecast": { "solcast": { "apiKey": "test-key", "siteId": "test-site" } } });
    let (env, logs) = test_env(cfg, 1_779_364_800_000);
    let sql = RecordSql::with(vec![]);
    let store = test_store(&env, Arc::clone(&sql)).await;
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let drift = json!({ "forecasts": [ { "period_end": "2026-05-21T12:00:00Z", "pv_estimate_kw": 4.2 }, { "period_end": "2026-05-21T13:00:00Z", "pv_estimate_kw": 3.8 } ] });
    let good = json!({ "forecasts": [ { "period_end": "2026-05-21T12:00:00Z", "period": "PT30M", "pv_estimate": 4.2, "pv_estimate10": 4.0, "pv_estimate90": 4.4 } ] });
    let fetch = Arc::new(ScriptedFetch::new(move |_, n| Ok(Response::json(200, if n == 1 { &drift } else { &good }))));
    let c = sc::SolcastClient::new(env, fetch.clone(), store, Arc::clone(&state), Arc::new(|| {}));
    assert_eq!(c.fetch_pv_forecast().await.unwrap(), Vec::<Value>::new());
    let l = logs.lock().unwrap().clone();
    let diag = &l.iter().find(|(e, _)| e == "solcast_persist_diag").unwrap().1;
    assert_eq!(diag["firstRawKeys"], json!(["period_end", "pv_estimate_kw"]));
    assert_eq!(diag["dropped"], json!(2));
    let req = &fetch.calls()[0];
    assert_eq!(req.url, "https://api.solcast.com.au/rooftop_sites/test-site/forecasts?format=json&hours=72");
    assert_eq!(req.header_value("authorization"), Some("Bearer test-key"));
    let rows = c.fetch_pv_forecast().await.unwrap();
    assert_eq!(rows, vec![json!({ "ts": "2026-05-21T11:30:00.000Z", "powerW": 4200, "confidence": 0.9047619047619047 })]);
    assert_eq!(
        sql.calls_with("INSERT INTO pv_forecasts")[0],
        vec![json!("solcast"), json!("2026-05-21T11:30:00.000Z"), json!(4200), json!(0.9047619047619047), Value::Null]
    );
    assert_eq!(state.lock().unwrap()["pv"]["model"], json!("solcast"));
    for _ in 0..8 {
        c.fetch_pv_forecast().await;
    }
    assert_eq!(c.get_remaining_calls(), 0);
    assert!(c.fetch_pv_forecast().await.is_none());
    assert_eq!(fetch.calls().len(), 10);
    assert!(logs.lock().unwrap().iter().any(|(e, d)| e == "solcast_rate_limit" && d == &json!({ "callsToday": 10 })));
}
