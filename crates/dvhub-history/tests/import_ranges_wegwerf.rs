//! `list_import_job_ranges` (Lückenfüllung aus dem VRM-Import) gegen die Wegwerf-Datenbank: `requested_from`/`_to`
//! sind TEXT, die Abfrage bekommt volle ISO-Zeiten. Typisierte Parameter schickten sie als TIMESTAMPTZ – PostgreSQL
//! kennt `text > timestamptz` nicht, jede Lückenfüllung scheiterte (node-pg schickt untypisierten Text).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::history_import::ImportStore;
use dvhub_history::import_routes::PgImportStore;
use dvhub_history::pg::Sql;
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn importbereiche_mit_iso_zeiten() {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch("DROP DATABASE IF EXISTS p12_import_ranges WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p12_import_ranges").await.unwrap();
    admin.close();
    o.insert("name".into(), json!("p12_import_ranges"));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    let rt = dvhub_store::service::StoreRuntime::new(Some(db.clone()));
    let prices = Arc::new(dvhub_store::price_store_pg::PgPriceStore(rt));
    let store = PgImportStore {
        db: db.clone() as dvhub_core::Db,
        prices: Arc::new(move || prices.clone() as Arc<dyn dvhub_core::ports::PriceStore>),
        now_ms: Arc::new(|| 1_781_517_600_000),
    };
    store
        .write_import_job(json!({
            "jobType": "vrm", "status": "success", "requestedFrom": "2026-06-01T00:00:00.000Z",
            "requestedTo": "2026-06-10T00:00:00.000Z", "importedRows": 5, "sourceAccount": "a"
        }))
        .await
        .unwrap();
    let r = store
        .list_import_job_ranges(
            &["vrm"],
            &["success"],
            Some("a".into()),
            Some("2026-06-05T00:00:00.000Z".into()),
            Some("2026-06-20T00:00:00.000Z".into()),
        )
        .await
        .expect("Abfrage mit ISO-Zeiten");
    assert_eq!(r.len(), 1, "{r:?}");
    // S13-Historie: die Zeitgrenzen kommen als ISO zurück (nicht als „2026-06-01 00:00:00+00“ → null), sonst gilt der
    // abgeschlossene Zeitraum als nicht abgedeckt und der Startlauf holt ihn erneut.
    assert_eq!(
        (r[0]["requestedFrom"].as_str(), r[0]["requestedTo"].as_str()),
        (Some("2026-06-01T00:00:00.000Z"), Some("2026-06-10T00:00:00.000Z"))
    );
    let leer = store
        .list_import_job_ranges(
            &["vrm"],
            &["success"],
            Some("a".into()),
            Some("2026-06-11T00:00:00.000Z".into()),
            Some("2026-06-20T00:00:00.000Z".into()),
        )
        .await
        .expect("Abfrage mit ISO-Zeiten");
    assert!(leer.is_empty(), "{leer:?}");
}
