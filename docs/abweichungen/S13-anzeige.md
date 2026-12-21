# S13-anzeige – Abholsenke, §14a-Anzeige, Datenspende/Ortsnetz (Zweig s13/anzeige, 13.12.2026)

Quelle der Lücken: P20-bank.md Abschnitt 3.

1. **Abholsenke**: war schon verdrahtet (e40b3d49, `fassade.rs` `pickup_hand_out`, Test `integration_abholsenke_durch_den_start`:
   offen, Lese-Modus, Not-Halt). Der Bankbefund stammt von vor diesem Commit. Neu: `dvhub-gate/src/sinks/pickup.rs` verglich
   mit `profileInvalid`, das Tor meldet `profile_invalid` (Node `DETAIL.profileInvalid`): ein ungültiges Herstellerprofil hieß
   fälschlich `not_released` statt `config_unsafe`. Test `suspension_of_profil_ungueltig_heisst_config_unsafe`.
2. **/api/status**: `p14a` = `summary()` des §14a-Dienstes je Anfrage (Node `server.js:1037`, Haken `p14a.summary`),
   `ctrl.p14aBatteryGridW/p14aWallboxCapW` (Haken `p14a.ctrl`, `null` ohne Vorgabe). `p14a.relayEnabled` gehört in
   `/api/integrations` (Node `routes-api.js:4866`), nicht in `/api/status`. Rechenlogik in dvhub-grid unverändert.
   Nicht angefasst: `telemetry.dbPath`, `gridShare.uncertain*` (anderer Besitzer), `ctrl.batteryActuators` bleibt oben als
   `batteryActuators` (Rückfall auf die Scheibe).
3. **Datenspende/Ortsnetz**: Unterpfade/falsche Methoden unter `/api/ortsnetz/` und `/api/datenspende/` → ohne Dienst 503
   `*_unavailable`, sonst 404 `{"ok":false,"error":"not_found"}` (Node `startsWith`-Zweig). Test `unbekannte_unterpfade.rs`.
   **Support-Tunnel** `capable`/`shellAvailable`: die Logik ist wie Node (`support_tunnel.rs`); die Abweichung im Bank-Container
   kommt vom fehlenden ssh/autossh/sshd im Rust-Image (Umgebung, `docker/` gehört anderen) – kein Codefehler.
4. `mppt-export.csv`-Kopfzeilen: bewusst belassen.

Offen: clippy `-D warnings` schlägt in `crates/dvhub/src/serve.rs:1034` an (`assert_eq!(..., true)`, Testcode, nicht von hier).

## Nachtrag 13.12. (A-P17-20, A-P17-6, A-P08-25, A-P05-23, Routentest)

* A-P17-20: `dvhub_mobile::mqtt_publisher::node_state` liefert `energy` aus der Scheibe `costs` (Quelle in Node: `state.energy`;
  die Historien-Port-Quelle `HistorySummaryRead` wäre eine Tageszusammenfassung, nicht der Zähler). Rundung 3/4 Stellen.
* A-P17-6: `Extras::from_ctx`; benutzt von `PortalStatus`, `link_agent::Deps::from_ctx` (Kompakt-Status und `welcome.box.version`).
* A-P08-25: `/api/devices/schedulable` → `bridge` über `ports.device_bridge.status()` (Null = `null`, wie `|| null`).
* A-P05-23: siehe P05.md. Probe: aedes @84694cce sendet `$SYS/<id>/birth|heartbeat|new/clients|disconnect/clients|new/subscribes|new/unsubscribes`.
* Routentest `integration_abholsenke_freigabe_zu` (fassade.rs): `config_unsafe` für beide `writeSafety`-Gründe, Netzgrenzen offen,
  Gegenrichtung (Freigabe offen → Wert), Lese-Modus vor Freigabe. `not_released` ist für `control` nicht erreichbar (das Tor
  schließt nur bei `writeSafety.ok === false`).
