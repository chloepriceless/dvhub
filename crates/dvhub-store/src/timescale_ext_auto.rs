//! Container: TimescaleDB-Erweiterung nach einem DB-Image-Update selbst anheben – Node
//! `services/timescale-ext-auto.js` @84694cce. Läuft VOR dem eigenen Pool (das ALTER muss der erste Befehl einer
//! frischen Sitzung sein); eigene Verbindung als DB-Admin, höchstens eine.

use crate::db_client::{DbConfig, PgDb};
use crate::sql::Sql;
use serde_json::{Value, json};

pub const PROBE_SQL: &str = "SELECT installed_version, default_version
  FROM pg_available_extensions WHERE name = 'timescaledb'";
pub const META_SQL: &str = "UPDATE _timescaledb_catalog.metadata m SET value = e.extversion
  FROM pg_extension e WHERE e.extname = 'timescaledb' AND m.key = 'timescaledb_version' AND m.value <> e.extversion";

/// Verbindungsprüfung (Node `connect(pool)`).
pub type ConnectFn = dyn Fn(&PgDb) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> + Send + Sync;

/// Node `upgradeTimescaleIfPending`. `connect`: Verbindungsprüfung mit Wiederholung (Node `connectWithRetry`).
pub async fn upgrade_timescale_if_pending(
    db: &DbConfig,
    admin_user: Option<&str>,
    admin_password: Option<&str>,
    log: &(dyn Fn(&str, Value, &str) + Send + Sync),
    connect: Option<&ConnectFn>,
) -> Value {
    let (Some(u), Some(p)) = (admin_user.filter(|s| !s.is_empty()), admin_password.filter(|s| !s.is_empty())) else {
        return json!({"upgraded": false, "reason": "no_admin"});
    };
    let cfg = DbConfig { user: u.into(), password: p.into(), pool_max: Some(1), ..db.clone() };
    let res: Result<Value, String> = async {
        let probe = PgDb::new(cfg.clone(), 1).map_err(|e| e.message)?;
        if let Some(c) = connect {
            c(&probe).await?;
        }
        let r = probe.query(PROBE_SQL, &[]).await.map_err(|e| e.message);
        probe.close();
        let r = r?;
        let row = r.rows.first().cloned().unwrap_or_default();
        let s = |k: &str| row.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
        let (from, to) = (s("installed_version"), s("default_version"));
        let Some(from) = from else { return Ok(json!({"upgraded": false, "reason": "not_installed"})) };
        if to.as_deref().is_none_or(|t| t == from) {
            return Ok(json!({"upgraded": false, "reason": "current", "version": from}));
        }
        let up = PgDb::new(cfg.clone(), 1).map_err(|e| e.message)?;
        let r = up.batch("ALTER EXTENSION timescaledb UPDATE").await.map_err(|e| e.message);
        if r.is_ok() {
            let _ = up.batch(META_SQL).await;
        }
        up.close();
        r?;
        log("timescale_extension_upgraded", json!({"from": from, "to": to}), "info");
        Ok(json!({"upgraded": true, "from": from, "to": to}))
    }
    .await;
    res.unwrap_or_else(|e| {
        log("timescale_extension_upgrade_error", json!({"error": e}), "warn");
        json!({"upgraded": false, "reason": "error", "error": e})
    })
}
