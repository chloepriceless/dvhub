//! `iterateSeriesBuckets` (Port `TelemetryQuery::iterate_series_buckets`) gegen Node 84694cce:
//! dieselben Eingaben wie `tests/fixtures/serien-stream-node.mjs` in eine frische Datenbank, dieselben Aufrufe, Pakete
//! wörtlich gleich der Node-Ausgabe (`tests/fixtures/serien-stream-node.json`). Nur mit `DVHUB_TEST_PG=host:port:pw`
//! (eigener Container, sonst übersprungen).

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::query_series::spawn_series_stream;
use dvhub_store::sql::Sql;
use dvhub_store::telemetry_store_pg::{Store, ensure_pg_schema, run_pending_migrations};
use serde_json::{Value, json};
use std::sync::Arc;

async fn fresh(name: &str) -> Option<Arc<PgDb>> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string());
    let admin = PgDb::new(
        DbConfig {
            host: host.clone(),
            port,
            name: "postgres".into(),
            user: "postgres".into(),
            password: pw.clone(),
            ssl: false,
            pool_max: Some(1),
        },
        1,
    )
    .ok()?;
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    let db = PgDb::new(DbConfig { host, port, name: name.into(), user: "postgres".into(), password: pw, ssl: false, pool_max: Some(3) }, 3)
        .ok()?;
    ensure_pg_schema(db.as_ref()).await.unwrap();
    run_pending_migrations(db.as_ref(), true).await.unwrap();
    Some(db)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pakete_wie_node() {
    let Some(db) = fresh("p05_stream_rust").await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/serien-stream-node.json");
    let j: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let now: Arc<dyn Fn() -> i64 + Send + Sync> =
        Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0));
    let store = Arc::new(Store::new(db.clone(), Arc::new(NoPackCodec), true, now, 45.0));
    assert!(store.refresh_live_tables(true).await);
    store.write_sample_values(j["samples"].as_array().unwrap()).await.unwrap();
    db.batch(j["tiers"].as_str().unwrap()).await.unwrap();
    let mut n = 0;
    for c in j["calls"].as_array().unwrap() {
        let a = &c["args"];
        let keys: Vec<String> = serde_json::from_value(a["seriesKeys"].clone()).unwrap();
        let mut rx = spawn_series_stream(
            store.clone(),
            keys,
            a["start"].as_str().unwrap().into(),
            a["end"].as_str().unwrap().into(),
            a["bucketSec"].as_i64().unwrap(),
        );
        let mut packets = Vec::new();
        let mut error = Value::Null;
        while let Some(p) = rx.recv().await {
            match p {
                Ok(rows) => packets.push(Value::Array(rows)),
                Err(e) => {
                    error = json!(match e {
                        dvhub_core::ports::PortError::Other(m) => m,
                        e => e.to_string(),
                    });
                    break;
                }
            }
        }
        assert_eq!(serde_json::to_string(&packets).unwrap(), serde_json::to_string(&c["packets"]).unwrap(), "{a}");
        assert_eq!(error, c["error"], "{a}");
        n += c["packets"].as_array().unwrap().iter().map(|p| p.as_array().unwrap().len()).sum::<usize>();
    }
    eprintln!("ERGEBNIS {n} Zeilen gleich Node");
    // Empfänger weg: der Erzeuger hört auf (kein weiteres Fenster).
    let mut rx =
        spawn_series_stream(store.clone(), vec!["pv_total_w".into()], "2026-12-01T00:00:00Z".into(), "2026-12-02T00:00:00Z".into(), 5);
    assert!(rx.recv().await.is_some());
    drop(rx);
}
