# Q-P07-P06-ERSATZ – Ersatz-Abbildung zurücknehmen (P06 + P07)

**Ergebnis der Prüfung: im Code bereits erfüllt — die Abbildungs-Logik wurde nicht geändert.**

- P06 `crates/dvhub-actuators/src/host.rs`: die Port-Abbildung setzt `blocked` nur aus `blocked` und
  `read_error` nur aus `readError` (Node `schedule-eval.js:2543` `emsFailure = r?.blocked !== true`);
  `releasePending`/`deferred` gehen über die eigenen Felder an den Kern (P02), nicht als `blocked` und nicht
  als `read_error`.
- P07 `crates/dvhub-sungrow/src/service.rs` `apply_out`: wie P06 — `blocked` nur bei `blocked`, `read_error`
  nur bei `readError`. Der Not-Halt läuft über `BatteryActuator::emergency_stop` (`batteryEms`, P07-21
  erledigt), das Eigenprotokoll `emergency_stop_neutralize_failed` entfällt.
- Already covered: P07-19 (Zeile „`deferred`/`releasePending` an den Kern“) und P07-21 in `P07.md`.

## Was trotzdem nachgezogen wurde (keine Logikänderung)

Die Abbildung in `host.rs` war internal inline und damit nicht als Unit-Test ansprechbar; sie ist jetzt als
`host::apply_out` (gleiches Verhalten, analog `service::apply_out`) extrahiert und der Port-Aufruf ruft sie.
Zusätzlich je ein Unit-Test (`deferred_und_release_pending_sind_kein_blocked` in
`dvhub-actuators/src/host.rs` und `dvhub-sungrow/src/service.rs`), der `{ok:true, blocked:false,
releasePending:true, deferred:true}` auf `blocked == false`, `read_error == false` und
`release_pending/deferred == true` prüft. Der Test wäre bei der alten Abbildung
(`read_error || releasePending || deferred` → `blocked` bzw. `read_error`) rot; die Code-Seite war sie vor der
Prüfung schon nicht (Abnahme: `scripts/in-builder.sh cargo test -p dvhub-actuators -p dvhub-sungrow -p dvhub-kern`).