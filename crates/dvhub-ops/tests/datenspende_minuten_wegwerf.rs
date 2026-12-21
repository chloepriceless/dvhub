//! A-P16-21 (Koordinator 09.12.): `PgHistory` liest die eigenen Live-Werte wie Node `history.js` auch aus der
//! Minutenstufe (`fineFrom`, `liveMinuteBoundSql`). Gegen eine eigene Wegwerf-PostgreSQL (`DVHUB_P12_WEGWERF`,
//! Name des Servers muss „wegwerf“ enthalten). Ohne die Variable schlägt der Test FEHL (nicht still grün): er gehört
//! in den Lauf mit Datenbank, siehe `scripts/` bzw. Koordinator.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_ops::datenspende_history::{HistoryDb, PgHistory};
use dvhub_sql::Sql;
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};

#[tokio::test]
async fn spender_findet_minutenwerte_ohne_einzelzeilen() {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt: Test braucht die Wegwerf-Datenbank");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch("DROP DATABASE IF EXISTS p16_spende WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p16_spende").await.unwrap();
    admin.close();
    o.insert("name".into(), json!("p16_spende"));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    db.batch(
        "INSERT INTO telemetry_live_since (id, started_at) VALUES ('local_poll', '2026-06-15T00:00:00Z');
         INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, res_min, value_avg, value_last, value_sum, n_num, covered_s, unit)
              VALUES ('grid_import_w', 'live', 'local_poll', '2026-06-15T10:00:00Z', 12, 5, 1234.5, 1300, 14814, 12, 60, 'W');",
    )
    .await
    .unwrap();
    let raw: dvhub_core::ports::Db = db.clone();
    let h = PgHistory(raw);
    let b = h.bounds(&[]).await.unwrap();
    assert_eq!(b.live_start.as_deref().map(|s| &s[..16]), Some("2026-06-15T10:00"), "Live-Beginn aus der Minutenstufe: {:?}", b.live_start);
    let rows = h.live_rows("2026-06-15T09:00:00.000Z", "2026-06-15T11:00:00.000Z", &["grid_import_w".into()]).await.unwrap();
    assert_eq!(rows.len(), 1, "Minute muss gelesen werden: {rows:?}");
    assert_eq!(rows[0]["value_num"].as_f64(), Some(1234.5));
}

#[tokio::test]
async fn spender_liest_minutenwerte_auch_mit_einer_einzigen_verbindung() {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt: Test braucht die Wegwerf-Datenbank");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch("DROP DATABASE IF EXISTS p16_spende_pool1 WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p16_spende_pool1").await.unwrap();
    admin.close();
    o.insert("name".into(), json!("p16_spende_pool1"));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 1).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    db.batch(
        "INSERT INTO telemetry_live_since (id, started_at) VALUES ('local_poll', '2026-06-15T00:00:00Z');
         INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, res_min, value_avg, value_last, value_sum, n_num, covered_s, unit)
              VALUES ('grid_import_w', 'live', 'local_poll', '2026-06-15T10:00:00Z', 12, 5, 1234.5, 1300, 14814, 12, 60, 'W');",
    )
    .await
    .unwrap();
    let raw: dvhub_core::ports::Db = db.clone();
    let h = PgHistory(raw);
    // Mit `pool.max: 1` darf die Prüfung der Minutentabelle keine zweite Verbindung anfordern (30 s Wartezeit).
    let t0 = std::time::Instant::now();
    let b = h.bounds(&[]).await.unwrap();
    assert_eq!(b.live_start.as_deref().map(|s| &s[..16]), Some("2026-06-15T10:00"), "Live-Beginn aus der Minutenstufe: {:?}", b.live_start);
    let rows = h.live_rows("2026-06-15T09:00:00.000Z", "2026-06-15T11:00:00.000Z", &["grid_import_w".into()]).await.unwrap();
    assert_eq!(rows.len(), 1, "Minute muss gelesen werden: {rows:?}");
    assert_eq!(rows[0]["value_num"].as_f64(), Some(1234.5));
    assert!(t0.elapsed() < std::time::Duration::from_secs(10), "Warten auf zweite Verbindung: {:?}", t0.elapsed());
}
