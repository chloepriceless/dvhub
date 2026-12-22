#![allow(clippy::unwrap_used)]
//! Fehler-Stapel des Installateur-Polls (Node `takeErrors`/`applyErrorsAck`, `installer-portal-client.js` @84694cce):
//! Auswahl, Kürzung, Tunnel-Meldungen nur als Code, Quittungs-Cursor und Rücksetzen bei neuer Datenbank. Datenbank =
//! Attrappe mit `dvhub_sql::Sql`; keine echte Datenbank.

use async_trait::async_trait;
use dvhub_ops::installer_client::{ErrBatch, apply_errors_ack, take_errors};
use dvhub_sql::{DbResult, Row, Rows, Sql};
use serde_json::{Map, Value, json};
use std::sync::Mutex;

/// Antwortet nach SQL-Text: `max(id)` und die Fehlerzeilen ab `id > $1`.
/// Der Quittungs-Zustand ist wie in Node ein einzelner Platz je Prozess: die Tests laufen nacheinander.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fake {
    rows: Vec<Row>,
    max: i64,
    calls: Mutex<Vec<(String, Vec<Value>)>>,
}

#[async_trait]
impl Sql for Fake {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.calls.lock().unwrap().push((sql.to_string(), params.to_vec()));
        if sql.contains("max(id)") {
            let mut r = Row::new();
            r.insert("m".into(), json!(self.max.to_string()));
            return Ok(Rows { rows: vec![r], row_count: 1 });
        }
        let from = params[0].as_i64().unwrap();
        let rows: Vec<Row> = self.rows.iter().filter(|r| r["id"].as_i64().unwrap() > from).take(300).cloned().collect();
        Ok(Rows { row_count: rows.len() as u64, rows })
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

fn row(id: i64, ty: &str, payload: Value) -> Row {
    let mut r = Row::new();
    r.insert("id".into(), json!(id));
    r.insert("ts_utc".into(), json!("2025-01-01T00:00:00.000Z"));
    r.insert("event_type".into(), json!(ty));
    r.insert("severity".into(), json!("error"));
    r.insert("payload".into(), payload);
    r
}

fn sc(ack: Option<i64>, tag: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("portalUrl".into(), json!(format!("http://127.0.0.1:1/{tag}")));
    m.insert("applianceToken".into(), json!(format!("tok-{tag}")));
    m.insert("approved".into(), json!(true));
    if let Some(a) = ack {
        m.insert("errorAckId".into(), json!(a));
    }
    m
}

#[tokio::test]
async fn fehlerstapel_und_quittung_wie_node() {
    let _serial = SERIAL.lock().await;
    let long = "x".repeat(2000);
    let db = Fake {
        rows: vec![
            row(5, "foo_error", json!({ "a": long })),
            row(6, "support_tunnel_open_failed", json!({ "error": "ssh: /home/kunde/.ssh/key: Permission denied" })),
            row(7, "bar_failed", Value::Null),
        ],
        max: 7,
        calls: Mutex::new(Vec::new()),
    };
    let s = sc(Some(4), "a");
    let b = take_errors(Some(&db), &s, "app-1").await;
    assert!(!b.reset);
    let ids: Vec<i64> = b.errors.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![5, 6, 7]);
    assert_eq!(b.errors[0]["ts"], json!("2025-01-01T00:00:00.000Z"));
    assert_eq!(b.errors[0]["sev"], json!("error"));
    assert_eq!(b.errors[0]["msg"].as_str().unwrap().len(), 1000, "msg auf 1000 Zeichen gekürzt");
    let tunnel = b.errors[1]["msg"].as_str().unwrap();
    assert!(!tunnel.contains("kunde") && !tunnel.contains("/home"), "Tunnel-Meldung nur als Code: {tunnel}");
    assert_eq!(b.errors[2]["msg"], json!(""), "payload null → leer");
    let (sql, params) = db.calls.lock().unwrap()[0].clone();
    assert!(sql.contains("LIMIT 300") && sql.contains("id > $1") && sql.contains("ORDER BY id"));
    assert_eq!(params, vec![json!(4)]);

    // Quittung 6: Cursor rückt auf 6, nie über das Gesendete hinaus.
    apply_errors_ack(Some(&db), &s, "app-1", &b, Some(&json!(6))).await;
    let b2 = take_errors(Some(&db), &s, "app-1").await;
    assert_eq!(b2.errors.iter().map(|e| e["id"].as_i64().unwrap()).collect::<Vec<_>>(), vec![7]);
    // Ungültige Quittungen ändern nichts.
    for bad in [json!(-1), json!(1.5), json!("9"), json!(null)] {
        apply_errors_ack(Some(&db), &s, "app-1", &b2, Some(&bad)).await;
    }
    let b3 = take_errors(Some(&db), &s, "app-1").await;
    assert_eq!(b3.errors.len(), 1);
    // Ohne Datenbank: nichts.
    assert!(take_errors(None, &s, "app-1").await.errors.is_empty());
}

#[tokio::test]
async fn neue_datenbank_setzt_das_portal_zurueck() {
    let _serial = SERIAL.lock().await;
    // Portal steht bei 100, die (neue) Datenbank kennt nur id ≤ 3 und hat nichts Neues.
    let db = Fake { rows: vec![row(2, "x_error", json!({}))], max: 3, calls: Mutex::new(Vec::new()) };
    let s = sc(Some(100), "b");
    let b = take_errors(Some(&db), &s, "app-2").await;
    assert!(b.reset, "Rücksetzen gemeldet");
    assert_eq!(b.errors.len(), 1, "ab id 0 gesendet");
    // Bestätigung über dem Gesendeten gilt nicht als Rücksetzen.
    apply_errors_ack(Some(&db), &s, "app-2", &b, Some(&json!(100))).await;
    let again = take_errors(Some(&db), &s, "app-2").await;
    assert!(again.reset, "weiter im Rücksetz-Zustand");
    // Passende Bestätigung (2): jetzt gilt nur sie, nicht mehr der hohe Wert aus der Datei.
    apply_errors_ack(Some(&db), &s, "app-2", &again, Some(&json!(2))).await;
    let after = take_errors(Some(&db), &s, "app-2").await;
    assert!(!after.reset && after.errors.is_empty(), "nichts mehr offen");
    let _ = ErrBatch::default();
}

#[tokio::test]
async fn quittung_ueber_hoechster_id_der_datenbank_loest_ruecksetzen_aus() {
    let _serial = SERIAL.lock().await;
    let db = Fake { rows: vec![row(1, "x_error", json!({}))], max: 1, calls: Mutex::new(Vec::new()) };
    let s = sc(None, "c");
    let b = take_errors(Some(&db), &s, "app-3").await;
    assert_eq!(b.errors.len(), 1);
    apply_errors_ack(Some(&db), &s, "app-3", &b, Some(&json!(50))).await;
    let n = take_errors(Some(&db), &s, "app-3").await;
    assert!(n.reset, "unplausible Quittung: nächster Poll setzt zurück");
}
