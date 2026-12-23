//! Port `DbPort` (`dvhub-store` → alle): Verbindungen aus dem Pool (PostgreSQL/TimescaleDB).
//!
//! Abweichung vom Entwurf (`Option<dvhub_store::Db>`): ein Trait in `dvhub-core`, sonst hingen `dvhub-core` und
//! `dvhub-store` im Kreis voneinander ab. Pool = `deadpool-postgres` (Vorab-Liste), Abfragen über `tokio-postgres`.

use async_trait::async_trait;
use std::sync::Arc;

use super::{PortError, PortResult};

#[async_trait]
pub trait DbPort: Send + Sync {
    /// Eine Verbindung aus dem Pool.
    async fn conn(&self) -> PortResult<deadpool_postgres::Object>;
    /// Schema bereit (Migrationen durch) – Node `telemetryReady`.
    fn ready(&self) -> bool;
    /// Platz für eine Abfrage über die ganze Historie (siehe `dvhub_sql::Pool::heavy_slot`); `None` = sofort.
    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        None
    }
    /// `true`: [`Self::heavy_slot`] vergibt nur einen Platz zugleich (Kleinstgerät).
    fn heavy_one_at_a_time(&self) -> bool {
        false
    }
}

/// Die Datenbank, wie Dienste sie halten.
pub type Db = Arc<dyn DbPort>;

/// Leer: keine Datenbank.
pub struct NoDb;

#[async_trait]
impl DbPort for NoDb {
    async fn conn(&self) -> PortResult<deadpool_postgres::Object> {
        Err(PortError::NotYet("DbPort (P11)"))
    }
    fn ready(&self) -> bool {
        false
    }
}

/// Der Datenbank-Port als [`dvhub_sql::Sql`]: je Abfrage eine Verbindung aus dem Pool (Node `pool.query`).
/// Vorher als Kopie in `dvhub-forecast`; hier für alle Pakete, die `ctx.db` wie `pg` abfragen.
pub struct PortSql(pub Db);

#[async_trait]
impl dvhub_sql::Sql for PortSql {
    async fn query(&self, sql: &str, params: &[serde_json::Value]) -> dvhub_sql::DbResult<dvhub_sql::Rows> {
        let c = self.0.conn().await.map_err(|e| dvhub_sql::DbError::msg(e.to_string()))?;
        dvhub_sql::client_query(&c, sql, params).await
    }
    async fn batch(&self, sql: &str) -> dvhub_sql::DbResult<()> {
        let c = self.0.conn().await.map_err(|e| dvhub_sql::DbError::msg(e.to_string()))?;
        c.batch_execute(sql).await.map_err(dvhub_sql::DbError::from)
    }
}
