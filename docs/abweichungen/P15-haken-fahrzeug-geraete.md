# P15: Fahrzeug-/Geräte-Haken in der Fassade (docs/abweichungen)

Auftrag: `/api/integrations/status`, `/api/integration/evcc` (Felder `tesla.*`, `devices.*`, `evcc.*`,
`schedulable.*`, Zusatzblock `dvhub_tesla` in `/api/integration/home-assistant` und `/api/integration/loxone`).
Umsetzung: `crates/dvhub/src/fassade.rs`, Block `impl ServiceHooks for DienstHaken` (Quellen: P08-Port
`ctx.ports.vehicle_view` – Trait `dvhub-core/src/ports/devices.rs`, Nutzung wie `AppFassade` – – sowie die
Prozess-Sicht des Geräte-Hubs `dvhub_devices::devices_hub::current_support_view`).
Belegtest: `mod haken_fahrzeug_tests` in derselben Datei (Prüfbefehl
`cargo test -p dvhub --bin dvhub haken_fahrzeug_tests`).

## Verdrahtet (Node-Form laut `dvhub-api/src/hooks.rs`, Quellen wie Node @84694cce)

| Haken | Quelle | Node-Vorgabe |
|---|---|---|
| `teslamate` | `{ state, lastUpdateAt, subscriptionTopic }` aus `vehicle_view.teslamate_state()` / `teslamate_last_update_at()`; die Felder werden unabhängig zusammengesetzt (`state` darf `null` sein, wenn ein Stand gemeldet wird – wie Node, das `.lastUpdateAt || null` ohne Abhängigkeit von `getState()` liest); erst wenn beide Quellen leer sind (kein Fahrzeug-Dienst) → `None` wie Node ohne `ctx.teslamateService` | `routes-api.js:4700ff`: `ctx.teslamateService.getState() || null`, `.lastUpdateAt || null`, `getSubscriptionTopic?.() || null`; gelesen für `tesla.state/lastUpdate/subscriptionTopic` und den HA/Loxone-Zusatzblock `dvhub_tesla` |
| `evcc_status` | `vehicle_view.evcc_status()`; leerer Port → `None`, Route behält `{enabled:false, error:"evcc integration not initialised"}` | `ctx.evccIntegration?.getStatus?.()`; gelesen für `evcc.reachable/loadpointCount/lastError` (`routes-api.js:4694ff`) und `GET /api/integration/evcc` (`integrations_routes.rs` `integration_evcc`) |
| `lookup("devices")` | `dvhub_devices::devices_hub::current_support_view()["devices"]` (Geräteliste in Node-Form, wie die Datenspende in `wire_globals`); ohne gestarteten Geräte-Dienst → `None` = Node-Fallback `[]` | `ctx.deviceService?.getDevices()`; gelesen für `devices.total/online/list` |
| `lookup("wallbox.mode")` | `vehicle_view.main_wallbox_state()["mode"]`; ohne Hauptwallbox → `None` → `null` | `ctx.mainWallbox?.state?.()?.mode` (`routes-api.js:~4838–4850`), Feld `evcc.charger.mode` |
| `lookup("schedulable.devices")` | `dvhub_devices::device_schedulable::load_schedulable_devices(cfg).0` aus der wirksamen Konfig (dieselbe Quelle wie `GET /api/devices/schedulable` in `dvhub-devices/src/routes.rs`) | `ctx.deviceService.getSchedulableDevices` (Node `routes-api.js` um `:4870`); gelesen für `schedulable.total/deferrable/modulating` |

`tesla.subscriptionTopic`: der Getter existiert in `crates/dvhub-devices/src/teslamate.rs`
(`TeslaMate::subscription_topic()` bzw. die modulweite Funktion `subscription_topic(cfg)` – dieselbe Rechnung wie
Node `getSubscriptionTopic()`). Da der VehicleView-Port die laufende `TeslaMate`-Instanz nicht durchreicht,
rechnet die Fassade das Topic mit derselben Funktion aus der wirksamen Konfig
(`dvhub_devices::teslamate::subscription_topic(&ctx.config.effective())`).

## Offen

* **`lookup("charger")` bleibt unbesetzt, `evcc.charger` ist damit immer `null`.** Node
  (`routes-api.js:~4838–4850`) baut den Block aus `ctx.chargerStatus?.raw?.()` **und** `.fresh?.()`; die
  Rust-Seite (`integrations_routes.rs` `integrations_status_payload`) verlangt für den Block ein truthy
  `raw`-Feld. Der VehicleView-Port (`dvhub-core/src/ports/devices.rs`) hat nur `charger_fresh()`
  (`ctx.chargerStatus.fresh()`), **kein** `raw`-Geschäft – auch kein anderer Port bzw. Dienst stellt eine
  `raw()`-Sicht bereit (`wallbox_charger_status.rs` ist Modul-intern des P08-Hubs, ohne Port). Nicht erfunden:
  bis P08 eine `charger_raw`-Sicht (Port oder VehicleView-Erweiterung) meldet, bleibt `charger` die Node-`?.`-
  Vorgabe `null`; folglich bleiben auch `charger.connected/charging/powerW/mode/lastError` aus
  (`lastError` stammt bei Node aus `raw.error`). `wallbox.mode` ist bereits verdrahtet und wird erst mit dem
  `charger`-Block sichtbar.
* `devices.online` zählt devices mit truthy `online` – kommt vollständig aus `getDevices()`-Form des Hubs; ohne
  gestarteten Geräte-Dienst keine Geräte (wie Node ohne `ctx.deviceService`, `?.`-Fallback `[]`/0).