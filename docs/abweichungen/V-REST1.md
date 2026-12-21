# V-REST1 (Codex-Befunde ganz 1.1, 14.12.2026)

## Victron-Broker-URLs maskiert (bewusst besser als Node)

Node (`config-redaction.js:338-386`) lässt `victron.mqtt.broker` und `victron.mqttCrossCheck.broker` mit eingebetteten
Zugangsdaten unmaskiert in `GET /api/config` und im Config-Export. Rust maskiert beide wie `mqtt.brokerUrl`
(`mqtt://***:***@host`) und setzt sie beim Speichern aus dem gespeicherten Stand zurück
(`crates/dvhub-core/src/config_redaction.rs`). Ein Client, der die Maske zurückschickt, ändert damit nichts.

## Zeitzone

`ConfigHandle::publish` wendet die Systemzeitzone an, `LocalZone::process()` folgt der gemerkten Zone (Node setzt
`process.env.TZ`, `system-timezone.js:31-41`). Keine Abweichung zu Node, sondern Angleichung.

## V-REST20 (Codex voll 20/21, 14.12.2026)

- **DV-Teilvorgabe, später Fehler des Begrenzers:** Node (`dv-interface-luox.js:168–174`) löscht bei einem Fehler des
  Begrenzer-Auftrags die Teilvorgabe und regelt ab, auch wenn inzwischen eine neuere Vorgabe (z. B. 100 %) gilt. Rust
  zählt jede DV-Vorgabe (`KernState::dv_limit_gen`) und lässt den Fehler eines älteren Auftrags nur noch protokollieren
  (`dv_feedin_limit_error_stale`). Grund: sonst regelt DVhub die Anlage ab, obwohl der Direktvermarkter sie freigegeben hat.
- **Beenden während einer Not-Halt-Rücknahme:** Node lässt den Handler zu Ende laufen. Rust gab dem Postfach des Reglers nur
  1,5 s und brach ab; jetzt bis zu 9 s (auch im `Supervisor`, unter den 10 s von `docker stop`), solange `_notHaltNeutralizing` gesetzt ist (sonst bliebe der Halt gespeichert, die
  Rücknahme halb).
- **`/api/metrics`:** `dvhub_meter_poll_duration_seconds`, `dvhub_meter_poll_errors_total`, `dvhub_telemetry_freeze_active`
  kommen über den Port `PollMetricsSink` aus dem Poll-Dienst (Dauer des ganzen Takts statt nur des Zählerteils, siehe P20-bank).
