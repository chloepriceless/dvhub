-- Migration 028: eigene 5-s-Live-Werte als Minutenwerte und Pakete (Christin 01./02.12.2026, Schreiblast).
--
-- Die eigenen 5-s-Werte (scope 'live', source 'local_poll') stehen nicht mehr einzeln in timeseries_samples.
-- services/live-minutes.js bildet im RAM ihre Minutenwerte (in timeseries_samples_1m, Migration 027) und packt die
-- 5-s-Werte selbst alle 15 Minuten verlustfrei in telemetry_raw_packs (7 Tage). telemetry_live_batches merkt sich
-- jedes geschriebene Paket: Eine Wiederholung nach einem Fehler zählt dadurch nie doppelt (Energie, Minutenwerte).
-- telemetry_live_since: ab wann der neue Weg schreibt (für ALL_FINE_SAMPLES_SQL in services/live-minutes.js).
--
-- Reversal:
--   DROP TABLE IF EXISTS telemetry_live_batches, telemetry_raw_packs, telemetry_live_since;
--   DELETE FROM schema_migrations WHERE version = 28;

BEGIN;

CREATE TABLE IF NOT EXISTS telemetry_live_batches (
  batch_id   TEXT PRIMARY KEY,
  written_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS telemetry_raw_packs (
  id           BIGSERIAL PRIMARY KEY,
  bucket_start TIMESTAMPTZ NOT NULL,
  first_ts     TIMESTAMPTZ NOT NULL,
  last_ts      TIMESTAMPTZ NOT NULL,
  rows         INTEGER NOT NULL,
  format       INTEGER NOT NULL,
  data         BYTEA NOT NULL,
  created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
ALTER TABLE telemetry_raw_packs ALTER COLUMN data SET STORAGE EXTERNAL;
CREATE INDEX IF NOT EXISTS idx_telemetry_raw_packs_bucket ON telemetry_raw_packs (bucket_start);

CREATE TABLE IF NOT EXISTS telemetry_live_since (
  id         TEXT PRIMARY KEY,
  started_at TIMESTAMPTZ NOT NULL
);

INSERT INTO schema_migrations (version, description, applied_at)
VALUES (28, 'Eigene 5-s-Live-Werte als Minutenwerte und 15-min-Pakete (telemetry_live_batches, telemetry_raw_packs, telemetry_live_since)', NOW())
ON CONFLICT (version) DO NOTHING;

COMMIT;
