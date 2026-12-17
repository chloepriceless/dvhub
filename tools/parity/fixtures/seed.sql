-- tools/parity/fixtures/seed.sql — kleine synthetische Historie für die Vergleichsbank (Welle 0).
--
-- 14 volle Tage 24.11.–07.12.2026 (Europe/Berlin) in 15-min-Slots, rein rechnerisch (keine echten Messwerte):
--   * energy_slots_15m, source_kind 'local_live', vollständige Abdeckung (coverageS 900) – Energiebilanz geht auf;
--   * Day-Ahead-Preise in timeseries_samples (scope 'history', source 'price_backfill', 15 min) wie der Preis-Backfill.
-- Deterministisch: gleiche Datei → gleiche Zeilen. Wird von seed-db.mjs nach Nodes Schema-Aufbau eingespielt.
BEGIN;

WITH slots AS (
  SELECT ts,
         EXTRACT(EPOCH FROM (ts AT TIME ZONE 'Europe/Berlin')::time) / 3600.0 AS h,
         EXTRACT(DAY FROM ts AT TIME ZONE 'Europe/Berlin')::int AS d
    FROM generate_series(TIMESTAMPTZ '2026-11-24 00:00:00 Europe/Berlin',
                         TIMESTAMPTZ '2026-12-07 23:45:00 Europe/Berlin', INTERVAL '15 minutes') AS ts
), flows AS (
  SELECT ts, h, d,
         round((GREATEST(0, sin(pi() * (h - 8.0) / 8.0)) * (2.0 + 0.1 * (d % 5)))::numeric, 4)::float8 AS pv,
         round((0.25 + 0.08 * cos(pi() * h / 12.0) + 0.02 * (d % 3))::numeric, 4)::float8 AS load
    FROM slots
), split AS (
  SELECT ts, h, pv, load,
         LEAST(pv, load) AS solar_direct,
         CASE WHEN h < 7 OR h >= 18 THEN round((0.4 * load)::numeric, 4)::float8 ELSE 0 END AS batt_dis
    FROM flows
), rows AS (
  SELECT ts, pv, solar_direct, batt_dis,
         LEAST(pv - solar_direct, 0.8) AS solar_to_batt,
         GREATEST(0, pv - solar_direct - LEAST(pv - solar_direct, 0.8)) AS solar_to_grid,
         GREATEST(0, load - solar_direct - batt_dis) AS grid_use
    FROM split
)
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json, created_at, updated_at)
SELECT r.ts, k.series_key, 'local_live', 'raw_derived', k.v, 'kWh',
       '{"maxResS": 2, "samples": 450, "coverageS": 900}', TIMESTAMPTZ '2026-12-08 00:00:00+00', TIMESTAMPTZ '2026-12-08 00:00:00+00'
  FROM rows r
 CROSS JOIN LATERAL (VALUES
   ('pv_total_w', r.pv),
   ('solar_direct_use_w', r.solar_direct),
   ('solar_to_battery_w', r.solar_to_batt),
   ('solar_to_grid_w', r.solar_to_grid),
   ('battery_charge_w', r.solar_to_batt),
   ('battery_discharge_w', r.batt_dis),
   ('battery_direct_use_w', r.batt_dis),
   ('battery_to_grid_w', 0::float8),
   ('grid_to_battery_w', 0::float8),
   ('grid_direct_use_w', r.grid_use),
   ('grid_import_w', r.grid_use),
   ('grid_export_w', r.solar_to_grid),
   ('grid_total_w', r.solar_to_grid - r.grid_use)
 ) AS k(series_key, v);

WITH slots AS (
  SELECT ts, EXTRACT(EPOCH FROM (ts AT TIME ZONE 'Europe/Berlin')::time) / 3600.0 AS h,
         EXTRACT(DAY FROM ts AT TIME ZONE 'Europe/Berlin')::int AS d
    FROM generate_series(TIMESTAMPTZ '2026-11-24 00:00:00 Europe/Berlin',
                         TIMESTAMPTZ '2026-12-08 23:45:00 Europe/Berlin', INTERVAL '15 minutes') AS ts
), p AS (
  SELECT ts, round((85 + 35 * sin(pi() * (h - 6.0) / 12.0) + 4 * (d % 4) - CASE WHEN h BETWEEN 11 AND 14 THEN 30 ELSE 0 END)::numeric, 2)::float8 AS eur_mwh
    FROM slots
)
INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit, created_at)
SELECT k.series_key, 'history', 'price_backfill', 'backfilled', p.ts, 900, k.v, k.unit, TIMESTAMPTZ '2026-12-08 00:00:00+00'
  FROM p CROSS JOIN LATERAL (VALUES
    ('price_eur_mwh', p.eur_mwh, 'EUR/MWh'),
    ('price_ct_kwh', round((p.eur_mwh / 10.0)::numeric, 3)::float8, 'ct/kWh')
  ) AS k(series_key, v, unit);

COMMIT;
