-- Prognosestände je Reihe mit Vorlauf: eine Zeile je (Reihe, Viertelstunde), eine Spalte je Vorlauf. Jede Spalte hält den
-- letzten Stand, der dafür in Frage kam: d0..d5 = vor 06:00 Ortszeit am Tag selbst bzw. k Tage davor, i09/i12 = vor 09/12 Uhr
-- am Tag selbst, r60 = mindestens 60 Minuten vor Beginn, r0 = zuletzt vor Beginn.
CREATE TABLE IF NOT EXISTS pv_forecast_vintages (
  layer TEXT NOT NULL,
  slot_utc TIMESTAMPTZ NOT NULL,
  d0 REAL, d1 REAL, d2 REAL, d3 REAL, d4 REAL, d5 REAL,
  i09 REAL, i12 REAL, r60 REAL, r0 REAL,
  d0_issued_at TIMESTAMPTZ, r60_issued_at TIMESTAMPTZ, r0_issued_at TIMESTAMPTZ,
  PRIMARY KEY (layer, slot_utc)
);
CREATE INDEX IF NOT EXISTS idx_pv_forecast_vintages_slot ON pv_forecast_vintages(slot_utc);
