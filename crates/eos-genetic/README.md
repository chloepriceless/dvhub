# eos-genetic – nativer EOS-GENETIC-Optimierer

Port des GENETIC-Optimierers von Akkudoktor-EOS (Python) nach Rust, ohne Python-Laufzeit.
Lizenz Apache-2.0 (siehe `NOTICE`).

**Referenz (P4, seit 21.11.2026):** Zweig `dvhub/rc3-plus-eigene` **db8aa0a7** = EOS v0.4.0rc3 (525dad18)
+ unsere Änderungen (#1518 feste Rechenreihenfolge/stabile Sortierung, #1531 C Netzbezugsgrenze + D
Schwellen-Spitzenkappung, #1532 A E-Auto-Ladebeginn + B Startlösungen/Verschiebe-Mutation + E Wertstufen
`soc_value_steps`) + Backports #1423/#1483 + B4/9b (Slot-0-Teilung auch ohne Grenze). Alle Paritätsdaten
sind gegen diese Referenz erzeugt. Kern (R2, 80676e2) sowie Anfrage, Lösung und Fassade (R3) rechnen wie
db8aa0a7: P1/P2 bitgleich, P3 identisch, Anfrage/Lösung/E2E ohne Abweichung (Zahlen und offene Punkte in
`.planning/eos-genetic/P4-PHASE2-UEBERGABE.md`). Vorher: fcea184 = upstream main 93ccb8d + #1397/#1401 +
A/B/C im Stand 10.11.

## Aufbau

| Modul | Python-Vorbild |
|---|---|
| `pyrandom` | CPython `random` (MT19937, `seed`, `random`, `randint`, `randrange`, `choice`, `sample`, `uniform`) |
| `numpy` | paarweise Summe, `nansum`, `mean`, `interp`, `quantile`, `median`, `argsort` (quicksort/Introsort und `kind="stable"`), `linspace`; `DotKernel` (BLAS-`ddot`) |
| `params`, `settings` | `geneticparams.py`, Geräteparameter, `geneticsettings.py` |
| `devices::{battery, inverter, homeappliance}` | `devices/genetic/*`, `devicesabc.py` |
| `selfconsumption` | `prediction/interpolator.py` + `utils/gridinterpolator.py` (Tabelle in `data/`) |
| `simulation` | `GeneticSimulation.simulate`, `evaluate_inner`, `_evaluate_uncached` |
| `curves` | `terminalvalue.py`, `tailvalue.py` |
| `genetic` | `GeneticOptimization` (Startgenome, Warmstart, Mutation, `cxTwoPoint`, `mutUniformInt`, `selTournament`, HallOfFame, adaptive Schleife, lokale Suche, Fitness-Cache) |
| `request` | Auftrag → Parameter: Konfiguration, Prognose-Import, Messwerte, `ConfigOptimizationRequest.resolve` |
| `solution`, `convert` | `geneticsolution.py`, `core/emplan.py` (Antwort, Lösung, Plan) |
| `api` | `run_job(&Job, &RunOptions) -> RunOutput {optimize, plan, solution}` |
| `facade`, `bin/dvhub-optimize` | EOS-kompatible HTTP-Fassade (`serve`) und CLI (`run`) |
| `parity`, `bin/eos-genetic-parity` | Paritäts-Vergleich mit der Python-Referenz |

## Rechenprofil (wichtig)

**eos-genetic rechnet immer mit einem festen Profil** (`NumericProfile::RELEASE`: sequentielles
Skalarprodukt, `interp` ohne FMA) – gleiche Eingabe + Seed ergibt auf jedem Gerät denselben Plan
(aarch64, armv7, x86_64). Seit #1518 rechnet die Python-Referenz genauso (`fixed_order_dot`: Summe in
Index-Reihenfolge, ohne FMA): **das Release-Profil ist das Referenzprofil**, Paritäts-Vergleiche
laufen mit `sequential`. Die OpenBLAS-Nachbildungen (`EOS_GENETIC_DOT_KERNEL=neoversen1|cortexa53`)
bleiben nur für Vergleiche mit älteren Python-Ständen (vor #1518, `np.dot`).

## Paritäts-Suite

Gemeinsame Umgebung: `parity/p4env.sh` (Referenzquelle = schreibgeschützter Schnappschuss des Commits
`EOS_REF_COMMIT` aus `~/Projects/eos-rc3-plus-eigene`, schlankes Python-Image `python:3.13.15-slim` per
Digest + rc3-Abhängigkeiten `pydeps-rc3-linux-aarch64` für die bit-sensiblen Läufe, Mac-venv
`~/.cache/eos-venv-p4-rc3` für Anfrage/Lösung/NumPy; Daten je Referenz unter
`~/Projects/eos-bench/native/p4/data/<commit>/`). `parity/p4env.sh --show` zeigt die Werte, alle lassen sich per
Umgebungsvariable überschreiben. Jede Ablage trägt `REFERENCE.json`; ein Ordner einer anderen Referenz wird
abgelehnt statt still wiederverwendet.

```sh
parity/core/run_reference.sh --at 2026-11-05T03:00:00+01:00 --seed 1 --name x   # ein Python-Kernlauf
parity/core/make_fixtures.sh [name …]            # In-Repo-Kern-Fixtures (fixture-jobs.txt) neu
parity/core/run_p2_batch.sh [jobs.txt] [P]       # viele Referenzläufe (Standard p2-jobs.txt → $P4_DATA/core)
CORE_OUT=$P4_DATA/p3 parity/core/run_p2_batch.sh parity/core/p3-jobs.txt 6   # P3-Referenzen
parity/core/run_parity.sh p1|p2                  # P1 Einzelbewertungen, P2 ganze Läufe (bitgleich)
parity/core/run_p3.sh                            # P3: Release-Profil vs. Python, €/Tag
parity/e2e/run_e2e.sh [seed]                     # DVhub-Auftrag → optimize/plan/solution vs. Python-Server
python3 parity/request/make_jobs.py && python3 parity/request/run_reference.py   # Anfrage-Fälle
parity/solution/run_reference.sh [--only NAME]   # Lösung/Plan-Fixtures
parity/numpy/run_reference.sh                    # NumPy-/Endwertkurven-Fixtures
parity/compat/run-compat.sh                      # echte DVhub-Module gegen die native Fassade
```

Regressionstests in `tests/` (`core_parity`, `numpy_parity`, `request_parity`, `solution_parity`,
`facade_*`) laufen mit `./build-in-docker.sh cargo test`.

## Speicher im Dauerbetrieb (`parity/mem/`)

`serve` rechnet jeden Lauf in einem Kindprozess (`facade/runner.rs`); der Elternprozess hält nur
Konfiguration, Prognosen (Fenster `PRED_KEEP_MS`), Messwerte und das letzte Ergebnis. Werkzeuge:

```sh
parity/mem/build.sh cargo zigbuild --release --target aarch64-unknown-linux-musl -p membridge --features count
parity/mem/replay.sh JOBS.jsonl N OUT.csv membridge          # viele Pläne in EINEM Prozess, RSS je Plan (Linux)
parity/mem/replay.py JOBS.jsonl OUT.csv N -- yearbridge      # dasselbe auf dem Mac (resident + phys_footprint)
parity/mem/serve_drive.py URL N OUT.csv --pid PID --cache 0 FIXTURE.json…   # Aufträge gegen `serve` wie DVhub
parity/mem/childwatch.sh OUT.csv                             # Spitzen-RSS jedes `run`-Kindprozesses
```

`membridge` ist die `yearbridge` der Jahresrechnung mit Zähl-Allokator (`count`: lebende Heap-Bytes
vor/nach jedem Plan) bzw. `mimalloc` zum Vergleich; kein Workspace-Mitglied. Stand 10.11.2026
(aarch64-musl, Daten `~/Projects/eos-bench/native/m2/mem/res/`): Heap nach jedem Plan 62–122 KB über
768 Pläne ohne Trend (kein Leck), RSS nach dem Plan 1,2 MB; `serve`-Elternprozess 4,6–6,2 MB über
1000 Läufe, Kind 3–8 MB mit `fitness_cache_max_entries = 0`, bis 78 MB ohne Grenze (null). Das
„Wachsen“ auf 65 MB in der Jahresrechnung ist macOS-`ru_maxrss` (libmalloc behält freigegebene Seiten
resident; `phys_footprint` bleibt 6–10 MB). mimalloc hält 11–15 MB statt 1,2 MB – musl bleibt.

## Nicht unterstützt

- `time_windows`/`shared_time_windows` bei Haushaltsgeräten (DVhub sendet sie nicht) → Ablehnung.
- Prognose-Provider, die selbst Daten holen; nur die `*Import`-Provider.
- Wärmepumpe (`devices/genetic/heatpump.py`) – nicht Teil des GENETIC-Laufs, den DVhub nutzt.
- main-Funktionen, die rc3 nicht hat: periodische Vollladung (#1486; `cell_chemistry`/`full_charge_*`
  nimmt die Anfrage wie rc3 an und verwirft sie), #1447-Messwertfilter, ausführliche Fehlertexte.

D (Schwellen-Spitzenkappung) und E (`soc_value_steps`) sind seit P4/R3 durchgehend unterstützt: Kern,
Anfrage (E aus `devices.electric_vehicles.*`, D wirkt über `max_grid_import_power_w`), Lösung
(`peak_shaving_wh_per_hour`, `peak_shaving_threshold_w` an jeder Akku-Anweisung, Klemm-Ausnahme) und
Fassade (`soc_value_steps` in den Akku-/E-Auto-Vorlagen von `GET /v1/config`).
