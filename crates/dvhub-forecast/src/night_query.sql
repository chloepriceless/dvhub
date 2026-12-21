
    WITH n AS (
      SELECT
        (slot_start_utc AT TIME ZONE 'Europe/Berlin')::date AS local_date,
        EXTRACT(HOUR FROM slot_start_utc AT TIME ZONE 'Europe/Berlin')::int AS h,
        series_key,
        value_num * 4000 AS w
      FROM energy_slots_15m
      WHERE series_key IN ('load_power_w', 'grid_import_w')
        AND unit = 'kWh'
        AND source_kind IN ('vrm_import', 'local_live')
        AND slot_start_utc >= NOW() - ($1 || ' days')::interval
    )
    SELECT
      (CASE WHEN h >= $2 THEN local_date
            ELSE local_date - INTERVAL '1 day' END)::date AS night_date,
      h,
      series_key,
      AVG(w) AS avg_w,
      COUNT(*) AS n
    FROM n
    WHERE {NIGHT_PRED}
    GROUP BY 1, 2, 3
    ORDER BY 1, 2
  