//! Rohdaten-Ausweichpfad der Historie gegen Node (`telemetry-store-pg.js` `listAggregatedEnergySlots` @84694cce,
//! 1339–1420): Aufnahme `data/aggregated-node.json.gz` (`fixtures/aggregated-node.mjs`, nur erfundene Werte). Je
//! Szenario SQL-Text, Parameter und Ergebnis (JSON-Text, Schlüsselreihenfolge wie Node).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::http::json_text;
use dvhub_history::pg::{DbError, DbResult, Pool, Rows, Sql};
use dvhub_history::store::{HistoryStore, PgHistoryStore};
use serde_json::{Value, json};
use std::io::Read;
use std::sync::{Arc, Mutex};

fn load() -> Vec<Value> {
    let gz = include_bytes!("data/aggregated-node.json.gz");
    let mut s = String::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut s).unwrap();
    serde_json::from_str::<Value>(&s).unwrap().as_array().cloned().unwrap()
}

/// Attrappe: Tabellenprüfung nach `ready`, die Rohabfrage liefert die Zeilen des Szenarios.
struct Fake {
    ready: bool,
    rows: Vec<Value>,
    calls: Mutex<Vec<Value>>,
}

#[async_trait]
impl Sql for Fake {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        if sql.contains("to_regclass('telemetry_live_since')") {
            let r = json!({ "ok": self.ready }).as_object().cloned().unwrap();
            return Ok(Rows { rows: vec![r], row_count: 1 });
        }
        self.calls.lock().unwrap().push(json!({ "sql": sql, "params": params }));
        if sql.contains("weight_s AS resolution_seconds") {
            let rows: Vec<_> = self.rows.iter().map(|r| r.as_object().cloned().unwrap()).collect();
            return Ok(Rows { row_count: rows.len() as u64, rows });
        }
        Err(DbError::msg(format!("unerwartet: {sql}")))
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

#[async_trait]
impl Pool for Fake {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(Conn(self)))
    }
}

struct Conn<'a>(&'a Fake);

#[async_trait]
impl Sql for Conn<'_> {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.0.query(sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch(sql).await
    }
}

fn is_default(s: &Value) -> bool {
    s["bucket"] == json!(900) && s["scopes"] == json!(["history", "live"])
}

/// Über die Ablage der Historie (`PgHistoryStore`, Weg ohne `ctx.db`-Port): wie Node mit `bucketSeconds: 900,
/// scopes: ['history', 'live']`.
#[tokio::test]
async fn ablage_wie_node() {
    let mut n = 0;
    for s in load().iter().filter(|s| is_default(s)) {
        let fake = Arc::new(Fake {
            ready: s["ready"] == json!(true),
            rows: s["rows"].as_array().cloned().unwrap(),
            calls: Mutex::new(Vec::new()),
        });
        let store = PgHistoryStore::new(
            fake.clone(),
            Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore) as Arc<dyn dvhub_core::ports::PriceStore>),
            Arc::new(|| 0),
        );
        let got = store.list_aggregated_energy_slots(s["start"].as_str().unwrap(), s["end"].as_str().unwrap()).await.unwrap();
        let name = s["name"].as_str().unwrap();
        let got = got.unwrap_or_else(|| panic!("{name}: Ausweichpfad fehlt"));
        assert_eq!(json_text(&json!(got)), json_text(&s["result"]), "{name}: Ergebnis");
        let calls = fake.calls.lock().unwrap().clone();
        let node: Vec<Value> =
            s["calls"].as_array().unwrap().iter().filter(|c| c["sql"].as_str().unwrap().contains("weight_s AS")).cloned().collect();
        assert_eq!(calls, node, "{name}: Abfragen");
        n += 1;
    }
    assert!(n >= 40, "{n} Szenarien");
}

/// Reine Bausteine für alle Szenarien (auch andere Bucket-Größen, eine oder keine Scope-Liste, Minuten-Tabellen da).
#[test]
fn bausteine_wie_node() {
    use dvhub_history::aggregated_slots::{aggregate_rows, aggregated_slots_params, aggregated_slots_sql};
    let all = load();
    for s in &all {
        let name = s["name"].as_str().unwrap();
        let scopes: Vec<&str> = s["scopes"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap()).collect()).unwrap_or_default();
        let call = s["calls"].as_array().unwrap().iter().rfind(|c| c["sql"].as_str().unwrap().contains("weight_s AS")).unwrap();
        assert_eq!(aggregated_slots_sql(scopes.len(), s["ready"] == json!(true), None), call["sql"].as_str().unwrap(), "{name}: SQL");
        assert_eq!(
            json!(aggregated_slots_params(s["start"].as_str().unwrap(), s["end"].as_str().unwrap(), &scopes)),
            call["params"],
            "{name}: Parameter"
        );
        let rows: Vec<_> = s["rows"].as_array().unwrap().iter().map(|r| r.as_object().cloned().unwrap()).collect();
        let got = aggregate_rows(&rows, s["bucket"].as_i64().unwrap());
        assert_eq!(json_text(&json!(got)), json_text(&s["result"]), "{name}: Ergebnis");
    }
    assert_eq!(all.len(), 50);
}

/// Geordnete Eingabe (wie aus der Datenbank) fasst gleich zusammen wie die ungeordnete.
#[test]
fn geordnet_wie_ungeordnet() {
    use dvhub_history::aggregated_slots::{RawSample, SlotAggregator, aggregate_rows};
    for s in load().iter().filter(|s| s["name"].as_str().unwrap().starts_with("zufall")) {
        let rows: Vec<_> = s["rows"].as_array().unwrap().iter().map(|r| r.as_object().cloned().unwrap()).collect();
        let bucket = s["bucket"].as_i64().unwrap();
        let mut agg = SlotAggregator::new(bucket);
        for r in &rows {
            agg.push_ordered(RawSample::from_json(r).unwrap());
        }
        assert_eq!(json!(agg.finish()), json!(aggregate_rows(&rows, bucket)), "{}", s["name"]);
    }
}

/// Wie `fixtures/aggregated-db-node.mjs` an der DB-Kopie über `ctx.db` (gestreamter Weg): je Zeitraum und Lauf nur
/// Anzahl, Prüfsumme und Zeit. Läuft nur mit `DVHUB_P12_PG`, liest nur.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn ausweichpfad_wie_node_an_echter_db() {
    use sha2::Digest;
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let mut o = serde_json::Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    let pg = dvhub_store::db_client::PgDb::new(dvhub_store::db_client::DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    let pool: Arc<dyn Pool> = Arc::new(dvhub_history::pg::PortDb(pg.clone() as dvhub_core::Db));
    let store = PgHistoryStore::with_raw(
        pool,
        pg.clone() as dvhub_core::Db,
        Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore) as Arc<dyn dvhub_core::ports::PriceStore>),
        Arc::new(|| 0),
    );
    let sha = |v: &Value| hex::encode(sha2::Sha256::digest(json_text(v).as_bytes()))[..16].to_string();
    let ranges: Vec<(String, String, String)> = serde_json::from_str(include_str!("fixtures/aggregated-db-zeitraeume.json")).unwrap();
    let only = std::env::var("P12_NUR").ok();
    for (name, start, end) in ranges {
        if only.as_deref().is_some_and(|o| !o.split(',').any(|x| x == name)) {
            continue;
        }
        for run in [1, 2] {
            let t = std::time::Instant::now();
            let v = store.list_aggregated_energy_slots(&start, &end).await.unwrap().unwrap();
            println!("{name} lauf{run} {} {} {}ms", v.len(), sha(&json!(v)), t.elapsed().as_millis());
        }
    }
}
