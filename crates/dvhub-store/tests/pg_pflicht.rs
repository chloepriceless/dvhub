//! Sperre gegen stille Lücken: Im Bau-Container (`scripts/in-builder.sh` setzt `DVHUB_WEGWERF=1` und startet eine
//! Wegwerf-Datenbank) MUSS `DVHUB_TEST_PG` gesetzt und erreichbar sein. Die `pg_*`-Tests überspringen sich sonst selbst
//! und melden trotzdem „ok“ – so liefen sie bis 23.12.2026 in keiner Prüfung (lokal nicht und nicht auf GitHub).
//! Außerhalb des Bau-Containers (kein `DVHUB_WEGWERF`) prüft dieser Test nichts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::sql::Sql;
use serde_json::json;

#[tokio::test]
async fn im_bau_container_laufen_die_pg_tests_wirklich() {
    if std::env::var("DVHUB_WEGWERF").is_err() {
        eprintln!("kein Bau-Container (DVHUB_WEGWERF fehlt) – nichts zu prüfen");
        return;
    }
    let v = std::env::var("DVHUB_TEST_PG")
        .expect("Bau-Container ohne DVHUB_TEST_PG: die pg_*-Tests würden sich still überspringen (scripts/in-builder.sh)");
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (
        p.next().expect("host").to_string(),
        p.next().and_then(|x| x.parse::<u16>().ok()).expect("DVHUB_TEST_PG = host:port:pw"),
        p.next().expect("pw").to_string(),
    );
    let db = PgDb::new(
        DbConfig { host, port, name: "postgres".into(), user: "postgres".into(), password: pw, ssl: false, pool_max: Some(1) },
        1,
    )
    .expect("Verbindungseinstellungen");
    let antwort = db.query("SELECT 1 AS eins", &[]).await.expect("Wegwerf-Datenbank aus DVHUB_TEST_PG nicht erreichbar");
    assert_eq!(antwort.rows[0]["eins"], json!(1));
    db.close();
}
