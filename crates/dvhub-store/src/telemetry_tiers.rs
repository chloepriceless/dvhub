//! Datenstufen 5 s → 1 min → 15 min für alle Reihen (Node `services/telemetry-tiers.js` @84694cce).
//!
//! `timeseries_samples` (Feinwerte < 900 s) → `timeseries_samples_1m` → `timeseries_samples_15m` (für immer), in
//! derselben Transaktion; Zeiger `telemetry_tier_state.done_until`, Nachzügler in `telemetry_tier_dirty`. SQL wortgleich.
//! Dieses Modul löscht nie Rohwerte.

use crate::sql::{DbError, DbResult, Pool, Row, Sql, in_transaction, iso, num, ts_ms};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Mutex;

pub const TIER_1M_TABLE: &str = "timeseries_samples_1m";
pub const TIER_15M_TABLE: &str = "timeseries_samples_15m";
pub const TIER_STATE_ID: &str = "tiers";
pub const TIER_SOURCE_MAX_RES_S: f64 = 900.0;
pub const TIER_LAG_MS: i64 = 30 * 60_000;
pub const TIER_DIRTY_MARK_AGE_MS: i64 = 15 * 60_000;
pub const TIER_PORTION_MS: i64 = 60 * 60_000;
pub const TIER_RUN_BUDGET_MS: i64 = 60_000;
pub const TIER_INTERVAL_MS: u64 = 5 * 60_000;
pub const TIER_FIRST_RUN_DELAY_MS: u64 = 2 * 60_000;
const STORAGE_RETRY_MS: i64 = 60 * 60_000;
const DIRTY_BATCH: u32 = 16;
const STATEMENT_TIMEOUT: &str = "120s";
const QUARTER_MS: i64 = 900_000;
const ORIGIN: &str = "TIMESTAMPTZ '2000-01-01 00:00:00+00'";
pub const TIER_COMPRESS_CHUNKS_PER_RUN: u32 = 32;
pub const TIER_COMPRESS_BUDGET_MS: i64 = 60_000;
const COMPRESS_STATEMENT_TIMEOUT: &str = "120s";
const COMPRESS_LOCK_TIMEOUT: &str = "10s";
const LARGE_PLAIN_TIER_ROWS: u64 = 2_000_000;

/// Eine Stufe (Node `TIER_TABLES`).
#[derive(Debug, Clone, Copy)]
pub struct TierTable {
    pub name: &'static str,
    pub table: &'static str,
    pub seconds: i64,
    pub chunk: &'static str,
    pub compress_after: &'static str,
    pub compress_after_ms: i64,
}

pub const TIER_TABLES: [TierTable; 2] = [
    TierTable {
        name: "1m",
        table: TIER_1M_TABLE,
        seconds: 60,
        chunk: "1 day",
        compress_after: "2 days",
        compress_after_ms: 2 * 86_400_000,
    },
    TierTable {
        name: "15m",
        table: TIER_15M_TABLE,
        seconds: 900,
        chunk: "7 days",
        compress_after: "7 days",
        compress_after_ms: 7 * 86_400_000,
    },
];

pub fn floor_quarter_ms(ms: i64) -> i64 {
    ms.div_euclid(QUARTER_MS) * QUARTER_MS
}

const LAST_UNITS: [&str; 3] = ["wh", "kwh", "mwh"];
const LAST_KEY_SUFFIXES: [&str; 12] =
    ["_wh", "_kwh", "_mwh", "_count", "_counter", "_mode", "_state", "_status", "_since", "_id", "_added", "plugged_in"];

/// Liegt in `dvhub_sql::live_sql`.
pub use dvhub_sql::live_sql::tier_last_value_sql;

/// `last` für Zählerstände/Energie-Summen und Zustände, sonst `avg` (Node `tierValueKind`).
pub fn tier_value_kind(series_key: &str, unit: Option<&str>) -> &'static str {
    if LAST_UNITS.contains(&unit.unwrap_or_default().trim().to_lowercase().as_str()) {
        return "last";
    }
    let k = series_key.to_lowercase();
    if LAST_KEY_SUFFIXES.iter().any(|s| k.ends_with(s)) { "last" } else { "avg" }
}

fn js_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Der eine Wert eines Stufen-Eimers (Node `tierRowValue`).
pub fn tier_row_value(row: &Value, series_key: Option<&str>) -> Option<f64> {
    let key = series_key.map(str::to_string).unwrap_or_else(|| js_text(row.get("series_key")));
    let unit = row.get("unit").filter(|u| !u.is_null()).map(|u| js_text(Some(u)));
    let kind = tier_value_kind(&key, unit.as_deref());
    let pick = |k: &str| row.get(k).filter(|v| !v.is_null()).and_then(|v| num(Some(v)));
    let (a, b) = if kind == "last" { (pick("value_last"), pick("value_avg")) } else { (pick("value_avg"), pick("value_last")) };
    a.or(b)
}

const TIER_COLUMNS: &str = "series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min, value_avg, value_min, value_max, value_first, value_last, value_text, unit";
const TIER_KEY_COLUMNS: [&str; 4] = ["series_key", "scope", "source", "bucket_ts"];
const LIVE_SCOPE_SQL: &str = "'live'";
const LIVE_SOURCE_SQL: &str = "'local_poll'";

fn iso_literal(ms: i64) -> String {
    format!("TIMESTAMPTZ '{}'", iso(ms))
}

fn a_columns() -> String {
    TIER_COLUMNS.split(", ").map(|c| format!("a.{c}")).collect::<Vec<_>>().join(", ")
}

fn tier_upsert_tail(table: &str) -> String {
    let values: Vec<String> =
        TIER_COLUMNS.split(", ").filter(|c| !TIER_KEY_COLUMNS.contains(c)).map(|c| format!("x.{c} IS NOT DISTINCT FROM a.{c}")).collect();
    format!(
        "
     WHERE NOT EXISTS (
       SELECT 1 FROM {table} x
        WHERE x.series_key = a.series_key AND x.scope = a.scope AND x.source = a.source AND x.bucket_ts = a.bucket_ts
          AND x.bucket_ts >= $1::timestamptz AND x.bucket_ts < $2::timestamptz
          AND (x.n > a.n OR ({})))
    ON CONFLICT (series_key, scope, source, bucket_ts) DO UPDATE SET
      n = EXCLUDED.n, n_num = EXCLUDED.n_num, value_sum = EXCLUDED.value_sum, covered_s = EXCLUDED.covered_s, res_min = EXCLUDED.res_min,
      value_avg = EXCLUDED.value_avg, value_min = EXCLUDED.value_min, value_max = EXCLUDED.value_max,
      value_first = EXCLUDED.value_first, value_last = EXCLUDED.value_last,
      value_text = EXCLUDED.value_text, unit = EXCLUDED.unit
    WHERE EXCLUDED.n >= t.n",
        values.join(" AND ")
    )
}

/// INSERT … SELECT für eine Stufe über [$1, $2) (Node `tierAggregateSql`).
pub fn tier_aggregate_sql(table: &str, seconds: i64, scope_filter: bool, live_since_ms: Option<i64>) -> String {
    let res = "GREATEST(resolution_seconds, 1)";
    let cut = live_since_ms.filter(|_| seconds >= 900).map(floor_quarter_ms);
    let live_cut = cut
        .map(|c| format!("\n       AND (scope <> {LIVE_SCOPE_SQL} OR source <> {LIVE_SOURCE_SQL} OR ts_utc < {})", iso_literal(c)))
        .unwrap_or_default();
    let scope = if scope_filter { "\n       AND scope = ANY($3::text[])" } else { "" };
    format!(
        "
    INSERT INTO {table} AS t ({TIER_COLUMNS})
    SELECT {}
      FROM (
    SELECT series_key, scope, source,
           date_bin(interval '{seconds} seconds', ts_utc, {ORIGIN}) AS bucket_ts,
           count(*)::int AS n,
           count(value_num)::int AS n_num,
           sum(value_num) AS value_sum,
           sum({res}) FILTER (WHERE value_num IS NOT NULL)::float8 AS covered_s,
           min({res}) AS res_min,
           sum(value_num * {res}) / NULLIF(sum({res}) FILTER (WHERE value_num IS NOT NULL), 0) AS value_avg,
           min(value_num) AS value_min, max(value_num) AS value_max,
           (array_agg(value_num ORDER BY ts_utc ASC, resolution_seconds ASC) FILTER (WHERE value_num IS NOT NULL))[1] AS value_first,
           (array_agg(value_num ORDER BY ts_utc DESC, resolution_seconds ASC) FILTER (WHERE value_num IS NOT NULL))[1] AS value_last,
           (array_agg(value_text ORDER BY ts_utc DESC, resolution_seconds ASC) FILTER (WHERE value_text IS NOT NULL))[1] AS value_text,
           (array_agg(unit ORDER BY ts_utc DESC) FILTER (WHERE unit IS NOT NULL))[1] AS unit
      FROM timeseries_samples
     WHERE ts_utc >= $1 AND ts_utc < $2
       AND resolution_seconds < 900
       AND quality <> 'invalid'
       AND (value_num IS NOT NULL OR value_text IS NOT NULL){scope}{live_cut}
     GROUP BY 1, 2, 3, 4) a{}",
        a_columns(),
        tier_upsert_tail(table)
    )
}

/// Viertelstunden der eigenen Live-Werte aus ihren Minutenwerten (Node `tierFromMinutesSql`).
pub fn tier_from_minutes_sql(live_since_ms: i64) -> String {
    format!(
        "
    INSERT INTO {TIER_15M_TABLE} AS t ({TIER_COLUMNS})
    SELECT {}
      FROM (
    SELECT series_key, scope, source,
           date_bin(interval '900 seconds', bucket_ts, {ORIGIN}) AS bucket_ts,
           sum(n)::int AS n,
           sum(n_num)::int AS n_num,
           sum(value_sum) AS value_sum,
           sum(covered_s)::float8 AS covered_s,
           min(res_min) AS res_min,
           sum(value_avg * covered_s) / NULLIF(sum(covered_s) FILTER (WHERE value_avg IS NOT NULL), 0) AS value_avg,
           min(value_min) AS value_min, max(value_max) AS value_max,
           (array_agg(value_first ORDER BY bucket_ts ASC) FILTER (WHERE value_first IS NOT NULL))[1] AS value_first,
           (array_agg(value_last ORDER BY bucket_ts DESC) FILTER (WHERE value_last IS NOT NULL))[1] AS value_last,
           (array_agg(value_text ORDER BY bucket_ts DESC) FILTER (WHERE value_text IS NOT NULL))[1] AS value_text,
           (array_agg(unit ORDER BY bucket_ts DESC) FILTER (WHERE unit IS NOT NULL))[1] AS unit
      FROM {TIER_1M_TABLE}
     WHERE bucket_ts >= GREATEST($1::timestamptz, {}) AND bucket_ts < $2
       AND scope = {LIVE_SCOPE_SQL} AND source = {LIVE_SOURCE_SQL}
     GROUP BY 1, 2, 3, 4) a{}",
        a_columns(),
        iso_literal(floor_quarter_ms(live_since_ms)),
        tier_upsert_tail(TIER_15M_TABLE)
    )
}

/// Nachzügler markieren (Node `MARK_DIRTY_SQL`).
pub const MARK_DIRTY_SQL: &str = "
  INSERT INTO telemetry_tier_dirty (bucket_ts)
  SELECT DISTINCT date_bin(interval '15 minutes', x.ts, TIMESTAMPTZ '2000-01-01 00:00:00+00')
    FROM unnest($1::timestamptz[]) AS x(ts)
   WHERE x.ts < (SELECT done_until FROM telemetry_tier_state WHERE id = 'tiers' FOR SHARE)
  ON CONFLICT (bucket_ts) DO NOTHING";

/// Feinwerte hinter dem Zeiger als Nachzügler markieren (Node `markTierDirty`), im Client der Schreib-Transaktion mit
/// SAVEPOINT. `rows`: (ts_ms, resolution_seconds wie `Number(x || 1)`). Liefert die Zahl der geprüften alten Zeitstempel.
pub async fn mark_tier_dirty(client: &dyn Sql, rows: &[(i64, f64)], now_ms: i64) -> DbResult<usize> {
    let limit = now_ms - TIER_DIRTY_MARK_AGE_MS;
    let old: Vec<Value> =
        rows.iter().filter(|(ms, res)| *res < TIER_SOURCE_MAX_RES_S && *ms < limit).map(|(ms, _)| json!(iso(*ms))).collect();
    if old.is_empty() {
        return Ok(0);
    }
    client.query("SAVEPOINT dvhub_tier_dirty", &[]).await?;
    let r = client.query(MARK_DIRTY_SQL, &[Value::Array(old.clone())]).await;
    let r = match r {
        Ok(_) => client.query("RELEASE SAVEPOINT dvhub_tier_dirty", &[]).await.map(|_| ()),
        Err(e) => Err(e),
    };
    if r.is_err() {
        let _ = client.query("ROLLBACK TO SAVEPOINT dvhub_tier_dirty", &[]).await;
    }
    Ok(old.len())
}

/// Ab wann die eigenen Live-Werte als Minutenwerte kommen (Node `liveMinutesSince`); Tabelle fehlt → `None`.
pub async fn live_minutes_since(client: &dyn Sql) -> DbResult<Option<i64>> {
    client.query("SAVEPOINT live_since", &[]).await?;
    match client.query("SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'", &[]).await {
        Ok(r) => {
            client.query("RELEASE SAVEPOINT live_since", &[]).await?;
            Ok(ts_ms(r.rows.first().and_then(|x| x.get("started_at"))))
        }
        Err(e) if e.code.as_deref() == Some("42P01") => {
            client.query("ROLLBACK TO SAVEPOINT live_since", &[]).await?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Stand der Stufen (Node `tierCoverage`).
pub async fn tier_coverage(db: &dyn Sql) -> DbResult<Value> {
    let none = json!({"available": false, "cursor": null, "dirtyFrom": null, "dirtyCount": 0, "startedFrom": null, "until": null, "updatedAt": null});
    let r = match db
        .query(
            "SELECT s.done_until, s.started_from, s.updated_at,
        (SELECT min(bucket_ts) FROM telemetry_tier_dirty) AS dirty_from,
        (SELECT count(*)::int FROM telemetry_tier_dirty) AS dirty_n
      FROM telemetry_tier_state s WHERE s.id = $1",
            &[json!(TIER_STATE_ID)],
        )
        .await
    {
        Ok(r) => r,
        Err(e) if e.code.as_deref() == Some("42P01") => return Ok(none),
        Err(e) => return Err(e),
    };
    let Some(row) = r.rows.first() else { return Ok(none) };
    let cursor = ts_ms(row.get("done_until"));
    let dirty = ts_ms(row.get("dirty_from"));
    let until = cursor.map(|c| match dirty {
        Some(d) if d < c => d,
        _ => c,
    });
    let o = |x: Option<i64>| x.map(|m| json!(iso(m))).unwrap_or(Value::Null);
    Ok(json!({
        "available": true,
        "cursor": o(cursor),
        "dirtyFrom": o(dirty),
        "dirtyCount": num(row.get("dirty_n")).unwrap_or(0.0) as i64,
        "startedFrom": o(ts_ms(row.get("started_from"))),
        "until": o(until),
        "updatedAt": o(ts_ms(row.get("updated_at"))),
    }))
}

/// Bis wann sind beide Stufen für alle Reihen vollständig? (Node `aggregatedUntil`).
pub async fn aggregated_until(db: &dyn Sql) -> DbResult<Option<String>> {
    Ok(tier_coverage(db).await?.get("until").and_then(Value::as_str).map(str::to_string))
}

async fn is_hypertable(db: &dyn Sql, table: &str) -> bool {
    // Schlägt die Abfrage fehl, gilt die Tabelle als gewöhnlich (Node-Vektor). Das ist unschädlich, weil das Löschen
    // auf dem gewöhnlichen Weg nur noch genau die gemeinte Zeile trifft (tableoid + ctid + Alter, V-DB P1).
    db.query("SELECT 1 FROM timescaledb_information.hypertables WHERE hypertable_name = $1", &[json!(table)])
        .await
        .map(|r| !r.rows.is_empty())
        .unwrap_or(false)
}

/// Minutenwerte älter als `older_than` löschen, nie jünger als [`aggregated_until`] (Node `pruneOneMinuteTier`).
pub async fn prune_one_minute_tier(db: &dyn Sql, older_than: Option<i64>, batch_rows: u64, max_batches: u32) -> DbResult<Value> {
    let until = crate::sql::parse_iso_ms(&aggregated_until(db).await?.unwrap_or_default());
    let (Some(until), Some(wanted)) = (until, older_than) else {
        return Ok(json!({"cutoff": null, "droppedChunks": 0, "deletedRows": 0}));
    };
    let cutoff = iso(floor_quarter_ms(wanted.min(until)));
    if is_hypertable(db, TIER_1M_TABLE).await {
        let r = db
            .query(
                &format!("SELECT count(*)::int AS n FROM drop_chunks('{TIER_1M_TABLE}', older_than => $1::timestamptz)"),
                &[json!(cutoff)],
            )
            .await?;
        return Ok(json!({"cutoff": cutoff, "droppedChunks": num(r.scalar("n")).unwrap_or(0.0) as i64, "deletedRows": 0}));
    }
    let mut deleted: u64 = 0;
    for _ in 0..max_batches {
        let d = db
            .query(
                &format!(
                    "DELETE FROM {TIER_1M_TABLE} WHERE bucket_ts < $1 AND (tableoid, ctid) IN (
      SELECT tableoid, ctid FROM {TIER_1M_TABLE} WHERE bucket_ts < $1 LIMIT {})",
                    batch_rows.max(1)
                ),
                &[json!(cutoff)],
            )
            .await?;
        deleted += d.row_count;
        if d.row_count == 0 {
            break;
        }
    }
    if deleted > 0 {
        let _ = db.query(&format!("VACUUM (ANALYZE) {TIER_1M_TABLE}"), &[]).await;
    }
    Ok(json!({"cutoff": cutoff, "droppedChunks": 0, "deletedRows": deleted}))
}

/// Stufen-Tabellen als Hypertable einrichten und (Community) komprimieren (Node `ensureTierStorage`).
pub async fn ensure_tier_storage(db: &dyn Pool) -> DbResult<Value> {
    if db.query("SELECT 1 FROM pg_extension WHERE extname = 'timescaledb'", &[]).await?.rows.is_empty() {
        return Ok(json!({"mode": "plain", "tables": {}}));
    }
    let lic = db.query("SELECT current_setting('timescaledb.license', true) AS lic", &[]).await?;
    let community = lic.scalar("lic").and_then(Value::as_str) == Some("timescale");
    let mut tables = Map::new();
    for t in TIER_TABLES {
        let mut out = json!({"hypertable": false, "compression": false, "changed": []});
        let r: DbResult<()> = async {
            let hyper = db
                .query(
                    "SELECT compression_enabled AS c FROM timescaledb_information.hypertables WHERE hypertable_name = $1",
                    &[json!(t.table)],
                )
                .await?;
            out["hypertable"] = json!(!hyper.rows.is_empty());
            out["compression"] = json!(hyper.scalar("c") == Some(&Value::Bool(true)));
            if hyper.rows.is_empty() {
                let big = db
                    .query(
                        &format!("SELECT count(*)::int AS n FROM (SELECT 1 FROM {} LIMIT {}) x", t.table, LARGE_PLAIN_TIER_ROWS + 1),
                        &[],
                    )
                    .await?;
                if num(big.scalar("n")).unwrap_or(0.0) > LARGE_PLAIN_TIER_ROWS as f64 {
                    out["skipped"] = json!("large_plain_table");
                    return Ok(());
                }
                let table = t.table;
                let chunk = t.chunk;
                in_transaction(db, move |c| {
                    Box::pin(async move {
                        c.query("SET LOCAL lock_timeout = '10s'", &[]).await?;
                        // Ergebnis (`record`) wie in Node ungenutzt → ohne Dekodierung ausführen.
                        c.batch(&format!(
                            "SELECT create_hypertable('{table}', 'bucket_ts', chunk_time_interval => INTERVAL '{chunk}',
            migrate_data => true, if_not_exists => true, create_default_indexes => false)"
                        ))
                        .await?;
                        Ok(())
                    })
                })
                .await?;
                out["hypertable"] = json!(true);
                push_changed(&mut out, "hypertable");
            }
            if !community {
                return Ok(());
            }
            if out["compression"] != json!(true) {
                let table = t.table;
                in_transaction(db, move |c| {
                    Box::pin(async move {
                        c.query("SET LOCAL lock_timeout = '10s'", &[]).await?;
                        c.query(
                            &format!(
                                "ALTER TABLE {table} SET (timescaledb.compress,
            timescaledb.compress_segmentby = 'series_key,scope,source', timescaledb.compress_orderby = 'bucket_ts DESC')"
                            ),
                            &[],
                        )
                        .await?;
                        Ok(())
                    })
                })
                .await?;
                out["compression"] = json!(true);
                push_changed(&mut out, "compression_enabled");
            }
            let job = db
                .query(
                    "SELECT config->>'compress_after' AS after FROM timescaledb_information.jobs
        WHERE proc_name = 'policy_compression' AND hypertable_name = $1",
                    &[json!(t.table)],
                )
                .await?;
            if job.rows.is_empty() {
                db.query(
                    &format!(
                        "SELECT add_compression_policy('{}', compress_after => INTERVAL '{}', if_not_exists => true)",
                        t.table, t.compress_after
                    ),
                    &[],
                )
                .await?;
                push_changed(&mut out, "compression_policy");
            }
            Ok(())
        }
        .await;
        if let Err(e) = r {
            out["error"] = json!(e.message.chars().take(200).collect::<String>());
        }
        tables.insert(t.name.into(), out);
    }
    Ok(json!({"mode": if community { "timescale" } else { "apache" }, "tables": tables}))
}

fn push_changed(out: &mut Value, what: &str) {
    if let Some(a) = out.get_mut("changed").and_then(Value::as_array_mut) {
        a.push(json!(what));
    }
}

/// Lücken je Reihe auf dem Raster (Node `gapIntervals`). `occupied`: Zeitpunkt (a, a+1) oder Spanne [a, b).
pub fn gap_intervals(occupied: &[(f64, f64)], start_ms: f64, end_ms: f64, grid_ms: f64) -> Vec<(f64, f64)> {
    let from0 = (start_ms / grid_ms).ceil() * grid_ms;
    let until0 = (end_ms / grid_ms).floor() * grid_ms;
    if until0 - from0 < grid_ms {
        return Vec::new();
    }
    let mut spans: Vec<(f64, f64)> = Vec::new();
    for &(a, b) in occupied {
        if !a.is_finite() || !b.is_finite() {
            continue;
        }
        let lo = (a / grid_ms).floor() * grid_ms;
        let hi = (b.max(a + 1.0) / grid_ms).ceil() * grid_ms;
        if hi > from0 && lo < until0 {
            spans.push((lo, hi));
        }
    }
    spans.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut out = Vec::new();
    let mut cur = from0;
    for (lo, hi) in spans {
        if lo - cur >= grid_ms {
            out.push((cur, lo));
        }
        cur = cur.max(hi);
    }
    if until0 - cur >= grid_ms {
        out.push((cur, until0));
    }
    out
}

/// Node `tierReadSql`.
pub fn tier_read_sql(table: &str, tier_seconds: i64) -> String {
    format!(
        "
    SELECT t.series_key,
           date_bin(make_interval(secs => $6), t.bucket_ts, {ORIGIN}) AS b,
           sum(t.value_avg * t.covered_s) / NULLIF(sum(t.covered_s) FILTER (WHERE t.value_avg IS NOT NULL), 0) AS value_avg,
           min(t.value_min) AS value_min, max(t.value_max) AS value_max,
           (array_agg(t.value_first ORDER BY t.bucket_ts ASC) FILTER (WHERE t.value_first IS NOT NULL))[1] AS value_first,
           (array_agg(t.value_last ORDER BY t.bucket_ts DESC) FILTER (WHERE t.value_last IS NOT NULL))[1] AS value_last,
           (array_agg(t.value_text ORDER BY t.bucket_ts DESC) FILTER (WHERE t.value_text IS NOT NULL))[1] AS value_text,
           (array_agg(t.unit ORDER BY t.bucket_ts DESC) FILTER (WHERE t.unit IS NOT NULL))[1] AS unit,
           sum(t.n)::int AS n, sum(t.n_num)::int AS n_num, sum(t.value_sum) AS value_sum,
           sum(t.covered_s) AS covered_s, min(t.res_min) AS res_min
      FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS r(k, f, u)
      JOIN {table} t ON t.series_key = r.k
     WHERE t.bucket_ts >= $4 AND t.bucket_ts < $5
       AND t.bucket_ts >= r.f AND t.bucket_ts + interval '{tier_seconds} seconds' <= r.u
       AND t.res_min <= $7
     GROUP BY 1, 2
     ORDER BY 2, 1"
    )
}

/// Ein Treffer des Rückfalls (Node `{key, tsMs, row, resolution, tier}`).
#[derive(Debug, Clone, PartialEq)]
pub struct TierHit {
    pub key: String,
    pub ts_ms: i64,
    pub row: Row,
    pub resolution: i64,
    pub tier: &'static str,
}

/// Rückfall auf die Stufen je Lücke (Node `readTierFallback`).
pub async fn read_tier_fallback(
    db: &dyn Sql,
    keys: &[String],
    raw_times_by_key: &std::collections::HashMap<String, Vec<(f64, f64)>>,
    start_ms: f64,
    end_ms: f64,
    bucket_sec: Option<f64>,
    res_limit: f64,
) -> DbResult<Vec<TierHit>> {
    let mut out: Vec<TierHit> = Vec::new();
    let plan: &[TierTable] = if bucket_sec.is_some_and(|b| b >= 900.0) { &TIER_TABLES[1..] } else { &TIER_TABLES };
    let mut occupied: std::collections::HashMap<String, Vec<(f64, f64)>> =
        keys.iter().map(|k| (k.clone(), raw_times_by_key.get(k).cloned().unwrap_or_default())).collect();
    for t in plan {
        let rebin = (t.seconds as f64).max(bucket_sec.filter(|b| *b > 0.0).unwrap_or(t.seconds as f64));
        let (mut ks, mut fs, mut us) = (Vec::new(), Vec::new(), Vec::new());
        for k in keys {
            for (f, u) in gap_intervals(occupied.get(k).map(Vec::as_slice).unwrap_or_default(), start_ms, end_ms, rebin * 1000.0) {
                ks.push(json!(k));
                fs.push(json!(iso(f as i64)));
                us.push(json!(iso(u as i64)));
            }
        }
        if ks.is_empty() {
            break;
        }
        let wanted: std::collections::HashSet<String> = ks.iter().filter_map(|k| k.as_str().map(str::to_string)).collect();
        let r = db
            .query(
                &tier_read_sql(t.table, t.seconds),
                &[
                    Value::Array(ks),
                    Value::Array(fs),
                    Value::Array(us),
                    json!(iso(start_ms as i64)),
                    json!(iso(end_ms as i64)),
                    crate::rows::js_num(rebin),
                    crate::rows::js_num(res_limit),
                ],
            )
            .await?;
        for row in r.rows {
            let Some(ms) = ts_ms(row.get("b")) else { continue };
            let key = js_text(row.get("series_key"));
            if !wanted.contains(&key) {
                continue;
            }
            occupied.entry(key.clone()).or_default().push((ms as f64, ms as f64 + rebin * 1000.0));
            out.push(TierHit { key, ts_ms: ms, row, resolution: rebin as i64, tier: t.name });
        }
    }
    out.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.key.encode_utf16().cmp(b.key.encode_utf16())));
    Ok(out)
}

const DISTINCT_SCOPES_SQL: &str = "
  WITH RECURSIVE s AS (
    (SELECT scope FROM timeseries_samples ORDER BY scope LIMIT 1)
    UNION ALL
    SELECT (SELECT t.scope FROM timeseries_samples t WHERE t.scope > s.scope ORDER BY t.scope LIMIT 1)
      FROM s WHERE s.scope IS NOT NULL
  ) SELECT scope FROM s WHERE scope IS NOT NULL";

struct Layout {
    scopes: Option<Vec<Value>>,
    live_since_ms: Option<i64>,
}

async fn scopes_now(c: &dyn Sql) -> DbResult<Vec<Value>> {
    Ok(c.query(DISTINCT_SCOPES_SQL, &[]).await?.rows.into_iter().filter_map(|r| r.get("scope").cloned()).collect())
}

async fn next_fine_ms(c: &dyn Sql, from_ms: i64, layout: &Layout) -> DbResult<Option<i64>> {
    let r = match &layout.scopes {
        Some(scopes) => {
            c.query(
                "SELECT min(x.ts) AS ts FROM unnest($2::text[]) AS s(scope)
          CROSS JOIN LATERAL (SELECT ts_utc AS ts FROM timeseries_samples t
             WHERE t.scope = s.scope AND t.ts_utc >= $1 AND t.resolution_seconds < 900
               AND t.quality <> 'invalid' ORDER BY t.ts_utc LIMIT 1) x",
                &[json!(iso(from_ms)), Value::Array(scopes.clone())],
            )
            .await?
        }
        None => {
            c.query(
                "SELECT ts_utc AS ts FROM timeseries_samples
          WHERE ts_utc >= $1 AND resolution_seconds < 900 AND quality <> 'invalid'
          ORDER BY ts_utc LIMIT 1",
                &[json!(iso(from_ms))],
            )
            .await?
        }
    };
    let raw = ts_ms(r.scalar("ts"));
    if layout.live_since_ms.is_none() {
        return Ok(raw);
    }
    let m = c
        .query(
            &format!(
                "SELECT bucket_ts AS ts FROM {TIER_1M_TABLE}
      WHERE bucket_ts >= $1 AND scope = {LIVE_SCOPE_SQL} AND source = {LIVE_SOURCE_SQL} ORDER BY bucket_ts LIMIT 1"
            ),
            &[json!(iso(from_ms))],
        )
        .await?;
    let minute = ts_ms(m.scalar("ts"));
    Ok(match (raw, minute) {
        (None, m) => m,
        (r, None) => r,
        (Some(r), Some(m)) => Some(r.min(m)),
    })
}

async fn aggregate_window(c: &dyn Sql, a_ms: i64, b_ms: i64, layout: &Layout) -> DbResult<u64> {
    let mut params = vec![json!(iso(a_ms)), json!(iso(b_ms))];
    if let Some(s) = &layout.scopes {
        params.push(Value::Array(s.clone()));
    }
    let mut rows = 0;
    for t in TIER_TABLES {
        let r = c.query(&tier_aggregate_sql(t.table, t.seconds, layout.scopes.is_some(), layout.live_since_ms), &params).await?;
        if t.seconds == 60 {
            rows = r.row_count;
        }
    }
    if let Some(since) = layout.live_since_ms
        && b_ms > floor_quarter_ms(since)
    {
        let r = c.query(&tier_from_minutes_sql(since), &[json!(iso(a_ms)), json!(iso(b_ms))]).await?;
        rows += r.row_count;
    }
    Ok(rows)
}

/// Ergebnis eines Schritts.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Nothing,
    Busy,
    Dirty(usize),
    Initialized(String),
    Portion { from: String, to: String, rows: u64 },
}

async fn step(db: &dyn Pool, hypertable: bool, target_ms: i64, portion_ms: i64) -> DbResult<Step> {
    let c = db.connect_sql().await?;
    let r: DbResult<Step> = async {
        c.query("BEGIN", &[]).await?;
        c.query(&format!("SET LOCAL statement_timeout = '{STATEMENT_TIMEOUT}'"), &[]).await?;
        let st =
            c.query("SELECT done_until FROM telemetry_tier_state WHERE id = $1 FOR UPDATE SKIP LOCKED", &[json!(TIER_STATE_ID)]).await?;
        let Some(st0) = st.rows.first() else {
            c.query("ROLLBACK", &[]).await?;
            return Ok(Step::Busy);
        };
        let layout = Layout {
            scopes: if hypertable { None } else { Some(scopes_now(c.as_ref()).await?) },
            live_since_ms: live_minutes_since(c.as_ref()).await?,
        };
        let mut cursor = ts_ms(st0.get("done_until"));
        let dirty = c.query(&format!("SELECT bucket_ts FROM telemetry_tier_dirty ORDER BY bucket_ts LIMIT {DIRTY_BATCH}"), &[]).await?;
        if !dirty.rows.is_empty() {
            let buckets: Vec<i64> = dirty.rows.iter().filter_map(|x| ts_ms(x.get("bucket_ts"))).collect();
            let mut windows = Vec::new();
            let (mut start, mut end) = (buckets[0], buckets[0] + QUARTER_MS);
            for &b in &buckets[1..] {
                if b == end {
                    end += QUARTER_MS;
                    continue;
                }
                windows.push((start, end));
                start = b;
                end = b + QUARTER_MS;
            }
            windows.push((start, end));
            for (a, b) in windows {
                aggregate_window(c.as_ref(), a, b, &layout).await?;
            }
            let list: Vec<Value> = buckets.iter().map(|b| json!(iso(*b))).collect();
            c.query("DELETE FROM telemetry_tier_dirty WHERE bucket_ts = ANY($1::timestamptz[])", &[Value::Array(list)]).await?;
            c.query("UPDATE telemetry_tier_state SET updated_at = now() WHERE id = $1", &[json!(TIER_STATE_ID)]).await?;
            c.query("COMMIT", &[]).await?;
            return Ok(Step::Dirty(buckets.len()));
        }
        let Some(cur) = cursor else {
            let first = next_fine_ms(c.as_ref(), 0, &layout).await?;
            let init = first.map_or(target_ms, |f| floor_quarter_ms(f).min(target_ms));
            cursor = Some(init);
            c.query(
                "UPDATE telemetry_tier_state SET done_until = $2, started_from = $2, updated_at = now() WHERE id = $1",
                &[json!(TIER_STATE_ID), json!(iso(init))],
            )
            .await?;
            c.query("COMMIT", &[]).await?;
            return Ok(Step::Initialized(iso(cursor.unwrap_or(init))));
        };
        if cur >= target_ms {
            c.query("ROLLBACK", &[]).await?;
            return Ok(Step::Nothing);
        }
        let mut b = (cur + portion_ms).min(target_ms);
        let rows = aggregate_window(c.as_ref(), cur, b, &layout).await?;
        if rows == 0 && b < target_ms {
            let next = next_fine_ms(c.as_ref(), b, &layout).await?;
            b = match next {
                Some(n) if n < target_ms => b.max(floor_quarter_ms(n)),
                _ => target_ms,
            };
        }
        c.query(
            "UPDATE telemetry_tier_state SET done_until = $2, started_from = COALESCE(started_from, $3), updated_at = now() WHERE id = $1",
            &[json!(TIER_STATE_ID), json!(iso(b)), json!(iso(cur))],
        )
        .await?;
        c.query("COMMIT", &[]).await?;
        Ok(Step::Portion { from: iso(cur), to: iso(b), rows })
    }
    .await;
    if r.is_err() {
        let _ = c.query("ROLLBACK", &[]).await;
    }
    r
}

async fn compress_backfilled_chunks(
    db: &dyn Pool,
    storage: &Value,
    until_ms: Option<i64>,
    now: &(dyn Fn() -> i64 + Send + Sync),
) -> DbResult<u64> {
    let Some(until_ms) = until_ms.filter(|_| storage.get("mode").and_then(Value::as_str) == Some("timescale")) else { return Ok(0) };
    let started = now();
    let mut n = 0;
    for t in TIER_TABLES {
        if storage.pointer(&format!("/tables/{}/compression", t.name)) != Some(&Value::Bool(true)) {
            continue;
        }
        let cutoff = until_ms.min(started - t.compress_after_ms);
        let r = db
            .query(
                &format!(
                    "SELECT format('%I.%I', chunk_schema, chunk_name) AS c FROM timescaledb_information.chunks
      WHERE hypertable_name = $1 AND NOT is_compressed AND range_end <= $2 ORDER BY range_start LIMIT {TIER_COMPRESS_CHUNKS_PER_RUN}"
                ),
                &[json!(t.table), json!(iso(cutoff))],
            )
            .await?;
        for row in r.rows {
            if now() - started >= TIER_COMPRESS_BUDGET_MS {
                return Ok(n);
            }
            let chunk = row.get("c").cloned().unwrap_or(Value::Null);
            let res = in_transaction(db, move |c| {
                Box::pin(async move {
                    c.query(&format!("SET LOCAL statement_timeout = '{COMPRESS_STATEMENT_TIMEOUT}'"), &[]).await?;
                    c.query(&format!("SET LOCAL lock_timeout = '{COMPRESS_LOCK_TIMEOUT}'"), &[]).await?;
                    c.query("SELECT compress_chunk($1::regclass, if_not_compressed => true)", &[chunk]).await?;
                    Ok(())
                })
            })
            .await;
            match res {
                Ok(()) => n += 1,
                Err(e) if e.message.to_lowercase().contains("already compressed") => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(n)
}

/// Laufender Verdichter (Node `createTelemetryTiers`).
pub struct TelemetryTiers {
    db: Arc<dyn Pool>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    is_paused: Arc<dyn Fn() -> bool + Send + Sync>,
    pub portion_ms: i64,
    pub lag_ms: i64,
    pub budget_ms: i64,
    running: AtomicBool,
    state: Mutex<(Option<Value>, Option<Value>, i64)>,
}

impl TelemetryTiers {
    pub fn new(db: Arc<dyn Pool>, now: Arc<dyn Fn() -> i64 + Send + Sync>, is_paused: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self {
            db,
            now,
            is_paused,
            portion_ms: TIER_PORTION_MS,
            lag_ms: TIER_LAG_MS,
            budget_ms: TIER_RUN_BUDGET_MS,
            running: AtomicBool::new(false),
            state: Mutex::new((None, None, 0)),
        }
    }

    /// `{last, storage}` (Node `status()`).
    pub async fn status(&self) -> Value {
        let s = self.state.lock().await;
        json!({"last": s.0, "storage": s.1})
    }

    /// Ein Lauf (Node `runOnce`). Liefert den letzten Stand, wenn schon einer läuft oder pausiert.
    pub async fn run_once(&self, log: &(dyn Fn(&str, Value, &str) + Send + Sync)) -> Option<Value> {
        if self.running.swap(true, Ordering::SeqCst) {
            return self.state.lock().await.0.clone();
        }
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(&self.running);
        if (self.is_paused)() {
            return self.state.lock().await.0.clone();
        }
        let now = || (self.now)();
        let started = now();
        let mut out = json!({"at": iso(started), "portions": 0, "dirty": 0, "rows": 0, "from": null, "to": null, "done": false});
        let r: DbResult<()> = async {
            let db = self.db.as_ref();
            {
                let mut s = self.state.lock().await;
                let failed = s.1.as_ref().is_some_and(|st| {
                    st.get("tables").and_then(Value::as_object).is_some_and(|t| t.values().any(|x| x.get("error").is_some()))
                });
                if s.1.is_none() || (failed && now() - s.2 >= STORAGE_RETRY_MS) {
                    let st = ensure_tier_storage(db).await?;
                    if st.get("tables").and_then(Value::as_object).is_some_and(|t| {
                        t.values().any(|x| {
                            x["changed"].as_array().is_some_and(|a| !a.is_empty()) || x.get("error").is_some() || x.get("skipped").is_some()
                        })
                    }) {
                        log("telemetry_tiers_storage", st.clone(), "info");
                    }
                    s.1 = Some(st);
                    s.2 = now();
                }
            }
            let hypertable = is_hypertable(db, "timeseries_samples").await;
            let target = floor_quarter_ms(now() - self.lag_ms);
            loop {
                let r = step(db, hypertable, target, self.portion_ms).await?;
                match r {
                    Step::Nothing => {
                        out["done"] = json!(true);
                        break;
                    }
                    Step::Busy => {
                        out["busy"] = json!(true);
                        break;
                    }
                    Step::Dirty(n) => {
                        out["dirty"] = json!(out["dirty"].as_u64().unwrap_or(0) + n as u64);
                    }
                    Step::Initialized(_) => {}
                    Step::Portion { from, to, rows } => {
                        if rows > 0 {
                            out["rows"] = json!(out["rows"].as_u64().unwrap_or(0) + rows);
                        }
                        if out["from"].is_null() {
                            out["from"] = json!(from);
                        }
                        out["to"] = json!(to);
                    }
                }
                out["portions"] = json!(out["portions"].as_u64().unwrap_or(0) + 1);
                if now() - started >= self.budget_ms {
                    break;
                }
            }
            let cov = tier_coverage(db).await?;
            let until = cov.get("until").and_then(Value::as_str).and_then(crate::sql::parse_iso_ms);
            out["coverage"] = cov;
            let storage = self.state.lock().await.1.clone().unwrap_or(Value::Null);
            match compress_backfilled_chunks(db, &storage, until, &now).await {
                Ok(n) => out["compressed"] = json!(n),
                Err(e) => {
                    let m: String = e.message.chars().take(200).collect();
                    log("telemetry_tiers_compress_error", json!({"error": m}), "warn");
                    out["compressError"] = json!(m);
                }
            }
            Ok(())
        }
        .await;
        if let Err(e) = r {
            let m: String = e.message.chars().take(300).collect();
            log("telemetry_tiers_error", json!({"error": m}), "warn");
            out["error"] = json!(m);
        }
        self.state.lock().await.0 = Some(out.clone());
        Some(out)
    }

    /// Einen Zeitraum synchron verdichten, ohne den Zeiger zu bewegen (Node `aggregateRange`, Notfall der Platz-Wache).
    pub async fn aggregate_range(&self, from_ms: i64, to_ms: i64) -> DbResult<u64> {
        let (a, b) = (floor_quarter_ms(from_ms), floor_quarter_ms(to_ms));
        if b <= a {
            return Ok(0);
        }
        let db = self.db.as_ref();
        {
            let mut s = self.state.lock().await;
            if s.1.is_none()
                && let Ok(st) = ensure_tier_storage(db).await
            {
                s.1 = Some(st);
                s.2 = (self.now)();
            }
        }
        let hypertable = is_hypertable(db, "timeseries_samples").await;
        let c = db.connect_sql().await?;
        c.query("BEGIN", &[]).await?;
        let r: DbResult<u64> = async {
            c.query(&format!("SET LOCAL statement_timeout = '{STATEMENT_TIMEOUT}'"), &[]).await?;
            let layout = Layout {
                scopes: if hypertable { None } else { Some(scopes_now(c.as_ref()).await?) },
                live_since_ms: live_minutes_since(c.as_ref()).await?,
            };
            aggregate_window(c.as_ref(), a, b, &layout).await
        }
        .await;
        match r {
            Ok(n) => {
                c.query("COMMIT", &[]).await?;
                Ok(n)
            }
            Err(e) => {
                let _ = c.query("ROLLBACK", &[]).await;
                Err(e)
            }
        }
    }

    pub async fn aggregated_until(&self) -> DbResult<Option<String>> {
        aggregated_until(self.db.as_ref()).await
    }
    pub async fn coverage(&self) -> DbResult<Value> {
        tier_coverage(self.db.as_ref()).await
    }
    pub async fn prune_one_minute_tier(&self, older_than: Option<i64>) -> DbResult<Value> {
        prune_one_minute_tier(self.db.as_ref(), older_than, 20_000, 500).await
    }
}

/// Fehler für „keine Datenbank“ (Node `throw new Error('keine Datenbank')`).
pub fn no_db() -> DbError {
    DbError::msg("keine Datenbank")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::VecSql;
    use dvhub_vectors::{Outcome, load, same};

    const MODUL: &str = "services/telemetry-tiers.js";

    fn occ(v: &Value) -> Vec<(f64, f64)> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|o| match o {
                        Value::Array(p) => Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?)),
                        x => x.as_f64().map(|a| (a, a + 1.0)),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn vektoren_wie_node() {
        let vs = load(MODUL).unwrap_or_default();
        assert_eq!(vs.len(), 75, "Vektoren @84694cce");
        let mut checked = 0;
        for v in &vs {
            let a = &v.args;
            let name = format!("{} ({})", v.function, v.src);
            let db = VecSql::new(&v.ext, "0", &name);
            let got: Result<Value, DbError> = match v.function.as_str() {
                "floorQuarterMs" => Ok(json!(floor_quarter_ms(a[0].as_i64().unwrap_or_default()))),
                "tierValueKind" => {
                    Ok(json!(tier_value_kind(&js_text(a.first()), a.get(1).filter(|u| !u.is_null()).map(|u| js_text(Some(u))).as_deref())))
                }
                "tierRowValue" => {
                    Ok(tier_row_value(&a[0], a.get(1).and_then(Value::as_str)).map(crate::rows::js_num).unwrap_or(Value::Null))
                }
                "tierLastValueSql" => Ok(json!(tier_last_value_sql(
                    a[0].as_str().unwrap_or("series_key"),
                    a.get(1).and_then(Value::as_str).unwrap_or("unit")
                ))),
                "tierAggregateSql" => {
                    let o = a.get(2).cloned().unwrap_or(Value::Null);
                    Ok(json!(tier_aggregate_sql(
                        a[0].as_str().unwrap_or_default(),
                        a[1].as_i64().unwrap_or_default(),
                        o.get("scopeFilter") == Some(&Value::Bool(true)),
                        o.get("liveSinceMs").and_then(Value::as_i64)
                    )))
                }
                "gapIntervals" => Ok(json!(
                    gap_intervals(&occ(&a[0]), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0), a[3].as_f64().unwrap_or(1.0))
                        .into_iter()
                        .map(|(x, y)| json!([crate::rows::js_num(x), crate::rows::js_num(y)]))
                        .collect::<Vec<_>>()
                )),
                "markTierDirty" => {
                    let rows: Vec<(i64, f64)> = a[1]
                        .as_array()
                        .map(|l| {
                            l.iter()
                                .filter_map(|r| {
                                    let res = r.get("resolutionSeconds").and_then(Value::as_f64).filter(|x| *x != 0.0).unwrap_or(1.0);
                                    Some((ts_ms(r.get("ts"))?, res))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let now = match a.get(2).and_then(Value::as_i64) {
                        Some(n) => n,
                        None => db.clock("Date.now").as_i64().unwrap_or_default(),
                    };

                    mark_tier_dirty(&db, &rows, now).await.map(|n| json!(n))
                }
                "tierCoverage" | "aggregatedUntil" | "pruneOneMinuteTier" => match v.function.as_str() {
                    "tierCoverage" => tier_coverage(&db).await,
                    "aggregatedUntil" => aggregated_until(&db).await.map(|x| x.map(Value::from).unwrap_or(Value::Null)),
                    _ => {
                        let o = a.get(1).cloned().unwrap_or(Value::Null);
                        prune_one_minute_tier(
                            &db,
                            ts_ms(o.get("olderThan")),
                            o.get("batchRows").and_then(Value::as_u64).unwrap_or(20_000),
                            o.get("maxBatches").and_then(Value::as_u64).unwrap_or(500) as u32,
                        )
                        .await
                    }
                },
                "readTierFallback" => {
                    let o = &a[1];
                    let keys: Vec<String> = o["keys"].as_array().map(|k| k.iter().map(|x| js_text(Some(x))).collect()).unwrap_or_default();
                    let mut raw = std::collections::HashMap::new();
                    if let Some(entries) = o["rawTimesByKey"].get("$map").and_then(Value::as_array) {
                        for e in entries {
                            raw.insert(js_text(e.get(0)), occ(e.get(1).unwrap_or(&Value::Null)));
                        }
                    }

                    read_tier_fallback(
                        &db,
                        &keys,
                        &raw,
                        o["startMs"].as_f64().unwrap_or(0.0),
                        o["endMs"].as_f64().unwrap_or(0.0),
                        o.get("bucketSec").and_then(Value::as_f64),
                        o.get("resLimit").and_then(Value::as_f64).unwrap_or(TIER_SOURCE_MAX_RES_S),
                    )
                    .await
                    .map(|hits| {
                        json!(hits
                            .into_iter()
                            .map(|h| json!({"key": h.key, "tsMs": h.ts_ms, "row": Value::Object(h.row), "resolution": h.resolution, "tier": h.tier}))
                            .collect::<Vec<_>>())
                    })
                }
                other => panic!("unbekannte Funktion {other}"),
            };
            match (&v.outcome, got) {
                (Outcome::Returns(want), Ok(g)) => {
                    let want = crate::testutil::norm(want);
                    assert!(same(&g, &want), "{name}: {:?}", dvhub_vectors::diff(&g, &want));
                }
                (Outcome::Throws(t), Err(e)) => {
                    assert_eq!(t.pointer("/$error/message").and_then(Value::as_str), Some(e.message.as_str()), "{name}");
                }
                (o, g) => panic!("{name}: erwartet {o:?}, bekommen {g:?}"),
            }
            db.finish();
            checked += 1;
        }
        assert_eq!(checked, 75);
    }
}
