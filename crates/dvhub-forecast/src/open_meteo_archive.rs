//! Beobachtete Einstrahlung aus dem Open-Meteo-Archiv (Node `services/forecast/open-meteo-archive.js`):
//! Lücken in `weather_observed` vorn und hinten nachladen, in 92-Tage-Teilen.

use crate::env::Env;
use crate::fetch::{Fetch, Request, node_fetch_message};
use crate::forecast_store::ForecastStore;
use crate::js;
use serde_json::{Value, json};

pub const ARCHIVE_BASE: &str = "https://archive-api.open-meteo.com/v1/archive";
pub const ARCHIVE_SOURCE: &str = "open_meteo_archive";
pub const CHUNK_DAYS: i64 = 92;
pub const RESOLUTION_SECONDS: i64 = 3600;

/// `buildArchiveUrl({lat, lon, startDate, endDate})`.
pub fn build_archive_url(lat: Option<&Value>, lon: Option<&Value>, start: &str, end: &str) -> String {
    let (la, lo) = (js::to_js_string(lat), js::to_js_string(lon));
    let q = js::form_urlencode(&[
        ("latitude", &la),
        ("longitude", &lo),
        ("start_date", start),
        ("end_date", end),
        ("hourly", "shortwave_radiation,temperature_2m"),
        ("timeformat", "unixtime"),
    ]);
    format!("{ARCHIVE_BASE}?{q}")
}

fn finite_num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// `parseArchiveResponse(data)`.
pub fn parse_archive_response(data: &Value) -> Vec<Value> {
    let Some(h) = data.get("hourly").filter(|h| js::truthy(Some(h))) else { return Vec::new() };
    let Some(times) = h.get("time").and_then(Value::as_array) else { return Vec::new() };
    let mut rows = Vec::new();
    for (i, t) in times.iter().enumerate() {
        let Some(sec) = finite_num(Some(t)) else { continue };
        let Some(ts) = dvhub_types::tz::iso_string(sec * 1000.0) else { continue };
        rows.push(json!({
            "source": ARCHIVE_SOURCE,
            "ts_utc": ts,
            "ghi_wm2": js::jopt(finite_num(h.get("shortwave_radiation").and_then(|a| a.get(i)))),
            "temperature_c": js::jopt(finite_num(h.get("temperature_2m").and_then(|a| a.get(i)))),
            "resolution_seconds": RESOLUTION_SECONDS,
        }));
    }
    rows
}

/// Die Einstrahlung ist das Mittel der Stunde **vor** dem Zeitstempel: Jede Zeile rückt eine Stunde zurück, die Temperatur
/// bleibt beim Zeitpunkt (die erste Zeile eines Teils behält die ihre). Aneinanderstoßende Teile füllen so lückenlos.
pub fn to_slot_start(mut rows: Vec<Value>) -> Vec<Value> {
    let temps: Vec<Value> = rows.iter().map(|r| r["temperature_c"].clone()).collect();
    for (i, row) in rows.iter_mut().enumerate() {
        if let Some(ms) = js::ts_of(row.get("ts_utc")) {
            row["ts_utc"] = json!(js::iso(ms - 3_600_000));
            row["temperature_c"] = temps[i.saturating_sub(1)].clone();
        }
    }
    rows
}

/// `addDaysUtc(dateStr, days)`; ungültig → `RangeError: Invalid time value`.
pub fn add_days_utc(date: &str, days: i64) -> Result<String, String> {
    let ms = js::date_parse_tag_ueberlauf(&format!("{date}T00:00:00Z")).ok_or_else(|| "Invalid time value".to_string())?;
    Ok(js::iso(ms + days * 86_400_000)[..10].to_string())
}

fn lt(a: &str, b: &str) -> bool {
    a.encode_utf16().lt(b.encode_utf16())
}

/// `chunkDateRange(start, end, chunkDays)`.
pub fn chunk_date_range(start: &str, end: &str, chunk_days: i64) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    if start.is_empty() || end.is_empty() || lt(end, start) {
        return Ok(out);
    }
    let mut s = start.to_string();
    while !lt(end, &s) {
        let mut e = add_days_utc(&s, chunk_days - 1)?;
        if lt(end, &e) {
            e = end.to_string();
        }
        let next = add_days_utc(&e, 1)?;
        out.push((std::mem::replace(&mut s, next), e));
    }
    Ok(out)
}

pub fn chunks_json(c: &[(String, String)]) -> Value {
    Value::Array(c.iter().map(|(s, e)| json!({ "startDate": s, "endDate": e })).collect())
}

/// `computeBackfillWindows(coverage, start, end)`: was vor dem ersten und nach dem letzten Messwert fehlt.
pub fn compute_backfill_windows(coverage: Option<&Value>, start: &str, end: &str) -> Result<Vec<(String, String)>, String> {
    if start.is_empty() || end.is_empty() || lt(end, start) {
        return Ok(Vec::new());
    }
    let min = coverage.and_then(|c| c.get("min_ts")).filter(|v| js::truthy(Some(v)));
    let max = coverage.and_then(|c| c.get("max_ts")).filter(|v| js::truthy(Some(v)));
    let (Some(min), Some(max)) = (min, max) else { return Ok(vec![(start.into(), end.into())]) };
    let day = |v: &Value| js::ts_of(Some(v)).map(|ms| js::iso(ms)[..10].to_string()).ok_or_else(|| "Invalid time value".to_string());
    let (min_obs, max_obs) = (day(min)?, day(max)?);
    let mut w = Vec::new();
    if lt(start, &min_obs) {
        w.push((start.to_string(), add_days_utc(&min_obs, -1)?));
    }
    if lt(&max_obs, end) {
        w.push((add_days_utc(&max_obs, 1)?, end.to_string()));
    }
    Ok(w)
}

/// `fetchArchiveChunk(...)`.
pub async fn fetch_archive_chunk(
    fetch: &dyn Fetch,
    lat: Option<&Value>,
    lon: Option<&Value>,
    start: &str,
    end: &str,
) -> Result<Vec<Value>, String> {
    let url = build_archive_url(lat, lon, start, end);
    let res = fetch.fetch(Request::get(url, 30_000).follow()).await.map_err(|e| node_fetch_message(&e))?;
    if !res.ok() {
        return Err(format!("Open-Meteo Archive HTTP {}", res.status));
    }
    Ok(to_slot_start(parse_archive_response(&js::json_parse(&res.text())?)))
}

/// `backfillObservedGhi(ctx, {store, lat, lon, startDate, endDate})`.
pub async fn backfill_observed_ghi(
    env: &Env,
    fetch: &dyn Fetch,
    store: &ForecastStore,
    lat: Option<&Value>,
    lon: Option<&Value>,
    start: &str,
    end: &str,
) -> Result<Value, String> {
    let chunks = chunk_date_range(start, end, CHUNK_DAYS)?;
    let (mut written, mut failed) = (0u64, 0u64);
    for (s, e) in &chunks {
        let r: Result<usize, String> = async {
            let rows = fetch_archive_chunk(fetch, lat, lon, s, e).await?;
            if !rows.is_empty() {
                let r = store.insert_observed_weather_batch(&rows).await.map_err(|e| e.message)?;
                written += r.get("written").and_then(Value::as_u64).unwrap_or(0);
            }
            Ok(rows.len())
        }
        .await;
        match r {
            Ok(n) => env.log("ghi_backfill_chunk", json!({ "from": s, "to": e, "rows": n })),
            Err(err) => {
                failed += 1;
                env.log("ghi_backfill_chunk_error", json!({ "from": s, "to": e, "error": err }));
            }
        }
    }
    Ok(json!({ "written": written, "chunks": chunks.len(), "failed": failed, "from": start, "to": end }))
}
