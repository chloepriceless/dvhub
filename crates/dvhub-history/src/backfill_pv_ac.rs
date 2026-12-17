//! AC-PV (`pv_ac_w`) der eigenen Viertelstunden vor dem 24.11.2026 aus den Rohwerten nachtragen – Node
//! `services/history-backfill/pv-ac.js` @84694cce (Christin 24.11.2026, Nebenbefund T12).
//!
//! Die Historie liest `pvAcKwh` aus der Reihe `pv_ac_w`; die Live-Telemetrie schrieb sie bis 24.11.2026 nie. Energie je
//! Slot = Σ max(PV gesamt − DC-PV, 0) × min(Auflösung, 900 s) aus denselben Proben wie der Live-Pfad. Der Vermerk
//! (Abdeckung) kommt von der `pv_total_w`-Zeile des Slots.
//!
//! Portionsweise wie [`crate::backfill_coverage`]: je Lauf ein UTC-Tag (ein INSERT), nur Tage ab den ersten eigenen
//! Rohwerten und nur abgeschlossene (vor gestern), Pause = zehnfache Laufzeit; erst wenn die Abdeckungs-Nachrechnung den
//! Tag abgeschlossen hat; nur Slots, deren Rohwerte noch zum gespeicherten `pv_total_w` passen (±2 %, mind. 0,005 kWh);
//! idempotent (`ON CONFLICT DO NOTHING`); ein Tag gilt erst nach erfolgreichem INSERT als bearbeitet und wird bis zum
//! Neustart nicht wiederholt.

use crate::backfill_coverage::{COVERAGE_PAUSE_FACTOR, COVERAGE_RESCAN_MS, DAY_MS, Running, day_bounds, day_of, timed_rows};
use crate::efficiency_daily::PushLog;
use crate::pg::Pool;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub const PV_AC_FIRST_RAW_SQL: &str = r#"
SELECT to_char(min(ts_utc) AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS first_day
FROM timeseries_samples
WHERE series_key = 'pv_total_w' AND scope = 'live' AND source = 'local_poll'"#;

/// `$1` erster Rohdaten-Tag, `$2` Grenze (exklusiv).
pub const PV_AC_OPEN_DAYS_SQL: &str = r#"
SELECT day FROM (
  SELECT to_char(date_trunc('day', t.slot_start_utc AT TIME ZONE 'UTC'), 'YYYY-MM-DD') AS day,
         bool_and((m.j ->> 'coverageS') IS NOT NULL OR (m.j ->> 'coverageBackfill') IS NOT NULL) AS finalized,
         bool_or(NOT EXISTS (
           SELECT 1 FROM energy_slots_15m a
           WHERE a.slot_start_utc = t.slot_start_utc AND a.series_key = 'pv_ac_w' AND a.source_kind = 'local_live')) AS open
  FROM energy_slots_15m t
  CROSS JOIN LATERAL (SELECT nullif(t.meta_json::text, '')::jsonb AS j) m
  WHERE t.source_kind = 'local_live' AND t.series_key = 'pv_total_w'
    AND t.slot_start_utc >= $1::timestamptz AND t.slot_start_utc < $2::timestamptz
  GROUP BY 1
) d
WHERE finalized AND open
ORDER BY day DESC"#;

/// `$1`/`$2` UTC-Tag `[von, bis)`.
pub const PV_AC_INSERT_SQL: &str = r#"
WITH s AS (
  SELECT ts_utc,
         max(value_num) FILTER (WHERE series_key = 'pv_total_w') AS ptot,
         coalesce(max(value_num) FILTER (WHERE series_key = 'pv_dc_w'), 0) AS pdc,
         max(resolution_seconds) FILTER (WHERE series_key = 'pv_total_w') AS res
  FROM timeseries_samples
  WHERE scope = 'live' AND source = 'local_poll'
    AND ts_utc >= $1::timestamptz AND ts_utc < $2::timestamptz
    AND series_key IN ('pv_total_w', 'pv_dc_w')
  GROUP BY ts_utc
),
e AS (
  SELECT to_timestamp(floor(extract(epoch FROM ts_utc) / 900) * 900) AS slot,
         sum(greatest(ptot - pdc, 0) * least(res, 900)) / 3600000.0 AS kwh,
         sum(ptot * least(res, 900)) / 3600000.0 AS ptot_kwh
  FROM s
  WHERE ptot IS NOT NULL AND res > 0
  GROUP BY 1
)
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json)
SELECT e.slot, 'pv_ac_w', 'local_live', 'raw_derived', e.kwh, 'kWh', t.meta_json
FROM e
JOIN energy_slots_15m t
  ON t.slot_start_utc = e.slot AND t.series_key = 'pv_total_w' AND t.source_kind = 'local_live'
WHERE abs(e.ptot_kwh - coalesce(t.value_num, 0)) <= greatest(0.005, 0.02 * abs(coalesce(t.value_num, 0)))
  AND ((nullif(t.meta_json::text, '')::jsonb ->> 'coverageS') IS NOT NULL
    OR (nullif(t.meta_json::text, '')::jsonb ->> 'coverageBackfill') IS NOT NULL)
ON CONFLICT (slot_start_utc, series_key, source_kind) DO NOTHING"#;

#[derive(Default)]
struct State {
    queue: Option<VecDeque<String>>,
    first_day: Option<String>,
    done_at: Option<i64>,
    /// Ein ganzer Durchgang nach fertiger Vorstufe ist gelaufen (die Platz-Wache wartet darauf).
    pass_done: bool,
    /// Der aktuelle Scan begann mit fertiger Vorstufe.
    scan_after_upstream: bool,
    pause_until: i64,
    processed: HashSet<String>,
}

/// `createPvAcBackfill({ getDb, pushLog, onDayUpdated, now, upstreamDone })`.
#[derive(Default)]
pub struct PvAcBackfill {
    running: AtomicBool,
    state: Mutex<State>,
}

impl PvAcBackfill {
    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `isDone()`.
    pub fn is_done(&self) -> bool {
        let s = self.st();
        s.done_at.is_some() || s.pass_done
    }

    /// `runOnce()`. `upstream_done`: ist die Abdeckungs-Nachrechnung fertig? Offen sind hier nur Tage, die sie schon
    /// abgedeckt hat – solange sie läuft, gilt dieser Nachtrag nicht als fertig, und ein leerer Scan pausiert nicht 24 h.
    pub async fn run_once(
        &self,
        db: Option<&dyn Pool>,
        now: &(dyn Fn() -> i64 + Sync),
        log: &PushLog<'_>,
        on_day_updated: &(dyn Fn(&str) + Sync),
        upstream_done: &(dyn Fn() -> bool + Sync),
    ) -> Value {
        if self.running.load(Ordering::SeqCst) {
            return json!({ "skipped": "already running" });
        }
        let Some(db) = db else { return json!({ "skipped": "no database" }) };
        {
            let s = self.st();
            if s.done_at.is_some_and(|d| now() - d < COVERAGE_RESCAN_MS) {
                return json!({ "skipped": "done" });
            }
            if now() < s.pause_until {
                return json!({ "skipped": "pause" });
            }
        }
        let Some(_run) = Running::take(&self.running) else { return json!({ "skipped": "already running" }) };
        let started_at = now();
        match self.step(db, now, log, on_day_updated, upstream_done, started_at).await {
            Ok(v) => v,
            Err(e) => {
                self.st().queue = None;
                log("history_pv_ac_backfill_error", json!({ "error": e }));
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
        upstream_done: &(dyn Fn() -> bool + Sync),
        started_at: i64,
    ) -> Result<Value, String> {
        let first_known = self.st().first_day.clone();
        let first_day = match first_known {
            Some(d) => d,
            None => {
                let f = timed_rows(db, PV_AC_FIRST_RAW_SQL, &[]).await.map_err(|e| e.to_string())?;
                // `f.rows?.[0]?.first_day || null`
                let d = f.rows.first().and_then(|r| r.get("first_day")).filter(|v| dvhub_config::js::truthy(Some(v)));
                let Some(d) = d else {
                    self.st().done_at = Some(now());
                    return Ok(json!({ "done": true }));
                };
                let d = dvhub_config::js::to_js_string(Some(d));
                self.st().first_day = Some(d.clone());
                d
            }
        };
        let need_scan = self.st().queue.as_ref().is_none_or(VecDeque::is_empty);
        if need_scan {
            // Nur abgeschlossene Tage: vor gestern (UTC).
            let limit = dvhub_types::jsdate::iso(now().div_euclid(DAY_MS) * DAY_MS - DAY_MS);
            // Vorstufe VOR der Abfrage festhalten: wird sie während des Scans fertig, fehlt ihm womöglich der zuletzt
            // abgedeckte Tag – dann zählt erst der nächste Scan.
            let upstream = upstream_done();
            self.st().scan_after_upstream = upstream;
            let open = timed_rows(db, PV_AC_OPEN_DAYS_SQL, &[json!(format!("{first_day}T00:00:00.000Z")), json!(limit)])
                .await
                .map_err(|e| e.to_string())?;
            let queue: VecDeque<String> = {
                let s = self.st();
                open.rows.iter().map(day_of).filter(|d| !s.processed.contains(d)).collect()
            };
            let empty = queue.is_empty();
            self.st().queue = Some(queue);
            if empty {
                if !upstream {
                    return Ok(json!({ "waiting": "coverage" }));
                }
                {
                    let mut s = self.st();
                    s.done_at = Some(now());
                    s.pass_done = true;
                }
                log("history_pv_ac_backfill_done", json!({}));
                return Ok(json!({ "done": true }));
            }
            self.st().done_at = None;
        }
        let day = self.st().queue.as_mut().and_then(VecDeque::pop_front).unwrap_or_default();
        let (from, to) = day_bounds(&day)?;
        let res = timed_rows(db, PV_AC_INSERT_SQL, &[json!(from), json!(to)]).await.map_err(|e| e.to_string())?;
        let inserted = res.row_count;
        let remaining = {
            let mut s = self.st();
            // Erst nach Erfolg.
            s.processed.insert(day.clone());
            let remaining = s.queue.as_ref().map_or(0, VecDeque::len);
            if remaining == 0 && s.scan_after_upstream {
                s.pass_done = true;
            }
            s.pause_until = now() + (now() - started_at) * COVERAGE_PAUSE_FACTOR;
            remaining
        };
        if inserted > 0 {
            on_day_updated(&from);
        }
        log("history_pv_ac_backfill", json!({ "day": day, "inserted": inserted, "remaining": remaining }));
        Ok(json!({ "day": day, "inserted": inserted, "remaining": remaining }))
    }
}
