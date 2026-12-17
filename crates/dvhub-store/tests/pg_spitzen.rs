//! Spitzenwerte für Peak Shaving (Port `PeakStore`) gegen Node 84694cce: dieselben Viertelstunden
//! (`tests/fixtures/spitzen-node.json`, erzeugt mit `tools/peak-node.mjs` auf Nodes `createTelemetryStorePg`) in eine
//! frische Datenbank mit dem Rust-Schema, dieselben Aufrufe von `getGridImportPeak`/`getPeakBillingMonths`, Ergebnis
//! und Fehlertext gleich. Nur mit `DVHUB_TEST_PG=host:port:passwort`, sonst übersprungen.

#![allow(clippy::unwrap_used)]

use dvhub_core::ports::PeakStore;
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::sql::{Pool, Sql};
use dvhub_store::telemetry_store_pg::{Store, ensure_pg_schema, run_pending_migrations};
use serde_json::{Value, json};
use std::sync::Arc;

fn pg_env() -> Option<(String, u16, String)> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    Some((p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string()))
}

async fn fresh_db(name: &str) -> Option<Arc<PgDb>> {
    let (host, port, pw) = pg_env()?;
    let cfg = |n: &str, max| DbConfig {
        host: host.clone(),
        port,
        name: n.into(),
        user: "postgres".into(),
        password: pw.clone(),
        ssl: false,
        pool_max: Some(max),
    };
    let admin = PgDb::new(cfg("postgres", 1), 1).ok()?;
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.expect("drop");
    admin.batch(&format!("CREATE DATABASE {name}")).await.expect("create");
    admin.close();
    PgDb::new(cfg(name, 3), 3).ok()
}

/// Ein Adapter über den Port, wie Peak Shaving ihn nutzt.
struct ViaStore(Arc<Store>);
#[async_trait::async_trait]
impl PeakStore for ViaStore {
    async fn grid_import_peak(&self, p: Value) -> Result<Value, String> {
        self.0.get_grid_import_peak(p.get("start"), p.get("end")).await.map_err(|e| e.message)
    }
    async fn peak_billing_months(&self, q: Value) -> Result<Value, String> {
        self.0.get_peak_billing_months(q.get("start"), q.get("end"), q.get("timeZone")).await.map_err(|e| e.message)
    }
}

#[tokio::test]
async fn spitzen_wie_node() {
    let Some(db) = fresh_db("p04_peak_rust").await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    ensure_pg_schema(db.as_ref()).await.expect("schema");
    let m = run_pending_migrations(db.as_ref(), true).await.expect("migrations");
    assert_eq!(m["failed"], json!([]), "{m}");
    let j: Value =
        serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/spitzen-node.json")).unwrap())
            .unwrap();
    for r in j["rows"].as_array().unwrap() {
        db.query(
            "INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num) VALUES ($1, $2, $3, 'raw', $4) ON CONFLICT DO NOTHING",
            r.as_array().unwrap(),
        )
        .await
        .unwrap();
    }
    let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| 1_800_000_000_000);
    let store = Arc::new(Store::new(db.clone() as Arc<dyn Pool>, Arc::new(NoPackCodec), true, now, 45.0));
    let port = ViaStore(store);
    let mut n = 0;
    for c in j["calls"].as_array().unwrap() {
        let got = match c["fn"].as_str().unwrap() {
            "getGridImportPeak" => port.grid_import_peak(c["args"].clone()).await,
            "getPeakBillingMonths" => port.peak_billing_months(c["args"].clone()).await,
            f => panic!("{f}"),
        };
        let want = match c["error"].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(c["result"].clone()),
        };
        assert_eq!(got, want, "{} {}", c["fn"], c["args"]);
        n += 1;
    }
    assert_eq!(n, 9);
}
