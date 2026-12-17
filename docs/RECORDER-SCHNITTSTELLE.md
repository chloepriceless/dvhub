# Node-Recorder (E3) – Schnittstelle

Stand 10.11.2026. **Nicht gebaut** (Auftrag: nur beschreiben). Zielrelease 1.0.11 (Node-Zubringer). Gegenstück in
Rust: `crates/dvhub-record` (Typen + JSON-Schemata), `crates/dvhub-replay` (Abspielen), `crates/dvhub-shadow`
(Vergleich, Datei-Nachleser). Sicherheitswerte „zu X % safe“ an den Aussagen.

## 1. Zwei Ströme, NDJSON

| Datei | Schema | Inhalt |
|---|---|---|
| `${DATA_DIR}/recorder/write-YYYYMMDD-HH.ndjson.zst` | `dvhub.write/2` (`schema/dvhub.write.2.json`, gemeinsam mit Node, Node-Feldnamen; Prüfsumme `schema/dvhub.write.2.json.sha256`) | jede Schreib**absicht**, auch übersprungene/gesperrte |
| `${DATA_DIR}/recorder/input-YYYYMMDD-HH.ndjson.zst` | `dvhub.input/1` (`…/dvhub.input-1.schema.json`, Entwurf) | jeder Eingang, der eine Entscheidung beeinflusst |

- Eine Zeile = ein Ereignis, UTF-8, `\n`. Stündlich rotieren, zstd komprimieren, 14 Tage behalten (konfigurierbar),
  Obergrenze Platte (z. B. 500 MB) – bei Überschreitung älteste löschen, nie den Betrieb stören. *(Vorschlag, zu 70 % safe)*
- Zusätzlich optional ein Unix-Socket `${DATA_DIR}/recorder.sock` (gleiche Zeilen, nicht blockierend: volle Puffer
  verwerfen und zählen), damit der Abgriff-Schatten live mitliest. Bis dahin genügt der Datei-Nachleser
  `dvhub_shadow::Tail`. *(zu 75 % safe)*
- **Nie blockieren:** Der Recorder schreibt asynchron aus einem Ringpuffer; Fehler (Platte voll) zählen einen
  Zähler hoch und schalten den Recorder ab, nie die Regelung. Ziel < 2 % CPU (M0-Abnahme). *(zu 80 % safe)*

## 2. Haken in Node (wo die Zeilen entstehen)

| Ebene | Stelle (release/1.0.10) | Zeile |
|---|---|---|
| wire | `transport-modbus.js` `send()` (`:157`), Rahmen mit FC 5/6/15/16 | `layer:"wire"`, `fc`, `address`, `words`, `outcome` nach Quittung |
| wire | `transport-mqtt.js` `mqttWrite()` (`:743`) | `kind:"mqtt"`, `topic`, Wert |
| wire | Wallbox-/Geräte-Adapter (HTTP/WS/OCPP), EEBUS `device_limit` | `kind:"http"|"ocpp"|"eebus"`, `url`/`cmd` |
| semantic | `applyControlTarget` (`schedule-eval.js:904`) – **jeder Ausgang**, auch die 13 Prüfungen | `outcome` = `ok`/`skipped_unchanged`/`blocked_nothalt`/`blocked_gate` (+`detail`), `cause.gates` |
| semantic | die vier Umgehungspfade (2707/2708, 2706/Sequenzen, Nulleinspeisung, zweite GX) und die ~20 Geräte-Adapter | wie oben |
| input | `mbRequest` (Antwort **und** Fehler, Latenz), MQTT `onMessage` (vor dem Cache, mit `retained`), `outboundFetch` (Status, Body oder sha256), DV-Modbus-Server-Writes, EEBUS-stdout, API-Befehle (`/api/control/*`, Overrides), Not-Halt | `dvhub.input/1` `kind` = `modbus_read`/`mqtt_message`/`http_response`/`event` |
| input | jeder Takt-Beginn (Poll 2 s, Eval 5 s, EEBUS 1 s, Brücken 30 s) | `kind:"tick"`, `loop`, `tick_seq` – dieselbe `seq` steht in den Write-Ereignissen des Takts |
| input | Start: Zustandsdateien (`control_state.json`, `dv_seq_saved.json`, `ev_owned.json`, …), effektive Config (ohne Geheimnisse, Pfade aus `config-redaction.js`), jede Config-Änderung | `kind:"state_file"`, `kind:"config_rev"` |

`decision_id = "<loop>-<seq>-<point>"` verbindet `semantic` und `wire` einer Entscheidung. Vergleichsschlüssel:
`(tick.loop, tick.seq, target.device, point)`. *(zu 85 % safe)*

## 3. Pflichten

1. **Geheimnisse nie** im Strom (Config nur geschwärzt, keine Tokens in URLs, Body von Anbieter-APIs mit Zugangsdaten
   nur als sha256). Seriennummern/Portal-IDs pseudonymisieren, bevor eine Aufzeichnung das Gerät verlässt.
2. **Uhr:** `ts_ms` = `Date.now()` beim Ereignis; Node liest die Uhr ~35× je Eval – für das Replay zählt der
   Takt-Beginn (`tick.started_ms`). Abweichungen innerhalb eines Takts sind als `toleriert` eingestuft.
3. **Not-Halt:** auch blockierte Absichten aufzeichnen (`blocked_nothalt`) – sonst sieht der Schatten nicht, dass Node
   im Not-Halt weiterschreibt (§51, SoC-Boden, zweite GX, … – STEUERLOGIK-INVENTAR §3.1).
4. Schema-Prüfung in den Node-Tests mit den JSON-Schemata aus `dvhub-record` (ajv), damit Node und Rust nicht
   auseinanderlaufen; Schema-Änderung = neue Version (`dvhub.write/2`).

## 4. Aufwand (Schätzung)

4–6 BE ≈ 4–6 h Agentenzeit; Christin ~30 min (OK für 24 h auf Prod, Blick auf CPU/Platte). *(zu 45 % safe)*
