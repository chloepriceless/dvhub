//! Golden-Vergleich der Nachträge aus Rohwerten gegen Node 22 (`fixtures/backfill-node.mjs` → `data/backfill-node.json`):
//! `backfill_coverage` und `backfill_pv_ac` – SQL-Texte, Parameter, Ablauf (Warteschlange, Pause, 24-h-Ruhe, Fehler,
//! `isDone`) und Zahl der Uhr-Aufrufe gegen eine Attrappen-Datenbank mit Drehbuch.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_history::backfill_coverage::{self as cov, CoverageBackfill};
use dvhub_history::backfill_pv_ac::{self as pva, PvAcBackfill};
use dvhub_history::pg::{DbError, DbResult, Pool, Row, Rows, Sql};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

fn fixture() -> Value {
    serde_json::from_str(include_str!("data/backfill-node.json")).unwrap()
}

fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        o => o.clone(),
    }
}

#[test]
fn sql_texte_und_parameter_wie_node() {
    let f = fixture();
    let s = &f["sql"];
    assert_eq!(cov::OPEN_DAYS_SQL, s["OPEN_DAYS"].as_str().unwrap());
    assert_eq!(cov::META_TYPE_SQL, s["META_TYPE"].as_str().unwrap());
    assert_eq!(cov::coverage_update_sql("jsonb"), s["UPDATE_jsonb"].as_str().unwrap());
    assert_eq!(cov::coverage_update_sql("text"), s["UPDATE_text"].as_str().unwrap());
    assert_eq!(pva::PV_AC_FIRST_RAW_SQL, s["FIRST"].as_str().unwrap());
    assert_eq!(pva::PV_AC_OPEN_DAYS_SQL, s["PVAC_OPEN"].as_str().unwrap());
    assert_eq!(pva::PV_AC_INSERT_SQL, s["PVAC_INSERT"].as_str().unwrap());
    // Parameter: Reihenfolge der Roh-Reihen ist in Node die der `Set`-Einfügung, hier dieselbe Liste.
    assert_eq!(norm(&Value::Array(cov::coverage_update_params("A", "B"))), norm(&f["params"]));
    assert_eq!(cov::COVERAGE_RESCAN_MS, f["consts"]["rescan"].as_i64().unwrap());
    assert_eq!(cov::COVERAGE_PAUSE_FACTOR, f["consts"]["factor"].as_i64().unwrap());
}

// ── Attrappen-Datenbank ───────────────────────────────────────────────────────────────────────────────────────────

struct Inner {
    queues: Mutex<HashMap<String, VecDeque<Value>>>,
    last: Mutex<HashMap<String, Value>>,
    calls: Mutex<Vec<Value>>,
    t: Arc<AtomicI64>,
    slow: HashMap<String, i64>,
}

struct FakeDb(Arc<Inner>);
struct FakeConn(Arc<Inner>);

fn name_of(sql: &str) -> (&'static str, Option<&'static str>) {
    if sql == cov::META_TYPE_SQL {
        ("META", None)
    } else if sql == cov::OPEN_DAYS_SQL {
        ("OPEN", None)
    } else if sql == cov::coverage_update_sql("jsonb") {
        ("UPDATE", Some("jsonb"))
    } else if sql == cov::coverage_update_sql("text") {
        ("UPDATE", Some("text"))
    } else if sql == pva::PV_AC_FIRST_RAW_SQL {
        ("FIRST", None)
    } else if sql == pva::PV_AC_OPEN_DAYS_SQL {
        ("PVAC_OPEN", None)
    } else if sql == pva::PV_AC_INSERT_SQL {
        ("PVAC_INSERT", None)
    } else {
        ("OTHER", None)
    }
}

#[async_trait]
impl Sql for FakeConn {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        let (name, variant) = name_of(sql);
        // Node ruft ohne Parameter `query(sql)` – dort fehlt der Schlüssel.
        let mut call = json!({ "name": name });
        if !params.is_empty() {
            call["params"] = json!(params);
        }
        if let Some(v) = variant {
            call["sql"] = json!(v);
        }
        self.0.calls.lock().unwrap().push(call);
        if let Some(ms) = self.0.slow.get(name) {
            self.0.t.fetch_add(*ms, Ordering::SeqCst);
        }
        // Drehbuch: die letzte Antwort bleibt stehen (wie `q.length > 1 ? q.shift() : q[0]`).
        let r = {
            let mut q = self.0.queues.lock().unwrap();
            let mut last = self.0.last.lock().unwrap();
            match q.get_mut(name) {
                Some(d) if d.len() > 1 => {
                    let v = d.pop_front().unwrap();
                    last.insert(name.into(), v.clone());
                    Some(v)
                }
                Some(d) if d.len() == 1 => {
                    let v = d.front().unwrap().clone();
                    last.insert(name.into(), v.clone());
                    Some(v)
                }
                _ => None,
            }
        };
        let Some(r) = r else { return Ok(Rows::default()) };
        if let Some(e) = r.get("error").and_then(Value::as_str) {
            return Err(DbError::msg(e));
        }
        let rows: Vec<Row> =
            r.get("rows").and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_object().unwrap().clone()).collect()).unwrap_or_default();
        Ok(Rows { row_count: r.get("rowCount").and_then(Value::as_u64).unwrap_or(rows.len() as u64), rows })
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

#[async_trait]
impl Sql for FakeDb {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        FakeConn(self.0.clone()).query(sql, params).await
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

#[async_trait]
impl Pool for FakeDb {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(FakeConn(self.0.clone())))
    }
}

#[tokio::test]
async fn ablauf_wie_node() {
    let f = fixture();
    let rows = f["scenarios"].as_array().unwrap();
    assert!(rows.len() >= 20);
    for sc in rows {
        let name = sc["name"].as_str().unwrap();
        let t = Arc::new(AtomicI64::new(sc.get("start").and_then(Value::as_i64).unwrap_or(0)));
        let tick = sc.get("tick").and_then(Value::as_i64).unwrap_or(0);
        let now_calls = Arc::new(AtomicI64::new(0));
        let (t2, nc2) = (t.clone(), now_calls.clone());
        let now = move || {
            nc2.fetch_add(1, Ordering::SeqCst);
            t2.fetch_add(tick, Ordering::SeqCst) + tick
        };
        let queues: HashMap<String, VecDeque<Value>> = sc
            .get("responses")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_array().unwrap().iter().cloned().collect())).collect())
            .unwrap_or_default();
        let slow: HashMap<String, i64> = sc
            .get("slow")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_i64().unwrap())).collect())
            .unwrap_or_default();
        let inner = Arc::new(Inner { queues: Mutex::new(queues), last: Mutex::default(), calls: Mutex::default(), t: t.clone(), slow });
        let db = FakeDb(inner.clone());
        let no_db = sc.get("noDb").and_then(Value::as_bool).unwrap_or(false);
        let logs: Arc<Mutex<Vec<Value>>> = Arc::default();
        let changed: Arc<Mutex<Vec<String>>> = Arc::default();
        let (l2, c2) = (logs.clone(), changed.clone());
        let log = move |e: &str, d: Value| l2.lock().unwrap().push(json!({ "e": e, "d": d }));
        let on_day = move |f: &str| c2.lock().unwrap().push(f.to_string());
        let upstream = Arc::new(Mutex::new(sc.get("upstream").and_then(Value::as_bool).unwrap_or(true)));
        let cov_job = CoverageBackfill::default();
        let pv_job = PvAcBackfill::default();
        let pool: Option<&dyn Pool> = if no_db { None } else { Some(&db) };
        for (i, step) in sc["trace"].as_array().unwrap().iter().enumerate() {
            let st = &step["step"];
            if let Some(a) = st.get("advance").and_then(Value::as_i64) {
                t.fetch_add(a, Ordering::SeqCst);
            }
            if let Some(u) = st.get("upstream").and_then(Value::as_bool) {
                *upstream.lock().unwrap() = u;
            }
            inner.calls.lock().unwrap().clear();
            logs.lock().unwrap().clear();
            changed.lock().unwrap().clear();
            now_calls.store(0, Ordering::SeqCst);
            let up = upstream.clone();
            let result = if sc["kind"] == "cov" {
                cov_job.run_once(pool, &now, &log, &on_day).await
            } else {
                pv_job.run_once(pool, &now, &log, &on_day, &move || *up.lock().unwrap()).await
            };
            let done = if sc["kind"] == "cov" { cov_job.is_done() } else { pv_job.is_done() };
            let ctx = format!("{name} Lauf {i}");
            assert_eq!(norm(&result), norm(&step["result"]), "{ctx}: Ergebnis");
            let calls: Vec<Value> = inner.calls.lock().unwrap().clone();
            assert_eq!(norm(&Value::Array(calls)), norm(&step["calls"]), "{ctx}: Abfragen");
            assert_eq!(norm(&Value::Array(logs.lock().unwrap().clone())), norm(&step["logs"]), "{ctx}: Protokoll");
            assert_eq!(json!(changed.lock().unwrap().clone()), step["changed"], "{ctx}: Rückruf");
            assert_eq!(done, step["done"].as_bool().unwrap(), "{ctx}: isDone");
            assert_eq!(now_calls.load(Ordering::SeqCst), step["nowCalls"].as_i64().unwrap(), "{ctx}: Uhr-Aufrufe");
            assert_eq!(t.load(Ordering::SeqCst), step["t"].as_i64().unwrap(), "{ctx}: Uhrzeit");
        }
    }
}
