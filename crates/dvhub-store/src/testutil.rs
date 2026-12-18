//! Testhilfen: aufgezeichnete `query`-Aufrufe der Golden-Vektoren als [`Sql`] abspielen.

use crate::sql::{DbError, DbResult, Pool, Rows, Sql};
use async_trait::async_trait;
use dvhub_vectors::{Ext, Outcome, same};
use serde_json::{Map, Value};
use std::sync::Mutex;

/// `{"$date": iso}` → `iso` (rekursiv), damit Zeilen wie aus [`crate::sql`] aussehen (ISO-Text statt Date).
pub fn norm(v: &Value) -> Value {
    match v {
        Value::Object(m) if m.len() == 1 && m.contains_key("$date") => m["$date"].clone(),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        other => other.clone(),
    }
}

/// Spielt die `ext`-Einträge eines Vektors der Reihe nach ab: Uhr-Lesungen über [`VecSql::clock`], Abfragen über
/// [`Sql::query`] (Etikett `<prefix>.query`, Argumente `[sql]` oder `[sql, params]`).
pub struct VecSql {
    ext: Vec<Ext>,
    pos: Mutex<usize>,
    label: String,
    pub name: String,
}

impl VecSql {
    pub fn new(ext: &[Ext], prefix: &str, name: &str) -> Self {
        Self { ext: ext.to_vec(), pos: Mutex::new(0), label: format!("{prefix}.query"), name: name.into() }
    }

    fn next(&self) -> Option<(usize, Ext)> {
        let mut p = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        // Zustandsleser und `release` (Pool-Rückgabe) überspringen.
        while let Some(e) = self.ext.get(*p) {
            match e {
                Ext::Call { .. } => *p += 1,
                Ext::Callback { label, .. } if label.ends_with(".release") => *p += 1,
                _ => break,
            }
        }
        let e = self.ext.get(*p).cloned()?;
        *p += 1;
        Some((*p - 1, e))
    }

    pub fn clock(&self, label: &str) -> Value {
        match self.next() {
            Some((_, Ext::Clock { label: l, value })) if l == label => value,
            other => panic!("{}: Uhr {label} erwartet, aufgezeichnet {other:?}", self.name),
        }
    }

    /// Alles abgerufen?
    pub fn finish(&self) {
        if let Some(rest) = self.next() {
            panic!("{}: aufgezeichnet, aber nicht abgerufen: {rest:?}", self.name);
        }
    }
}

/// Bewusste Abweichung von Node (docs/abweichungen/P11.md, V-DB): das Löschen auf gewöhnlichen Tabellen trifft nur noch
/// Zeilen mit passendem `tableoid`, `ctid` UND Altersbedingung. Für den Vergleich mit den Node-Aufzeichnungen zurückübersetzt.
fn node_sql(sql: &str) -> String {
    sql.replace(
        "WHERE bucket_ts < $1 AND (tableoid, ctid) IN (\n      SELECT tableoid, ctid FROM",
        "WHERE ctid IN (\n      SELECT ctid FROM",
    )
    .replace(
        &format!(
            "WHERE {} AND ts_utc < $1 AND (tableoid, ctid) IN (\n      SELECT tableoid, ctid FROM",
            crate::raw_retention::FINE_LIVE_SQL
        ),
        "WHERE ctid IN (\n      SELECT ctid FROM",
    )
}

#[async_trait]
impl Sql for VecSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        let (i, e) = self.next().unwrap_or_else(|| panic!("{}: keine weitere Abfrage aufgezeichnet für {sql}", self.name));
        let Ext::Callback { label, args, outcome, .. } = e else { panic!("{}: Abfrage statt {e:?} (#{i})", self.name) };
        assert_eq!(label, self.label, "{}: Etikett #{i}", self.name);
        let sql = node_sql(sql);
        let sql = sql.as_str();
        assert_eq!(args.first().and_then(Value::as_str), Some(sql), "{}: SQL #{i}", self.name);
        let want = args.get(1).map(norm).unwrap_or(Value::Array(Vec::new()));
        let got = Value::Array(params.to_vec());
        assert!(same(&got, &want), "{}: Parameter #{i}: {:?}", self.name, dvhub_vectors::diff(&got, &want));
        match outcome {
            Outcome::Returns(r) if r.pointer("/$promise/rejected").is_some() => Err(err_of(&r)),
            Outcome::Returns(r) => {
                let r = r.pointer("/$promise/resolved").cloned().unwrap_or(r);
                let rows: Vec<Map<String, Value>> = r
                    .get("rows")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| norm(x).as_object().cloned()).collect())
                    .unwrap_or_default();
                let row_count = r.get("rowCount").and_then(Value::as_u64).unwrap_or(rows.len() as u64);
                Ok(Rows { rows, row_count })
            }
            Outcome::Throws(t) => Err(err_of(&t)),
            Outcome::Pending => panic!("{}: Abfrage #{i} unerledigt", self.name),
        }
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.query(sql, &[]).await.map(|_| ())
    }
}

#[async_trait]
impl Pool for VecSql {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(Borrowed(self)))
    }
}

struct Borrowed<'a>(&'a VecSql);
#[async_trait]
impl Sql for Borrowed<'_> {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.0.query(sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch(sql).await
    }
}

fn err_of(t: &Value) -> DbError {
    let e = t.pointer("/$promise/rejected/$error").or_else(|| t.get("$error")).cloned().unwrap_or(Value::Null);
    DbError {
        code: e.get("code").and_then(Value::as_str).map(str::to_string),
        message: e.get("message").and_then(Value::as_str).unwrap_or_default().to_string(),
    }
}

/// Schreibt alle Anweisungen mit (SQL gekürzt, Parameter); Abfragen mit `from` im Text liefern `rows`, eine Anweisung
/// mit `"fail"` als erstem Parameter scheitert. Als [`Pool`] gibt `connect_sql` dieselbe Aufzeichnung zurück.
#[derive(Default)]
pub struct RecSql {
    pub log: Mutex<Vec<(String, Vec<Value>)>>,
    pub rows: Vec<crate::sql::Row>,
    pub from: &'static str,
}

impl RecSql {
    pub fn take(&self) -> Vec<(String, Vec<Value>)> {
        std::mem::take(&mut *self.log.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[async_trait]
impl Sql for RecSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).push((sql.trim().to_string(), params.to_vec()));
        if params.first() == Some(&Value::String("fail".into())) {
            return Err(DbError::msg("boom"));
        }
        let rows = if !self.from.is_empty() && sql.contains(self.from) { self.rows.clone() } else { Vec::new() };
        let row_count = rows.len() as u64;
        Ok(Rows { rows, row_count })
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

#[async_trait]
impl Pool for RecSql {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(RecConn(self)))
    }
}

struct RecConn<'a>(&'a RecSql);
#[async_trait]
impl Sql for RecConn<'_> {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.0.query(sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch(sql).await
    }
}
