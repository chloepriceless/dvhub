//! Port `SlotStore` gegen Node 84694cce: dieselben Eingaben wie
//! `tests/fixtures/slots-node.mjs` in eine frische Datenbank, dieselben Aufrufe; Antworten, Fehler und der Inhalt von
//! `vrm_forecasts` gleich der Node-Ausgabe (`tests/fixtures/slots-node.json`). Nur mit `DVHUB_TEST_PG=host:port:pw`
//! (eigener Container, sonst übersprungen).

#![allow(clippy::unwrap_used)]

use dvhub_core::ports::SlotStore as _;
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::sql::Sql;
use dvhub_store::telemetry_store_pg::{Store, ensure_pg_schema, run_pending_migrations};
use serde_json::{Value, json};
use std::sync::Arc;

async fn fresh(name: &str) -> Option<Arc<PgDb>> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string());
    let cfg = |name: &str, n| DbConfig {
        host: host.clone(),
        port,
        name: name.into(),
        user: "postgres".into(),
        password: pw.clone(),
        ssl: false,
        pool_max: Some(n),
    };
    let admin = PgDb::new(cfg("postgres", 1), 1).ok()?;
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    let db = PgDb::new(cfg(name, 3), 3).ok()?;
    ensure_pg_schema(db.as_ref()).await.unwrap();
    run_pending_migrations(db.as_ref(), true).await.unwrap();
    Some(db)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slots_und_prognose_ablage_wie_node() {
    let Some(db) = fresh("slots_rust").await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/slots-node.json");
    let j: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    db.batch(j["slots"].as_str().unwrap()).await.unwrap();
    let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| 1_796_724_000_000);
    let store = Store::new(db.clone(), Arc::new(NoPackCodec), true, now, 45.0);

    let mut n = 0;
    for c in j["calls"].as_array().unwrap() {
        let a = &c["args"];
        let got = store.list_actual_slots(c["series"].as_str().unwrap(), a["start"].as_str().unwrap(), a["end"].as_str().unwrap()).await;
        match (got, c.get("error")) {
            (Ok(rows), None) => assert_eq!(Value::Array(rows), c["out"], "{} {a}", c["fn"]),
            (Err(e), Some(want)) => assert_eq!(json!(e.message), *want, "{} {a}", c["fn"]),
            (got, want) => panic!("{} {a}: Rust {got:?}, Node {want:?}", c["fn"]),
        }
        n += 1;
    }
    assert_eq!(n, 5);

    for w in j["writes"].as_array().unwrap() {
        let pts = w["points"].as_array().unwrap();
        match (store.write_forecast_points(pts).await, w.get("error")) {
            (Ok(k), None) => assert_eq!(json!(k), w["out"]),
            (Err(e), Some(want)) => assert_eq!(e.code.as_ref().map(|c| json!(c)), Some(want.clone()), "{}", e.message),
            (got, want) => panic!("{pts:?}: Rust {got:?}, Node {want:?}"),
        }
    }
    let table = db
        .query(
            "SELECT forecast_type, ts_utc, value_w, fetched_at, forecast_for_date, source, meta_json FROM vrm_forecasts ORDER BY forecast_type, ts_utc",
            &[],
        )
        .await
        .unwrap();
    let rows: Vec<Value> = table.rows.into_iter().map(Value::Object).collect();
    // Vergleich als JSON-Text wie V8 (`-7` statt `-7.0` aus FLOAT8).
    assert_eq!(dvhub_core::http::json_text(&Value::Array(rows)), dvhub_core::http::json_text(&j["table"]));

    // Port: ohne eingerichtete Ablage nicht verfügbar (Nutzer bleiben beim Rückfall) und „nicht bereit“.
    let rt = dvhub_store::service::StoreRuntime::new(None);
    let port = dvhub_store::slot_store_pg::PgSlotStore(rt);
    assert!(!port.available());
    assert!(port.list_actual_slots("pv_total_w", "2026-12-08T00:00:00Z", "2026-12-09T00:00:00Z").await.is_err());
}
