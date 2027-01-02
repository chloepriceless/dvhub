//! pvnode-Abruf: reine Funktionen gegen Golden-Vektoren, Abläufe wie die Node-Tests (404-Episoden, Wiederholung).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_forecast::pvnode_client as pc;
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

const M: &str = "services/forecast/pvnode-client.js";

#[test]
fn reine_funktionen_wie_node() {
    replay(M, "buildStrings", 5, |v| ok(Value::Array(pc::build_strings(arg(v, 0).unwrap_or(&Value::Null)))));
    replay(M, "clampForecastDays", 11, |v| {
        let fb = arg(v, 1).and_then(dvhub_vectors::as_f64).unwrap_or(2.0);
        ok(dvhub_forecast::js::jnum(pc::clamp_forecast_days(arg(v, 0), fb)))
    });
    // Abweichung von Node: pvnode stempelt das Ende der Viertelstunde, `ts_utc` ist ihr Beginn.
    for v in load(M, "extractValues") {
        let dvhub_vectors::Outcome::Returns(mut want) = v.outcome.clone() else { panic!("{}", v.src) };
        for r in want.as_array_mut().unwrap() {
            let end = dvhub_forecast::js::ts_of(r.get("ts_utc")).unwrap();
            r["ts_utc"] = dvhub_forecast::js::iso(end - 900_000).into();
        }
        let got = Value::Array(pc::extract_values(arg(&v, 0).unwrap_or(&Value::Null)));
        assert!(dvhub_vectors::same(&want, &got), "{}: soll {want} ist {got}", v.src);
    }
    replay(M, "localWallClockToUtcIso", 5, |v| {
        ok(pc::local_wall_clock_to_utc_iso(arg(v, 0), arg(v, 1).and_then(Value::as_str)).map_or(Value::Null, Value::String))
    });
    replay(M, "resolveLocation", 4, |v| ok(pc::resolve_location(arg(v, 0).unwrap()).unwrap_or(Value::Null)));
    replay(M, "resolvePlants", 12, |v| ok(Value::Array(pc::resolve_plants(arg(v, 0).unwrap()))));
}

fn not_found() -> Response {
    Response::json(404, &json!({ "detail": "Not Found" }))
}
fn ok_body() -> Response {
    Response::json(200, &json!({ "timezone": "UTC", "values": [{ "timestamp": "2026-11-19T12:00:00Z", "pv_power": 1000 }] }))
}

async fn client(
    cfg: Value,
    fetch: Arc<ScriptedFetch>,
) -> (Arc<pc::PvnodeClient>, Arc<std::sync::Mutex<Vec<(String, Value)>>>, Arc<RecordSql>) {
    let (env, logs) = test_env(cfg, 1_795_000_000_000);
    let sql = RecordSql::with(vec![]);
    let store = test_store(&env, Arc::clone(&sql)).await;
    let mut c = pc::PvnodeClient::new(env, fetch, store, None);
    c.retry_base_ms = 0;
    (Arc::new(c), logs, sql)
}

fn count(logs: &std::sync::Mutex<Vec<(String, Value)>>, e: &str) -> usize {
    logs.lock().unwrap().iter().filter(|(x, _)| x == e).count()
}

/// Node `pvnode-404-m23.test.js` Fall 1.
#[tokio::test]
async fn nicht_gefunden_eine_warnung_ohne_wiederholung() {
    let fetch = Arc::new(ScriptedFetch::new(|_, _| Ok(not_found())));
    let cfg = json!({ "forecast": { "pvnode": { "apiKey": "k", "siteId": "site-geloescht", "plan": "plus" } } });
    let (c, logs, _) = client(cfg, Arc::clone(&fetch)).await;
    assert_eq!(c.fetch_forecast().await.unwrap(), None);
    assert_eq!(fetch.calls().len(), 1, "404 nicht wiederholen");
    assert!(fetch.calls()[0].url.contains("/v2/forecast/site-geloescht?"));
    assert_eq!(fetch.calls()[0].method, "GET");
    c.fetch_forecast().await.unwrap();
    c.fetch_forecast().await.unwrap();
    assert_eq!(count(&logs, "pvnode_site_not_found"), 1);
    assert_eq!(count(&logs, "pvnode_error"), 0);
}

/// Node `pvnode-404-m23.test.js` Fall 2 (andere Site-ID → neue Episode; Erfolg).
#[tokio::test]
async fn nicht_gefunden_neue_episode() {
    let mode = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let m2 = Arc::clone(&mode);
    let fetch =
        Arc::new(ScriptedFetch::new(move |_, _| Ok(if m2.load(std::sync::atomic::Ordering::SeqCst) { ok_body() } else { not_found() })));
    let cfg = Arc::new(std::sync::Mutex::new(json!({ "forecast": { "pvnode": { "apiKey": "k", "siteId": "a", "plan": "plus" } } })));
    let (env, logs) = test_env(json!({}), 1_795_000_000_000);
    let c2 = Arc::clone(&cfg);
    let env = dvhub_forecast::env::Env { get_cfg: Arc::new(move || c2.lock().unwrap().clone()), ..env };
    let store = test_store(&env, RecordSql::with(vec![])).await;
    let mut c = pc::PvnodeClient::new(env, fetch, store, None);
    c.retry_base_ms = 0;
    c.fetch_forecast().await.unwrap();
    cfg.lock().unwrap()["forecast"]["pvnode"]["siteId"] = json!("b");
    c.fetch_forecast().await.unwrap();
    assert_eq!(count(&logs, "pvnode_site_not_found"), 2);
    mode.store(true, std::sync::atomic::Ordering::SeqCst);
    let pts = c.fetch_forecast().await.unwrap().unwrap();
    assert_eq!(pts, vec![json!({ "ts_utc": "2026-11-19T11:45:00.000Z", "power_w": 1000 })]);
    assert_eq!(count(&logs, "pvnode_ok"), 1);
}

/// Node-Test „Probe-Anfrage … nennt beim 404 die Site-ID“.
#[tokio::test]
async fn probe_nicht_gefunden() {
    let fetch = ScriptedFetch::new(|_, _| Ok(not_found()));
    let r = pc::probe_pvnode(&fetch, &json!({ "apiKey": "k", "siteId": "x" })).await;
    assert_eq!(r["ok"], json!(false));
    assert_eq!(r["error"], json!("pvnode HTTP 404 — Site-ID bei pvnode nicht gefunden (gelöscht, vertippt oder anderes Konto?)"));
}

/// Vektor `probePvnode` (ohne Schlüssel, kein Abruf).
#[tokio::test]
async fn probe_ohne_schluessel() {
    let fetch = ScriptedFetch::new(|_, _| panic!("kein Abruf erwartet"));
    for v in load(M, "probePvnode") {
        let got = pc::probe_pvnode(&fetch, arg(&v, 0).unwrap()).await;
        if let dvhub_vectors::Outcome::Returns(w) = &v.outcome {
            assert!(dvhub_vectors::same(&settle(w).unwrap(), &got), "soll {w} ist {got}");
        }
    }
}

/// Wiederholung wie p-retry: 500/Netz 3× wiederholt, dann Erfolg; 429 sofort Schluss (Name „Error“ → keine Sperre).
#[tokio::test]
async fn wiederholung_und_inline() {
    let fetch = Arc::new(ScriptedFetch::new(|_, n| match n {
        1 => Ok(Response::new(500, "x")),
        2 => Err(FetchError::Network("ECONNRESET".into())),
        3 => Ok(Response::new(200, "<html>")),
        _ => Ok(Response::json(
            200,
            &json!({ "timezone": "Europe/Berlin", "values": [
            { "timestamp": "2026-07-01T14:00:00", "pv_power": 1234.56 },
            { "timestamp": "2026-07-01T13:00:00", "pv_power": 1000 },
            { "timestamp": "2026-07-01T15:00:00", "pv_power": null } ] }),
        )),
    }));
    let cfg = json!({ "forecast": { "location": { "latitude": 52.5, "longitude": 13.4 }, "pvnode": { "apiKey": "k", "plan": "plus", "forecastDays": 9 },
        "pv": { "configLevel": "detailed", "strings": [{ "kwp": 18, "tiltDeg": 40, "azimuthDeg": 180 }] } } });
    let (c, logs, sql) = client(cfg, Arc::clone(&fetch)).await;
    let pts = c.fetch_forecast().await.unwrap().unwrap();
    assert_eq!(fetch.calls().len(), 4);
    let r = &fetch.calls()[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.url, "https://api.pvnode.com/v2/forecast/inline?forecast_days=7");
    assert_eq!(r.body.as_deref(), Some(r#"{"latitude":52.5,"longitude":13.4,"strings":[{"slope":40,"orientation":180,"power_kw":18}]}"#));
    assert_eq!(r.header_value("content-type"), Some("application/json"));
    assert_eq!(
        pts,
        vec![
            json!({ "ts_utc": "2026-07-01T10:45:00.000Z", "power_w": 1000 }),
            json!({ "ts_utc": "2026-07-01T11:45:00.000Z", "power_w": 1234.6 })
        ]
    );
    assert_eq!(sql.calls_with("INSERT INTO pvnode_quota").len(), 1);
    assert_eq!(count(&logs, "pvnode_ok"), 1);

    let f429 = Arc::new(ScriptedFetch::new(|_, _| Ok(Response::new(429, ""))));
    let cfg = json!({ "forecast": { "pvnode": { "apiKey": "k", "siteId": "s" } } });
    let (c, logs, _) = client(cfg, Arc::clone(&f429)).await;
    assert_eq!(c.fetch_forecast().await.unwrap(), None);
    assert_eq!(f429.calls().len(), 1);
    assert!(logs.lock().unwrap().iter().any(|(e, d)| e == "pvnode_error" && d == &json!({ "error": "pvnode_rate_limited" })));
    assert_eq!(count(&logs, "pvnode_throttled"), 0, "wie Node: AbortError-Name geht in p-retry verloren");
}
