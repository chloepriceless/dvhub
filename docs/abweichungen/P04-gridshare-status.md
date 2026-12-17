# Abweichungen P04 NETZ – Status-Scheibe `gridShare` (Rust ↔ Node @84694cce)

Ergänzt `docs/abweichungen/P04.md`. Format wie dort: Kennung | Stelle | Node | Rust | Grund | Beleg.

| Kennung | Stelle | Node | Rust | Grund | Beleg |
|---|---|---|---|---|---|
| P04-GS-1 | `/api/status.gridShare` (server.js:~1018 `buildCurrentStatusPayload`: `gridShare: (() => { try { return ctx.gridShare?.summary?.() ?? null; } catch { return null; } })()`) | die Scheibe wird bei JEDEM Status-Aufruf neu berechnet: `summary()` des Zählers direkt aus dem Prozess, Fehler/`undefined` → `null` (try/catch + `?? null`) | `GridSharePoll::publish_scheibe` (crates/dvhub-grid/src/grid_share.rs) schreibt `Tracker::summary(&cfg)` über `Slice::GridShare` in die Scheibe – einmal in `GridSharePoll::new` (nach `view.load`) und nach jedem `tick` (auch in der Lese-Sicht, wo `tick` `None` liefert: dort nur `summary()` der Zustandsdatei). Schreiber holen wie `gc_dienst.rs:70–76/:171–175` (`ctx.state.writer(Slice::GridShare).ok()`), Nicht-Objekte/Fehler wie Node (`?? null`/catch) als `null` setzen, nie durchlassen | eine Scheibe ist ein push-Once-Wert (StateHub, ein Schreiber je Scheibe); Rust liefert den gleichen Wert, nur takt- statt anfragezeitisiert ausgeliefert | `dvhub-grid/tests/grid_share_status.rs` (zählend und lesend je ein Objekt mit genau den 21 Feldern aus `schema/status-slices.json` Eintrag `gridShare`; `gridWh` Zahl, `locked` bool) |

## Annahmen

* Der Zählerstand in der Scheibe ist damit um höchstens einen Poll-Takt (bzw. `READ_ONLY_REFRESH_MS` im Lese-Modus,
  wann die Zustandsdatei neu geladen wird) gegenüber der Node-Antwort veraltet; die Werte selbst stammen aus
  derselben `summary()` (services/optimizer/grid-share.js @84694cce) und decken sich Feld für Feld mit dem
  Schema-Eintrag `gridShare` (21 Felder). Kein Feld wird erfunden oder ergänzt: `Tracker::summary`
  (crates/dvhub-control/src/grid_share_tracker.rs) liefert exakt die Schema-Liste.
* Scheibt der Schreiber `null` (Nicht-Objekt), verhält sich `/api/status.gridShare` wie der catch-Zweig von Node.
  Zählregeln, Sperre und Tracker bleiben unberührt (nur Auslesen der bestehenden `summary()`).