//! Die Abfrage des gemessenen PV-Peaks für die Lizenz gegen eine echte Wegwerf-PostgreSQL
//! (`DVHUB_P12_WEGWERF`, Name des Servers muss „wegwerf“ enthalten; ohne die Variable schlägt der Test fehl).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_ops::pv_peak::recent_pv_peak_w;
use dvhub_sql::Sql;
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};

#[tokio::test]
async fn peak_aus_rohwerten_und_minuten_ohne_ausreisser() {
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
    admin.batch("DROP DATABASE IF EXISTS pv_peak WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE pv_peak").await.unwrap();
    admin.close();
    o.insert("name".into(), json!("pv_peak"));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    // Vier Tage Rohwerte: 12 kW über 20 Minuten, dazu ein einzelner Messfehler von 90 kW.
    db.batch(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
         SELECT 'pv_total_w', 'live', 'local_poll', 'good', date_trunc('day', now()) - d * interval '1 day' + interval '12 hours' + s * interval '10 seconds', 10,
                CASE WHEN s = 50 THEN 90000 ELSE 12000 END
           FROM generate_series(7, 10) d, generate_series(0, 119) s;",
    )
    .await
    .unwrap();
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    assert_eq!(recent_pv_peak_w(db.as_ref(), now_ms, 14).await.unwrap(), (None, 4), "ohne Minutenstufe, zu wenig Tage");

    dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    // Drei weitere Tage nur in der Minutenstufe.
    db.batch(
        "INSERT INTO telemetry_live_since (id, started_at) VALUES ('local_poll', date_trunc('day', now()) - interval '5 days')
             ON CONFLICT (id) DO UPDATE SET started_at = EXCLUDED.started_at;
         INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, res_min, value_avg, value_min, value_max, value_last, value_sum, n_num, covered_s, unit)
         SELECT 'pv_total_w', 'live', 'local_poll', date_trunc('day', now()) - d * interval '1 day' + interval '12 hours' + m * interval '1 minute',
                6, 10, 12000, 12000, 12000, 12000, 72000, 6, 60, 'W'
           FROM generate_series(2, 4) d, generate_series(0, 19) m;",
    )
    .await
    .unwrap();
    let (peak, days) = recent_pv_peak_w(db.as_ref(), now_ms, 14).await.unwrap();
    assert_eq!(days, 7, "Rohtage und Minutentage zählen zusammen");
    assert!(peak.is_some_and(|p| (p - 12_000.0).abs() < 1.0), "der Ausreißer darf nicht zählen: {peak:?}");
}
