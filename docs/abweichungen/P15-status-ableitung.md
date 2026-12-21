# P15 – `/api/status`: Ableitungs-Felder aus ctrl/victron (status.rs)

Umsetzung der Ableitungen in `crates/dvhub-api/src/status.rs` `build_api_status`, direkt nach dem
Einsetzen des `victron`-Feldes und vor `normalize_numbers` (Node `routes-api.js:2763–2842`
`buildApiStatusResponse` @84694cce). Beleg-Test: `crates/dvhub-api/tests/status_ableitung.rs`
(echter Routenweg `GET /api/status`, war vor der Umsetzung rot: `dvSeqBudget == null`).

## abgeleitete Felder und Quellen (Node-Zeilen)

| Top-Level-Feld | Node-Regel (routes-api.js) | Rust-Quelle |
| --- | --- | --- |
| `dvSeqBudget` | `:2798` `state.ctrl?.dvSeqBudget ?? null` | ctrl-Scheibe (`ctx.state.get(Slice::Ctrl)`), Feld `dvSeqBudget`; nur null/fehlend → `null` |
| `batteryActuators` | `:2795` `state.ctrl?.batteryActuators ?? null` | ctrl-Scheibe, Feld `batteryActuators`; nur null/fehlend → `null` |
| `telemetryFreeze` | `:2813` `payload.victron?.freeze || null` | fertiges `victron`-Antwortobjekt, Feld `freeze`; jedes falsy → `null` (`dvhub_config::js::truthy`) |
| `telemetrySourceMismatch` | `:2833` `payload.victron?.sourceMismatch || null` | `victron`-Antwortobjekt, Feld `sourceMismatch`; falsy → `null` |
| `sungrowSecond` | `:2789` `payload.victron?.sungrowSecond ?? null` | `victron`-Antwortobjekt (bereinigte Slave-Zusammenfassung, nicht die Rohscheibe); nur null/fehlend → `null` |
| `identityProbe` | `:2827` `payload.victron?.identityProbe || null` | `victron`-Antwortobjekt, Feld `identityProbe`; falsy → `null` (mit Rückfall, s.u.) |

Alle sechs Schlüssel bleiben immer in der Antwort – fehlende/falsy Quellen ergeben explizit `null`
(never weglassen). `Map::insert` hält vorhandene Schlüssel an ihrer Position (Reihenfolge wie
`status_map` unverändert); `dvSeqBudget`/`batteryActuators`/… stehen daher weiterhin an der von
`status_map` vergebenen Stelle, nur mit abgeleitetem Wert.

## dokumentierte Wahl: identityProbe und die systemWarnings-Hinweis-Logik

Die vorhandene Hinweis-Logik (#270: `identity_probe`-Eintrag in `systemWarnings`) liest das
Top-Level-Feld `identityProbe`. Diese Ableitung bevorzugt jetzt `victron.identityProbe` (Node-Quelle
`:2827`); **fehlt dieses Feld oder ist es falsy, bleibt die `Slice::IdentityProbe` der Rückfall**
(aus `ctx.state.status_map()`). Damit:

* existiert nur die Scheibe (wie im Test `status_reihenfolge_und_eigene_felder`), verhält sich die
  Antwort exakt wie vorher – derselbe Wert im Feld und derselbe systemWarnings-Hinweis;
* existiert `victron.identityProbe`, folgen Feld und Hinweis der sichtbaren Quelle (Node-Verhalten:
  Node kennt in diesem Pfad nur `payload.victron`).

## Annahmen / Abweichungen

1. **Node-Datei nicht im Repo**: `routes-api.js` liegt nicht in `dvhub-rs` (gesucht u. a. `src/`,
   `node/`, `js/`, `app/`, `server/`, `web/`); die Zeilenangaben stammen aus dem Ledger bzw. dem
   Referenz-Commit `@84694cce` und sind dort einzeln zitiert. Die Regeln (`?? null` vs. `|| null`)
   sind für jedes Feld einzeln umgesetzt und im Code mit Zeilenreferenz kommentiert.
2. **ctrl-Scheibe als gemeinsame Quelle – Lücke bei `batteryActuators`: GESCHLOSSEN**: Node liest
   `state.ctrl?.…`; beide Felder werden deshalb aus genau einem `Slice::Ctrl`-Lesen abgeleitet.
   `dvSeqBudget` schreibt der Kern in die ctrl-Scheibe
   (`crates/dvhub-kern/src/dv_flag.rs:239–246`, Form `{day,count,left,max}`) – befüllt. Bei
   `batteryActuators` gab es die Lücke, dass **kein** Rust-Schreiber den Wert in die ctrl-Scheibe
   schreibt (die ctrl-Scheibe gehört P02 und ist für den Auftrag tabu) – der Wert war im Betrieb
   immer `null`. Geschlossen in zwei Schritten: (a) Der Host (P06) veröffentlicht den Stand nach
   jeder Aktion über `HostEnv::publish_status`
   (`crates/dvhub-actuators/src/host.rs:98`, Aufrufstelle `publish()`
   `crates/dvhub-actuators/src/host.rs:520–522`) in die eigene Scheibe `Slice::BatteryActuators`
   (Schreiber einmalig geholt in `CtxEnv::new`, `crates/dvhub-actuators/src/host.rs:972`; Beleg-Test
   `crates/dvhub-actuators/tests/host_status_slice.rs`); (b) `build_api_status` liest zuerst
   `ctrl.batteryActuators` und fällt dann auf die Scheibe zurück
   (`crates/dvhub-api/src/status.rs:352–353`, gleiche Null-Regel `?? null`, das Feld
   `batteryActuators` gibt es genau einmal – Position wie das Scheiben-Feld in `status_map`);
   die Handy-Kurzsicht nimmt dieselbe Rückfallkette
   (`crates/dvhub-mobile/src/compact_status.rs:147–149`).
3. **Zahlen**: Die Werte werden unverändert übernommen; `normalize_numbers` läuft am Ende über die
   ganze Antwort wie bisher (JS-Zahlenformat).

## Beleg

`crates/dvhub-api/tests/status_ableitung.rs` (vor der Umsetzung rot – Beleg im Ledger, Runde 1:
`dvSeqBudget == null` bei gesetzter ctrl-Scheibe). Für den geschlossenen P15-status-ableitung-Bezug:
`crates/dvhub-actuators/tests/host_status_slice.rs` (Host veröffentlicht nach apply_setpoint/tick,
war rot: `publish_status` gab es nicht) und `crates/dvhub-api/tests/status_battery_actuators.rs`
(Scheibe als Rückfall von `/api/status`, ctrl gewinnt wenn gesetzt; war rot: immer `null`). Prüfbefehl:
`cargo test -p dvhub-api --test status_ableitung` und `cargo test -p dvhub-api --lib status`.