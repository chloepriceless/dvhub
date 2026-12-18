# OHMRAKEL42 komplett in Rust – Inventar (Stand 08.12.2026)

Referenz: eos-fork `dvhub/ohmrakel42-release` fab6332f (= upstream 25a0a374 + Reserve + Fixes). Rust: `crates/eos-ohmrakel`
(Kern) und `crates/dvhub-optimizer/src/ohm_engine` (Anfrage → Kern-Eingabe, Lösung/Plan, REST-Fassade).

## 1. Kern (`crates/eos-ohmrakel`)

Stand dev/1.1 10007fa = Release-Port c62cb12 + Einzeltests ed96c7e (nur `Cargo.toml` weicht ab: Workspace-Felder).
Damit gelten die 96/96 bitgleichen Aufnahmen und die Fixes (a)/(b) samt Reserve (Bericht
`~/Projects/eos-bench/ohmrakel42/rust-release/BERICHT.md`). Haushaltsgeräte rechnet der Kern schon
(`devices/appliance.rs`, `search/appliances.rs`, Geräte-Züge in `search/search.rs`).

| Python | Zeilen | Rust | Stand |
|---|---|---|---|
| `kernel/{core,problem,simulate,selfconsumption}.py` elektrisch inkl. Geräte | ~1700 | `kernel/*` | fertig |
| `search/{search,moves,dpkernel,actions,checks,warmstart,settings,appliances}.py` elektrisch | ~3200 | `search/*` | fertig |
| `objective.py`, `tailvalue.py`, `terminalvalue.py` elektrisch | ~2300 | ebenso | fertig |
| Wärme im Kern: `kernel/simulate.py` (62 Stellen), `objective.py` (63), `search/{search,moves,checks,warmstart,dpkernel}.py` (~150) | ~800 | `reject_thermal()` | **fehlt** |
| `search/heatplan.py` (lineares Programm, `scipy.optimize.linprog` = HiGHS) | 330 | – | **fehlt**; bitgleich nur mit derselben HiGHS-Fassung wie scipy (C++-Bibliothek) |
| `devices/models/thermal.py` (Zonenmodell, Wärmepumpen-Kennlinien) | 567 | – | **fehlt** |

## 2. Anfrage (`ohm_engine/resolve.rs`, Python `optimization/request/*`, `devices/*`)

| Python | Zeilen | Stand |
|---|---|---|
| `request/{request,grid,task}.py`, `request/devices.py` Akkus/Autos/WR, `reserve.py` | – | fertig (P09, 68 Aufnahmen) |
| `request/devices.py` Geräte (`_appliance`, `_run_started`, `_run_starts`, `_completed_cycles`) | ~300 | **dieses Paket** |
| `devices/appliancescheduling.py` (ApplianceTimes, plan_appliance, open orders, estimate_daily_load; Herbststunden-Fix 795288de: Fristen als Zeitpunkte) | 1095 | **dieses Paket** |
| `devices/appliancehistory.py` (OpenOrders, safe_choices, run_ends, count_of_day) | 192 | **dieses Paket** |
| `devices/appliancemasks.py` (Fenster-Masken) | 191 | dieses Paket ohne Zeitfenster |
| `config/configabc.py` TimeWindow/CycleTimeWindowSequence (`time_windows`, `cycle_time_windows`) | – | **fehlt** → Unsupported mit Grund |
| `devices/settings/homeappliancesettings.py` | 386 | dieses Paket (Felder, Vorgaben, Prüfungen) |
| `request/thermal.py` (ThermalResolver), `devices/settings/heatsourcesettings.py`, `devices/heatpump.py` | 1846 | **fehlt** |
| Profile mit Temperatur-/SoC-Kennfeld, periodische Vollladung (`fullcharge.py`) | – | Unsupported (P09) |

## 3. Lösung (`ohm_engine/outcome.rs`, Python `solution.py`)

| Python | Stand |
|---|---|
| Akku/Auto-Spalten, FRBC-Anweisungen, native Lösung, Restwert | fertig (P09) |
| `solution.py` 0/0-Fix fab6332f (Grenzwert ohne nutzbare Energie) | in P09 enthalten (Aufnahmen auf fab6332f) |
| Geräte: `appliance_energy`, `appliance_running`, `<id>_run/off_op_*`, DDBC-Anweisungen mit Stopp, `controls.<id>_starts` | **dieses Paket** |
| Wärme: `thermal_plans_of`, Vorhersagespalten, Wärmepläne | **fehlt** |
