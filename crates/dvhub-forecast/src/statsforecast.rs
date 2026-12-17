//! Bewusst leer: `services/python-bridge/scripts/load_forecast_sf.py` @84694cce (StatsForecast MSTL/AutoARIMA) wird
//! nicht nachgebaut (A-P13-2). Die Stepwise-ARIMA-Suche mit BFGS-Optimierer und die C++-MSTL-Zerlegung lassen sich
//! nicht auf Referenzgenauigkeit bringen; der Betrieb bleibt wie Node ohne venv (SQL-Wochentagsmittel / VRM / konstant,
//! Haken [`crate::load_forecast::StatsForecastLoad`] = `None`). Begründung: `docs/abweichungen/P13.md`.
