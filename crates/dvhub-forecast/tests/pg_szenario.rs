//! Prognose-Ablage gegen eine echte TimescaleDB, Szenario gleich wie die Node-Seite (`forecast-store.js`).
//! Läuft nur mit `DVHUB_TEST_PG=host:port:passwort`, sonst übersprungen. Legt die Datenbank `p13_rust` frisch an,
//! spielt `daten/pg_szenario.json` ab (Schema doppelt, Spalten/Einschränkungen/Indizes, alle Schreib- und Lesewege,
//! `pv_calibration`) und vergleicht je Schritt mit der Node-Aufnahme `daten/pg_szenario_node.json`
//! (`daten/pg_szenario_node.mjs`, Node mit `TZ=Europe/Berlin` aufgenommen). Gleich gemacht wird nur, was nicht
//! vergleichbar ist: Zeitstempel aus `NOW()`, Zahlen nach Wert (`101` = `101.0`) und beim Einfügen nur `rowCount` (Node
//! gibt das ganze `pg`-Ergebnis zurück). DATE-Spalten kommen auf beiden Seiten als JS-`Date` der Orts-Mitternacht
//! (`2026-12-07` → `2026-12-06T23:00:00.000Z`, `dvhub-sql` wie node-pg). `DVHUB_P13_OUT=<datei>` schreibt die Rust-Seite.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

use async_trait::async_trait;
use dvhub_forecast::env::Env;
use dvhub_forecast::forecast_store::ForecastStore;
use dvhub_forecast::sql::{DbError, DbResult, Rows, Sql, client_query};
use serde_json::{Value, json};
use std::sync::Arc;

struct ClientSql(tokio_postgres::Client);

#[async_trait]
impl Sql for ClientSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        client_query(&self.0, sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch_execute(sql).await.map_err(DbError::from)
    }
}

async fn connect(host: &str, port: u16, pw: &str, db: &str) -> tokio_postgres::Client {
    let cs = format!("host={host} port={port} user=postgres password={pw} dbname={db}");
    let (c, conn) = tokio_postgres::connect(&cs, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(conn);
    c
}

fn rows_json(r: Rows) -> Value {
    json!({ "rows": r.rows, "rowCount": r.row_count })
}

fn count_json(r: Rows) -> Value {
    json!({ "rowCount": r.row_count })
}

fn arg(a: &[Value], i: usize) -> &Value {
    a.get(i).unwrap_or(&Value::Null)
}

fn range(v: &Value) -> (Value, Value) {
    (v.get("start").cloned().unwrap_or(Value::Null), v.get("end").cloned().unwrap_or(Value::Null))
}

const ZEIT_SPALTEN: [&str; 5] = ["fetched_at", "updated_at", "computed_at", "observed_at", "last_updated"];

/// Gleich machen wie `norm.jq` der Aufnahme (s. Kopf).
fn norm(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            if m.contains_key("command") {
                return json!({ "rowCount": m.get("rowCount").map(norm) });
            }
            Value::Object(m.iter().filter(|(k, _)| !ZEIT_SPALTEN.contains(&k.as_str())).map(|(k, x)| (k.clone(), norm(x))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Number(n) => n.as_f64().map_or(v.clone(), |f| json!(f)),
        _ => v.clone(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn szenario_wie_node() {
    let Ok(pgv) = std::env::var("DVHUB_TEST_PG") else {
        return;
    };
    let mut p = pgv.splitn(3, ':');
    let (host, port, pw) = (p.next().unwrap().to_string(), p.next().unwrap().parse::<u16>().unwrap(), p.next().unwrap().to_string());
    let admin = connect(&host, port, &pw, "postgres").await;
    admin.batch_execute("DROP DATABASE IF EXISTS p13_rust WITH (FORCE)").await.unwrap();
    admin.batch_execute("CREATE DATABASE p13_rust").await.unwrap();
    let pool: Arc<dyn Sql> = Arc::new(ClientSql(connect(&host, port, &pw, "p13_rust").await));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let store = ForecastStore::new(Env::fixed(json!({}), now));
    let steps: Vec<Vec<Value>> = serde_json::from_str(include_str!("daten/pg_szenario.json")).unwrap();
    let mut res = Vec::new();
    for step in steps {
        let m = step[0].as_str().unwrap().to_string();
        let a = &step[1..];
        let r: DbResult<Value> = match m.as_str() {
            "ensureSchema" => store.ensure_schema(Arc::clone(&pool)).await.map(|_| Value::Null),
            "query" => {
                let params: Vec<Value> = arg(a, 1).as_array().cloned().unwrap_or_default();
                store.query(arg(a, 0).as_str().unwrap(), &params).await.map(rows_json)
            }
            "insertWeather" => store.insert_weather(arg(a, 0)).await.map(count_json),
            "insertPvForecast" => store.insert_pv_forecast(arg(a, 0)).await.map(count_json),
            "insertPvForecastBatch" => {
                store.insert_pv_forecast_batch(arg(a, 0).as_array().unwrap()).await.map(|o| o.map_or(Value::Null, count_json))
            }
            "insertLoadForecast" => store.insert_load_forecast(arg(a, 0)).await.map(count_json),
            "insertAccuracy" => store.insert_accuracy(arg(a, 0)).await.map(count_json),
            "getLatestWeather" => {
                let (s, e) = range(arg(a, 0));
                store.get_latest_weather(&s, &e, arg(a, 0).get("provider").and_then(Value::as_str)).await.map(Value::Array)
            }
            "getLatestPvForecast" => {
                let (s, e) = range(arg(a, 0));
                store.get_latest_pv_forecast(&s, &e).await.map(Value::Array)
            }
            "getLatestLoadForecast" => {
                let (s, e) = range(arg(a, 0));
                store.get_latest_load_forecast(&s, &e).await.map(Value::Array)
            }
            "getAccuracyHistory" => {
                let (s, e) = range(arg(a, 0));
                store.get_accuracy_history(&s, &e).await.map(Value::Array)
            }
            "getForecastAccuracyRow" => {
                store.get_forecast_accuracy_row(arg(a, 0).as_str().unwrap()).await.map(|o| o.unwrap_or(Value::Null))
            }
            "getLatestAccuracyRow" => store.get_latest_accuracy_row().await.map(|o| o.unwrap_or(Value::Null)),
            "upsertNowcastAccuracy" => store.upsert_nowcast_accuracy(arg(a, 0)).await.map(|_| Value::Null),
            "getNowcastAccuracyHistory" => store.get_nowcast_accuracy_history(a.first()).await.map(Value::Array),
            "insertSnapshot" => store.insert_snapshot(arg(a, 0)).await.map(count_json),
            "insertSnapshotBatch" => {
                store.insert_snapshot_batch(arg(a, 0).as_array().unwrap()).await.map(|o| o.map_or(Value::Null, count_json))
            }
            "incrementPvnodeQuota" => store.increment_pvnode_quota(arg(a, 0).as_f64().unwrap_or(1.0)).await.map(|_| Value::Null),
            "getPvnodeQuotaUsed" => store.get_pvnode_quota_used().await,
            "insertObservedWeatherBatch" => store.insert_observed_weather_batch(arg(a, 0).as_array().unwrap()).await,
            "getObservedWeather" => {
                let (s, e) = range(arg(a, 0));
                store.get_observed_weather(&s, &e, arg(a, 0).get("source").and_then(Value::as_str)).await.map(Value::Array)
            }
            "getObservedGhiCoverage" => store.get_observed_ghi_coverage().await.map(Value::Array),
            "upsertCalibrationBins" => store.upsert_calibration_bins(arg(a, 0).as_array().unwrap()).await,
            "getCalibrationBins" => store.get_calibration_bins(a.first().and_then(Value::as_str)).await.map(Value::Array),
            other => panic!("unbekannter Schritt {other}"),
        };
        res.push(match r {
            Ok(v) => json!({ "m": m, "ok": v }),
            Err(e) => json!({ "m": m, "err": e.to_string() }),
        });
    }
    if let Ok(out) = std::env::var("DVHUB_P13_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&json!({ "res": res })).unwrap()).unwrap();
    }
    let node: Value = serde_json::from_str(include_str!("daten/pg_szenario_node.json")).unwrap();
    let node = node.as_array().unwrap();
    assert_eq!(node.len(), res.len());
    let mut falsch = Vec::new();
    for (i, (n, r)) in node.iter().zip(&res).enumerate() {
        if norm(n) != norm(r) {
            falsch.push(format!("Schritt {i} {}:\n Node {}\n Rust {}", n["m"], norm(n), norm(r)));
        }
    }
    assert!(falsch.is_empty(), "{} von {} Schritten anders:\n{}", falsch.len(), res.len(), falsch.join("\n"));
}
