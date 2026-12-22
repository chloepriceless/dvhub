//! Abfrage-Schicht wie `node-pg`: gemeinsam in `dvhub-sql` (vorher Kopie von `dvhub_store::sql`
//! dd74c4d). `PortSql` (`ctx.db` als [`Sql`]) liegt in `dvhub_core::ports`. Pfade `crate::sql::…` bleiben.

pub use dvhub_core::ports::PortSql;
pub use dvhub_sql::*;
