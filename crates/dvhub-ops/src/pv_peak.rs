//! Robuster gemessener PV-Peak der letzten Tage für die Lizenz (Node `telemetry-store-pg.js`
//! `getRecentPvPeakW` + `recentPvPeakSql`, server.js:2916–2939 „Under-Report-Erkennung“).
//!
//! Gemessen wird `pv_total_w`: je 5-Minuten-Fenster das 75-%-Quantil (mindestens 3 Proben), je Tag das
//! Maximum der Fenster, über die Tage das 95-%-Quantil; weniger als 5 Tage Signal heißt „kein Wert“
//! (nie flaggen). Mit Minutenstufe (`liveTablesReady`) kommen die Minutenwerte und die Pakete dazu.

use dvhub_sql::{
    Sql,
    live_packs::{LIVE_EDGES_SQL, load_packed_columns},
};
use serde_json::{Value, json};

/// Node `TIER_1M_TABLE`.
const TIER_1M_TABLE: &str = "timeseries_samples_1m";

/// Node `recentPvPeakSql({ withPacks })`, aber mit festen Zeitgrenzen statt `now()` und der Unterabfrage auf
/// `telemetry_live_since`: Sonst plant PostgreSQL alle Tages-Chunks der Minutenstufe ein (A-P12-LIVE). `from`: Beginn des
/// Zeitraums, `live_since`: Beginn der direkt geschriebenen Minuten (beide ISO); `None` = ohne Minutenstufe.
pub fn recent_pv_peak_sql(from: &str, live_since: Option<&str>) -> String {
    let source = if let Some(since) = live_since {
        let since = since.max(from);
        format!(
            "(
          SELECT ts_utc, value_num FROM timeseries_samples WHERE series_key = 'pv_total_w'
             AND ts_utc >= '{from}'::timestamptz
          UNION ALL
          SELECT to_timestamp(x.t), x.v FROM unnest($2::float8[], $3::float8[]) AS x(t, v)
          UNION ALL
          SELECT m.bucket_ts, m.value_min FROM {TIER_1M_TABLE} m CROSS JOIN generate_series(1, GREATEST(m.n_num, 1))
           WHERE m.series_key = 'pv_total_w' AND m.scope = 'live' AND m.source = 'local_poll'
             AND m.covered_s >= 30
             AND m.bucket_ts >= '{since}'::timestamptz
             AND NOT EXISTS (SELECT 1 FROM unnest($4::timestamptz[]) AS p(b) WHERE p.b = m.bucket_ts)
             AND NOT EXISTS (SELECT 1 FROM timeseries_samples r WHERE r.series_key = 'pv_total_w' AND r.scope = 'live'
                               AND r.source = 'local_poll'
                               AND r.ts_utc >= '{since}'::timestamptz - interval '60 seconds'
                               AND date_bin(interval '60 seconds', r.ts_utc, TIMESTAMPTZ 'epoch') = m.bucket_ts
                               AND r.resolution_seconds < 900 AND r.quality <> 'invalid')
        ) AS pv"
        )
    } else {
        "timeseries_samples".to_string()
    };
    let series_filter = if live_since.is_some() { "" } else { "series_key = 'pv_total_w'\n          AND " };
    format!(
        "
      WITH windows AS (
        SELECT date_trunc('day', ts_utc) AS day,
               percentile_cont(0.75) WITHIN GROUP (ORDER BY value_num) AS window_w,
               COUNT(*) AS n
        FROM {source}
        WHERE {series_filter}value_num IS NOT NULL
          AND ts_utc >= '{from}'::timestamptz
        GROUP BY 1, floor(extract(epoch FROM ts_utc) / 300)
      ),
      daily AS (
        SELECT MAX(window_w) AS day_max
        FROM windows
        WHERE n >= 3
        GROUP BY day
      )
      SELECT percentile_cont($1) WITHIN GROUP (ORDER BY day_max) AS peak,
             COUNT(*)::int AS day_count
      FROM daily
    "
    )
}

/// Node `isLiveTablesReady`: Minutenstufe angelegt.
async fn live_tables_ready(db: &dyn Sql) -> bool {
    db.query("SELECT to_regclass('timeseries_samples_1m') IS NOT NULL AND to_regclass('telemetry_live_since') IS NOT NULL AS ok", &[])
        .await
        .ok()
        .and_then(|r| r.first().and_then(|x| x.get("ok").and_then(Value::as_bool)))
        .unwrap_or(false)
}

fn iso_ms(ms: i64) -> String {
    crate::jsdate::iso(ms)
}

/// Node `getRecentPvPeakW({ days: 14 })` (Standardwerte: 95 %, mindestens 5 Tage): `(peak_w, day_count)`,
/// `peak_w = None` bei zu wenig Signal.
pub async fn recent_pv_peak_w(db: &dyn Sql, now_ms: i64, days: i64) -> Result<(Option<f64>, i64), String> {
    const PERCENTILE: f64 = 0.95;
    const MIN_DAYS: i64 = 5;
    let from = iso_ms(now_ms - days * 86_400_000);
    let rows = if live_tables_ready(db).await {
        let since = db.query(LIVE_EDGES_SQL, &[]).await.map_err(|e| e.to_string())?;
        // Noch keine direkt geschriebene Minute: diese Quelle bleibt leer.
        let since = since.scalar("started").and_then(Value::as_str).unwrap_or("infinity").to_string();
        let packed = load_packed_columns(db, &from, &iso_ms(now_ms + 60_000), &["pv_total_w"]).await.map_err(|e| e.to_string())?;
        let mut minutes: Vec<i64> = packed.ts.iter().map(|t| ((t * 1000.0) as i64).div_euclid(60_000) * 60_000).collect();
        minutes.sort_unstable();
        minutes.dedup();
        let minutes: Vec<String> = minutes.into_iter().map(iso_ms).collect();
        let values: Vec<Value> = packed.values.iter().map(|v| v.map_or(Value::Null, |x| json!(x))).collect();
        db.query(&recent_pv_peak_sql(&from, Some(&since)), &[json!(PERCENTILE), json!(packed.ts), Value::Array(values), json!(minutes)])
            .await
    } else {
        db.query(&recent_pv_peak_sql(&from, None), &[json!(PERCENTILE)]).await
    }
    .map_err(|e| e.to_string())?;
    let r = rows.first();
    let day_count = r.and_then(|x| x.get("day_count")).and_then(Value::as_i64).unwrap_or(0);
    let peak = r.and_then(|x| x.get("peak")).and_then(Value::as_f64);
    if day_count < MIN_DAYS || peak.is_none() {
        return Ok((None, day_count));
    }
    Ok((peak, day_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_ohne_pakete_filtert_die_reihe() {
        let s = recent_pv_peak_sql("2026-12-01T00:00:00.000Z", None);
        assert!(s.contains("FROM timeseries_samples\n        WHERE series_key = 'pv_total_w'"));
        assert!(!s.contains("unnest"));
    }

    #[test]
    fn sql_mit_paketen_hat_alle_drei_quellen() {
        let s = recent_pv_peak_sql("2026-12-01T00:00:00.000Z", Some("2025-01-01T00:00:00.000000Z"));
        assert!(s.contains("unnest($2::float8[], $3::float8[])"));
        // Feste Grenzen, sonst plant PostgreSQL alle Chunks ein.
        assert!(!s.contains("now()") && !s.contains("telemetry_live_since"));
        assert!(s.contains("m.bucket_ts >= '2026-12-01T00:00:00.000Z'::timestamptz"));
        assert!(s.contains("timeseries_samples_1m m"));
        assert!(s.contains("percentile_cont($1)"));
    }

    struct Skript {
        peak: Option<f64>,
        days: i64,
    }
    #[async_trait::async_trait]
    impl Sql for Skript {
        async fn query(&self, sql: &str, _p: &[Value]) -> dvhub_sql::DbResult<dvhub_sql::Rows> {
            let row =
                if sql.contains("to_regclass") { json!({ "ok": false }) } else { json!({ "peak": self.peak, "day_count": self.days }) };
            Ok(dvhub_sql::Rows { rows: vec![row.as_object().cloned().unwrap_or_default()], row_count: 1 })
        }
        async fn batch(&self, _sql: &str) -> dvhub_sql::DbResult<()> {
            Ok(())
        }
    }

    /// Node `getRecentPvPeakW`: unter 5 Tagen Signal oder ohne Wert kein Peak (nie flaggen).
    #[tokio::test]
    async fn zu_wenig_signal_liefert_keinen_peak() {
        assert_eq!(recent_pv_peak_w(&Skript { peak: Some(40_000.0), days: 4 }, 0, 14).await, Ok((None, 4)));
        assert_eq!(recent_pv_peak_w(&Skript { peak: None, days: 9 }, 0, 14).await, Ok((None, 9)));
        assert_eq!(recent_pv_peak_w(&Skript { peak: Some(40_000.0), days: 5 }, 0, 14).await, Ok((Some(40_000.0), 5)));
    }
}
