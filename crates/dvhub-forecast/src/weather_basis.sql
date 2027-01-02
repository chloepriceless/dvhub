-- Gespeichertes Wetter einmalig umstellen. Bisher trug eine Zeile von Open-Meteo die Einstrahlung der Stunde VOR ihrem
-- Zeitpunkt, jetzt die der Stunde danach; Wind lag in km/h in `wind_speed_ms`. `ts_basis` NULL = alter Stand. Die Werte
-- werden verschoben bzw. umgerechnet, nichts geht verloren. Neue Zeilen bekommen die 1 von selbst.
-- Rückweg auf 1.1.1: Was die alte Version dann schreibt, bekommt ebenfalls die 1 und behält den alten Zeitbezug. Die
-- Prognose ab heute ersetzt der nächste Abruf der neuen Version; falsch bleibt nur die Vergangenheit aus dieser Zeit.
ALTER TABLE weather_forecasts ADD COLUMN IF NOT EXISTS ts_basis SMALLINT;
ALTER TABLE weather_forecasts ALTER COLUMN ts_basis SET DEFAULT 1;
ALTER TABLE weather_observed ADD COLUMN IF NOT EXISTS ts_basis SMALLINT;
ALTER TABLE weather_observed ALTER COLUMN ts_basis SET DEFAULT 1;

-- Alle Teile eines WITH sehen den Stand vor der Anweisung.
WITH old AS (
  SELECT provider, ts_utc, ghi_wm2, dni_wm2, dhi_wm2 FROM weather_forecasts WHERE provider = 'open_meteo' AND ts_basis IS NULL
), earliest AS (
  INSERT INTO weather_forecasts (provider, ts_utc, ghi_wm2, dni_wm2, dhi_wm2, ts_basis)
  SELECT o.provider, o.ts_utc - INTERVAL '1 hour', o.ghi_wm2, o.dni_wm2, o.dhi_wm2, 1 FROM old o
  WHERE NOT EXISTS (SELECT 1 FROM weather_forecasts x WHERE x.provider = o.provider AND x.ts_utc = o.ts_utc - INTERVAL '1 hour')
  ON CONFLICT (provider, ts_utc) DO NOTHING
), moved AS (
  SELECT o.provider, o.ts_utc, n.ghi_wm2, n.dni_wm2, n.dhi_wm2 FROM old o
  LEFT JOIN old n ON n.provider = o.provider AND n.ts_utc = o.ts_utc + INTERVAL '1 hour'
)
UPDATE weather_forecasts w SET ghi_wm2 = m.ghi_wm2, dni_wm2 = m.dni_wm2, dhi_wm2 = m.dhi_wm2,
  wind_speed_ms = w.wind_speed_ms / 3.6, ts_basis = 1
FROM moved m WHERE w.provider = m.provider AND w.ts_utc = m.ts_utc;

-- Wind aus Weather4Lox (ebenfalls km/h).
UPDATE weather_forecasts SET wind_speed_ms = CASE WHEN wind_speed_ms >= 0 THEN wind_speed_ms / 3.6 END, ts_basis = 1
WHERE provider = 'mqtt' AND ts_basis IS NULL;

WITH old AS (
  SELECT source, ts_utc, ghi_wm2, resolution_seconds FROM weather_observed WHERE source = 'open_meteo_archive' AND ts_basis IS NULL
), earliest AS (
  INSERT INTO weather_observed (source, ts_utc, ghi_wm2, resolution_seconds, ts_basis)
  SELECT o.source, o.ts_utc - INTERVAL '1 hour', o.ghi_wm2, o.resolution_seconds, 1 FROM old o
  WHERE NOT EXISTS (SELECT 1 FROM weather_observed x WHERE x.source = o.source AND x.ts_utc = o.ts_utc - INTERVAL '1 hour')
  ON CONFLICT (source, ts_utc) DO NOTHING
), moved AS (
  SELECT o.source, o.ts_utc, n.ghi_wm2 FROM old o
  LEFT JOIN old n ON n.source = o.source AND n.ts_utc = o.ts_utc + INTERVAL '1 hour'
)
UPDATE weather_observed w SET ghi_wm2 = m.ghi_wm2, ts_basis = 1
FROM moved m WHERE w.source = m.source AND w.ts_utc = m.ts_utc;

-- Ab wann die Schnappschüsse der wettergerechneten Dienste zur neuen Zeitlage passen.
CREATE TABLE IF NOT EXISTS pv_learning_basis (key TEXT PRIMARY KEY, at TIMESTAMPTZ NOT NULL DEFAULT NOW());
INSERT INTO pv_learning_basis (key) VALUES ('weather') ON CONFLICT (key) DO NOTHING;
-- Ab wann die pvlib-Schnappschüsse mit Systemverlust und Einfallswinkel gerechnet sind.
INSERT INTO pv_learning_basis (key) VALUES ('pvlib') ON CONFLICT (key) DO NOTHING;
-- Ab wann die Schnappschüsse von pvnode, Solcast, VRM und Forecast.Solar den richtigen Zeitbezug tragen.
INSERT INTO pv_learning_basis (key) VALUES ('services') ON CONFLICT (key) DO NOTHING;
-- Viertelstunden, in denen die Erzeugung begrenzt war: weder gelernt noch als Wetter gewertet.
CREATE TABLE IF NOT EXISTS pv_curtailed_slots (slot_utc TIMESTAMPTZ PRIMARY KEY, reason TEXT NOT NULL);
