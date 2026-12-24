//! `dvhub-store` – Datenbank, Migrationen, Schreibpuffer, Speicher, Sicherung, Export.
//!
//! **Besitz: `dvhub-store`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
//! Moduldatei steht für eine Node-Datei @84694cce, damit kein Paket `lib.rs` oder `Cargo.toml` eines anderen
//! anfassen muss. Neue externe Abhängigkeiten nur in Absprache mit `dvhub`.
//!
//! Andocken an das Gerüst (`dvhub serve`, Crate `dvhub`):
//! * [`routes`] – die HTTP-Routen dieses Pakets (Pfad/Methode/Auth wie `schema/routes.json`). Routen
//!   aus `schema/routes.json`, die noch kein Paket liefert, beantwortet das Gerüst mit 501 `not_yet_ported`.
//! * [`services`] – die Dienste dieses Pakets (Start-Phase und Stopp-Stufe siehe `dvhub_core::service`).
//! * Ports, die dieses Paket anbietet, setzt es in [`services`] bzw. im eigenen Dienst-Start in `ctx.ports` ein.
//!
//! | Modul | Node-Vorlage |
//! |---|---|
//! | [`db_client`] | `db-client.js` |
//! | [`migration_runner`] | `migration-runner.js` |
//! | [`telemetry_store_pg`] | `telemetry-store-pg.js` |
//! | [`telemetry_store`] | `telemetry-store.js` |
//! | [`buffers`] | `server.js (liveTelemetryBuffer, controlEventBuffer)` |
//! | [`live_minutes`] | `services/live-minutes.js` |
//! | [`telemetry_tiers`] | `services/telemetry-tiers.js` |
//! | [`raw_retention`] | `services/raw-retention.js` |
//! | [`log_retention`] | `services/log-retention.js` |
//! | [`storage_guard`] | `services/storage-guard.js` |
//! | [`storage_profile`] | `services/storage-profile.js` |
//! | [`storage_mounts`] | `services/storage-mounts.js` |
//! | [`db_tuning`] | `services/db-tuning.js` |
//! | [`timescale_maintenance`] | `services/timescale-maintenance.js` |
//! | [`timescale_ext_auto`] | `services/timescale-ext-auto.js` |
//! | [`db_backup`] | `services/db-backup.js` |
//! | [`db_backup_scheduler`] | `services/db-backup-scheduler.js` |
//! | [`smb_target`] | `services/smb-target.js` |
//! | [`export`] | `routes-api.js (CSV/Parquet-Export, /api/history/raw/export.*)` |
//! | [`db_routes`] | `routes/admin-routes.js (/api/db/*), routes-api.js (/api/storage/*)` |

pub mod buffers;
mod clock_proof;
pub mod db_backup;
pub mod db_backup_scheduler;
pub mod db_client;
pub mod db_routes;
pub mod db_tuning;
pub mod dump_stream;
pub mod export;
pub mod live_minutes;
pub mod log_retention;
pub mod migration_runner;
pub mod peak_store_pg;
pub mod price_store_pg;
pub mod query_series;
pub mod raw_retention;
pub mod rows;
pub mod service;
pub mod slot_store_pg;
pub mod smb_target;
pub mod sql;
pub mod storage_guard;
pub mod storage_mounts;
pub mod storage_profile;
pub mod telemetry_store;
pub mod telemetry_store_pg;
pub mod telemetry_tiers;
#[cfg(test)]
pub(crate) mod testutil;
pub mod timescale_ext_auto;
pub mod timescale_maintenance;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P11";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("db_client", "db-client.js"),
    ("migration_runner", "migration-runner.js"),
    ("telemetry_store_pg", "telemetry-store-pg.js"),
    ("peak_store_pg", "telemetry-store-pg.js (getGridImportPeak, getPeakBillingMonths; P04)"),
    ("telemetry_store", "telemetry-store.js"),
    ("buffers", "server.js (liveTelemetryBuffer, controlEventBuffer)"),
    ("live_minutes", "services/live-minutes.js"),
    ("telemetry_tiers", "services/telemetry-tiers.js"),
    ("raw_retention", "services/raw-retention.js"),
    ("log_retention", "services/log-retention.js"),
    ("storage_guard", "services/storage-guard.js"),
    ("storage_profile", "services/storage-profile.js"),
    ("storage_mounts", "services/storage-mounts.js"),
    ("db_tuning", "services/db-tuning.js"),
    ("timescale_maintenance", "services/timescale-maintenance.js"),
    ("timescale_ext_auto", "services/timescale-ext-auto.js"),
    ("db_backup", "services/db-backup.js"),
    ("db_backup_scheduler", "services/db-backup-scheduler.js"),
    ("smb_target", "services/smb-target.js"),
    ("export", "routes-api.js (CSV/Parquet-Export, /api/history/raw/export.*)"),
    ("db_routes", "routes/admin-routes.js (/api/db/*), routes-api.js (/api/storage/*)"),
    ("slot_store_pg", "telemetry-store-pg.js (list*ActualSlots, writeForecastPoints; Port SlotStore)"),
];

/// HTTP-Routen dieses Pakets: `/api/db/*` (6) und `/api/storage/*` (2).
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    db_routes::routes(service::shared(ctx))
}

/// Port `Db` für `Ctx.db` (derselbe Pool wie Dienst und Routen); `None` bei `telemetry.enabled = false`.
/// Einbau in `crates/dvhub/src/serve.rs::build_ctx`: `ctx.db = dvhub_store::db_port(&ctx);`.
pub fn db_port(ctx: &Ctx) -> Option<dvhub_core::Db> {
    let rt = service::shared(ctx);
    if rt.db.is_some() {
        // Ablagen für `dvhub-prices` und die Reihen-Abfrage für `dvhub-read`: mit `ctx.db` zusammen, damit
        // Statistik/Abgleich nicht den Leer-Port melden (Zusatz vom 08.12.).
        // Gemessene Slots und VRM-Prognose-Ablage für `dvhub-forecast`.
        ctx.ports.slot_store.install(Arc::new(slot_store_pg::PgSlotStore(rt.clone())));
        let ps = Arc::new(price_store_pg::PgPriceStore(rt.clone()));
        ctx.ports.price_store.install(ps.clone());
        ctx.ports.market_value_store.install(ps.clone());
        ctx.ports.telemetry_query.install(ps);
        // Spitzenwerte für Peak Shaving (gebaut von `dvhub-grid`).
        ctx.ports.peak_store.install(Arc::new(peak_store_pg::PgPeakStore(rt.clone())));
    }
    rt.db.clone().map(|d| d as dvhub_core::Db)
}

/// Dienste dieses Pakets: der Datenbank-Dienst (Phase Store).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![service::StoreService::new(service::shared(ctx))]
}
