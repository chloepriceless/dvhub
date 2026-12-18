//! `querySeries` (Node `telemetry-store-pg.js` @84694cce) für den Port `TelemetryQuery` (`dvhub-read`,
//! `GET /api/telemetry/series`): Rohzeilen je Reihe, entdoppelt je Auflösungs-Eimer, Lücken aus den Datenstufen.
//!
//! Zeilen wie Node `{key, ts, value, unit, resolution}` (+ `tier` bei Stufen-Zeilen); `ts` als ISO-Text (so
//! serialisiert Node das `Date`).

use crate::live_minutes::fine_from_between;
use crate::rows::js_num;
use crate::sql::{DbError, DbResult, Row, iso, ts_ms};
use crate::telemetry_store_pg::Store;
use crate::telemetry_tiers::{TierHit, read_tier_fallback, tier_row_value};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};

/// Node `SERIES_QUERY_TIMEOUT_MS`.
pub const SERIES_QUERY_TIMEOUT_MS: i64 = 30_000;
/// Node `RESOLUTION_CARRY_SLACK_SECONDS` (runtime-performance.js).
const RESOLUTION_CARRY_SLACK_SECONDS: f64 = 1.0;
/// Node `TIERS_MISSING_RETRY_MS`.
const TIERS_MISSING_RETRY_MS: i64 = 10 * 60_000;

/// Node `resolutionFilterLimit(maxSeconds)`.
pub fn resolution_filter_limit(max: f64) -> f64 {
    if max < 900.0 { max + RESOLUTION_CARRY_SLACK_SECONDS } else { max }
}

/// Node `String#localeCompare` für Reihennamen (ICU-Wurzel, Grundstufe): Satzzeichen vor Ziffern vor Buchstaben,
/// Buchstaben ohne Groß/klein; bei Gleichstand Klein vor Groß, dann Bytes.
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    fn rank(c: char) -> (u8, u32) {
        if c.is_ascii_digit() {
            (1, c as u32)
        } else if c.is_alphabetic() {
            (2, c.to_lowercase().next().unwrap_or(c) as u32)
        } else {
            (0, c as u32)
        }
    }
    let pa: Vec<(u8, u32)> = a.chars().map(rank).collect();
    let pb: Vec<(u8, u32)> = b.chars().map(rank).collect();
    pa.cmp(&pb).then_with(|| {
        let ca: Vec<bool> = a.chars().map(char::is_uppercase).collect();
        let cb: Vec<bool> = b.chars().map(char::is_uppercase).collect();
        ca.cmp(&cb)
    })
}

fn bucket_iso(ms: i64, secs: i64) -> String {
    let b = secs.max(1) * 1000;
    iso(ms.div_euclid(b) * b)
}

/// Node `timesByKey`: belegte Spannen `[t, t + Dauer)`.
fn times_by_key(rows: &[(String, i64, f64)]) -> HashMap<String, Vec<(f64, f64)>> {
    let mut m: HashMap<String, Vec<(f64, f64)>> = HashMap::new();
    for (k, t, d) in rows {
        let t = *t as f64;
        m.entry(k.clone()).or_default().push((t, t + if d.is_finite() && *d > 0.0 { d * 1000.0 } else { 1.0 }));
    }
    m
}

/// `Number(x)`: `null` → 0, sonst Zahl oder NaN (→ JSON `null`).
fn number(v: Option<&Value>) -> Value {
    match v {
        None => Value::Null,
        Some(Value::Null) => json!(0),
        Some(x) => crate::rows::js_number(x).map_or(Value::Null, js_num),
    }
}

fn row_out(r: &Row) -> Value {
    json!({
        "key": r.get("series_key"), "ts": r.get("ts_utc"), "value": number(r.get("value_num")),
        "unit": r.get("unit"), "resolution": r.get("resolution_seconds"),
    })
}

fn tier_out(f: &TierHit) -> Value {
    let v = tier_row_value(&Value::Object(f.row.clone()), Some(&f.key)).unwrap_or(0.0);
    json!({
        "key": f.key, "ts": iso(f.ts_ms), "value": js_num(v), "unit": f.row.get("unit"),
        "resolution": f.resolution, "tier": f.tier,
    })
}

fn ts_of(v: &Value) -> i64 {
    ts_ms(v.get("ts")).unwrap_or(i64::MIN)
}

/// Sperre nach „Stufen-Tabellen fehlen“ (Node `tiersMissingUntil`, je Store).
static TIERS_MISSING_UNTIL: AtomicI64 = AtomicI64::new(0);

impl Store {
    /// Node `tierFallback({keys, rawTimesByKey, startMs, endMs, bucketSec, resLimit})`.
    async fn tier_fallback(
        &self,
        keys: &[String],
        raw: &HashMap<String, Vec<(f64, f64)>>,
        start_ms: i64,
        end_ms: i64,
        bucket_sec: Option<f64>,
        res_limit: f64,
    ) -> Vec<TierHit> {
        if self.clock_ms() < TIERS_MISSING_UNTIL.load(Ordering::SeqCst) {
            return Vec::new();
        }
        if end_ms - start_ms < 60_000 {
            return Vec::new();
        }
        match read_tier_fallback(self.db() as &dyn crate::sql::Sql, keys, raw, start_ms as f64, end_ms as f64, bucket_sec, res_limit).await
        {
            Ok(v) => v,
            Err(e) => {
                if e.code.as_deref() == Some("42P01") {
                    TIERS_MISSING_UNTIL.store(self.clock_ms() + TIERS_MISSING_RETRY_MS, Ordering::SeqCst);
                }
                Vec::new()
            }
        }
    }

    /// Node `querySeries({seriesKeys, start, end, maxResolution = 900, bucketSec = null})`.
    pub async fn query_series(
        &self,
        keys: &[String],
        start: &str,
        end: &str,
        max_resolution: Option<f64>,
        bucket_sec: Option<i64>,
    ) -> DbResult<Vec<Value>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let iso_of = |s: &str| ts_ms(Some(&json!(s))).ok_or_else(|| DbError::msg("Invalid time value"));
        let (start_ms, end_ms) = (iso_of(start)?, iso_of(end)?);
        let res_limit = resolution_filter_limit(max_resolution.unwrap_or(900.0));
        let n = keys.len();
        let placeholders = (1..=n).map(|i| format!("${i}")).collect::<Vec<_>>().join(", ");
        let mut params: Vec<Value> = keys.iter().map(|k| json!(k)).collect();
        params.extend([json!(iso(start_ms)), json!(iso(end_ms)), js_num(res_limit)]);
        // Börsenpreise stehen nur als Einzelzeilen (900/3600 s), nie in Minuten oder Stufen: die Verlängerung nach § 51a
        // liest sie ab Inbetriebnahme und plante sonst jeden Tages-Chunk der Minutenstufe ein.
        let prices_only = keys.iter().all(|k| matches!(k.as_str(), "price_ct_kwh" | "spot_price_ct_kwh" | "price_eur_mwh"));
        let minutes = self.live_tables_ready() && !prices_only;
        let from = fine_from_between("timeseries_samples", minutes, Some(&iso(start_ms)), Some(&iso(end_ms)));
        // Kleinstgerät: Abfragen über die ganze Historie einzeln (S13-A5); der Platz gilt bis zum Ende der Funktion.
        let _slot = self.db().heavy_slot().await;
        if let Some(b) = bucket_sec.filter(|b| *b > 0) {
            params.push(json!(b));
            let sql = format!(
                "
        SELECT series_key, ts_utc, resolution_seconds, value_num, unit FROM (
          SELECT DISTINCT ON (series_key, bucket_ts) series_key, ts_utc, resolution_seconds, value_num, unit
          FROM (
            SELECT series_key, ts_utc, resolution_seconds, value_num, unit,
                   date_bin(make_interval(secs => ${}), ts_utc, TIMESTAMPTZ '2000-01-01 00:00:00+00') AS bucket_ts
            FROM {from}
            WHERE series_key IN ({placeholders})
              AND ts_utc >= ${} AND ts_utc < ${}
              AND resolution_seconds <= ${}
          ) s
          ORDER BY series_key, bucket_ts, ts_utc ASC, resolution_seconds ASC
        ) b
        ORDER BY ts_utc ASC, series_key ASC
      ",
                n + 4,
                n + 1,
                n + 2,
                n + 3
            );
            // Eigene Verbindung mit Laufzeitgrenze (Node `SET LOCAL statement_timeout`).
            let rows = crate::sql::in_transaction(self.db(), |c| {
                let sql = sql.clone();
                let params = params.clone();
                Box::pin(async move {
                    c.batch(&format!("SET LOCAL statement_timeout = '{SERIES_QUERY_TIMEOUT_MS}ms'")).await?;
                    c.query(&sql, &params).await
                })
            })
            .await?
            .rows;
            let mut out: Vec<Value> = rows.iter().map(row_out).collect();
            let occupied = times_by_key(
                &rows
                    .iter()
                    .filter_map(|r| {
                        let t = ts_ms(r.get("ts_utc"))?;
                        let d = crate::rows::js_number(r.get("resolution_seconds")?).unwrap_or(f64::NAN);
                        Some((r.get("series_key")?.as_str()?.to_string(), t, d))
                    })
                    .collect::<Vec<_>>(),
            );
            for f in self.tier_fallback(keys, &occupied, start_ms, end_ms, Some(b as f64), res_limit).await {
                out.push(tier_out(&f));
            }
            out.sort_by(|a, b| {
                ts_of(a)
                    .cmp(&ts_of(b))
                    .then_with(|| locale_compare(a["key"].as_str().unwrap_or_default(), b["key"].as_str().unwrap_or_default()))
            });
            return Ok(out);
        }
        let sql = format!(
            "
      SELECT series_key, ts_utc, resolution_seconds, value_num, unit
      FROM {from}
      WHERE series_key IN ({placeholders})
        AND ts_utc >= ${} AND ts_utc < ${}
        AND resolution_seconds <= ${}
      ORDER BY ts_utc ASC, resolution_seconds ASC
    ",
            n + 1,
            n + 2,
            n + 3
        );
        let r = self.db().query(&sql, &params).await?;
        let mut seen: HashSet<String> = HashSet::new();
        let mut rows: Vec<Value> = Vec::new();
        let mut spans: Vec<(String, i64, f64)> = Vec::new();
        for row in &r.rows {
            let res = row.get("resolution_seconds").and_then(crate::rows::js_number).unwrap_or(f64::NAN);
            let secs = if res.is_finite() && res != 0.0 { res.min(900.0) } else { 900.0 };
            let Some(t) = ts_ms(row.get("ts_utc")) else { continue };
            let key = row.get("series_key").and_then(Value::as_str).unwrap_or_default().to_string();
            if seen.insert(format!("{key}|{}", bucket_iso(t, secs as i64))) {
                rows.push(row_out(row));
                spans.push((key, t, res));
            }
        }
        if prices_only {
            return Ok(rows);
        }
        let fill = self.tier_fallback(keys, &times_by_key(&spans), start_ms, end_ms, None, res_limit).await;
        if fill.is_empty() {
            return Ok(rows);
        }
        rows.extend(fill.iter().map(tier_out));
        rows.sort_by_key(ts_of);
        Ok(rows)
    }
}

/// Node `iterateSeriesBuckets({ chunkMs = 6 * 3_600_000 })`: Länge eines Zeitfensters.
pub const STREAM_CHUNK_MS: i64 = 6 * 3_600_000;

/// Zeitfenster `[from, to)` von `iterateSeriesBuckets`: Grenzen auf dem `chunk_ms`-Raster ab der Epoche (also auch
/// auf jedem Eimer-Raster aus `STREAM_BUCKET_SECONDS`), leer bei `end <= start`.
pub fn stream_windows(start_ms: i64, end_ms: i64, chunk_ms: i64) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let mut from = start_ms;
    while from < end_ms {
        let to = end_ms.min((from.div_euclid(chunk_ms) + 1) * chunk_ms);
        out.push((from, to));
        from = to;
    }
    out
}

impl Store {
    /// Ein Fenster von Node `iterateSeriesBuckets`: die DB fasst auf `bucket_sec` zusammen (Mittel über
    /// `sample_sum/sample_n`), Lücken aus den Datenstufen. Zeilen `{key, ts, value, unit, resolution[, tier]}`.
    pub async fn series_bucket_window(&self, keys: &[String], bucket_sec: i64, from_ms: i64, to_ms: i64) -> DbResult<Vec<Value>> {
        let _slot = self.db().heavy_slot().await;
        let n = keys.len();
        let placeholders = (1..=n).map(|i| format!("${i}")).collect::<Vec<_>>().join(", ");
        let res_limit = resolution_filter_limit(bucket_sec as f64);
        let mut params: Vec<Value> = keys.iter().map(|k| json!(k)).collect();
        params.extend([json!(bucket_sec), json!(iso(from_ms)), json!(iso(to_ms)), js_num(res_limit)]);
        // Node `series_key = ANY($1)` – hier als Liste (gleiche Zeilen, die SQL-Schicht bindet keine Felder).
        let sql = format!(
            "
        SELECT series_key,
               date_bin(make_interval(secs => ${}), ts_utc, TIMESTAMPTZ '2000-01-01 00:00:00+00') AS bucket_ts,
               SUM(sample_sum) / NULLIF(SUM(sample_n), 0) AS value,
               MAX(unit) AS unit
        FROM {}
        WHERE series_key IN ({placeholders})
          AND ts_utc >= ${} AND ts_utc < ${}
          AND resolution_seconds <= ${}
        GROUP BY 1, 2
        ORDER BY 2, 1
      ",
            n + 1,
            fine_from_between("timeseries_samples", self.live_tables_ready(), Some(&iso(from_ms)), Some(&iso(to_ms))),
            n + 2,
            n + 3,
            n + 4
        );
        let rows = self.db().query(&sql, &params).await?.rows;
        let mut out: Vec<Value> = Vec::with_capacity(rows.len());
        let mut spans: Vec<(String, i64, f64)> = Vec::with_capacity(rows.len());
        for r in &rows {
            let t = ts_ms(r.get("bucket_ts"));
            let key = r.get("series_key").cloned().unwrap_or(Value::Null);
            out.push(json!({
                "key": key, "ts": t.map_or(Value::Null, |t| json!(iso(t))), "value": number_strict(r.get("value")),
                "unit": r.get("unit"), "resolution": bucket_sec,
            }));
            if let (Some(t), Some(k)) = (t, r.get("series_key").and_then(Value::as_str)) {
                spans.push((k.to_string(), t, bucket_sec as f64));
            }
        }
        let fill = self.tier_fallback(keys, &times_by_key(&spans), from_ms, to_ms, Some(bucket_sec as f64), res_limit).await;
        if !fill.is_empty() {
            out.extend(fill.iter().map(tier_out));
            out.sort_by(|a, b| {
                ts_of(a)
                    .cmp(&ts_of(b))
                    .then_with(|| locale_compare(a["key"].as_str().unwrap_or_default(), b["key"].as_str().unwrap_or_default()))
            });
        }
        Ok(out)
    }
}

/// `Number(x)` mit `null` → 0 (Node `value: Number(row.value)`; `SUM/NULLIF` liefert bei nur leeren Werten `null`).
fn number_strict(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => json!(0),
        Some(x) => crate::rows::js_number(x).map_or(Value::Null, js_num),
    }
}

/// Node `iterateSeriesBuckets` als Kanal: je Fenster ein Paket, die nächste Abfrage erst, wenn das vorige Paket
/// abgenommen ist (Kanal mit einem Platz – wie der Generator, der erst beim nächsten `next()` weiterrechnet). Fällt
/// der Empfänger weg (Client getrennt), endet die Schleife. Fehler (Node wirft) als letztes Element.
pub fn spawn_series_stream(
    st: std::sync::Arc<Store>,
    keys: Vec<String>,
    start: String,
    end: String,
    bucket_sec: i64,
) -> tokio::sync::mpsc::Receiver<dvhub_core::ports::PortResult<Vec<Value>>> {
    use dvhub_core::ports::PortError;
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        if keys.is_empty() {
            return;
        }
        if !dvhub_core::ports::STREAM_BUCKET_SECONDS.contains(&bucket_sec) {
            let _ = tx.send(Err(PortError::Other(format!("iterateSeriesBuckets: unsupported bucketSec {bucket_sec}")))).await;
            return;
        }
        // `Date.parse(isoTimestamp(x))`: ungültig → `new Date(x).toISOString()` wirft „Invalid time value“.
        let parse = |s: &str| ts_ms(Some(&json!(s)));
        let (Some(start_ms), Some(end_ms)) = (parse(&start), parse(&end)) else {
            let _ = tx.send(Err(PortError::Other("Invalid time value".into()))).await;
            return;
        };
        for (from, to) in stream_windows(start_ms, end_ms, STREAM_CHUNK_MS) {
            let r = st.series_bucket_window(&keys, bucket_sec, from, to).await.map_err(|e| PortError::Other(e.message));
            let stop = r.is_err();
            if tx.send(r).await.is_err() || stop {
                return;
            }
        }
    });
    rx
}

/// Port `TelemetryQuery` (`dvhub-read`) über den gemeinsamen [`Store`].
#[async_trait::async_trait]
impl dvhub_core::ports::TelemetryQuery for crate::price_store_pg::PgPriceStore {
    async fn query_series(
        &self,
        series_keys: &[String],
        start: &str,
        end: &str,
        max_resolution_s: Option<i64>,
        bucket_s: Option<i64>,
    ) -> dvhub_core::ports::PortResult<Vec<Value>> {
        let st = self.store()?;
        st.query_series(series_keys, start, end, max_resolution_s.map(|x| x as f64), bucket_s)
            .await
            .map_err(|e| dvhub_core::ports::PortError::Unavailable(e.message))
    }
    /// Node `!!ctx.telemetryStore?.querySeries`: der Store ist eingerichtet (gesetzt nach Verbindung und Migrationen).
    fn available(&self) -> bool {
        self.store().is_ok()
    }
    fn iterate_series_buckets(
        &self,
        series_keys: &[String],
        start: &str,
        end: &str,
        bucket_s: i64,
    ) -> Option<tokio::sync::mpsc::Receiver<dvhub_core::ports::PortResult<Vec<Value>>>> {
        let st = self.store().ok()?;
        Some(spawn_series_stream(st, series_keys.to_vec(), start.to_string(), end.to_string(), bucket_s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sortierung_wie_locale_compare() {
        // ICU: „_“ vor Ziffern (Bytes: „0“ vor „_“)
        assert_eq!(locale_compare("pv_mppt_1_w", "pv_mppt_10_w"), std::cmp::Ordering::Less);
        assert_eq!(locale_compare("a_b", "ab"), std::cmp::Ordering::Less);
        assert_eq!(locale_compare("grid", "Grid"), std::cmp::Ordering::Less);
        assert_eq!(resolution_filter_limit(5.0), 6.0);
        assert_eq!(resolution_filter_limit(900.0), 900.0);
    }

    #[test]
    fn fenster_wie_node() {
        let h = 3_600_000;
        assert_eq!(stream_windows(5 * h + 1000, 13 * h, STREAM_CHUNK_MS), vec![(5 * h + 1000, 6 * h), (6 * h, 12 * h), (12 * h, 13 * h)]);
        assert_eq!(stream_windows(6 * h, 6 * h, STREAM_CHUNK_MS), vec![]);
        assert_eq!(stream_windows(7 * h, 6 * h, STREAM_CHUNK_MS), vec![]);
        assert_eq!(stream_windows(-h, h, STREAM_CHUNK_MS), vec![(-h, 0), (0, h)]);
    }
}
