-- Stufen-Zeilen ohne Rohzeilen (08:00–09:30 UTC): 1m für 08:00–08:30, 15m für 08:00–09:30
INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min, value_avg, value_min, value_max, value_first, value_last, unit)
SELECT k, 'live', 'local_poll', TIMESTAMPTZ '2026-12-01 08:00:00+00' + make_interval(mins => m), 12, 12, 12 * (100 + m), 60, 5,
       100 + m + (CASE WHEN k = 'load_power_w' THEN 0.25 ELSE 0 END), 90, 140, 100, 101 + m, 'W'
FROM generate_series(0, 29) m, unnest(ARRAY['load_power_w', 'grid_export_w']) k;
INSERT INTO timeseries_samples_15m (series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min, value_avg, value_min, value_max, value_first, value_last, unit)
SELECT k, 'live', 'local_poll', TIMESTAMPTZ '2026-12-01 08:00:00+00' + make_interval(mins => 15 * q), 180, 180, 180 * (200 + q), 900, 5,
       200 + q, 150, 260, 210, 220 + q, 'W'
FROM generate_series(0, 5) q, unnest(ARRAY['load_power_w', 'grid_export_w', 'soc_pct']) k;
