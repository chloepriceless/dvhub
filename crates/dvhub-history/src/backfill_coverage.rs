//! Abdeckung der eigenen 15-min-Werte für den Altbestand aus den Rohwerten nachrechnen – Node
//! `services/history-backfill/coverage.js` @84694cce (T14, Christin 24.11.2026).
//!
//! Seit 1.0.10 trägt jede eigene Viertelstunde (`energy_slots_15m`, `local_live`) in `meta_json` ihre Abdeckung
//! `{coverageS, samples, maxResS}`; ältere Zeilen haben keine, für sie gilt „VRM vor lokal“. Der Job rechnet die Abdeckung
//! aus den ZEITSTEMPELN der Rohwerte nach und bestätigt jeden Slot gegen den VRM-Import und die eigene Energiebilanz
//! (Vermerk `coverageBackfill`: `raw` / `vrm-mismatch` / `unverified`). Eigene Werte gehen nur vor, wenn bestätigt.
//!
//! Portionsweise und wiederaufnehmbar: je Lauf höchstens ein UTC-Tag (ein UPDATE, nur in Zeilen ohne Abdeckung und ohne
//! Vermerk), danach mindestens das Zehnfache der Laufzeit Pause (kleine Boards); nach dem letzten Tag erst nach 24 h
//! wieder ein Kontroll-Scan. Gleiche SQL-Texte, Parameter und Grenzen wie Node; jede Abfrage in einer Transaktion mit
//! `statement_timeout` ([`HISTORY_STATEMENT_TIMEOUT_MS`], Abweichung P12 Nr. 3 – Node setzt keins).
//!
//! Läuft über [`CoverageBackfill::run_once`] (Takt und Verdrahtung in `service.rs`); das Ergebnis hat die Form der
//! Node-Rückgabe (`{day, updated, remaining}`, `{done: true}`, `{skipped: …}`, `{error}`).

use crate::efficiency_daily::PushLog;
use crate::pg::{DbResult, Pool, Rows};
use crate::store::{HISTORY_STATEMENT_TIMEOUT_MS, MATERIALIZED_ENERGY_SERIES};
use dvhub_types::jsdate::{date_parse, iso};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub const DAY_MS: i64 = 86_400_000;
/// `LOCAL_SAMPLE_MAX_GAP_SECONDS` (energy-source-rule.js).
const GAP_S: i64 = 90;
/// `SLOT_SECONDS`.
const SLOT_S: i64 = 900;

/// Vergleichsreihen mit dem VRM-Import je Slot.
pub const COVERAGE_CHECK_SERIES: [&str; 4] = ["grid_import_w", "grid_export_w", "pv_total_w", "load_power_w"];
pub const COVERAGE_AGREE_ABS_KWH: f64 = 0.02;
pub const COVERAGE_AGREE_REL: f64 = 0.05;
/// Mindestens ein Vergleichspaar so groß.
pub const COVERAGE_INFORMATIVE_KWH: f64 = 0.05;
pub const COVERAGE_BALANCE_MIN_KWH: f64 = -0.02;
pub const COVERAGE_BALANCE_MAX_KWH: f64 = 0.06;
pub const COVERAGE_BALANCE_MAX_REL: f64 = 0.15;
/// Abstand bis Auflösung + so viel zählt ganz.
pub const COVERAGE_SPACING_SLACK_S: f64 = 1.5;
/// Nach dem letzten offenen Tag erst so spät wieder suchen (24 h).
pub const COVERAGE_RESCAN_MS: i64 = 24 * 3_600_000;
/// Nach einem Tag mindestens das Zehnfache seiner Laufzeit Pause.
pub const COVERAGE_PAUSE_FACTOR: i64 = 10;

pub const OPEN_DAYS_SQL: &str = r#"
SELECT DISTINCT to_char(date_trunc('day', slot_start_utc AT TIME ZONE 'UTC'), 'YYYY-MM-DD') AS day
FROM energy_slots_15m
WHERE source_kind = 'local_live'
  AND (nullif(meta_json::text, '')::jsonb ->> 'coverageS') IS NULL
  AND (nullif(meta_json::text, '')::jsonb ->> 'coverageBackfill') IS NULL
ORDER BY 1 DESC"#;

pub const META_TYPE_SQL: &str = r#"
SELECT data_type FROM information_schema.columns
WHERE table_name = 'energy_slots_15m' AND column_name = 'meta_json'
ORDER BY (table_schema = current_schema()) DESC
LIMIT 1"#;

const UPDATE_SQL_TEMPLATE: &str = r#"
WITH raw AS (
  SELECT series_key, ts_utc,
         coalesce(meta_json::text, '') ~ '"stale"\s*:\s*true' AS stale,
         resolution_seconds::float8 AS res,
         extract(epoch FROM ts_utc - lag(ts_utc) OVER (PARTITION BY series_key ORDER BY ts_utc))::float8 AS dt
  FROM timeseries_samples
  WHERE scope = 'live' AND source = 'local_poll'
    AND ts_utc >= $1::timestamptz - interval '@GAP30@ seconds' AND ts_utc < $2::timestamptz
    AND series_key = ANY($6::text[])
),
cov AS (
  SELECT to_timestamp(floor(extract(epoch FROM ts_utc) / @SLOT@) * @SLOT@) AS slot,
         series_key,
         sum(CASE
               WHEN stale OR dt IS NULL OR dt <= 0 THEN 0
               WHEN dt <= coalesce(res, 0) + @SLACK@ AND dt <= @GAP@ THEN dt
               ELSE least(greatest(coalesce(res, 0), 0), dt, @GAP@)
             END)::float8 AS cov,
         count(*)::int AS n,
         coalesce(max(dt), 0)::float8 AS maxres
  FROM raw
  WHERE ts_utc >= $1::timestamptz
  GROUP BY 1, 2
),
lraw AS (
  -- Gemessene Last der Haupt-GX (load_measured_w, seit 25.10.2026 nur mit zweiter
  -- GX geschrieben): polling.js kappt Last − Akku 2 bei 0, das lässt sich aus den
  -- Viertelstunden nicht zurückrechnen (Codex 2cd5234d). Je Probe die gemessene,
  -- sonst Last + Akku-2-Laden − Akku-2-Entladen (wie EFFICIENCY_SAMPLES_CTE).
  SELECT ts_utc,
         max(value_num) FILTER (WHERE series_key = 'load_measured_w') AS lm,
         max(value_num) FILTER (WHERE series_key = 'load_power_w') AS lp,
         coalesce(max(value_num) FILTER (WHERE series_key = 'second_battery_charge_w'), 0) AS c2,
         coalesce(max(value_num) FILTER (WHERE series_key = 'second_battery_discharge_w'), 0) AS d2,
         max(resolution_seconds) FILTER (WHERE series_key IN ('load_measured_w', 'load_power_w')) AS res
  FROM timeseries_samples
  WHERE scope = 'live' AND source = 'local_poll'
    AND ts_utc >= $1::timestamptz AND ts_utc < $2::timestamptz
    AND series_key IN ('load_measured_w', 'load_power_w', 'second_battery_charge_w', 'second_battery_discharge_w')
  GROUP BY ts_utc
),
lmain AS (
  SELECT to_timestamp(floor(extract(epoch FROM ts_utc) / @SLOT@) * @SLOT@) AS slot,
         sum(coalesce(lm, lp + c2 - d2) * least(res, @SLOT@)) / 3600000.0 AS kwh
  FROM lraw
  WHERE res > 0 AND coalesce(lm, lp) IS NOT NULL
  GROUP BY 1
  HAVING count(lm) > 0
),
bal AS (
  SELECT slot_start_utc AS slot,
         coalesce(max(value_num) FILTER (WHERE series_key = 'pv_total_w'), 0) AS pv,
         coalesce(max(value_num) FILTER (WHERE series_key = 'grid_import_w'), 0) AS gi,
         coalesce(max(value_num) FILTER (WHERE series_key = 'grid_export_w'), 0) AS ge,
         coalesce(max(value_num) FILTER (WHERE series_key = 'load_power_w'), 0) AS ld,
         coalesce(max(value_num) FILTER (WHERE series_key = 'battery_charge_w'), 0) AS ch,
         coalesce(max(value_num) FILTER (WHERE series_key = 'battery_discharge_w'), 0) AS dis,
         coalesce(max(value_num) FILTER (WHERE series_key = 'second_battery_charge_w'), 0) AS ch2,
         coalesce(max(value_num) FILTER (WHERE series_key = 'second_battery_discharge_w'), 0) AS dis2
  FROM energy_slots_15m
  WHERE source_kind = 'local_live'
    AND slot_start_utc >= $1::timestamptz AND slot_start_utc < $2::timestamptz
  GROUP BY 1
),
bal2 AS (
  -- Last der Haupt-GX: aus load_measured_w, sonst aus dem Slot zurückgerechnet.
  SELECT b.*, coalesce(m.kwh, b.ld + b.ch2 - b.dis2) AS ldm
  FROM bal b LEFT JOIN lmain m ON m.slot = b.slot
),
pairs AS (
  -- Hausverbrauch: polling.js zieht Akku 2 (zweite GX) von der Last ab, der VRM-Import
  -- der Haupt-GX nicht — verglichen wird die gemessene Last der Haupt-GX
  -- (wie EFFICIENCY_SAMPLES_CTE: Last + Akku-2-Laden − Akku-2-Entladen).
  SELECT l.slot_start_utc AS slot,
         count(*)::int AS n,
         bool_and(abs(lv.v - r.value_num) <= greatest($3::float8, $4::float8 * greatest(abs(lv.v), abs(r.value_num)))) AS within,
         max(greatest(abs(lv.v), abs(r.value_num))) AS biggest
  FROM energy_slots_15m l
  JOIN energy_slots_15m r
    ON r.slot_start_utc = l.slot_start_utc AND r.series_key = l.series_key AND r.source_kind = 'vrm_import'
  JOIN bal2 b ON b.slot = l.slot_start_utc
  CROSS JOIN LATERAL (SELECT CASE WHEN l.series_key = 'load_power_w' THEN b.ldm ELSE l.value_num END AS v) lv
  WHERE l.source_kind = 'local_live'
    AND l.slot_start_utc >= $1::timestamptz AND l.slot_start_utc < $2::timestamptz
    AND l.series_key = ANY($5::text[])
    AND l.value_num IS NOT NULL AND r.value_num IS NOT NULL
  GROUP BY 1
),
chk AS (
  -- Bilanz (Wandlerverlust der Haupt-GX); Spielraum wächst mit Akku-Durchsatz und PV
  -- (DC-PV wird gewandelt) — Codex b7eefc4a; Prod: 99,9 % der vollständigen Slots.
  -- Mit der Last der Haupt-GX (sie enthält Akku 2 schon, dessen AC-Seite).
  SELECT p.slot,
         p.within AND p.biggest >= $7::float8
           AND (b.pv + b.gi - b.ge - b.ldm - b.ch + b.dis) >= $8::float8
           AND (b.pv + b.gi - b.ge - b.ldm - b.ch + b.dis)
               <= $9::float8 + $10::float8 * (b.ch + b.dis + b.pv) AS agrees
  FROM pairs p JOIN bal2 b ON b.slot = p.slot
),
x AS (
  SELECT e2.id, coalesce(c.cov, 0) AS cov, coalesce(c.n, 0) AS n, coalesce(c.maxres, 0) AS maxres,
         coalesce(k.agrees, false) AS agrees, (k.slot IS NOT NULL) AS checked
  FROM energy_slots_15m e2
  LEFT JOIN cov c ON c.slot = e2.slot_start_utc AND c.series_key = e2.series_key
  LEFT JOIN chk k ON k.slot = e2.slot_start_utc
  WHERE e2.source_kind = 'local_live'
    AND e2.slot_start_utc >= $1::timestamptz AND e2.slot_start_utc < $2::timestamptz
    AND (nullif(e2.meta_json::text, '')::jsonb ->> 'coverageS') IS NULL
    AND (nullif(e2.meta_json::text, '')::jsonb ->> 'coverageBackfill') IS NULL
)
UPDATE energy_slots_15m e
SET meta_json = @ASSIGN@, updated_at = now()
FROM x
WHERE e.id = x.id"#;

/// `coverageUpdateSql(metaType)`: UPDATE für einen UTC-Tag `[$1, $2)`; `meta_type` `"jsonb"` oder `"text"`.
pub fn coverage_update_sql(meta_type: &str) -> String {
    let merged = "coalesce(nullif(e.meta_json::text, ''), '{}')::jsonb
      || CASE
           WHEN x.agrees THEN jsonb_build_object('coverageS', x.cov, 'samples', x.n, 'maxResS', x.maxres, 'coverageBackfill', 'raw')
           WHEN x.checked THEN jsonb_build_object('coverageBackfill', 'vrm-mismatch')
           ELSE jsonb_build_object('coverageBackfill', 'unverified')
         END";
    let assign = if meta_type == "jsonb" { format!("({merged})") } else { format!("({merged})::text") };
    UPDATE_SQL_TEMPLATE
        .replace("@GAP30@", &(GAP_S + 30).to_string())
        .replace("@SLOT@", &SLOT_S.to_string())
        .replace("@SLACK@", &COVERAGE_SPACING_SLACK_S.to_string())
        .replace("@GAP@", &GAP_S.to_string())
        .replace("@ASSIGN@", &assign)
}

/// `COVERAGE_UPDATE_PARAMS(from, to)`.
pub fn coverage_update_params(from: &str, to: &str) -> Vec<Value> {
    vec![
        json!(from),
        json!(to),
        json!(COVERAGE_AGREE_ABS_KWH),
        json!(COVERAGE_AGREE_REL),
        json!(COVERAGE_CHECK_SERIES),
        json!(MATERIALIZED_ENERGY_SERIES),
        json!(COVERAGE_INFORMATIVE_KWH),
        json!(COVERAGE_BALANCE_MIN_KWH),
        json!(COVERAGE_BALANCE_MAX_KWH),
        json!(COVERAGE_BALANCE_MAX_REL),
    ]
}

/// Eine Abfrage in einer Transaktion mit Zeitlimit; `row_count` ist bei UPDATE/INSERT die Zahl der Zeilen (`pg`
/// `rowCount`).
pub(crate) async fn timed_rows(db: &dyn Pool, sql: &str, params: &[Value]) -> DbResult<Rows> {
    let c = db.connect_sql().await?;
    c.batch(&format!("BEGIN; SET LOCAL statement_timeout = {HISTORY_STATEMENT_TIMEOUT_MS}")).await?;
    match c.query(sql, params).await {
        Ok(r) => {
            c.batch("COMMIT").await?;
            Ok(r)
        }
        Err(e) => {
            let _ = c.batch("ROLLBACK").await;
            Err(e)
        }
    }
}

/// `String(r.day).slice(0, 10)`.
pub(crate) fn day_of(r: &crate::pg::Row) -> String {
    match r.get("day") {
        Some(Value::String(s)) => s.chars().take(10).collect(),
        Some(Value::Null) | None => "undefined".chars().take(10).collect(),
        Some(v) => v.to_string().chars().take(10).collect(),
    }
}

/// Sperre gegen gleichzeitige Läufe (`running`); gibt beim Verlassen frei.
pub(crate) struct Running<'a>(&'a AtomicBool);
impl<'a> Running<'a> {
    pub(crate) fn take(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Self(flag))
    }
}
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// `new Date(Date.parse(`${day}T00:00:00.000Z`) + DAY_MS).toISOString()` → (von, bis).
pub(crate) fn day_bounds(day: &str) -> Result<(String, String), String> {
    let from = format!("{day}T00:00:00.000Z");
    let ms = date_parse(&from).ok_or_else(|| "Invalid time value".to_string())?;
    Ok((from, iso(ms + DAY_MS)))
}

#[derive(Default)]
struct State {
    /// Offene Tage, neueste zuerst.
    queue: Option<std::collections::VecDeque<String>>,
    meta_type: Option<&'static str>,
    /// Letzter Kontroll-Scan ohne offene Tage.
    done_at: Option<i64>,
    /// Ein ganzer Durchgang über die offenen Tage ist gelaufen (die Platz-Wache wartet darauf).
    pass_done: bool,
    /// Frühester nächster Tag.
    pause_until: i64,
}

/// `createCoverageBackfill({ getDb, pushLog, onDayUpdated, now })`.
#[derive(Default)]
pub struct CoverageBackfill {
    running: AtomicBool,
    state: Mutex<State>,
}

impl CoverageBackfill {
    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `isDone()`: nichts mehr offen, oder ein ganzer Durchgang gelaufen (Tage, die offen bleiben – z. B. ohne passenden
    /// VRM-Vergleich –, sperren die Aufbewahrung nicht für immer).
    pub fn is_done(&self) -> bool {
        let s = self.st();
        s.done_at.is_some() || s.pass_done
    }

    /// `runOnce()`: ein Lauf = höchstens ein Tag. `now` liefert die Uhr (ms), `on_day_updated(from)` verwirft den
    /// Prüfwert-Speicher der Historie (Node `noteHistoryRangeChanged`).
    pub async fn run_once(
        &self,
        db: Option<&dyn Pool>,
        now: &(dyn Fn() -> i64 + Sync),
        log: &PushLog<'_>,
        on_day_updated: &(dyn Fn(&str) + Sync),
    ) -> Value {
        if self.running.load(Ordering::SeqCst) {
            return json!({ "skipped": "already running" });
        }
        let Some(db) = db else { return json!({ "skipped": "no database" }) };
        let Some(_run) = Running::take(&self.running) else { return json!({ "skipped": "already running" }) };
        {
            let s = self.st();
            if s.done_at.is_some_and(|d| now() - d < COVERAGE_RESCAN_MS) {
                return json!({ "skipped": "done" });
            }
            if now() < s.pause_until {
                return json!({ "skipped": "pause" });
            }
        }
        let started_at = now();
        match self.step(db, now, log, on_day_updated, started_at).await {
            Ok(v) => v,
            Err(e) => {
                // Beim nächsten Lauf neu einlesen (wiederaufnehmbar über die Datenbank).
                self.st().queue = None;
                log("history_coverage_backfill_error", json!({ "error": e }));
                json!({ "error": e })
            }
        }
    }

    async fn step(
        &self,
        db: &dyn Pool,
        now: &(dyn Fn() -> i64 + Sync),
        log: &PushLog<'_>,
        on_day_updated: &(dyn Fn(&str) + Sync),
        started_at: i64,
    ) -> Result<Value, String> {
        let known = self.st().meta_type;
        let meta_type = match known {
            Some(t) => t,
            None => {
                let t = timed_rows(db, META_TYPE_SQL, &[]).await.map_err(|e| e.to_string())?;
                let dt = t.rows.first().and_then(|r| r.get("data_type")).filter(|v| dvhub_config::js::truthy(Some(v)));
                let dt = dt.map_or_else(|| "text".to_string(), |v| dvhub_config::js::to_js_string(Some(v)));
                let kind = if dt.to_lowercase() == "jsonb" { "jsonb" } else { "text" };
                self.st().meta_type = Some(kind);
                kind
            }
        };
        let need_scan = self.st().queue.as_ref().is_none_or(std::collections::VecDeque::is_empty);
        if need_scan {
            let open = timed_rows(db, OPEN_DAYS_SQL, &[]).await.map_err(|e| e.to_string())?;
            let queue: std::collections::VecDeque<String> = open.rows.iter().map(day_of).collect();
            let empty = queue.is_empty();
            {
                let mut s = self.st();
                s.queue = Some(queue);
                if empty {
                    s.done_at = Some(now());
                } else {
                    s.done_at = None;
                }
            }
            if empty {
                log("history_coverage_backfill_done", json!({}));
                return Ok(json!({ "done": true }));
            }
        }
        let day = self.st().queue.as_mut().and_then(std::collections::VecDeque::pop_front).unwrap_or_default();
        let (from, to) = day_bounds(&day)?;
        let res = timed_rows(db, &coverage_update_sql(meta_type), &coverage_update_params(&from, &to)).await.map_err(|e| e.to_string())?;
        let updated = res.row_count;
        let remaining = {
            let mut s = self.st();
            let remaining = s.queue.as_ref().map_or(0, std::collections::VecDeque::len);
            if remaining == 0 {
                s.pass_done = true;
            }
            s.pause_until = now() + (now() - started_at) * COVERAGE_PAUSE_FACTOR;
            remaining
        };
        // Prüfwert-Speicher der Historie verwerfen (sonst bis zu 6 h alte Quellwahl).
        if updated > 0 {
            on_day_updated(&from);
        }
        log("history_coverage_backfill", json!({ "day": day, "updated": updated, "remaining": remaining }));
        Ok(json!({ "day": day, "updated": updated, "remaining": remaining }))
    }
}
