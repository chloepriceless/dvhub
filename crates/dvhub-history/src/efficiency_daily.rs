//! `services/inverter-efficiency/daily.js` @84694cce – Wirkungsgrad-Bereiche (Grund-/Volllast), Zusammenfassung der
//! Tageszeilen (`inverter_efficiency_daily`) und der Tagesjob (`createInverterEfficiencyDaily`): je Tag und Lastbereich
//! AC-/DC-Energie aus den ~5-s-Rohwerten (Zeilen + 15-min-Pakete) nach `inverter_efficiency_bins_daily` und
//! `inverter_efficiency_daily`.

use crate::pg::{DbResult, Sql};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// `MIN_SECONDS_FOR_VALUE`.
pub const MIN_SECONDS_FOR_VALUE: f64 = 600.0;
/// `EFFICIENCY_BUCKETS` (Name, von, bis – Anteil der Nennleistung).
pub const EFFICIENCY_BUCKETS: [(&str, f64, Option<f64>); 2] = [("base", 0.02, Some(0.125)), ("full", 0.75, None)];

/// `nominalInverterPowerW(cfg)` = `getPowerLimits(cfg).limits.inverterMaxPowerW`.
pub fn nominal_inverter_power_w(cfg: Option<&Value>) -> f64 {
    dvhub_control::power_limits::get_power_limits(cfg).inverter_max_power_w.value
}

/// `bucketBoundsW(cfg)`.
pub fn bucket_bounds_w(cfg: Option<&Value>) -> Value {
    let p = nominal_inverter_power_w(cfg);
    let r = |x: f64| crate::jsv::jn(math_round(x));
    json!({
        "base": { "fromW": r(p * 0.02), "toW": r(p * 0.125) },
        "full": { "fromW": r(p * 0.75), "toW": null },
    })
}

fn round(n: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    math_round(n * f) / f
}

/// `summarizeEfficiencyRows(rows)`.
pub fn summarize_efficiency_rows(rows: &[&Map<String, Value>]) -> Value {
    let mut out = Map::new();
    let n0 = |v: Option<&Value>| {
        let n = crate::jsv::number(v);
        if n.is_nan() || n == 0.0 { 0.0 } else { n }
    };
    for (bucket, ..) in EFFICIENCY_BUCKETS {
        let (mut ac, mut dc, mut seconds) = (0.0, 0.0, 0.0);
        for r in rows.iter().filter(|r| r.get("bucket").and_then(Value::as_str) == Some(bucket)) {
            ac += n0(r.get("ac_wh"));
            dc += n0(r.get("dc_wh"));
            seconds += n0(r.get("seconds"));
        }
        let enough = seconds >= MIN_SECONDS_FOR_VALUE && dc > 0.0;
        let eta = enough.then(|| ac / dc);
        let j = crate::jsv::jn;
        out.insert(
            bucket.into(),
            json!({
                "etaPct": eta.map_or(Value::Null, |e| j(round(e * 100.0, 1))),
                "acKwh": j(round(ac / 1000.0, 3)),
                "dcKwh": j(round(dc / 1000.0, 3)),
                "hours": j(round(seconds / 3600.0, 1)),
                "enough": enough,
                "measurable": eta.map_or(Value::Null, |e| Value::Bool(e < 0.995)),
            }),
        );
    }
    Value::Object(out)
}

/// `EFFICIENCY_SERIES_KEYS`.
pub const EFFICIENCY_SERIES_KEYS: [&str; 13] = [
    "battery_power_w",
    "load_power_w",
    "grid_import_w",
    "grid_export_w",
    "pv_dc_w",
    "pv_ac_l1_w",
    "pv_ac_l2_w",
    "pv_ac_l3_w",
    "battery_soc_pct",
    "second_battery_charge_w",
    "second_battery_discharge_w",
    "load_measured_w",
    "pv_total_w",
];

/// `EFFICIENCY_BIN_EDGES` (Anteil der Nennleistung; Bin i = [EDGES[i], EDGES[i+1]), der letzte offen). Nie ändern.
pub const EFFICIENCY_BIN_EDGES: [f64; 18] =
    [0.02, 0.03, 0.04, 0.05, 0.06, 0.07, 0.08, 0.10, 0.125, 0.15, 0.20, 0.25, 0.30, 0.40, 0.50, 0.60, 0.75, 0.85];
pub const EFFICIENCY_BIN_COUNT: usize = EFFICIENCY_BIN_EDGES.len();
const DAY_MS: i64 = 86_400_000;

/// `bucketOfBin(bin)`.
pub fn bucket_of_bin(bin: usize) -> Option<&'static str> {
    let from = *EFFICIENCY_BIN_EDGES.get(bin)?;
    if (0.02..0.125).contains(&from) {
        Some("base")
    } else if from >= 0.75 {
        Some("full")
    } else {
        None
    }
}

/// Node `finePlusPackedSql(firstParam)`: eine Quelle in `dvhub-sql` (gleicher Text wie im Speicherweg).
pub use dvhub_sql::live_packs::fine_plus_packed_sql;

/// `EFFICIENCY_SAMPLES_CTE` (gemeinsam mit dem Speicherweg).
pub fn efficiency_samples_cte() -> String {
    format!(
        r#"p AS (
  SELECT ts_utc AS t,
    max(value_num) FILTER (WHERE series_key = 'battery_power_w') AS bp,
    coalesce(
      max(value_num) FILTER (WHERE series_key = 'load_measured_w'),
      max(value_num) FILTER (WHERE series_key = 'load_power_w')
        + coalesce(max(value_num) FILTER (WHERE series_key = 'second_battery_charge_w'), 0)
        - coalesce(max(value_num) FILTER (WHERE series_key = 'second_battery_discharge_w'), 0)
    ) AS ld,
    max(value_num) FILTER (WHERE series_key = 'grid_import_w') AS gi,
    max(value_num) FILTER (WHERE series_key = 'grid_export_w') AS ge,
    coalesce(max(value_num) FILTER (WHERE series_key = 'pv_dc_w'), 0) AS pdc,
    coalesce(max(value_num) FILTER (WHERE series_key = 'pv_ac_l1_w'), 0)
      + coalesce(max(value_num) FILTER (WHERE series_key = 'pv_ac_l2_w'), 0)
      + coalesce(max(value_num) FILTER (WHERE series_key = 'pv_ac_l3_w'), 0) AS pac,
    max(value_num) FILTER (WHERE series_key = 'battery_soc_pct') AS soc,
    -- PV gesamt (mit einer zweiten AC-PV-Position, die keine eigenen Reihen hat)
    -- und veraltete Proben (Lesefehler) — für Wechselrichter und Speicherweg.
    max(value_num) FILTER (WHERE series_key = 'pv_total_w') AS ptot,
    -- meta_json ist je nach Installation TEXT oder JSONB (jsonb-Text: "stale": true).
    bool_or(coalesce(meta_json::text, '') ~ '"stale"\s*:\s*true') AS stale
  -- Einzelwerte: Zeilen und, seit den Minutenwerten (services/live-minutes.js), die Pakete ($6–$9, loadPackedColumns).
  FROM {} AS timeseries_samples
  WHERE scope = 'live'
    AND ts_utc >= ($1::date::timestamp AT TIME ZONE $2::text)
    AND ts_utc < (($1::date + 1)::timestamp AT TIME ZONE $2::text)
    AND series_key = ANY($3::text[])
  GROUP BY ts_utc
)"#,
        fine_plus_packed_sql(6)
    )
}

/// `DAILY_EFFICIENCY_SQL`.
pub fn daily_efficiency_sql() -> String {
    format!(
        "
WITH {},
q AS (
  SELECT *, lag(bp) OVER (ORDER BY t) AS bp_prev, lag(t) OVER (ORDER BY t) AS t_prev,
         lag(stale) OVER (ORDER BY t) AS stale_prev,
         -- AC-PV = PV gesamt − DC-PV: zählt auch eine zweite AC-PV-Position mit, die
         -- keine eigenen Reihen hat (24.11.2026); ohne PV gesamt wie bisher pv_ac_l1..l3.
         coalesce(ptot - pdc, pac) AS pac_all
  FROM p
),
r AS (
  SELECT (ld + ge - gi - pac_all) AS ac,
         (-bp + pdc) AS dc,
         extract(epoch FROM (t - t_prev)) AS dt
  FROM q
  WHERE bp < -300
    AND ld IS NOT NULL AND gi IS NOT NULL AND ge IS NOT NULL
    AND bp_prev IS NOT NULL
    AND t - t_prev < interval '12 seconds'
    AND abs(bp - bp_prev) < 0.05 * abs(bp)
    AND soc BETWEEN 7 AND 98
    AND (pac_all + pdc) < 0.10 * (-bp)
    -- veraltete Proben (Lesefehler, gehaltene Werte) und der Abstand danach zählen nicht
    AND NOT coalesce(stale, false) AND NOT coalesce(stale_prev, false)
),
b AS (
  SELECT width_bucket(ac / $4::float8, $5::float8[]) - 1 AS bin,
         ac, dc, dt
  FROM r
  WHERE dc > 0 AND ac / dc BETWEEN 0.4 AND 1.02
)
SELECT bin,
       sum(ac * dt) / 3600.0 AS ac_wh,
       sum(dc * dt) / 3600.0 AS dc_wh,
       sum(dt) AS seconds,
       count(*)::int AS samples
FROM b
WHERE bin >= 0
GROUP BY bin
ORDER BY bin",
        efficiency_samples_cte()
    )
}

/// `UPSERT_BIN_SQL`.
pub const UPSERT_BIN_SQL: &str = "
INSERT INTO inverter_efficiency_bins_daily (day, bin, ac_wh, dc_wh, seconds, samples, pnom_w, computed_at)
VALUES ($1::date, $2, $3, $4, $5, $6, $7, now())
ON CONFLICT (day, bin) DO UPDATE SET
  ac_wh = EXCLUDED.ac_wh,
  dc_wh = EXCLUDED.dc_wh,
  seconds = EXCLUDED.seconds,
  samples = EXCLUDED.samples,
  pnom_w = EXCLUDED.pnom_w,
  computed_at = now()";

/// `UPSERT_EFFICIENCY_SQL`.
pub const UPSERT_EFFICIENCY_SQL: &str = "
INSERT INTO inverter_efficiency_daily (day, bucket, ac_wh, dc_wh, seconds, samples, pnom_w, computed_at)
VALUES ($1::date, $2, $3, $4, $5, $6, $7, now())
ON CONFLICT (day, bucket) DO UPDATE SET
  ac_wh = EXCLUDED.ac_wh,
  dc_wh = EXCLUDED.dc_wh,
  seconds = EXCLUDED.seconds,
  samples = EXCLUDED.samples,
  pnom_w = EXCLUDED.pnom_w,
  computed_at = now()";

/// `firstRawDaySql()` (daily.js und storage.js sind wortgleich); `live_first`: früheste direkt geschriebene Minute (ISO).
pub fn first_raw_day_sql(live_first: Option<&str>) -> String {
    format!(
        "
SELECT to_char(LEAST(
  (SELECT min(ts_utc) FROM timeseries_samples
    WHERE series_key = 'battery_power_w' AND scope = 'live' AND ts_utc > now() - interval '400 days'),
  {}) AT TIME ZONE $1::text, 'YYYY-MM-DD') AS first_day",
        live_first.map_or("NULL::timestamptz".to_string(), |t| format!("'{t}'::timestamptz"))
    )
}

/// `MISSING_DAYS_SQL`.
pub const MISSING_DAYS_SQL: &str = "
SELECT to_char(d, 'YYYY-MM-DD') AS day
FROM generate_series($1::date, $2::date, interval '1 day') AS d
WHERE NOT EXISTS (SELECT 1 FROM inverter_efficiency_bins_daily e WHERE e.day = d::date)
ORDER BY d DESC
LIMIT $3";

/// `localDateString(date, timeZone)` – Europe/Berlin bzw. UTC (andere Zonen wie Berlin, Abweichung P12).
pub fn local_date_string(ms: i64, time_zone: &str) -> String {
    let z = dvhub_core::time::LocalZone::from_name(Some(time_zone));
    let l = ms + z.offset_ms(ms);
    let (y, m, d) = dvhub_types::tz::civil_from_days(l.div_euclid(DAY_MS));
    format!("{y:04}-{m:02}-{d:02}")
}

/// `getCfg().timeZone || 'Europe/Berlin'`.
pub fn time_zone_of(cfg: &Value) -> String {
    match cfg.get("timeZone") {
        Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
        _ => "Europe/Berlin".into(),
    }
}

/// Einzelwerte aus den 15-min-Paketen: Lesecode in `dvhub_sql::live_packs`.
pub use dvhub_sql::live_packs::{PackedColumns, decode_pack, load_packed_columns};

/// Die vier Parameter `$6…$9` aus den Paket-Spalten.
pub fn packed_params(p: &PackedColumns) -> [Value; 4] {
    [
        json!(p.keys),
        Value::Array(p.ts.iter().map(|t| crate::jsv::jn(*t)).collect()),
        Value::Array(p.values.iter().map(|v| crate::jsv::jo(*v)).collect()),
        json!(p.stale),
    ]
}

fn ts_iso(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => crate::jsv::parse_ms(s).map(crate::jsv::iso),
        Value::Number(n) => n.as_i64().map(crate::jsv::iso),
        _ => None,
    }
}

/// `packedColumnsForDay(db, day, seriesKeys, timeZone)`: Einzelwerte genau eines Kalendertags aus den Paketen.
/// Dazu Anfang und Ende des Tages (ISO) für [`with_day_bounds`].
pub async fn packed_columns_for_day(
    db: &dyn Sql,
    day: &str,
    series_keys: &[&str],
    time_zone: &str,
) -> DbResult<(PackedColumns, Option<(String, String)>)> {
    let r = db
        .query(
            "SELECT ($1::date::timestamp AT TIME ZONE $2::text) AS a,
    (($1::date + 1)::timestamp AT TIME ZONE $2::text) AS b",
            &[json!(day), json!(time_zone)],
        )
        .await?;
    let row = r.first();
    let (Some(a), Some(b)) = (ts_iso(row.and_then(|x| x.get("a"))), ts_iso(row.and_then(|x| x.get("b")))) else {
        return Ok((PackedColumns::default(), None));
    };
    Ok((load_packed_columns(db, &a, &b, series_keys).await?, Some((a, b))))
}

/// Den Tag zusätzlich als feste Grenzen an die Einzelzeilen: aus `$1::date … AT TIME ZONE` kann PostgreSQL beim Planen
/// keine Chunks ausschließen (eine Tagesrechnung hielt 120 MB).
pub fn with_day_bounds(sql: &str, bounds: Option<&(String, String)>) -> String {
    const ROWS: &str = "meta_json::text AS meta_json FROM timeseries_samples\n";
    let Some((a, b)) = bounds else { return sql.to_string() };
    let fixed = format!("{} WHERE ts_utc >= '{a}'::timestamptz AND ts_utc < '{b}'::timestamptz\n", ROWS.trim_end());
    sql.replacen(ROWS, &fixed, 1)
}

/// Protokoll-Rückruf (Node `pushLog(event, data)`).
pub type PushLog<'a> = dyn Fn(&str, Value) + Send + Sync + 'a;

/// Zustand eines Tagesjobs (Node: `running`, `firstRawDay`, `finalizedDay` im Abschluss).
#[derive(Default)]
pub struct DailyState {
    running: AtomicBool,
    first_raw_day: Mutex<Option<String>>,
    finalized_day: Mutex<Option<String>>,
}

/// Sperre gegen gleichzeitige Läufe (`if (running) return { skipped }`); `None` = läuft schon.
pub struct RunGuard<'a>(&'a AtomicBool);
impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl DailyState {
    pub fn try_run(&self) -> Option<RunGuard<'_>> {
        (!self.running.swap(true, Ordering::SeqCst)).then_some(RunGuard(&self.running))
    }
    /// `finalizedDay !== yesterday` → merken und `true`.
    pub fn finalize(&self, yesterday: &str) -> bool {
        let mut f = self.finalized_day.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if f.as_deref() == Some(yesterday) {
            return false;
        }
        *f = Some(yesterday.to_string());
        true
    }
    /// Node setzt `finalizedDay` erst NACH dem Rechnen des Vortags – schlägt es fehl, bleibt der alte Wert.
    pub fn needs_finalize(&self, yesterday: &str) -> bool {
        self.finalized_day.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_deref() != Some(yesterday)
    }
    /// `firstRawDay` (einmal erfolgreich gelesen, sonst je Lauf neu).
    pub async fn first_raw_day(&self, db: &dyn Sql, tz: &str, live_ready: bool) -> DbResult<Option<String>> {
        let _slot = db.heavy_slot().await;
        if let Some(d) = self.first_raw_day.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
            return Ok(Some(d));
        }
        let live_first = dvhub_sql::live_packs::live_minute_bound(db, "MIN", Some("battery_power_w"), live_ready).await?;
        let r = db.query(&first_raw_day_sql(live_first.as_deref()), &[json!(tz)]).await?;
        let d = r.scalar("first_day").filter(|v| dvhub_config::js::truthy(Some(v))).map(|v| dvhub_config::js::to_js_string(Some(v)));
        self.first_raw_day.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone_from(&d);
        Ok(d)
    }
}

/// Node `Number(x) || 0`.
fn n0(v: Option<&Value>) -> f64 {
    let n = crate::jsv::number(v);
    if n.is_nan() { 0.0 } else { n }
}

/// `createInverterEfficiencyDaily({ getDb, getCfg, pushLog, maxBackfillDays = 31 })`.
pub struct InverterEfficiencyDaily {
    pub state: DailyState,
    pub max_backfill_days: i64,
}

impl Default for InverterEfficiencyDaily {
    fn default() -> Self {
        Self { state: DailyState::default(), max_backfill_days: 31 }
    }
}

impl InverterEfficiencyDaily {
    /// `computeDay(db, day)`: alle Bins schreiben (0-Zeilen markieren den Tag als berechnet), dann Grund-/Volllast.
    pub async fn compute_day(&self, db: &dyn Sql, cfg: &Value, day: &str) -> DbResult<()> {
        // Eine Tagesrechnung plant alle Blöcke und hielt 120 MB im PostgreSQL-Prozess: auf Kleinstgeräten einzeln (S13-A5).
        let _slot = db.heavy_slot().await;
        let pnom = crate::jsv::jn(nominal_inverter_power_w(Some(cfg)));
        let tz = time_zone_of(cfg);
        let (packed, bounds) = packed_columns_for_day(db, day, &EFFICIENCY_SERIES_KEYS, &tz).await?;
        let edges: Vec<Value> = EFFICIENCY_BIN_EDGES.iter().map(|e| crate::jsv::jn(*e)).collect();
        let [k, t, v, s] = packed_params(&packed);
        let res = db
            .query(
                &with_day_bounds(&daily_efficiency_sql(), bounds.as_ref()),
                &[json!(day), json!(tz), json!(EFFICIENCY_SERIES_KEYS), pnom.clone(), Value::Array(edges), k, t, v, s],
            )
            .await?;
        let mut buckets: Vec<(&str, [f64; 4])> = EFFICIENCY_BUCKETS.iter().map(|(b, ..)| (*b, [0.0; 4])).collect();
        for bin in 0..EFFICIENCY_BIN_COUNT {
            let r = res.rows.iter().find(|r| crate::jsv::number(r.get("bin")) == bin as f64);
            let g = |c: &str| n0(r.and_then(|r| r.get(c)));
            let row = [g("ac_wh"), g("dc_wh"), g("seconds"), g("samples")];
            let mut params = vec![json!(day), json!(bin)];
            params.extend(row.iter().map(|x| crate::jsv::jn(*x)));
            params.push(pnom.clone());
            db.query(UPSERT_BIN_SQL, &params).await?;
            if let Some(b) = bucket_of_bin(bin)
                && let Some((_, t)) = buckets.iter_mut().find(|(n, _)| *n == b)
            {
                for (acc, x) in t.iter_mut().zip(row) {
                    *acc += x;
                }
            }
        }
        for (bucket, t) in buckets {
            let mut params = vec![json!(day), json!(bucket)];
            params.extend(t.iter().map(|x| crate::jsv::jn(*x)));
            params.push(pnom.clone());
            db.query(UPSERT_EFFICIENCY_SQL, &params).await?;
        }
        Ok(())
    }

    /// `runOnce({ now })`: heute, einmal je Tag den Vortag, dann bis zu `maxBackfillDays` fehlende ältere Tage.
    pub async fn run_once(&self, db: Option<&dyn Sql>, cfg: &Value, now_ms: i64, live_ready: bool, log: &PushLog<'_>) -> Value {
        let Some(_guard) = self.state.try_run() else { return json!({ "skipped": "already running" }) };
        let Some(db) = db else { return json!({ "skipped": "no database" }) };
        let mut computed: Vec<String> = Vec::new();
        let res: DbResult<()> = async {
            let tz = time_zone_of(cfg);
            let today = local_date_string(now_ms, &tz);
            let yesterday = local_date_string(now_ms - DAY_MS, &tz);
            self.compute_day(db, cfg, &today).await?;
            computed.push(today);
            if self.state.needs_finalize(&yesterday) {
                self.compute_day(db, cfg, &yesterday).await?;
                computed.push(yesterday.clone());
                self.state.finalize(&yesterday);
            }
            let first = self.state.first_raw_day(db, &tz, live_ready).await?;
            if let Some(first) = first.filter(|f| f.as_str() < yesterday.as_str()) {
                let missing = db.query(MISSING_DAYS_SQL, &[json!(first), json!(yesterday), json!(self.max_backfill_days)]).await?;
                for row in &missing.rows {
                    let day = dvhub_config::js::to_js_string(row.get("day"));
                    self.compute_day(db, cfg, &day).await?;
                    computed.push(day);
                }
            }
            Ok(())
        }
        .await;
        match res {
            Ok(()) => {
                log("inverter_efficiency_daily", json!({ "days": computed.len(), "newest": computed.first(), "oldest": computed.last() }));
                json!({ "computed": computed })
            }
            Err(e) => {
                log("inverter_efficiency_daily_error", json!({ "error": e.message, "computed": computed.len() }));
                json!({ "error": e.message, "computed": computed })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagesgrenzen_stehen_fest_in_der_abfrage() {
        let b = ("2026-12-12T23:00:00.000Z".to_string(), "2026-12-13T23:00:00.000Z".to_string());
        let s = with_day_bounds(&daily_efficiency_sql(), Some(&b));
        assert!(
            s.contains("FROM timeseries_samples WHERE ts_utc >= '2026-12-12T23:00:00.000Z'::timestamptz AND ts_utc < '2026-12-13T23"),
            "{s}"
        );
        assert_eq!(with_day_bounds(&daily_efficiency_sql(), None), daily_efficiency_sql());
    }

    #[test]
    fn zusammenfassung_wie_node() {
        let a = json!({ "bucket": "base", "ac_wh": "900", "dc_wh": 1000, "seconds": 700 });
        let b = json!({ "bucket": "full", "ac_wh": 10, "dc_wh": 0, "seconds": 7200 });
        let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else { return };
        let rows = [a, b];
        let s = summarize_efficiency_rows(&rows);
        assert_eq!(s["base"]["etaPct"], json!(90));
        assert_eq!(s["base"]["measurable"], json!(true));
        assert_eq!(s["full"]["etaPct"], Value::Null);
        assert_eq!(s["full"]["hours"], json!(2));
        assert_eq!(bucket_bounds_w(Some(&json!({})))["base"]["toW"], json!(1250));
    }
}
