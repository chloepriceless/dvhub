//! Preis- und Marktwert-Ablage gegen Node 84694cce: dieselben Eingaben wie
//! `.cache/p11-p/node-price.mjs` in eine frische Datenbank, dieselben Abfragen, Ergebnis gleich der Node-Ausgabe.
//! Nur mit `DVHUB_PRICE_PG=host:port:pw`, `DVHUB_PRICE_DB=<name>` (Schema + Migrationen schon da) und
//! `DVHUB_PRICE_FILE=<Node-Ausgabe>` (abgelegt: `tests/fixtures/preise-node.json`, erzeugt mit `preise-node.mjs`); optional `DVHUB_PRICE_TIERS=<SQL>` (Stufen-Zeilen wie auf der Node-Seite).
//! Dazu `querySeries` (Port `TelemetryQuery`, mit Rückfall auf die Datenstufen).

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::sql::Sql;
use dvhub_store::telemetry_store_pg::Store;
use serde_json::Value;
use std::sync::Arc;

#[tokio::test]
async fn preise_und_marktwerte_wie_node() {
    let (Ok(pgv), Ok(name), Ok(file)) =
        (std::env::var("DVHUB_PRICE_PG"), std::env::var("DVHUB_PRICE_DB"), std::env::var("DVHUB_PRICE_FILE"))
    else {
        eprintln!("DVHUB_PRICE_* fehlen – übersprungen");
        return;
    };
    let mut p = pgv.splitn(3, ':');
    let (host, port, pw) = (
        p.next().unwrap_or_default().to_string(),
        p.next().and_then(|x| x.parse().ok()).unwrap_or(5432),
        p.next().unwrap_or_default().to_string(),
    );
    let db =
        PgDb::new(DbConfig { host, port, name, user: "postgres".into(), password: pw, ssl: false, pool_max: Some(3) }, 3).expect("pool");
    let j: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let now: Arc<dyn Fn() -> i64 + Send + Sync> =
        Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0));
    let store = Store::new(db.clone(), Arc::new(NoPackCodec), true, now, 45.0);
    assert!(store.refresh_live_tables(true).await);
    store.write_sample_values(j["samples"].as_array().unwrap()).await.unwrap();
    for u in j["marketUpserts"].as_array().unwrap() {
        store.upsert_solar_market_value(u).await.unwrap();
    }
    for a in j["attempts"].as_array().unwrap() {
        store.mark_solar_market_value_attempt(a).await.unwrap();
    }
    if let Ok(t) = std::env::var("DVHUB_PRICE_TIERS") {
        db.batch(&std::fs::read_to_string(t).unwrap()).await.unwrap();
    }
    let s = |a: &Value, k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
    let mut n = 0;
    for c in j["calls"].as_array().unwrap() {
        let a = &c["args"];
        let got: Value = match c["fn"].as_str().unwrap() {
            "listSeriesSamples" => Value::Array(
                store
                    .list_series_samples(
                        &s(a, "seriesKey").unwrap(),
                        s(a, "scope").as_deref(),
                        s(a, "start").as_deref(),
                        s(a, "end").as_deref(),
                    )
                    .await
                    .unwrap(),
            ),
            "listPriceSlots" => Value::Array(
                store
                    .list_price_slots(
                        &s(a, "start").unwrap(),
                        &s(a, "end").unwrap(),
                        a.get("bucketSeconds").and_then(Value::as_i64).unwrap_or(900),
                    )
                    .await
                    .unwrap(),
            ),
            "listMaterializedEnergySlots" => {
                let kinds: Option<Vec<String>> = a.get("sourceKinds").map(|k| serde_json::from_value(k.clone()).unwrap());
                Value::Array(
                    store.list_materialized_energy_slots(&s(a, "start").unwrap(), &s(a, "end").unwrap(), kinds.as_deref()).await.unwrap(),
                )
            }
            "querySeries" => {
                let keys: Vec<String> = serde_json::from_value(a["seriesKeys"].clone()).unwrap();
                Value::Array(
                    store
                        .query_series(
                            &keys,
                            &s(a, "start").unwrap(),
                            &s(a, "end").unwrap(),
                            a.get("maxResolution").and_then(Value::as_f64),
                            a.get("bucketSec").and_then(Value::as_i64),
                        )
                        .await
                        .unwrap(),
                )
            }
            "getTelemetryBounds" => store.get_telemetry_bounds().await.unwrap(),
            "listSolarMarketValuesForYear" => store.list_solar_market_values_for_year(a["year"].as_i64().unwrap()).await.unwrap(),
            other => panic!("unbekannt {other}"),
        };
        assert_eq!(serde_json::to_string(&got).unwrap(), serde_json::to_string(&c["out"]).unwrap(), "{} {}", c["fn"], a);
        n += 1;
    }
    eprintln!("ERGEBNIS {n} Abfragen gleich Node");
}
