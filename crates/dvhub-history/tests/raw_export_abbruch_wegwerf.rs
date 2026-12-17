//! S13-Historie P2: scheitert die Abfrage eines gestreamten Exports nach dem Beginn der Antwort, endet der Datenstrom mit
//! einem Fehler (der Download gilt nicht als vollständig). Gegen die Wegwerf-Datenbank.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_history::raw_export::{Format, stream_export};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};
use std::sync::Arc;

fn wegwerf_db() -> Arc<PgDb> {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csv_export_bricht_bei_lesefehler_ab() {
    let db = wegwerf_db();
    let dir = std::env::temp_dir().join(format!("dvhub-s13-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let lc = dvhub_core::empty_config(dir.join("config.json"));
    let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(1_781_517_600_000)), Paths::for_tests(dir));
    // Zweite Seite (Zeile 900 von 1000) scheitert mit Division durch null.
    let sql =
        "SELECT now() AS ts_utc, 'k' AS series_key, (CASE WHEN g = 900 THEN 1 / (g - 900) ELSE g END)::float8 AS value_num, 'W' AS unit \
               FROM generate_series(1, 1000) g ORDER BY g"
            .to_string();
    let resp = stream_export(&ctx, &(db.clone() as dvhub_core::Db), sql, vec![], Format::Csv).await;
    assert_eq!(resp.status().as_u16(), 200);
    let r = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
    assert!(r.is_err(), "abgeschnittene Datei darf nicht als Erfolg enden: {} Bytes", r.map(|b| b.len()).unwrap_or(0));
}

/// Der Treiber bindet einzelne ISO-Texte mit Millisekunden. Auch mehrere
/// Messungen derselben Serie innerhalb einer Millisekunde müssen lesbar bleiben.
#[tokio::test]
async fn seiten_ueber_gleiche_zeitpunkte_und_mikrosekunden() {
    use dvhub_history::{pg::PortDb, raw_export as rx, routes::Query, store::timed_query};
    let db = PortDb(wegwerf_db());
    let data = "WITH timeseries_samples AS (
        SELECT 'grid'::text AS series_key, 'history'::text AS scope, 'meter'::text AS source,
               'measured'::text AS quality, 'W'::text AS unit, r AS resolution_seconds,
               TIMESTAMPTZ '2026-12-01 00:45:00Z' + i * INTERVAL '1 microsecond' AS ts_utc,
               (i*1000+r)::float8 AS value_num
        FROM generate_series(0,2) i, unnest(array[60,900]) r)";
    for limit in [1, 2, 3, 6] {
        let mut query = format!("limit={limit}");
        let mut values = Vec::new();
        loop {
            let q = rx::parse_raw_query(&Query::parse(Some(&query))).unwrap();
            let (sql, params) = rx::raw_sql(&q, false, true);
            let rows = timed_query(&db, &format!("{data} {sql}"), &params).await.unwrap();
            let page = rx::raw_page(&rows, q.limit, 0);
            let part = page["rows"].as_array().unwrap();
            assert!(!part.is_empty() && values.len() + part.len() <= 6);
            values.extend(part.iter().map(|r| r[2].as_f64().unwrap() as i64));
            let Some(cursor) = page["next_cursor"].as_str() else { break };
            query = format!("limit={limit}&cursor={cursor}");
        }
        assert_eq!(values, [2900, 2060, 1900, 1060, 900, 60], "limit={limit}");
    }
}
