//! Gemeinsame SQL-Bausteine der Live-Minuten (Node `services/live-minutes.js` `fineFrom`, `LIVE_TABLES_SQL`,
//! `services/telemetry-tiers.js` `tierLastValueSql`) – vorher nur in `dvhub-store`, `dvhub-history` hielt
//! eine Kopie. Wortgleich übernommen; `dvhub_store::live_minutes`/`telemetry_tiers` reichen weiter.

const LAST_UNITS: [&str; 3] = ["wh", "kwh", "mwh"];
const LAST_KEY_SOURCE: &str = "(_wh|_kwh|_mwh|_count|_counter|_mode|_state|_status|_since|_id|_added|plugged_in)$";

/// `tierValueKind()` als SQL-Bedingung (Node `tierLastValueSql`).
pub fn tier_last_value_sql(series_col: &str, unit_col: &str) -> String {
    let units: Vec<String> = LAST_UNITS.iter().map(|u| format!("'{u}'")).collect();
    format!("(lower(btrim(coalesce({unit_col}, ''))) IN ({}) OR {series_col} ~* '{LAST_KEY_SOURCE}')", units.join(", "))
}

pub const LIVE_TABLES_SQL: &str =
    "SELECT to_regclass('telemetry_live_since') IS NOT NULL AND to_regclass('telemetry_live_batches') IS NOT NULL
  AND to_regclass('telemetry_raw_packs') IS NOT NULL AND to_regclass('timeseries_samples_1m') IS NOT NULL AS ok";

const RAW_ONLY_SQL: &str = "(SELECT t.*, CASE WHEN t.value_num IS NULL THEN 0 ELSE 1 END AS sample_n, t.value_num AS sample_sum,
  t.resolution_seconds AS weight_s FROM timeseries_samples t)";

/// Ersatz für `FROM timeseries_samples` in Lesern (Node `fineFrom(alias)`), `ready` = Minuten-Tabellen da.
pub fn fine_from(alias: &str, ready: bool) -> String {
    if ready { format!("{} AS {alias}", all_fine_samples_sql()) } else { format!("{RAW_ONLY_SQL} AS {alias}") }
}

/// Wie [`fine_from`], mit dem gefragten Zeitraum (ISO) als festen Grenzen in allen drei Teilen der Sicht.
///
/// Die Bedingung der Abfrage erreicht den Abgleich „Einzelzeile ersetzt Minute“ nicht: PostgreSQL plant dafür alle
/// Tages-Chunks ein. An der Kopie der .60 brauchte ein einziger Tag 108 MB und 355 ms, mit Grenzen 46 MB und 41 ms
/// (gleiche Werte); eine Datenbank mit 224 MB Grenze fiel dabei um (A-P12-LIVE). Die Grenzen dürfen weiter sein als die
/// der Abfrage, nie enger. Eine fehlende oder unbekannt geschriebene Grenze entfällt.
pub fn fine_from_between(alias: &str, ready: bool, from: Option<&str>, to: Option<&str>) -> String {
    let ok = |t: &&str| t.len() >= 10 && t.bytes().all(|b| b.is_ascii_digit() || b"TZ:.+-".contains(&b));
    let (from, to) = (from.filter(ok), to.filter(ok));
    if !ready || (from.is_none() && to.is_none()) {
        return fine_from(alias, ready);
    }
    let bounds = |col: &str, pad: &str| {
        let a =
            from.map(|t| format!(" AND {col} >= TIMESTAMPTZ '{t}'{}", if pad.is_empty() { String::new() } else { format!(" - {pad}") }));
        let b = to.map(|t| format!(" AND {col} < TIMESTAMPTZ '{t}'{}", if pad.is_empty() { String::new() } else { format!(" + {pad}") }));
        a.into_iter().chain(b).collect::<String>()
    };
    let view = all_fine_samples_sql()
        .replacen("    FROM timeseries_samples\n", &format!("    FROM timeseries_samples WHERE true{}\n", bounds("ts_utc", "")), 1)
        .replacen(MINUTES_WHERE, &format!("{MINUTES_WHERE}{}", bounds("m.bucket_ts", "")), 1)
        .replacen(REPLACED_WHERE, &format!("{REPLACED_WHERE}{}", bounds("r.ts_utc", "interval '60 seconds'")), 1);
    format!("{view} AS {alias}")
}

const MINUTES_WHERE: &str = "WHERE m.scope = 'live' AND m.source = 'local_poll'";
const REPLACED_WHERE: &str = "WHERE r.series_key = m.series_key AND r.scope = 'live' AND r.source = 'local_poll'";

/// Node `ALL_FINE_SAMPLES_SQL` (wortgleich).
pub fn all_fine_samples_sql() -> String {
    format!(
        "(
  -- Ohne id: Ältere Installationen haben die Spalte nicht (Migration 014), gelesen wird sie nie.
  SELECT series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, value_text, unit, meta_json,
         CASE WHEN value_num IS NULL THEN 0 ELSE 1 END AS sample_n, value_num AS sample_sum, resolution_seconds AS weight_s
    FROM timeseries_samples
  UNION ALL
  SELECT m.series_key, m.scope, m.source, 'raw'::text, m.bucket_ts,
         -- Breite der Minute (Zusammenfassen, Anzeige): höchstens 60 s. Bei unregelmäßiger Abfrage deckt eine Minute auch
         -- einmal 61 s ab; das Energiegewicht dafür steht in weight_s.
         LEAST(GREATEST(ROUND(COALESCE(m.covered_s, 60))::int, 1), 60),
         -- Zähler und Zustände: letzter Wert der Minute (wie tierValueKind), sonst das Mittel.
         CASE WHEN {} THEN m.value_last ELSE m.value_avg END,
         m.value_text, m.unit, NULL,
         -- Für Mittelwerte über mehrere Minuten: Zahl und Summe der Proben (AVG über Zeilen gewichtete sonst jede Minute gleich).
         m.n_num, m.value_sum, GREATEST(ROUND(COALESCE(m.covered_s, 60))::int, 1)
    FROM timeseries_samples_1m m
   WHERE m.scope = 'live' AND m.source = 'local_poll'
     AND m.bucket_ts >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)
     -- Nur Einzelzeilen, die selbst in eine Minute gehören würden (gültig, unter 15 min Auflösung), ersetzen sie.
     -- Abgleich über die Minute als Gleichheit (Hash-Anti-Join), nie je Minute einzeln suchen: Jede Einzelsuche entpackt
     -- in komprimierten Blöcken, ein Tag einer Reihe brauchte so an der .60-Kopie über 3 min statt 0,05 s (02.12.2026).
     -- Einzelzeilen vor dem Start der Minutenwerte können keine Minute ersetzen (die gibt es dort nicht).
     AND NOT EXISTS (SELECT 1 FROM timeseries_samples r
                      WHERE r.series_key = m.series_key AND r.scope = 'live' AND r.source = 'local_poll'
                        AND r.ts_utc >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)
                        AND date_bin(interval '60 seconds', r.ts_utc, TIMESTAMPTZ 'epoch') = m.bucket_ts
                        AND r.resolution_seconds < 900 AND r.quality <> 'invalid')
)",
        tier_last_value_sql("m.series_key", "m.unit")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeitraum_steht_in_allen_teilen_der_sicht() {
        let s = fine_from_between("x", true, Some("2026-12-13T00:00:00.000Z"), Some("2026-12-14T00:00:00.000Z"));
        assert!(s.contains("FROM timeseries_samples WHERE true AND ts_utc >= TIMESTAMPTZ '2026-12-13T00:00:00.000Z' AND ts_utc < "));
        assert!(s.contains("m.source = 'local_poll' AND m.bucket_ts >= TIMESTAMPTZ '2026-12-13T00:00:00.000Z' AND m.bucket_ts < "));
        assert!(s.contains("r.ts_utc >= TIMESTAMPTZ '2026-12-13T00:00:00.000Z' - interval '60 seconds'"));
        assert!(s.contains("r.ts_utc < TIMESTAMPTZ '2026-12-14T00:00:00.000Z' + interval '60 seconds'"));
        // Ohne Minuten-Tabellen, ohne Grenzen oder mit fremdem Text: die Sicht wie bisher.
        assert_eq!(fine_from_between("x", false, Some("2026-12-13T00:00:00.000Z"), None), fine_from("x", false));
        assert_eq!(fine_from_between("x", true, None, None), fine_from("x", true));
        assert_eq!(fine_from_between("x", true, Some("2026-12-13' OR '1'='1"), None), fine_from("x", true));
    }
}
