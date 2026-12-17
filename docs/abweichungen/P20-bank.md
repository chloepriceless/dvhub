# P20-bank – Gesamtvergleich Node 84694cce ↔ Rust (Bank-Lauf 13.12.2026, Zweig s13/bank)

Aufbau: `tools/parity/stack.mjs` (A = Node 84694cce im Wegwerf-Arbeitsbaum, B = Rust im Container **ohne Netz**, Colima-Profil
rs-build, DB nur per Unix-Socket, Simulator `dvhub-sim --freeze-t-s` im Rust-Container, `tools/parity/sim.mjs` auf dem Mac für Node).
Alles auf 127.0.0.1, EPEX/VPN/Datenspende/Relay/Installer aus, keine Lizenzdatei. Befehle zum Wiederholen: Abschnitt 5.

## 1. Zahlen

| Lauf | Anfragen | gleich | toleriert | abweichend |
|---|---|---|---|---|
| Node gegen Node (Nachweis ruhige Bank) | 321 | 279 | 42 | **0** |
| Node gegen Rust, erster Lauf (Bank noch unfertig) | 321 | 227 | 34 | 60 |
| nach Bankfixes und ersten Rust-Fixes (Schreiben im Simulator) | 321 | 225 | 40 | 56 |
| nach Sammelstand (Lock weg) und weiteren Fixes | 321 | 233 | 48 | 40 |
| **nach Merge dev/1.1 (Endstand 13.12. 14:11)** | 321 | 251 | 48 | **22** |

Die 321 = 145 GET-Routen, 60 Beispielanfragen, 106 statische Dateien, 10 Schritte der Schreibfolge. Schreibvergleich je Lauf als
fester Schritt der Bank (`tools/parity/schreib-vergleich.mjs`, OK/ROT): Endstand Node 27 ↔ Rust 27, **OK**.

Schreib-Szenarien (`tools/parity/schreib-szenarien.mjs`, 19 Schritte: manuell Netz-Sollwert/Ladestrom/Min-SoC/Max-Entladung und
Freigabe, DV-Einspeisegrenze, Zeitplan-Regel Beginn+Ende, Not-Halt, manuelle Vorgabe im Not-Halt, Aufheben, SIGTERM): Profil victron
**alle Schritte OK** (Register, FC, Werte, Reihenfolge gleich; 13058/13059 nie geschrieben). Profil goodwe-et: Antworten gleich, aber
der Simulator löst dort keine Schreibzugriffe aus (Node schreibt ebenfalls nichts; die EMS-Regelung braucht Akku-Leistung) – Schritt
„Aussagekraft“ steht auf ROT, **kein** Vergleichsergebnis, ein weiteres Profil mit schreibenden Simulator-Werten fehlt.
SIGTERM: Node und Rust geben im Profil victron nichts mehr frei (kein Akku-Aktuator; beides 0 Zugriffe).

## 2. Rust-Fehler, behoben (je ein Commit, Test vorher rot)

| Thema | Beleg in der Bank | Commit |
|---|---|---|
| Config-Migrationen beim Start fehlten (`migration-runner.js`, `migrations/001`): `vpn.watchdog`, `vpn.profileName`, `httpsPort`, `configSchemaVersion` | `/api/config`, `/api/config/export` | 4b239128 |
| Neue Standardwerte des Zeitplans (`schedule.default*`) galten nach dem Speichern nicht (Node `applyLoadedConfig`); Rust schrieb weiter −40 W statt −55 W an den Wechselrichter | Schreibvergleich im Simulator, `/api/status schedule.config` | dbff7389 |
| DV-Register 0/1/3/4 wurden nie aus dem Poll-Takt gesetzt (Node `polling.js:1259`): der Direktvermarkter las immer 0 | `/api/status dvRegs.0` 2733 ↔ 0 | ca65d07a |
| `victron`-Proben fehlten im Gesundheits-Tracker (Node `polling.js:1279`) | `/api/integrations/health`, `/api/integrations/victron` `heartbeatSec` | d98d6920 |

**Abweichung der letzten Zeile (b):** Rust meldet als Dauer der Probe den ganzen Poll-Takt, Node nur den Zähler-Teil
(`__pollStart` bis Zählerlesung). Der Wert liegt dadurch höher.

## 3. Weitere Fixes dieser Runde (je Commit, Test vorher rot)

Test `serve_schreibt.rs` (echtes Programm gegen Modbus-Attrappe: ohne `DVHUB_READ_ONLY` kommt der Schreibbefehl, mit `=1` keiner; mit
der alten Sperre rot), Discovery-Antwort wie Node (`manufacturer/systems/meta`), `/api/mobile-link/*` nicht-POST → 405,
`/api/eos/status` `restart` und `/api/optimizer/status` `eosRestart`/`devicePlan`, `/api/feed-in-cap/status` `loop`. `bridge` in
`/api/devices/schedulable` kam aus dev/1.1 (dort Fassung genommen).

## 4. Verbleibende Abweichungen (22 Anfragen) nach Klasse

**(c) Bank/Messung:** `/api/admin/health` (`runtime.*`), `/api/db/timescale/status` (`probeError`), `/api/epex/gaps|zones` (Fehlertext ohne Netz),
`/api/status` `clock.error` (NTP ohne Netz), `forecast.totalMB/pythonAvailable`, `telemetry.dbPath` (Unix-Socket statt TCP),
`systemWarnings` (Node: u. a. „openvpn nicht installiert“ der Mac-Umgebung), `/api/integrations/health` Histogramm (Taktzeiten),
`/api/support/tunnel/status` (Container ohne sshd).

**(b) bewusst/dokumentiert:** Version/Revision (`1.1.0-dev`, keine Git-Revision), Parquet-Bytes (anderer Schreiber), `/api/eos/status` + `optimizer/status`
`restart.mode`/`eosRestart.mode` (`in_process` statt `systemd`), `dvhubEos.*` (Rust-Kern im Prozess), `pv-providers` (`no_python` ↔ `missing_location`),
`/api/metrics` (Kennzahlfamilie nur in Rust), `mppt-export.csv` (Rust setzt zusätzlich Sicherheitskopfzeilen, Inhalt gleich).

**(a) Rust-Abweichung, offen:** `/api/status` `ctrl.batteryActuators` fehlt (Node `null`, Schlüssel nur ohne Wert; Anzeige gleich).

**Erster Schreibzugriff (0 ↔ −40 W), Ursache:** Node wertet den Zeitplan in `start()` aus, bevor der erste Poll fertig ist
(`server.js:3312–3313`, `poller.start(); scheduler.start()`): SoC unbekannt → Entlade-Boden (`control_discharge_floor … soc_unknown`) → erster Schreibwert
`0`. Rust startet den Regeltakt in einer späteren Phase; ist der Poll (Simulator antwortet in <1 ms) schon fertig, ist der SoC bekannt und der erste Wert
`−40`. Wiederholung: 13 Läufe, 12× gleich (`0`), 1× Rust `−40`. An echter Hardware (Poll dauert Millisekunden bis Sekunden) ist die
Reihenfolge wie Node. Als (b) eingestuft (Wettlauf der Startreihenfolge, Regel selbst gleich), nicht geändert.

## 4a. Systembefund (erledigt)

Die feste Lese-Sperre (`force_read_only()` in `main.rs`) ist mit dem Zweig s13/schreiben entfernt; `serve` steuert wie Node, nur `DVHUB_READ_ONLY=1`
sperrt. Die Sonderbinärdatei der ersten Runde entfällt.

## 5. Wiederholen

```sh
export DOCKER_HOST=unix://$HOME/.colima/rs-build/docker.sock
export NODE_REF_DIR=<Wegwerf-Arbeitsbaum bei 84694cce>/dvhub PARITY_RUN_DIR=$HOME/.worktrees/<lauf-ordner>
export PARITY_PG_CONTAINER=<eigener-name> PARITY_PG_SOCK_VOL=<eigenes-volume>
scripts/in-builder.sh cargo build -p dvhub -p dvhub-sim
tools/parity/bank.sh node                       # Nachweis Node gegen Node
tools/parity/bank.sh rust                       # Anfragen + Schreibvergleich (OK/ROT)
node tools/parity/schreib-szenarien.mjs [--manufacturer goodwe-et]   # Szenarien je Profil
```
