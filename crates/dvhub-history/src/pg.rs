//! Abfrage-Schicht wie node-pg: gemeinsam in `dvhub-sql`; hier nur die Anbindung an `ctx.db`
//! – mit **typisierten** Parametern: JSON-Werte werden über [`typed_params`] in
//! echte Postgres-Typen gesendet (Zahl → INT8/FLOAT8, String → TEXT, Bool → BOOL, `{"$bytes"}` → BYTEA,
//! ISO-Zeit → TIMESTAMPTZ, Liste → _text, `null` → UNKNOWN/NULL), damit die Datenbank nicht erst Runden für Typen
//! ableiten muss und der Server die echten Typen sieht.

use async_trait::async_trait;
use bytes::BytesMut;
pub use dvhub_sql::*;
use serde_json::Value;
use tokio_postgres::types::{IsNull, ToSql, Type};

// --- Anbindung an `ctx.db` (Port `DbPort`, `dvhub-store`) ------------------------------------------------------------------------

/// `ctx.db` als [`Sql`]/[`Pool`]: jede Abfrage nimmt eine Verbindung aus dem Pool (wie `pool.query` in Node).
pub struct PortDb(pub dvhub_core::ports::Db);

fn port_error(e: dvhub_core::ports::PortError) -> DbError {
    DbError::msg(e.to_string())
}

#[async_trait]
impl Sql for PortDb {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        let c = self.0.conn().await.map_err(port_error)?;
        typed_client_query(&c, sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        let c = self.0.conn().await.map_err(port_error)?;
        c.batch_execute(sql).await.map_err(DbError::from)
    }
    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        self.0.heavy_slot().await
    }
    fn heavy_one_at_a_time(&self) -> bool {
        self.0.heavy_one_at_a_time()
    }
}

/// Eine typisierte Verbindung (Abfragen über [`typed_client_query`]); wie `dvhub_sql::PgConn`, nur dass
/// [`timed_query`](crate::store::timed_query) über [`PortDb`] die Parameter typisiert sendet.
pub struct TypedConn(pub deadpool_postgres::Object);

#[async_trait]
impl Sql for TypedConn {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        typed_client_query(&self.0, sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch_execute(sql).await.map_err(DbError::from)
    }
}

#[async_trait]
impl Pool for PortDb {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(TypedConn(self.0.conn().await.map_err(port_error)?)))
    }
}

// --- Typisierte Parameter -----------------------------------------------------------

/// Sekunden zwischen 1970-01-01 und 2000-01-01 (Postgres-Epoche); TIMESTAMPTZ im Binärformat ist µs ab dort.
const PG_EPOCH_MS: i64 = 946_684_800_000;

/// Ein JSON-Wert als typisierter Abfrage-Parameter (`query_typed`): statt untypisiertem Text (OID UNKNOWN) trägt
/// der Client den echten Typ bei, die Werte gehen im Binärformat.
#[derive(Debug)]
pub enum TypedValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    /// ms seit 1970-01-01 UTC (TIMESTAMPTZ; gesendet als µs ab 2000-01-01).
    TimeMs(i64),
    Bytes(Vec<u8>),
    TextArray(Vec<Option<String>>),
}

impl TypedValue {
    /// Der Typ des Parameters (so, wie ihn `pg_typeof($n)` zurückgibt).
    pub fn ty(&self) -> Type {
        match self {
            TypedValue::Null => Type::UNKNOWN,
            TypedValue::Bool(_) => Type::BOOL,
            TypedValue::Int(_) => Type::INT8,
            TypedValue::Float(_) => Type::FLOAT8,
            TypedValue::Text(_) => Type::TEXT,
            TypedValue::TimeMs(_) => Type::TIMESTAMPTZ,
            TypedValue::Bytes(_) => Type::BYTEA,
            TypedValue::TextArray(_) => Type::TEXT_ARRAY,
        }
    }
}

impl ToSql for TypedValue {
    fn to_sql(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match self {
            TypedValue::Null => Ok(IsNull::Yes),
            TypedValue::Bool(b) => {
                out.extend_from_slice(&[u8::from(*b)]);
                Ok(IsNull::No)
            }
            TypedValue::Int(i) => {
                out.extend_from_slice(&i.to_be_bytes());
                Ok(IsNull::No)
            }
            TypedValue::Float(x) => {
                out.extend_from_slice(&x.to_bits().to_be_bytes());
                Ok(IsNull::No)
            }
            TypedValue::Text(s) => {
                out.extend_from_slice(s.as_bytes());
                Ok(IsNull::No)
            }
            TypedValue::TimeMs(ms) => {
                out.extend_from_slice(&((ms - PG_EPOCH_MS) * 1000).to_be_bytes());
                Ok(IsNull::No)
            }
            TypedValue::Bytes(b) => {
                out.extend_from_slice(b);
                Ok(IsNull::No)
            }
            // Text-Liste: Kodierung von tokio-postgres selbst (Kopf: Dimensionen, NULL-Flagge, Element-OID 25, je
            // Dimension Länge + Untergrenze). Die frühere Handkodierung schrieb OID 1 statt 25 – PostgreSQL lehnte
            // jede `= ANY($n)`-Abfrage mit 42804 ab (Koordinator 09.12., Wegwerf-DB-Test).
            TypedValue::TextArray(items) => items.to_sql(&Type::TEXT_ARRAY, out),
        }
    }
    fn accepts(_ty: &Type) -> bool {
        true
    }
    fn to_sql_checked(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        self.to_sql(_ty, out)
    }
}

/// Ein JSON-Wert → typisierter Parameter. ISO-Zeit **mit Uhrzeit** (`…T…`/`… …`) → TIMESTAMPTZ (Datum allein bleibt
/// TEXT, damit Textvergleiche nicht kippen); `{"$bytes": "hex"}` → BYTEA; Listen → _text (Elemente wie `pg`
/// `arrayString` in Textform); übrige Objekte als JSON-Text.
pub fn typed_param(v: &Value) -> TypedValue {
    match v {
        Value::Null => TypedValue::Null,
        Value::Bool(b) => TypedValue::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                TypedValue::Int(i)
            } else if let Some(u) = n.as_u64().filter(|u| *u <= i64::MAX as u64) {
                TypedValue::Int(u as i64)
            } else {
                TypedValue::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(s) => {
            let has_time = matches!(s.as_bytes().get(10), Some(b'T' | b' '));
            match parse_iso_ms(s).filter(|_| has_time) {
                Some(ms) => TypedValue::TimeMs(ms),
                None => TypedValue::Text(s.clone()),
            }
        }
        Value::Array(a) => TypedValue::TextArray(a.iter().map(param_text).collect()),
        Value::Object(m) => {
            if let (1, Some(Value::String(hex))) = (m.len(), m.get("$bytes"))
                && let Ok(b) = hex::decode(hex)
            {
                return TypedValue::Bytes(b);
            }
            TypedValue::Text(serde_json::to_string(v).unwrap_or_default())
        }
    }
}

/// Parameterliste typisiert ([`typed_param`] je Wert).
pub fn typed_params(params: &[Value]) -> Vec<TypedValue> {
    params.iter().map(typed_param).collect()
}

/// Referenzen für `query_typed`/`query_typed_raw` (`tp` muss länger leben als das Ergebnis).
pub fn typed_refs(tp: &[TypedValue]) -> Vec<(&(dyn ToSql + Sync), Type)> {
    tp.iter().map(|p| (p as &(dyn ToSql + Sync), p.ty())).collect()
}

/// Abfrage wie [`client_query`], aber mit **typisierten** Parametern (unbenannte Anweisung, ein Hin und Her):
/// Zahlen als INT8/FLOAT8, Texte als TEXT, `{"$bytes"}` als BYTEA, ISO-Zeiten als TIMESTAMPTZ, Listen als _text.
pub async fn typed_client_query(client: &tokio_postgres::Client, sql: &str, params: &[Value]) -> DbResult<Rows> {
    let tp = typed_params(params);
    let typed: Vec<(&(dyn ToSql + Sync), Type)> = typed_refs(&tp);
    // `query_typed_raw` statt `query_typed`: nur so kennt der Strom die betroffenen Zeilen (node-pg `rowCount` bei
    // UPDATE/INSERT ohne `RETURNING`); bei SELECT ist es die Zahl der Zeilen.
    let stream = client.query_typed_raw(sql, typed).await?;
    futures_util::pin_mut!(stream);
    let mut rows = Vec::new();
    while let Some(row) = futures_util::TryStreamExt::try_next(&mut stream).await? {
        rows.push(row);
    }
    let affected = stream.rows_affected();
    let json = rows_to_json(&rows)?;
    Ok(Rows { row_count: affected.unwrap_or(json.len() as u64), rows: json })
}
