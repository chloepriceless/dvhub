//! Typisierte Abfragen gegen eine eigene, leere Wegwerf-Datenbank (`DVHUB_P12_WEGWERF`, z. B.
//! `host=pg-12-wegwerf port=5432 db=postgres user=postgres`): `SELECT pg_typeof($1)…` prüft, dass die Parameter über
//! [`typed_params`](dvhub_history::pg::typed_params) als **echte** Typen ankommen (INT8/FLOAT8/TEXT/BOOL/BYTEA/
//! TIMESTAMPTZ/_text, `null` als UNKNOWN) – über alle Abfragewege der Historie: [`unnamed_query`]/[`unnamed_each`]
//! (Raw-Pfad), [`PortDb`](dvhub_history::pg::PortDb) direkt und [`timed_query`] über `PortDb` als Pool. Ohne
//! typisierte Parameter (untypisierter Text, OID UNKNOWN) meldete `pg_typeof` für alle `text`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::pg::{PortDb, Sql, TypedValue, bytea_param, rows_to_json, typed_param};
use dvhub_history::store::{timed_query, unnamed_each, unnamed_query};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

const TYPED_SQL: &str = "SELECT pg_typeof($1)::text AS t_int, pg_typeof($2)::text AS t_float, pg_typeof($3)::text AS t_text, \
                         pg_typeof($4)::text AS t_bool, pg_typeof($5)::text AS t_bytes, pg_typeof($6)::text AS t_time, \
                         pg_typeof($7)::text AS t_array, $8::text IS NULL AS t_null";

fn typed_params() -> Vec<Value> {
    vec![
        json!(42),
        json!(1.5),
        json!("grid_import_w"),
        json!(true),
        bytea_param(&[0xab, 1]),
        json!("2026-06-15T10:00:00.000Z"),
        json!(["a", "b"]),
        Value::Null,
    ]
}

/// Die echten Typen in der Datenbank (nicht `text`!); `t_null` läuft als UNKNOWN/NULL mit.
fn assert_typen(row: &Map<String, Value>, wo: &str) {
    assert_eq!(row["t_int"], json!("bigint"), "{wo}: Zahl muss als INT8 ankommen");
    assert_eq!(row["t_float"], json!("double precision"), "{wo}: Kommazahl muss als FLOAT8 ankommen");
    assert_eq!(row["t_text"], json!("text"), "{wo}: Text bleibt TEXT");
    assert_eq!(row["t_bool"], json!("boolean"), "{wo}: Bool als BOOL");
    assert_eq!(row["t_bytes"], json!("bytea"), "{wo}: Bytes als BYTEA ankommen");
    assert_eq!(row["t_time"], json!("timestamp with time zone"), "{wo}: ISO-Zeit als TIMESTAMPTZ");
    assert_eq!(row["t_array"], json!("text[]"), "{wo}: Liste als _text");
    assert_eq!(row["t_null"], json!(true), "{wo}: null als NULL");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn query_typed_truee_typen_an_der_db() {
    let spec =
        std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt – scripts/in-builder.sh startet die Wegwerf-Datenbank selbst");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    // Sicherung: nur ein Wegwerf-Server (Name enthält „wegwerf“); dort je Lauf eine frische Datenbank.
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch("DROP DATABASE IF EXISTS p12_query_typed WITH (FORCE)").await.unwrap();
    admin.batch("CREATE DATABASE p12_query_typed").await.unwrap();
    admin.close();
    o.insert("name".into(), json!("p12_query_typed"));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    let raw: dvhub_core::ports::Db = db.clone();
    let port = PortDb(raw.clone());

    // Mapping selbst: die Zuordnung Zahl/String/Bool/Bytes/Zeit/Liste/null auf die TypedValue-Seite.
    assert!(matches!(typed_param(&json!(7)), TypedValue::Int(7)));
    assert!(matches!(typed_param(&json!(1.5)), TypedValue::Float(_)));
    assert!(matches!(typed_param(&json!("x")), TypedValue::Text(_)));
    assert!(matches!(typed_param(&json!("2026-06-15T10:00:00.000Z")), TypedValue::TimeMs(_)));
    assert!(matches!(typed_param(&bytea_param(&[1])), TypedValue::Bytes(_)));
    assert!(matches!(typed_param(&json!(["a"])), TypedValue::TextArray(_)));
    assert!(matches!(typed_param(&Value::Null), TypedValue::Null));

    let params = typed_params();
    // Raw-Pfad der Historie (unbenannte Anweisung, [`unnamed_query`]).
    let rows = unnamed_query(&raw, TYPED_SQL, &params).await.unwrap();
    assert_typen(rows.first().expect("eine Zeile"), "unnamed_query");
    // Raw-Pfad, Zeile für Zeile ([`unnamed_each`]).
    let seen: Arc<Mutex<Option<Map<String, Value>>>> = Arc::new(Mutex::new(None));
    let sink = seen.clone();
    unnamed_each(&raw, TYPED_SQL, &params, move |row| {
        let v = rows_to_json(std::slice::from_ref(row))?;
        *sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = v.into_iter().next();
        Ok(())
    })
    .await
    .unwrap();
    assert_typen(seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().expect("eine Zeile"), "unnamed_each");
    // PortDb-Abfrageweg direkt (eine Anweisung je Verbindung).
    let rows = port.query(TYPED_SQL, &params).await.unwrap();
    assert_typen(rows.first().expect("eine Zeile"), "PortDb::query");
    // PortDb-Abfrageweg über `timed_query` (Pool-Pfad: `connect_sql` → Verbindung der Historie).
    let rows = timed_query(&port, TYPED_SQL, &params).await.unwrap();
    assert_typen(rows.first().expect("eine Zeile"), "timed_query(PortDb)");
    // Zeitwert kommt als derselbe Zeitpunkt an (TIMESTAMPTZ, keine Text-Um deutung).
    let t = db.query("SELECT $1::timestamptz = '2026-06-15T10:00:00Z' AS same", &[json!("2026-06-15T10:00:00.000Z")]).await.unwrap();
    assert_eq!(t.scalar("same"), Some(&json!(true)));
}
