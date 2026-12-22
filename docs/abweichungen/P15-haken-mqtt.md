# P15: MQTT-/Transport-Haken in der Fassade (docs/abweichungen)

Auftrag: `/api/integrations/status`, `/api/integrations/mqtt/*`, `/api/dataflow`, `/api/input/status`.
Umsetzung: `crates/dvhub/src/fassade.rs`, eigener angehängter Block `impl ServiceHooks for DienstHaken`
(Verdrahtung auf `ctx.ports.mqtt_hub` / `ctx.ports.mqtt_transport`, Anbieter P05 `dvhub-read`).
Belegtests: `mod haken_mqtt_tests` in derselben Datei (Prüfbefehl
`cargo test -p dvhub --bin dvhub haken_mqtt_tests`).

## Verdrahtet (Node-Form laut `dvhub-api/src/hooks.rs`, Quellen wie Node @84694cce)

| Haken | Quelle | Node-Vorgabe |
|---|---|---|
| `mqtt_connected` | `ctx.ports.mqtt_hub.get().connected()` | `routes-api.js:4694ff`: `connected: ctx.mqttHub?.connected ?? false` |
| `mqtt_topics` | `mqtt_hub.topics()` + `observed_since()` → `{ topics, observedSince }` | Topic-Beobachter `services/mqtt/topic-observer.js` (`getTopics()`, `observedSince`); leerer Port → `None` (Node `ctx.mqttHub?.`) |
| `mqtt_status(limit)` | `{ status: hub.status(), log: hub.log(limit) }`; Status `Null` (kein Hub) → `None`, Route behält ihren Rückfall | `services/mqtt/index.js` `getStatus()`/`getLog(limit)` |
| `mqtt_action(name)` | `mqtt_hub.action(name)` (connect/disconnect/restart); ohne Hub → `Err(mqtt_hub_unavailable)` → 503 wie Node ohne `ctx.mqttHub` | `routes-api.js` POST `/api/integrations/mqtt/action` |
| `transport` | `{ type, schema, brokerMode, staleMaxAgeMs, inputStatus }` aus `mqtt_transport.schema()/push_only()/broker_mode()/stale_max_age_ms()/input_status()`; kein MQTT-Transport → `None` | `transport-mqtt.js` `createMqttTransport`: `brokerMode = mqttCfg.broker ? 'own' : (pushOnly ? 'push-only' : (schema === 'dvhub' ? 'hub' : 'own'))`, `staleMaxAgeMs`, `inputStatus()` |
| `transport_ingest` | `mqtt_transport.ingest(input, value, Some(now))`; ohne Transport `false` | `transport-mqtt.js` `ingest(input, value, nowMs)`, nur DVhub-Schema |

Kein Hub / kein Transport im Port: Haken liefern `None`/`false`, keine Panik (Node `ctx.mqttHub?.` / `ctx.transport?.`).

## Offen

* **`mqtt_topic_count` bleibt 0.** Node (`routes-api.js:4694ff`): `topicCount: ctx.mqttPublisher?.topicCount ?? 0` –
  ein Zähler der *veröffentlichten* Topics des Publishers (`services/mqtt/index.js`-Seite, outbound-only, laut
  `services/mqtt/topic-observer.js`-Kommentar „OUTBOUND-only“). Der Rust-Publisher
  `crates/dvhub-mobile/src/mqtt_output.rs` führt **keinen** solchen Zähler (`publish_once` zählt nur die Nachrichten
  eines Laufs zurück, kein Stand-Zähler). Der Haken fällt deshalb auf die Vorgabe `0` zurück
  (`hooks.rs`: `mqtt_topic_count` → `0.0`), `mqtt.topicCount` und `homeAssistant.topicsPublished` stehen damit
  fest auf 0. Nicht erfunden: einen echten Zähler erst anlegen, wenn P17 ihn meldet.
* `topicCount`/`topicsPublished` betreffen damit nur diese zwei Felder; alle übrigen Felder der obigen Tabelle
  kommen aus dem laufenden Hub/Transport.