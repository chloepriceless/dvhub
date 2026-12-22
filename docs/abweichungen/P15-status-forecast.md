# P15 – Abweichung/Annahme: `/api/status` projiziert `forecast`

Auftrag: „/api/status – forecast als Kurzfassung“ (Test `crates/dvhub-api/tests/status_forecast.rs`).

## Umsetzung

* `crates/dvhub-api/src/status.rs`: neue kleine Funktion `forecast_summary(&Value) -> Value` (+ Helfer
  `js_path_or_null` für `x.feld || null`). `build_api_status` ersetzt den bisherigen Durchreichen der
  Roh-Scheibe `forecast` durch die Projektion auf genau sieben Felder in Node-Reihenfolge:
  `totalMB`, `pythonAvailable`, `pvModel`, `pvLastFetchAt`, `loadLastFetchAt`, `weatherLastFetchAt`, `weatherError`.
  Der Schlüssel wird an seiner bisherigen Position (Scheiben-Reihenfolge aus `dvhub_core::state::Slice::ALL`,
  `serde_json` mit `preserve_order`) neu gesetzt – `Map::insert` auf einen vorhandenen Schlüssel hält dessen Index.
* Keine Änderung am Forecast-Crate: `Slice::Forecast` bleibt die Roh-Scheibe (inkl. Datenzeilen); andere Leser
  (`crates/dvhub-forecast/src/forecast.rs` `publish`, Optimierer) sehen unverändert den Rohzustand.

## Annahmen

1. **Feldliste und Reihenfolge** stammen aus dem Auftrag (`server.js:1061–1069`, `buildCurrentStatusPayload`).
   Der JS-Baum @84694cce liegt in diesem Worktree nicht (kein `node/`, kein `server.js` auffindbar), die Zeilen
   konnten daher nicht selbst gezitiert werden; die Form der Scheibe ist stattdessen gegen das Rust-Äquivalent
   `crates/dvhub-forecast/src/env.rs:80–90` (`initial_forecast_state`: `totalMB`, `pythonAvailable`, `weather`,
   `pv`, `load`, `price`) geprüft – identische Feldnamen für `pv.model`, `*.lastFetchAt`, `weather.error`.
2. **`pythonAvailable`**: Node prüft `=== true`. In Rust gibt es kein Python-Backend, im Betrieb ist der Wert
   deshalb immer `false` (einziger Schreiber der Scheibe, `crates/dvhub-forecast/src/env.rs:83`, setzt `false`);
   umgesetzt als Vergleich des Scheiben-Wertes mit `Value::Bool(true)` (nicht als JS-`truthy`), damit ein
   späteres `true` in der Scheibe trotzdem durchkommt. Kein hartes `false` kodiert – der Kommentar in `status.rs`
   formuliert das entsprechend als „im Betrieb immer `false`" (Passthrough).
3. **`||` = falsy → `null`** über `dvhub_config::js::truthy`; fehlende Zwischenobjekte (`pv`, `load`, `weather`)
   ergeben `null`. **`totalMB` ist davon ausgenommen**: Node nutzt für dieses Feld kein `||`, der Wert wird ohne
   truthy-Filter durchgereicht – `0` bleibt `0`, nur fehlendes `totalMB` (oder Nicht-Objekt-Scheibe) ergibt
   `null`, damit die sieben Schlüssel stabil bleiben.
4. **Scheibe `null`** (Prognose-Dienst noch nicht gestartet) → `forecast: null`; der Schlüssel bleibt vorhanden.

## Test

`crates/dvhub-api/tests/status_forecast.rs` fährt die Route über `GET /api/status` (Aufbau wie
`crates/dvhub-api/tests/integrations_routes.rs:20–58`, Bearer-Token): Fall 1 Roh-Scheibe mit `data`-Zeilen,
Fall 2 Scheibe `null`, Fall 3 (`status_forecast_total_mb_null_ist_kein_falsy`) Scheibe mit `totalMB: 0` →
Antwort `totalMB: 0`, übrige sechs Felder unverändert erwartet. Vor der Änderung in `status.rs` waren die
Tests rot (Roh-Scheibe mit Schlüsseln `pv`/`load`/`weather`/`price` im Status bzw. `totalMB: 0` → `null`).
Ohne Datenbank und ohne Hardware lauffähig.