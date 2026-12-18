//! Aufbewahrung der 5-s-Rohwerte (Node `services/raw-retention.js` @84694cce, enthält die Lösch-Fixes für kleine
//! Platten 047ae1c7/5939bc0a – dort als 44767d1a/d73a7b38 mit gleicher patch-id).
//!
//! Gelöscht werden nur feine Live-Rohwerte (`FINE_LIVE_SQL`), nie jünger als der verdichtete Stand der Datenstufen.
//! Preise, Importe und grobe Live-Proben bleiben und kommen in gemeinsame 30-Tage-Blöcke. SQL wortgleich.

use crate::sql::{DbError, DbResult, Pool, Sql, in_transaction, iso, num, ts_ms};
use crate::telemetry_tiers::aggregated_until;
use serde_json::{Value, json};
use std::collections::HashSet;

const KEEP_ROWS_SQL: &str = "(scope <> 'live' OR series_key LIKE 'price%' OR resolution_seconds >= 900)";
pub const FINE_LIVE_SQL: &str = "scope = 'live' AND series_key NOT LIKE 'price%' AND resolution_seconds < 900";
const OUT_OF_LOCKS: &str = "53200";
const KEEP_IN_MEMORY_MAX: usize = 200_000;
pub const KEEP_CHUNK_INTERVAL: &str = "30 days";
const KEEP_CHUNK_MS: i64 = 30 * 86_400_000;
pub const PRUNE_CHUNKS_PER_TX: usize = 40;
const MERGE_BYTES_PER_ROW: f64 = 3.0 * 400.0;
const DROP_RANGE_SQL: &str = "SELECT drop_chunks('timeseries_samples', newer_than => $1::timestamptz, older_than => $2::timestamptz)";

/// Node `rawCompactedUntil`.
pub async fn raw_compacted_until(db: &dyn Sql) -> DbResult<Option<i64>> {
    Ok(aggregated_until(db).await?.and_then(|v| crate::sql::parse_iso_ms(&v)))
}

/// Node `rawPruneCutoff`.
#[allow(clippy::neg_cmp_op_on_partial_ord)] // wie JS: `!(x > 0)` ist auch für NaN wahr
pub fn raw_prune_cutoff(keep_days: f64, now: i64, compacted_until: Option<i64>) -> Option<i64> {
    if !(keep_days > 0.0) {
        return None;
    }
    let c = compacted_until?;
    Some(((now as f64 - keep_days * 86_400_000.0) as i64).min(c))
}

async fn oldest_live_raw_by_chunks(db: &dyn Sql) -> DbResult<Option<i64>> {
    let list = db
        .query(
            "SELECT range_start, range_end FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' ORDER BY range_start",
            &[],
        )
        .await?
        .rows;
    for part in list.chunks(PRUNE_CHUNKS_PER_TX) {
        let a = ts_ms(part[0].get("range_start")).map(iso);
        let b = ts_ms(part[part.len() - 1].get("range_end")).map(iso);
        let r = db
            .query(
                &format!(
                    "SELECT min(ts_utc) AS t FROM timeseries_samples WHERE {FINE_LIVE_SQL}
      AND ts_utc >= $1 AND ts_utc < $2"
                ),
                &[json!(a), json!(b)],
            )
            .await?;
        if let Some(t) = ts_ms(r.scalar("t")) {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

/// Alter des ältesten 5-s-Live-Rohwerts in Tagen (Node `oldestLiveRawDays`).
pub async fn oldest_live_raw_days(db: &dyn Sql) -> DbResult<Option<f64>> {
    match db
        .query(
            &format!("SELECT extract(epoch FROM now() - (SELECT min(ts_utc) FROM timeseries_samples WHERE {FINE_LIVE_SQL})) / 86400 AS d"),
            &[],
        )
        .await
    {
        Ok(r) => Ok(num(r.scalar("d")).filter(|d| d.is_finite())),
        Err(e) if e.code.as_deref() == Some(OUT_OF_LOCKS) => {
            let Some(t) = oldest_live_raw_by_chunks(db).await? else { return Ok(None) };
            let r = db.query("SELECT extract(epoch FROM now() - $1::timestamptz) / 86400 AS d", &[json!(iso(t))]).await?;
            Ok(num(r.scalar("d")).filter(|d| d.is_finite()))
        }
        Err(e) => Err(e),
    }
}

/// Node `oldestLiveRawMs`.
pub async fn oldest_live_raw_ms(db: &dyn Sql) -> DbResult<Option<i64>> {
    match db.query(&format!("SELECT min(ts_utc) AS t FROM timeseries_samples WHERE {FINE_LIVE_SQL}"), &[]).await {
        Ok(r) => Ok(ts_ms(r.scalar("t"))),
        Err(e) if e.code.as_deref() == Some(OUT_OF_LOCKS) => oldest_live_raw_by_chunks(db).await,
        Err(e) => Err(e),
    }
}

/// Node `smallChunksBefore`.
pub async fn small_chunks_before(db: &dyn Sql, before_ms: i64) -> DbResult<usize> {
    let r = db
        .query(
            &format!(
                "SELECT count(*) AS n FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' AND range_end <= $1
      AND range_end - range_start < INTERVAL '{KEEP_CHUNK_INTERVAL}'"
            ),
            &[json!(iso(before_ms))],
        )
        .await?;
    Ok(num(r.scalar("n")).unwrap_or(0.0) as usize)
}

/// Node `oldestRawUnit` → (fromMs, toMs).
pub async fn oldest_raw_unit(db: &dyn Sql, timescale: bool) -> DbResult<Option<(i64, i64)>> {
    let Some(oldest) = oldest_live_raw_ms(db).await? else { return Ok(None) };
    if timescale
        && let Ok(r) = db
            .query(
                "SELECT range_start, range_end FROM timescaledb_information.chunks
        WHERE hypertable_name = 'timeseries_samples' AND range_end > $1 ORDER BY range_start LIMIT 1",
                &[json!(iso(oldest))],
            )
            .await
        && let Some(c) = r.rows.first()
        && let (Some(a), Some(b)) = (ts_ms(c.get("range_start")), ts_ms(c.get("range_end")))
    {
        return Ok(Some((a, b)));
    }
    let day = oldest.div_euclid(86_400_000) * 86_400_000;
    Ok(Some((day, day + 86_400_000)))
}

/// Node `has15mFor`: für JEDE Viertelstunde mit feinen Rohwerten je Reihe ein 15-min-Ersatz?
pub async fn has_15m_for(db: &dyn Sql, from_ms: i64, to_ms: i64) -> DbResult<bool> {
    let p = [json!(iso(from_ms)), json!(iso(to_ms))];
    let raw = format!(
        "SELECT DISTINCT date_bin('15 minutes', ts_utc, TIMESTAMPTZ '2000-01-01') AS q, series_key, scope, source
      FROM timeseries_samples
      WHERE {FINE_LIVE_SQL} AND ts_utc >= $1 AND ts_utc < $2
        AND quality <> 'invalid' AND (value_num IS NOT NULL OR value_text IS NOT NULL)"
    );
    let energy = "EXISTS (SELECT 1 FROM energy_slots_15m e WHERE e.slot_start_utc = r.q AND e.series_key = r.series_key)";
    let with_tier = format!(
        "SELECT count(*) AS missing FROM ({raw}) r
      WHERE NOT {energy}
        AND NOT EXISTS (SELECT 1 FROM timeseries_samples_15m t
          WHERE t.series_key = r.series_key AND t.scope = r.scope AND t.source = r.source AND t.bucket_ts = r.q)"
    );
    let energy_only = format!("SELECT count(*) AS missing FROM ({raw}) r WHERE NOT {energy}");
    let r = match db.query(&with_tier, &p).await {
        Ok(r) => r,
        Err(e) if e.code.as_deref() == Some("42P01") => db.query(&energy_only, &p).await?,
        Err(e) => return Err(e),
    };
    Ok(num(r.scalar("missing")) == Some(0.0))
}

/// Eine Portion aufeinanderfolgender Blöcke.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Group {
    pub from_ms: i64,
    pub to_ms: i64,
    pub n: usize,
}

/// Node `pruneGroups`.
pub fn prune_groups(chunks: &[(i64, i64)], long_with_fine: &HashSet<i64>, max: usize) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut cur: Option<usize> = None;
    for &(a, b) in chunks {
        if b - a >= KEEP_CHUNK_MS && !long_with_fine.contains(&a) {
            cur = None;
            continue;
        }
        let i = match cur {
            Some(i) if groups[i].n < max => i,
            _ => {
                groups.push(Group { from_ms: a, to_ms: b, n: 0 });
                groups.len() - 1
            }
        };
        cur = Some(i);
        groups[i].to_ms = b;
        groups[i].n += 1;
    }
    groups
}

async fn insert_kept(c: &dyn Sql, interval_s: i64, insert: &str, params: &[Value]) -> DbResult<()> {
    c.query(&format!("SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '{KEEP_CHUNK_INTERVAL}')"), &[]).await?;
    c.query(insert, params).await?;
    c.query(&format!("SELECT set_chunk_time_interval('timeseries_samples', make_interval(secs => {interval_s}))"), &[]).await?;
    Ok(())
}

async fn rewrite_group(db: &dyn Pool, g: Group, range: [Value; 2], interval_s: i64, where_: Option<&'static str>) -> DbResult<()> {
    let cond = where_.map(|w| format!(" AND {w}")).unwrap_or_default();
    in_transaction(db, move |c| {
        Box::pin(async move {
            c.query("SET LOCAL lock_timeout = '10s'", &[]).await?;
            c.query("LOCK TABLE ONLY timeseries_samples IN SHARE ROW EXCLUSIVE MODE", &[]).await?;
            let keep =
                c.query(&format!("SELECT 1 FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2{cond} LIMIT 1"), &range).await?;
            let any = !keep.rows.is_empty();
            if any {
                c.query(
                    &format!(
                        "CREATE TEMP TABLE dvhub_keep_samples ON COMMIT DROP AS
        SELECT * FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2{cond}"
                    ),
                    &range,
                )
                .await?;
            }
            let dropped = c.query(DROP_RANGE_SQL, &range).await?;
            if dropped.rows.len() > g.n {
                return Err(DbError::msg(format!("drop_chunks: {} statt höchstens {} Blöcke", dropped.rows.len(), g.n)));
            }
            if any {
                insert_kept(
                    c,
                    interval_s,
                    "INSERT INTO timeseries_samples OVERRIDING SYSTEM VALUE SELECT * FROM dvhub_keep_samples
        ON CONFLICT DO NOTHING",
                    &[],
                )
                .await?;
            }
            Ok(())
        })
    })
    .await
}

async fn compress_range(db: &dyn Sql, range: &[Value; 2]) -> DbResult<()> {
    let list = db
        .query(
            "SELECT format('%I.%I', chunk_schema, chunk_name) AS c FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' AND NOT is_compressed AND range_end > $1 AND range_start < $2",
            range,
        )
        .await?
        .rows;
    for row in list {
        if let Err(e) = db
            .query("SELECT compress_chunk($1::regclass, if_not_compressed => true)", &[row.get("c").cloned().unwrap_or(Value::Null)])
            .await
            && !e.message.to_lowercase().contains("already compressed")
        {
            return Err(e);
        }
    }
    Ok(())
}

/// Ergebnis von [`prune_raw_before`] / [`merge_small_chunks`] in Node-Form.
pub type PruneResult = Value;

async fn prune_chunks(
    db: &dyn Pool,
    iso_before: &str,
    low_space: bool,
    merge_only: bool,
    compress: bool,
    has_room: &(dyn Fn(f64) -> bool + Send + Sync),
) -> DbResult<PruneResult> {
    let dim = db
        .query(
            "SELECT extract(epoch FROM time_interval)::bigint AS s FROM timescaledb_information.dimensions
    WHERE hypertable_name = 'timeseries_samples' AND dimension_type = 'Time'",
            &[],
        )
        .await?;
    let interval_s = num(dim.scalar("s")).filter(|s| *s > 0.0 && s.fract() == 0.0).map(|s| s as i64);
    let Some(interval_s) = interval_s else { return Err(DbError::msg("timeseries_samples: Blocklänge unbekannt")) };
    let list = db
        .query(
            "SELECT range_start, range_end FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' AND range_end <= $1 ORDER BY range_start",
            &[json!(iso_before)],
        )
        .await?;
    let chunks: Vec<(i64, i64)> =
        list.rows.iter().filter_map(|c| Some((ts_ms(c.get("range_start"))?, ts_ms(c.get("range_end"))?))).collect();
    let range_of = |a: i64, b: i64| [json!(iso(a)), json!(iso(b))];
    let has_rows = |cond: &'static str, range: [Value; 2]| async move {
        db.query(
            &format!(
                "SELECT 1 FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2
      AND {cond} LIMIT 1"
            ),
            &range,
        )
        .await
        .map(|r| !r.rows.is_empty())
    };

    if merge_only {
        let mut merged = 0;
        for g in prune_groups(&chunks, &HashSet::new(), PRUNE_CHUNKS_PER_TX) {
            let range = range_of(g.from_ms, g.to_ms);
            if g.n < 2 || has_rows(FINE_LIVE_SQL, range.clone()).await? {
                continue;
            }
            let c = db.query("SELECT count(*) AS n FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2", &range).await?;
            let need = (num(c.scalar("n")).unwrap_or(0.0) * MERGE_BYTES_PER_ROW / 1_048_576.0).ceil();
            if !has_room(need) {
                return Ok(json!({"before": iso_before, "merged": merged, "stopped": "no_space", "needMb": need}));
            }
            rewrite_group(db, g, range.clone(), interval_s, None).await?;
            merged += g.n;
            if compress {
                compress_range(db, &range).await?;
            }
        }
        return Ok(json!({"before": iso_before, "merged": merged}));
    }

    let mut long_with_fine = HashSet::new();
    for &(a, b) in &chunks {
        if b - a >= KEEP_CHUNK_MS && has_rows(FINE_LIVE_SQL, range_of(a, b)).await? {
            long_with_fine.insert(a);
        }
    }
    let mut out = json!({"mode": if low_space { "drop_chunks_low_space" } else { "drop_chunks" }, "before": iso_before});
    if low_space {
        out["kept"] = json!(0);
    }
    for g in prune_groups(&chunks, &long_with_fine, PRUNE_CHUNKS_PER_TX) {
        let range = range_of(g.from_ms, g.to_ms);
        if (low_space || g.n < 2) && !has_rows(FINE_LIVE_SQL, range.clone()).await? {
            continue;
        }
        if low_space {
            let kept = db
                .query(
                    &format!(
                        "SELECT * FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2
        AND {KEEP_ROWS_SQL} LIMIT {}",
                        KEEP_IN_MEMORY_MAX + 1
                    ),
                    &range,
                )
                .await?
                .rows;
            if kept.len() <= KEEP_IN_MEMORY_MAX {
                // Löschen und Zurückschreiben in EINER Transaktion (V-DB P1): scheitert das Zurückschreiben
                // (z. B. Platz), wird auch das Löschen zurückgerollt — Preise und Importe bleiben erhalten.
                let n_kept = kept.len() as u64;
                let drop_range = range.clone();
                let r = in_transaction(db, move |c| {
                    Box::pin(async move {
                        c.query(DROP_RANGE_SQL, &drop_range).await?;
                        if kept.is_empty() {
                            return Ok(());
                        }
                        c.query(&format!("SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '{KEEP_CHUNK_INTERVAL}')"), &[])
                            .await?;
                        let cols: Vec<String> = kept[0].keys().cloned().collect();
                        for part in kept.chunks(1000) {
                            let values: Vec<String> = (0..part.len())
                                .map(|r| {
                                    format!(
                                        "({})",
                                        (0..cols.len()).map(|c| format!("${}", r * cols.len() + c + 1)).collect::<Vec<_>>().join(",")
                                    )
                                })
                                .collect();
                            let params: Vec<Value> = part.iter().flat_map(|row| cols.iter().map(|c| kept_param(row.get(c)))).collect();
                            c.query(
                                &format!(
                                    "INSERT INTO timeseries_samples ({}) OVERRIDING SYSTEM VALUE VALUES {}
                ON CONFLICT DO NOTHING",
                                    cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(","),
                                    values.join(",")
                                ),
                                &params,
                            )
                            .await?;
                        }
                        c.query(&format!("SELECT set_chunk_time_interval('timeseries_samples', make_interval(secs => {interval_s}))"), &[])
                            .await?;
                        Ok(())
                    })
                })
                .await;
                if let Err(e) = r {
                    out["restoreError"] = json!(e.message.chars().take(200).collect::<String>());
                    return Ok(out);
                }
                out["kept"] = json!(out["kept"].as_u64().unwrap_or(0) + n_kept);
                continue;
            }
        }
        rewrite_group(db, g, range, interval_s, Some(KEEP_ROWS_SQL)).await?;
    }
    Ok(out)
}

/// Ein gelesener Wert zurück als Parameter: JSON (meta_json) als Text, `{"$bytes"}` nie in dieser Tabelle.
fn kept_param(v: Option<&Value>) -> Value {
    match v {
        None => Value::Null,
        Some(Value::Object(_)) | Some(Value::Array(_)) => json!(v.map(Value::to_string)),
        Some(x) => x.clone(),
    }
}

/// Node `mergeSmallChunks`.
pub async fn merge_small_chunks(
    db: &dyn Pool,
    before_ms: i64,
    compress: bool,
    has_room: &(dyn Fn(f64) -> bool + Send + Sync),
) -> DbResult<PruneResult> {
    prune_chunks(db, &iso(before_ms), false, true, compress, has_room).await
}

async fn is_raw_hypertable(db: &dyn Pool) -> DbResult<bool> {
    match db.query("SELECT 1 FROM timescaledb_information.hypertables WHERE hypertable_name = 'timeseries_samples'", &[]).await {
        Ok(r) => Ok(!r.rows.is_empty()),
        Err(e) if e.code.as_deref() == Some("42P01") => Ok(false),
        Err(e) => Err(e),
    }
}

/// Node `pruneRawBefore`.
pub async fn prune_raw_before(db: &dyn Pool, before_ms: i64, timescale: bool, low_space: bool) -> DbResult<PruneResult> {
    let iso_before = iso(before_ms);
    // Der Löschweg richtet sich nach dem nachgewiesenen Hypertabellenstatus der Tabelle, nicht nach der bloßen
    // Erweiterung (V-DB P2): eine gewöhnliche Tabelle (z. B. nach fehlgeschlagener Migration 014) wird normal bereinigt.
    if timescale && is_raw_hypertable(db).await? {
        return prune_chunks(db, &iso_before, low_space, false, false, &|_| true).await;
    }
    let mut rows: u64 = 0;
    for _ in 0..200 {
        let d = db
            .query(
                &format!(
                    "DELETE FROM timeseries_samples WHERE {FINE_LIVE_SQL} AND ts_utc < $1 AND (tableoid, ctid) IN (
      SELECT tableoid, ctid FROM timeseries_samples WHERE {FINE_LIVE_SQL}
         AND ts_utc < $1 LIMIT 50000)"
                ),
                &[json!(iso_before)],
            )
            .await?;
        if d.row_count == 0 {
            break;
        }
        rows += d.row_count;
    }
    let mut vacuumed = false;
    if rows > 0 {
        vacuumed = db.query("VACUUM (ANALYZE) timeseries_samples", &[]).await.is_ok();
    }
    Ok(json!({"mode": "delete", "before": iso_before, "rows": rows, "vacuumed": vacuumed}))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn portionen_wie_node() {
        let h = 3_600_000;
        let d30 = KEEP_CHUNK_MS;
        let chunks = [(0, 6 * h), (6 * h, 12 * h), (12 * h, 12 * h + d30), (12 * h + d30, 18 * h + d30)];
        let g = prune_groups(&chunks, &HashSet::new(), 40);
        assert_eq!(g, vec![Group { from_ms: 0, to_ms: 12 * h, n: 2 }, Group { from_ms: 12 * h + d30, to_ms: 18 * h + d30, n: 1 }]);
        let fine: HashSet<i64> = [12 * h].into_iter().collect();
        assert_eq!(prune_groups(&chunks, &fine, 40), vec![Group { from_ms: 0, to_ms: 18 * h + d30, n: 4 }]);
        assert_eq!(prune_groups(&chunks[..2], &HashSet::new(), 1).len(), 2, "höchstens max je Portion");
        assert_eq!(raw_prune_cutoff(30.0, 100 * 86_400_000, Some(80 * 86_400_000)), Some(70 * 86_400_000));
        assert_eq!(raw_prune_cutoff(30.0, 100 * 86_400_000, Some(60 * 86_400_000)), Some(60 * 86_400_000));
        assert_eq!(raw_prune_cutoff(0.0, 1, Some(1)), None);
        assert_eq!(raw_prune_cutoff(30.0, 1, None), None);
    }
}
