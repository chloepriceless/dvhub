//! Abfrage-Schicht wie `node-pg`: Parameter als JSON-Werte (Textformat, Server bestimmt den Typ), Zeilen als
//! JSON-Objekte in der Form, die `pg` in Node liefert.
//!
//! Warum JSON statt fester Rust-Typen: Die Node-Vorlagen bauen viele Abfragen dynamisch (Spalten-Arrays für `unnest`,
//! Zeitstempel als ISO-Text, Zahlen oder `null`). Mit derselben Grenze lassen sich die Golden-Vektoren (aufgezeichnete
//! `query(sql, params)`-Aufrufe samt Ergebnis) direkt gegen die Rust-Umsetzung abspielen ([`Sql`] als Trait, im Test
//! bedient aus der Aufnahme), und die Abfragen bleiben wortgleich zu Node.
//!
//! **Parameter** (Node `pg/lib/utils.js prepareValue`): `null` → SQL NULL, Text wörtlich, Zahl als JS-Text
//! (`String(n)`), `true`/`false`, Listen als Array-Literal `{"a","b",NULL}` (jedes Element in Anführungszeichen),
//! Objekte als JSON-Text. Gesendet im **Textformat** – der Server liest den Text für den abgeleiteten Typ, genau wie
//! bei `pg` (dort sind alle Parameter untypisierter Text).
//!
//! **Ergebnisse** (Node `pg-types`): `int2/int4/oid/float4/float8` → Zahl, `int8`/`numeric` → Text (wie `pg`),
//! `bool`, Text-Typen, `json/jsonb` → geparst, `timestamptz/timestamp` → ISO-Text mit ms (`Date#toISOString`),
//! `date` → `YYYY-MM-DD`, `bytea` → `{"$bytes": "<hex>"}` (Kodierung der Vektoren), Arrays → Listen.
//!
//! Eigene Crate ohne Fachlogik: `dvhub-store`, `dvhub-history` und `dvhub-actuators` nutzen dieselbe
//! Datei; Fach-Crates dürfen nicht aneinander hängen, an dieser schon. Besitz: `dvhub-store` (Änderungen an `dvhub-history`/`dvhub-actuators` melden).

use async_trait::async_trait;
use bytes::BytesMut;
use postgres_types::{Format, FromSql, IsNull, ToSql, Type};
use serde_json::{Map, Value};
use std::error::Error as StdError;

pub mod live_packs;
pub mod live_sql;

/// Eine Ergebniszeile (Spaltenname → Wert).
pub type Row = Map<String, Value>;

/// Ergebnis einer Abfrage (Node `result`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    pub rows: Vec<Row>,
    /// Betroffene Zeilen (Node `rowCount`); bei SELECT die Zahl der Zeilen.
    pub row_count: u64,
}

impl Rows {
    pub fn first(&self) -> Option<&Row> {
        self.rows.first()
    }
    /// Erster Wert der ersten Zeile.
    pub fn scalar(&self, col: &str) -> Option<&Value> {
        self.rows.first().and_then(|r| r.get(col))
    }
}

/// Datenbankfehler mit SQLSTATE (Node `err.code`).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct DbError {
    pub code: Option<String>,
    pub message: String,
}

impl DbError {
    pub fn msg(m: impl Into<String>) -> Self {
        Self { code: None, message: m.into() }
    }
    pub fn with_code(code: &str, m: impl Into<String>) -> Self {
        Self { code: Some(code.to_string()), message: m.into() }
    }
    /// Lohnt ein neuer Versuch? Nein bei ungültigen Daten (SQLSTATE 22…/23…), sonst ja
    /// (Node `runtime-performance.js isRetryableWriteError`).
    pub fn retryable(&self) -> bool {
        !self.code.as_deref().is_some_and(|c| c.starts_with("22") || c.starts_with("23"))
    }
}

impl From<tokio_postgres::Error> for DbError {
    fn from(e: tokio_postgres::Error) -> Self {
        match e.as_db_error() {
            Some(db) => DbError { code: Some(db.code().code().to_string()), message: db.message().to_string() },
            None => DbError { code: None, message: e.to_string() },
        }
    }
}

pub type DbResult<T> = Result<T, DbError>;

/// Wartezeit des Verbindungsvorrats abgelaufen (Texte von `deadpool`), auch hinter einem Port, der nur den Text weitergibt:
/// Die Abfrage ist nicht gelaufen, die Datenbank ist da, aber überlastet.
pub fn pool_timeout(message: &str) -> bool {
    message.contains("Timeout occurred while waiting for a slot to become available")
        || message.contains("Timeout occurred while creating a new object")
}

/// Eine Verbindung oder ein Pool, an dem Abfragen laufen (Node `pool.query` bzw. `client.query`).
#[async_trait]
pub trait Sql: Send + Sync {
    /// Eine Anweisung mit Parametern (erweitertes Protokoll).
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows>;
    /// Mehrere Anweisungen ohne Parameter in einem Text (einfaches Protokoll, wie `pool.query(ddl)` ohne Werte in
    /// `pg`: der ganze Text ist EINE implizite Transaktion, wenn er kein eigenes BEGIN/COMMIT hat).
    async fn batch(&self, sql: &str) -> DbResult<()>;
    /// Platz für eine Abfrage über die ganze Historie (planen und lesen alle Blöcke). Auf Kleinstgeräten gibt es nur einen
    /// Platz zugleich (S13-A5); sonst `None` = sofort, ohne Warten. Der Platz gilt, bis der Rückgabewert fällt.
    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        None
    }
    /// `true`: [`Self::heavy_slot`] vergibt nur einen Platz zugleich (Kleinstgerät).
    fn heavy_one_at_a_time(&self) -> bool {
        false
    }
}

/// Ein Pool, aus dem man eine feste Verbindung holt (Node `pool.connect()`), z. B. für Transaktionen.
#[async_trait]
pub trait Pool: Sql {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>>;
}

/// Node `inTransaction(db, fn)`: BEGIN, `f`, COMMIT; bei Fehler ROLLBACK (Fehler beim ROLLBACK egal).
pub async fn in_transaction<T, F>(db: &dyn Pool, f: F) -> DbResult<T>
where
    F: for<'c> FnOnce(&'c dyn Sql) -> std::pin::Pin<Box<dyn std::future::Future<Output = DbResult<T>> + Send + 'c>> + Send,
    T: Send,
{
    let c = db.connect_sql().await?;
    c.query("BEGIN", &[]).await?;
    match f(c.as_ref()).await {
        Ok(v) => {
            c.query("COMMIT", &[]).await?;
            Ok(v)
        }
        Err(e) => {
            let _ = c.query("ROLLBACK", &[]).await;
            Err(e)
        }
    }
}

// --- Parameter ---------------------------------------------------------------------------------------------------------

/// JS `String(n)` für eine Zahl – eine Quelle: [`dvhub_types::js::number_to_string`].
pub fn js_number_string(v: f64) -> String {
    dvhub_types::js::number_to_string(v)
}

fn number_text(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    js_number_string(n.as_f64().unwrap_or(f64::NAN))
}

fn escape_element(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Array-Literal wie `pg` `arrayString`.
fn array_literal(items: &[Value]) -> String {
    let mut out = String::from("{");
    for (i, v) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match v {
            Value::Null => out.push_str("NULL"),
            Value::Array(inner) => out.push_str(&array_literal(inner)),
            other => match param_text(other) {
                Some(t) => out.push_str(&escape_element(&t)),
                None => out.push_str("NULL"),
            },
        }
    }
    out.push('}');
    out
}

/// Textform eines Parameters (`None` = NULL).
pub fn param_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
        Value::Number(n) => Some(number_text(n)),
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(array_literal(a)),
        Value::Object(m) => {
            // Bytes aus den Vektoren bzw. aus `bytea_param`: Hex-Literal wie pg (`\x…`).
            if let (1, Some(Value::String(hex))) = (m.len(), m.get("$bytes")) {
                return Some(format!("\\x{hex}"));
            }
            Some(serde_json::to_string(v).unwrap_or_default())
        }
    }
}

/// Bytes als Parameter (`bytea`).
pub fn bytea_param(bytes: &[u8]) -> Value {
    let mut m = Map::new();
    m.insert("$bytes".into(), Value::String(hex::encode(bytes)));
    Value::Object(m)
}

/// Ein JSON-Wert als Parameter im Textformat.
#[derive(Debug)]
pub struct TextParam(pub Option<String>);

impl ToSql for TextParam {
    fn to_sql(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn StdError + Sync + Send>> {
        match &self.0 {
            None => Ok(IsNull::Yes),
            Some(s) => {
                out.extend_from_slice(s.as_bytes());
                Ok(IsNull::No)
            }
        }
    }
    fn accepts(_ty: &Type) -> bool {
        true
    }
    fn encode_format(&self, _ty: &Type) -> Format {
        Format::Text
    }
    postgres_types::to_sql_checked!();
}

pub fn text_params(params: &[Value]) -> Vec<TextParam> {
    params.iter().map(|v| TextParam(param_text(v))).collect()
}

// --- Ergebnisse ------------------------------------------------------------------------------------------------------

/// Rohwert einer Spalte (Typ + Bytes im Binärformat).
struct Raw<'a>(Type, Option<&'a [u8]>);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        Ok(Raw(ty.clone(), Some(raw)))
    }
    fn from_sql_null(ty: &Type) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        Ok(Raw(ty.clone(), None))
    }
    fn accepts(_ty: &Type) -> bool {
        true
    }
}

fn be_i16(b: &[u8], at: usize) -> Result<i16, String> {
    b.get(at..at + 2).map(|x| i16::from_be_bytes([x[0], x[1]])).ok_or_else(|| "kurz".into())
}
fn be_i32(b: &[u8], at: usize) -> Result<i32, String> {
    b.get(at..at + 4).map(|x| i32::from_be_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(|| "kurz".into())
}
fn be_i64(b: &[u8], at: usize) -> Result<i64, String> {
    b.get(at..at + 8).and_then(|x| <[u8; 8]>::try_from(x).ok()).map(i64::from_be_bytes).ok_or_else(|| "kurz".into())
}

/// Sekunden zwischen 1970-01-01 und 2000-01-01 (Postgres-Epoche).
const PG_EPOCH_MS: i64 = 946_684_800_000;

fn f64_value(x: f64) -> Value {
    serde_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
}

/// `numeric` (Binär) als Text wie Postgres ihn ausgibt.
fn numeric_text(b: &[u8]) -> Result<String, String> {
    let ndigits = be_i16(b, 0)? as usize;
    let weight = be_i16(b, 2)? as i32;
    let sign = be_i16(b, 4)? as u16;
    let dscale = be_i16(b, 6)? as usize;
    match sign {
        0xC000 => return Ok("NaN".into()),
        0xD000 => return Ok("Infinity".into()),
        0xF000 => return Ok("-Infinity".into()),
        _ => {}
    }
    let digits: Vec<i16> = (0..ndigits).map(|i| be_i16(b, 8 + 2 * i)).collect::<Result<_, _>>()?;
    let mut int_part = String::new();
    if weight >= 0 {
        for i in 0..=weight {
            let d = digits.get(i as usize).copied().unwrap_or(0);
            if i == 0 {
                int_part.push_str(&d.to_string());
            } else {
                int_part.push_str(&format!("{d:04}"));
            }
        }
    }
    let int_part = int_part.trim_start_matches('0');
    let int_part = if int_part.is_empty() { "0" } else { int_part };
    let mut frac = String::new();
    if dscale > 0 {
        let mut i = weight + 1;
        while frac.len() < dscale {
            let d = if i < 0 { 0 } else { digits.get(i as usize).copied().unwrap_or(0) };
            frac.push_str(&format!("{d:04}"));
            i += 1;
        }
        frac.truncate(dscale);
    }
    let neg = sign == 0x4000;
    Ok(format!("{}{}{}", if neg { "-" } else { "" }, int_part, if dscale > 0 { format!(".{frac}") } else { String::new() }))
}

/// Ortszeit (Europe/Berlin, als UTC gelesen) → JSON wie `JSON.stringify(new Date(…))`; ungültig → `null`.
fn local_iso(local_as_utc_ms: i64) -> Value {
    let utc = dvhub_types::zones::local_to_utc_first(local_as_utc_ms);
    dvhub_types::tz::iso_string(utc as f64).map(Value::String).unwrap_or(Value::Null)
}

fn decode(ty: &Type, raw: Option<&[u8]>) -> Result<Value, String> {
    let Some(b) = raw else { return Ok(Value::Null) };
    Ok(match *ty {
        Type::BOOL => Value::Bool(b.first().copied().unwrap_or(0) != 0),
        Type::INT2 => Value::from(be_i16(b, 0)?),
        Type::INT4 => Value::from(be_i32(b, 0)?),
        Type::OID | Type::REGCLASS | Type::REGPROC | Type::XID => Value::from(be_i32(b, 0)? as u32),
        Type::INT8 => Value::String(be_i64(b, 0)?.to_string()),
        Type::FLOAT4 => {
            let x = b.get(0..4).map(|x| f32::from_be_bytes([x[0], x[1], x[2], x[3]])).ok_or("kurz")?;
            f64_value(f64::from(x))
        }
        Type::FLOAT8 => f64_value(f64::from_bits(be_i64(b, 0)? as u64)),
        Type::NUMERIC => Value::String(numeric_text(b)?),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN | Type::CHAR => {
            Value::String(String::from_utf8_lossy(b).into_owned())
        }
        Type::TIMESTAMPTZ => {
            let us = be_i64(b, 0)?;
            let ms = PG_EPOCH_MS + us.div_euclid(1000);
            dvhub_types::tz::iso_string(ms as f64).map(Value::String).unwrap_or(Value::Null)
        }
        // Node `postgres-date`: TIMESTAMP ohne Zone ist Ortszeit (`new Date(y, m, d, h, mi, s, ms)`, DVhub läuft in
        // Europe/Berlin); Lücke im Frühjahr mit dem Versatz davor, Doppelstunde im Herbst die frühere (V8).
        Type::TIMESTAMP => {
            let us = be_i64(b, 0)?;
            if us == i64::MAX || us == i64::MIN {
                return Ok(Value::Null); // 'infinity': Node ±Infinity, als JSON null
            }
            let local = PG_EPOCH_MS + us.div_euclid(1000);
            local_iso(local)
        }
        // Node `postgres-date`: DATE ist ein JS-`Date` der Orts-Mitternacht (`new Date(y, m, d)`), als JSON
        // `toISOString()` – z. B. 2026-12-08 → "2026-12-07T23:00:00.000Z" (A-P13, Koordinator 08.12.).
        Type::DATE => {
            let raw = be_i32(b, 0)?;
            if raw == i32::MAX || raw == i32::MIN {
                return Ok(Value::Null); // 'infinity': Node ±Infinity, als JSON null
            }
            let days = i64::from(raw) + PG_EPOCH_MS / 86_400_000;
            local_iso(days * 86_400_000)
        }
        Type::JSON => serde_json::from_slice(b).map_err(|e| e.to_string())?,
        Type::JSONB => serde_json::from_slice(b.get(1..).unwrap_or_default()).map_err(|e| e.to_string())?,
        Type::BYTEA => {
            let mut m = Map::new();
            m.insert("$bytes".into(), Value::String(hex::encode(b)));
            Value::Object(m)
        }
        Type::VOID => Value::Null,
        Type::INTERVAL => {
            let us = be_i64(b, 0)?;
            let days = be_i32(b, 8)?;
            let months = be_i32(b, 12)?;
            serde_json::json!({ "months": months, "days": days, "microseconds": us })
        }
        _ => match ty.kind() {
            postgres_types::Kind::Array(elem) => decode_array(elem, b)?,
            _ => return Err(format!("Spaltentyp {} nicht unterstützt", ty.name())),
        },
    })
}

fn decode_array(elem: &Type, b: &[u8]) -> Result<Value, String> {
    let ndim = be_i32(b, 0)? as usize;
    if ndim == 0 {
        return Ok(Value::Array(Vec::new()));
    }
    let mut dims = Vec::with_capacity(ndim);
    for i in 0..ndim {
        dims.push(be_i32(b, 12 + 8 * i)? as usize);
    }
    let mut pos = 12 + 8 * ndim;
    let total: usize = dims.iter().product();
    let mut flat = Vec::with_capacity(total);
    for _ in 0..total {
        let len = be_i32(b, pos)?;
        pos += 4;
        if len < 0 {
            flat.push(Value::Null);
        } else {
            let l = len as usize;
            flat.push(decode(elem, Some(b.get(pos..pos + l).ok_or("kurz")?))?);
            pos += l;
        }
    }
    fn nest(flat: &mut std::vec::IntoIter<Value>, dims: &[usize]) -> Value {
        match dims {
            [n] => Value::Array(flat.take(*n).collect()),
            [n, rest @ ..] => Value::Array((0..*n).map(|_| nest(flat, rest)).collect()),
            [] => Value::Null,
        }
    }
    Ok(nest(&mut flat.into_iter(), &dims))
}

/// Zeilen von `tokio-postgres` in die Node-Form.
pub fn rows_to_json(rows: &[tokio_postgres::Row]) -> DbResult<Vec<Row>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut m = Map::new();
        for (i, col) in row.columns().iter().enumerate() {
            let raw: Raw<'_> = row.try_get(i).map_err(DbError::from)?;
            let v = decode(&raw.0, raw.1).map_err(|e| DbError::msg(format!("Spalte {}: {e}", col.name())))?;
            m.insert(col.name().to_string(), v);
        }
        out.push(m);
    }
    Ok(out)
}

/// Abfrage an einem `tokio_postgres::Client` (auch `deadpool_postgres::Object` über `Deref`).
pub async fn client_query(client: &tokio_postgres::Client, sql: &str, params: &[Value]) -> DbResult<Rows> {
    let tp = text_params(params);
    let refs: Vec<&(dyn ToSql + Sync)> = tp.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
    let stmt = client.prepare(sql).await?;
    if stmt.columns().is_empty() {
        let n = client.execute(&stmt, &refs).await?;
        return Ok(Rows { rows: Vec::new(), row_count: n });
    }
    let rows = client.query(&stmt, &refs).await?;
    let json = rows_to_json(&rows)?;
    Ok(Rows { row_count: json.len() as u64, rows: json })
}

/// Eine Verbindung aus dem Pool als [`Sql`].
///
/// Merkt sich, ob sie in einer offenen oder abgebrochenen Transaktion stehen kann (`BEGIN` ohne `COMMIT`/`ROLLBACK`,
/// fehlgeschlagener Mehrfach-Text). Eine solche Verbindung geht beim Freigeben NICHT in den Pool zurück, sondern wird
/// geschlossen: sonst liefen fremde Schreibvorgänge in der Transaktion (V-DB P1; Node: pg-pool verwirft Verbindungen
/// nach einem Fehler).
pub struct PgConn {
    obj: Option<deadpool_postgres::Object>,
    dirty: std::sync::atomic::AtomicBool,
}

impl PgConn {
    pub fn new(obj: deadpool_postgres::Object) -> Self {
        Self { obj: Some(obj), dirty: std::sync::atomic::AtomicBool::new(false) }
    }

    fn client(&self) -> &deadpool_postgres::Object {
        // `obj` ist nur in `drop` leer.
        self.obj.as_ref().unwrap_or_else(|| unreachable!("PgConn nach drop benutzt"))
    }

    /// Ob die Verbindung beim Freigeben verworfen wird (für Tests).
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn set_dirty(&self, v: bool) {
        self.dirty.store(v, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for PgConn {
    fn drop(&mut self) {
        if self.is_dirty()
            && let Some(o) = self.obj.take()
        {
            drop(deadpool_postgres::Object::take(o));
        }
    }
}

/// Erste Anweisung ohne Leerraum/Strichpunkt, groß geschrieben.
fn tx_word(sql: &str) -> String {
    sql.trim().trim_end_matches(';').trim().to_ascii_uppercase()
}

#[async_trait]
impl Sql for PgConn {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        let w = tx_word(sql);
        let begin = matches!(w.as_str(), "BEGIN" | "START TRANSACTION");
        let end = matches!(w.as_str(), "COMMIT" | "ROLLBACK" | "END");
        if begin {
            self.set_dirty(true);
        }
        let r = client_query(self.client(), sql, params).await;
        if end && r.is_ok() {
            self.set_dirty(false);
        }
        r
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        // Ein Fehler im Mehrfach-Text (oder ein Abbruch mittendrin) kann die Verbindung in einer Transaktion lassen.
        self.set_dirty(true);
        let r = self.client().batch_execute(sql).await.map_err(DbError::from);
        if r.is_ok() {
            self.set_dirty(false);
        }
        r
    }
}

// --- Werte lesen (wie die Node-Umwandlungen `Number(x)`, `new Date(x)`) ----------------------------------------------

/// JS `Number(v)` für Zeilenwerte (Text-Zahlen aus `int8`/`numeric` eingeschlossen); `None` für NaN/leer.
pub fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { Some(0.0) } else { t.parse::<f64>().ok() }
        }
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    }
    .filter(|x| x.is_finite())
}

/// Zeitpunkt eines Werts (ISO-Text, `{"$date": …}` aus Vektoren, Zahl in ms).
pub fn ts_ms(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::String(s) => parse_iso_ms(s),
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).map(|x| x as i64),
        Value::Object(m) => m.get("$date").and_then(|d| d.as_str()).and_then(parse_iso_ms),
        _ => None,
    }
}

/// `Date.parse` für ISO-Formen `YYYY-MM-DD[THH:MM[:SS[.f+]]][Z|±HH[:]MM]` (auch mit Leerzeichen statt `T`, wie Postgres
/// ausgibt). Ohne Zone: Datum allein = UTC, mit Uhrzeit = Ortszeit Berlin (wie JS mit TZ=Europe/Berlin).
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&mo) || d == 0 || d > dvhub_types::tz::days_in_month(y, mo) {
        return None;
    }
    let day_ms = dvhub_types::tz::days_from_civil(y, mo, d) * 86_400_000;
    if b.len() == 10 {
        return Some(day_ms);
    }
    if b[10] != b'T' && b[10] != b' ' {
        return None;
    }
    let rest = &s[11..];
    let (clock, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let mut parts = clock.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let mi: i64 = parts.next()?.parse().ok()?;
    let (sec, frac_ms) = match parts.next() {
        None => (0, 0),
        Some(sp) => {
            let (si, fr) = sp.split_once('.').unwrap_or((sp, ""));
            let sec: i64 = si.parse().ok()?;
            let mut f = String::from(fr);
            if !f.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            f.truncate(3);
            while f.len() < 3 {
                f.push('0');
            }
            (sec, f.parse::<i64>().ok()?)
        }
    };
    if h > 24 || mi > 59 || sec > 59 {
        return None;
    }
    let local = day_ms + ((h * 60 + mi) * 60 + sec) * 1000 + frac_ms;
    match zone {
        Some(z) if z.eq_ignore_ascii_case("z") => Some(local),
        Some(z) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let digits: String = z[1..].chars().filter(|c| c.is_ascii_digit()).collect();
            let (oh, om) = match digits.len() {
                2 => (digits.parse::<i64>().ok()?, 0),
                4 => (digits[0..2].parse::<i64>().ok()?, digits[2..4].parse::<i64>().ok()?),
                _ => return None,
            };
            Some(local - sign * (oh * 60 + om) * 60_000)
        }
        // wie V8: Lücke mit dem Versatz davor, Doppelstunde die frühere
        None => Some(dvhub_types::zones::local_to_utc_first(local)),
    }
}

pub use dvhub_types::jsdate::iso;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parameter_wie_pg() {
        assert_eq!(param_text(&json!(null)), None);
        assert_eq!(param_text(&json!(5)).as_deref(), Some("5"));
        assert_eq!(param_text(&json!(5.0)).as_deref(), Some("5"));
        assert_eq!(param_text(&json!(1038.8530583143445)).as_deref(), Some("1038.8530583143445"));
        assert_eq!(param_text(&json!(["a", null, "b\"c\\"])).as_deref(), Some(r#"{"a",NULL,"b\"c\\"}"#));
        assert_eq!(param_text(&json!([1, 2.5])).as_deref(), Some(r#"{"1","2.5"}"#));
        assert_eq!(param_text(&json!({"a": 1})).as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(param_text(&bytea_param(&[0xab, 1])).as_deref(), Some("\\xab01"));
        assert_eq!(js_number_string(1e21), "1e+21");
        assert_eq!(js_number_string(1e-7), "1e-7");
        assert_eq!(js_number_string(0.1), "0.1");
    }

    #[test]
    fn iso_lesen() {
        assert_eq!(parse_iso_ms("2026-12-02T07:00:00.000Z"), Some(1_796_194_800_000));
        assert_eq!(parse_iso_ms("2026-12-02T07:00:00Z"), Some(1_796_194_800_000));
        assert_eq!(parse_iso_ms("2026-12-02 08:00:00+01"), Some(1_796_194_800_000));
        assert_eq!(parse_iso_ms("2026-12-02T08:00:00.5+01:00"), Some(1_796_194_800_500));
        assert_eq!(parse_iso_ms("2026-12-02"), Some(1_796_169_600_000));
        assert_eq!(parse_iso_ms("2026-12-02T08:00:00"), Some(1_796_194_800_000), "ohne Zone = Berlin");
        assert_eq!(parse_iso_ms("kaputt"), None);
        assert_eq!(iso(1_796_194_800_000), "2026-12-02T07:00:00.000Z");
    }

    fn date_bytes(y: i64, m: u32, d: u32) -> Vec<u8> {
        let days = dvhub_types::tz::days_from_civil(y, m, d) - PG_EPOCH_MS / 86_400_000;
        (days as i32).to_be_bytes().to_vec()
    }

    fn ts_bytes(local_as_utc_ms: i64) -> Vec<u8> {
        ((local_as_utc_ms - PG_EPOCH_MS) * 1000).to_be_bytes().to_vec()
    }

    /// Node `pg-types`/`postgres-date` (TZ Europe/Berlin): DATE = JS-`Date` der Orts-Mitternacht, als JSON ISO.
    /// Erwartungen mit Node 22 erzeugt (`postgres-date` aus 84694cce, `TZ=Europe/Berlin`).
    #[test]
    fn date_wie_node_orts_mitternacht() {
        let fall = |y, m, d| decode(&Type::DATE, Some(&date_bytes(y, m, d))).unwrap();
        assert_eq!(fall(2026, 12, 8), json!("2026-12-07T23:00:00.000Z"), "Winter");
        assert_eq!(fall(2026, 7, 15), json!("2026-07-14T22:00:00.000Z"), "Sommer");
        assert_eq!(fall(2026, 3, 29), json!("2026-03-28T23:00:00.000Z"), "Umstellung Frühjahr (Mitternacht noch MEZ)");
        assert_eq!(fall(2026, 3, 30), json!("2026-03-29T22:00:00.000Z"), "Tag nach Umstellung Frühjahr");
        assert_eq!(fall(2026, 10, 25), json!("2026-10-24T22:00:00.000Z"), "Umstellung Herbst (Mitternacht noch MESZ)");
        assert_eq!(fall(2026, 10, 26), json!("2026-10-25T23:00:00.000Z"), "Tag nach Umstellung Herbst");
        // 'infinity'/'-infinity': Node Zahl ±Infinity, als JSON null
        assert_eq!(decode(&Type::DATE, Some(&i32::MAX.to_be_bytes())).unwrap(), Value::Null);
        assert_eq!(decode(&Type::DATE, Some(&i32::MIN.to_be_bytes())).unwrap(), Value::Null);
        // Feld eines DATE[] ebenso
        let mut arr = Vec::new();
        for x in [1i32, 0, 1082, 1, 1] {
            arr.extend_from_slice(&x.to_be_bytes());
        }
        arr.extend_from_slice(&4i32.to_be_bytes());
        arr.extend_from_slice(&date_bytes(2026, 12, 8));
        assert_eq!(decode_array(&Type::DATE, &arr).unwrap(), json!(["2026-12-07T23:00:00.000Z"]));
    }

    /// TIMESTAMP ohne Zone: Node liest Ortszeit (Berlin); Lücke im Frühjahr mit dem Versatz davor, Doppelstunde im
    /// Herbst die frühere (V8). TIMESTAMPTZ bleibt UTC.
    #[test]
    fn timestamp_ohne_zone_wie_node_ortszeit() {
        let at = |y, m, d, h: i64, mi: i64, ms: i64| {
            let local = dvhub_types::tz::days_from_civil(y, m, d) * 86_400_000 + (h * 60 + mi) * 60_000 + ms;
            decode(&Type::TIMESTAMP, Some(&ts_bytes(local))).unwrap()
        };
        assert_eq!(at(2026, 12, 8, 10, 0, 0), json!("2026-12-08T09:00:00.000Z"));
        assert_eq!(at(2026, 3, 29, 2, 30, 0), json!("2026-03-29T01:30:00.000Z"), "Lücke");
        assert_eq!(at(2026, 10, 25, 2, 30, 0), json!("2026-10-25T00:30:00.000Z"), "Doppelstunde: frühere");
        assert_eq!(at(2026, 10, 25, 3, 0, 0), json!("2026-10-25T02:00:00.000Z"));
        assert_eq!(at(2026, 7, 1, 12, 0, 123), json!("2026-07-01T10:00:00.123Z"));
        let utc = dvhub_types::tz::days_from_civil(2026, 12, 8) * 86_400_000 + 10 * 3_600_000;
        assert_eq!(decode(&Type::TIMESTAMPTZ, Some(&ts_bytes(utc))).unwrap(), json!("2026-12-08T10:00:00.000Z"));
    }

    /// `new Date("…T02:30:00")` ohne Zone an den Umstellungstagen (V8, `TZ=Europe/Berlin`).
    #[test]
    fn iso_ohne_zone_an_umstellungstagen_wie_v8() {
        assert_eq!(parse_iso_ms("2026-03-29T02:30:00").map(iso).as_deref(), Some("2026-03-29T01:30:00.000Z"));
        assert_eq!(parse_iso_ms("2026-10-25T02:30:00").map(iso).as_deref(), Some("2026-10-25T00:30:00.000Z"));
        assert_eq!(parse_iso_ms("2026-10-25T03:00:00").map(iso).as_deref(), Some("2026-10-25T02:00:00.000Z"));
    }

    #[test]
    fn numeric_text_wie_postgres() {
        // 12345.678 = digits [1, 2345, 6780], weight 1, dscale 3
        let mut b = Vec::new();
        for x in [3i16, 1, 0, 3, 1, 2345, 6780] {
            b.extend_from_slice(&x.to_be_bytes());
        }
        assert_eq!(numeric_text(&b).as_deref(), Ok("12345.678"));
        // 0.05 = digits [500], weight -1, dscale 2
        let mut b = Vec::new();
        for x in [1i16, -1, 0, 2, 500] {
            b.extend_from_slice(&x.to_be_bytes());
        }
        assert_eq!(numeric_text(&b).as_deref(), Ok("0.05"));
        // -7 = digits [7], weight 0, sign neg, dscale 0
        let mut b = Vec::new();
        for x in [1i16, 0, 0x4000, 0, 7] {
            b.extend_from_slice(&x.to_be_bytes());
        }
        assert_eq!(numeric_text(&b).as_deref(), Ok("-7"));
    }
}
