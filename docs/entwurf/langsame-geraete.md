# Entwurf v2: langsame Geräte (SMA Speedwire) – VERWORFEN

> **Verworfen am 21.12.2026, Grund: 44425/44427 nur schreibbar.** Laut SMA-Modbus-Liste (SBS3.7–6.0-10, FW 3.12.33.R)
> sind die Lesespiegel 44425/44427 wie 40149/40151 „WO“; ein Besitznachweis per Rücklesen ist damit am Gerät nicht
> belegbar. Christin hat entschieden: SMA Speedwire steuert wie evcc, mit ausdrücklicher Bestätigung des Betreibers
> (`sma.alleinigerSteuerer`) und einer Plausibilitätsprüfung der Akku-Leistung statt Rücklesen. Siehe `docs/SMA.md`.
> Dieser Entwurf bleibt nur als Begründung stehen; nichts davon ist gebaut.

Stand 21.12.2026, Zweig `feat/steuern-sma`.

- **v1:** Codex hat den Entwurf geprüft (`codex exec`, Volltext `codex-entwurf-langsame-geraete-runde1.txt` im
  Worktree): 12 × P1, 5 × P2, 2 × P3.
- **v2:** baut die Entscheidungen des Koordinators vom 21.12. ein und ordnet jeden Befund in §10 einem Abschnitt zu.

Gilt nur für Treiber mit `DriverP::deferred() == true`, heute nur `sma-speedwire`.

- Bestehende Treiber laufen über unveränderte Codepfade. Der Host verzweigt je Instanz einmal (`inst.slow`).
- Neue Port- und Tor-Funktionen haben Vorgaben, die nichts tun.
- Nicht-SMA-Tests bleiben unverändert. SMA-Tests werden gezielt angepasst (§9).

## 0. Grundsätze (verbindlich)

1. **Durchgehende Schreibberechtigung.** Ein Vorgang holt beim Planungsbeginn eine Marke: zuerst die
   Schreibgeneration des Geräts, danach die Prüfung der Berechtigung auf der lebenden Config. Diese Marke wird an
   jeder Stelle geprüft:
   - im Treiber vor jedem Transfer,
   - im Tor bei der Zulassung,
   - im Verteiler (`SinkRouter`) beim Senden,
   - vor dem Draht (`pre_wire_check`).

   Jeder Entzug der Berechtigung erhöht die Generation. Danach kommt kein Write mit der alten Marke mehr auf den
   Draht.
2. **Ein einziger Verantwortlicher.** Alle Zugriffe auf das Gerät laufen über den Arbeiter der Instanz: Lesen,
   Schreiben, Rücklesen, Rückgabe, Not-Halt und Herunterfahren. Kein Host-Pfad greift daneben auf das Gerät zu.
3. **Besitz vor jedem Write.** Vor jedem Write steht ein Besitznachweis, der höchstens einen Transfer alt ist.
   Ohne Nachweis schreibt DVhub nichts. Auch 803 wird nie blind geschrieben, beim Herunterfahren ebenso wenig.

## 1. Belege, auf denen der Entwurf steht (21.12., aus den Originallisten)

- **SMA-Modbusliste SBS3.7–6.0-10, FW 3.12.33.R** (`MODBUS-HTML_SBS3.7-6.0-10_GG10-V13`):
  - `40149` WSpt und `40151` WCtlComAct: WO, Anlagensteuerobjekt (zyklisch erlaubt).
  - `41193` (2506/2507): RW, Flash-Warnung.
  - `41195` TmsOut: RW, **1 s bis 1800 s**, Werk 600 s, Flash-Warnung. Das ist ein Parameter, den der Installateur
    einmal setzt. **180 s liegen im erlaubten Bereich.** DVhub liest `41195` nur, schreibt es nie.
  - `41215` FlbWSpt „Rückfallwert der Wirkleistungsvorgabe“: RW, −500000 bis 500000 W, Werk **0 W**, Flash-Warnung,
    Grid Guard.
- **Widerspruch, offen am Gerät:** Die Liste führt auch `44425`/`44427` als **WO**. Laut SMA-TI (§3.5) gibt
  Lesen auf WO eine Exception. Plexlog liest `44423..44428` im Produktivcode
  (`SMAInverterStorage_ETHProtocollA.cs:336,360–366`).
  - DVhub verlangt diesen Lesezugriff für den Besitznachweis.
  - Gibt das Gerät eine Exception, übernimmt DVhub nie, und das Profil bleibt Anzeige. Das ist schon heute so
    (Test „Spiegel WO“) und bleibt so.
  - Am Gerät ungeprüft.
- **SMA-TI:**
  - ≥ 10 s zwischen Transfers, ≤ 5 Werte je Transfer.
  - FC `0x17` (Read/Write Multiple) wird unterstützt. Ich nutze es nicht, weil das Lesen nach dem Write kommt und
    damit kein Nachweis vor dem Write ist.

## 2. Arbeiter (Grundsatz 2)

- Je langsamer Instanz gibt es eine Tokio-Aufgabe. `Inst::ensure_worker()` startet sie höchstens einmal
  (`OnceLock`). Aufgerufen wird es aus **jedem** asynchronen Host-Pfad:
  - `apply_setpoint_raw`,
  - `tick_all`,
  - `revoke_raw`,
  - `emergency_stop`,
  - `release_all_raw`,
  - beim Anlegen der Instanz aus `emergency_stop`/`adopt_orphans` (Codex #7).
- **Aufträge** (Flags in `inst.slow`, kein Stau; Vorrang von oben):

  | Auftrag | trägt | Wirkung |
  |---|---|---|
  | `Stop{deadline}` | absolute Frist | §6 |
  | `Halt{halt_gen}` | Not-Halt-Kennung (`GatePort::halt_generation`) | §6 |
  | `Recover` | – | §5, beim Anlegen mit persistiertem Zustand ≠ idle |
  | `Release{reason, target_version}` | Zielversion bei Auftrag | §4 |
  | `Tick` | – | Regelschritt (`BatteryCore::tick`) |

- Der Arbeiter nimmt `inst.chain` und `core.op` als einziger. Die Host-Pfade für langsame Instanzen nehmen beide
  nie. Sie setzen nur Flags, erhöhen Generationen und wecken den Arbeiter.
- **Ende:**
  - `Stop` erledigt, oder
  - `abandoned` gesetzt (§3), oder
  - Instanz ausgetragen.

  Austragen nur mit `Arc::ptr_eq` (Codex #5).

## 3. Schreibmarke und Entzug (Grundsatz 1; Codex #1, #2, #3, #5, P2 #13)

- **Generation:** Es zählt die bestehende Gerätegeneration im Verteiler, `SinkRouter::generation_for("battery-sma-speedwire")`
  (global + je Gerät, `dvhub-gate/src/sinks/mod.rs:183–186`). Das ist die **vorhandene SMA-Senke**
  (`ModbusSink` unter `battery-sma-speedwire`), nichts Neues daneben.
  - Neu ist `GatePort::fence_device(device)`, Vorgabe nichts. Sie leitet an `Gate` weiter. Das erhöht die
    Gerätegeneration im Tor (Vorprüfung 6) und ruft `SinkRouter::fence_device`. Das wiederum zählt das Gerät hoch
    und entwertet die Writer-Sperrmarke der SMA-Senke. Wechselrichter-Writes und andere Geräte bleiben unberührt
    (Korrektur zu v1).
  - Neu ist `GatePort::write_generation(device) -> Option<u64>`, Vorgabe `None`.
- **Marke** `WriteToken { gen, target_version, deadline_ms }`. Reihenfolge beim Holen: erst `gen`, dann die
  Berechtigung auf der lebenden Config (Muster aus `sinks/mod.rs:140–148`).
  - **Berechtigt** heißt:
    - `sma.controlEnabled === true`,
    - `controlWrite.gridSetpointW.enabled === true` und `emulate == "sma-speedwire"`,
    - `writeSafety.ok !== false`,
    - Endpunkt == Endpunkt der Instanz,
    - `device_gate()` leer,
    - Tor nicht im Lese-Modus.
- **Durchreichen:** `host_submit` für langsame Instanzen setzt in der GateOp `x-expectGeneration = token.gen` und
  `validUntilMs = token.deadline_ms`. Bisher war `validUntilMs` `null`, `host.rs:388`.
  - `deadline_ms` ist der frühere Zeitpunkt von Zielablauf (`at + targetMaxAgeMs`) und Stop-Frist.
  - Neu in `Gate::submit_legacy`: Steht `expect_generation` in der Absicht, liest das Tor zuerst
    `sink.generation_for(device)` und vergleicht. Bei Ungleichheit → `blocked_gate`/`epoch_stale`, nachweislich
    nicht gesendet. Sonst setzt es `op.generation` auf genau diesen Wert. Ohne das Feld bleibt alles wie bisher.
    Damit wirkt die Marke vom Planungsbeginn bis zur Zulassung (Codex #2).
  - Ab dort prüft der bestehende Weg: Verteiler bei `write_ack` (`sinks/mod.rs:144`) und `pre_wire_check`
    (Sperrmarke, Frist).
- **Entzug, synchron.**
  - Neu ist `ConfigHandle::on_publish(hook)`. Die Haken laufen in `publish` **nach** `send_replace`. Ohne Haken ist
    das wirkungslos.
  - Der Host hängt einen Haken ein: Ist eine langsame Instanz nach dem neuen Stand nicht mehr berechtigt oder hat
    sich der Endpunkt geändert, ruft er `fence_device`.
  - Ein Vorgang, der den alten Stand gelesen hat, hat seine Generation vorher geholt. Er ist also tot. Ein Vorgang,
    der danach plant, sieht den neuen Stand. Auch ein kurzes Aus/Ein dazwischen entwertet (Codex #1).
  - `writeSafety` und verlorene Geräteerkennung gehen über die Config bzw. `set_release`, das bei engerer Freigabe
    selbst sperrt (`lib.rs:676–680`). `device_gate()` prüft der Treiber vor jedem Transfer.
- **Weitere Entzüge** (je `fence_device`):
  - `revoke` (§4),
  - neue Zielversion (§4),
  - Not-Halt (zusätzlich zu `engage_halt`),
  - `Stop`,
  - `abandon`.
- **`abandon`** bei Endpunktwechsel (Codex #5), in dieser Reihenfolge: `fence_device`, dann `slow.abandoned = true`
  (atomar), dann austragen.
  - Ein abandonierter Arbeiter schreibt nichts mehr.
  - Er speichert auch nichts mehr: Der Store ist an die Instanz gebunden, `save` verweigert bei `abandoned`.
  - Seine Lesezugriffe nennen das Ziel ausdrücklich (`RegisterReadRequest.target` = Verbindung der Instanz, nicht
    `None`).

## 4. Ziele, Rücknahme, Port (Codex #3, #4, P2 #15)

- **Zielversion** `target_version` steigt bei jeder inhaltlichen Änderung:
  - |Δ Sollwert| ≥ `stepW`,
  - `noGridCharge`, `releaseForFloor` oder `eosGridCharge` geändert,
  - Ziel gelöscht.

  Gleiche Auffrischungen ändern sie nicht.
  - Steigt sie, während ein Write mit älterer Version geplant oder eingereiht ist: `fence_device`, und der Arbeiter
    plant mit dem neuen Ziel.
  - Annahme, Versionsvergleich und Löschen laufen unter einem kurzen std-Mutex (`slow.targets`).
  - Aushungern: Ein Abbruch je Zieländerung. Der Regeltakt ändert Ziele höchstens alle `evaluateIntervalMs`. Das
    ist länger als ein Transfer-Slot. Ein Test belegt, dass ein Ziel nach höchstens 2 Slots geschrieben ist.
- **Annahmezähler** `inst.s().seq` steigt bei langsamen Instanzen nur bei angenommenem Sollwert, nicht vor einer
  Ablehnung (Codex #4).
- **`revoke`:** Ziel löschen (neue Version V), `fence_device`, Auftrag `Release{reason, target_version: V}`.
  - Der Arbeiter führt ihn nur aus, wenn noch keine neuere Version angenommen ist. Sonst verfällt er, und der
    nächste Tick regelt auf das neue Ziel.
  - `release_p` läuft dann mit `keep_target = true`.
  - Wiederholte Widerrufe ersetzen den Auftrag, ohne eine laufende 803 abzubrechen. Die Rückgabe läuft mit eigener
    Marke, siehe §6.
- **Port:**
  - Angenommen gibt `{ok:true, pending:true}`. Neues Feld `ActuatorApply.pending`, Vorgabe false.
    `dvhub-sungrow` und andere Erzeuger setzen false.
  - Der Kern verbucht `pending` wie heute `ok`, also als aktive Vorgabe. Im Write-Protokoll steht `pending: true`,
    es gibt keinen Write-Verify. Der Treiberstatus zeigt `commandState: pending|confirmed|failed`.
  - Nicht berechtigt gibt `{ok:false, blocked:true, deferred:true, error:"sma-speedwire_control_disabled"}`. Kein
    `control_write_error`, keine angenommene manuelle Vorgabe.
  - Neu ist `BatteryActuator::ready(name) -> bool`, Vorgabe true. Der Kern ruft es vor seiner
    Unverändert-Abkürzung für Emulate-Ziele (`regeltakt.rs:1678–1706`). Bei false geht er an den Aktuator und
    bekommt die Ablehnung. Andere Aktuatoren sagen immer true, für sie bleibt das Verhalten gleich.

## 5. Besitz als Zustandsmaschine (Grundsatz 3; Codex #9, #10, #11, #12, P2 #17)

Persistiert in `saved.sma` mit den Feldern:

- `state`,
- `expect: {act, sp}`: exakt erwarteter Spiegel; `sp` darf `null` = ungesetzt (NaN) sein,
- `lastWSpt`,
- `pending: {sp, delivery}`.

Geschrieben wird **vor** jedem Write, der den Zustand ändert.

| Zustand | heißt | nächster Schritt |
|---|---|---|
| `idle` | nichts von DVhub im Gerät | Übernahme: `prepare` |
| `prepared` | nur gelesen: Spiegel act = 803, `41193` = 2507, `41195` ≤ Grenze (§7), **`41215` = 0 W** | nur im laufenden Vorgang gültig; nach Neustart = `idle` |
| `zeroing` | alter Sollwert ≠ 0 bei act = 803: erst `40149` = 0 | Rücklesen muss act = 803 **und** sp = 0 zeigen (Codex #10a) |
| `enabling` | 802 eingereiht, `expect = {802, sp exakt}` | Rücklesen genau `expect` → `active`; 803 und `expect.sp` → nicht wirksam → `idle`; sonst `foreign` |
| `active` | 802 bestätigt, `lastWSpt` bekannt | Sollwert-Write nach Nachweis |
| `unresolved` | ein Write wurde gesendet, Wirkung unklar (Rücklesen gescheitert, `delivery: unknown`) | **vor jeder weiteren Regelung** Spiegel lesen und auflösen (Codex #10c) |
| `releasing` | 803 nach Nachweis eingereiht | Rücklesen 803 → `idle`; sonst wie `unresolved` |
| `recover` | nach Neustart mit `state` ∉ {idle, prepared}, auch alte Marken (`enableWritten`/`enableOn`/`fresh`) | erster Vorgang: Nachweis, bei `ours` 803, dann `idle`. Ziele bleiben vorgemerkt, Regelung erst danach (Codex #12) |

- **Nachweis** heißt Spiegel `44425..44428` lesen, und zwar **im selben Vorgang direkt vor dem Write**. Zwischen
  Lesen und Write liegt kein anderer eigener Transfer (Grundsatz 3).
  - `ours` heißt act = `expect.act` und sp ∈ {`lastWSpt`, `pending.sp` bei `delivery = unknown`}.
  - Ein `pending` mit nachweislich nicht gesendetem Write (`delivery = notSent`) wird **gelöscht**. Er legitimiert
    nie einen Spiegelwert (Codex #10c).
  - Das Rücklesen nach einem Write ist zugleich der Nachweis für einen direkt folgenden Write im selben Vorgang.
- **Selbstregelung/Band** (`kind: self`): Nachweis, dann 803 nur bei `ours`. Sonst Besitz ohne Write abgeben
  (Codex R2).
- **Fehlerwege nach Zustellart** (Codex #11):
  - Für langsame Instanzen gibt `unwrap_legacy_write` die Zustellart aus `SubmitResult.delivery` als
    `extra.delivery` mit (`notSent | unknown | ok`).
  - Der Treiber unterscheidet:
    - `enabling` + `notSent` → `idle`, Besitz lokal und persistent zurück, **kein** Rückgabe-Write, kein
      `rollback_entry_p`.
    - `enabling` + `unknown` → `unresolved`.
    - Sollwert + `notSent` → `pending` löschen, Zustand bleibt.
    - Sollwert + `unknown` → `unresolved`.
  - `fail_p` ändert sich nur im langsamen Zweig.
  - Lese-Modus des Prozesses (`GatePort::is_read_only`) → keine Übernahme, noch vor `prepare`, keine Transfers.
- `foreign` gibt den Besitz immer ohne Write ab. DVhub löscht keinen fremden Befehl.
- **Rückfall-Nachweis** (P2 #17): `prepare` liest `41193..41196` (Rückfallverhalten, Zeitlimit) und
  `41215..41216` (Rückfallwert) in zwei Transfers. Ein gemeinsamer Block `41193..41216` hätte mehr als 5 Werte (TI
  §3.7).
  - Verlangt wird `41215` = 0 W. Damit gilt nach einem Ausfall von DVhub der Rückfallwert 0 W statt eines Lade-
    oder Entladesollwerts. Ob das Gerät dann in den Eigenverbrauch zurückgeht oder bei 0 W stehen bleibt, sagt die
    Liste nicht. Die Doku sagt „Rückfallwert 0 W“, mehr nicht (am Gerät ungeprüft).

## 6. Not-Halt und Herunterfahren (Codex #6, #7, #8, #9, P2 #14; Entscheidung 1)

- **Not-Halt:** Das Tor sperrt zuerst (`engage_halt`). Danach setzt der Host `Halt{halt_gen}`, ruft
  `fence_device`, startet bei Bedarf den Arbeiter und antwortet sofort
  `{ok:true, pending:true, reason:"slow_device_release_queued"}`.
  - Der Arbeiter führt `Halt` **nur** aus, wenn der Not-Halt noch aktiv ist **und** `halt_generation` gleich ist.
    Je `halt_gen` gibt es genau einen Versuch (`slow.halt_done_for`).
  - Ablauf: `admit_legacy_run`, Nachweis, bei `ours` 803 mit Rücklesen, **nie** 0 W.
  - Das Halt-Flag des Auftrags bestimmt den Weg. Neu ist `BatteryCore::release_as(reason, halt: bool)` statt
    `halted()` zur Ausführungszeit.
  - Wird fortgesetzt, bevor der Auftrag läuft: Er verfällt und wird als `halt_release_skipped_resumed`
    veröffentlicht. Die normale Regelung prüft dann wieder den Besitz.
  - Wird fortgesetzt, während 803 eingereiht ist: Die 803 läuft mit ihrer Halt-Marke zu Ende, es folgt kein 0 W.
- **Herunterfahren** (Entscheidung 1, „803 als erster Write nach Besitznachweis, nie blind“):
  - Ablauf: `release_all_raw("shutdown")` setzt `Stop{deadline}` mit der verbleibenden Frist des Supervisors (5 s
    je Schritt, `dvhub-core/src/service.rs:72`). Dann `fence_device`, Arbeiter starten, warten bis zur Frist.
  - Der Arbeiter setzt den Endzustand `stopping`. Jeder `guard`, auch der neue vor dem automatischen Rücklesen in
    `write_reg`, bricht dann ab, außer für den Stop-Vorgang.
  - Stop-Vorgang:
    - Nachweis, dann bei `ours` sofort 803 ohne weiteres Rücklesen.
    - `deadline` geht als `validUntilMs` bis zum Draht. Ein abgelaufener Auftrag geht nicht mehr raus.
    - Vorher wird `releasing` persistiert.
  - Kein Nachweis innerhalb der Frist: nichts schreiben (Entscheidung 1).
  - Läuft beim Stop schon eine Not-Halt-Rücknahme: kein zweiter Versuch. Der Host verfolgt sie bis zur Frist.
  - Kommt 803 nicht raus:
    - Das Gerät fällt nach `41195` (≈ 180 s, §7) auf den Rückfallwert `41215` = 0 W zurück.
    - Beim nächsten Start sieht DVhub `releasing`/`recover` und schreibt nach dem Nachweis 803 als erstes.
    - Das kommt so in `docs/SMA.md`.
  - Realistisch reicht die Frist von 5 s bei 10 s Abstand selten. Der Rückfall ist die Sicherung (Entscheidung 3
    der Vorrunde).

## 7. Takt und Zeitlimit (Entscheidung 3; Codex P2 #17, P3 #18)

- **Ziel:** Sollwert spätestens alle 60 s auf dem Draht; `41195` ≈ 180 s, also drei 60-s-Lücken Reserve. Fällt
  DVhub aus, wirkt der letzte Sollwert höchstens `41195` nach.
- **Weniger Lesen im Steuerprofil:**
  - Nötig sind nur SoC (`30845`), Akku-Leistung (`31393..31396`, neu `combineBlock`, ein Transfer) und Netz (ein
    Transfer, schon so). PV (`30773`/`30961`) bekommt `pollEveryMs: 300000`.
  - Das gilt im Steuerprofil immer, nicht nur während der Übernahme. Ein Poller-Umbau entfällt so. Das
    Anzeigeprofil bleibt unverändert.
  - Der Akku-Regler braucht PV nicht. `decide_ems_command` rechnet aus Netz und Akku. Ein Test belegt das.
  - Je Poll-Durchlauf also 3 Transfers.
- **Vorrang für den Sollwert** (neu in `dvhub-io`, opt-in): Modbus-Aufträge mit `priority: true` kommen in der
  Schlange der Verbindung vor wartende normale Aufträge. Die Taktung (10 s ab Ende der letzten Antwort) bleibt.
  - Nur der Arbeiter einer langsamen Instanz setzt das Flag, für Nachweis, Write und Rücklesen. Ohne Flag ändert
    sich nichts.
  - Damit wartet ein eigener Transfer höchstens auf den laufenden Transfer: ein Slot ≤ Abstand 10 s + Antwort.
- **Erneuern:** Der nächste Zyklus beginnt `renewEveryMs = 30000` nach dem **Einreihen** des letzten bestätigten
  `40149`-Writes. Gemessen wird monoton. Der Zyklus besteht aus Nachweis und Write. Das Rücklesen danach ist der
  Nachweis des folgenden Zyklus, wenn dieser direkt anschließt; sonst wird neu gelesen.
- **Grenze:** zwischen zwei Writes höchstens `renewEveryMs + 1 s + 3 Slots`, nämlich laufender fremder Transfer,
  Nachweis und Write.
  - Mit Slot 15 s (Antwort ≤ 5 s = `timeoutMs`): 30 + 1 + 45 = **76 s** im ungünstigsten Fall.
  - Mit üblicher Antwort ~0,1 s (TI: Signallaufzeit in der Regel 100 ms): 30 + 1 + 30 ≈ **61 s**.
  - Verlangt wird `41195 ≥ 2 × 76 s = 152 s`. Empfohlen sind 180 s. Grenzwerte im Test: 151 s wird abgelehnt,
    152 s angenommen.
- **Ehrlich zum Ziel „spätestens 60 s“:** Es hält im üblichen Fall knapp, im ungünstigsten Fall (jede Antwort 5 s)
  sind es bis 76 s. Ganz sicher 60 s ginge nur mit `renewEveryMs` ≤ 14 s. Dann gehört der Bus fast ganz dem
  Sollwert, und die Messwerte veralten. Vorschlag: 30 s, die Doku nennt 76 s als Obergrenze. Das ist eine
  Entscheidung für den Koordinator.
- **Test:** eine gemeinsame, getaktete Simulator-Schlange mit Vorrang. Ein Poller läuft dauernd, die Antworten sind
  verzögert. Kein Abstand zwischen zwei bestätigten Writes überschreitet die Grenze.

## 8. Sekundentakt (Codex P2 #16)

- Die Zusicherung gilt nur so weit: Langsame Instanzen halten `tick_all` nicht mehr auf, der Host-Teil kehrt ohne
  Gerätezugriff zurück. Andere Aktuatoren und die Kernsperre können den Takt wie heute verzögern, daran ändert
  sich nichts.
- **Test:** Host mit blockiertem SMA-Transfer. `tick_all` kehrt in < 50 ms zurück. Ein Kern-Test zeigt, dass
  `expire_lease_if_needed` im selben Sekundentakt eine abgelaufene DV-Lease beendet, während der SMA-Arbeiter
  hängt.

## 9. Tests (zuerst rot)

1. Host: Sollwert, `tick_all`, `revoke` und `emergency_stop` kehren sofort zurück, während der Arbeiter in einem
   blockierten Lesen hängt.
2. Schalter aus direkt vor dem Ende des Pacing-Abstands, **ohne** weiteren Host-Takt (nur `ConfigHandle::publish`):
   Der eingereihte Write erreicht den Draht nicht.
3. Wettlauf `guard` → `revoke` → `submit_legacy`: Das Tor weist ab (`epoch_stale`).
4. Neue Zielversion während der Übernahme: Der alte Leistungs-Write geht nicht raus, das neue Ziel steht nach
   ≤ 2 Slots.
5. `revoke`, dann neues Ziel B, dann der alte Release-Auftrag: B bleibt, kein 803.
6. Endpunkt A → B → A mit blockiertem Read und wartendem Write: kein Write, kein Speichern der alten Instanz.
7. Not-Halt, fortgesetzt vor bzw. während der 803: kein 0 W; je Halt-Kennung höchstens eine 803.
8. Not-Halt vor dem ersten Takt mit Besitz aus dem Vorlauf: Der Arbeiter startet, Nachweis, dann 803.
9. Herunterfahren: Nachweis, dann 803 als erster Write. Ohne Nachweis innerhalb der Frist: kein Write. `releasing`
   bleibt persistiert.
10. Herunterfahren während `enabling` mit verworfener 802: kein Write.
11. Zustandsmaschine: Nullen vor 802 geprüft; exakter Erwartungswert inkl. ungesetzt; verworfener `pending`
    legitimiert nichts; `unresolved` wird vor der Regelung aufgelöst.
12. Lese-Modus: keine Übernahme, kein Transfer, Besitz unverändert.
13. Neustart in `releasing` mit gleichzeitig eintreffendem Sollwert: erst Nachweis und 803, dann Regelung.
14. `41215` ≠ 0 → keine Übernahme, mit Grund.
15. Zeitgrenze mit getakteter Schlange und Vorrang (§7); `41195` 151/152 s.
16. Port: `pending` kommt an; Schalter aus → `blocked`/`deferred`; `ready=false` umgeht die Unverändert-Abkürzung.
17. Sekundentakt (§8).
18. `fence_device` der SMA-Senke lässt Wechselrichter-Writes durch (Verteiler-Test).

Nicht-SMA-Tests bleiben unverändert. SMA-Tests, die v1-Verhalten festschreiben (600 s reichen; Schalter aus =
`ok:true/skipped`), werden ausdrücklich angepasst (Codex P3 #19).

## 10. Zuordnung der Codex-Befunde (Runde 1 zum Entwurf)

| Befund | Kurz | gelöst in |
|---|---|---|
| P1 #1 | Sperre bei Schalter aus zu spät | §3 Entzug synchron über `ConfigHandle::on_publish`, Marke bis zum Draht |
| P1 #2 | `guard` → Tor, alter Write mit neuer Generation | §3 `x-expectGeneration` im Tor, Reihenfolge Generation vor Prüfung |
| P1 #3 | neues Ziel stoppt alten Befehl nicht | §4 Zielversion + `fence_device`, `validUntilMs` |
| P1 #4 | verspätete Rücknahme löscht neues Ziel; `seq` zu früh | §4 versionierter Release, `keep_target`, `seq` nur bei Annahme |
| P1 #5 | `abandon` ohne Sperre, Store, Ziel | §3 `abandon`, `Arc::ptr_eq`, Lesen mit festem Ziel |
| P1 #6 | Not-Halt nach Fortsetzen als normale Rückgabe | §6 `halt_gen`, `release_as(halt)` |
| P1 #7 | kein Arbeiter beim ersten Not-Halt | §2 `ensure_worker` in jedem Pfad |
| P1 #8 | `urgent_release` bricht Serialisierung | §6 entfällt; `Stop` über den Arbeiter, `stopping`, `guard` vor Rücklesen |
| P1 #9 | blindes 803 beim Herunterfahren | §6 Nachweis vor 803, sonst nichts (Entscheidung 1) |
| P1 #10 | falsche Besitznachweise | §5 `zeroing`, exakter `expect`, `pending` mit Zustellart, `unresolved` |
| P1 #11 | `not_sent` passt nicht zum Fehlerweg | §5 Zustellart aus `SubmitResult.delivery`, kein `rollback_entry_p` |
| P1 #12 | `releasing` beim Neustart | §5 `recover` als erster Vorgang |
| P2 #13 | falsche Annahme über `InverterSenke` | §3 vorhandene SMA-Senke + `SinkRouter::fence_device`; Test 18 |
| P2 #14 | Frist 5 s je Schritt | §6 absolute Frist bis zum Draht, `releasing` persistiert |
| P2 #15 | `pending` im Port; Unverändert-Abkürzung | §4 `ActuatorApply.pending`, `BatteryActuator::ready` |
| P2 #16 | keine allgemeine Zeitgarantie | §8 Zusicherung begrenzt, Test |
| P2 #17 | Zeitbudget/Rückfall zu stark | §5 `41215` gelesen, §7 Messung ab Einreihen, Grenze neu |
| P3 #18 | 962 s ≠ 16 min | §7 neue Grenze 152 s exakt, Empfehlung 180 s |
| P3 #19 | „Tests unverändert“ widersprüchlich | §9 Nicht-SMA unverändert, SMA ausdrücklich angepasst |

## 11. Änderungen außerhalb von `dvhub-actuators` (alle mit wirkungsloser Vorgabe)

- `dvhub-core`: `GatePort::fence_device`, `GatePort::write_generation`, `ConfigHandle::on_publish`,
  `ActuatorApply.pending`, `BatteryActuator::ready`.
- `dvhub-gate`: `Gate::fence_device`; `submit_legacy` beachtet `expect_generation`, falls gesetzt.
- `dvhub-io`: Modbus-Auftrag `priority` (Vorrang in der Verbindungsschlange).
- `dvhub-kern`: `ready`-Abfrage vor der Unverändert-Abkürzung; `pending` im Write-Protokoll.
- `dvhub` (Verdrahtung): `CtxEnv` reicht `fence_device`/`write_generation` weiter.

## 12. Offen

- Lesbarkeit `44425/44427`: SMA-Liste sagt WO, Plexlog liest sie (§1). Ohne Lesbarkeit keine Übernahme.
- „Spätestens 60 s“ hält im ungünstigsten Fall nicht (§7: bis 76 s).
- Verhalten nach dem Rückfall auf `41215` = 0 W (steht der Akku oder regelt er selbst?), am Gerät ungeprüft.
