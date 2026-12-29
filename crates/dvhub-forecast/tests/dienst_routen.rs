//! Dienst `forecast` (Node `services/forecast/index.js`, Fälle aus `test/forecast-api.test.js` mit den dort
//! aufgezeichneten Antworten) und die 16 Routen von `dvhub-forecast` (`routes-api.js`). Nichts geht ins Netz (`ScriptedFetch`).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use axum::body::to_bytes;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_forecast::env::{Env, SharedState, lock};
use dvhub_forecast::fetch::{FetchError, Response as FResponse, ScriptedFetch};
use dvhub_forecast::forecast::{ForecastRuntime, Hooks, cap_kwp, install, past_forecast};
use dvhub_forecast::routes::{ProviderRateLimit, backfill_date, nowcast_days, parse_int};
use dvhub_forecast::sql::{DbError, DbResult, Rows, Sql};
use dvhub_forecast::vrm_forecast::NumericSiteOnly;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use support::*;

/// Node `createMockCtx().getCfg()`.
fn mock_cfg() -> Value {
    json!({ "forecast": {
        "enabled": true,
        "pv": { "model": "solcast", "configLevel": "simple", "totalKwp": 10 },
        "load": { "model": "sql_weekday", "defaultPowerW": 800 },
        "location": { "latitude": 51.0, "longitude": 9.0 },
        "solcast": { "apiKey": "", "siteId": "" },
        "weather": { "fetchIntervalMs": 3_600_000 },
        "retention": { "strategy": "time_based", "minFreeDiskPct": 20 }
    } })
}

fn epex(now: i64) -> Value {
    json!([
        { "ts": now, "ct_kwh": 12.5, "eur_mwh": 125 },
        { "ts": now + 900_000, "ct_kwh": 13.0, "eur_mwh": 130 },
        { "ts": now + 1_800_000, "ct_kwh": 11.0, "eur_mwh": 110 }
    ])
}

/// Datenbank-Attrappe mit Antwort-Funktion (Node `ctx.db.query` im Test).
struct FnSql {
    f: Box<dyn Fn(&str) -> Vec<Value> + Send + Sync>,
    calls: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Sql for FnSql {
    async fn query(&self, sql: &str, _p: &[Value]) -> DbResult<Rows> {
        self.calls.lock().unwrap().push(sql.to_string());
        let rows: Vec<_> = (self.f)(sql).into_iter().filter_map(|r| r.as_object().cloned()).collect();
        Ok(Rows { row_count: rows.len() as u64, rows })
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.calls.lock().unwrap().push(sql.to_string());
        Ok(())
    }
}

struct Built {
    rt: Arc<ForecastRuntime>,
    logs: Arc<Mutex<Vec<(String, Value)>>>,
}

fn build(cfg: Value, now: i64, db: Option<Arc<dyn Sql>>, cap: Option<f64>, has_tel: bool, epex_data: Value) -> Built {
    let (env, logs) = test_env(cfg, now);
    let hooks = Hooks {
        cap_kwp: Arc::new(move || cap),
        epex_data: Arc::new(move || epex_data.clone()),
        has_telemetry: Arc::new(move || has_tel),
        ..Hooks::default()
    };
    let rt = ForecastRuntime::new(
        env,
        Arc::new(move || db.clone()),
        Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url))))),
        262_144,
        Arc::new(NumericSiteOnly),
        hooks,
    );
    Built { rt, logs }
}

fn events(b: &Built) -> Vec<String> {
    b.logs.lock().unwrap().iter().map(|(e, _)| e.clone()).collect()
}

const NOW: i64 = 1_796_749_875_791; // 2026-12-08T17:11:15.791Z (Zeit der Node-Aufnahme)

#[tokio::test]
async fn antwort_ohne_daten_wie_node() {
    let b = build(mock_cfg(), NOW, None, None, false, epex(NOW));
    assert_eq!(events(&b), vec!["forecast_init", "inspector_init"]);
    assert_eq!(b.logs.lock().unwrap()[0].1, json!({ "totalMB": 262_144, "pythonAvailable": true }));
    let r = b.rt.build_forecast_response().await;
    assert_eq!(
        r["meta"],
        json!({ "generatedAt": "2026-12-08T17:11:15.791Z", "horizon": "72h", "pvCapKwp": null, "pvModel": "solcast",
                "loadModel": "sql_weekday", "loadColdStart": null, "ensembleWeights": null })
    );
    assert_eq!(
        r["price"],
        json!({ "resolution": "15min", "slots": [
            { "start": "2026-12-08T17:11:15.791Z", "end": "2026-12-08T17:26:15.791Z", "ctKwh": 12.5, "confidence": 0.95 },
            { "start": "2026-12-08T17:26:15.791Z", "end": "2026-12-08T17:41:15.791Z", "ctKwh": 13, "confidence": 0.95 },
            { "start": "2026-12-08T17:41:15.791Z", "end": "2026-12-08T17:56:15.791Z", "ctKwh": 11, "confidence": 0.95 }
        ] })
    );
    for k in ["actual", "pastForecast", "solar", "consumption", "vrmSolar"] {
        assert_eq!(r[k], json!([]), "{k}");
    }
    assert_eq!(r["dailyTotals"], Value::Null);
    assert_eq!(r["pv"], json!({ "resolution": "15min", "slots": [] }));
    assert_eq!(r["load"], json!({ "resolution": "1h", "slots": [] }));
    let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["ok", "meta", "price", "pv", "rawPv", "load", "actual", "pastForecast", "dailyTotals", "solar", "consumption", "vrmSolar"]
    );
    // Ohne Day-Ahead: leere Preis-Abschnitte
    let b2 = build(mock_cfg(), NOW, None, None, false, Value::Null);
    assert_eq!(b2.rt.build_forecast_response().await["price"]["slots"], json!([]));
}

#[tokio::test]
async fn pv_und_last_aus_dem_zustand_wie_aufnahme() {
    let b = build(mock_cfg(), NOW, None, None, false, epex(NOW));
    {
        let mut st = lock(&b.rt.state);
        st["load"]["data"] = json!([
            { "ts_utc": "2026-12-08T17:11:15.791Z", "power_w": 850, "confidence": 0.5 },
            { "ts_utc": "2026-12-08T18:11:15.791Z", "power_w": 920, "confidence": 0.5 }
        ]);
        st["pv"]["data"] = json!([
            { "ts": "2026-12-08T17:11:15.791Z", "powerW": 3500, "confidence": 0.7 },
            { "ts": "2026-12-08T17:26:15.791Z", "powerW": 3200, "confidence": 0.65 }
        ]);
        st["pv"]["model"] = json!("pvlib");
    }
    let r = b.rt.build_forecast_response().await;
    assert_eq!(
        r["load"]["slots"],
        json!([
            { "start": "2026-12-08T17:11:15.791Z", "end": "2026-12-08T18:11:15.791Z", "powerW": 850, "confidence": 0.5 },
            { "start": "2026-12-08T18:11:15.791Z", "end": "2026-12-08T19:11:15.791Z", "powerW": 920, "confidence": 0.5 }
        ])
    );
    assert_eq!(r["consumption"], json!([{ "ts": 1_796_749_875_791_i64, "w": 850 }, { "ts": 1_796_753_475_791_i64, "w": 920 }]));
    assert_eq!(
        r["pv"]["slots"],
        json!([
            { "start": "2026-12-08T17:11:15.791Z", "end": "2026-12-08T17:26:15.791Z", "powerW": 3500, "confidence": 0.7 },
            { "start": "2026-12-08T17:26:15.791Z", "end": "2026-12-08T17:41:15.791Z", "powerW": 3200, "confidence": 0.65 }
        ])
    );
    assert_eq!(r["rawPv"], r["pv"]);
    assert_eq!(r["solar"], json!([{ "ts": 1_796_749_875_791_i64, "w": 3500 }, { "ts": 1_796_750_775_791_i64, "w": 3200 }]));
    assert_eq!(r["meta"]["pvModel"], "pvlib");
    // Port ForecastSource: dieselben Abschnitte
    let pv = b.rt.slots(dvhub_core::ports::ForecastKind::Pv, NOW, NOW + 3_600_000);
    assert_eq!(pv.len(), 2);
    assert_eq!(
        (pv[0].ts_ms, pv[0].end_ts_ms, pv[0].w, pv[0].source.as_str(), pv[0].confidence),
        (NOW, NOW + 900_000, 3500.0, "pvlib", Some(0.7))
    );
    let load = b.rt.slots(dvhub_core::ports::ForecastKind::Load, NOW, NOW + 1);
    assert_eq!((load.len(), load[0].end_ts_ms, load[0].w), (1, NOW + 3_600_000, 850.0));
}

#[tokio::test]
async fn lizenz_kappung_wie_node() {
    let set = |b: &Built| {
        lock(&b.rt.state)["pv"]["data"] = json!([
            { "ts": "2026-12-08T17:11:15.791Z", "powerW": 12000, "confidence": 0.7 },
            { "ts": "2026-12-08T17:26:15.791Z", "powerW": 4000, "confidence": 0.6 }
        ]);
    };
    let b = build(mock_cfg(), NOW, None, Some(10.0), false, epex(NOW));
    set(&b);
    let r = b.rt.build_forecast_response().await;
    assert_eq!(r["meta"]["pvCapKwp"], 10.0);
    assert_eq!((r["pv"]["slots"][0]["powerW"].as_f64(), r["pv"]["slots"][1]["powerW"].as_f64()), (Some(10000.0), Some(4000.0)));
    assert_eq!(r["rawPv"]["slots"][0]["powerW"].as_f64(), Some(10000.0));
    assert_eq!(r["solar"][0]["w"].as_f64(), Some(10000.0));
    let b = build(mock_cfg(), NOW, None, None, false, epex(NOW));
    set(&b);
    let r = b.rt.build_forecast_response().await;
    assert_eq!((r["meta"]["pvCapKwp"].clone(), r["pv"]["slots"][0]["powerW"].clone()), (Value::Null, json!(12000)));
    // getCapKwp: Stufe max_kwp, Anlage passt (nur volle kWp) → ihre Größe; keine Stufe → keine Kappung
    assert_eq!(cap_kwp(Some((30.0, 30.9))), Some(30.9));
    assert_eq!(cap_kwp(Some((30.0, 31.0))), Some(30.0));
    assert_eq!(cap_kwp(Some((30.0, 0.0))), Some(30.0));
    assert_eq!(cap_kwp(Some((0.0, 10.0))), None);
    assert_eq!(cap_kwp(None), None);
}

#[test]
fn vergangene_prognose_ein_modell() {
    let base = 1_781_344_800_000_i64; // 2026-06-13T10:00Z
    let mut rows = Vec::new();
    for h in 0..6 {
        rows.push(json!({ "ts_utc": dvhub_forecast::js::iso(base + h * 3_600_000), "power_w": 6000 + h * 100, "model": "vrm" }));
    }
    for s in 0..12 {
        rows.push(json!({ "ts_utc": dvhub_forecast::js::iso(base + s * 1_800_000 + 1_800_000), "power_w": 0, "model": "solcast" }));
    }
    let p = past_forecast(&rows);
    assert_eq!(p.len(), 6);
    assert_eq!(p[0], json!({ "start": "2026-06-13T10:00:00.000Z", "powerW": 6000, "model": "vrm" }));
    assert_eq!(p[5]["powerW"], 6500);
    // Nacht: alles 0 → mehr Zeilen gewinnen
    let base = 1_781_308_800_000_i64; // 2026-06-13T00:00Z
    let mut rows = Vec::new();
    for s in 0..12 {
        rows.push(json!({ "ts_utc": dvhub_forecast::js::iso(base + s * 1_800_000), "power_w": 0, "model": "solcast" }));
    }
    for h in 0..3 {
        rows.push(json!({ "ts_utc": dvhub_forecast::js::iso(base + h * 3_600_000), "power_w": 0, "model": "vrm" }));
    }
    let p = past_forecast(&rows);
    assert_eq!(p.len(), 12);
    assert!(p.iter().all(|r| r["model"] == "solcast"));
    // Gleichstand → Vertrauensrang; mehrere Zeilen je Zeitpunkt → jüngstes created_at
    let rows = vec![
        json!({ "ts_utc": "2026-06-13T10:00:00Z", "power_w": 5, "model": "pvnode", "created_at": "b" }),
        json!({ "ts_utc": "2026-06-13T10:00:00Z", "power_w": 7, "model": "pvnode", "created_at": "c" }),
        json!({ "ts_utc": "2026-06-13T10:00:00Z", "power_w": 9, "model": "solcast" }),
        json!({ "ts_utc": "2026-06-13T10:15:00Z", "power_w": 9, "model": "solcast" }),
        json!({ "ts_utc": "2026-06-13T10:15:00Z", "power_w": 1, "model": "pvnode", "created_at": "a" }),
    ];
    let p = past_forecast(&rows);
    assert_eq!(
        p,
        vec![
            json!({ "start": "2026-06-13T10:00:00.000Z", "powerW": 7, "model": "pvnode" }),
            json!({ "start": "2026-06-13T10:15:00.000Z", "powerW": 1, "model": "pvnode" })
        ],
        "pvnode: 3 Werte > 0 gegen 2; je Zeitpunkt das jüngste created_at"
    );
    let rows = vec![
        json!({ "ts_utc": "2026-06-13T10:00:00Z", "power_w": 5, "model": "pvnode" }),
        json!({ "ts_utc": "2026-06-13T10:00:00Z", "power_w": 9, "model": "combined" }),
    ];
    assert_eq!(past_forecast(&rows)[0]["model"], "combined", "Gleichstand → Vertrauensrang");
}

/// N2 (Feld 19.11.): vor `forecast.start()` keine Fehlerzeile, kein Spiegel-Write; danach historische Prognose da.
#[tokio::test]
async fn n2_vor_und_nach_dem_start_des_speichers() {
    let db: Arc<FnSql> = Arc::new(FnSql {
        f: Box::new(|sql| {
            if sql.contains("FROM vrm_forecasts") && sql.contains("solar_yield") && !sql.contains("GROUP BY") {
                return vec![json!({ "ts_utc": dvhub_forecast::js::iso(NOW + 3_600_000), "value_w": 1500 })];
            }
            if sql.contains("FROM pv_forecasts") {
                return vec![json!({ "ts_utc": dvhub_forecast::js::iso(NOW - 3_600_000), "power_w": 1200, "model": "vrm" })];
            }
            Vec::new()
        }),
        calls: Mutex::new(Vec::new()),
    });
    let mut cfg = mock_cfg();
    cfg["telemetry"] = json!({ "historyImport": { "vrmToken": "tok" } });
    let b = build(cfg, NOW, Some(db.clone()), None, true, epex(NOW));
    let bad =
        |b: &Built| events(b).into_iter().filter(|e| e == "forecast_historic_query_error" || e == "vrm_forecast_persist_error").count();
    let r = b.rt.build_forecast_response().await;
    assert_eq!(bad(&b), 0);
    assert_eq!(r["pastForecast"], json!([]));
    assert_eq!(r["vrmSolar"], json!([{ "ts": NOW + 3_600_000, "w": 1500 }]));
    assert!(!db.calls.lock().unwrap().iter().any(|s| s.contains("INSERT INTO pv_forecasts")), "kein Spiegel ohne Pool");
    assert_eq!(
        r["dailyTotals"],
        json!({ "today": { "pvKwh": 0, "loadKwh": 0, "pvSlots": 0, "loadSlots": 0 },
                "tomorrow": { "pvKwh": 0, "loadKwh": 0, "pvSlots": 0, "loadSlots": 0 } })
    );
    b.rt.store.ensure_schema(db.clone()).await.unwrap();
    let r = b.rt.build_forecast_response().await;
    assert_eq!(bad(&b), 0);
    assert_eq!(r["pastForecast"], json!([{ "start": dvhub_forecast::js::iso(NOW - 3_600_000), "powerW": 1200, "model": "vrm" }]));
    assert!(db.calls.lock().unwrap().iter().any(|s| s.contains("INSERT INTO pv_forecasts")), "VRM-Spiegel nach dem Start");
}

#[tokio::test]
async fn kaltstart_der_lastprognose_in_meta() {
    let b = build(mock_cfg(), NOW, None, None, false, epex(NOW));
    assert_eq!(b.rt.build_forecast_response().await["meta"]["loadColdStart"], Value::Null);
    let _ = b.rt.load.run_forecast().await;
    let m = b.rt.build_forecast_response().await["meta"].clone();
    assert_eq!(m["loadColdStart"], json!({ "defaultPowerW": 800, "hoursWithData": null }));
    assert_eq!(m["loadModel"], "naive_constant");
}

#[tokio::test]
async fn ghi_nachholen_ohne_speicher_und_ohne_ort() {
    let b = build(mock_cfg(), NOW, None, None, false, epex(NOW));
    assert_eq!(b.rt.run_opportunistic_ghi_backfill().await, Value::Null, "Speicher nicht bereit");
    let db: Arc<FnSql> = Arc::new(FnSql { f: Box::new(|_| Vec::new()), calls: Mutex::new(Vec::new()) });
    let b = build(json!({}), NOW, Some(db.clone()), None, false, Value::Null);
    b.rt.store.ensure_schema(db.clone()).await.unwrap();
    assert_eq!(b.rt.run_opportunistic_ghi_backfill().await, Value::Null, "kein Ort");
    assert!(!db.calls.lock().unwrap().iter().any(|s| s.contains("MIN(slot_start_utc)")));
    // Ort da, keine PV-Messung → null
    let b = build(mock_cfg(), NOW, Some(db.clone()), None, false, Value::Null);
    b.rt.store.ensure_schema(db.clone()).await.unwrap();
    assert_eq!(b.rt.run_opportunistic_ghi_backfill().await, Value::Null);
    assert!(db.calls.lock().unwrap().iter().any(|s| s.contains("MIN(slot_start_utc)")));
}

// ---------------------------------------------------------------- Routen

fn ctx(cfg: Value) -> (Ctx, std::path::PathBuf) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p13-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg.clone();
    c.raw_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(NOW)), Paths::for_tests(dir.clone()));
    ctx.ports.config_writer.install(Arc::new(DateiSchreiber));
    (ctx, dir)
}

/// Stellvertreter für den `dvhub-api`-Speicherweg (`ConfigWriter`): speichern, neu laden, veröffentlichen.
struct DateiSchreiber;
#[async_trait::async_trait]
impl dvhub_core::ports::ConfigWriter for DateiSchreiber {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        let prev = ctx.config.current();
        let loaded = dvhub_config::save_config_file_with(&prev.path, &next, ctx.clock.now_ms(), dvhub_config::SaveOptions::default())
            .map_err(|e| e.to_string())?;
        ctx.config.publish(loaded);
        Ok(json!({ "ok": true }))
    }
}

fn with_runtime(c: &Ctx, fetch: Arc<ScriptedFetch>) -> Arc<ForecastRuntime> {
    let hooks = Hooks { epex_data: Arc::new(move || epex(NOW)), ..Hooks::default() };
    let rt = ForecastRuntime::new(Env::from_ctx(c), Arc::new(|| None), fetch, 1, Arc::new(NumericSiteOnly), hooks);
    install(c, Arc::clone(&rt));
    rt
}

fn no_net() -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url)))))
}

async fn call(c: &Ctx, m: Method, uri: &str, body: Option<&str>) -> (StatusCode, Value) {
    let path = uri.split('?').next().unwrap();
    let defs = dvhub_forecast::routes(c);
    let def = defs.iter().find(|d| d.meta.method == m && d.meta.path.as_str() == path).unwrap_or_else(|| panic!("Route {path}"));
    let req = http::Request::builder().method(m).uri(uri).body(axum::body::Body::from(body.unwrap_or("").to_string())).unwrap();
    let r = def.handler.call(req, c.clone()).await;
    let s = r.status();
    let b = to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[test]
fn routen_wie_schema() {
    let (c, _) = ctx(json!({}));
    let schema: Value =
        serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/routes.json")).unwrap()).unwrap();
    let mut want: Vec<(String, String, Value)> = schema["routes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["package"] == "P13")
        .map(|r| (r["method"].as_str().unwrap().to_string(), r["path"].as_str().unwrap().to_string(), r["lanGroup"].clone()))
        .collect();
    let mut got: Vec<(String, String, Value)> = dvhub_forecast::routes(&c)
        .iter()
        .map(|d| {
            assert_eq!(d.meta.auth, dvhub_core::AuthClass::LanOrToken);
            (d.meta.method.to_string(), d.meta.path.as_str().to_string(), d.meta.lan_group.map_or(Value::Null, |g| json!(g)))
        })
        .collect();
    want.sort_by_key(|w| (w.0.clone(), w.1.clone()));
    got.sort_by_key(|w| (w.0.clone(), w.1.clone()));
    assert_eq!(got, want);
    assert_eq!(got.len(), 16);
}

#[tokio::test]
async fn forecast_und_inspektor_fenster() {
    let (c, _) = ctx(mock_cfg());
    with_runtime(&c, no_net());
    let (s, b) = call(&c, Method::GET, "/api/forecast", None).await;
    assert_eq!((s, b["ok"].clone(), b["price"]["slots"].as_array().unwrap().len()), (StatusCode::OK, json!(true), 3));
    for q in [
        "",
        "?from=2026-12-01T00:00:00Z",
        "?from=x&to=2026-12-02T00:00:00Z",
        "?from=2026-12-02T00:00:00Z&to=2026-12-01T00:00:00Z",
        "?from=2026-12-01T00:00:00Z&to=2026-12-08T00:00:01Z",
    ] {
        for p in ["/api/forecast/inspector/pv-providers", "/api/forecast/inspector/load"] {
            let (s, b) = call(&c, Method::GET, &format!("{p}{q}"), None).await;
            assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "invalid_window" })), "{p}{q}");
        }
    }
    // genau 7 Tage ist erlaubt; ohne Speicher meldet der Inspektor selbst (200 wie Node: `{ok:true, ...payload}`)
    let (s, b) = call(&c, Method::GET, "/api/forecast/inspector/load?from=2026-12-01T00:00:00Z&to=2026-12-08T00:00:00Z", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["error"], "query_failed", "Speicher ohne Pool wirft → Inspektor meldet query_failed");
    let keys: Vec<&String> = b.as_object().unwrap().keys().collect();
    assert_eq!(keys[0], "ok", "ok bleibt vorn");
}

#[tokio::test]
async fn ghi_abdeckung_nachholen_refresh_kontingent() {
    let (c, _) = ctx(mock_cfg());
    let rt = with_runtime(&c, no_net());
    let (s, b) = call(&c, Method::GET, "/api/forecast/ghi-coverage", None).await;
    assert_eq!((s, b), (StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "error": "ghi_coverage_failed" })));
    assert!(c.events.recent(20).iter().any(|e| e.event == "ghi_coverage_error"));
    let (s, b) = call(&c, Method::POST, "/api/forecast/ghi-backfill", None).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "result": null })));
    let (s, b) = call(&c, Method::POST, "/api/forecast/refresh", None).await;
    assert_eq!((s, b), (StatusCode::ACCEPTED, json!({ "ok": true, "message": "Forecast refresh started" })));
    let (s, b) = call(&c, Method::GET, "/api/forecast/pvnode/quota", None).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "ohne Speicher wirft getUsed wie Node");
    assert_eq!(b, json!({ "error": "Cannot read properties of null (reading 'query')" }));
    // mit Speicher: Zählerstand
    let db = RecordSql::with(vec![("pvnode_quota", vec![json!({ "calls_used": 7 })])]);
    rt.store.ensure_schema(db).await.unwrap();
    let (s, b) = call(&c, Method::GET, "/api/forecast/pvnode/quota", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["used"], 7);
}

#[tokio::test]
async fn nowcast_vergleich() {
    let (c, _) = ctx(mock_cfg());
    with_runtime(&c, no_net());
    let (s, b) = call(&c, Method::GET, "/api/forecast/nowcast-track?days=2", None).await;
    // Ohne Speicher: die Tagesauswertung liefert ihre Leer-Antwort, die Historie wirft → 500
    assert_eq!((s, b), (StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "error": "nowcast_track_failed" })));
    assert_eq!(nowcast_days(None), 7);
    assert_eq!(nowcast_days(Some("abc")), 7);
    assert_eq!(nowcast_days(Some("0")), 7);
    assert_eq!(nowcast_days(Some("50")), 30);
    assert_eq!(nowcast_days(Some("-3")), 1);
    assert_eq!(nowcast_days(Some(" 5x")), 5);
    assert_eq!(nowcast_days(Some("2.9")), 2);
    assert_eq!(parse_int("+12"), Some(12.0));
    assert_eq!(parse_int("-"), None);
}

#[tokio::test]
async fn solcast_zugang_lesen_speichern_probe() {
    let (c, dir) = ctx(json!({ "forecast": { "solcast": { "apiKey": "geheim", "siteId": "s-1", "enabled": false } } }));
    let fetch = Arc::new(ScriptedFetch::new(|r, _| {
        if r.url.contains("/rooftop_sites/s-1/forecasts") {
            return Ok(FResponse::json(
                200,
                &json!({ "forecasts": [{ "pv_estimate": 1.2345, "period_end": "2026-12-08T18:00:00.0000000Z", "period": "PT30M" }] }),
            ));
        }
        Err(FetchError::Network(String::new()))
    }));
    with_runtime(&c, fetch.clone());
    let (s, b) = call(&c, Method::GET, "/api/forecast/providers/solcast", None).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "enabled": false, "apiKey": "***", "siteId": "s-1" })));
    // Probe: gespeicherter Schlüssel ('***'), Ratenbremse 5/min
    for i in 0..5 {
        let (s, b) = call(&c, Method::POST, "/api/forecast/providers/solcast/probe", Some(r#"{"apiKey":"***"}"#)).await;
        assert_eq!(s, StatusCode::OK, "Probe {i}: {b}");
        assert_eq!(b["sample"]["watts"], 1235);
    }
    assert_eq!(fetch.calls()[0].headers.iter().find(|h| h.0 == "Authorization").map(|h| h.1.as_str()), Some("Bearer geheim"));
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/solcast/probe", None).await;
    assert_eq!((s, b), (StatusCode::TOO_MANY_REQUESTS, json!({ "ok": false, "error": "rate_limited", "retry_after_s": 60 })));
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/solcast/probe", Some(r#"{"apiKey":"x","siteId":""}"#)).await;
    assert_eq!(s, StatusCode::OK, "Body-Schlüssel, gespeicherte Site: {b}");
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/solcast/probe", Some("{kaputt")).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "invalid json" })));
    // Speichern: '***' behält den Schlüssel, enabled fehlt → bisheriger Wert (false bleibt false)
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/solcast", Some(r#"{"apiKey":"***","siteId":"s-2"}"#)).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true })));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    // (`enabledHonored` und Umschreiben von `enabled` macht das Laden der Konfig selbst, wie Node `saveConfigFile`)
    assert_eq!(
        (saved["forecast"]["solcast"]["apiKey"].clone(), saved["forecast"]["solcast"]["siteId"].clone()),
        (json!("geheim"), json!("s-2"))
    );
    assert_eq!(c.config.current().raw_config["forecast"]["solcast"]["siteId"], "s-2", "neu geladen und veröffentlicht");
    let ev = c.events.recent(50).into_iter().find(|e| e.event == "solcast_saved").unwrap();
    assert_eq!(ev.details["apiKeySet"], true);
    // Leerer Schlüssel löscht; enabled true
    let (s, _) = call(&c, Method::POST, "/api/forecast/providers/solcast", Some(r#"{"apiKey":"","enabled":1}"#)).await;
    assert_eq!(s, StatusCode::OK);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["forecast"]["solcast"], json!({ "enabledHonored": true, "siteId": "", "enabled": true }));
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/solcast", Some("5")).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "object required" })));
    // Erstes Speichern ohne Vorwert: enabled fehlt → an
    let (c2, dir2) = ctx(json!({}));
    with_runtime(&c2, no_net());
    let (s, _) = call(&c2, Method::POST, "/api/forecast/providers/solcast", Some(r#"{"apiKey":"k","siteId":null}"#)).await;
    assert_eq!(s, StatusCode::OK);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir2.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["forecast"]["solcast"], json!({ "enabled": true, "siteId": "", "apiKey": "k", "enabledHonored": true }));
    let (s, b) = call(&c2, Method::POST, "/api/forecast/providers/solcast/probe", Some("{}")).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "missing_credentials" })));
}

#[tokio::test]
async fn pvnode_zugang_lesen_speichern_probe() {
    let cfg = json!({
        "forecast": { "pvnode": { "apiKey": "pk", "plan": "plus", "nowcastEnabled": false, "forecastDays": 3 }, "location": { "latitude": 50.1, "longitude": 8.2 } },
        "userEnergyPricing": { "pvPlants": [
            { "id": "a", "kwp": 9, "commissionedAt": "2020-01-01", "tiltDeg": 25, "azimuthDeg": 0 },
            { "id": "b", "kwp": 18, "commissionedAt": "2020-01-01", "tiltDeg": 40, "azimuthDeg": 180 },
            { "id": "c", "kwp": 18, "commissionedAt": "2020-01-01", "tiltDeg": 60, "azimuthDeg": 170 }
        ] }
    });
    let (c, dir) = ctx(cfg);
    let fetch = Arc::new(ScriptedFetch::new(|_, _| Ok(FResponse::json(200, &json!({ "values": [] })))));
    with_runtime(&c, fetch.clone());
    let (s, b) = call(&c, Method::GET, "/api/forecast/providers/pvnode", None).await;
    assert_eq!(
        (s, b),
        (
            StatusCode::OK,
            json!({ "ok": true, "enabled": true, "apiKey": "***", "plan": "plus", "siteId": "", "forecastDays": 3, "nowcastEnabled": true })
        )
    );
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/pvnode/probe", Some("{}")).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "ok": true, "sample": null })));
    let url = fetch.calls()[0].url.clone();
    // größte Anlage zuerst (b vor c bei Gleichstand), Ort aus forecast.location
    let body = fetch.calls()[0].body.clone().unwrap_or_default();
    assert!(body.contains("50.1") && body.contains("8.2"), "{url} {body}");
    assert!(format!("{url} {body}").contains("40") && !format!("{url} {body}").contains("170"), "{url} {body}");
    // Speichern
    let (s, _) = call(
        &c,
        Method::POST,
        "/api/forecast/providers/pvnode",
        Some(r#"{"apiKey":"***","plan":"PLUS","siteId":"  s9 ","forecastDays":"9.7"}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["forecast"]["pvnode"], json!({ "apiKey": "pk", "plan": "plus", "forecastDays": 7, "siteId": "s9" }));
    let (s, _) = call(&c, Method::POST, "/api/forecast/providers/pvnode", Some(r#"{"apiKey":"","plan":"gold","forecastDays":""}"#)).await;
    assert_eq!(s, StatusCode::OK);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["forecast"]["pvnode"], json!({ "plan": "free" }));
    let ev = c.events.recent(50).into_iter().rfind(|e| e.event == "pvnode_saved").unwrap();
    assert_eq!((ev.details["forecastDays"].clone(), ev.details["nowcastIncluded"].clone()), (json!("default"), json!(false)));
    let (s, b) = call(&c, Method::POST, "/api/forecast/providers/pvnode/probe", Some("{}")).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "ok": false, "error": "missing_apikey" })));
}

#[tokio::test]
async fn eos_probe() {
    let (c, _) = ctx(json!({ "optimizer": { "eosProxy": { "url": "http://127.0.0.1:1" } } }));
    let fetch = Arc::new(ScriptedFetch::new(|r, n| {
        assert_eq!(r.url, "http://127.0.0.1:1/v1/prediction/series?key=pvforecast_ac_power");
        match n {
            1 => Ok(FResponse::json(
                200,
                &json!({ "data": { "2026-12-08T16:00:00Z": 10, "kaputt": 3, "2026-12-08T18:00:00Z": 1234.6, "2026-12-08T19:00:00Z": "x" } }),
            )),
            2 => Ok(FResponse::new(500, "")),
            3 => Ok(FResponse::new(200, "{")),
            _ => Err(FetchError::Network(String::new())),
        }
    }));
    with_runtime(&c, fetch);
    let p = "/api/forecast/providers/eos-akkudoktor/probe";
    let (s, b) = call(&c, Method::POST, p, None).await;
    assert_eq!(
        (s, b),
        (
            StatusCode::OK,
            json!({ "ok": true, "provider": "eos-akkudoktor", "slotCount": 2, "sample": { "ts": "2026-12-08T18:00:00Z", "watts": 1235 } })
        )
    );
    let (s, b) = call(&c, Method::POST, p, None).await;
    assert_eq!((s, b), (StatusCode::BAD_GATEWAY, json!({ "ok": false, "error": "eos_http_500" })));
    let (s, b) = call(&c, Method::POST, p, None).await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    assert!(b["error"].as_str().unwrap().contains("JSON"), "{b}");
    let (s, b) = call(&c, Method::POST, p, None).await;
    assert_eq!((s, b), (StatusCode::BAD_GATEWAY, json!({ "ok": false, "error": "fetch failed" })));
}

#[tokio::test]
async fn genauigkeit_nachholen() {
    let (c, _) = ctx(mock_cfg());
    with_runtime(&c, no_net());
    let (s, b) = call(&c, Method::POST, "/api/admin/accuracy-backfill", Some(r#"{"days":3}"#)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["days"], 3);
    let dates: Vec<&str> = b["results"].as_array().unwrap().iter().map(|r| r["date"].as_str().unwrap()).collect();
    assert_eq!(dates, ["2026-12-05", "2026-12-06", "2026-12-07"]);
    // Abweichung von Node: ein Ablage-Fehler zählt nicht als erledigter Tag und überschreibt
    // keine vorhandenen Tageswerte mit NULL.
    assert!(b["results"].as_array().unwrap().iter().all(|r| r["ok"] == false), "{b}");
    let ev = c.events.recent(50).into_iter().find(|e| e.event == "accuracy_backfill_done").unwrap();
    assert_eq!((ev.details["actor"].clone(), ev.details["okCount"].clone()), (json!("admin"), json!(0)));
    let (_, b) = call(&c, Method::POST, "/api/admin/accuracy-backfill", None).await;
    assert_eq!((b["days"].clone(), b["results"].as_array().unwrap().len()), (json!(14), 14));
    let (_, b) = call(&c, Method::POST, "/api/admin/accuracy-backfill", Some(r#"{"days":99}"#)).await;
    assert_eq!(b["days"], 30);
    let (s, b) = call(&c, Method::POST, "/api/admin/accuracy-backfill", Some("null")).await;
    assert_eq!((s, b), (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Cannot read properties of null (reading 'days')" })));
    let (s, b) = call(&c, Method::POST, "/api/admin/accuracy-backfill", Some(&"x".repeat(5000))).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({ "error": "invalid_json_body" })));
    // Kommazahl: setUTCDate schneidet ab (über den Monatsanfang)
    let jan1 = 1_798_761_600_000_i64; // 2027-01-01T00:00Z
    assert_eq!(backfill_date(jan1, 2.5), "2026-12-30");
    assert_eq!(backfill_date(jan1, 1.5), "2026-12-31");
    assert_eq!(backfill_date(NOW, 2.5), "2026-12-05");
    assert_eq!(backfill_date(NOW, 1.0), "2026-12-07");
}

#[test]
fn ratenbremse_je_anbieter_und_schluessel() {
    let mut rl = ProviderRateLimit::default();
    for _ in 0..5 {
        assert!(rl.check("solcast", "a", 0).is_ok());
    }
    assert_eq!(rl.check("solcast", "a", 1_500), Err(59));
    assert!(rl.check("pvnode", "a", 1_500).is_ok(), "anderer Anbieter");
    assert!(rl.check("solcast", "b", 1_500).is_ok(), "anderer Schlüssel");
    assert_eq!(rl.check("solcast", "a", 60_000), Err(0), "Fenster gilt bis > 60 s (Node: ceil(0/1000) = 0)");
    assert!(rl.check("solcast", "a", 60_001).is_ok());
}

#[tokio::test]
async fn speichern_ueber_den_port_config_writer() {
    // Ohne `dvhub-api`-Schreiber: Speichern scheitert wie ein Node-Speicherfehler (500 „save failed“, `*_save_error`)
    let (c, dir) = ctx(json!({ "forecast": { "pvnode": { "plan": "free" } } }));
    c.ports.config_writer.install(Arc::new(dvhub_core::ports::NoConfigWriter));
    with_runtime(&c, no_net());
    for (route, body, ev) in [
        ("/api/forecast/providers/solcast", r#"{"apiKey":"k"}"#, "solcast_save_error"),
        ("/api/forecast/providers/pvnode", r#"{"apiKey":"k","plan":"free"}"#, "pvnode_save_error"),
    ] {
        let (s, b) = call(&c, Method::POST, route, Some(body)).await;
        assert_eq!((s, b), (StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "error": "save failed" })), "{route}");
        let e = c.events.recent(50).into_iter().rfind(|e| e.event == ev).unwrap();
        assert_eq!(e.details["error"], "config writer not wired (P15)");
        assert_eq!(e.severity, dvhub_core::Severity::Error);
    }
    assert!(!dir.join("config.json").exists(), "nichts selbst geschrieben");
    // Der eingesetzte Schreiber bekommt die ganze nächste Konfig (Node `saveAndApplyConfig(next)`)
    struct Merker(std::sync::Mutex<Vec<Value>>);
    #[async_trait::async_trait]
    impl dvhub_core::ports::ConfigWriter for Merker {
        async fn save_and_apply(&self, _c: &Ctx, next: Value) -> Result<Value, String> {
            self.0.lock().unwrap().push(next);
            Ok(json!({ "ok": true, "changedPaths": [] }))
        }
    }
    let m = Arc::new(Merker(std::sync::Mutex::new(Vec::new())));
    c.ports.config_writer.install(m.clone());
    let (s, _) = call(&c, Method::POST, "/api/forecast/providers/pvnode", Some(r#"{"apiKey":"k","plan":"plus","siteId":"7"}"#)).await;
    assert_eq!(s, StatusCode::OK);
    let got = m.0.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["forecast"]["pvnode"], json!({ "plan": "plus", "apiKey": "k", "siteId": "7" }));
}

#[test]
fn protokoll_stufe_aus_dem_namen_wie_node() {
    use dvhub_core::Severity;
    use dvhub_forecast::env::infer_log_level as l;
    assert_eq!(l("solcast_save_error"), Severity::Error);
    assert_eq!(l("pvnode_fetch_failed"), Severity::Error);
    assert_eq!(l("snapshots_recovery_skip_no_forecast_service"), Severity::Info, "skip ≠ skipped");
    assert_eq!(l("pvnode_skipped_quota_exhausted"), Severity::Warn);
    assert_eq!(l("forecast_STALE"), Severity::Warn);
    assert_eq!(l("errors_seen"), Severity::Info, "nur ganze Wortteile");
    let (c, _) = ctx(json!({}));
    dvhub_forecast::env::Env::from_ctx(&c).log("x_error", json!({}));
    assert_eq!(c.events.recent(1)[0].severity, Severity::Error);
}

/// Verbrauch „heute/morgen“ (Kachel im Leitstand): nur was in diesem Prozess als eigene Prognose ausgeliefert wurde; die
/// VRM-Summe nur, wenn VRM auch die Reihe liefert.
struct Anlage {
    sql: FnSql,
    fail: Arc<AtomicBool>,
    /// Was während der Nachtkorrektur als Lastreihe veröffentlicht ist.
    spy: Spy,
    uhr: Arc<AtomicI64>,
    /// Die Uhr springt während der Abfrage der VRM-Tagessummen hierher (0 = nicht).
    sprung: Arc<AtomicI64>,
}

type Spy = Arc<Mutex<(Option<SharedState>, Vec<Value>)>>;

#[async_trait::async_trait]
impl Sql for Anlage {
    async fn query(&self, sql: &str, p: &[Value]) -> DbResult<Rows> {
        if self.fail.load(Ordering::SeqCst) && sql.contains("day_of_week") {
            return Err(DbError::msg("weg"));
        }
        if sql.contains("night_date") {
            let mut spy = self.spy.lock().unwrap();
            if let Some(state) = spy.0.clone() {
                spy.1.push(lock(&state)["load"]["data"].clone());
            }
        }
        let t = self.sprung.load(Ordering::SeqCst);
        if t != 0 && sql.contains("GROUP BY") && sql.contains("vrm_forecasts") {
            self.uhr.store(t, Ordering::SeqCst);
        }
        self.sql.query(sql, p).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.sql.batch(sql).await
    }
}

struct Lauf {
    rt: Arc<ForecastRuntime>,
    uhr: Arc<AtomicI64>,
    fail: Arc<AtomicBool>,
    spy: Spy,
    sprung: Arc<AtomicI64>,
}

impl Lauf {
    /// `history`: Messwerte für eine eigene Prognose; `vrm`: VRM eingerichtet; `night_w`: gemessene Nachtlast.
    async fn neu(cfg: Value, history: bool, vrm: bool, night_w: Option<f64>) -> Self {
        let mut cfg = cfg;
        if vrm {
            cfg["telemetry"] = json!({ "historyImport": { "enabled": true, "vrmPortalId": "1", "vrmToken": "tok" } });
        }
        let fail = Arc::new(AtomicBool::new(false));
        let f = move |sql: &str| {
            if sql.contains("FROM vrm_forecasts") && sql.contains("GROUP BY") {
                let day = |d: &str, kwh: f64| json!({ "forecast_type": "consumption", "day_local": d, "kwh": kwh, "slots": 24 });
                return vec![day("2026-12-08", 64.6), day("2026-12-09", 70.2)];
            }
            if sql.contains("FROM vrm_forecasts") && vrm {
                return vec![json!({ "ts_utc": dvhub_forecast::js::iso(MITTERNACHT), "value_w": 2500 })];
            }
            if sql.contains("day_of_week") && history {
                return (0..7 * 24)
                    .map(|i| json!({ "day_of_week": i / 24, "hour_of_day": i % 24, "avg_power_w": 1000 + i % 24, "sample_count": 8 }))
                    .collect();
            }
            if sql.contains("night_date") {
                let Some(w) = night_w else { return Vec::new() };
                return [22, 23, 0, 1, 2, 3, 4, 5]
                    .iter()
                    .flat_map(|h| {
                        ["2026-12-05", "2026-12-06", "2026-12-07"]
                            .map(|d| json!({ "night_date": d, "h": h, "series_key": "load_power_w", "avg_w": w, "n": 4 }))
                    })
                    .collect();
            }
            if sql.contains("FROM load_forecasts") {
                // Ältere Läufe in der Datenbank zählen nicht.
                return (0..18)
                    .map(|h| {
                        json!({ "ts_utc": dvhub_forecast::js::iso(MITTERNACHT + h * 3_600_000), "power_w": 500, "model": "sql_weekday" })
                    })
                    .collect();
            }
            Vec::new()
        };
        let uhr = Arc::new(AtomicI64::new(NOW));
        let (spy, sprung): (Spy, _) = (Spy::default(), Arc::new(AtomicI64::new(0)));
        let db: Arc<dyn Sql> = Arc::new(Anlage {
            sql: FnSql { f: Box::new(f), calls: Mutex::new(Vec::new()) },
            fail: fail.clone(),
            spy: spy.clone(),
            uhr: uhr.clone(),
            sprung: sprung.clone(),
        });
        let (mut env, _) = test_env(cfg, NOW);
        let u = uhr.clone();
        env.now = Arc::new(move || u.load(Ordering::SeqCst));
        let pool = db.clone();
        let rt = ForecastRuntime::new(
            env,
            Arc::new(move || Some(pool.clone())),
            Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url))))),
            262_144,
            Arc::new(NumericSiteOnly),
            Hooks::default(),
        );
        rt.store.ensure_schema(db).await.unwrap();
        Self { rt, uhr, fail, spy, sprung }
    }

    async fn um(&self, t: i64) {
        self.uhr.store(t, Ordering::SeqCst);
        self.rt.load.run_forecast().await.unwrap();
    }

    /// Antwort „jetzt“ (`NOW`): `[heute, morgen]` als `(kWh oder None, Quelle)`.
    async fn verbrauch(&self) -> [(Option<f64>, Value); 2] {
        self.uhr.store(NOW, Ordering::SeqCst);
        let r = self.rt.build_forecast_response().await;
        ["today", "tomorrow"].map(|d| {
            let day = &r["dailyTotals"][d];
            let kwh = day["loadSlots"].as_f64().filter(|n| *n > 0.0).map(|_| day["loadKwh"].as_f64().unwrap());
            (kwh, r["meta"]["dailyLoadSource"][d].clone())
        })
    }
}

/// 07.12.2026 23:00 UTC = Mitternacht in Berlin; `NOW` ist 18:11 Uhr am 08.12.
const MITTERNACHT: i64 = 1_796_684_400_000;
const VOR_MITTERNACHT: i64 = MITTERNACHT - 1_800_000;
/// Σ(1000 + h) über 24 Stunden.
const GANZER_TAG: f64 = 24.28;

fn ohne_nachtkorrektur() -> Value {
    let mut cfg = mock_cfg();
    cfg["forecast"]["load"]["adaptiveNight"] = json!({ "enabled": false });
    cfg
}

#[tokio::test]
async fn nach_neustart_gibt_es_heute_keine_tagessumme() {
    let a = Lauf::neu(ohne_nachtkorrektur(), true, false, None).await;
    a.um(NOW).await;
    assert_eq!(a.verbrauch().await, [(None, Value::Null), (Some(GANZER_TAG), json!("dvhub"))]);
}

#[tokio::test]
async fn ganzer_tag_bleibt_auch_nach_gescheitertem_lauf() {
    let a = Lauf::neu(ohne_nachtkorrektur(), true, false, None).await;
    a.um(VOR_MITTERNACHT).await;
    let voll = [(Some(GANZER_TAG), json!("dvhub")), (Some(GANZER_TAG), json!("dvhub"))];
    assert_eq!(a.verbrauch().await, voll);
    a.fail.store(true, Ordering::SeqCst);
    a.um(NOW).await;
    assert_eq!(a.verbrauch().await, voll);
}

#[tokio::test]
async fn vrm_summe_nur_wenn_vrm_auch_die_reihe_liefert() {
    let a = Lauf::neu(ohne_nachtkorrektur(), false, true, None).await;
    a.um(NOW).await;
    assert_eq!(a.verbrauch().await, [(Some(64.6), json!("vrm")), (Some(70.2), json!("vrm"))]);
    // Standardlast (weder Messwerte noch VRM): keine Summe.
    let b = Lauf::neu(ohne_nachtkorrektur(), false, false, None).await;
    b.um(NOW).await;
    assert_eq!(b.verbrauch().await, [(None, Value::Null), (None, Value::Null)]);
}

#[tokio::test]
async fn tageslast_nimmt_die_eingestellte_zeitzone() {
    let mut cfg = ohne_nachtkorrektur();
    cfg["schedule"] = json!({ "timezone": "Europe/London" });
    let a = Lauf::neu(cfg, true, false, None).await;
    // 00:00 UTC ist in London Mitternacht, in Berlin schon 1 Uhr.
    a.um(MITTERNACHT + 3_600_000).await;
    assert_eq!(a.verbrauch().await[0], (Some(GANZER_TAG), json!("dvhub")));
}

#[tokio::test]
async fn tageslast_enthaelt_die_nachtkorrektur() {
    let a = Lauf::neu(mock_cfg(), true, false, Some(1600.0)).await;
    a.um(VOR_MITTERNACHT).await;
    let kwh = a.verbrauch().await[0].0.unwrap();
    assert!(kwh > GANZER_TAG + 1.0, "{kwh}");
}

#[tokio::test]
async fn reihe_und_tagessumme_erscheinen_erst_nach_der_nachtkorrektur() {
    let a = Lauf::neu(mock_cfg(), true, false, Some(1600.0)).await;
    a.spy.lock().unwrap().0 = Some(a.rt.state.clone());
    a.um(VOR_MITTERNACHT).await;
    let spy = a.spy.lock().unwrap();
    assert_eq!(spy.1.len(), 1);
    assert!(spy.1[0].as_array().is_none_or(Vec::is_empty), "unkorrigierte Reihe schon sichtbar");
}

#[tokio::test]
async fn pv_und_verbrauch_gelten_fuer_denselben_tag_auch_ueber_mitternacht() {
    let a = Lauf::neu(ohne_nachtkorrektur(), true, false, None).await;
    a.um(VOR_MITTERNACHT).await;
    a.sprung.store(NOW + 86_400_000, Ordering::SeqCst);
    assert_eq!(a.verbrauch().await[1], (Some(GANZER_TAG), json!("dvhub")));
}
