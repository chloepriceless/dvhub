//! Rohwerte der Historie – `routes-api.js` @84694cce `/api/history/raw` (7852, Seiten mit Zwischenspeicher),
//! `/api/history/raw/export.csv` (7980) und `/api/history/raw/export.parquet` (8151, beide gestreamt).
//!
//! Abfrage wie Node: jeder Wert des Aufrufers als `$n` (Felder als `text[]`), neueste zuerst. Gestreamt wird wie
//! `pg-cursor` in Seiten zu 500 Zeilen (Portal in einer Lese-Transaktion); der Abbruch des Aufrufers beendet die Abfrage
//! und gibt die Verbindung zurück. Abweichungen: jede Seite unter `statement_timeout` (`dvhub-history` Nr. 3); Parquet-Datei mit
//! demselben Schema und Inhalt, aber vom Rust-Schreiber (nicht bytegleich zu parquetjs, `dvhub-history` Nr. 8).

use crate::jsv::jn;
use dvhub_core::Ctx;
use dvhub_core::http::{self as dh, Response};
use dvhub_sql::{DbError, text_params};
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Node `RAW_CACHE_TTL_MS`, `RAW_CACHE_CAP`.
pub const RAW_CACHE_TTL_MS: i64 = 60_000;
pub const RAW_CACHE_CAP: usize = 100;
/// Seitengröße wie `pgCursor.read(500)`.
pub const PAGE_ROWS: i64 = 500;
/// Node `PARQUET_WRITER_OPTS.rowGroupSize`.
pub const PARQUET_ROW_GROUP: usize = 32_768;
const PAGE_TIMEOUT_MS: u32 = 120_000;

// fineFrom/LIVE_TABLES_SQL: gemeinsam in `dvhub_sql::live_sql`.
pub use dvhub_sql::live_sql::{LIVE_TABLES_SQL, fine_from, fine_from_between};

// --- Abfrage --------------------------------------------------------------------------------------------------------

/// Node `parseIsoOrNull`: `None` = nicht angegeben, `Some(Err)` = unlesbar (400), sonst normiertes ISO.
pub fn parse_iso_or_null(s: Option<&str>) -> Option<Result<String, ()>> {
    let s = s.filter(|s| !s.is_empty())?;
    Some(dvhub_types::jsdate::date_parse(s).map(crate::jsv::iso).ok_or(()))
}

/// Node `parseCsv`.
pub fn parse_csv(s: Option<&str>) -> Vec<String> {
    s.unwrap_or_default().split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

// Das eindeutige Tupel entspricht dem natürlichen Schlüssel der Rohwerte. Alte
// Installationen haben keine ID. Bei gleichen Zeitstempeln genügt ISO allein nicht.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct RawPosition(String, String, String, String, String, i32);

impl RawPosition {
    fn decode(encoded: &str) -> Option<Self> {
        let bytes = hex::decode(encoded.strip_prefix("v1.")?).ok()?;
        let pos: Self = serde_json::from_slice(&bytes).ok()?;
        // UTC mit genau sechs Nachkommastellen, wie in der SELECT-Liste.
        let t = pos.0.as_bytes();
        (t.len() == 27
            && t[19] == b'.'
            && t[26] == b'Z'
            && t[20..26].iter().all(u8::is_ascii_digit)
            && dvhub_types::jsdate::date_parse(&pos.0).is_some())
        .then_some(pos)
    }

    fn from_row(row: &dvhub_sql::Row) -> Option<Self> {
        let text = |k| row.get(k)?.as_str().map(String::from);
        Some(Self(
            text("cursor_ts")?,
            text("series_key")?,
            text("scope")?,
            text("source")?,
            text("quality")?,
            row.get("resolution_seconds")?.as_i64()?.try_into().ok()?,
        ))
    }
}

/// Geprüfte Abfrage von `/api/history/raw*`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawQuery {
    pub sources: Vec<String>,
    pub signals: Vec<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cursor: Option<String>,
    position: Option<RawPosition>,
    /// nur `/api/history/raw`
    pub limit: i64,
}

/// Parameter lesen wie Node; `Err` = 400-Antwort.
pub fn parse_raw_query(q: &crate::routes::Query) -> Result<RawQuery, Value> {
    let sources = parse_csv(q.get("sources"));
    let signals = parse_csv(q.get("signals"));
    let from = parse_iso_or_null(q.get("from"));
    let to = parse_iso_or_null(q.get("to"));
    if matches!(from, Some(Err(()))) || matches!(to, Some(Err(()))) {
        return Err(json!({ "ok": false, "error": "invalid from/to timestamp (expect ISO 8601)" }));
    }
    // `Number(null)` wäre 0 – darum zuerst, ob der Parameter fehlt.
    let limit_num = q.get("limit").map_or(1000.0, dvhub_config::js::string_to_number);
    let limit = (if limit_num.is_finite() { limit_num.floor() } else { 1000.0 }).clamp(1.0, 10_000.0) as i64;
    let position = q.get("cursor").and_then(RawPosition::decode);
    let cursor = if position.is_some() { q.get("cursor").map(|s| Ok(s.to_owned())) } else { parse_iso_or_null(q.get("cursor")) };
    if matches!(cursor, Some(Err(()))) {
        return Err(json!({ "ok": false, "error": "invalid cursor timestamp (expect ISO 8601)" }));
    }
    Ok(RawQuery {
        sources,
        signals,
        from: from.and_then(Result::ok),
        to: to.and_then(Result::ok),
        cursor: cursor.and_then(Result::ok),
        position,
        limit,
    })
}

/// SQL und Parameter wie Node (alle Werte des Aufrufers gebunden). `with_limit` = `/api/history/raw` (`LIMIT limit+1`).
pub fn raw_sql(q: &RawQuery, ready: bool, with_limit: bool) -> (String, Vec<Value>) {
    let mut params: Vec<Value> = Vec::new();
    // Beide oberen Grenzen gelten; für die Sicht reicht eine davon.
    // Eine exklusive obere Zeitgrenze würde die restlichen Zeilen des
    // Grenzzeitpunkts schon in der Minuten-Sicht verwerfen.
    let until = if q.position.is_some() { q.to.as_deref() } else { q.cursor.as_deref().or(q.to.as_deref()) };
    let fine = fine_from_between("s", ready, q.from.as_deref(), until);
    let extra = if with_limit {
        r#", s.scope, s.source, s.quality, s.resolution_seconds, to_char(s.ts_utc AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS cursor_ts"#
    } else {
        ""
    };
    let mut parts = vec![format!("SELECT s.ts_utc, s.series_key, s.value_num, s.unit{extra} FROM {fine}")];
    if q.sources.is_empty() {
        parts.push("WHERE 1 = 1".into());
    } else {
        parts.push("JOIN series_metadata m ON s.series_key = m.series_key".into());
        params.push(json!(q.sources));
        parts.push(format!("WHERE m.source = ANY(${}::text[])", params.len()));
    }
    if !q.signals.is_empty() {
        params.push(json!(q.signals));
        parts.push(format!("AND s.series_key = ANY(${}::text[])", params.len()));
    }
    if let Some(f) = &q.from {
        params.push(json!(f));
        parts.push(format!("AND s.ts_utc >= ${}::timestamptz", params.len()));
    }
    if let Some(t) = &q.to {
        params.push(json!(t));
        parts.push(format!("AND s.ts_utc < ${}::timestamptz", params.len()));
    }
    if let Some(position) = &q.position {
        // Ein einzelner ISO-Parameter wird von pg::typed_param auf Millisekunden
        // gekürzt. Im text[] bleiben alle sechs Nachkommastellen erhalten, auch
        // wenn Seriennamen selbst wie Datumsangaben aussehen.
        params.push(json!(position));
        let p = format!("(${}::text[])", params.len());
        parts.push(format!(
            "AND (s.ts_utc, s.series_key, s.scope, s.source, s.quality, s.resolution_seconds) \
             < ({p}[1]::timestamptz, {p}[2], {p}[3], {p}[4], {p}[5], {p}[6]::int)"
        ));
    } else if let Some(c) = &q.cursor {
        params.push(json!(c));
        parts.push(format!("AND s.ts_utc < ${}::timestamptz", params.len()));
    }
    if with_limit {
        parts.push(
            "ORDER BY s.ts_utc DESC, s.series_key DESC, s.scope DESC, s.source DESC, s.quality DESC, s.resolution_seconds DESC".into(),
        );
        params.push(json!(q.limit + 1));
        parts.push(format!("LIMIT ${}", params.len()));
    } else {
        parts.push("ORDER BY s.ts_utc DESC".into());
    }
    (parts.join(" "), params)
}

/// Node `normalizedRawCacheKey` (sortierte Listen, feste Schlüsselfolge).
pub fn cache_key(q: &RawQuery) -> String {
    let mut so = q.sources.clone();
    so.sort();
    let mut si = q.signals.clone();
    si.sort();
    dh::json_text(&json!({ "sources": so, "signals": si, "from": q.from, "to": q.to, "limit": q.limit, "cursor": q.cursor }))
}

/// Zwischenspeicher der Seiten (Node `rawHistoryCache`: 60 s, höchstens 100, ältester Eintrag fällt).
#[derive(Default)]
pub struct RawCache(Mutex<VecDeque<(String, i64, Value)>>);

impl RawCache {
    pub fn get(&self, key: &str, now: i64) -> Option<Value> {
        let mut g = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let i = g.iter().position(|(k, _, _)| k == key)?;
        let (k, exp, v) = g.remove(i)?;
        if exp <= now {
            // Node löscht den abgelaufenen Eintrag erst beim Überschreiben; das Ergebnis ist dasselbe.
            return None;
        }
        g.push_back((k, exp, v.clone()));
        Some(v)
    }
    pub fn put(&self, key: String, expires: i64, v: Value) {
        let mut g = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.retain(|(k, _, _)| *k != key);
        g.push_back((key, expires, v));
        while g.len() > RAW_CACHE_CAP {
            g.pop_front();
        }
    }
}

/// `liveTablesReady` (einmal wahr, bleibt wahr – wie Node nach den Migrationen).
#[derive(Default)]
pub struct LiveTables(AtomicBool);

impl LiveTables {
    pub async fn ready(&self, db: &dyn dvhub_sql::Sql) -> bool {
        if self.0.load(Ordering::Relaxed) {
            return true;
        }
        let ok = db.query(LIVE_TABLES_SQL, &[]).await.ok().and_then(|r| r.scalar("ok").cloned()) == Some(Value::Bool(true));
        if ok {
            self.0.store(true, Ordering::Relaxed);
        }
        ok
    }
}

fn row_cells(row: &dvhub_sql::Row) -> (String, String, Option<f64>, Option<String>) {
    let ts = match row.get("ts_utc") {
        Some(Value::String(s)) => s.clone(),
        v => dvhub_config::js::to_js_string(v),
    };
    let key = dvhub_config::js::to_js_string(row.get("series_key"));
    let value = match row.get("value_num") {
        None | Some(Value::Null) => None,
        v => Some(dvhub_config::js::to_number(v)),
    };
    let unit = row.get("unit").filter(|u| dvhub_config::js::truthy(Some(u))).map(|u| dvhub_config::js::to_js_string(Some(u)));
    (ts, key, value, unit)
}

/// `/api/history/raw`: eine Seite. ISO-Cursor bleiben lesbar, bei geteilten Zeitpunkten gilt die vollständige Position.
pub fn raw_page(rows: &[dvhub_sql::Row], limit: i64, query_ms: i64) -> Value {
    let has_more = rows.len() as i64 > limit;
    let take = if has_more { limit as usize } else { rows.len() };
    let out: Vec<Value> = rows[..take]
        .iter()
        .map(|r| {
            let (ts, key, v, unit) = row_cells(r);
            json!([ts, key, v.map_or(Value::Null, jn), unit])
        })
        .collect();
    let next = if has_more && take > 0 {
        let last = &rows[take - 1];
        match RawPosition::from_row(last) {
            Some(pos) if last.get("ts_utc") == rows[take].get("ts_utc") || !pos.0.ends_with("000Z") => {
                Value::String(format!("v1.{}", hex::encode(dh::json_text(&json!(pos)))))
            }
            _ => out[take - 1][0].clone(),
        }
    } else {
        Value::Null
    };
    json!({ "ok": true, "total": out.len(), "rows": out, "next_cursor": next, "query_ms": query_ms })
}

/// Node `csvCell`.
pub fn csv_cell(s: &str) -> String {
    if s.contains([';', '"', '\r', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// Eine CSV-Zeile wie Node (`toFixed(6)` für Werte).
pub fn csv_line(row: &dvhub_sql::Row) -> String {
    let (ts, key, v, unit) = row_cells(row);
    let value = v.map(|x| dvhub_types::js::to_fixed(x, 6)).unwrap_or_default();
    format!("{ts};{};{value};{}\n", csv_cell(&key), csv_cell(&unit.unwrap_or_default()))
}

/// Node `exportDateStamp(timeZone)` (YYYY-MM-DD in der Zone; unbekannte Zone → Europe/Berlin).
pub fn export_date_stamp(tz: Option<&str>, now_ms: i64) -> String {
    let tz = tz.filter(|t| !t.is_empty() && dvhub_types::zones::is_known_zone(t)).unwrap_or("Europe/Berlin");
    dvhub_types::zones::local_date(now_ms, tz)
}

// --- Streamen --------------------------------------------------------------------------------------------------------

/// Ausgabe-Format des Streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Parquet,
}

/// Empfänger der Seiten.
#[async_trait::async_trait]
trait PageSink: Send {
    /// `false` = Aufrufer weg, nicht weiterlesen.
    async fn page(&mut self, rows: Vec<dvhub_sql::Row>) -> bool;
}

type Tx = tokio::sync::mpsc::Sender<bytes::Bytes>;

struct CsvSink(Tx);

#[async_trait::async_trait]
impl PageSink for CsvSink {
    async fn page(&mut self, rows: Vec<dvhub_sql::Row>) -> bool {
        let mut s = String::with_capacity(rows.len() * 64);
        for r in &rows {
            s.push_str(&csv_line(r));
        }
        self.0.send(bytes::Bytes::from(s)).await.is_ok()
    }
}

struct ParquetSink(Tx, crate::raw_parquet::Writer);

#[async_trait::async_trait]
impl PageSink for ParquetSink {
    async fn page(&mut self, rows: Vec<dvhub_sql::Row>) -> bool {
        for r in &rows {
            let (ts, key, v, unit) = row_cells(r);
            self.1.push(ts, key, v, unit);
        }
        match self.1.take_full_groups() {
            Ok(b) if b.is_empty() => !self.0.is_closed(),
            Ok(b) => self.0.send(bytes::Bytes::from(b)).await.is_ok(),
            Err(_) => false,
        }
    }
}

/// Zeilen seitenweise lesen wie `pg-cursor` (Portal in einer Lese-Transaktion, je Seite 500 Zeilen).
async fn read_pages(conn: &mut deadpool_postgres::Object, sql: &str, params: &[Value], sink: &mut dyn PageSink) -> Result<(), DbError> {
    let tx = conn.transaction().await?;
    tx.batch_execute(&format!("SET TRANSACTION READ ONLY; SET LOCAL statement_timeout = {PAGE_TIMEOUT_MS}")).await?;
    let tp = text_params(params);
    let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
        tp.iter().map(|p| p as &(dyn tokio_postgres::types::ToSql + Sync)).collect();
    let stmt = tx.prepare(sql).await?;
    let portal = tx.bind(&stmt, &refs).await?;
    loop {
        let rows = tx.query_portal(&portal, PAGE_ROWS as i32).await?;
        let n = rows.len();
        if n == 0 || !sink.page(dvhub_sql::rows_to_json(&rows)?).await || (n as i64) < PAGE_ROWS {
            break;
        }
    }
    tx.rollback().await?;
    Ok(())
}

/// Kopfzeilen und Rumpf einer gestreamten Datei. Die Verbindung kommt VOR den Kopfzeilen (Node H-6: 503 statt einer
/// leeren 200).
pub async fn stream_export(ctx: &Ctx, db: &dvhub_core::ports::Db, sql: String, params: Vec<Value>, format: Format) -> Response {
    let (ext, ctype, log_event) = match format {
        Format::Csv => ("csv", "text/csv; charset=utf-8", "history_raw_csv_error"),
        Format::Parquet => ("parquet", "application/octet-stream", "history_raw_parquet_error"),
    };
    let mut conn = match db.conn().await {
        Ok(c) => c,
        Err(e) => {
            ctx.events.push(log_event, json!({ "error": e.to_string(), "stage": "connect" }), dvhub_core::Severity::Info);
            return dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "db_unavailable" }));
        }
    };
    let cfg = ctx.config.effective();
    let filename =
        format!("dvhub-export-{}.{ext}", export_date_stamp(cfg.pointer("/schedule/timezone").and_then(Value::as_str), ctx.clock.now_ms()));
    let (tx, rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(4);
    let events = ctx.events.clone();
    // Abweichung S13-Historie (auch in Node): scheitert das Lesen nach dem Beginn der Antwort, bricht der Datenstrom mit
    // einem Fehler ab (statt als vollständige Datei zu enden), damit der Download nicht als gelungen gilt.
    let failed = std::sync::Arc::new(AtomicBool::new(false));
    let failed_w = failed.clone();
    tokio::spawn(async move {
        let result = match format {
            Format::Csv => {
                let _ = tx.send(bytes::Bytes::from_static("\u{feff}ts_utc;series_key;value;unit\n".as_bytes())).await;
                read_pages(&mut conn, &sql, &params, &mut CsvSink(tx.clone())).await
            }
            Format::Parquet => {
                let mut sink = ParquetSink(tx.clone(), crate::raw_parquet::Writer::new());
                let r = read_pages(&mut conn, &sql, &params, &mut sink).await;
                if r.is_ok() && !tx.is_closed() {
                    // Fuß der Datei (wie `writer.close()`); bei einem Fehler endet die Datei ohne Fuß (Leser melden das).
                    match sink.1.finish() {
                        Ok(b) => {
                            let _ = tx.send(bytes::Bytes::from(b)).await;
                        }
                        Err(e) => events.push(log_event, json!({ "error": e }), dvhub_core::Severity::Info),
                    }
                }
                r
            }
        };
        if let Err(e) = result
            && !tx.is_closed()
        {
            failed_w.store(true, Ordering::SeqCst);
            events.push(log_event, json!({ "error": e.to_string() }), dvhub_core::Severity::Info);
        }
    });
    let body = axum::body::Body::from_stream(futures_util::stream::unfold((rx, failed, false), |(mut rx, failed, done)| async move {
        match rx.recv().await {
            Some(b) => Some((Ok::<_, std::io::Error>(b), (rx, failed, done))),
            None if !done && failed.load(Ordering::SeqCst) => {
                Some((Err(std::io::Error::other("Export abgebrochen: Datenbankfehler")), (rx, failed, true)))
            }
            None => None,
        }
    }));
    let mut resp = dh::text(StatusCode::OK, "");
    *resp.body_mut() = body;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}
