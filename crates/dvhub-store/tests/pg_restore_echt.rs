//! V-DB P1: Wiederherstellung und Aufräumen mit echten Programmen (pg_dump/pg_restore/psql) gegen die Wegwerf-Datenbank.
//! Nur mit `DVHUB_TEST_PG=host:port:pw` UND `DVHUB_TEST_PG_BIN=<Ordner mit pg_dump, pg_restore, psql>`, sonst übersprungen.

#![allow(clippy::unwrap_used)]

use dvhub_store::db_backup::{PgRuntime, SysRunner, cleanup_restore_leftovers, dump_to_file, run_db_restore};
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::sql::Sql;
use serde_json::{Value, json};
use std::sync::Arc;

struct Env {
    host: String,
    port: u16,
    pw: String,
    rt: PgRuntime,
}

fn env() -> Option<Env> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let bin = std::env::var("DVHUB_TEST_PG_BIN").ok()?;
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string());
    let rt = PgRuntime { direct: true, bin_dir: bin, admin_user: "postgres".into(), admin_password: pw.clone() };
    Some(Env { host, port, pw, rt })
}

fn db(e: &Env, name: &str) -> Arc<PgDb> {
    PgDb::new(
        DbConfig {
            host: e.host.clone(),
            port: e.port,
            name: name.into(),
            user: "postgres".into(),
            password: e.pw.clone(),
            ssl: false,
            pool_max: Some(2),
        },
        2,
    )
    .unwrap()
}

fn dbj(e: &Env, name: &str) -> Value {
    json!({"host": e.host, "port": e.port, "name": name, "user": "postgres", "password": e.pw})
}

async fn names(admin: &PgDb) -> Vec<String> {
    admin
        .query("SELECT datname FROM pg_database", &[])
        .await
        .unwrap()
        .rows
        .iter()
        .filter_map(|r| r["datname"].as_str().map(str::to_string))
        .collect()
}

async fn count(d: &PgDb) -> i64 {
    d.query("SELECT count(*)::int AS n FROM messwerte", &[]).await.unwrap().rows[0]["n"].as_i64().unwrap()
}

#[tokio::test]
async fn wiederherstellung_erfolg_und_abgeschnittener_dump() {
    let Some(e) = env() else { return };
    let admin = db(&e, "postgres");
    let main = "vdb_rs_main";
    admin.batch(&format!("DROP DATABASE IF EXISTS {main} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {main}")).await.unwrap();
    let d = db(&e, main);
    d.batch("CREATE EXTENSION IF NOT EXISTS timescaledb").await.unwrap();
    d.batch("CREATE TABLE messwerte (ts timestamptz NOT NULL, v double precision)").await.unwrap();
    d.batch("SELECT create_hypertable('messwerte', 'ts')").await.unwrap();
    d.batch("INSERT INTO messwerte SELECT now() - g * interval '1 hour', g FROM generate_series(1, 100) g").await.unwrap();
    let file = std::env::temp_dir().join(format!("vdb-restore-{}.dump", std::process::id()));
    let f = file.to_string_lossy().to_string();
    let r = dump_to_file("full", &dbj(&e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    // Zustand nach dem Dump ändern: nur eine echte Wiederherstellung bringt die 100 Zeilen zurück.
    d.batch("DELETE FROM messwerte WHERE v > 10").await.unwrap();
    assert_eq!(count(&d).await, 10);
    d.close();

    // 1) Erfolg
    let r = run_db_restore(&dbj(&e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let d = db(&e, main);
    assert_eq!(count(&d).await, 100, "Daten aus dem Dump");
    let n = names(&admin).await;
    assert!(!n.iter().any(|x| x.contains("_restore_")), "keine Reste: {n:?}");
    d.batch("DELETE FROM messwerte WHERE v > 20").await.unwrap();
    assert_eq!(count(&d).await, 20);
    d.close();

    // 2) abgeschnittener Dump: Inhaltsverzeichnis lesbar, Daten fehlen
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() * 6 / 10]).unwrap();
    let r = run_db_restore(&dbj(&e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(false), "{r}");
    let d = db(&e, main);
    assert_eq!(count(&d).await, 20, "bisherige Datenbank unverändert");
    let n = names(&admin).await;
    assert!(!n.iter().any(|x| x.contains("_restore_")), "keine Reste: {n:?}");
    d.close();

    // 3) Aufräumen: Reste neben vorhandener Hauptdatenbank
    admin.batch("CREATE DATABASE vdb_rs_main_restore_5").await.unwrap();
    admin.batch("CREATE DATABASE vdb_rs_main_vor_restore_4").await.unwrap();
    let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
    assert_eq!(c["dropped"].as_array().unwrap().len(), 2, "{c}");
    assert!(!names(&admin).await.iter().any(|x| x.contains("_restore_")));
    // 4) Hauptdatenbank fehlt, beiseite gelegte da → zurückbenannt
    admin.batch(&format!("ALTER DATABASE {main} RENAME TO vdb_rs_main_vor_restore_7")).await.unwrap();
    let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
    assert_eq!(c["restored"], json!("vdb_rs_main_vor_restore_7"), "{c}");
    assert!(names(&admin).await.contains(&main.to_string()));
    // 5) Strom weg beim Umschalten, danach legt das Startskript eine LEERE Hauptdatenbank an: die beiseite gelegte kommt zurück
    admin.batch(&format!("ALTER DATABASE {main} RENAME TO vdb_rs_main_vor_restore_8")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {main}")).await.unwrap();
    let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
    assert_eq!(c["restored"], json!("vdb_rs_main_vor_restore_8"), "{c}");
    let d = db(&e, main);
    assert_eq!(count(&d).await, 20, "die Daten sind wieder da");
    d.close();
    assert!(!names(&admin).await.iter().any(|x| x.contains("_restore_")));
    admin.batch(&format!("DROP DATABASE IF EXISTS {main} WITH (FORCE)")).await.unwrap();
    let _ = std::fs::remove_file(&file);
}
