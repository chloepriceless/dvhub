-- Erfundene, feste Füllung für den Vergleich der Historie-Karten gegen Node (`viz_db_vergleich.rs`).
-- Keine echten Anlagendaten; alles aus generate_series und Formeln (kein random(), keine Uhrzeit), also bei jedem
-- Lauf gleich. Voraussetzung: Schema von `ensure_pg_schema` + Migrationen (Node `db/migrations`).
--
-- Preise (price_ct_kwh, ct/kWh; Reihe `history`, Quelle epex):
--   * Stundenpreise 2025-07-01 .. 2025-09-30 22:00 UTC, danach Viertelstunden bis 2026-12-12 (17 Monate)
--   * Wochenende mittags und Apr-Jun mittags negativ (Berliner Wochentag)
--   * Ganz negativer Monat: 2025-11; ganz negative Woche Mo-So 2026-05-04..10 (Berliner Tage)
--   * lückenlos negative Zeiträume über Mitternacht, Monats-, Jahres- und beide Zeitumstellungen
--   * Lücken: jede 29. Viertelstunde, ganzer Tag 2026-02-10, 2026-08-15 03-05 UTC; NULL (n%211=5), 0 (n%173=7)
--   * zusätzliche Zeile neben dem Raster (n%997=3, +7 min) und Vorhersage-Zeilen (scope forecast) 2026-12-01..12
--   * Schaltjahr: 2028-02-27 .. 2028-03-02
SET TIME ZONE 'UTC';

-- Alle Werte sind Vielfache von 1/1024: binär exakt, damit Summen und Mittel (AVG/SUM in SQL) nicht von der
-- Reihenfolge abhängen, in der Postgres die Zeilen liest (sonst kippt die Rundung auf drei Stellen bei Gleichständen).
CREATE OR REPLACE FUNCTION pg_temp.vk_q(x double precision) RETURNS double precision LANGUAGE sql IMMUTABLE AS $f$
  SELECT round(x * 1024) / 1024.0
$f$;

CREATE OR REPLACE FUNCTION pg_temp.vk_preis(t timestamptz) RETURNS double precision LANGUAGE sql IMMUTABLE AS $f$
  SELECT (CASE
    WHEN (t >= '2025-11-01T00:00:00Z' AND t < '2025-12-01T00:00:00Z')
      OR (t >= '2026-05-03T22:00:00Z' AND t < '2026-05-10T22:00:00Z')
      OR (t >= '2025-12-31T20:00:00Z' AND t < '2026-01-01T04:00:00Z')
      OR (t >= '2026-02-28T21:00:00Z' AND t < '2026-03-01T03:00:00Z')
      OR (t >= '2026-06-30T20:00:00Z' AND t < '2026-07-01T02:00:00Z')
      OR (t >= '2026-03-28T22:00:00Z' AND t < '2026-03-29T06:00:00Z')
      OR (t >= '2026-10-24T20:00:00Z' AND t < '2026-10-25T04:00:00Z')
      OR (t >= '2025-10-25T20:00:00Z' AND t < '2025-10-26T04:00:00Z')
      OR (t >= '2026-12-05T22:00:00Z' AND t < '2026-12-06T22:00:00Z')
    THEN -(abs(b.v) + 0.5)
    ELSE b.v END)::double precision
  FROM (SELECT pg_temp.vk_q((9 + 7 * sin((h.h - 6) / 24.0 * 2 * pi()) + 3 * cos(extract(doy FROM t) * 0.9)
      - CASE WHEN extract(dow FROM t AT TIME ZONE 'Europe/Berlin') IN (0, 6) AND h.h BETWEEN 9.5 AND 14.5 THEN 14 ELSE 0 END
      - CASE WHEN extract(month FROM t AT TIME ZONE 'Europe/Berlin') IN (4, 5, 6) AND h.h BETWEEN 10 AND 14 THEN 6 ELSE 0 END)::double precision) AS v
    FROM (SELECT extract(hour FROM t) + extract(minute FROM t) / 60.0 AS h) h) b
$f$;

-- Stundenpreise (vor der Umstellung auf Viertelstunden).
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'price_ct_kwh', 'history', 'epex', 'ok', t, 3600,
       CASE WHEN extract(epoch FROM t)::bigint / 3600 % 61 = 5 THEN NULL ELSE pg_temp.vk_preis(t) END, 'ct/kWh'
FROM generate_series('2025-07-01T00:00:00Z'::timestamptz, '2025-09-30T21:00:00Z'::timestamptz, interval '1 hour') t;

-- Viertelstundenpreise.
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'price_ct_kwh', 'history', 'epex', 'ok', t, 900,
       CASE WHEN n % 211 = 5 THEN NULL WHEN n % 173 = 7 THEN 0 ELSE pg_temp.vk_preis(t) END, 'ct/kWh'
FROM (SELECT t, (extract(epoch FROM t) / 900)::bigint AS n
        FROM generate_series('2025-09-30T22:00:00Z'::timestamptz, '2026-12-11T23:45:00Z'::timestamptz, interval '15 minutes') t) q
WHERE n % 29 <> 0
  AND NOT (t >= '2026-02-10T00:00:00Z' AND t < '2026-02-11T00:00:00Z')
  AND NOT (t >= '2026-08-15T03:00:00Z' AND t < '2026-08-15T05:00:00Z');

-- Zeilen neben dem Raster und Vorhersage-Zeilen auf denselben Zeitpunkten (zählen im Mittel mit).
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'price_ct_kwh', 'history', 'epex_nachtrag', 'ok', t + interval '7 minutes', 900, pg_temp.vk_q(pg_temp.vk_preis(t) + 2.3), 'ct/kWh'
FROM (SELECT t, (extract(epoch FROM t) / 900)::bigint AS n
        FROM generate_series('2026-03-01T00:00:00Z'::timestamptz, '2026-09-01T00:00:00Z'::timestamptz, interval '15 minutes') t) q
WHERE n % 997 = 3;
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'price_ct_kwh', 'forecast', 'epex_da', 'ok', t, 900, pg_temp.vk_q(pg_temp.vk_preis(t) + 1.1), 'ct/kWh'
FROM generate_series('2026-12-01T00:00:00Z'::timestamptz, '2026-12-11T23:45:00Z'::timestamptz, interval '15 minutes') t;

-- Schaltjahr 2028 (nur Preise).
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'price_ct_kwh', 'history', 'epex', 'ok', t, 900, pg_temp.vk_preis(t), 'ct/kWh'
FROM generate_series('2028-02-27T00:00:00Z'::timestamptz, '2028-03-02T23:45:00Z'::timestamptz, interval '15 minutes') t;

-- Energie je Viertelstunde (kWh): VRM-Import bis Juli 2026, eigene Werte ab März 2026 (zum Teil unvollständig).
CREATE TEMP TABLE vk_slot AS
SELECT t, (extract(epoch FROM t) / 900)::bigint AS n,
       extract(hour FROM t) + extract(minute FROM t) / 60.0 AS h,
       greatest(0, sin(pi() * ((extract(hour FROM t) + extract(minute FROM t) / 60.0) - 5) / 14.0))
         * (0.55 + 0.45 * sin(2 * pi() * (extract(doy FROM t) - 80) / 365.0)) * 1.2 AS pv,
       0.12 + 0.05 * sin(2 * pi() * extract(hour FROM t) / 24.0) + 0.03 * (((extract(epoch FROM t) / 900)::bigint) % 7) / 7.0 AS lastw
FROM generate_series('2025-09-01T00:00:00Z'::timestamptz, '2026-12-11T23:45:00Z'::timestamptz, interval '15 minutes') t
WHERE (extract(epoch FROM t) / 900)::bigint % 53 <> 0;

CREATE TEMP TABLE vk_reihe AS
SELECT t, n, 'pv_total_w' AS k, CASE WHEN n % 97 = 3 THEN NULL ELSE pg_temp.vk_q(pv::double precision) END AS v FROM vk_slot
UNION ALL SELECT t, n, 'load_power_w', pg_temp.vk_q(lastw::double precision) FROM vk_slot
UNION ALL SELECT t, n, 'grid_import_w', CASE WHEN n % 89 = 4 THEN 0 ELSE pg_temp.vk_q(greatest(0, lastw - pv * 0.8)::double precision) END FROM vk_slot
UNION ALL SELECT t, n, 'grid_export_w',
       -- Export > 0 auch bei negativem Preis (Mittag Wochenende) und etwas Export nachts (Messrauschen)
       pg_temp.vk_q((greatest(0, pv * 0.8 - lastw) + CASE WHEN n % 61 = 2 THEN 0.02 ELSE 0 END)::double precision) FROM vk_slot
UNION ALL SELECT t, n, 'battery_charge_w', pg_temp.vk_q(least(greatest(0, pv * 0.8 - lastw) * 0.5, 0.3)::double precision) FROM vk_slot
UNION ALL SELECT t, n, 'battery_discharge_w', CASE WHEN pv = 0 THEN pg_temp.vk_q(least(lastw * 0.6, 0.2)::double precision) ELSE 0 END FROM vk_slot
UNION ALL SELECT t, n, 'second_battery_charge_w', pg_temp.vk_q((least(greatest(0, pv * 0.8 - lastw) * 0.2, 0.1))::double precision) FROM vk_slot WHERE t >= '2026-06-01T00:00:00Z'
UNION ALL SELECT t, n, 'second_battery_discharge_w', CASE WHEN pv = 0 THEN pg_temp.vk_q(least(lastw * 0.2, 0.08)::double precision) ELSE 0 END FROM vk_slot WHERE t >= '2026-06-01T00:00:00Z';

-- VRM-Import (bis 2026-07-01)
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json)
SELECT t, k, 'vrm_import', 'ok', pg_temp.vk_q((v * CASE WHEN n % 13 = 0 THEN 1.05 ELSE 1 END)::double precision), 'kWh', NULL FROM vk_reihe
WHERE t < '2026-07-01T00:00:00Z';
-- eigene Werte (ab 2026-03-01): meist vollständig, jede 11. Viertelstunde mit zu wenig Abdeckung
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json)
SELECT t, k, 'local_live', 'ok', v, 'kWh',
       CASE WHEN n % 11 = 0 THEN '{"coverageS":600,"samples":120,"maxResS":5}' ELSE '{"coverageS":900,"samples":180,"maxResS":5}' END
FROM vk_reihe WHERE t >= '2026-03-01T00:00:00Z';
-- alte Zeilen in Watt (zählen nicht)
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json)
SELECT t, 'grid_import_w', 'vrm_import', 'ok', 500, 'W', NULL FROM vk_slot WHERE t < '2025-10-01T00:00:00Z' AND n % 3 = 0
ON CONFLICT DO NOTHING;

-- Ladestand und Leistungen als Messwerte: Viertelstunden (history) für alles, 5-Minuten-Werte (live) die letzten Tage.
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'battery_soc_pct', 'history', 'vrm', 'ok', t, 900,
       pg_temp.vk_q(50 + 40 * sin(2 * pi() * (extract(epoch FROM t) / 86400.0) + (extract(doy FROM t)) * 0.1)), '%'
FROM vk_slot WHERE n % 5 <> 1;
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT k, 'history', 'vrm', 'ok', t, 900, pg_temp.vk_q(v * 4000), 'W'
FROM vk_reihe WHERE v IS NOT NULL AND k IN ('pv_total_w', 'load_power_w', 'battery_charge_w', 'battery_discharge_w') AND t >= '2026-11-01T00:00:00Z';
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT k, 'live', 'poll', 'ok', t5, 300, pg_temp.vk_q(v * 4000), 'W'
FROM (SELECT k, t + g * interval '5 minutes' AS t5, v FROM vk_reihe, generate_series(0, 2) g
       WHERE v IS NOT NULL AND k IN ('pv_total_w', 'load_power_w') AND t >= '2026-12-05T00:00:00Z') z;

-- Tagesaggregat Wirkungsgrad
INSERT INTO inverter_efficiency_daily (day, bucket, ac_wh, dc_wh, seconds, samples, pnom_w)
SELECT d::date, b, pg_temp.vk_q(900 + 40 * sin(extract(doy FROM d))) * CASE WHEN b = 'full' THEN 2 ELSE 1 END,
       pg_temp.vk_q(1000 + 40 * sin(extract(doy FROM d))) * CASE WHEN b = 'full' THEN 2 ELSE 1 END,
       CASE WHEN extract(day FROM d) = 3 THEN 0 ELSE 40000 END, CASE WHEN extract(day FROM d) = 3 THEN 0 ELSE 8000 END, 10000
FROM generate_series('2025-10-01'::date, '2026-12-10'::date, interval '1 day') d, (VALUES ('base'), ('full')) AS x(b);

-- Wetter (für die Streuungskarte)
CREATE TABLE IF NOT EXISTS weather_forecasts (
  id BIGSERIAL PRIMARY KEY,
  provider TEXT NOT NULL DEFAULT 'open_meteo',
  ts_utc TIMESTAMPTZ NOT NULL,
  ghi_wm2 DOUBLE PRECISION,
  dni_wm2 DOUBLE PRECISION,
  dhi_wm2 DOUBLE PRECISION,
  temperature_c DOUBLE PRECISION,
  wind_speed_ms DOUBLE PRECISION,
  cloud_cover_pct DOUBLE PRECISION,
  visibility_m DOUBLE PRECISION,
  humidity_pct DOUBLE PRECISION,
  fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  UNIQUE(provider, ts_utc)
);
INSERT INTO weather_forecasts (provider, ts_utc, ghi_wm2)
SELECT 'open_meteo', t, CASE WHEN extract(hour FROM t) % 11 = 4 THEN NULL
       ELSE pg_temp.vk_q(greatest(0, sin(pi() * (extract(hour FROM t) - 5) / 14.0)) * 600 * (0.4 + 0.6 * abs(sin(extract(doy FROM t))))) END
FROM generate_series('2025-10-01T00:00:00Z'::timestamptz, '2026-12-11T23:00:00Z'::timestamptz, interval '1 hour') t;

DROP TABLE vk_reihe;
DROP TABLE vk_slot;
ANALYZE;
