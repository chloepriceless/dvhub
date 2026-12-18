//! Nachprüfung (Zweitaugen): verhalten sich typisierte Parameter wie node-pg (untypisierter Text, Typ aus dem
//! Zusammenhang)? Gegen die Wegwerf-Datenbank (`DVHUB_P12_WEGWERF`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::pg::{PortDb, Sql};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};

async fn port(name: &str) -> PortDb {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")));
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch(&format!("DROP DATABASE IF EXISTS {n} WITH (FORCE)", n = name)).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    o.insert("name".into(), json!(name));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    PortDb(db.clone())
}

async fn one(p: &PortDb, sql: &str, params: Vec<Value>) -> Result<Value, String> {
    p.query(sql, &params).await.map(|r| r.rows.first().and_then(|r| r.get("v")).cloned().unwrap_or(Value::Null)).map_err(|e| e.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typisierte_parameter_wie_node_pg() {
    let p = port("p12_typed_semantik_a").await;
    let mut bad: Vec<String> = Vec::new();
    // Werte kommen unverändert an.
    chk(&mut bad, "Liste", one(&p, "SELECT $1::text[] AS v", vec![json!(["a", "b"])]).await, Ok(json!(["a", "b"])));
    chk(&mut bad, "leere Liste", one(&p, "SELECT $1::text[] AS v", vec![json!([])]).await, Ok(json!([])));
    chk(&mut bad, "?", one(&p, "SELECT $1::text AS v", vec![json!(5)]).await, Ok(json!("5")));
    chk(&mut bad, "?", one(&p, "SELECT $1::text AS v", vec![json!(1.5)]).await, Ok(json!("1.5")));
    // node-pg: Typ ergibt sich aus dem Zusammenhang.
    chk(
        &mut bad,
        "ISO-Zeit als Text vergleichen",
        one(&p, "SELECT ($1 = '2026-06-15T10:00:00.000Z') AS v", vec![json!("2026-06-15T10:00:00.000Z")]).await,
        Ok(json!(true)),
    );
    chk(&mut bad, "?", one(&p, "SELECT ('5' = $1::text) AS v", vec![json!("5")]).await, Ok(json!(true)));
    chk(&mut bad, "Ganzzahl gegen numeric", one(&p, "SELECT (3.5 > $1) AS v", vec![json!(2)]).await, Ok(json!(true)));
    assert!(bad.is_empty(), "Abweichungen:\n{}", bad.join("\n"));
}

fn chk(bad: &mut Vec<String>, what: &str, got: Result<Value, String>, want: Result<Value, String>) {
    if got != want {
        bad.push(format!("{what}: {got:?} statt {want:?}"));
    }
}

/// Bekannte, nicht ausgenutzte Unterschiede zu node-pg (Typ aus dem Zusammenhang): Texte tragen jetzt den Typ TEXT,
/// ISO-Zeiten TIMESTAMPTZ. Der Test hält den heutigen Stand fest; geändert werden muss er nur, wenn jemand eine Abfrage
/// schreibt, die sich darauf verlässt (die vorhandenen SQL-Texte casten ihre Parameter oder bekommen volle ISO-Zeiten).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bekannte_unterschiede_zu_node_pg() {
    let p = port("p12_typed_semantik_b").await;
    let e = |r: Result<Value, String>| r.expect_err("sollte scheitern");
    assert!(e(one(&p, "SELECT (now() > $1) AS v", vec![json!("2020-01-01")]).await).contains("timestamp with time zone > text"));
    assert!(e(one(&p, "SELECT (3 > $1) AS v", vec![json!("2")]).await).contains("integer > text"));
    assert!(e(one(&p, "SELECT (1 = ANY($1)) AS v", vec![json!([1, 2])]).await).contains("integer = text"));
    assert_eq!(one(&p, "SELECT $1::text AS v", vec![json!("2026-06-15T10:00:00.000Z")]).await, Ok(json!("2026-06-15 10:00:00+00")));
}
