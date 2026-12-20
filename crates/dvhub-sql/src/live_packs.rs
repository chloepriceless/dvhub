//! Lese-Seite der 15-min-Pakete der eigenen Live-Werte (Node `services/live-minutes.js` @84694cce `LIVE_MINUTES_WHERE`,
//! `liveMinuteBoundSql`, `finePlusPackedSql`, `loadPackedColumns`) – vorher in `dvhub-store`,
//! `dvhub-history` hielt eine Kopie (`dvhub_history::efficiency_daily`). Wortgleich übernommen; `dvhub_store::live_minutes` reicht
//! weiter. Die Schreib-Seite (`packRows`, brotli Q6) bleibt in `dvhub-store`.

use crate::{DbError, DbResult, Sql, parse_iso_ms};
use serde_json::{Value, json};

/// Paketformat 1 (JSON spaltenweise, Zeiten als Abstände, brotli).
/// Pakete bleiben 7 Tage („Tag 0 - Tag 6“): Löschgrenze im Store, Rohdaten-Fenster der Nachrechnungen in `dvhub-history`.
pub const PACK_KEEP_DAYS: u32 = 7;
pub const PACK_FORMAT: i64 = 1;
/// Obergrenze beim Entpacken (ein 15-min-Paket ist JSON von wenigen MB; schützt vor Kompressionsbomben).
pub const UNPACK_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Direkt geschriebene Minutenwerte der eigenen Live-Werte (Node `LIVE_MINUTES_WHERE`).
pub const LIVE_MINUTES_WHERE: &str = "scope = 'live' AND source = 'local_poll'
  AND bucket_ts >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)";

/// Früheste/späteste direkt geschriebene Minute (Node `liveMinuteBoundSql`).
pub fn live_minute_bound_sql(f: &str, series_key: Option<&str>, ready: bool) -> String {
    if !ready {
        return "NULL::timestamptz".into();
    }
    let key = series_key.map(|k| format!(" AND series_key = '{}'", k.replace('\'', "''"))).unwrap_or_default();
    format!("(SELECT {}(bucket_ts) FROM timeseries_samples_1m WHERE {LIVE_MINUTES_WHERE}{key})", if f == "MAX" { "MAX" } else { "MIN" })
}

/// Beginn der direkt geschriebenen Minuten (`started`) und die Zeitgrenzen der Ränder von 30 Tagen, als ISO-Text.
pub const LIVE_EDGES_SQL: &str = "SELECT to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS started,
       to_char((started_at + interval '30 days') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS early,
       to_char(GREATEST(started_at, now() - interval '30 days') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS late
  FROM telemetry_live_since WHERE id = 'local_poll'";

/// Wie [`live_minute_bound_sql`], aber mit festen Zeitgrenzen: der Reihe nach fragen (erst nur der Rand von 30 Tagen,
/// dann alles ab dem Beginn), bis eine Abfrage einen Wert `value` (ISO-Text) liefert.
///
/// Mit der Unterabfrage auf `telemetry_live_since` plant PostgreSQL alle Tages-Chunks der Minutenstufe ein. Bei
/// „Vollständig“ über Jahre kostet das über 150 MB je Verbindung und reißt eine Datenbank mit 224 MB Grenze um.
pub fn live_minute_edge_sql(f: &str, series_key: Option<&str>, started: &str, early: &str, late: &str) -> [String; 2] {
    let min = f != "MAX";
    let key = series_key.map(|k| format!(" AND series_key = '{}'", k.replace('\'', "''"))).unwrap_or_default();
    let sql = |from: &str, until: &str| {
        format!(
            "SELECT to_char({}(bucket_ts) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS value FROM timeseries_samples_1m
  WHERE scope = 'live' AND source = 'local_poll' AND bucket_ts >= '{from}'::timestamptz{until}{key}",
            if min { "MIN" } else { "MAX" }
        )
    };
    let edge = if min { sql(started, &format!(" AND bucket_ts < '{early}'::timestamptz")) } else { sql(late, "") };
    [edge, sql(started, "")]
}

/// Früheste/späteste direkt geschriebene Minute als ISO-Text, über [`live_minute_edge_sql`].
pub async fn live_minute_bound(db: &dyn crate::Sql, f: &str, series_key: Option<&str>, ready: bool) -> crate::DbResult<Option<String>> {
    if !ready {
        return Ok(None);
    }
    let r = db.query(LIVE_EDGES_SQL, &[]).await?;
    let t = |c: &str| r.scalar(c).and_then(serde_json::Value::as_str);
    let (Some(started), Some(early), Some(late)) = (t("started"), t("early"), t("late")) else { return Ok(None) };
    for sql in live_minute_edge_sql(f, series_key, started, early, late) {
        if let Some(v) = db.query(&sql, &[]).await?.scalar("value").and_then(serde_json::Value::as_str) {
            return Ok(Some(v.to_string()));
        }
    }
    Ok(None)
}

/// Node `finePlusPackedSql(firstParam)`.
pub fn fine_plus_packed_sql(first_param: u32) -> String {
    let p = |k: u32| format!("${}", first_param + k);
    format!(
        "(
  -- meta_json ist je nach Installation TEXT oder JSONB.
  SELECT series_key, scope, ts_utc, value_num, meta_json::text AS meta_json FROM timeseries_samples
  UNION ALL
  SELECT x.k, 'live', to_timestamp(x.t), x.v, CASE WHEN x.s THEN '{{\"stale\": true}}' END
    FROM unnest({}::text[], {}::float8[], {}::float8[], {}::boolean[]) AS x(k, t, v, s)
)",
        p(0),
        p(1),
        p(2),
        p(3)
    )
}

/// brotli entpacken (Node `brotliDecompressSync`): jeder gültige Strom, höchstens [`UNPACK_MAX_BYTES`].
pub fn unbrotli(data: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut out = Vec::new();
    brotli::Decompressor::new(data, 4096).take(UNPACK_MAX_BYTES + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > UNPACK_MAX_BYTES {
        return Err("Paket zu groß".into());
    }
    Ok(out)
}

/// Spalten für `unnest` (Node `loadPackedColumns` → `{keys, ts, values, stale}`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackedColumns {
    pub keys: Vec<String>,
    pub ts: Vec<f64>,
    pub values: Vec<Option<f64>>,
    pub stale: Vec<bool>,
}

/// Ein Paket entpacken und die gewünschten Reihen in `[a, b)` (ms) anhängen (Node `loadPackedColumns`,
/// Schleifenkörper). Ein beschädigtes Paket fällt allein weg.
pub fn decode_pack(data: &[u8], a: f64, b: f64, series_keys: &[&str], out: &mut PackedColumns) {
    let Ok(raw) = unbrotli(data) else { return };
    let Ok(parsed) = serde_json::from_slice::<Value>(&raw) else { return };
    let Some(arr) = parsed.as_array().filter(|a| a.first().and_then(Value::as_i64) == Some(PACK_FORMAT)) else { return };
    let fields: Vec<&str> = arr.get(1).and_then(Value::as_array).map(|f| f.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let fi = |name: &str| fields.iter().position(|f| *f == name);
    for g in arr.get(2).and_then(Value::as_array).into_iter().flatten() {
        let head = g.get(0).and_then(Value::as_array);
        let at = |name: &str| fi(name).and_then(|i| head.and_then(|h| h.get(i)));
        let Some(key) = at("seriesKey").and_then(Value::as_str) else { continue };
        if !series_keys.contains(&key) || at("quality").and_then(Value::as_str) == Some("invalid") {
            continue;
        }
        let stale = at("meta")
            .and_then(Value::as_str)
            .and_then(|m| serde_json::from_str::<Value>(m).ok())
            .is_some_and(|m| m.get("stale") == Some(&Value::Bool(true)));
        let v = g.get(3).and_then(Value::as_array);
        let mut t = 0.0f64;
        for (k, step) in g.get(1).and_then(Value::as_array).into_iter().flatten().enumerate() {
            t += step.as_f64().unwrap_or(f64::NAN);
            if !(t >= a && t < b) {
                continue;
            }
            out.keys.push(key.to_string());
            out.ts.push(t / 1000.0);
            out.values.push(v.and_then(|v| v.get(k)).and_then(Value::as_f64));
            out.stale.push(stale);
        }
    }
}

/// Die eigenen Live-Einzelwerte eines Zeitraums aus den Paketen (Node `loadPackedColumns(db, fromIso, toIso,
/// seriesKeys)`). Fehlt die Tabelle (42P01): leer. Ein beschädigtes Paket fällt allein weg.
pub async fn load_packed_columns(db: &dyn Sql, from_iso: &str, to_iso: &str, series_keys: &[&str]) -> DbResult<PackedColumns> {
    let mut out = PackedColumns::default();
    let rows = match db
        .query(
            "SELECT data FROM telemetry_raw_packs
      WHERE bucket_start < $2::timestamptz AND last_ts >= $1::timestamptz ORDER BY bucket_start, id",
            &[json!(from_iso), json!(to_iso)],
        )
        .await
    {
        Ok(r) => r.rows,
        Err(e) if e.code.as_deref() == Some("42P01") => return Ok(out),
        Err(e) => return Err(e),
    };
    let (Some(a), Some(b)) = (parse_iso_ms(from_iso), parse_iso_ms(to_iso)) else {
        return Err(DbError::msg("ungültiger Zeitraum"));
    };
    for row in rows {
        let Some(bytes) = row.get("data").and_then(|d| d.get("$bytes")).and_then(Value::as_str).and_then(|h| hex::decode(h).ok()) else {
            continue;
        };
        decode_pack(&bytes, a as f64, b as f64, series_keys, &mut out);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Ein Paket (Format 1) mit zwei Reihen, eine davon ungültig, eine veraltet; Zeiten als Abstände (ms).
    fn paket() -> Vec<u8> {
        let j = json!([
            1,
            ["seriesKey", "scope", "source", "unit", "quality", "meta"],
            [
                [["a", "live", "local_poll", "W", null, "{\"stale\":true}"], [1000, 5000, 5000], [5, 5, 5], [1.5, null, 3], 0],
                [["b", "live", "local_poll", "W", "invalid", null], [1000], [5], [9], 0],
                [["c", "live", "local_poll", "W", null, null], [2000], [5], [7], 0]
            ]
        ]);
        let mut out = Vec::new();
        let params = brotli::enc::BrotliEncoderParams { quality: 6, ..Default::default() };
        brotli::BrotliCompress(&mut std::io::Cursor::new(j.to_string().into_bytes()), &mut out, &params).unwrap();
        out
    }

    #[test]
    fn paket_lesen_wie_node() {
        let mut out = PackedColumns::default();
        decode_pack(&paket(), 1000.0, 11_000.0, &["a", "b"], &mut out);
        // `b` ist ungültig, `c` nicht gewünscht, `a` bei 11 000 ms liegt außerhalb von [a, b).
        assert_eq!(out.keys, vec!["a", "a"]);
        assert_eq!(out.ts, vec![1.0, 6.0]);
        assert_eq!(out.values, vec![Some(1.5), None]);
        assert_eq!(out.stale, vec![true, true]);
        // Beschädigtes Paket fällt allein weg.
        decode_pack(&[0xff, 0xff, 0xff], 0.0, 1e12, &["a"], &mut out);
        assert_eq!(out.keys.len(), 2);
    }

    #[test]
    fn grenzen_und_unnest() {
        assert_eq!(live_minute_bound_sql("MIN", None, false), "NULL::timestamptz");
        assert_eq!(
            live_minute_bound_sql("MAX", Some("a'b"), true),
            format!("(SELECT MAX(bucket_ts) FROM timeseries_samples_1m WHERE {LIVE_MINUTES_WHERE} AND series_key = 'a''b')")
        );
        assert!(fine_plus_packed_sql(6).contains("unnest($6::text[], $7::float8[], $8::float8[], $9::boolean[])"));
        assert!(unbrotli(&[0x20, 0x00, 0x10, b'a', b'b', b'c', 0x03]).is_ok_and(|v| v == b"abc"));
    }
}
