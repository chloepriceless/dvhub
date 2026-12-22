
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
  CREATE INDEX IF NOT EXISTS idx_weather_forecasts_ts ON weather_forecasts(ts_utc);

  -- T-CURTAIL (2026-06-14): IMMUTABLE observed-weather time-series, deliberately
  -- separate from the overwriting weather_forecasts cache. Feeds the
  -- irradiance-calibrated curtailment estimator (.planning/T-CURTAIL-IRRADIANCE-DESIGN.md
  -- §3a/§10). NOT pruned by runSmartRetention — historical GHI is productive data
  -- (needed to recompute past curtailed-PV). One row per (source, ts_utc); source
  -- e.g. 'open_meteo_archive' (universal backfill) or 'loxone_measured' (live).
  CREATE TABLE IF NOT EXISTS weather_observed (
    id BIGSERIAL PRIMARY KEY,
    source TEXT NOT NULL,
    ts_utc TIMESTAMPTZ NOT NULL,
    ghi_wm2 DOUBLE PRECISION,
    temperature_c DOUBLE PRECISION,
    resolution_seconds INTEGER,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(source, ts_utc)
  );
  CREATE INDEX IF NOT EXISTS idx_weather_observed_ts ON weather_observed(ts_utc);

  -- T-CURTAIL Inkrement 2b: persisted PV<->GHI calibration slopes, one row per
  -- (array, month, elevation-band) bin. Auditable + reusable; refit only when
  -- inputs_hash changes. Replace-upsert (a refit overwrites, never accumulates).
  CREATE TABLE IF NOT EXISTS pv_calibration (
    array_id TEXT NOT NULL,
    month SMALLINT NOT NULL,
    elev_band SMALLINT NOT NULL,
    slope DOUBLE PRECISION,
    sample_count INTEGER NOT NULL DEFAULT 0,
    trusted BOOLEAN NOT NULL DEFAULT FALSE,
    p_ac_rated DOUBLE PRECISION,
    inputs_hash TEXT,
    computed_from TEXT,
    computed_to TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(array_id, month, elev_band)
  );

  CREATE TABLE IF NOT EXISTS pv_forecasts (
    id BIGSERIAL PRIMARY KEY,
    model TEXT NOT NULL,
    ts_utc TIMESTAMPTZ NOT NULL,
    power_w DOUBLE PRECISION NOT NULL,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 0.3,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    meta_json TEXT,
    UNIQUE(model, ts_utc),
    -- Plan 08-08 Task 1: confidence is a probability scalar in [0,1]; values
    -- outside that range mean the producer is broken. Reject at write time so
    -- downstream merge logic can trust the field as a weight.
    CONSTRAINT pv_forecasts_confidence_range
      CHECK (confidence IS NULL OR (confidence >= 0.0 AND confidence <= 1.0))
  );
  CREATE INDEX IF NOT EXISTS idx_pv_forecasts_ts ON pv_forecasts(ts_utc);

  CREATE TABLE IF NOT EXISTS load_forecasts (
    id BIGSERIAL PRIMARY KEY,
    model TEXT NOT NULL DEFAULT 'sql_weekday',
    ts_utc TIMESTAMPTZ NOT NULL,
    power_w DOUBLE PRECISION NOT NULL,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 0.3,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    meta_json TEXT,
    UNIQUE(model, ts_utc)
  );
  CREATE INDEX IF NOT EXISTS idx_load_forecasts_ts ON load_forecasts(ts_utc);

  CREATE TABLE IF NOT EXISTS forecast_accuracy (
    id BIGSERIAL PRIMARY KEY,
    forecast_type TEXT NOT NULL,
    model TEXT NOT NULL,
    evaluation_date DATE NOT NULL,
    mae DOUBLE PRECISION,
    rmse DOUBLE PRECISION,
    mape DOUBLE PRECISION,
    sample_count INTEGER,
    confidence_score DOUBLE PRECISION,
    meta_json TEXT,
    UNIQUE(forecast_type, model, evaluation_date),
    -- Plan 08-08 Task 1: error metrics are non-negative by definition (REPOLENS
    -- database/data-integrity/011). A negative MAE/RMSE/MAPE almost always
    -- indicates a sign error in the producer; sample_count below zero is nonsense.
    CONSTRAINT forecast_accuracy_mae_nonneg CHECK (mae IS NULL OR mae >= 0),
    CONSTRAINT forecast_accuracy_rmse_nonneg CHECK (rmse IS NULL OR rmse >= 0),
    CONSTRAINT forecast_accuracy_mape_nonneg CHECK (mape IS NULL OR mape >= 0),
    CONSTRAINT forecast_accuracy_sample_count_nonneg CHECK (sample_count IS NULL OR sample_count >= 0)
  );
  CREATE INDEX IF NOT EXISTS idx_forecast_accuracy_date ON forecast_accuracy(evaluation_date);

  -- Phase 07 FORE-11 / REVIEWS H1: forecast_snapshots with SEPARATE forecast_date + target_date
  -- forecast_date = when the forecast was generated (provenance)
  -- target_date   = which day the slot predicts (accuracy-join key)
  -- Per D-B1 + Pitfall S-2 + REVIEWS.md H1 locked-semantics decision.
  CREATE TABLE IF NOT EXISTS forecast_snapshots (
    forecast_date DATE NOT NULL,
    target_date DATE NOT NULL,
    slot_utc TIMESTAMPTZ NOT NULL,
    layer TEXT NOT NULL,
    power_w DOUBLE PRECISION NOT NULL,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (target_date, slot_utc, layer)
  );
  CREATE INDEX IF NOT EXISTS idx_forecast_snapshots_target_date ON forecast_snapshots(target_date);
  CREATE INDEX IF NOT EXISTS idx_forecast_snapshots_forecast_date ON forecast_snapshots(forecast_date);
  CREATE INDEX IF NOT EXISTS idx_forecast_snapshots_layer ON forecast_snapshots(layer);

  -- pvnode-Nowcast-Tracking (Christin 2026-07-08): pro Tag der Vergleich der
  -- as-served Nowcast-Reruns gegen den Day-Ahead-Snapshot UND gegen die gemessene
  -- PV (Ist). Reine Observability. Ein Row je (provider, evaluation_date).
  CREATE TABLE IF NOT EXISTS forecast_nowcast_accuracy (
    provider TEXT NOT NULL DEFAULT 'pvnode',
    evaluation_date DATE NOT NULL,
    sample_count INTEGER,
    mae_dayahead DOUBLE PRECISION,
    mae_nowcast DOUBLE PRECISION,
    mean_revision DOUBLE PRECISION,
    abs_revision DOUBLE PRECISION,
    improvement_pct DOUBLE PRECISION,
    mean_horizon_min DOUBLE PRECISION,
    computed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (provider, evaluation_date)
  );

  -- Phase 07 FORE-10 D-A5 (re-scoped): client-side quota counter per RESEARCH empirical probe 2026-04-16
  -- Note: billing-month reset semantics are UTC-estimated (first day of calendar month UTC).
  -- Real pvnode billing may use provider-account timezone; for HEMS solo-dev this approximation is acceptable.
  CREATE TABLE IF NOT EXISTS pvnode_quota (
    month_utc DATE PRIMARY KEY,
    calls_used INTEGER NOT NULL DEFAULT 0,
    last_updated TIMESTAMPTZ NOT NULL DEFAULT NOW()
  );

  -- Phase 07 D-B4 + REVIEWS H9: additive MAE columns -- TWO families:
  --   mae_daily_* = raw per-day MAE (written by Plan 04 each evaluation)
  --   mae_7d_*    = rolling 7-day MAE (computed from mae_daily_* via SQL window -- see Plan 04)
  -- Keeping both avoids the anti-pattern of storing single-day MAE in a column named "7d".
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_pvnode DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_solcast DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_pvlib DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_merged DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_ml DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_pvnode DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_solcast DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_pvlib DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_merged DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_ml DOUBLE PRECISION;
  -- Operator request 2026-06-21: weight ALL PV providers by accuracy. The three
  -- providers added to the ensemble in Phase 26-01 (vrm/forecast_solar/open_meteo)
  -- now get their own daily + rolling-7d MAE columns so the inverse-MAE merge can
  -- weight them too (previously only pvnode/solcast/pvlib were accuracy-tracked).
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_vrm DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_forecast_solar DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_daily_open_meteo DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_vrm DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_forecast_solar DOUBLE PRECISION;
  ALTER TABLE forecast_accuracy ADD COLUMN IF NOT EXISTS mae_7d_open_meteo DOUBLE PRECISION;
