//! Gestufte Log-Aufbewahrung – Node `services/log-retention.js` @84694cce.
//!
//! 14 Tage alles im Detail (Fehler 60 Tage), danach je Tag verdichtet: `control_write` → `control_events_15m`,
//! Fehler → `audit_error_episodes`, Routine → `audit_log_daily`; `optimizer_run_series` nach 14 Tagen auf einen Lauf
//! je Tag ausgedünnt und nach 2 Jahren gelöscht. Vom Portal quittierte Fehler nach 24 h in 15-min-Töpfe.
//! Je Lauf höchstens 5 min Arbeit. SQL wortgleich.
//!
//! Abweichung: den lokalen Kalendertag des Stichtags rechnet PostgreSQL (`AT TIME ZONE`), Node `Intl.DateTimeFormat`
//! – gleiches Ergebnis, ohne Zeitzonen-Crate.
//!
//! Abweichung A-P11-35: Vor jedem Lauf wird geprüft, ob die Uhr zu den Daten passt ([`CLOCK_PROOF_SQL`]). Sonst setzt der
//! Lauf aus und meldet `log_retention_deferred_clock`.

use crate::sql::{DbResult, Pool, Sql, iso, num};
use crate::storage_guard::{CLOCK_PROOF_FROM_DAYS, CLOCK_PROOF_TO_DAYS};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const LOG_DETAIL_DAYS: f64 = 14.0;
pub const LOG_ERROR_DETAIL_DAYS: f64 = 60.0;
pub const LOG_AGGREGATE_DAYS: f64 = 730.0;
pub const PORTAL_ERROR_RAW_HOURS: f64 = 24.0;
pub const PORTAL_ERROR_BUCKET_DAYS: f64 = 7.0;
const TIME_BUDGET_MS: i64 = 5 * 60_000;
pub const OPTIMIZER_RUN_BATCH: i64 = 5000;
pub const ERROR_EPISODE_GAP: &str = "15 minutes";

/// Node `AUDIT_ERROR_SQL` (JS-Template `'%\\_error'` = SQL `'%\_error'`).
pub const AUDIT_ERROR_SQL: &str = r"(
  event_type LIKE '%\_error' OR event_type LIKE '%\_failed'
  OR (event_type LIKE '[MQTT]%' AND severity IN ('warn', 'error', 'critical'))
  OR (event_type IN ('sungrow_watchdog_release', 'sungrow_ems_reentry', 'sungrow_ems_reentry_rate')
      AND COALESCE(payload->>'portal' = '1', false))
)";

/// Node `AUDIT_NOISE_SQL`.
pub fn audit_noise_sql() -> String {
    format!(
        r"(
  (event_type IN ('control_write', 'control_keepalive', 'control_discharge_floor',
                  'eos_forecast_bridge', 'eos_config_sync', 'eos_new_plan_detected',
                  'eos_grid_hold', 'optimizer_run')
   OR event_type LIKE '%\_ok'
   OR event_type LIKE '[MQTT]%')
  AND NOT {AUDIT_ERROR_SQL}
)"
    )
}

const DAY_RANGE: &str = "ts_utc >= ($1::date::timestamp AT TIME ZONE $2) AND ts_utc < (($1::date + 1)::timestamp AT TIME ZONE $2)";

/// Node `LOG_RETENTION_SQL`.
pub struct LogSql {
    pub oldest_control_write_day: String,
    pub aggregate_control_day: String,
    pub delete_control_day: String,
    pub oldest_audit_error_day: String,
    pub aggregate_error_day: String,
    pub delete_error_day: String,
    pub oldest_audit_noise_day: String,
    pub aggregate_audit_day: String,
    pub delete_audit_day: String,
    pub bucket_acked_errors: String,
    pub delete_acked_errors: String,
    pub drop_error_buckets: String,
    pub drop_optimizer_series: String,
}

pub fn log_sql() -> LogSql {
    let noise = audit_noise_sql();
    LogSql {
        oldest_control_write_day: "SELECT (min(ts_utc) AT TIME ZONE $1)::date::text AS day
    FROM control_events WHERE event_type = 'control_write' AND ts_utc < $2"
            .into(),
        aggregate_control_day: format!(
            "INSERT INTO control_events_15m (bucket, event_type, target, n, v_min, v_max, v_avg, v_last)
    SELECT date_bin('15 minutes', ts_utc, TIMESTAMPTZ '2000-01-01 00:00:00+00'), event_type, coalesce(target, ''),
           count(*), min(value_num), max(value_num), avg(value_num),
           (array_agg(value_num ORDER BY ts_utc DESC, id DESC))[1]
      FROM control_events
     WHERE event_type = 'control_write'
       AND {DAY_RANGE}
     GROUP BY 1, 2, 3
    ON CONFLICT DO NOTHING"
        ),
        delete_control_day: format!(
            "DELETE FROM control_events
     WHERE event_type = 'control_write'
       AND {DAY_RANGE}"
        ),
        oldest_audit_error_day: format!(
            "SELECT (min(ts_utc) AT TIME ZONE $1)::date::text AS day
    FROM audit_log WHERE {AUDIT_ERROR_SQL} AND ts_utc < $2"
        ),
        aggregate_error_day: format!(
            "WITH e AS (
      SELECT left(event_type, 200) AS et, coalesce(severity, 'error') AS sev, ts_utc, payload,
             lag(ts_utc) OVER (PARTITION BY event_type ORDER BY ts_utc, id) AS prev
        FROM audit_log
       WHERE {AUDIT_ERROR_SQL}
         AND {DAY_RANGE}
    ), g AS (
      SELECT *, sum(CASE WHEN prev IS NULL OR ts_utc - prev > interval '{ERROR_EPISODE_GAP}' THEN 1 ELSE 0 END)
                OVER (PARTITION BY et ORDER BY ts_utc) AS grp
        FROM e
    )
    INSERT INTO audit_error_episodes (event_type, first_ts, last_ts, severity, n, sample_payload)
    SELECT et, min(ts_utc), max(ts_utc), max(sev), count(*), (array_agg(payload ORDER BY ts_utc))[1]
      FROM g GROUP BY et, grp
    ON CONFLICT DO NOTHING"
        ),
        delete_error_day: format!(
            "DELETE FROM audit_log
     WHERE {AUDIT_ERROR_SQL}
       AND {DAY_RANGE}"
        ),
        oldest_audit_noise_day: format!(
            "SELECT (min(ts_utc) AT TIME ZONE $1)::date::text AS day
    FROM audit_log WHERE {noise} AND ts_utc < $2"
        ),
        aggregate_audit_day: format!(
            "INSERT INTO audit_log_daily (day, event_type, severity, n)
    SELECT $1::date, left(event_type, 200), coalesce(severity, 'info'), count(*)
      FROM audit_log
     WHERE {noise}
       AND {DAY_RANGE}
     GROUP BY 2, 3
    ON CONFLICT DO NOTHING"
        ),
        delete_audit_day: format!(
            "DELETE FROM audit_log
     WHERE {noise}
       AND {DAY_RANGE}"
        ),
        bucket_acked_errors: format!(
            "INSERT INTO audit_error_15m (bucket, event_type, severity, n, first_ts, last_ts, sample_payload)
    SELECT date_bin('15 minutes', ts_utc, TIMESTAMPTZ '2000-01-01 00:00:00+00'), left(event_type, 200),
           max(coalesce(severity, 'error')), count(*), min(ts_utc), max(ts_utc), (array_agg(payload ORDER BY ts_utc))[1]
      FROM audit_log WHERE {AUDIT_ERROR_SQL} AND ts_utc < $1 AND id <= $2
     GROUP BY 1, 2
    ON CONFLICT (bucket, event_type) DO UPDATE SET
      n = audit_error_15m.n + EXCLUDED.n,
      first_ts = least(audit_error_15m.first_ts, EXCLUDED.first_ts),
      last_ts = greatest(audit_error_15m.last_ts, EXCLUDED.last_ts)"
        ),
        delete_acked_errors: format!("DELETE FROM audit_log WHERE {AUDIT_ERROR_SQL} AND ts_utc < $1 AND id <= $2"),
        drop_error_buckets: "DELETE FROM audit_error_15m WHERE bucket < $1".into(),
        drop_optimizer_series: "DELETE FROM optimizer_run_series WHERE optimizer_run_id IN (
      SELECT id FROM optimizer_runs WHERE run_started_at < $1)"
            .into(),
    }
}

/// Beleg für die Uhr (A-P11-35): Gab es im gefragten Fenster ein Lebenszeichen der Anlage, also Messwerte, Protokoll-Einträge
/// oder Schaltbefehle? Messwerte allein genügten nicht: Ist das Gerät wochenlang nicht erreichbar, gibt es keine, während
/// sich das Protokoll mit Fehlern füllt.
pub const CLOCK_PROOF_SQL: &str = "SELECT (
      EXISTS (SELECT 1 FROM timeseries_samples_15m WHERE bucket_ts >= $1 AND bucket_ts < $2)
      OR EXISTS (SELECT 1 FROM audit_log WHERE ts_utc >= $1 AND ts_utc < $2)
      OR EXISTS (SELECT 1 FROM control_events WHERE ts_utc >= $1 AND ts_utc < $2)) AS ok";

/// Node `SERIES_RETENTION_SQL.oldestMultiRunDay`.
pub const OLDEST_MULTI_RUN_DAY_SQL: &str = "SELECT day::text AS day FROM (
      SELECT (ts_utc AT TIME ZONE $1)::date AS day
        FROM optimizer_run_series WHERE ts_utc < $2
       GROUP BY 1 HAVING count(DISTINCT optimizer_run_id) > 1
    ) x ORDER BY day LIMIT 1";

/// Node `SERIES_RETENTION_SQL.thinSeriesDay`.
pub const THIN_SERIES_DAY_SQL: &str = "WITH d AS (
      SELECT ($1::date::timestamp AT TIME ZONE $2) AS d0, (($1::date + 1)::timestamp AT TIME ZONE $2) AS d1
    ), anchor AS (
      SELECT coalesce(
        (SELECT min(ts_utc) FROM audit_log
          WHERE event_type = 'epex_dayahead_arrived' AND payload->>'date' = to_char($1::date, 'YYYY-MM-DD')) + interval '30 minutes',
        (($1::date - 1)::timestamp + time '14:30') AT TIME ZONE $2) AS a
    ), cand AS (
      SELECT s.optimizer_run_id AS id, min(r.run_started_at) AS started
        FROM optimizer_run_series s JOIN optimizer_runs r ON r.id = s.optimizer_run_id, d
       WHERE s.ts_utc >= d.d0 AND s.ts_utc < d.d1
       GROUP BY s.optimizer_run_id
    ), keep AS (
      SELECT cand.id FROM cand, anchor
       ORDER BY (cand.started >= anchor.a) DESC, cand.started ASC, cand.id ASC
       LIMIT 1
    )
    DELETE FROM optimizer_run_series s USING d
     WHERE s.ts_utc >= d.d0 AND s.ts_utc < d.d1
       AND s.optimizer_run_id <> (SELECT id FROM keep)";

/// Node `OPTIMIZER_RUN_RETENTION_SQL.deleteRunsWithoutSeries`.
pub const DELETE_RUNS_WITHOUT_SERIES_SQL: &str = "DELETE FROM optimizer_runs WHERE id IN (
      SELECT r.id FROM optimizer_runs r
       WHERE r.run_started_at < $1
         AND NOT EXISTS (SELECT 1 FROM optimizer_run_series s WHERE s.optimizer_run_id = r.id)
         AND r.id NOT IN (SELECT DISTINCT ON (optimizer) id FROM optimizer_runs
                           ORDER BY optimizer, run_started_at DESC, id DESC)
       ORDER BY r.run_started_at
       LIMIT $2)";

type Log = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Node `createLogRetention`.
pub struct LogRetention {
    db: Arc<dyn Fn() -> Option<Arc<dyn Pool>> + Send + Sync>,
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    log: Log,
    error_ack_id: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    storage_level: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    running: AtomicBool,
    full_suspended: AtomicBool,
}

fn pos(v: Option<&Value>) -> Option<f64> {
    num(v).filter(|n| *n > 0.0)
}

impl LogRetention {
    pub fn new(
        db: Arc<dyn Fn() -> Option<Arc<dyn Pool>> + Send + Sync>,
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        log: Log,
        error_ack_id: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        storage_level: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    ) -> Self {
        Self { db, cfg, log, error_ack_id, now, storage_level, running: AtomicBool::new(false), full_suspended: AtomicBool::new(false) }
    }

    /// Node `runOnce`.
    pub async fn run_once(&self) -> Value {
        if self.running.swap(true, Ordering::SeqCst) {
            return json!({"skipped": "already running"});
        }
        let out = self.run_inner().await;
        self.running.store(false, Ordering::SeqCst);
        out
    }

    async fn run_inner(&self) -> Value {
        let Some(db) = (self.db)() else { return json!({"skipped": "no database"}) };
        let cfg = (self.cfg)();
        let r = cfg.pointer("/telemetry/logRetention").cloned().unwrap_or(Value::Null);
        if r.get("mode").and_then(Value::as_str) == Some("full") {
            let lvl = (self.storage_level)();
            if !matches!(lvl.as_deref(), Some("wenig" | "kritisch")) {
                self.full_suspended.store(false, Ordering::SeqCst);
                return json!({"skipped": "full"});
            }
            if !self.full_suspended.swap(true, Ordering::SeqCst) {
                (self.log)("log_retention_full_suspended", json!({"storageLevel": lvl}));
            }
        }
        let detail_days = pos(r.get("detailDays")).unwrap_or(LOG_DETAIL_DAYS);
        let error_detail_days = detail_days.max(pos(r.get("errorDetailDays")).unwrap_or(LOG_ERROR_DETAIL_DAYS));
        let aggregate_days = detail_days.max(pos(r.get("aggregateDays")).unwrap_or(LOG_AGGREGATE_DAYS));
        let tz = cfg.get("timeZone").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("Europe/Berlin").to_string();
        let t0 = (self.now)();
        let day = 86_400_000.0;
        let cut = |days: f64| iso((t0 as f64 - days * day) as i64);
        let (detail, aggregate, error_detail) = (cut(detail_days), cut(aggregate_days), cut(error_detail_days));
        match clock_fits_log(db.as_ref(), t0).await {
            Ok(true) => {}
            Ok(false) => {
                (self.log)("log_retention_deferred_clock", json!({"now": iso(t0)}));
                return json!({"skipped": "clock"});
            }
            Err(e) => {
                (self.log)("log_retention_error", json!({"error": e.message}));
                return json!({"error": e.message});
            }
        }
        match self.work(db.as_ref(), &r, &tz, t0, &detail, &aggregate, &error_detail).await {
            Ok(out) => {
                if out["deleted"].as_u64().unwrap_or(0) > 0 {
                    (self.log)("log_retention", out.clone());
                }
                out
            }
            Err(e) => {
                (self.log)("log_retention_error", json!({"error": e.message}));
                json!({"error": e.message})
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn work(
        &self,
        db: &dyn Pool,
        r: &Value,
        tz: &str,
        t0: i64,
        detail: &str,
        aggregate: &str,
        error_detail: &str,
    ) -> DbResult<Value> {
        let sql = log_sql();
        let mut out = json!({"portalErrors": 0, "controlDays": 0, "errorDays": 0, "auditDays": 0, "optimizerRows": 0, "optimizerRuns": 0, "deleted": 0, "done": true});
        let budget_left = || (self.now)() - t0 < TIME_BUDGET_MS;
        let add = |out: &mut Value, k: &str, n: u64| out[k] = json!(out[k].as_u64().unwrap_or(0) + n);
        if let Some(ack) = (self.error_ack_id)().filter(|a| a.is_finite() && *a > 0.0) {
            let raw_cut = iso(t0 - (pos(r.get("portalErrorRawHours")).unwrap_or(PORTAL_ERROR_RAW_HOURS) * 3_600_000.0) as i64);
            let (b, d) = (sql.bucket_acked_errors.clone(), sql.delete_acked_errors.clone());
            let n = crate::sql::in_transaction(db, |c| {
                let (rc, b, d) = (raw_cut.clone(), b.clone(), d.clone());
                Box::pin(async move {
                    c.query(&b, &[json!(rc), json!(ack)]).await?;
                    Ok(c.query(&d, &[json!(rc), json!(ack)]).await?.row_count)
                })
            })
            .await?;
            add(&mut out, "portalErrors", n);
            add(&mut out, "deleted", n);
            let bucket_cut = iso(t0 - (pos(r.get("portalErrorBucketDays")).unwrap_or(PORTAL_ERROR_BUCKET_DAYS) * 86_400_000.0) as i64);
            let n = db.query(&sql.drop_error_buckets, &[json!(bucket_cut)]).await?.row_count;
            add(&mut out, "deleted", n);
        }
        let plans: [(&str, &str, &str, &str, &str); 3] = [
            (&sql.oldest_control_write_day, &sql.aggregate_control_day, &sql.delete_control_day, "controlDays", detail),
            (&sql.oldest_audit_error_day, &sql.aggregate_error_day, &sql.delete_error_day, "errorDays", error_detail),
            (&sql.oldest_audit_noise_day, &sql.aggregate_audit_day, &sql.delete_audit_day, "auditDays", detail),
        ];
        for (oldest_q, agg_q, del_q, key, cut) in plans {
            let cut_day = local_day(db, cut, tz).await?;
            let mut previous: Option<String> = None;
            while budget_left() {
                let oldest = db.query(oldest_q, &[json!(tz), json!(cut)]).await?.scalar("day").and_then(Value::as_str).map(str::to_string);
                let Some(oldest) = oldest else { break };
                if oldest >= cut_day {
                    break;
                }
                if previous.as_deref() == Some(&oldest) {
                    (self.log)("log_retention_stuck", json!({"day": oldest}));
                    break;
                }
                previous = Some(oldest.clone());
                db.query(agg_q, &[json!(oldest), json!(tz)]).await?;
                let n = db.query(del_q, &[json!(oldest), json!(tz)]).await?.row_count;
                add(&mut out, "deleted", n);
                add(&mut out, key, 1);
            }
        }
        let detail_day = local_day(db, detail, tz).await?;
        let mut prev_series: Option<String> = None;
        while budget_left() {
            let day = db
                .query(OLDEST_MULTI_RUN_DAY_SQL, &[json!(tz), json!(detail)])
                .await?
                .scalar("day")
                .and_then(Value::as_str)
                .map(str::to_string);
            let Some(day) = day else { break };
            if day >= detail_day {
                break;
            }
            if prev_series.as_deref() == Some(&day) {
                (self.log)("log_retention_stuck", json!({"day": day, "table": "optimizer_run_series"}));
                break;
            }
            prev_series = Some(day.clone());
            let n = db.query(THIN_SERIES_DAY_SQL, &[json!(day), json!(tz)]).await?.row_count;
            add(&mut out, "optimizerRows", n);
            add(&mut out, "deleted", n);
        }
        if budget_left() {
            let n = db.query(&sql.drop_optimizer_series, &[json!(aggregate)]).await?.row_count;
            add(&mut out, "deleted", n);
        }
        while budget_left() {
            let n = db.query(DELETE_RUNS_WITHOUT_SERIES_SQL, &[json!(detail), json!(OPTIMIZER_RUN_BATCH)]).await?.row_count;
            add(&mut out, "optimizerRuns", n);
            add(&mut out, "deleted", n);
            if n == 0 {
                break;
            }
        }
        out["done"] = json!(budget_left());
        Ok(out)
    }
}

/// Passt die Uhr zu den Daten? Alles hier verdichtet und löscht nach Alter („jetzt“ minus N Tage). Springt die Uhr vor, sähe
/// das ganze Protokoll uralt aus. Gearbeitet wird deshalb nur, wenn es zu „jetzt“ auch ein Lebenszeichen von vor gut einer
/// Woche gibt (A-P11-35, dasselbe Fenster wie beim Speicherwächter).
async fn clock_fits_log(db: &dyn Sql, now: i64) -> DbResult<bool> {
    let at = |days: i64| json!(iso(now - days * 86_400_000));
    let r = db.query(CLOCK_PROOF_SQL, &[at(CLOCK_PROOF_FROM_DAYS), at(CLOCK_PROOF_TO_DAYS)]).await?;
    Ok(r.scalar("ok").and_then(Value::as_bool).unwrap_or(false))
}

/// Lokaler Kalendertag (`YYYY-MM-DD`) eines Zeitpunkts in `tz` (Node `Intl.DateTimeFormat('en-CA', {timeZone})`).
async fn local_day(db: &dyn Sql, iso_ts: &str, tz: &str) -> DbResult<String> {
    let r = db.query("SELECT (($1::timestamptz) AT TIME ZONE $2)::date::text AS day", &[json!(iso_ts), json!(tz)]).await?;
    Ok(r.scalar("day").and_then(Value::as_str).unwrap_or_default().to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// SQL wortgleich zu Node (Prüfsumme über `LOG_RETENTION_SQL` + `SERIES_RETENTION_SQL` + `OPTIMIZER_RUN_RETENTION_SQL`,
    /// mit Node 22 aus 84694cce erzeugt: `JSON.stringify([LOG_RETENTION_SQL, SERIES_RETENTION_SQL, OPTIMIZER_RUN_RETENTION_SQL])`).
    #[test]
    fn sql_wortgleich() {
        let s = log_sql();
        let a = json!({
            "oldestControlWriteDay": s.oldest_control_write_day, "aggregateControlDay": s.aggregate_control_day,
            "deleteControlDay": s.delete_control_day, "oldestAuditErrorDay": s.oldest_audit_error_day,
            "aggregateErrorDay": s.aggregate_error_day, "deleteErrorDay": s.delete_error_day,
            "oldestAuditNoiseDay": s.oldest_audit_noise_day, "aggregateAuditDay": s.aggregate_audit_day,
            "deleteAuditDay": s.delete_audit_day, "bucketAckedErrors": s.bucket_acked_errors,
            "deleteAckedErrors": s.delete_acked_errors, "dropErrorBuckets": s.drop_error_buckets,
            "dropOptimizerSeries": s.drop_optimizer_series,
        });
        let b = json!({"oldestMultiRunDay": OLDEST_MULTI_RUN_DAY_SQL, "thinSeriesDay": THIN_SERIES_DAY_SQL});
        let c = json!({"deleteRunsWithoutSeries": DELETE_RUNS_WITHOUT_SERIES_SQL});
        let want: Value = serde_json::from_str(include_str!("../sql/log-retention-sql.json")).expect("json");
        assert_eq!(json!([a, b, c]), want);
    }
}
