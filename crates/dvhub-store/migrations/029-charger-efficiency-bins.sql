-- Migration 029: Ladekurve des Wechselrichters (AC → Akku-DC) je Tag und feinem Lastbereich.
--
-- Christin 2026-12-18 (Option a): OHMRAKEL bekommt neben der Entladekurve (Migration 022) eine Ladekurve. Gleiche festen
-- Lastbereiche (EFFICIENCY_BIN_EDGES, relativ zur Nennleistung pnom_w), jeder berechnete Tag hat ALLE Bins (0-Zeilen
-- eingeschlossen) — daran erkennt der Job, dass der Tag fertig ist.
--
--   ac_wh           AC-Energie, die der Wechselrichter aus dem Netz aufnimmt (Laden)
--   dc_wh           Energie, die davon in den Akku fließt
--   seconds/samples Datenbasis
--   pnom_w          Nennleistung, mit der die Bins gebildet wurden
--
-- Reversal:
--   DROP TABLE IF EXISTS charger_efficiency_bins_daily;
--   DELETE FROM schema_migrations WHERE version = 29;

BEGIN;

CREATE TABLE IF NOT EXISTS charger_efficiency_bins_daily (
  day DATE NOT NULL,
  bin SMALLINT NOT NULL CHECK (bin >= 0 AND bin < 64),
  ac_wh DOUBLE PRECISION NOT NULL DEFAULT 0,
  dc_wh DOUBLE PRECISION NOT NULL DEFAULT 0,
  seconds DOUBLE PRECISION NOT NULL DEFAULT 0,
  samples INTEGER NOT NULL DEFAULT 0,
  pnom_w DOUBLE PRECISION NOT NULL,
  computed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (day, bin)
);

INSERT INTO schema_migrations (version, description, applied_at)
VALUES (29, 'charger_efficiency_bins_daily — Ladekurve AC→Akku-DC je Tag und Lastbereich', NOW())
ON CONFLICT (version) DO NOTHING;

COMMIT;
