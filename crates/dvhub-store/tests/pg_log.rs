//! Log-Aufbewahrung gegen echte TimescaleDB (`DVHUB_TEST_PG=host:port:pw`, sonst übersprungen).

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::log_retention::LogRetention;
use dvhub_store::sql::{Pool, Sql};
use dvhub_store::telemetry_store_pg::{ensure_pg_schema, run_pending_migrations};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// R2-3-3 an der echten Datenbank: Geht die Uhr zwei Jahre vor, bleibt das Protokoll stehen; mit richtiger Uhr räumt
/// derselbe Bestand auf. Prüft zugleich, dass PostgreSQL die Beleg-Abfrage annimmt.
#[tokio::test]
async fn vorgehende_uhr_laesst_das_protokoll_stehen() {
    let Ok(v) = std::env::var("DVHUB_TEST_PG") else { return };
    let mut p = v.splitn(3, ':');
    let (host, port, pw): (String, u16, String) = (p.next().unwrap().into(), p.next().unwrap().parse().unwrap(), p.next().unwrap().into());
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
    admin.batch("DROP DATABASE IF EXISTS p11_log_uhr WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p11_log_uhr").await.unwrap();
    admin.close();
    let db = PgDb::new(cfg("p11_log_uhr"), 3).unwrap();
    ensure_pg_schema(db.as_ref()).await.unwrap();
    run_pending_migrations(db.as_ref(), true).await.unwrap();
    db.batch(
        "INSERT INTO control_events (event_type, target, value_num, ts_utc, source)
           SELECT 'control_write', 'gridSetpointW', g, now() - g * interval '1 hour', 'test' FROM generate_series(1, 720) g;
         INSERT INTO audit_log (ts_utc, event_type, payload, severity)
           SELECT now() - g * interval '1 hour', 'eos_config_sync', '{}'::jsonb, 'info' FROM generate_series(1, 720) g;",
    )
    .await
    .unwrap();
    let jetzt = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let lauf = |vor_ms: i64| {
        let (dbp, logs): (Arc<dyn Pool>, _) = (db.clone(), Arc::new(Mutex::new(Vec::<String>::new())));
        let l2 = logs.clone();
        let lr = LogRetention::new(
            Arc::new(move || Some(dbp.clone())),
            Arc::new(|| json!({"timeZone": "Europe/Berlin"})),
            Arc::new(move |e: &str, _d: Value| l2.lock().unwrap().push(e.into())),
            Arc::new(|| None),
            Arc::new(move || jetzt() + vor_ms),
            Arc::new(|| None),
        );
        async move { (lr.run_once().await, logs.lock().unwrap().clone()) }
    };
    let n = |q: &'static str| {
        let db = db.clone();
        async move { db.query(q, &[]).await.unwrap().rows[0]["n"].as_i64().unwrap() }
    };
    let (out, gemeldet) = lauf(731 * 86_400_000).await;
    assert_eq!(out, json!({"skipped": "clock"}));
    assert_eq!(gemeldet, ["log_retention_deferred_clock"]);
    assert_eq!(n("SELECT count(*)::int AS n FROM control_events").await, 720);
    assert_eq!(n("SELECT count(*)::int AS n FROM audit_log").await, 720);
    let (out, _) = lauf(0).await;
    assert!(out["controlDays"].as_u64().unwrap() >= 15, "{out}");
    assert!(n("SELECT count(*)::int AS n FROM control_events").await < 720);
    db.close();
}

#[tokio::test]
async fn verdichtet_alte_tage_und_behaelt_junge() {
    let Ok(v) = std::env::var("DVHUB_TEST_PG") else { return };
    let mut p = v.splitn(3, ':');
    let (host, port, pw): (String, u16, String) = (p.next().unwrap().into(), p.next().unwrap().parse().unwrap(), p.next().unwrap().into());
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
    admin.batch("DROP DATABASE IF EXISTS p11_log WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p11_log").await.unwrap();
    admin.close();
    let db = PgDb::new(cfg("p11_log"), 3).unwrap();
    ensure_pg_schema(db.as_ref()).await.unwrap();
    run_pending_migrations(db.as_ref(), true).await.unwrap();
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
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let l2 = logs.clone();
    let dbp: Arc<dyn Pool> = db.clone();
    let lr = LogRetention::new(
        Arc::new(move || Some(dbp.clone())),
        Arc::new(|| json!({"timeZone": "Europe/Berlin"})),
        Arc::new(move |e: &str, _d: Value| l2.lock().unwrap().push(e.into())),
        Arc::new(|| None),
        Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64),
        Arc::new(|| None),
    );
    let out = lr.run_once().await;
    assert!(out.get("error").is_none(), "{out}");
    assert!(out["controlDays"].as_u64().unwrap() >= 15, "{out}");
    assert!(out["errorDays"].as_u64().unwrap() >= 29, "{out}");
    let n = |q: &'static str| {
        let db = db.clone();
        async move { db.query(q, &[]).await.unwrap().rows[0]["n"].as_i64().unwrap() }
    };
    assert_eq!(n("SELECT count(*)::int AS n FROM control_events WHERE ts_utc < now() - interval '16 days'").await, 0);
    assert!(n("SELECT count(*)::int AS n FROM control_events WHERE ts_utc > now() - interval '13 days'").await >= 13 * 24 - 1);
    assert_eq!(
        n("SELECT sum(n)::int AS n FROM control_events_15m").await + n("SELECT count(*)::int AS n FROM control_events").await,
        720,
        "jede Zeile verdichtet oder noch da"
    );
    assert_eq!(
        n("SELECT count(*)::int AS n FROM audit_log WHERE event_type = 'modbus_read_error' AND ts_utc < now() - interval '62 days'").await,
        0
    );
    assert!(n("SELECT count(*)::int AS n FROM audit_log WHERE event_type = 'modbus_read_error'").await >= 58, "Fehler 60 Tage im Detail");
    assert!(n("SELECT count(*)::int AS n FROM audit_error_episodes").await >= 29);
    assert!(n("SELECT sum(n)::int AS n FROM audit_log_daily").await > 0);
    assert!(logs.lock().unwrap().iter().any(|e| e == "log_retention"));
    let again = lr.run_once().await;
    assert_eq!(again["deleted"], json!(0), "zweiter Lauf: nichts mehr zu tun");
    db.close();
}
