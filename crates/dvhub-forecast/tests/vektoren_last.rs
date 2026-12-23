//! Lastprognose: Nacht-Korrektur (reine Funktionen + Sitzungen aus den Node-Tests).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::env::{DbFn, Env};
use dvhub_forecast::load_bias_corrector as lb;
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

const LB: &str = "services/forecast/load-bias-corrector.js";

fn f(v: Option<&Value>) -> f64 {
    v.and_then(dvhub_vectors::as_f64).unwrap_or(f64::NAN)
}

fn map_of(v: Option<&Value>) -> Vec<(f64, f64)> {
    v.and_then(|m| m.get("$map"))
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|p| (f(p.get(0)), f(p.get(1)))).collect())
        .unwrap_or_default()
}

#[test]
fn nacht_korrektur_reine_funktionen() {
    replay(LB, "selectNightConfig", 6, |v| ok(lb::select_night_config(arg(v, 0).unwrap()).to_json()));
    replay(LB, "isNightHour", 14, |v| ok(json!(lb::is_night_hour(f(arg(v, 0)), f(arg(v, 1)), f(arg(v, 2))))));
    replay(LB, "median", 4, |v| {
        let a: Vec<f64> = arg(v, 0)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|x| dvhub_vectors::as_f64(x).filter(|_| x.is_number() || x.is_object()).unwrap_or(f64::NAN))
            .collect();
        ok(dvhub_forecast::js::jopt(lb::median(&a)))
    });
    replay(LB, "buildNightQuery", 4, |v| ok(json!(lb::build_night_query(arg(v, 0), arg(v, 1)))));
    replay(LB, "aggregateNights", 1, |v| {
        ok(Value::Array(lb::aggregate_nights(arg(v, 0).unwrap().as_array().unwrap()).iter().map(lb::Night::to_json).collect()))
    });
    replay(LB, "computeConsecutiveBias", 4, |v| {
        let means: Vec<Option<f64>> =
            arg(v, 0).unwrap().as_array().unwrap().iter().map(|n| n.get("loadMeanW").and_then(dvhub_vectors::as_f64)).collect();
        let (d, c) = lb::compute_consecutive_bias(&means, f(arg(v, 1)), f(arg(v, 2)));
        ok(json!({ "direction": d, "count": c }))
    });
    replay(LB, "medianByHour", 2, |v| {
        let nights: Vec<Vec<(f64, f64)>> = arg(v, 0).unwrap().as_array().unwrap().iter().map(|n| map_of(n.get("loadByHour"))).collect();
        ok(lb::map_json(&lb::median_by_hour(&nights, f(arg(v, 1)))))
    });
    replay(LB, "blendSlot", 5, |v| {
        ok(dvhub_forecast::js::jnum(lb::blend_slot(f(arg(v, 0)), f(arg(v, 1)), f(arg(v, 2)), f(arg(v, 3)), f(arg(v, 4)))))
    });
}

/// Vergleicht die Nacht-Abfrage mit dem Text aus Node; nur die Quelle der Last weicht ab (A-P13-54, Test `hauslast_sql.rs`).
struct NachtSql(FeedSql);
#[async_trait::async_trait]
impl dvhub_forecast::sql::Sql for NachtSql {
    async fn query(&self, sql: &str, params: &[Value]) -> dvhub_forecast::sql::DbResult<dvhub_forecast::sql::Rows> {
        let source = lb::night_source(dvhub_forecast::house_load::HouseLoad::Measured);
        assert!(sql.contains(&source), "{sql}");
        self.0.query(&sql.replace(&source, lb::NIGHT_SOURCE), params).await
    }
    async fn batch(&self, sql: &str) -> dvhub_forecast::sql::DbResult<()> {
        self.0.batch(sql).await
    }
}

#[tokio::test]
async fn nacht_korrektur_sitzungen() {
    let list = load(LB, "createLoadBiasCorrector");
    let mut n = 0;
    for v in list.iter().filter(|v| v.replayable()) {
        let ctx = arg(v, 0).cloned().unwrap_or(Value::Null);
        for e in v.events.as_ref().unwrap() {
            let feed = Feed::of(&e.ext);
            let has_db = ctx.get("db").is_some_and(|d| !d.is_null());
            let f2 = Arc::clone(&feed);
            let db: DbFn =
                Arc::new(move || has_db.then(|| Arc::new(NachtSql(FeedSql(Arc::clone(&f2)))) as Arc<dyn dvhub_forecast::sql::Sql>));
            let c = lb::LoadBiasCorrector::new(feed_env(&feed), db);
            let mut slots = e.args.first().and_then(Value::as_array).cloned().unwrap_or_default();
            let got = if e.args.first().is_some_and(Value::is_array) {
                c.apply_night_correction(&mut slots).await
            } else {
                json!({ "applied": false, "reason": "no_slots" })
            };
            if let Outcome::Returns(want) = &e.outcome {
                let want = settle(want).unwrap();
                assert!(dvhub_vectors::same(&strip_undefined(&want), &got), "{}: soll {want}\nist {got}", v.src);
            }
            if let Some(after) = &e.args_after {
                assert!(dvhub_vectors::same(&strip_undefined(&after[0]), &Value::Array(slots.clone())), "{}: Slots danach", v.src);
            }
            let mm = feed.mismatches.lock().unwrap();
            assert!(mm.is_empty(), "{}: {}", v.src, mm.join("\n"));
            let left = feed.callbacks.lock().unwrap();
            assert!(left.is_empty(), "{}: nicht verbraucht {:?}", v.src, left.iter().map(|x| &x.0).collect::<Vec<_>>());
            n += 1;
        }
    }
    assert!(n >= 18, "{n}");
}

const LF: &str = "services/forecast/load-forecast.js";

#[test]
fn lastprognose_reine_funktionen() {
    use dvhub_forecast::load_forecast as lf;
    replay(LF, "computeLoadConfidence", 12, |v| ok(json!(lf::compute_load_confidence(dvhub_forecast::js::number(arg(v, 0))))));
    replay(LF, "loadForecastHours", 5, |v| ok(dvhub_forecast::js::jnum(lf::load_forecast_hours(arg(v, 0).unwrap()))));
    // `buildLoadForecastQuery` und `formatLoadSlots` weichen bewusst ab (A-P13-48): `lastprognose_wochentag.rs`.
    replay(LF, "nextLoadForecastState", 12, |v| {
        let now = v.ext.iter().find_map(|e| match e {
            dvhub_vectors::Ext::Clock { value, .. } => dvhub_vectors::as_f64(value),
            _ => None,
        });
        ok(lf::next_load_forecast_state(arg(v, 0).unwrap(), arg(v, 1).and_then(Value::as_str).unwrap(), now.unwrap() as i64))
    });
}

// ── runForecast gegen Attrappen ──────────────────────────────────────────────────────────────────────────────────

mod lauf {
    use super::*;
    use async_trait::async_trait;
    use dvhub_forecast::env::{SharedState, initial_forecast_state};
    use dvhub_forecast::forecast_store::ForecastStore;
    use dvhub_forecast::load_forecast as lf;
    use dvhub_forecast::sql::{DbResult, Rows, Sql};
    use std::sync::Mutex;

    struct Db {
        rollup: Vec<Value>,
        inserts: Mutex<usize>,
    }
    #[async_trait]
    impl Sql for Db {
        async fn query(&self, sql: &str, _p: &[Value]) -> DbResult<Rows> {
            if sql.contains("AS hour_of_day") {
                return Ok(Rows { rows: self.rollup.iter().map(|r| r.as_object().unwrap().clone()).collect(), row_count: 0 });
            }
            if sql.contains("INSERT INTO load_forecasts") {
                *self.inserts.lock().unwrap() += 1;
            }
            Ok(Rows::default())
        }
        async fn batch(&self, _s: &str) -> DbResult<()> {
            Ok(())
        }
    }

    struct Vrm(bool);
    #[async_trait]
    impl lf::VrmLoad for Vrm {
        fn is_available(&self) -> bool {
            self.0
        }
        async fn read_load_forecast(&self) -> Result<Option<Vec<Value>>, String> {
            Ok(Some(vec![json!({ "ts_utc": "2026-12-08T18:00:00.000Z", "power_w": 444 })]))
        }
    }

    async fn run(rollup: Vec<Value>, vrm: Option<bool>) -> (Value, Value, Vec<String>, usize) {
        let db = Arc::new(Db { rollup, inserts: Mutex::new(0) });
        let logs = Arc::new(Mutex::new(Vec::new()));
        let l2 = Arc::clone(&logs);
        // Nacht-Korrektur aus, damit hier nur der Ablauf zählt.
        let cfg = json!({ "forecast": { "load": { "defaultPowerW": 700, "adaptiveNight": { "enabled": false } } } });
        let env = Env {
            get_cfg: Arc::new(move || cfg.clone()),
            now: Arc::new(|| 1_796_749_875_595),
            log: Arc::new(move |e, _, _| l2.lock().unwrap().push(e.to_string())),
            mqtt_tunnel: Arc::new(|| -> Arc<dyn dvhub_core::ports::MqttTunnelPort> { Arc::new(dvhub_core::ports::NoMqttTunnel) }),
        };
        let store = Arc::new(ForecastStore::new(env.clone()));
        store.ensure_schema(db.clone()).await.unwrap();
        let state: SharedState = Arc::new(Mutex::new(initial_forecast_state(1024)));
        let d2 = Arc::clone(&db);
        let dbf: DbFn = Arc::new(move || Some(d2.clone() as Arc<dyn Sql>));
        let bumps = Arc::new(Mutex::new(0));
        let b2 = Arc::clone(&bumps);
        let l = lf::LoadForecast::new(
            env,
            dbf,
            store,
            Arc::clone(&state),
            Arc::new(move || *b2.lock().unwrap() += 1),
            vrm.map(|a| Arc::new(Vrm(a)) as Arc<dyn lf::VrmLoad>),
            None,
        );
        l.run_forecast().await.unwrap();
        let st = state.lock().unwrap()["load"].clone();
        let ins = *db.inserts.lock().unwrap();
        (st, l.get_state(), logs.lock().unwrap().clone(), ins)
    }

    #[tokio::test]
    async fn kaltstart_ohne_vrm_konstant() {
        let (st, s, logs, ins) = run(vec![], Some(false)).await;
        assert_eq!(st["data"].as_array().unwrap().len(), 72);
        assert_eq!(st["data"][0]["power_w"], json!(700));
        assert_eq!(ins, 72);
        assert_eq!(s["source"], json!("naive_constant"));
        assert_eq!(s["coldStart"], json!({ "defaultPowerW": 700, "hoursWithData": 0 }));
        assert_eq!(s["consecutiveNonSfRuns"], json!(1));
        assert!(logs.contains(&"load_forecast_updated".to_string()));
    }

    #[tokio::test]
    async fn kaltstart_mit_vrm() {
        let (st, s, logs, _) = run(vec![], Some(true)).await;
        assert_eq!(st["data"], json!([{ "ts_utc": "2026-12-08T18:00:00.000Z", "power_w": 444, "confidence": 0.25 }]));
        assert_eq!(st["confidence"], json!(0.25));
        assert_eq!(s["source"], json!("vrm_fallback"));
        assert!(logs.contains(&"load_forecast_vrm_fallback".to_string()));
    }

    #[tokio::test]
    async fn rollup_mit_daten() {
        let rows: Vec<Value> = (0..7 * 24)
            .map(|i| json!({ "day_of_week": i / 24, "hour_of_day": i % 24, "avg_power_w": 300 + i % 24 * 10, "sample_count": "28" }))
            .collect();
        let (st, s, _, _) = run(rows, Some(true)).await;
        assert_eq!(st["confidence"], json!(0.85));
        // 17:11 UTC → Slot 17:00 UTC = 18 Uhr Berlin
        assert_eq!(st["data"][0], json!({ "ts_utc": "2026-12-08T17:00:00.000Z", "power_w": 480, "confidence": 0.85 }));
        assert_eq!(s["source"], json!("sql_rollup"));
        assert_eq!(s["status"], json!("ok"));
    }
}
