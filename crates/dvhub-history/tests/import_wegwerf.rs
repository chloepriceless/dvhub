//! `POST /api/history/import` mit Zeilen bis in die Ablage – nur gegen eine eigene, leere Wegwerf-Datenbank
//! (`DVHUB_P12_WEGWERF`, z. B. `host=pg-12-wegwerf port=5432 db=postgres user=postgres`): Migrationen wie der Store,
//! dann Import über die Route, danach Zeilen, Importlauf und Importstand aus der Datenbank gelesen.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::pg::Sql;
use dvhub_history::routes::{HistoryPackage, routes_of};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_route_bis_in_die_ablage() {
    let spec =
        std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt – scripts/in-builder.sh startet die Wegwerf-Datenbank selbst");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    // Sicherung: nur ein Wegwerf-Server (Name enthält „wegwerf“); dort je Lauf eine frische Datenbank.
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch("DROP DATABASE IF EXISTS p12_import WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p12_import").await.unwrap();
    admin.close();
    o.insert("name".into(), json!("p12_import"));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| dvhub_history::pg::parse_iso_ms("2026-06-15T10:00:00Z").unwrap());
    let rt = dvhub_store::service::StoreRuntime::new(Some(db.clone()));
    let store = Arc::new(dvhub_store::telemetry_store_pg::Store::new(
        db.clone(),
        Arc::new(dvhub_store::live_minutes::NoPackCodec),
        false,
        now.clone(),
        14.0,
    ));
    let _ = rt.store.set(store);
    let dir = std::env::temp_dir().join(format!("dvhub-p12-wegwerf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = json!({ "telemetry": { "enabled": true } });
    let ms = dvhub_history::pg::parse_iso_ms("2026-06-15T10:00:00Z").unwrap();
    let mut ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::FakeClock::new(ms)), dvhub_core::Paths::for_tests(dir));
    ctx.db = Some(db.clone() as dvhub_core::Db);
    let prices = Arc::new(dvhub_store::price_store_pg::PgPriceStore(rt.clone()));
    ctx.ports.price_store.install(prices.clone());
    ctx.ports.telemetry_query.install(prices);
    let pkg = HistoryPackage::new(&ctx);
    let defs = routes_of(&pkg);
    let call = |method: http::Method, path: &'static str, body: String| {
        let def = defs.iter().find(|d| d.meta.path.as_str() == path && d.meta.method == method).expect("Route");
        let req = http::Request::builder().method(method).uri(path).body(axum::body::Body::from(body)).unwrap();
        def.handler.call(req, pkg.ctx.clone())
    };
    let rows: Vec<Value> = (0..8)
        .map(|i| {
            json!({ "seriesKey": "grid_import_w", "ts": format!("2026-06-14T{:02}:00:00.000Z", i), "value": 100 + i,
                    "unit": "W", "resolutionSeconds": 3600 })
        })
        .chain([json!({ "seriesKey": "", "ts": "2026-06-14T00:00:00.000Z", "value": 1 })])
        .collect();
    let body =
        json!({ "source": "csv", "requestedFrom": "2026-06-14T00:00:00.000Z", "requestedTo": "2026-06-14T08:00:00.000Z", "rows": rows });
    let r = call(http::Method::POST, "/api/history/import", body.to_string()).await;
    let status = r.status().as_u16();
    let b: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap();
    println!("import {status} {}", dvhub_core::http::json_text(&b));
    assert_eq!(status, 200);
    assert_eq!(b["ok"], json!(true));
    assert_eq!(b["importedRows"], json!(8), "leere Reihe verworfen");
    let n = db
        .query(
            "SELECT COUNT(*)::int AS n, MIN(value_num)::float8 AS lo, MAX(value_num)::float8 AS hi FROM timeseries_samples \
             WHERE series_key = 'grid_import_w' AND scope = 'history'",
            &[],
        )
        .await
        .unwrap();
    let row = n.first().unwrap();
    assert_eq!((row["n"].clone(), row["lo"].clone(), row["hi"].clone()), (json!(8), json!(100.0), json!(107.0)));
    let jobs = db.query("SELECT COUNT(*)::int AS n FROM import_jobs", &[]).await.unwrap();
    assert_eq!(jobs.scalar("n"), Some(&json!(1)), "ein Importlauf");
    // Ungültiger Zeitraum → 400 wie Node (`assertValidRuntimeCommand`), nichts geschrieben.
    let bad = json!({ "source": "csv", "requestedFrom": "gestern", "requestedTo": "2026-06-14T08:00:00.000Z", "rows": [] });
    let r = call(http::Method::POST, "/api/history/import", bad.to_string()).await;
    assert_eq!(r.status().as_u16(), 400);
    let jobs = db.query("SELECT COUNT(*)::int AS n FROM import_jobs", &[]).await.unwrap();
    assert_eq!(jobs.scalar("n"), Some(&json!(1)));
    let r = call(http::Method::GET, "/api/history/import/status", String::new()).await;
    assert_eq!(r.status().as_u16(), 200);
    // Alte Anlagen haben JSONB statt TEXT (Kopie der .60, 14.12.2026).
    db.batch("ALTER TABLE import_jobs ALTER meta_json TYPE jsonb USING meta_json::jsonb").await.unwrap();
    let r = call(http::Method::POST, "/api/history/import", body.to_string()).await;
    assert_eq!(r.status().as_u16(), 200);
    let jobs = db.query("SELECT COUNT(*)::int AS n FROM import_jobs", &[]).await.unwrap();
    assert_eq!(jobs.scalar("n"), Some(&json!(2)), "Importlauf mit JSONB-Spalte");
}
