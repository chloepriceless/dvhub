#!/usr/bin/env python3
"""Referenz-Ausgaben der GENETIC-Lösung (GeneticSolution, POST /v1/optimize, Lösung, Plan).

Läuft gegen die Python-Referenz (P4: Zweig dvhub/rc3-plus-eigene, Commit und Quelle siehe
parity/p4env.sh, Mac-venv mit rc3-uv.lock). Jedes Szenario läuft in einem eigenen Prozess (eigene
Zeitzone des "Servers", eigener Konfigurationsordner):

  1. EOS-Konfiguration in Temp-Ordnern (wie eos-bench/gridlimit/glplan_up.py),
  2. "jetzt" per time_machine fest, Seed fest, kleine Läufe (20 Individuen x 20 Generationen),
  3. ``EnergyManagement.run(mode=OPTIMIZATION, algorithm=GENETIC, genetic_parameters=...)``
     – genau der Weg des Servers: optimize_ems, optimization_solution(), energy_management_plan(),
  4. die drei Endpunkte über die echte FastAPI-App (TestClient): POST /v1/optimize (EMS.run auf
     die schon gerechnete Lösung umgebogen), GET .../optimization/solution, GET .../plan.

Instruktions-IDs: ``emplan`` erzeugt ``{resource_id}@{uuid4()}``. Für reproduzierbare Vergleiche
bekommt nur das Modul ``emplan`` einen eigenen ``uuid4`` (splitmix64, derselbe Algorithmus wie
``solution::InstructionIds::Seeded`` in Rust). Alle anderen UUIDs (z. B. Pydantic-Hash-IDs) bleiben
unberührt.

Aufruf (setzt Quelle, venv, time-machine und ein frisches HOME):
  parity/solution/run_reference.sh [--only NAME]

Ausgabe: parity/fixtures/solution/<szenario>/{genetic_solution,optimize_response,
optimization_solution,plan,context}.json
"""

from __future__ import annotations

import argparse
import asyncio
import datetime as dt
import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from zoneinfo import ZoneInfo

HERE = Path(__file__).resolve().parent
OUT_ROOT = HERE.parent / "fixtures" / "solution"
# Pfade über Umgebungsvariablen: run_reference.sh setzt HOME auf ein Wegwerf-Verzeichnis.
BENCH = Path(os.environ.get("EOS_BENCH_DIR", str(Path.home() / "Projects/eos-bench")))
BASE_CONFIG = BENCH / "cases/noev/EOS.config.json"
LOG_DIR = Path(os.environ.get("SOLUTION_LOG_DIR", str(Path.home() / "Projects/eos-bench/native/p4/solution/logs")))

MASK64 = (1 << 64) - 1


class SplitMix64:
    """splitmix64 (Steele/Lea/Flood), identisch zu ``solution::SplitMix64`` in Rust."""

    def __init__(self, seed: int) -> None:
        self.state = seed & MASK64

    def next(self) -> int:
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK64
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
        return z ^ (z >> 31)


def seeded_uuid4_factory(seed: int):
    import uuid as _uuid

    rng = SplitMix64(seed)

    def uuid4() -> _uuid.UUID:
        hi = rng.next()
        lo = rng.next()
        return _uuid.UUID(int=(hi << 64) | lo, version=4)

    return uuid4


# --------------------------------------------------------------------------- Szenarien

BATTERY = {
    "device_id": "battery1",
    "capacity_wh": 20000,
    "charging_efficiency": 0.9748846085563152,
    "discharging_efficiency": 0.9748846085563152,
    "max_charge_power_w": 10000.0,
    "min_soc_percentage": 5,
    "max_soc_percentage": 100,
    "charge_rates": [round(0.1 * i, 1) for i in range(11)],
    "levelized_cost_of_storage_kwh": 0.036,
}
INVERTER = {
    "device_id": "inverter1",
    "max_power_wh": 10000.0,
    "battery_id": "battery1",
    "ac_to_dc_efficiency": 0.97,
    "dc_to_ac_efficiency": 0.906,
    "dc_to_ac_efficiency_curve": [[0.0367, 0.908], [0.1303, 0.953], [0.5447, 0.915], [0.9202, 0.888]],
    "dc_to_ac_efficiency_reference_load_fraction": 0.5884,
    "max_ac_charge_power_w": 8000.0,
}
EV = {
    "device_id": "ev11",
    "capacity_wh": 65200,
    "charging_efficiency": 0.88,
    "discharging_efficiency": 0.88,
    "max_charge_power_w": 11000.0,
    "max_soc_percentage": 100,
    "charge_rates": [round(0.1 * i, 1) for i in range(11)],
}

SCENARIOS: dict[str, dict] = {
    # Hausakku allein, 15 min, Sekundenbruchteile im "jetzt".
    "bat900": dict(now="2026-11-10T10:07:31.250000", tz="Europe/Berlin", server_tz="Europe/Berlin",
                   interval=900, battery=True, soc=40),
    # Hausakku + E-Auto mit Frist und Ladebeginn.
    "batev900": dict(now="2026-11-10T16:20:00", tz="Europe/Berlin", server_tz="Europe/Berlin",
                     interval=900, battery=True, soc=60,
                     ev=dict(initial_soc_percentage=35, min_soc_percentage=70,
                             min_soc_deadline_datetime="2026-11-11T07:00:00+01:00",
                             charge_start_datetime="2026-11-10T18:00:00+01:00")),
    # Direktvermarktung: Akku darf ins Netz (dc/export-Zustände).
    "dm900": dict(now="2026-11-10T06:45:00", tz="Europe/Berlin", server_tz="Europe/Berlin",
                  interval=900, battery=True, soc=85, direct_marketing=True,
                  battery_extra={"grid_export_rates": [0.25, 0.5, 0.75, 1.0]}),
    # Netzbezugsgrenze am Wechselrichter.
    "gridlimit900": dict(now="2026-11-10T01:30:00", tz="Europe/Berlin", server_tz="Europe/Berlin",
                         interval=900, battery=True, soc=10,
                         inverter_extra={"max_grid_import_power_w": 6000.0}),
    # Zwei Haushaltsgeräte (so wie DVhub sie schickt), eines mit Frist.
    "appl900": dict(now="2026-11-10T08:00:00", tz="Europe/Berlin", server_tz="Europe/Berlin",
                    interval=900, battery=True, soc=50,
                    appliances=[
                        dict(device_id="dishwasher1", consumption_wh=1500, duration_h=2,
                             earliest_start_datetime="2026-11-10T09:00:00+01:00",
                             deadline_datetime="2026-11-10T15:00:00+01:00"),
                        dict(device_id="washer1", consumption_wh=900, duration_h=1),
                    ]),
    # Stündlich, Zeitumstellung (25-h-Tag), E-Auto schon voll genug, ein Gerät (washingstart),
    # FIXED-Endwert, Server-Ortszeit UTC.
    "dst3600": dict(now="2026-10-25T00:30:00", tz="Europe/Berlin", server_tz="UTC",
                    interval=3600, battery=True, soc=70, terminal_mode="FIXED",
                    ev=dict(initial_soc_percentage=80, min_soc_percentage=50,
                            min_soc_deadline_datetime="2026-10-25T08:00:00+01:00"),
                    appliances=[dict(device_id="dishwasher1", consumption_wh=1200, duration_h=2,
                                     earliest_start_datetime="2026-10-25T01:00:00+02:00")]),
    # P4 D/E/B4: Netzbezugsgrenze unter der E-Auto-Leistung, Lauf mitten im Slot, E-Auto lädt jetzt
    # (Slot-0-Teilung), Wertstufen über dem Ziel (E); Akku-Anweisungen tragen peak_shaving_threshold_w.
    "gridlimitev900": dict(now="2026-11-10T16:27:30", tz="Europe/Berlin", server_tz="Europe/Berlin",
                           interval=900, battery=True, soc=55,
                           inverter_extra={"max_grid_import_power_w": 8000.0},
                           ev=dict(initial_soc_percentage=30, min_soc_percentage=60,
                                   min_soc_deadline_datetime="2026-11-11T06:00:00+01:00",
                                   soc_value_steps=[[85.0, 0.25], [95.0, 0.12]])),
    # Grenze −0 W: Python macht daraus +0 (positive_zero), die Anweisungen tragen 0.0.
    "negzero900": dict(now="2026-11-10T21:00:00", tz="Europe/Berlin", server_tz="Europe/Berlin",
                       interval=900, battery=True, soc=80,
                       inverter_extra={"max_grid_import_power_w": -0.0}),
    # Ohne Hausakku/Wechselrichter, nur E-Auto (Randfall ohne Akku-Spalten).
    "nobat900": dict(now="2026-11-10T19:00:00", tz="Europe/Berlin", server_tz="Europe/Berlin",
                     interval=900, battery=False, soc=0,
                     ev=dict(initial_soc_percentage=20, min_soc_percentage=60,
                             min_soc_deadline_datetime="2026-11-11T06:00:00+01:00")),
}

PRED_H = 24
HORIZON_H = 6
TAIL_H = 12
SEED = 7
GENS = 20
INDIVIDUALS = 20
ID_SEED = 0x5EED_0000


def series(start_local: dt.datetime, n: int, interval: int):
    """Synthetische, aber krumme Reihen ab Mitternacht (Wh je Slot, EUR/Wh)."""
    pv, load, price, feed = [], [], [], []
    slot_h = interval / 3600.0
    for j in range(n):
        t = start_local + dt.timedelta(seconds=j * interval)
        h = (t.hour + t.minute / 60.0)
        sun = max(0.0, math.sin(math.pi * (h - 7.5) / 9.0)) if 7.5 <= h <= 16.5 else 0.0
        pv.append(round(sun * 6200.0 * slot_h * (1.0 + 0.1 * math.sin(j * 0.7)), 3))
        load.append(round((350.0 + 250.0 * math.sin(math.pi * h / 12.0) ** 2 + 37.0 * (j % 5)) * slot_h, 3))
        spot_ct = 9.0 + 7.5 * math.sin(2 * math.pi * (h - 13.0) / 24.0) + 1.3 * math.cos(j * 1.3)
        if 12.0 <= h < 13.0:
            spot_ct -= 12.0  # negative Preise mittags
        price.append((1.2252 * spot_ct + 15.98) / 1e5)
        feed.append((spot_ct + 3.052) / 1e5 if spot_ct >= 0 else spot_ct / 1e5)
    return pv, load, price, feed


def setup_env(scn: dict) -> Path:
    cfg = json.loads(BASE_CONFIG.read_text())
    tmp = Path(tempfile.mkdtemp(prefix="eos-solution-"))
    for sub in ("home", "config", "data"):
        (tmp / sub).mkdir()
    cfg["general"]["data_folder_path"] = str(tmp / "data")
    cfg["general"]["timezone_override"] = scn["tz"]
    cfg["logging"] = {"file_path": str(tmp / "data" / "eos.log"), "console_level": "ERROR"}
    cfg["feedintariff"]["direct_marketing_enabled"] = bool(scn.get("direct_marketing", False))
    cfg["optimization"]["genetic"].update(
        {"seed": SEED, "workers": 1, "tail_horizon_hours": TAIL_H,
         "terminal_value_mode": scn.get("terminal_mode", "AUTO"), "terminal_value_window_hours": 24,
         "penalties": {"ev_soc_miss": 10, "ac_charge_break_even": 1.0},
         "fitness_cache_max_entries": 3000, "interval_sec": scn["interval"],
         "individuals": INDIVIDUALS, "generations": GENS, "horizon_hours": HORIZON_H})
    cfg["ems"] = {"interval": float(scn["interval"])}
    cfg["prediction"] = {"hours": PRED_H, "historic_hours": 48}
    (tmp / "config" / "EOS.config.json").write_text(json.dumps(cfg))
    for k in list(os.environ):
        if k.startswith("EOS_"):
            del os.environ[k]
    os.environ.update(HOME=str(tmp / "home"), EOS_DIR=str(tmp), EOS_CONFIG_DIR=str(tmp / "config"),
                      EOS_DATA_DIR=str(tmp / "data"), EOS_LOGGING__CONSOLE_LEVEL="ERROR")
    return tmp


def run_scenario(name: str) -> None:
    scn = SCENARIOS[name]
    os.environ["TZ"] = scn["server_tz"]
    import time

    time.tzset()
    tz = ZoneInfo(scn["tz"])
    now = dt.datetime.fromisoformat(scn["now"]).replace(tzinfo=tz)
    interval = scn["interval"]
    midnight = now.replace(hour=0, minute=0, second=0, microsecond=0)
    # Slots ab Mitternacht bis jetzt + Prognosestunden (über absolute Zeit, DST-fest).
    elapsed = int((now - midnight).total_seconds())
    off = elapsed // interval
    n = off + PRED_H * 3600 // interval
    pv, load, price, feed = series(midnight, n, interval)

    setup_env(scn)
    sys.argv = sys.argv[:1]
    import time_machine

    from akkudoktoreos.core import emplan
    from akkudoktoreos.core.coreabc import get_config, get_ems
    from akkudoktoreos.optimization.genetic.geneticparams import GeneticOptimizationParameters

    try:
        config = get_config()
    except RuntimeError:
        config = get_config(init=True)
    config.optimization.genetic.workers = 1
    try:
        ems = get_ems()
    except RuntimeError:
        ems = get_ems(init=True)
    # Wie beim Serverstart (lifespan): fehlende Singletons anlegen (Datenbank, Prognosen,
    # Messwerte, Adapter); sonst bricht der Altpfad von optimization_solution() ab.
    from akkudoktoreos.core.coreabc import singletons_init

    singletons_init()

    # Nur emplan bekommt reproduzierbare UUIDs.
    class _UuidShim:
        uuid4 = staticmethod(seeded_uuid4_factory(ID_SEED))

    emplan.uuid = _UuidShim  # type: ignore[assignment]

    raw: dict = {
        "ems": {"pv_forecast_wh": pv, "electricity_price_per_wh": price,
                "feed_in_tariff_per_wh": feed, "price_per_wh_battery": 0.0, "total_load": load},
        "pv_battery": None, "inverter": None, "ev": None, "home_appliances": None,
        "temperature_forecast": None, "start_solution": None, "forecast_interval_seconds": interval,
    }
    if scn["battery"]:
        raw["pv_battery"] = dict(BATTERY, initial_soc_percentage=scn["soc"], **scn.get("battery_extra", {}))
        raw["inverter"] = dict(INVERTER, **scn.get("inverter_extra", {}))
    if scn.get("ev"):
        raw["ev"] = dict(EV, **scn["ev"])
    if scn.get("appliances"):
        raw["home_appliances"] = scn["appliances"]

    from akkudoktoreos.core.emsettings import EnergyManagementMode
    from akkudoktoreos.optimization.optimization import OptimizationAlgorithm

    if scn["server_tz"] != scn["tz"]:
        import pendulum

        pendulum.set_local_timezone(pendulum.timezone(scn["server_tz"]))

    trav = time_machine.travel(now, tick=False)
    trav.start()
    try:
        params = GeneticOptimizationParameters(**raw)
        solution = asyncio.run(ems.run(mode=EnergyManagementMode.OPTIMIZATION,
                                       algorithm=OptimizationAlgorithm.GENETIC,
                                       genetic_parameters=params))
        if solution is None:
            raise SystemExit(f"{name}: EMS lieferte keine Lösung (siehe Log)")
        start_datetime = ems.start_datetime

        from fastapi.testclient import TestClient

        from akkudoktoreos.core.ems import EnergyManagement
        from akkudoktoreos.server import eos as server
        from akkudoktoreos.utils.datetimeutil import to_datetime

        current = {"solution": solution}

        async def _fake_run(self, *args, **kwargs):  # noqa: ANN001
            return current["solution"]

        EnergyManagement.run = _fake_run  # type: ignore[method-assign]
        client = TestClient(server.app)

        def emit(out_name: str, sol, id_seed: int, note: str) -> None:
            """Die drei Endpunkte für ``sol`` abfragen und als Fixture ablegen."""
            current["solution"] = sol
            r_opt = client.post("/v1/optimize", json={})
            r_sol = client.get("/v1/energy-management/optimization/solution")
            r_plan = client.get("/v1/energy-management/plan")
            for r in (r_opt, r_sol, r_plan):
                if r.status_code != 200:
                    raise SystemExit(f"{out_name}: HTTP {r.status_code} {r.text[:400]}")
            out = OUT_ROOT / out_name
            out.mkdir(parents=True, exist_ok=True)
            # model_dump(mode="json") wie der Server-Zustand; NaN wird hier zu null
            # (dieselbe Regel wie in der Antwort, siehe Kommentar in solution/mod.rs).
            dumped = sol.model_dump(mode="json")
            (out / "genetic_solution.json").write_text(json.dumps(dumped, allow_nan=True)
                                                       .replace("NaN", "null"))
            (out / "optimize_response.json").write_text(r_opt.text)
            (out / "optimization_solution.json").write_text(r_sol.text)
            (out / "plan.json").write_text(r_plan.text)
            context = {
                "scenario": out_name,
                "note": note,
                "timezone": scn["tz"],
                "server_timezone": scn["server_tz"],
                "now": now.isoformat(),
                "generated_at": to_datetime(as_string=True),
                "ems_start_datetime": start_datetime.to_iso8601_string(),
                "instruction_id_seed": id_seed,
                "interval_seconds": interval,
            }
            (out / "context.json").write_text(json.dumps(context, indent=1))
            print(json.dumps({"scenario": out_name,
                              "bytes": sum(p.stat().st_size for p in out.iterdir())}))

        emit(name, solution, ID_SEED, "EMS-Lauf wie im Server")

        # Varianten: dieselbe Lösung gezielt verändert, Ausgaben neu gebaut wie im EMS.
        for index, (vname, mutate, note) in enumerate(VARIANTS.get(name, []), start=1):
            variant = solution.model_copy(deep=True)
            mutate(variant)
            seed = ID_SEED + index
            emplan.uuid = type("_UuidShim", (), {"uuid4": staticmethod(seeded_uuid4_factory(seed))})
            opt_sol = asyncio.run(variant.optimization_solution())
            plan = variant.energy_management_plan()
            EnergyManagement._genetic_solution = variant
            EnergyManagement._optimization_solution = opt_sol
            EnergyManagement._plan = plan
            emit(f"{name}_{vname}", variant, seed, note)
    finally:
        trav.stop()


# --------------------------------------------------------------------------- Varianten


def _set(obj, **fields) -> None:
    for key, value in fields.items():
        setattr(obj, key, value)


def v_ac_clamp(sol) -> None:
    """AC-Laden mit Teilfaktoren, SoC nahe voll (Kopfraum-Skalierung), FORCED_CHARGE,
    Entladen bei Min-SoC gesperrt."""
    n = len(sol.ac_charge)
    ac = [0.0] * n
    dc = list(sol.dc_charge)
    dis = list(sol.discharge_allowed)
    soc = list(sol.result.battery_soc_per_hour)
    pattern = [0.3, 1.0, 0.5, 0.7, 0.1, 1.0]
    for i, f in enumerate(pattern):
        ac[i] = f
        dis[i] = 0
    dc[0] = 0.0
    dc[1] = 0.0
    dc[2] = 1.0  # FORCED_CHARGE
    soc[0] = 99.2   # Kopfraum kleiner als ein Slot -> skaliert
    soc[1] = 100.0  # voll -> AC 0, DC 0
    soc[3] = 97.123456789
    for i in range(6, min(10, n)):
        dis[i] = 1
        dc[i] = 0.0
        soc[i] = 5.0  # = min_soc -> Entladen gesperrt -> IDLE
    sol.ac_charge = ac
    sol.dc_charge = dc
    sol.discharge_allowed = dis
    sol.result.battery_soc_per_hour = soc


def v_export(sol) -> None:
    """Gestufter Akku-Export, Export-Reihen kürzer als ac_charge, Export bei Min-SoC gesperrt."""
    n = len(sol.ac_charge)
    allowed = [0] * (n - 4)
    factor = [0.0] * (n - 4)
    dc = list(sol.dc_charge)
    soc = list(sol.result.battery_soc_per_hour)
    for i, f in enumerate([0.25, 0.5, 0.75, 1.0, 0.3333333333333333]):
        allowed[i] = 1
        factor[i] = f
    dc[1] = 1.0  # DC-Erlaubnis während Export
    soc[4] = 5.0  # Min-SoC: Export gesperrt
    sol.battery_grid_export_allowed = allowed
    sol.battery_grid_export_factor = factor
    sol.dc_charge = dc
    sol.result.battery_soc_per_hour = soc


def v_export_nofactor(sol) -> None:
    """Alte Lösung ohne Faktor-Reihe: Export mit voller Leistung, wo erlaubt."""
    n = len(sol.ac_charge)
    allowed = [0] * n
    allowed[2] = 1
    allowed[3] = 1
    sol.battery_grid_export_allowed = allowed
    sol.battery_grid_export_factor = []


def v_ev_full(sol) -> None:
    """E-Auto voll genug: ev_charge_hours_float None, ev_obj vorhanden."""
    sol.ev_charge_hours_float = None


def v_legacy(sol) -> None:
    """Alte Nutzlast: Steuerreihen ab Mitternacht, kein start_solution_datetime, Prognosen aus
    dem (leeren) Prognosespeicher."""
    from akkudoktoreos.core.coreabc import get_ems

    start = get_ems().start_datetime
    slot = int((start - start.start_of("day")).total_seconds() // sol.interval_seconds)
    pad = [0.0] * slot
    sol.controls_start_at_now = False
    sol.start_solution_datetime = None
    sol.ac_charge = pad + list(sol.ac_charge)
    sol.dc_charge = pad + list(sol.dc_charge)
    sol.discharge_allowed = [0] * slot + list(sol.discharge_allowed)
    if sol.ev_charge_hours_float is not None:
        sol.ev_charge_hours_float = pad + list(sol.ev_charge_hours_float)


def v_nan(sol) -> None:
    """NaN/None in Ergebnisreihen (Doku: erster Wert kann null sein); Gerätebelegung kürzer als
    die Energiereihe (Rückfall auf energy > 0)."""
    r = sol.result
    load = list(r.load_wh_per_hour)
    load[0] = float("nan")
    feed = list(r.grid_feed_in_wh_per_hour)
    feed[0] = float("nan")
    cons = list(r.grid_consumption_wh_per_hour)
    cons[0] = float("nan")
    ha = list(r.home_appliance_wh_per_hour)
    ha[1] = None
    r.load_wh_per_hour = load
    r.grid_feed_in_wh_per_hour = feed
    r.grid_consumption_wh_per_hour = cons
    r.home_appliance_wh_per_hour = ha
    running = dict(r.home_appliance_running)
    for key in running:
        running[key] = running[key][:5]
    r.home_appliance_running = running


def v_warm(sol) -> None:
    """Warmstart wie DVhub ihn schickt: start_solution + start_solution_datetime als UTC-Text."""
    sol.parameters.start_solution = list(sol.start_solution)
    sol.parameters.start_solution_datetime = "2026-11-10T06:45:00Z"


def v_shaved(sol) -> None:
    """D-Klemm-Ausnahme: gehaltener Slot mit Spitzenkappung behält AC/DC trotz vollem Akku;
    ohne Kappung, oder mit Kappung aber Entladen frei, wird wie ohne Grenze geklemmt."""
    n = len(sol.ac_charge)
    ac = [0.0] * n
    dc = list(sol.dc_charge)
    dis = list(sol.discharge_allowed)
    soc = list(sol.result.battery_soc_per_hour)
    shaved = [0.0] * len(soc)
    # Slot 0: gehalten, gekappt, voll -> AC 0,6 bleibt; Slot 1: gehalten, gekappt, voll -> DC bleibt;
    # Slot 2: gekappt, Entladen frei -> geklemmt; Slot 3: gehalten, nicht gekappt -> geklemmt;
    # Slot 4: gehalten, Kappung genau an der Toleranz (1e-6 Wh) -> zählt nicht.
    for i, (a, d, x, full, sh) in enumerate([(0.6, 0.0, 0, 100.0, 812.5), (0.0, 1.0, 0, 100.0, 40.0),
                                             (0.4, 0.0, 1, 100.0, 300.0), (0.5, 1.0, 0, 100.0, 0.0),
                                             (0.3, 1.0, 0, 100.0, 1e-6)]):
        ac[i], dc[i], dis[i], soc[i], shaved[i] = a, d, x, full, sh
    soc[5] = 98.5  # Kopfraum kleiner als ein Slot, gehalten und gekappt -> unskaliert
    ac[5], dis[5], shaved[5] = 1.0, 0, 120.0
    sol.ac_charge = ac
    sol.dc_charge = dc
    sol.discharge_allowed = dis
    sol.result.battery_soc_per_hour = soc
    sol.result.peak_shaving_wh_per_hour = shaved


def v_empty(sol) -> None:
    """Keine Geräte mit Anweisungen: Plan ohne Anweisungen (valid_from = Start)."""
    sol.ev_obj = None


VARIANTS = {
    "bat900": [("ac", v_ac_clamp, "AC-Laden/Klemmung"), ("legacy", v_legacy, "alte Nutzlast ab Mitternacht")],
    "dm900": [("export", v_export, "gestufter Export"), ("nofactor", v_export_nofactor, "Export ohne Faktoren")],
    "batev900": [("evfull", v_ev_full, "E-Auto voll"), ("legacy", v_legacy, "alte Nutzlast mit E-Auto")],
    "appl900": [("nan", v_nan, "NaN/None in Reihen"), ("warm", v_warm, "Warmstart-Parameter in UTC")],
    "nobat900": [("empty", v_empty, "Plan ohne Anweisungen")],
    "gridlimit900": [("shaved", v_shaved, "D: Klemm-Ausnahme bei Spitzenkappung")],
}


def main() -> None:
    ap = argparse.ArgumentParser(allow_abbrev=False)
    ap.add_argument("--only", default=None)
    ap.add_argument("--worker", default=None, help=argparse.SUPPRESS)
    args = ap.parse_args()
    if args.worker:
        run_scenario(args.worker)
        return
    names = [args.only] if args.only else list(SCENARIOS)
    failed = []
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    for name in names:
        with open(LOG_DIR / f"{name}.log", "w") as log:
            rc = subprocess.run([sys.executable, __file__, "--worker", name], stderr=log).returncode
        if rc != 0:
            failed.append(name)
    if failed:
        raise SystemExit(f"fehlgeschlagen: {failed}")


if __name__ == "__main__":
    main()
