# P15 – /api/status: Haken-Felder je Anfrage (gridVoltage, victronAlarms, heater)

Abweichungs-/Annahme-Notizen zu `crates/dvhub-api/src/status.rs`, `crates/dvhub-api/src/hooks.rs` und
`crates/dvhub/src/fassade.rs`. Belegtest: `crates/dvhub-api/tests/status_haken_felder.rs` (Routenweg
`GET /api/status`, Fake-Haken, FakeClock `1_796_731_200_000`).

## Umgesetzt

- **gridVoltage** (Node `routes-api.js:2816`, `services/grid-voltage.js:104–116`): reine Funktion
  `fresh_grid_voltage` in `status.rs` (Frische-Grenze 120 000 ms, lokale Konstante, kein Import aus `dvhub-ops`),
  angewendet auf `victron.gridVoltage` der fertigen Antwort; Schlüssel bleibt positionsgleich (Scheibe
  `Slice::GridVoltage`).
- **victronAlarms** (Node `routes-api.js:2804`): neuer Haken
  `ServiceHooks::victron_alarms_payload(state, now_ms, poll_interval_ms)` (`hooks.rs`, Vorgabe `None` =
  Scheiben-Wert bleibt stehen); Umsetzung in `crates/dvhub/src/fassade.rs` (`DienstHaken`) via
  `dvhub_read::victron_alarms::build_victron_alarms_payload`. Wie Node werden `payload.victron.alarms` und
  `cfg.victron.alarms.pollIntervalMs` übergeben.
- **heater** (Node `server.js:1040–1043`): eigene kleine Funktion `heater_payload` in `status.rs`; Objekt mit
  `reservation` (aus der Scheibe `Slice::Optimizer`, Feld `heaterReservation`, fehlend/`null` → `null`, Form wie
  `crates/dvhub-optimizer/src/eos_push.rs:420` `{reservedWh, byDay}`) und `energyToday`. Der Schlüssel `heater`
  bleibt an seiner Position (Scheibe `Slice::Heater`, die weiter tot bleibt – kein Schreiber nötig).

## Ausnahmen laut Koordination (nicht in diesem Auftrag)

- **isDay**: kommt mit einem eigenen Auftrag (Schreiber für `Slice::IsDay` in `dvhub-iface/is_day.rs`);
  `/api/status` liest die Scheibe dann ohnehin. Unverändert gelassen (Schlüssel bleibt der letzte der Antwort).
- **heater.energyToday** (13.12., Nachprüfung s13/audit3): `heater_payload` liest wie Node `state.optimizer?.heaterEnergyToday ?? null`
  aus der Optimierer-Scheibe. Die Geräte-Brücke zählt im geteilten Store; `EosService::push` legt ihn in den
  Push-Zustand, `mirror()` trägt ihn in die Scheibe. Abweichung: die Scheibe wird erst beim nächsten Push
  aktualisiert (Node: bei jedem Brücken-Takt), `energyToday` hinkt also höchstens ein Push-Intervall nach.
- `isDay`/`heaterEnergyToday`-Analogie: die Haken-Signatur folgt der Node-Aufrufkette; ein späterer Auftrag kann
  `heater_payload` auf die echte Quelle umstellen, ohne die Antwortform zu ändern.

## Testlage

- `status_haken_felder.rs`: veraltete/frische Netzspannung, `victronAlarms` aus dem Haken (inkl. prüft, dass
  Haken Zustand + `pollIntervalMs` bekommt), `heater` mit/ohne Optimierer-Reservierung, Vorgabe ohne Haken
  (Scheiben-Wert bleibt). Ein #[tokio::test], keine Datenbank/Hardware nötig.
- `crates/dvhub/src/fassade.rs` Test `victron_alarms_haken_ist_verdrahtet`: echter `DienstHaken` gegen
  `build_victron_alarms_payload` (frisch/veraltet/leer).