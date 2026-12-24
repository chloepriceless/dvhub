INSERT INTO timeseries_samples(series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit)
SELECT 'upd111_'||(g%3), 'live', 'test', 'good', date_trunc('minute', now()) - (g||' minutes')::interval, 60, g*1.5, 'W' FROM generate_series(10,1209) g;
