//! PostgreSQL-Store (Node `telemetry-store-pg.js` @84694cce): Schema, SQL-Migrationen, Schreibweg der Messwerte
//! (Einzelzeilen, Minutenwerte + Pakete, `energy_slots_15m`), Steuerereignisse, Prüfprotokoll, Zeitplan-Stände,
//! Optimierer-Läufe, Importaufträge, Status.
//!
//! Die Lese-Abfragen der Historie (`querySeries`, `listMaterializedEnergySlots`, Fingerabdrücke …) gehören zu `dvhub-history`
//! (`dvhub-history`, über `ctx.db`); hier stehen nur die Leser, die `dvhub-store` selbst braucht (Status, Grenzen,
//! Steuerereignisse).

use crate::live_minutes::{self, LIVE_SOURCE, LIVE_TABLES_SQL, PACK_FORMAT, PackCodec};
use crate::rows::{SampleRow, js_num};
use crate::sql::{DbError, DbResult, Pool, Sql, bytea_param, iso, num, ts_ms};
use crate::telemetry_tiers::{TIER_1M_TABLE, mark_tier_dirty};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// `CREATE TABLE IF NOT EXISTS …` aus Node `ensurePgSchema` (wortgleich ausgeschnitten).
pub const ENSURE_PG_SCHEMA_SQL: &str = include_str!("../sql/ensure-pg-schema.sql");

/// Die SQL-Migrationen aus Node `dvhub/db/migrations/` (wortgleich, Hash in `sql/MIGRATIONS.sha256`).
pub const MIGRATIONS: &[(&str, &str)] = &[
    ("001-vrm-forecasts-unique.sql", include_str!("../migrations/001-vrm-forecasts-unique.sql")),
    ("002-enable-foreign-keys.sql", include_str!("../migrations/002-enable-foreign-keys.sql")),
    ("003-control-events-indexes.sql", include_str!("../migrations/003-control-events-indexes.sql")),
    ("004-check-constraints.sql", include_str!("../migrations/004-check-constraints.sql")),
    ("005-fk-indexes.sql", include_str!("../migrations/005-fk-indexes.sql")),
    ("006-unique-constraints.sql", include_str!("../migrations/006-unique-constraints.sql")),
    ("008-multi-schema-bootstrap.sql", include_str!("../migrations/008-multi-schema-bootstrap.sql")),
    ("009-shared-tables.sql", include_str!("../migrations/009-shared-tables.sql")),
    ("010-dv-tables.sql", include_str!("../migrations/010-dv-tables.sql")),
    ("011-opt-tables.sql", include_str!("../migrations/011-opt-tables.sql")),
    ("012-exec-tables.sql", include_str!("../migrations/012-exec-tables.sql")),
    ("013-updated-at-triggers.sql", include_str!("../migrations/013-updated-at-triggers.sql")),
    ("014-timescaledb.sql", include_str!("../migrations/014-timescaledb.sql")),
    ("015-audit-log-table.sql", include_str!("../migrations/015-audit-log-table.sql")),
    ("016-control-events-actor-columns.sql", include_str!("../migrations/016-control-events-actor-columns.sql")),
    ("017-schema-polish.sql", include_str!("../migrations/017-schema-polish.sql")),
    ("018-extend-telemetry-retention.sql", include_str!("../migrations/018-extend-telemetry-retention.sql")),
    ("019-series-metadata.sql", include_str!("../migrations/019-series-metadata.sql")),
    ("020-integration-health-snapshots.sql", include_str!("../migrations/020-integration-health-snapshots.sql")),
    ("021-inverter-efficiency-daily.sql", include_str!("../migrations/021-inverter-efficiency-daily.sql")),
    ("022-inverter-efficiency-bins.sql", include_str!("../migrations/022-inverter-efficiency-bins.sql")),
    ("023-log-aggregates.sql", include_str!("../migrations/023-log-aggregates.sql")),
    ("024-device-readings.sql", include_str!("../migrations/024-device-readings.sql")),
    ("025-storage-efficiency-daily.sql", include_str!("../migrations/025-storage-efficiency-daily.sql")),
    ("027-telemetry-tiers.sql", include_str!("../migrations/027-telemetry-tiers.sql")),
    ("028-live-minutes.sql", include_str!("../migrations/028-live-minutes.sql")),
    ("029-charger-efficiency-bins.sql", include_str!("../migrations/029-charger-efficiency-bins.sql")),
];

fn assert_sql_identifier(v: &str) -> bool {
    let mut c = v.chars();
    matches!(c.next(), Some(x) if x.is_ascii_alphabetic() || x == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Node `ensurePgSchema`: Tabellen anlegen, fremde Eigentümer best effort übernehmen (je Tabelle, nie tödlich).
pub async fn ensure_pg_schema(db: &dyn Sql) -> DbResult<()> {
    db.batch(ENSURE_PG_SCHEMA_SQL).await?;
    let rows = db
        .query(
            "
    SELECT tablename FROM pg_tables
    WHERE schemaname = 'public' AND tableowner <> current_user
  ",
            &[],
        )
        .await?;
    let mut reowned = 0;
    let mut skipped: Vec<String> = Vec::new();
    for r in rows.rows {
        let name = r.get("tablename").and_then(Value::as_str).unwrap_or_default().to_string();
        if !assert_sql_identifier(&name) {
            return Err(DbError::msg(format!("Invalid SQL tablename: {name}")));
        }
        match db.query(&format!("ALTER TABLE public.{name} OWNER TO current_user"), &[]).await {
            Ok(_) => reowned += 1,
            Err(_) => skipped.push(name),
        }
    }
    if !skipped.is_empty() {
        let sample = skipped.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        tracing::warn!(
            "[schema] ownership normalisation: re-owned {reowned}, left {} foreign-owned public table(s) under another owner (not owner/superuser) — continuing; DVhub tables unaffected. e.g.: {sample}",
            skipped.len()
        );
    }
    Ok(())
}

/// Node `runPendingMigrations`: Ergebnis `{applied, failed, skipped, missing}`. Best effort je Datei; nur ein Fehler
/// beim Lesen von `schema_migrations` vor einer Datei bricht ab (wie Node: die Abfrage dort ist nicht abgefangen).
pub async fn run_pending_migrations(db: &dyn Sql, timescaledb: bool) -> DbResult<Value> {
    let mut applied: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (f, sql_text) in MIGRATIONS {
        if *f == "014-timescaledb.sql" && !timescaledb {
            tracing::info!("[migration] skipping 014-timescaledb.sql (cfg.telemetry.database.timescaledb !== true)");
            skipped.push((*f).to_string());
            continue;
        }
        let version: i64 = f[..3].parse().unwrap_or(0);
        if !db.query("SELECT 1 FROM schema_migrations WHERE version = $1", &[json!(version)]).await?.rows.is_empty() {
            continue;
        }
        tracing::info!("[migration] applying {f}");
        match db.batch(sql_text).await {
            Ok(()) => applied.push(json!(f)),
            Err(e) => {
                tracing::error!("[migration] FAILED {f} (v{version}): {} {}", e.code.clone().unwrap_or_default(), e.message);
                failed
                    .push(json!({"file": f, "version": version, "code": e.code, "error": e.message.chars().take(300).collect::<String>()}));
            }
        }
    }
    let mut out = json!({"applied": applied, "failed": failed, "skipped": skipped, "missing": []});
    match db.query("SELECT version FROM schema_migrations", &[]).await {
        Ok(r) => {
            let have: HashSet<i64> = r.rows.iter().filter_map(|x| num(x.get("version"))).map(|x| x as i64).collect();
            let missing: Vec<&str> = MIGRATIONS
                .iter()
                .map(|(f, _)| *f)
                .filter(|f| !skipped.iter().any(|s| s == f))
                .filter(|f| !have.contains(&f[..3].parse::<i64>().unwrap_or(-1)))
                .collect();
            out["missing"] = json!(missing);
        }
        Err(e) => {
            out["missing"] = Value::Null;
            out["checkError"] = json!(e.message.chars().take(300).collect::<String>());
        }
    }
    Ok(out)
}

// --- energy_slots_15m ------------------------------------------------------------------------------------------------

pub const MATERIALIZED_SLOT_BUCKET_SECONDS: f64 = 900.0;
const SECOND_BATTERY_SERIES: [&str; 8] = [
    "second_battery_charge_w",
    "second_battery_discharge_w",
    "second_solar_to_battery_w",
    "second_grid_to_battery_w",
    "second_battery_to_grid_w",
    "second_battery_direct_use_w",
    "battery_to_second_battery_w",
    "second_battery_to_battery_w",
];
const MATERIALIZED_ENERGY_SERIES: [&str; 24] = [
    "grid_import_w",
    "grid_export_w",
    "grid_total_w",
    "pv_total_w",
    "pv_ac_w",
    "battery_power_w",
    "battery_charge_w",
    "battery_discharge_w",
    "load_power_w",
    "load_power_w_ex_managed",
    "vrm_solar_yield_w",
    "vrm_site_consumption_w",
    "vrm_grid_import_ref_w",
    "vrm_grid_export_ref_w",
    "vrm_consumption_input_w",
    "vrm_consumption_output_w",
    "self_consumption_w",
    "solar_direct_use_w",
    "solar_to_battery_w",
    "solar_to_grid_w",
    "grid_direct_use_w",
    "grid_to_battery_w",
    "battery_direct_use_w",
    "battery_to_grid_w",
];

/// Node `[...MATERIALIZED_ENERGY_SERIES]` (24 Hauptreihen + zweiter Akku, in Node-Reihenfolge).
pub fn materialized_energy_series() -> Vec<&'static str> {
    MATERIALIZED_ENERGY_SERIES.iter().chain(SECOND_BATTERY_SERIES.iter()).copied().collect()
}

/// Node `isMaterializedEnergySeries` (inkl. `pv_mppt_<1–999>_w`).
pub fn is_materialized_energy_series(k: &str) -> bool {
    if MATERIALIZED_ENERGY_SERIES.contains(&k) || SECOND_BATTERY_SERIES.contains(&k) {
        return true;
    }
    let Some(n) = k.strip_prefix("pv_mppt_").and_then(|r| r.strip_suffix("_w")) else { return false };
    (1..=3).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()) && !n.starts_with('0')
}

/// Node `energy-source-rule.js` Konstanten.
pub const LOCAL_SAMPLE_MAX_CREDIT_SECONDS: f64 = 90.0;

/// Node `localSampleCreditSeconds`.
pub fn local_sample_credit_seconds(resolution_seconds: Option<f64>, slot_seconds: f64, stale: bool) -> f64 {
    if stale {
        return 0.0;
    }
    match resolution_seconds {
        Some(s) if s.is_finite() && s > 0.0 => s.min(LOCAL_SAMPLE_MAX_CREDIT_SECONDS).min(slot_seconds),
        _ => 0.0,
    }
}

/// Node `sampleSpanEndMs`.
pub fn sample_span_end_ms(start_ms: f64, seconds: f64, next_start_ms: Option<f64>) -> f64 {
    let end = start_ms + seconds * 1000.0;
    match next_start_ms {
        Some(n) if seconds >= 86400.0 && n.is_finite() && n > start_ms && (n - end).abs() <= 3_600_000.0 => n,
        _ => end,
    }
}

/// Node `sampleEnergyBySlot` → (slotStartMs, kWh).
pub fn sample_energy_by_slot(
    ts_ms: i64,
    value: Option<f64>,
    resolution_seconds: Option<f64>,
    spread: bool,
    slot_seconds: f64,
    next_start_ms: Option<f64>,
) -> Vec<(i64, f64)> {
    let numeric = value.unwrap_or(0.0);
    let seconds = resolution_seconds.filter(|s| *s != 0.0 && !s.is_nan()).unwrap_or(0.0);
    let start = ts_ms as f64;
    if !numeric.is_finite() || !seconds.is_finite() || seconds <= 0.0 {
        return Vec::new();
    }
    let slot_ms = slot_seconds * 1000.0;
    let first = (start / slot_ms).floor() * slot_ms;
    if seconds <= slot_seconds || !spread {
        return vec![(first as i64, (numeric * seconds.min(slot_seconds)) / 3_600_000.0)];
    }
    let end = sample_span_end_ms(start, seconds, next_start_ms);
    let mut out = Vec::new();
    let mut s = first;
    while s < end {
        let overlap = end.min(s + slot_ms) - start.max(s);
        if overlap > 0.0 {
            out.push((s as i64, (numeric * overlap) / 3_600_000_000.0));
        }
        s += slot_ms;
    }
    out
}

fn vrm_row(r: &SampleRow) -> bool {
    r.scope.as_deref() == Some("history") && r.source.as_deref() == Some("vrm_import")
}

/// Node `vrmNextSampleStartLookup`: je (Reihe, Auflösung) die sortierten Startzeiten.
fn vrm_next_lookup(rows: &[SampleRow]) -> impl Fn(&SampleRow) -> Option<f64> {
    let key = |r: &SampleRow| {
        vrm_row(r).then(|| format!("{}\u{0}{}", r.series_key.trim(), crate::sql::js_number_string(r.resolution_seconds.unwrap_or(0.0))))
    };
    let mut by: HashMap<String, Vec<i64>> = HashMap::new();
    for r in rows {
        if let Some(k) = key(r) {
            by.entry(k).or_default().push(r.ts_ms);
        }
    }
    for l in by.values_mut() {
        l.sort_unstable();
    }
    move |r: &SampleRow| {
        let l = by.get(&key(r)?)?;
        let i = l.partition_point(|x| *x <= r.ts_ms);
        l.get(i).map(|x| *x as f64)
    }
}

/// Ein Schreibauftrag für `energy_slots_15m`.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotWrite {
    pub slot_start_ms: i64,
    pub series_key: String,
    pub source_kind: &'static str,
    pub quality: String,
    pub value_num: f64,
    pub meta: Option<Value>,
    pub replace: bool,
}

fn normalize_meta(m: Option<&Value>) -> Option<(bool, bool)> {
    let m = m?.as_object()?;
    let est = m.get("estimated") == Some(&Value::Bool(true)) || m.get("provenance").and_then(Value::as_str) == Some("estimated");
    let inc = m.get("incomplete") == Some(&Value::Bool(true));
    (est || inc).then_some((est, inc))
}

fn merge_meta(cur: Option<&Value>, inc: Option<&Value>) -> Option<Value> {
    let (l, r) = (normalize_meta(cur), normalize_meta(inc));
    if l.is_none() && r.is_none() {
        return None;
    }
    let (le, li) = l.unwrap_or((false, false));
    let (re, ri) = r.unwrap_or((false, false));
    Some(json!({"estimated": le || re, "incomplete": li || ri}))
}

/// Node `buildMaterializedEnergySlotWrites` (Reihenfolge wie die Einfüge-Reihenfolge der Map).
pub fn build_materialized_energy_slot_writes(rows: &[SampleRow], is_new: &dyn Fn(usize) -> bool) -> Vec<SlotWrite> {
    struct Acc {
        w: SlotWrite,
        coverage: f64,
        samples: u64,
        max_res: f64,
    }
    let next_vrm = vrm_next_lookup(rows);
    let mut order: Vec<(i64, String, &'static str)> = Vec::new();
    let mut map: HashMap<(i64, String, &'static str), Acc> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let key = row.series_key.trim().to_string();
        if !is_materialized_energy_series(&key) {
            continue;
        }
        let (kind, replace, quality) = if row.scope.as_deref().filter(|s| !s.is_empty()).unwrap_or("live") == "live"
            && row.source.as_deref().filter(|s| !s.is_empty()).unwrap_or("local_poll") == "local_poll"
        {
            ("local_live", false, "raw_derived".to_string())
        } else if vrm_row(row) {
            ("vrm_import", true, row.quality.clone().filter(|q| !q.is_empty()).unwrap_or_else(|| "backfilled".into()))
        } else {
            continue;
        };
        if !replace && !is_new(i) {
            continue;
        }
        let spread = kind == "vrm_import";
        let shares = sample_energy_by_slot(
            row.ts_ms,
            row.value,
            row.resolution_seconds,
            spread,
            MATERIALIZED_SLOT_BUCKET_SECONDS,
            if spread { next_vrm(row) } else { None },
        );
        let credit = if kind == "local_live" {
            local_sample_credit_seconds(row.resolution_seconds, MATERIALIZED_SLOT_BUCKET_SECONDS, row.stale())
        } else {
            0.0
        };
        let res = row.resolution_seconds.filter(|x| x.is_finite()).unwrap_or(0.0);
        for (slot, v) in shares {
            if !v.is_finite() {
                continue;
            }
            let k = (slot, key.clone(), kind);
            if let Some(a) = map.get_mut(&k) {
                a.w.value_num += v;
                a.w.meta = merge_meta(a.w.meta.as_ref(), row.meta.as_ref());
                a.coverage += credit;
                a.samples += 1;
                a.max_res = a.max_res.max(res);
                continue;
            }
            order.push(k.clone());
            map.insert(
                k,
                Acc {
                    w: SlotWrite {
                        slot_start_ms: slot,
                        series_key: key.clone(),
                        source_kind: kind,
                        quality: quality.clone(),
                        value_num: v,
                        meta: merge_meta(None, row.meta.as_ref()),
                        replace,
                    },
                    coverage: credit,
                    samples: 1,
                    max_res: res,
                },
            );
        }
    }
    order
        .into_iter()
        .filter_map(|k| map.remove(&k))
        .map(|mut a| {
            if a.w.source_kind == "local_live" {
                let mut m: Map<String, Value> = a.w.meta.take().and_then(|m| m.as_object().cloned()).unwrap_or_default();
                m.insert("coverageS".into(), js_num(a.coverage));
                m.insert("samples".into(), json!(a.samples));
                m.insert("maxResS".into(), js_num(a.max_res));
                a.w.meta = Some(Value::Object(m));
            }
            a.w
        })
        .collect()
}

const SLOT_META_ACCUMULATE: &str = "CASE
          WHEN (EXCLUDED.meta_json::jsonb ->> 'coverageS') IS NOT NULL THEN (EXCLUDED.meta_json::jsonb || jsonb_build_object(
            'coverageS', COALESCE((energy_slots_15m.meta_json::jsonb ->> 'coverageS')::float8, 0) + (EXCLUDED.meta_json::jsonb ->> 'coverageS')::float8,
            'samples', COALESCE((energy_slots_15m.meta_json::jsonb ->> 'samples')::float8, 0) + COALESCE((EXCLUDED.meta_json::jsonb ->> 'samples')::float8, 0),
            'maxResS', GREATEST(COALESCE((energy_slots_15m.meta_json::jsonb ->> 'maxResS')::float8, 0), COALESCE((EXCLUDED.meta_json::jsonb ->> 'maxResS')::float8, 0))))
          ELSE EXCLUDED.meta_json::jsonb
        END";

/// Energie-Slots schreiben (in der laufenden Transaktion), je Modus eine Abfrage (Node `insertEnergySlots`).
pub async fn insert_energy_slots(c: &dyn Sql, writes: &[SlotWrite]) -> DbResult<()> {
    for replace in [true, false] {
        let list: Vec<&SlotWrite> = writes.iter().filter(|w| w.replace == replace).collect();
        if list.is_empty() {
            continue;
        }
        let value_expr =
            if replace { "EXCLUDED.value_num" } else { "COALESCE(energy_slots_15m.value_num, 0) + COALESCE(EXCLUDED.value_num, 0)" };
        let meta_expr = if replace { "EXCLUDED.meta_json" } else { SLOT_META_ACCUMULATE };
        let where_ = if replace {
            "WHERE NOT EXISTS (
          SELECT 1 FROM energy_slots_15m e
           WHERE e.slot_start_utc = t.st AND e.series_key = t.k AND e.source_kind = t.sk
             AND e.quality IS NOT DISTINCT FROM t.q AND e.value_num IS NOT DISTINCT FROM t.v
             AND e.unit IS NOT DISTINCT FROM t.u AND e.meta_json::jsonb IS NOT DISTINCT FROM t.m::jsonb)"
        } else {
            ""
        };
        let sql_text = format!(
            "
        INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json)
        SELECT st, k, sk, q, v, u, m::jsonb
        FROM unnest($1::timestamptz[], $2::text[], $3::text[], $4::text[], $5::float8[], $6::text[], $7::text[])
          AS t(st, k, sk, q, v, u, m)
        {where_}
        ON CONFLICT (slot_start_utc, series_key, source_kind)
        DO UPDATE SET quality = EXCLUDED.quality, value_num = {value_expr}, unit = EXCLUDED.unit, meta_json = {meta_expr}, updated_at = now()
      "
        );
        let col = |f: &dyn Fn(&SlotWrite) -> Value| Value::Array(list.iter().map(|w| f(w)).collect());
        c.query(
            &sql_text,
            &[
                col(&|w| json!(iso(w.slot_start_ms))),
                col(&|w| json!(w.series_key)),
                col(&|w| json!(w.source_kind)),
                col(&|w| json!(w.quality)),
                col(&|w| js_num(w.value_num)),
                col(&|_| json!("kWh")),
                col(&|w| w.meta.as_ref().map(crate::rows::json_param).unwrap_or(Value::Null)),
            ],
        )
        .await?;
    }
    Ok(())
}

// --- Messwerte ---------------------------------------------------------------------------------------------------------

const SAMPLE_INSERT_CHUNK: usize = 5000;
const UNCHANGED_CHECK_AGE_MS: i64 = 30 * 60_000;

fn sample_columns(chunk: &[&SampleRow]) -> Vec<Value> {
    let col = |f: &dyn Fn(&SampleRow) -> Value| Value::Array(chunk.iter().map(|r| f(r)).collect());
    vec![
        col(&|r| json!(r.series_key)),
        col(&|r| json!(r.scope())),
        col(&|r| json!(r.source())),
        col(&|r| json!(r.quality())),
        col(&|r| json!(iso(r.ts_ms))),
        col(&|r| js_num(r.resolution_or_one())),
        col(&|r| r.value.map(js_num).unwrap_or(Value::Null)),
        col(&|r| r.value_text.clone().map(Value::from).unwrap_or(Value::Null)),
        col(&|r| r.unit.clone().map(Value::from).unwrap_or(Value::Null)),
        col(&|r| r.meta.as_ref().map(crate::rows::json_param).unwrap_or(Value::Null)),
    ]
}

fn sample_key(series: &str, scope: &str, source: &str, quality: &str, ts_iso: &str, res: f64) -> String {
    format!("{series}\u{0}{scope}\u{0}{source}\u{0}{quality}\u{0}{ts_iso}\u{0}{}", crate::sql::js_number_string(res))
}

/// Schreibweg einer Probe-Gruppe (Node `opts.path`): bleibt über Wiederholungen gleich.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritePath {
    Minutes,
    Raw,
}

/// Node `writeSamples(rows, {batchId, pack, path})`.
#[derive(Debug, Clone, Default)]
pub struct WriteOpts {
    pub batch_id: Option<String>,
    pub pack: Option<Vec<SampleRow>>,
    pub path: Option<WritePath>,
}

/// Ergebnis von `writeLiveBatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveBatchResult {
    pub written: bool,
    pub minutes: usize,
    pub pack_rows: usize,
}

/// Der Store (Node `createTelemetryStorePg`).
pub struct Store {
    db: Arc<dyn Pool>,
    codec: Arc<dyn PackCodec>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub raw_retention_days: f64,
    known: Mutex<HashSet<String>>,
    live_ok: AtomicBool,
    live_checked_at: AtomicI64,
    live_cleanup_at: AtomicI64,
    /// Node `noteHistoryWrite(rows)`: Historien-Zwischenspeicher ungültig machen (gehört `dvhub-history`, hier nur der Haken).
    pub on_history_write: Option<Arc<dyn Fn(&[SampleRow]) + Send + Sync>>,
    /// Ohne Paket-Codec (brotli) gehen auch die eigenen Live-Werte den Einzelzeilen-Weg (wie Node mit
    /// `telemetry.liveMinutes = false`).
    pub codec_ready: bool,
}

impl Store {
    pub fn new(
        db: Arc<dyn Pool>,
        codec: Arc<dyn PackCodec>,
        codec_ready: bool,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        raw_retention_days: f64,
    ) -> Self {
        Self {
            db,
            codec,
            now,
            raw_retention_days,
            known: Mutex::new(HashSet::new()),
            live_ok: AtomicBool::new(false),
            live_checked_at: AtomicI64::new(0),
            live_cleanup_at: AtomicI64::new(0),
            on_history_write: None,
            codec_ready,
        }
    }

    pub fn db(&self) -> &dyn Pool {
        self.db.as_ref()
    }

    fn now(&self) -> i64 {
        (self.now)()
    }

    /// Uhr des Stores (Node `new Date()` in den Ablage-Funktionen).
    pub(crate) fn clock_ms(&self) -> i64 {
        self.now()
    }

    /// Minuten-Tabellen da? (Node `isLiveTablesReady`).
    pub fn live_tables_ready(&self) -> bool {
        self.live_ok.load(Ordering::SeqCst)
    }

    /// Node `refreshLiveTables`: beim Start und danach höchstens alle 10 Minuten, solange sie fehlen.
    pub async fn refresh_live_tables(&self, force: bool) -> bool {
        if self.live_ok.load(Ordering::SeqCst) && !force {
            return true;
        }
        let now = self.now();
        if !force && now - self.live_checked_at.load(Ordering::SeqCst) < 600_000 {
            return false;
        }
        self.live_checked_at.store(now, Ordering::SeqCst);
        let ok = matches!(self.db.query(LIVE_TABLES_SQL, &[]).await, Ok(r) if r.scalar("ok") == Some(&Value::Bool(true)));
        self.live_ok.store(ok, Ordering::SeqCst);
        ok
    }

    fn note_history_write(&self, rows: &[SampleRow]) {
        if let Some(f) = &self.on_history_write {
            f(rows);
        }
    }

    fn new_keys<'a>(&self, keys: impl Iterator<Item = &'a str>) -> Vec<String> {
        let known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = HashSet::new();
        keys.filter(|k| !known.contains(*k) && seen.insert(k.to_string())).map(str::to_string).collect()
    }

    fn remember(&self, keys: impl IntoIterator<Item = String>) {
        self.known.lock().unwrap_or_else(|e| e.into_inner()).extend(keys);
    }

    /// Node `withoutUnchanged`: ältere Proben, die genau so schon gespeichert sind, weglassen.
    async fn without_unchanged<'r>(&self, c: &dyn Sql, unique: Vec<&'r SampleRow>) -> DbResult<Vec<&'r SampleRow>> {
        let limit = self.now() - UNCHANGED_CHECK_AGE_MS;
        let old: Vec<&SampleRow> = unique.iter().copied().filter(|r| r.ts_ms < limit).collect();
        if old.is_empty() {
            return Ok(unique);
        }
        let mut same: HashSet<usize> = HashSet::new();
        c.query("SAVEPOINT dvhub_unchanged", &[]).await?;
        let r: DbResult<()> = async {
            for chunk in old.chunks(SAMPLE_INSERT_CHUNK) {
                let min = chunk.iter().map(|r| r.ts_ms).min().unwrap_or_default();
                let max = chunk.iter().map(|r| r.ts_ms).max().unwrap_or_default();
                let mut params = sample_columns(chunk);
                params.push(json!(iso(min)));
                params.push(json!(iso(max)));
                let res = c
                    .query(
                        "
          SELECT t.i
            FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::timestamptz[], $6::int[], $7::float8[], $8::text[], $9::text[], $10::text[])
                 WITH ORDINALITY AS t(k, sc, so, q, ts, r, v, vt, u, m, i)
            JOIN timeseries_samples s
              ON s.series_key = t.k AND s.scope = t.sc AND s.source = t.so AND s.quality = t.q
             AND s.ts_utc = t.ts AND s.resolution_seconds = t.r
           WHERE s.ts_utc >= $11::timestamptz AND s.ts_utc <= $12::timestamptz
             AND s.value_num IS NOT DISTINCT FROM t.v AND s.value_text IS NOT DISTINCT FROM t.vt
             AND s.unit IS NOT DISTINCT FROM t.u AND s.meta_json::jsonb IS NOT DISTINCT FROM t.m::jsonb
        ",
                        &params,
                    )
                    .await?;
                for row in res.rows {
                    if let Some(i) = num(row.get("i"))
                        && let Some(r) = chunk.get(i as usize - 1) {
                            same.insert(*r as *const SampleRow as usize);
                        }
                }
            }
            Ok(())
        }
        .await;
        if r.is_err() {
            c.query("ROLLBACK TO SAVEPOINT dvhub_unchanged", &[]).await?;
            return Ok(unique);
        }
        c.query("RELEASE SAVEPOINT dvhub_unchanged", &[]).await?;
        Ok(if same.is_empty() {
            unique
        } else {
            unique.into_iter().filter(|r| !same.contains(&(*r as *const SampleRow as usize))).collect()
        })
    }

    /// Einzelzeilen schreiben (Node `writeRawSamples`).
    pub async fn write_raw_samples(&self, rows: &[SampleRow]) -> DbResult<()> {
        let c = self.db.connect_sql().await?;
        c.query("BEGIN", &[]).await?;
        let new_keys = self.new_keys(rows.iter().map(|r| r.series_key.as_str()));
        let r: DbResult<()> = async {
            if !new_keys.is_empty() {
                c.query(
                    "
          INSERT INTO series_metadata (series_key, source)
          SELECT k, 'unknown' FROM unnest($1::text[]) AS k
          ON CONFLICT (series_key) DO NOTHING
        ",
                    &[json!(new_keys)],
                )
                .await?;
            }
            self.note_history_write(rows);
            let mut inserted = vec![false; rows.len()];
            let mut first_index: HashMap<String, usize> = HashMap::new();
            let mut last_by_key: Vec<(String, usize)> = Vec::new();
            let mut pos: HashMap<String, usize> = HashMap::new();
            for (i, r) in rows.iter().enumerate() {
                let k = sample_key(&r.series_key, r.scope(), r.source(), r.quality(), &iso(r.ts_ms), r.resolution_or_one());
                first_index.entry(k.clone()).or_insert(i);
                match pos.get(&k) {
                    Some(&p) => last_by_key[p].1 = i,
                    None => {
                        pos.insert(k.clone(), last_by_key.len());
                        last_by_key.push((k, i));
                    }
                }
            }
            let unique: Vec<&SampleRow> = last_by_key.iter().map(|(_, i)| &rows[*i]).collect();
            let unique = self.without_unchanged(c.as_ref(), unique).await?;
            for chunk in unique.chunks(SAMPLE_INSERT_CHUNK) {
                let res = c
                    .query(
                        "
          INSERT INTO timeseries_samples
            (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, value_text, unit, meta_json)
          SELECT k, sc, so, q, ts, r, v, vt, u, m::jsonb
          FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::timestamptz[], $6::int[], $7::float8[], $8::text[], $9::text[], $10::text[])
            AS t(k, sc, so, q, ts, r, v, vt, u, m)
          ON CONFLICT (series_key, scope, source, quality, ts_utc, resolution_seconds)
          DO UPDATE SET value_num = EXCLUDED.value_num, value_text = EXCLUDED.value_text, unit = EXCLUDED.unit, meta_json = EXCLUDED.meta_json
          RETURNING series_key, scope, source, quality, ts_utc, resolution_seconds, (xmax = 0) AS inserted
        ",
                        &sample_columns(chunk),
                    )
                    .await?;
                for r in res.rows {
                    if r.get("inserted") != Some(&Value::Bool(true)) {
                        continue;
                    }
                    let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
                    let ts = ts_ms(r.get("ts_utc")).map(iso).unwrap_or_default();
                    let k = sample_key(&s("series_key"), &s("scope"), &s("source"), &s("quality"), &ts, num(r.get("resolution_seconds")).unwrap_or(0.0));
                    if let Some(&i) = first_index.get(&k) {
                        inserted[i] = true;
                    }
                }
            }
            let dirty: Vec<(i64, f64)> = unique.iter().map(|r| (r.ts_ms, r.resolution_or_one())).collect();
            mark_tier_dirty(c.as_ref(), &dirty, self.now()).await?;
            insert_energy_slots(c.as_ref(), &build_materialized_energy_slot_writes(rows, &|i| inserted[i])).await?;
            c.query("COMMIT", &[]).await?;
            Ok(())
        }
        .await;
        match r {
            Ok(()) => {
                self.note_history_write(rows);
                self.remember(new_keys);
                Ok(())
            }
            Err(e) => {
                let _ = c.query("ROLLBACK", &[]).await;
                Err(e)
            }
        }
    }

    /// Proben speichern (Node `writeSamples`). Mit `batch_id`: eigene 5-s-Werte als Minutenwerte + Paket.
    pub async fn write_samples(&self, rows: &[SampleRow], opts: Option<&mut WriteOpts>) -> DbResult<Option<LiveBatchResult>> {
        let Some(opts) = opts.filter(|o| o.batch_id.is_some()) else {
            self.write_raw_samples(rows).await?;
            return Ok(None);
        };
        if opts.path.is_none() {
            opts.path = Some(if self.codec_ready && self.refresh_live_tables(false).await { WritePath::Minutes } else { WritePath::Raw });
        }
        if opts.path == Some(WritePath::Raw) {
            // Pakete kommen nur auf dem Minuten-Weg vor; auf dem Einzelzeilen-Weg stehen ihre Proben schon in `rows`.
            self.write_raw_samples(rows).await?;
            return Ok(None);
        }
        let (live, other): (Vec<SampleRow>, Vec<SampleRow>) = rows.iter().cloned().partition(live_minutes::is_minute_row);
        if !other.is_empty() {
            self.write_raw_samples(&other).await?;
        }
        let pack = opts.pack.clone().filter(|p| !p.is_empty());
        if !live.is_empty() || pack.is_some() {
            let id = opts.batch_id.clone().unwrap_or_default();
            return self.write_live_batch(&id, &live, pack).await.map(Some);
        }
        Ok(None)
    }

    /// Minutenwerte, Energie und Paket in EINER Transaktion mit der Paket-Kennung (Node `writeLiveBatch`).
    pub async fn write_live_batch(&self, batch_id: &str, rows: &[SampleRow], pack: Option<Vec<SampleRow>>) -> DbResult<LiveBatchResult> {
        let c = self.db.connect_sql().await?;
        c.query("BEGIN", &[]).await?;
        let mut minutes_keys: Vec<String> = Vec::new();
        let r: DbResult<LiveBatchResult> = async {
            let fresh = c
                .query(
                    "INSERT INTO telemetry_live_batches (batch_id) VALUES ($1) ON CONFLICT (batch_id) DO NOTHING RETURNING 1",
                    &[json!(batch_id)],
                )
                .await?;
            if fresh.rows.is_empty() {
                c.query("ROLLBACK", &[]).await?;
                return Ok(LiveBatchResult::default());
            }
            let minutes = live_minutes::aggregate_minutes(rows);
            if !minutes.is_empty() {
                self.write_minute_rows(c.as_ref(), &minutes).await?;
                minutes_keys = minutes.iter().map(|m| m.series_key.clone()).collect();
            }
            insert_energy_slots(c.as_ref(), &build_materialized_energy_slot_writes(rows, &|_| true)).await?;
            let packed = self.write_pack(c.as_ref(), pack).await?;
            c.query("COMMIT", &[]).await?;
            Ok(LiveBatchResult { written: true, minutes: minutes_keys.len(), pack_rows: packed })
        }
        .await;
        match r {
            Ok(v) => {
                self.remember(minutes_keys);
                if v.written {
                    self.note_history_write(rows);
                }
                Ok(v)
            }
            Err(e) => {
                let _ = c.query("ROLLBACK", &[]).await;
                Err(e)
            }
        }
    }

    /// Minutenwerte (Stufe 1 min): Beginn der Live-Reihe, neue Reihenschlüssel, Upsert mit Mittelwert nach Abdeckung, Dirty-Markierung.
    async fn write_minute_rows(&self, c: &dyn Sql, minutes: &[live_minutes::MinuteRow]) -> DbResult<()> {
        let low = minutes.iter().map(|m| m.bucket_ms).min().unwrap_or_default();
        c.query(
            "INSERT INTO telemetry_live_since AS s (id, started_at) VALUES ($1, $2)
   ON CONFLICT (id) DO UPDATE SET started_at = EXCLUDED.started_at WHERE EXCLUDED.started_at < s.started_at",
            &[json!(LIVE_SOURCE), json!(iso(low))],
        )
        .await?;
        let new_keys = self.new_keys(minutes.iter().map(|m| m.series_key.as_str()));
        if !new_keys.is_empty() {
            c.query(
                "INSERT INTO series_metadata (series_key, source)
    SELECT k, 'unknown' FROM unnest($1::text[]) AS k ON CONFLICT (series_key) DO NOTHING",
                &[json!(new_keys)],
            )
            .await?;
        }
        let n = |x: Option<f64>| x.map(js_num).unwrap_or(Value::Null);
        let cols: Vec<Value> = vec![
            json!(minutes.iter().map(|m| m.series_key.clone()).collect::<Vec<_>>()),
            json!(minutes.iter().map(|m| m.scope.clone()).collect::<Vec<_>>()),
            json!(minutes.iter().map(|m| m.source.clone()).collect::<Vec<_>>()),
            json!(minutes.iter().map(|m| iso(m.bucket_ms)).collect::<Vec<_>>()),
            json!(minutes.iter().map(|m| m.n).collect::<Vec<_>>()),
            json!(minutes.iter().map(|m| m.n_num).collect::<Vec<_>>()),
            Value::Array(minutes.iter().map(|m| n(m.value_sum)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.covered_s)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.res_min)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.value_avg)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.value_min)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.value_max)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.value_first)).collect()),
            Value::Array(minutes.iter().map(|m| n(m.value_last)).collect()),
            json!(minutes.iter().map(|m| m.value_text.clone()).collect::<Vec<_>>()),
            json!(minutes.iter().map(|m| m.unit.clone()).collect::<Vec<_>>()),
        ];
        c.query(
            &format!(
                "
  INSERT INTO {TIER_1M_TABLE} AS t (series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min,
                                     value_avg, value_min, value_max, value_first, value_last, value_text, unit)
  SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::timestamptz[], $5::int[], $6::int[], $7::float8[],
                       $8::float8[], $9::int[], $10::float8[], $11::float8[], $12::float8[], $13::float8[], $14::float8[],
                       $15::text[], $16::text[])
  ON CONFLICT (series_key, scope, source, bucket_ts) DO UPDATE SET
    n = t.n + EXCLUDED.n,
    n_num = t.n_num + EXCLUDED.n_num,
    value_sum = CASE WHEN t.value_sum IS NULL THEN EXCLUDED.value_sum WHEN EXCLUDED.value_sum IS NULL THEN t.value_sum
                     ELSE t.value_sum + EXCLUDED.value_sum END,
    covered_s = CASE WHEN t.covered_s IS NULL THEN EXCLUDED.covered_s WHEN EXCLUDED.covered_s IS NULL THEN t.covered_s
                     ELSE t.covered_s + EXCLUDED.covered_s END,
    res_min = LEAST(t.res_min, EXCLUDED.res_min),
    value_avg = CASE WHEN COALESCE(t.covered_s, 0) + COALESCE(EXCLUDED.covered_s, 0) > 0 THEN
                  (COALESCE(t.value_avg * t.covered_s, 0) + COALESCE(EXCLUDED.value_avg * EXCLUDED.covered_s, 0))
                  / (COALESCE(t.covered_s, 0) + COALESCE(EXCLUDED.covered_s, 0)) END,
    value_min = LEAST(t.value_min, EXCLUDED.value_min),
    value_max = GREATEST(t.value_max, EXCLUDED.value_max),
    value_first = COALESCE(t.value_first, EXCLUDED.value_first),
    value_last = COALESCE(EXCLUDED.value_last, t.value_last),
    value_text = COALESCE(EXCLUDED.value_text, t.value_text),
    unit = COALESCE(EXCLUDED.unit, t.unit)
"
            ),
            &cols,
        )
        .await?;
        let dirty: Vec<(i64, f64)> = minutes.iter().map(|m| (m.bucket_ms, 1.0)).collect();
        mark_tier_dirty(c, &dirty, self.now()).await?;
        Ok(())
    }

    /// 15-Minuten-Paket der Rohwerte: schon als Einzelwerte vorhandene Zeilen auslassen, packen, ablegen, stündlich alte Pakete und Kennungen löschen.
    async fn write_pack(&self, c: &dyn Sql, pack: Option<Vec<SampleRow>>) -> DbResult<usize> {
        let mut packed = 0;
        let mut pack = pack.filter(|p| !p.is_empty());
        if let Some(p) = pack.as_mut() {
            let t0 = p.iter().map(|r| r.ts_ms).min().unwrap_or_default();
            let t1 = p.iter().map(|r| r.ts_ms).max().unwrap_or_default();
            let dup = c
                .query(
                    "SELECT series_key, ts_utc FROM timeseries_samples
  WHERE scope = 'live' AND source = 'local_poll' AND ts_utc >= $1 AND ts_utc <= $2
    AND resolution_seconds < 900",
                    &[json!(iso(t0)), json!(iso(t1))],
                )
                .await?;
            if !dup.rows.is_empty() {
                let seen: HashSet<(String, i64)> =
                    dup.rows.iter().filter_map(|r| Some((r.get("series_key")?.as_str()?.to_string(), ts_ms(r.get("ts_utc"))?))).collect();
                p.retain(|r| !seen.contains(&(r.series_key.clone(), r.ts_ms)));
            }
        }
        if let Some(p) = pack.filter(|p| !p.is_empty()) {
            let first = p.iter().map(|r| r.ts_ms).min().unwrap_or_default();
            let last = p.iter().map(|r| r.ts_ms).max().unwrap_or_default();
            let data = live_minutes::pack_rows(&p, self.codec.as_ref()).map_err(DbError::msg)?;
            c.query(
                "INSERT INTO telemetry_raw_packs (bucket_start, first_ts, last_ts, rows, format, data)
  VALUES (date_bin(interval '15 minutes', $1::timestamptz, TIMESTAMPTZ '2000-01-01 00:00:00+00'), $1, $2, $3, $4, $5)",
                &[json!(iso(first)), json!(iso(last)), json!(p.len()), json!(PACK_FORMAT), bytea_param(&data)],
            )
            .await?;
            packed = p.len();
            let now = self.now();
            if now - self.live_cleanup_at.load(Ordering::SeqCst) > 3_600_000 {
                self.live_cleanup_at.store(now, Ordering::SeqCst);
                c.query(
                    &format!(
                        "DELETE FROM telemetry_raw_packs WHERE bucket_start < now() - interval '{} days'",
                        live_minutes::PACK_KEEP_DAYS
                    ),
                    &[],
                )
                .await?;
                c.query(
                    &format!(
                        "DELETE FROM telemetry_live_batches WHERE written_at < now() - interval '{} days'",
                        live_minutes::BATCH_KEEP_DAYS
                    ),
                    &[],
                )
                .await?;
            }
        }
        Ok(packed)
    }

    // --- Ereignisse und Protokolle -----------------------------------------------------------------------------------

    /// Mehrere Steuerereignisse in einer Abfrage (Node `writeControlEvents`).
    pub async fn write_control_events(&self, events: &[ControlEventRow]) -> DbResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        let col = |f: &dyn Fn(&ControlEventRow) -> Value| Value::Array(events.iter().map(f).collect());
        self.db
            .query(
                "
      INSERT INTO control_events (event_type, target, value_num, value_text, reason, source, ts_utc, meta_json, actor_ip, actor_ua, actor_session)
      SELECT et, ta, v, vt, re, so, ts, m::jsonb, ip, ua, se
        FROM unnest($1::text[], $2::text[], $3::float8[], $4::text[], $5::text[], $6::text[], $7::timestamptz[], $8::text[], $9::text[], $10::text[], $11::text[])
          AS t(et, ta, v, vt, re, so, ts, m, ip, ua, se)
    ",
                &[
                    col(&|e| json!(e.event_type)),
                    col(&|e| json!(e.target)),
                    col(&|e| e.value_num.map(js_num).unwrap_or(Value::Null)),
                    col(&|e| json!(e.value_text)),
                    col(&|e| json!(e.reason)),
                    col(&|e| json!(e.source.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "runtime".into()))),
                    col(&|e| json!(iso(e.ts_ms))),
                    col(&|e| e.meta.as_ref().map(crate::rows::json_param).unwrap_or(Value::Null)),
                    col(&|e| json!(e.actor_ip)),
                    col(&|e| json!(e.actor_ua)),
                    col(&|e| json!(e.actor_session)),
                ],
            )
            .await
            .map(|_| ())
    }

    /// Ein Steuerereignis (Node `writeControlEvent`).
    pub async fn write_control_event(&self, e: &ControlEventRow) -> DbResult<()> {
        self.db
            .query(
                "
      INSERT INTO control_events (event_type, target, value_num, value_text, reason, source, ts_utc, meta_json, actor_ip, actor_ua, actor_session)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
    ",
                &[
                    json!(e.event_type),
                    json!(e.target),
                    e.value_num.map(js_num).unwrap_or(Value::Null),
                    json!(e.value_text),
                    json!(e.reason),
                    json!(e.source.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "runtime".into())),
                    json!(iso(e.ts_ms)),
                    e.meta.as_ref().map(crate::rows::json_param).unwrap_or(Value::Null),
                    json!(e.actor_ip),
                    json!(e.actor_ua),
                    json!(e.actor_session),
                ],
            )
            .await
            .map(|_| ())
    }

    /// Prüfprotokoll (Node `writeAuditEntry`). `ts_ms`: Zeitpunkt der Meldung, `None` = jetzt.
    pub async fn write_audit_entry_at(
        &self,
        ts_ms: Option<i64>,
        event_type: &str,
        payload: &Value,
        actor: [Option<&str>; 3],
        severity: Option<&str>,
    ) -> AuditWrite {
        let p = if payload.is_null() { json!({}) } else { payload.clone() };
        let r = self
            .db
            .query(
                "INSERT INTO audit_log (ts_utc, event_type, payload, actor_ip, actor_ua, actor_session, severity)
         VALUES (COALESCE(to_timestamp($7::float8 / 1000), NOW()), $1, $2::jsonb, $3, $4, $5, COALESCE($6, 'info'))",
                &[
                    json!(event_type),
                    crate::rows::json_param(&p),
                    json!(actor[0]),
                    json!(actor[1]),
                    json!(actor[2]),
                    json!(severity),
                    json!(ts_ms),
                ],
            )
            .await;
        match r {
            Ok(_) => AuditWrite::Saved,
            Err(e) if e.code.as_deref() == Some(crate::db_client::NO_CONNECTION) => AuditWrite::NoConnection,
            Err(e) => {
                tracing::error!("[audit] writeAuditEntry failed {}", e.message);
                AuditWrite::Failed
            }
        }
    }

    /// Manuelle Schreibbefehle nach `exec.manual_overrides` (Node `writeManualOverride`), still ohne Schema.
    #[allow(clippy::too_many_arguments)]
    pub async fn write_manual_override(
        &self,
        target: &str,
        value_num: Option<f64>,
        ts_ms_: Option<i64>,
        actor: [Option<&str>; 3],
        reason: Option<&str>,
        created_by: Option<&str>,
    ) {
        let r: DbResult<()> = async {
            let probe = self
                .db
                .query(
                    "SELECT 1 FROM information_schema.tables
         WHERE table_schema = 'exec' AND table_name = 'manual_overrides' LIMIT 1",
                    &[],
                )
                .await?;
            if probe.rows.is_empty() {
                return Ok(());
            }
            self.db
                .query(
                    "INSERT INTO exec.manual_overrides
           (target_key, value_num, created_at, actor_ip, actor_ua, actor_session, reason, created_by)
         VALUES ($1, $2, COALESCE($3, NOW()), $4, $5, $6, $7, $8)",
                    &[
                        json!(target),
                        value_num.map(js_num).unwrap_or(Value::Null),
                        ts_ms_.map(|t| json!(iso(t))).unwrap_or(Value::Null),
                        json!(actor[0].filter(|s| !s.is_empty())),
                        json!(actor[1].filter(|s| !s.is_empty())),
                        json!(actor[2].filter(|s| !s.is_empty())),
                        json!(reason.filter(|s| !s.is_empty())),
                        json!(created_by.filter(|s| !s.is_empty()).unwrap_or("api_manual_write")),
                    ],
                )
                .await?;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            tracing::error!("[audit] writeManualOverride failed {}", e.message);
        }
    }

    /// Node `writeScheduleSnapshot`.
    pub async fn write_schedule_snapshot(
        &self,
        ts: i64,
        rules: &Value,
        default_grid_setpoint_w: Option<f64>,
        default_charge_current_a: Option<f64>,
        source: Option<&str>,
    ) -> DbResult<()> {
        let rules = if rules.is_null() { json!([]) } else { rules.clone() };
        self.db
            .query(
                "
      INSERT INTO schedule_snapshots (ts_utc, rules_json, default_grid_setpoint_w, default_charge_current_a, source)
      VALUES ($1, $2, $3, $4, $5)
    ",
                &[
                    json!(iso(ts)),
                    crate::rows::json_param(&rules),
                    default_grid_setpoint_w.map(js_num).unwrap_or(Value::Null),
                    default_charge_current_a.map(js_num).unwrap_or(Value::Null),
                    json!(source.filter(|s| !s.is_empty()).unwrap_or("runtime")),
                ],
            )
            .await
            .map(|_| ())
    }

    /// Node `writeOptimizerRun` (Lauf + Reihen in einer Transaktion). `run` in Node-Form.
    pub async fn write_optimizer_run(&self, run: &Value) -> DbResult<i64> {
        let now = iso(self.now());
        let t = |k: &str| ts_ms(run.get(k)).map(iso).unwrap_or_else(|| now.clone());
        let js = |k: &str| match run.get(k) {
            None | Some(Value::Null) => Value::Null,
            Some(v) => crate::rows::json_param(v),
        };
        let s = |k: &str, d: &str| json!(run.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or(d));
        let c = self.db.connect_sql().await?;
        c.query("BEGIN", &[]).await?;
        let r: DbResult<i64> = async {
            let res = c
                .query(
                    "
        INSERT INTO optimizer_runs (optimizer, run_started_at, run_finished_at, status, input_json, result_json, source, external_run_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING id
      ",
                    &[
                        run.get("optimizer").cloned().unwrap_or(Value::Null),
                        json!(t("runStartedAt")),
                        json!(t("runFinishedAt")),
                        s("status", "applied"),
                        js("inputJson"),
                        js("resultJson"),
                        s("source", "runtime"),
                        run.get("externalRunId").cloned().unwrap_or(Value::Null),
                    ],
                )
                .await?;
            let id = num(res.scalar("id")).unwrap_or(0.0) as i64;
            for row in run.get("series").and_then(Value::as_array).into_iter().flatten() {
                let res_s = row.get("resolutionSeconds").and_then(Value::as_f64).filter(|x| *x != 0.0).unwrap_or(3600.0);
                c.query(
                    "
          INSERT INTO optimizer_run_series (optimizer_run_id, series_key, scope, ts_utc, resolution_seconds, value_num, unit)
          VALUES ($1, $2, $3, $4, $5, $6, $7)
        ",
                    &[
                        json!(id),
                        row.get("seriesKey").cloned().unwrap_or(Value::Null),
                        json!(row.get("scope").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or("output")),
                        json!(ts_ms(row.get("ts")).map(iso).unwrap_or_default()),
                        js_num(res_s),
                        row.get("value").and_then(Value::as_f64).map(js_num).unwrap_or(Value::Null),
                        row.get("unit").cloned().unwrap_or(Value::Null),
                    ],
                )
                .await?;
            }
            c.query("COMMIT", &[]).await?;
            Ok(id)
        }
        .await;
        if r.is_err() {
            let _ = c.query("ROLLBACK", &[]).await;
        }
        r
    }

    /// Node `writeImportJob`.
    pub async fn write_import_job(&self, job: &Value) -> DbResult<i64> {
        let now = iso(self.now());
        let t = |k: &str| ts_ms(job.get(k)).map(iso).unwrap_or_else(|| now.clone());
        let res = self
            .db
            .query(
                "
      INSERT INTO import_jobs (job_type, started_at, finished_at, status, requested_from, requested_to, imported_rows, source_account, meta_json)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
      RETURNING id
    ",
                &[
                    job.get("jobType").cloned().unwrap_or(Value::Null),
                    json!(t("startedAt")),
                    json!(t("finishedAt")),
                    json!(job.get("status").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or("completed")),
                    job.get("requestedFrom").cloned().unwrap_or(Value::Null),
                    job.get("requestedTo").cloned().unwrap_or(Value::Null),
                    js_num(job.get("importedRows").and_then(Value::as_f64).unwrap_or(0.0)),
                    job.get("sourceAccount").cloned().unwrap_or(Value::Null),
                    job.get("meta").filter(|m| !m.is_null()).map(crate::rows::json_param).unwrap_or(Value::Null),
                ],
            )
            .await?;
        Ok(num(res.scalar("id")).unwrap_or(0.0) as i64)
    }

    async fn estimate_row_count(&self, table: &str) -> f64 {
        let r = match self.db.query("SELECT approximate_row_count($1::regclass) AS n", &[json!(table)]).await {
            Ok(r) => r,
            Err(_) => match self.db.query("SELECT reltuples AS n FROM pg_class WHERE oid = $1::regclass", &[json!(table)]).await {
                Ok(r) => r,
                Err(_) => return 0.0,
            },
        };
        num(r.scalar("n")).unwrap_or(0.0).max(0.0)
    }

    /// Früheste/späteste direkt geschriebene Minute [ms].
    async fn live_minute_bound(&self, f: &str) -> DbResult<Option<i64>> {
        let db: &dyn Sql = self.db.as_ref();
        let found = dvhub_sql::live_packs::live_minute_bound(db, f, None, self.live_tables_ready()).await?;
        Ok(ts_ms(found.map(Value::String).as_ref()))
    }

    /// Node `getStatus`.
    pub async fn get_status(&self) -> DbResult<Value> {
        let last_sample = self.db.query("SELECT MAX(ts_utc) AS value FROM timeseries_samples", &[]).await?;
        let last_sample = ts_ms(last_sample.scalar("value")).max(self.live_minute_bound("MAX").await?);
        let last_event = self.db.query("SELECT MAX(ts_utc) AS value FROM control_events", &[]).await?;
        let samples = self.estimate_row_count("timeseries_samples").await;
        let events = self.estimate_row_count("control_events").await;
        let last = ts_ms(last_event.scalar("value")).or(last_sample);
        Ok(json!({
            "dbPath": "postgresql",
            "rawRetentionDays": js_num(self.raw_retention_days),
            "rollupIntervals": [],
            "lastWriteAt": last.map(iso),
            "sampleRows": js_num(samples),
            "eventRows": js_num(events),
        }))
    }

    /// Node `getTelemetryBounds`.
    pub async fn get_telemetry_bounds(&self) -> DbResult<Value> {
        let _slot = self.db.heavy_slot().await;
        let r = self
            .db
            .query("SELECT MIN(ts_utc) AS earliest, MAX(ts_utc) AS latest FROM timeseries_samples WHERE series_key NOT LIKE 'price_%'", &[])
            .await?;
        let earliest = [ts_ms(r.scalar("earliest")), self.live_minute_bound("MIN").await?].into_iter().flatten().min();
        let latest = ts_ms(r.scalar("latest")).max(self.live_minute_bound("MAX").await?);
        Ok(json!({ "earliest": earliest.map(iso), "latest": latest.map(iso) }))
    }

    /// Node `listControlEvents` (höchstens 2000).
    pub async fn list_control_events(&self, limit: Option<f64>, event_type: Option<&str>) -> DbResult<Vec<Value>> {
        let mut q = "SELECT event_type, target, value_num, value_text, reason, source, ts_utc, meta_json FROM control_events".to_string();
        let mut params = Vec::new();
        if let Some(t) = event_type.filter(|t| !t.is_empty()) {
            params.push(json!(t));
            q.push_str(&format!(" WHERE event_type = ${}", params.len()));
        }
        let l = limit.filter(|x| *x != 0.0 && x.is_finite()).unwrap_or(200.0).clamp(1.0, 2000.0);
        params.push(js_num(l));
        q.push_str(&format!(" ORDER BY ts_utc DESC LIMIT ${}", params.len()));
        let r = self.db.query(&q, &params).await?;
        Ok(r.rows
            .into_iter()
            .map(|r| {
                let meta = match r.get("meta_json") {
                    Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
                    Some(v) if !v.is_null() => v.clone(),
                    _ => Value::Null,
                };
                json!({
                    "event": r.get("event_type"), "target": r.get("target"), "value": r.get("value_num"), "valueText": r.get("value_text"),
                    "reason": r.get("reason"), "source": r.get("source"), "ts": r.get("ts_utc"), "meta": meta,
                })
            })
            .collect())
    }
}

/// Ein Steuerereignis in Node-Form (`telemetryStore.writeControlEvent(event)`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ControlEventRow {
    pub event_type: String,
    pub target: Option<String>,
    pub value_num: Option<f64>,
    pub value_text: Option<String>,
    pub reason: Option<String>,
    pub source: Option<String>,
    pub ts_ms: i64,
    pub meta: Option<Value>,
    pub actor_ip: Option<String>,
    pub actor_ua: Option<String>,
    pub actor_session: Option<String>,
}

impl From<dvhub_core::ports::ControlEvent> for ControlEventRow {
    /// Port-Form → Node-Form: `actor` → Spalten `actor_ip`/`actor_ua`/`actor_session` (Migration 016), wie Node
    /// `event.actor_ip ?? null` ohne Umformung; ohne Absender (Takt/Wächter) alle drei NULL.
    fn from(e: dvhub_core::ports::ControlEvent) -> Self {
        let a = e.actor.unwrap_or_default();
        Self {
            event_type: e.event_type,
            target: e.target,
            value_num: e.value_num,
            value_text: e.value_text,
            reason: e.reason,
            source: e.source,
            ts_ms: e.ts_ms,
            meta: Some(e.meta).filter(|m| !m.is_null()),
            actor_ip: a.ip,
            actor_ua: a.ua,
            actor_session: a.session,
        }
    }
}

/// Ergebnis von [`Store::write_audit_entry_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditWrite {
    Saved,
    /// Die Datenbank hat abgelehnt (gemeldet).
    Failed,
    /// Keine Verbindung bekommen, die Anweisung lief nicht: später erneut versuchen.
    NoConnection,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// JSON-Spalten, die Node wieder liest (`meta_json`, `payload`, `rules_json`, `input_json` …), mit Zahlen wie
    /// `JSON.stringify` (V8 `123456789012345680000`, serde `1.2345678901234568e20`).
    #[tokio::test]
    async fn json_spalten_zahlen_wie_v8() {
        use crate::testutil::RecSql;
        const V8: &str = "123456789012345680000";
        let big = json!({ "h": 123_456_789_012_345_680_000.0_f64, "n": 101 });
        let check = |what: &str, log: Vec<(String, Vec<Value>)>| {
            let text = dvhub_core::http::json_text(&Value::Array(log.into_iter().map(|(_, p)| Value::Array(p)).collect()));
            assert!(text.contains(V8), "{what}: {text}");
            assert!(!text.contains("e+20") && !text.contains("e20"), "{what}: {text}");
        };
        let rec = Arc::new(RecSql::default());
        let store = Store::new(rec.clone(), Arc::new(crate::live_minutes::NoPackCodec), false, Arc::new(|| 1_796_724_000_000), 45.0);

        let mut row = SampleRow::live("pv_total_w", 1_796_724_000_000, 5.0, Some(1.0), "W");
        row.meta = Some(big.clone());
        check("sample_columns", vec![(String::new(), sample_columns(&[&row]))]);

        let w = SlotWrite {
            slot_start_ms: 1_796_724_000_000,
            series_key: "pv_total_w".into(),
            source_kind: "local_live",
            quality: "raw".into(),
            value_num: 1.0,
            meta: Some(big.clone()),
            replace: true,
        };
        insert_energy_slots(rec.as_ref(), &[w]).await.unwrap();
        check("insert_energy_slots", rec.take());

        let ev = ControlEventRow { event_type: "x".into(), ts_ms: 1_796_724_000_000, meta: Some(big.clone()), ..Default::default() };
        let _ = store.write_control_event(&ev).await;
        check("write_control_event", rec.take());
        let _ = store.write_control_events(&[ev]).await;
        check("write_control_events", rec.take());

        let _ = store.write_audit_entry_at(None, "x", &big, [None, None, None], None).await;
        check("write_audit_entry_at", rec.take());
        let _ = store.write_schedule_snapshot(1_796_724_000_000, &json!([big.clone()]), None, None, None).await;
        check("write_schedule_snapshot", rec.take());
        let _ = store.write_optimizer_run(&json!({ "inputJson": big.clone() })).await;
        check("write_optimizer_run", rec.take());
        let _ = store.write_import_job(&json!({ "jobType": "x", "meta": big.clone() })).await;
        check("write_import_job", rec.take());
    }

    /// Wortgleich zu Node 84694cce: Hash je Datei wie in `sql/MIGRATIONS.sha256` (aus `git show 84694cce:…`).
    #[test]
    fn migrationen_wortgleich() {
        let list = include_str!("../sql/MIGRATIONS.sha256");
        let want: HashMap<&str, &str> = list.lines().filter_map(|l| l.split_once("  ")).map(|(h, f)| (f.trim(), h.trim())).collect();
        assert_eq!(want.len(), MIGRATIONS.len() + 1, "26 Migrationen + ensure-pg-schema.sql");
        for (f, text) in MIGRATIONS {
            let h: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(Some(&h.as_str()), want.get(f), "{f}");
        }
        let h: String = Sha256::digest(ENSURE_PG_SCHEMA_SQL.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(Some(&h.as_str()), want.get("ensure-pg-schema.sql"));
    }

    #[test]
    fn absender_in_drei_spalten() {
        let mut e = dvhub_core::ports::ControlEvent {
            ts_ms: 1,
            event_type: "control_write".into(),
            target: None,
            value_num: None,
            value_text: None,
            reason: None,
            source: None,
            actor: Some(dvhub_core::Actor { ip: Some("127.0.0.1".into()), ua: Some("curl".into()), session: Some("s1".into()) }),
            meta: Value::Null,
        };
        let r = ControlEventRow::from(e.clone());
        assert_eq!(
            (r.actor_ip.as_deref(), r.actor_ua.as_deref(), r.actor_session.as_deref()),
            (Some("127.0.0.1"), Some("curl"), Some("s1"))
        );
        e.actor = None;
        let r = ControlEventRow::from(e);
        assert_eq!((r.actor_ip, r.actor_ua, r.actor_session), (None, None, None));
    }

    #[test]
    fn energie_je_slot_wie_node() {
        // Live: höchstens ein Slot, im Slot des Zeitstempels.
        assert_eq!(sample_energy_by_slot(1_796_194_810_000, Some(3600.0), Some(5.0), false, 900.0, None), vec![(1_796_194_800_000, 0.005)]);
        assert_eq!(
            sample_energy_by_slot(1_796_194_810_000, Some(3600.0), Some(3600.0), false, 900.0, None),
            vec![(1_796_194_800_000, 0.9)]
        );
        // VRM: anteilig über 4 Slots.
        let v = sample_energy_by_slot(1_796_194_800_000, Some(4000.0), Some(3600.0), true, 900.0, None);
        assert_eq!(v.len(), 4);
        assert!(v.iter().all(|(_, e)| (*e - 1.0).abs() < 1e-12));
        assert_eq!(sample_energy_by_slot(0, Some(1.0), Some(0.0), false, 900.0, None), vec![]);
        assert_eq!(sample_energy_by_slot(0, None, Some(5.0), false, 900.0, None), vec![(0, 0.0)], "Leistung null zählt 0 kWh");
        assert!(is_materialized_energy_series("pv_mppt_12_w"));
        assert!(!is_materialized_energy_series("pv_mppt_0_w"));
        assert!(!is_materialized_energy_series("pv_mppt_1_v"));
        assert!(!is_materialized_energy_series("battery_soc_pct"));
    }

    #[test]
    fn slots_zusammengefasst_mit_abdeckung() {
        let mut a = SampleRow::live("grid_import_w", 1_796_194_805_000, 5.0, Some(3600.0), "W");
        let b = SampleRow::live("grid_import_w", 1_796_194_810_000, 5.0, Some(7200.0), "W");
        let w = build_materialized_energy_slot_writes(&[a.clone(), b.clone()], &|_| true);
        assert_eq!(w.len(), 1);
        assert!((w[0].value_num - 0.015).abs() < 1e-12);
        assert_eq!(w[0].meta, Some(json!({"coverageS": 10, "samples": 2, "maxResS": 5})));
        // Nicht neu eingefügt → keine Energie (Wiederholung).
        assert!(build_materialized_energy_slot_writes(std::slice::from_ref(&b), &|_| false).is_empty());
        // Abdeckung je Probe höchstens 90 s (Lückengrenze), auch bei 120-s-Auflösung.
        let w = build_materialized_energy_slot_writes(
            &[SampleRow::live("grid_import_w", 1_796_194_805_000, 120.0, Some(3600.0), "W")],
            &|_| true,
        );
        assert_eq!(w[0].meta, Some(json!({"coverageS": 90, "samples": 1, "maxResS": 120})));
        // veraltet: Energie zählt, Abdeckung nicht.
        a.meta = Some(json!({"stale": true}));
        let w = build_materialized_energy_slot_writes(&[a], &|_| true);
        assert_eq!(w[0].meta, Some(json!({"coverageS": 0, "samples": 1, "maxResS": 5})));
    }
}
