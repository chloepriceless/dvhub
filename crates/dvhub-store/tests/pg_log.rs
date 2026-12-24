//! Log-Aufbewahrung gegen echte TimescaleDB (`DVHUB_TEST_PG=host:port:pw`, sonst übersprungen).

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::log_retention::LogRetention;
use dvhub_store::sql::{Pool, Sql};
use dvhub_store::telemetry_store_pg::{ensure_pg_schema, run_pending_migrations};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Leere Datenbank `name` mit allen Migrationen; `None` ohne `DVHUB_TEST_PG`.
async fn frisch(name: &str) -> Option<Arc<PgDb>> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    let (host, port, pw): (String, u16, String) = (p.next()?.into(), p.next()?.parse().unwrap(), p.next()?.into());
    let cfg = |n: &str| DbConfig {
        host: host.clone(),
        port,
        name: n.into(),
        user: "postgres".into(),
        password: pw.clone(),
        ssl: false,
        pool_max: Some(3),
    };
    let admin = PgDb::new(cfg("postgres"), 1).unwrap();
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    let db = PgDb::new(cfg(name), 3).unwrap();
    ensure_pg_schema(db.as_ref()).await.unwrap();
    run_pending_migrations(db.as_ref(), true).await.unwrap();
    Some(db)
}

/// Ein Lauf der Aufbewahrung, die Uhr geht `vor_ms` vor; das Portal hat Fehler bis zur Kennung `ack` bestätigt. Ergebnis und
/// gemeldete Ereignisse.
async fn lauf(db: &Arc<PgDb>, vor_ms: i64, ack: Option<f64>) -> (Value, Vec<String>) {
    let (dbp, logs): (Arc<dyn Pool>, _) = (db.clone(), Arc::new(Mutex::new(Vec::<String>::new())));
    let l2 = logs.clone();
    let lr = LogRetention::new(
        Arc::new(move || Some(dbp.clone())),
        Arc::new(|| json!({"timeZone": "Europe/Berlin"})),
        Arc::new(move |e: &str, _d: Value| l2.lock().unwrap().push(e.into())),
        Arc::new(move || ack),
        Arc::new(move || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + vor_ms),
        Arc::new(|| None),
    );
    let out = lr.run_once().await;
    let gemeldet = logs.lock().unwrap().clone();
    (out, gemeldet)
}

async fn zahl(db: &PgDb, sql: &str) -> i64 {
    db.query(sql, &[]).await.unwrap().rows[0]["n"].as_i64().unwrap()
}

const ZWEI_JAHRE: i64 = 731 * 86_400_000;

/// R2-3-3 an der echten Datenbank: Geht die Uhr zwei Jahre vor, bleibt das Protokoll stehen; mit richtiger Uhr räumt
/// derselbe Bestand auf. Prüft zugleich, dass PostgreSQL die Beleg-Abfrage annimmt.
#[tokio::test]
async fn vorgehende_uhr_laesst_das_protokoll_stehen() {
    let Some(db) = frisch("p11_log_uhr").await else { return };
    db.batch(
        "INSERT INTO control_events (event_type, target, value_num, ts_utc, source)
           SELECT 'control_write', 'gridSetpointW', g, now() - g * interval '1 hour', 'test' FROM generate_series(1, 720) g;
         INSERT INTO audit_log (ts_utc, event_type, payload, severity)
           SELECT now() - g * interval '1 hour', 'eos_config_sync', '{}'::jsonb, 'info' FROM generate_series(1, 720) g;",
    )
    .await
    .unwrap();
    let (out, gemeldet) = lauf(&db, ZWEI_JAHRE, None).await;
    assert_eq!(out, json!({"skipped": "clock"}));
    assert_eq!(gemeldet, ["log_retention_deferred_clock"]);
    assert_eq!(zahl(&db, "SELECT count(*)::int AS n FROM control_events").await, 720);
    assert_eq!(zahl(&db, "SELECT count(*)::int AS n FROM audit_log").await, 720);
    let (out, _) = lauf(&db, 0, None).await;
    assert!(out["controlDays"].as_u64().unwrap() >= 15, "{out}");
    assert!(zahl(&db, "SELECT count(*)::int AS n FROM control_events").await < 720);
    db.close();
}

/// R3-2-7 an der echten Datenbank: Eine Box, die erst drei Tage läuft, räumt auf, ohne eine falsche Uhr zu melden: Vom Portal
/// bestätigte Fehler werden nach 24 Stunden verdichtet, der Rest bleibt. Geht ihre Uhr zwei Jahre vor, bleibt alles stehen.
#[tokio::test]
async fn neue_box_verdichtet_bestaetigte_fehler() {
    let Some(db) = frisch("p11_log_neu").await else { return };
    db.batch(
        "INSERT INTO control_events (event_type, target, value_num, ts_utc, source)
           SELECT 'control_write', 'gridSetpointW', g, now() - g * interval '1 hour', 'test' FROM generate_series(1, 72) g;
         INSERT INTO audit_log (ts_utc, event_type, payload, severity)
           SELECT now() - g * interval '1 hour', 'modbus_read_error', '{}'::jsonb, 'error' FROM generate_series(1, 72) g;",
    )
    .await
    .unwrap();
    let (out, gemeldet) = lauf(&db, ZWEI_JAHRE, Some(1e9)).await;
    assert_eq!(out, json!({"skipped": "clock"}));
    assert_eq!(gemeldet, ["log_retention_deferred_clock"]);
    assert_eq!(zahl(&db, "SELECT count(*)::int AS n FROM audit_log").await, 72);
    let (out, gemeldet) = lauf(&db, 0, Some(1e9)).await;
    assert_eq!(gemeldet, ["log_retention"], "{out}");
    assert_eq!(out["portalErrors"], 49, "älter als 24 Stunden: {out}");
    assert_eq!(zahl(&db, "SELECT count(*)::int AS n FROM audit_log").await, 23);
    assert_eq!(zahl(&db, "SELECT sum(n)::int AS n FROM audit_error_15m").await, 49);
    assert_eq!(zahl(&db, "SELECT count(*)::int AS n FROM control_events").await, 72);
    db.close();
}

#[tokio::test]
async fn verdichtet_alte_tage_und_behaelt_junge() {
    let Some(db) = frisch("p11_log").await else { return };
    // 30 Tage control_write (stündlich) + Routine-/Fehler-Einträge im Protokoll.
    db.batch(
        "INSERT INTO control_events (event_type, target, value_num, ts_utc, source)
           SELECT 'control_write', 'gridSetpointW', g, now() - g * interval '1 hour', 'test' FROM generate_series(1, 720) g;
         INSERT INTO audit_log (ts_utc, event_type, payload, severity)
           SELECT now() - g * interval '1 hour', 'eos_config_sync', '{}'::jsonb, 'info' FROM generate_series(1, 720) g;
         INSERT INTO audit_log (ts_utc, event_type, payload, severity)
           SELECT now() - g * interval '1 day', 'modbus_read_error', '{}'::jsonb, 'error' FROM generate_series(1, 90) g;",
    )
    .await
    .unwrap();
    let (out, gemeldet) = lauf(&db, 0, None).await;
    assert!(out.get("error").is_none(), "{out}");
    assert!(out["controlDays"].as_u64().unwrap() >= 15, "{out}");
    assert!(out["errorDays"].as_u64().unwrap() >= 29, "{out}");
    assert_eq!(zahl(&db, "SELECT count(*)::int AS n FROM control_events WHERE ts_utc < now() - interval '16 days'").await, 0);
    assert!(zahl(&db, "SELECT count(*)::int AS n FROM control_events WHERE ts_utc > now() - interval '13 days'").await >= 13 * 24 - 1);
    assert_eq!(
        zahl(&db, "SELECT sum(n)::int AS n FROM control_events_15m").await
            + zahl(&db, "SELECT count(*)::int AS n FROM control_events").await,
        720,
        "jede Zeile verdichtet oder noch da"
    );
    assert_eq!(
        zahl(
            &db,
            "SELECT count(*)::int AS n FROM audit_log WHERE event_type = 'modbus_read_error' AND ts_utc < now() - interval '62 days'"
        )
        .await,
        0
    );
    assert!(
        zahl(&db, "SELECT count(*)::int AS n FROM audit_log WHERE event_type = 'modbus_read_error'").await >= 58,
        "Fehler 60 Tage im Detail"
    );
    assert!(zahl(&db, "SELECT count(*)::int AS n FROM audit_error_episodes").await >= 29);
    assert!(zahl(&db, "SELECT sum(n)::int AS n FROM audit_log_daily").await > 0);
    assert!(gemeldet.iter().any(|e| e == "log_retention"));
    let (again, _) = lauf(&db, 0, None).await;
    assert_eq!(again["deleted"], json!(0), "zweiter Lauf: nichts mehr zu tun");
    db.close();
}
