# Golden-Vektor-Hook (PLAN §2.6 Weg 2)

Die bestehende Node-Testsuite wird zur Spezifikation für Rust. Ein `node --import`-Hook umhüllt die Exporte
gewählter DVhub-Module und schreibt während des Testlaufs jeden Aufruf als Vektor mit. Rust spielt die Vektoren ab
(`crates/dvhub-vectors`).

## Vektoren neu ziehen

```sh
PATH=/opt/homebrew/opt/node@22/bin:$PATH TMPDIR=<scratch> node tools/node-vectors/hook/run.mjs
#   --ref 8c0f34ea --zweig feat/vcl-tor   Node-Stand (Vorgabe: der Pin aus dem Abgleich 20.11.)
#   --max 200                              N: höchstens N reine (und N/4 unreine) Vektoren je Funktion
#   --nur test/a.test.js,test/b.test.js    nur diese Testdateien (schnell, zum Ausprobieren)
#   --ohne-vergleich                       Suite nicht zusätzlich ohne Hook laufen lassen
#   --behalten                             Wegwerf-Worktree nicht entfernen (Fehlersuche)
```

Ablauf: Wegwerf-Worktree des DVhub-Repos auf dem Pin (`git worktree add --detach`, nie `checkout` im Repo) →
`npm ci` → Selbstprüfung → Suite **ohne** Hook → Suite **mit** Hook → Vergleich (gleiche Zahlen, gleiche roten
Dateien, sonst Abbruch ohne Ausgabe) → Zusammenführen → jeder reine Vektor wird gegen das Original abgespielt →
`testdata/vectors/<modul>.jsonl` + `PIN.txt` → Worktree weg. Node 22 ist Pflicht (Node 26 macht DVhub-Tests falsch
rot). Dauer ≈ 15 min (zwei Suite-Läufe). Danach `cargo test -p dvhub-vectors`.

## Neues Modul aufnehmen

1. Eintrag in `modules.json`: `{"id": "services/…/x.js"}` (Pfad relativ zu `dvhub/`).
   - `exclude: ["fn"]` — Export nicht aufzeichnen (z. B. Fabriken, die Dateien schreiben).
   - `prefer: ["test/gate-"]` — Vektoren aus diesen Testdateien bei der Auswahl zuerst (sonst nach Hash).
   - `max: 300` — höchstens so viele reine Vektoren je Funktion für dieses Modul (sonst `--n`, Vorgabe 200). Für die
     Tor-Sitzungen: seit `performance.now` mit Wert aufgezeichnet wird (auch ein von Tests ersetztes, WUNSCH-P03-1),
     sind die früher unreinen Sitzungen rein und brauchen eigene Plätze.
   - `emit: false, ambient: true` — Zustandsleser (z. B. `read-only-guard.js`): keine eigenen Vektoren, aber jeder
     Aufruf steht als Eingabe `{call, args, result}` im `ext` des äußeren Vektors.
2. In `crates/dvhub-vectors/tests/format.rs` das Modul in `module_tests!` eintragen (ein Test prüft die Liste).
3. Vektoren neu ziehen (oben), Ergebnis in `PIN.txt` ansehen (`rein`, `unrein`, `verworfen` je Funktion).
4. Sobald Rust das Modul hat: Abspieltest daneben (Vorlage `gate_delivery.rs` für reine Funktionen,
   `gate_owner.rs` für Sitzungen).

## Format (`dvhub.vector/1`, eine JSON-Zeile je Vektor, Schlüssel sortiert)

| Feld | Bedeutung |
|---|---|
| `modul`, `fn`, `args` | Export und Argumente |
| `result` / `throws` | Rückgabe bzw. geworfener Fehler (genau eins) |
| `argsAfter` | Argumente nach dem Aufruf, nur wenn die Funktion sie verändert hat |
| `async` | Promise; `result` ist der aufgelöste Wert |
| `ext` | Eingänge von außen in Reihenfolge: `{cb, args, result, settled?}` Rückruf in den Aufrufer (`settled` = Zeitmarke, wann sein Promise erledigt wurde), `{clock, result}` Uhr gelesen, `{call, args, result}` Zustandsleser |
| `events` | Sitzung (Fabrik): `{i, m, args, result/throws, ext, start?, end?, yield?}` je Methodenaufruf auf dem Rückgabewert; `start`/`end`/`settled` sind je Sitzung durchgezählte Zeitmarken, `yield` = der Aufrufer gab vor diesem Beginn ab (`await`) |
| `clock` | welche Uhr gelesen wurde (`Date.now`, `new Date()`, `Date()`, `performance.now`); Werte in `ext` |
| `impure` | nicht abspielbar (siehe unten) — nur Beleg, nie Soll |
| `notes` | Hinweis ohne Folgen (z. B. `callback-reentrant`) |
| `src` | Testdatei, aus der der Vektor stammt |

Werte, die JSON nicht kennt, stehen als Objekt mit einem `$`-Schlüssel: `{"$undefined":true}`,
`{"$num":"NaN"|"Infinity"|"-Infinity"|"-0"}`, `{"$date":"ISO"}`, `{"$map":[[k,v]]}`, `{"$set":[…]}`,
`{"$error":{name,message,…}}`, `{"$bytes":"hex"}`, `{"$bigint":"…"}`; Funktionen als `{"$cb":"0.sinks.inv.write"}`
(Rückruf des Aufrufers, Etikett = Pfad im Argument), `{"$fn":"modul#name"}` (Export) oder `{"$fn":"name"}`;
`{"$ref":n}` = dasselbe Objekt wie das Ergebnis von Ereignis n (0 = Rückgabe der Fabrik).

Rückrufe aus Ereignis-Argumenten heißen `@<i>.<pfad>` (z. B. die Senke aus `attachSink`).

**Abspielen** (`verify.mjs`, Vorlage für Rust): Eingänge in `ext` werden in genau dieser Reihenfolge verbraucht —
Rückruf und Zustandsleser mit Argumentvergleich, Uhr mit Art. Hat die Sitzung Zeitmarken, laufen Ereignis-Beginn,
Ereignis-Ende und Erledigung der Rückruf-Promises in Zeitmarken-Reihenfolge (überlappende Writes, die in umgekehrter
Reihenfolge quittiert werden); Beginn-Schritte synchron, nur vor `yield` wird die Warteschlange geleert. Async-Ergebnisse
werden bei der Erledigung geprüft. Zustandsleser (`ambient`) liefern beim Abspielen die aufgezeichnete Antwort.
Unerledigte Ereignisse (Prozessende) gibt es nur in `unsettled`-Sitzungen (Rust: `Outcome::Pending`).

## Was nicht geht (und wie der Hook damit umgeht)

| Fall | Behandlung |
|---|---|
| Uhr (`Date.now`, `new Date()`, auch gemockt über `t.mock.timers`) | Wert in `ext`, Vektor bleibt abspielbar |
| Zufall (`Math.random`, `crypto.random*`), `process.hrtime`, Timer (`setTimeout` …) | `impure` |
| Rückruf aus einem früheren Aufruf (versteckter Modulzustand, z. B. `setNotHaltProbe`) | `impure: state:callback` |
| Rückruf außerhalb jedes Methodenaufrufs der Sitzung (Test ruft eine Senke direkt) | `impure: callback-outside:<etikett>` |
| Funktion in Liste, eingefrorenem oder zu tiefem Argument; Klasseninstanz im Argument | `impure: opaque-fn` / `opaque-arg` |
| Modul-Mocks (`mock.module`), Umgebung als Modulzustand, Wiedereintritt mit Zustandsänderung | nicht erkennbar → das Abspielen gegen das Original fällt durch → Vektor verworfen (`verworfen` in der PIN) |
| Fabrik, die selbst Dateien liest/schreibt (`createGridShareTracker`) | per `exclude` ausgenommen; nur die reinen Funktionen des Moduls |
| Klassen-Exporte, async Fabriken, Methoden in verschachtelten Objekten | nicht umhüllt bzw. nur als Ergebnis aufgezeichnet |
| Sitzung > 400 Ereignisse, Zeile > 256 KiB | `impure: events-truncated` bzw. verworfen (`zugross`) |
| `performance.now` (monotone Uhr, A11) | Sonde als Datenfeld (kein Accessor), damit `t.mock.method(performance, 'now')` weiter geht. Ein Test-Ersatz (mock.method, Zuweisung, `mono-follows-date`) wird beim nächsten Aufruf ebenfalls umhüllt und mit Wert aufgezeichnet; was die Ersatz-Uhr intern liest, zählt nicht (P00, 08.12.2026, WUNSCH-P03-1). Nur ein nicht beschreibbares `performance.now` bleibt `mocked:performance.now` |
| Funktionen, die eine Uhr-Funktion **per Identität** vergleichen (`mono-clock.js` `stampMono`/`monoStampOf`, `peak-shaving/index.js` `knownMaxDischargeW`) | nicht hookbar: der Hook umhüllt Funktions-Argumente, die Identität passt danach nicht mehr → Tests werden rot. `mono-clock.js` ist nicht in `modules.json`, `knownMaxDischargeW` steht in `exclude`; ausgenommene Exporte werden auch nicht umhüllt (`loader.mjs`, P00 08.12.2026). Parität dort über Spuren/Einzeltests des Pakets |

## Bausteine

| Datei | Aufgabe |
|---|---|
| `register.mjs` | Einstieg für `--import`; Uhr/Zufall beobachten, Loader registrieren |
| `loader.mjs` | ersetzt gewählte Module durch eine Hülle (`export *` + umhüllte Funktionen; acorn aus DVhubs `node_modules`) |
| `runtime.mjs` | Aufzeichnung: Rückrufe, Sitzungen, Markierungen, Puffer (N kleinste Hashes je Funktion), Rohdatei je Prozess |
| `serialize.mjs` | Kodierung mit `$`-Markierungen, kanonisches JSON |
| `verify.mjs` | spielt Vektoren gegen das Original ab (frische Modulinstanz, Rückrufe, Uhr und Zustandsleser aus der Aufzeichnung, Zeitleiste); auch als `node verify.mjs --dvhub <…/dvhub> <datei.jsonl>` |
| `replay-context.mjs`, `replay-ambient.mjs` | gemeinsamer Abspiel-Kontext; Hülle der Zustandsleser beim Abspielen |
| `merge.mjs` | Rohdateien zusammenführen, auswählen, prüfen, schreiben, `PIN.txt` |
| `run.mjs` | Läufer (oben) |
| `selftest.test.mjs` | Selbstprüfung an einer Fixture; u. a. muss ein verfälschtes Ergebnis beim Abspielen rot werden |

Selbstprüfung allein: `DVHUB_VEC_ACORN_FROM=<…/dvhub mit node_modules> node --test tools/node-vectors/hook/selftest.test.mjs`.
