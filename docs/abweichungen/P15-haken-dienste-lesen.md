# P15: Lesende Dienst-Haken in der Fassade (docs/abweichungen)

Auftrag: `lookup("eebus.status")`, `lookup("pvStrings.status")`, `optimizer_status` – lesende Haken von
`DienstHaken` auf der Vorgabe aus `crates/dvhub-api/src/hooks.rs`.
Umsetzung: `crates/dvhub/src/fassade.rs`, Block `impl ServiceHooks for DienstHaken`.
Belegtests: `mod haken_dienste_tests` in derselben Datei (Prüfbefehl
`cargo test -p dvhub --bin dvhub haken_dienste_tests`).

## Verdrahtet (Frühere Runden, hier nur der Vollständigkeit halber)

| Haken | Quelle | Wirkung |
|---|---|---|
| `optimizer_status` | `ctx.state.get(Slice::Optimizer)` (EOS-Dienst schreibt sie, `crates/dvhub-optimizer/src/eos_service.rs:348`) | Block `dvhub_optimizer` in `/api/integration/home-assistant`, `/api/integration/loxone`, `/api/integrations/dataflow` |
| `lookup("pvStrings.status")` | prozessweiter P12-Handle `dvhub_history::shared(&ctx).pv_strings.get_status()` (`HistoryPackage.pv_strings`, dort immer gebaut) | `pvstrings.lastSyncAt/lastError/backfillRunning` in `/api/integrations/status` |
| `list_control_events` | `dvhub_store::service::shared(&ctx).store` → `Store::list_control_events` (`crates/dvhub-store/src/telemetry_store_pg.rs:1217`) | `GET /api/log/dv-signals` antwortet `{ok:true, rows:[…], total:n}` (200) statt der Vorgabe 503 "telemetry store not available" |
| `system_discovery` | `dvhub_read::system_discovery::discover_systems` (P05; Node `ctx.buildSystemDiscoveryPayload({query})` = `system-discovery.js` @84694cce, gespiegelt mit Kopfzeile :1–:6) über `UdpMdns` und `DEFAULT_DISCOVERY_TIMEOUT_MS` (1500 ms); Hersteller aus `query.manufacturer`, der Browser ist testweise tauschbar (`MDNS_BROWSER` in `fassade.rs`) | `GET /api/discovery/systems` antwortet `{ok:true, systems:[…]}` (200) statt der Vorgabe `{ok:false,error:"discovery_unavailable"}` (400); unbekannter Hersteller → `{ok:false,error:…}` (400) |

## Offen

* **`lookup("eebus.status")` bleibt auf der `None`-Vorgabe – die Form der Quelldatei passt nicht zu
  `eebus_view` (Entscheidung Koordinator: „weicht sie ab, nichts umbiegen, nur dokumentieren“).**
  * Verbraucher: `eebus_view` in `crates/dvhub-api/src/integrations_routes.rs` (Fn `eebus_view`, ≈:308ff;
    gelesen in `integrations_status_payload`: `"eebus": eebus_view(hooks.lookup("eebus.status"))`,
    Route `GET /api/integrations/status`). Das View liest: `enabled`, `status` (String-Label),
    `trusted[]` (Elemente mit `role` ∈ {grid, device} und `connected`) und `grid.lpc.state`.
  * Vom Auftrag benannte Quelle: die Scheibe `Slice::Eebus`, gefüllt vom EEBUS-Dienst
    `crates/dvhub-iface/src/eebus_anschluss.rs` (`EebusDienst::start`, ≈:352:
    `if let Ok(w) = ctx.state.writer(Slice::Eebus) { … w.set(svc.summary()); … }`, alle 2 s) – die Quelle ist also
    **`EebusService::summary()`** in `crates/dvhub-iface/src/eebus.rs` (≈:2951, „Kurzfassung für den Leitstand
    (Node `summary()`)“).
  * Ergebnis des Formvergleichs (`summary()` liefert bei `enabled == false` nur `{"enabled": false}`,
    sonst `{enabled, status, error, grid, lpc, lpp, applied, devices, issues, notHalt}`):

    | Feld, das `eebus_view` liest | in `summary()`? |
    |---|---|
    | `enabled` | ✓ |
    | `status` | ✓ (die Statuswerte trägt `Ui.status` als String, das Label-Mapping greift) |
    | `trusted[]` | ✗ fehlt – `summary()` hat kein Peer-Array; Geräte stehen nur als Zähler `devices: {total, connected}`, der Netzpeer nur als `grid: {name, connected} \| null` |
    | `grid.lpc.state` | ✗ fehlt verschachtelt – `summary()` trägt `lpc: {state, limitW, until} \| null` **auf oberster Ebene**, `grid` selbst enthält kein `lpc` |

  * Folge bei trotzdemischem Durchreichen in `/api/integrations/status`: `gridPeer: false`,
    `gridConnected: false`, `devices: 0`, `gridStateLabel: null` – auch wenn ein Netzanschlusspunkt angebunden
    und begrenzt ist. Die heutigen Rückfallfelder (`{enabled:false, status:"disabled"}`, Haken-Default `None`)
    bleiben damit bis zur Klärung stehen. Kein Belegtest angelegt (Quelle nach Prüfung: Form-Abweichung).
  * **Möglicher Folgeweg (nicht entschieden, hier nur notiert):** Der Port `ctx.ports.eebus`
    (`EebusPort`) existiert und wird beim Dienststart installiert (`eebus_anschluss.rs`:
    `ctx.ports.eebus.install(a.clone())`); `EebusAnschluss::status()` liefert **genau** die Node-Vollform mit
    `trusted[]` und `grid.lpc` – davon zeugt die eigene Nutzung in `eebus_anschluss.rs` (`limit_of` liest
    `st["grid"]["lpc"]`, `devices()` liest `st["trusted"]`). Würde der Haken über den Port (statt der Scheibe)
    auf `status()` zeigen, wäre `eebus_view` voll abgedeckt; ob das die vorgesehene Richtung ist, muss der
    Koordinator entscheiden (der Auftrag nennt ausdrücklich nur `Slice::Eebus`).
## Nachtrag Koordinator (11.12.)
- Beim Merge: das eigene `HOOK_LOCK` entfernt, das Modul nimmt den Lock von `haken_mqtt_tests` (ein prozessweiter Haken-Slot, ein Lock; vorher flaky, Sonnet-Befund). Danach 4 Läufe hintereinander grün.
- Bekannt, niedrig: der pvStrings-Test lässt im prozessweiten P12-Handle (`dvhub_history::shared`) `backfill.running = true` stehen; es gibt keine öffentliche Rücknahme. Andere Tests der Binary prüfen `backfillRunning` nicht.
