# Abweichungen und Stand S13 „App-Verdrahtung“ (Zweig s13/app, 13.12.2026)

Befund der Nachprüfung: Funktionen, die in Rust gebaut, aber im laufenden Dienst (`dvhub serve`) nicht verdrahtet waren.
Alle Umsetzungen stehen in `crates/dvhub/src/fassade.rs` (`AppFassade`, `DienstHaken`); Tests über den echten Start
(`build_ctx` + `package_services` + `build_router` + `wire_globals`) und echte Routen: Modul `start_tests`.

## Jetzt verdrahtet

| Stelle | Node | Rust |
|---|---|---|
| `AppServices::devices`, `device_output` | `ctx.deviceService.getDevices()/setDeviceOutput()` | Port `ctx.ports.device_service` (`DeviceServiceView` um `devices()` erweitert); Schalten läuft im Dienst durch das Tor |
| `AppServices::main_wallbox` | `ctx.mainWallbox` | `VehicleView::main_wallbox_state/is_direct/main_wallbox_loadpoints` (neu: Ladepunkte) |
| `AppServices::wallbox_set_mode` | `mainWallbox.setMode` | Bus-Befehl `set_mode` am Ziel `wallbox` (`wallbox_hub::handle`, je Befehl eine Aufgabe); schreibt wie vorher über Brücke/Tor, Not-Halt zuerst (`emergency_stop_active`) |
| `AppServices::optimizer_status` | `optimizerService.getStatus()` | Scheibe `optimizer` (`null` = Dienst läuft nicht) |
| `AppServices::history_summary` | `historyApi.getSummary` | `dvhub_history::shared(ctx).api.get_summary`, Ergebnis `{status, body}` |
| `AppServices::scheduled_devices` | `loadSchedulableDevices(cfg).devices` | `device_schedulable::load_schedulable_devices` |
| `AppServices::pickup`, `ServiceHooks::pickup` | `pickup.handOut()` + `dvSignal` + `scheduleActive` + `flat` | `pickup_hand_out`: Urteil aus `dvhub_gate::pickup_verdict(Not-Halt, Lese-Modus, Freigabe)`, Steuerwerte aus `node_state`, DV-Signal aus der Sicht des Kerns |
| Haken `expire_lease_if_needed` | `ctx.expireLeaseIfNeeded()` | Befehl `dv_expire_lease` an den Regeltakt, nur wenn das Lease abgelaufen ist |
| Haken `mqtt_topic_count` | `mqttPublisher.topicCount` | `dvhub_mobile::mqtt_output::topic_count()` (Zahl der Topics des letzten Laufs) |
| Haken `health_snapshot` | `healthTracker.snapshot()` | `integrations_health::tracker().snapshot` (kein Leser in den Routen; der Haken ist trotzdem gefüllt) |
| `lookup("charger")` | `{raw, fresh}` aus `chargerStatus` | `VehicleView::charger_raw` (neu) + `charger_fresh` |
| `lookup("eebus.status")` | `ctx.eebus.status()` | `ports.eebus.status()` (`null` = kein EEBUS) |
| `lookup("mqtt.canResync")` | `typeof ctx.republishHaDiscovery === 'function'` | MQTT-Hub vorhanden (`mqtt_hub.status()` nicht `null`) |
| `lookup("vpn.modbusRedirect")` | `ctx.vpnManager.getStatus().modbusRedirect` | `vpn_manager::global().status()["modbusRedirect"]` |
| `lookup("p14a.summary")` | `ctx.p14a.summary()` | `dvhub_grid::netz::lookup(ctx).p14a.summary` |
| `action("ev.parseDeparturePatch")` | `parseEvDeparturePatch` | `dvhub_ev::ev_departure::parse_ev_departure_patch` |
| `action("integrations.evcc_extras")` | Felder in `GET /api/integrations/evcc` | `DienstHaken::evcc_extras` (Abfahrt, Ankunft, Fahrzeugquellen, Brücke, Anmeldung, EOS-Merkmale, OCPP, Livezustand der Box) |

## Abweichungen

| # | Stelle | Node | Rust | Begründung |
|---|---|---|---|---|
| S13-1 | Abholsenke: Tor wird gefragt, nicht gestellt | `pickup.suspensions()` ruft vor jeder Herausgabe `gate.setRelease('inverter'/'gridLimit'/'dvSignal', …)` | `pickup_verdict` über Not-Halt, Lese-Modus und die aus der Konfig berechnete Freigabe (`dvhub_kern::dv_flag::inverter_release_state`, jetzt `pub`); Netzgrenzen und DV-Signal immer `Open` | gleiche Urteile, aber keine Zustandsänderung am Tor aus einer Leseroute (Regel: Tor nicht anfassen). Urteil „Tor nicht befragbar“ (`gate_error`) entfällt, solange `ctx.gate` antwortet |
| S13-2 | DV-Signal in der Abholsenke | `ctx.controlValue()` verfällt das Lease synchron | abgelaufenes Lease wird sofort als `forcedOff:false`/Wert 1 gemeldet; der Regeltakt nimmt es gleichzeitig per `dv_expire_lease` zurück | die Hook-Schnittstelle ist synchron, der Kern über den Bus asynchron |
| S13-3 | `suspension_of` in `dvhub-gate/src/sinks/pickup.rs` | `detail === DETAIL.profileInvalid` (`profile_invalid`) | vergleicht mit `"profileInvalid"` und trifft nie | **nicht geändert** (Tor). Ohne Wirkung, weil Netzgrenzen/DV-Signal nie `release` sperren und die Steuerwerte `writeSafety.ok === false` zuerst auf `config_unsafe` abbilden; `fassade.rs` hat eine eigene, richtige Abbildung |
| S13-4 | `wallbox.live` der evcc-Seite | frische Adapter mit 3-s-Zeitlimit je Typ | der zwischengespeicherte Adapter des Wallbox-Dienstes (`live_status`, 5 s Frist) | ein Adapter je Box, keine zweite Verbindung |
| S13-5 | `mqtt.canResync` | `ctx.republishHaDiscovery` entsteht nach `mqttHub.start()` | wahr, solange ein MQTT-Hub-Port mit Status eingesetzt ist | gleiche Bedingung, anders ausgedrückt |
| S13-6 | Handy-App Moduswechsel kurz nach dem Start | – | `409 limits_unknown`, solange §14a die Grenzen nicht kennt (Brücke) | Node-Verhalten der Brücke, nur im Test sichtbar |

## Geprüft, ohne Handlungsbedarf

* Port-Slots ohne Verbraucher: `ports.plan` und `ports.curtailment` werden nirgends gelesen (nur Definition) – nichts zu verdrahten.
* Globale Einsetz-Funktionen mit echtem Vorgabewert: `admin_routes::set_exec/set_admin_settings`, `web::set_config_writer` (Vorgabe `ports.config_writer`, in `build_ctx` eingesetzt), `feed_in_limit` `set_apply_limit` (Vorgabe: Port `dv_feed_in_limit` des Kerns).
* `datenspende_history::set_history_db`: wird nicht gesetzt; Vorgabe `PgHistory` über `ctx.db` (siehe A-P16-21).
* Nicht bearbeitet (Zweig s13/planer): `appliances`, `schedule_rules`, `schedule_persist`, Heizstab-Energie.
