  -- Nebelmodus (1.1.1): eine Zeile je Ortstag der Anlage. weather_forecasts wird überschrieben und taugt nicht als
  -- Archiv; hier bleibt, was gemeldet war, womit gedämpft wurde und was am Ende gemessen wurde. Nur neue Tabellen:
  -- ältere Versionen kennen sie nicht und laufen mit derselben Datenbank weiter.
  CREATE TABLE IF NOT EXISTS pv_fog_days (
    day DATE PRIMARY KEY,
    hours_open_meteo SMALLINT,
    hours_pvnode SMALLINT,
    source TEXT,
    fog BOOLEAN NOT NULL DEFAULT FALSE,
    start_factor DOUBLE PRECISION,
    factor DOUBLE PRECISION,
    raw_kwh DOUBLE PRECISION,
    actual_kwh DOUBLE PRECISION,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
  );

  -- Stündliches Wetter von pvnode (kommt mit der PV-Prognose, kein eigener Abruf). Eigene Tabelle, weil mehrere Leser
  -- weather_forecasts ohne Anbieterfilter lesen. Je Zielstunde zwei Stände: lead_days 1 = vom Vortag, 0 = vom Tag selbst.
  CREATE TABLE IF NOT EXISTS pvnode_weather (
    ts_utc TIMESTAMPTZ NOT NULL,
    lead_days SMALLINT NOT NULL,
    weather_code SMALLINT,
    temperature_c DOUBLE PRECISION,
    wind_speed_ms DOUBLE PRECISION,
    humidity_pct DOUBLE PRECISION,
    precipitation_mm DOUBLE PRECISION,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (ts_utc, lead_days)
  );
