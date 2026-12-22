//! V-DB P1: Verbindungen in einer abgebrochenen/offenen Transaktion gehen nicht in den Pool zurück. Nur mit
//! `DVHUB_TEST_PG=host:port:pw` (Wegwerf-Datenbank), sonst übersprungen.

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::sql::{Sql, in_transaction};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

async fn db(name: &str) -> Option<Arc<PgDb>> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string());
    let cfg = |n: &str| DbConfig {
        host: host.clone(),
        port,
        name: n.into(),
        user: "postgres".into(),
        password: pw.clone(),
        ssl: false,
        pool_max: Some(1),
    };
    let admin = PgDb::new(cfg("postgres"), 1).ok()?;
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    PgDb::new(cfg(name), 1).ok()
}

/// Migration mit eigenem BEGIN scheitert: die nächste Anweisung darf nicht 25P02 liefern.
#[tokio::test]
async fn fehlgeschlagene_migration_vergiftet_den_pool_nicht() {
    let Some(db) = db("vdb_mig").await else { return };
    let r = db.batch("BEGIN; CREATE TABLE t(a int); INSERT INTO t VALUES ('kein int'); COMMIT;").await;
    assert!(r.is_err());
    let ok = db.query("SELECT 1 AS x", &[]).await.expect("nächste Abfrage läuft");
    assert_eq!(ok.rows[0]["x"], json!(1));
    db.close();
}

/// Abgebrochene Transaktion (Future verworfen): spätere Schreibvorgänge landen nicht in der fremden Transaktion.
#[tokio::test]
async fn verworfene_transaktion_uebernimmt_keine_fremden_schreibvorgaenge() {
    let Some(db) = db("vdb_tx").await else { return };
    db.batch("CREATE TABLE t(a int)").await.unwrap();
    let d = db.clone();
    let r = tokio::time::timeout(
        Duration::from_millis(200),
        in_transaction(d.as_ref(), |c| Box::pin(async move { c.query("SELECT pg_sleep(5)", &[]).await })),
    )
    .await;
    assert!(r.is_err(), "Zeitgrenze greift");
    db.query("INSERT INTO t VALUES (1)", &[]).await.unwrap();
    // Ein zweiter Pool (eigene Verbindung) muss die Zeile sehen: nur Festgeschriebenes ist dort sichtbar.
    let other = PgDb::new(db.config.clone(), 1).unwrap();
    let n = other.query("SELECT count(*)::int AS n FROM t", &[]).await.unwrap();
    assert_eq!(n.rows[0]["n"], json!(1), "Schreibvorgang wurde festgeschrieben");
    other.close();
    db.close();
}
