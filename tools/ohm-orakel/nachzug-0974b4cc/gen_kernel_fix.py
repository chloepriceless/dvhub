#!/usr/bin/env python3
"""Aufnahmen aus Python (OHMRAKEL42 fab6332f) fuer den Rust-Port: Haushaltsgeraete mit Frist, Waermequellen, Kombinationen.

Aufruf im Container (siehe run_voll.sh):  gen_voll.py OUT_DIR [--list] [Fall ...]   (ohne Fallnamen: alle)
Pro Fall eine Datei OUT_DIR/<fall>.json mit
  input     Eingabe: Konfiguration (devices usw.), SoC, Start, Zeitzone, Takt, Horizont, Prognosereihen, Messreihen (Waermequelle)
  task      Kernaufgabe: PlanningTask nach request.resolve() (problem, objective, search, space, grid, appliance_inputs, thermal, warnings)
  solution  Loesung: kalt + warm (Verschiebung 4), Plan, Zielwert, Simulation, Suchstatistik, Controls, Warnungen
Gleitkommazahlen sind JSON-Strings (Python repr; NaN/Infinity), Ganzzahlen JSON-Zahlen, mehrdimensionale Arrays {"shape","data"}.
Zeitstempel: ISO-Strings mit Offset. Kein Zeitbudget, Suchthreads auf 1 (Reihenfolge der Starts reproduzierbar).
Fehlerfaelle (Request/Planung wirft ValueError): {"error": {"stage","type","message"}} statt task/solution.
"""
import asyncio
import dataclasses
import enum
import json
import math
import os
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
HOME = tempfile.mkdtemp(prefix="ohmvoll-")
for sub in ("home", "config", "data"):
    os.makedirs(f"{HOME}/{sub}")
open(f"{HOME}/config/EOS.config.json", "w").write("{}")
for k in list(os.environ):
    if k.startswith("EOS_"):
        del os.environ[k]
os.environ.update(HOME=f"{HOME}/home", EOS_DIR=HOME, EOS_CONFIG_DIR=f"{HOME}/config", EOS_DATA_DIR=f"{HOME}/data",
                  EOS_LOGGING__CONSOLE_LEVEL="ERROR", OMP_NUM_THREADS="1", OPENBLAS_NUM_THREADS="1")
sys.path.insert(0, "/work/tests")
sys.path.insert(0, str(Path(__file__).resolve().parent))


import numpy as np  # noqa: E402
sys.path.insert(0, "/work/tests")
from dataclasses import replace  # noqa: E402
from akkudoktoreos.core.coreabc import get_config, get_ems  # noqa: E402
get_config(init=True); get_ems(init=True)
import dataclasses, enum, json  # noqa: E402,F401
from loguru import logger  # noqa: E402
logger.remove()
from test_kernelinvariants import battery, make_problem  # noqa: E402
from akkudoktoreos.devices.models.inverter import InverterParams  # noqa: E402
from akkudoktoreos.devices.models.storage import StorageParams  # noqa: E402
from akkudoktoreos.optimization.kernel import GridConnection, Plan, PlanningProblem, simulate  # noqa: E402
from akkudoktoreos.optimization.objective import Objective, ObjectiveSettings, VehicleTarget  # noqa: E402
from akkudoktoreos.optimization.search import DeviceSearch, SearchSettings  # noqa: E402
from akkudoktoreos.optimization.search.actions import drop_cut_charge  # noqa: E402

# ------------------------------------------------------------------------------------------------ Kodierung
SKIP = {"trace", "_arrays"}


def num(x) -> str:
    x = float(x)
    if x != x:
        return "NaN"
    if x in (float("inf"), float("-inf")):
        return "Infinity" if x > 0 else "-Infinity"
    return repr(x)


def enc(x):
    if x is None or isinstance(x, (str, bool)):
        return x
    if isinstance(x, np.bool_):
        return bool(x)
    if isinstance(x, enum.Enum):
        return str(x.value)
    if isinstance(x, (int, np.integer)):
        return int(x)
    if isinstance(x, (float, np.floating)):
        return num(x)
    if isinstance(x, np.ndarray):
        flat = [enc(v) for v in x.ravel(order="C").tolist()]
        return flat if x.ndim == 1 else {"shape": list(x.shape), "data": flat}
    if hasattr(x, "isoformat") and hasattr(x, "timestamp"):  # datetime / pendulum
        return x.isoformat()
    if hasattr(x, "model_dump"):
        return enc(x.model_dump(mode="python"))
    if dataclasses.is_dataclass(x) and not isinstance(x, type):
        return {f.name: enc(getattr(x, f.name)) for f in dataclasses.fields(x) if f.name not in SKIP}
    if isinstance(x, dict):
        return {str(k): enc(v) for k, v in x.items()}
    if isinstance(x, (set, frozenset)):
        return sorted(enc(v) for v in x)
    if isinstance(x, (tuple, list)):
        return [enc(v) for v in x]
    if hasattr(x, "__dict__"):  # einfache Objekte (ApplianceTimes, OpenOrders)
        return {k: enc(v) for k, v in vars(x).items() if not k.startswith("_") and k not in SKIP}
    raise TypeError(type(x))



LIMIT_W = 8000.0


def unit(shaves=True, **update):
    base = {"max_charge_power_w": 10000.0, "max_discharge_power_w": 30000.0, "peak_shaving": shaves}
    return battery(100000.0, 60.0, **{**base, **update})


def site(load_w, batteries, limit_w=LIMIT_W, vehicles=(), **inverter):
    base = {"max_power_w": 30000.0, "dc_to_ac_efficiency": 0.96, "ac_to_dc_efficiency": 0.95}
    problem = make_problem(batteries, vehicles, inverters=tuple(InverterParams(**{**base, **inverter, "battery_index": i}) for i in range(len(batteries))),
                           grid=GridConnection(limit_w, None), direct_marketing=False)
    slots = len(load_w)
    return replace(problem, pv_wh=np.zeros(slots), load_wh=np.array(load_w) * problem.slot_duration_h, import_price_per_wh=np.full(slots, 3e-4), feed_in_tariff_per_wh=np.zeros(slots))


def held(problem, charge=0.0):
    plan = Plan.idle(problem)
    plan.battery_discharge_limit[:] = 0.0
    plan.battery_pv_charge[:] = 1.0
    plan.battery_grid_charge[:] = charge
    return plan


out = {"schema": 1, "source": "eos-fork upstream main 0974b4cc (tests/test_peakshaving.py 379d67f3)", "faelle": {}}
# A: Kappung des Netzladens ohne Nennleistung rechnet mit dem letzten Kurvenpunkt (test_peakshaving.py:186)
for total in (False, True):
    p = site([1000.0, 5000.0], (unit(),), max_power_w=0.0, ac_to_dc_efficiency=1.0, ac_to_dc_efficiency_curve=((0.1, 0.8), (1.0, 0.8)), ac_charge_limits_total_charge=total)
    plan = held(p, 1.0)
    r = simulate(p, plan)
    out["faelle"][f"a-kappung-ohne-nennleistung-gesamt-{str(total).lower()}"] = {"problem": enc(p), "plan": enc(plan), "sim": enc(r)}
# B: gekappte Stufe, die die gespeicherte Energie veraendert, bleibt (test_peakshaving.py:433)
storage = StorageParams(capacity_wh=1000.0, initial_soc_pct=55.0, charging_efficiency=0.9, discharging_efficiency=1.0, max_charge_power_w=1000.0, max_discharge_power_w=1000.0,
                        peak_shaving=True, charging_efficiency_curve=((0.5, 0.8), (1.0, 0.9)))
inverter = InverterParams(max_power_w=5000.0, battery_index=0, ac_to_dc_efficiency=1.0, dc_to_ac_efficiency=1.0, ac_charge_limits_total_charge=True)
p = PlanningProblem(slot_duration_h=1.0, pv_wh=np.array([1000.0, 0.0]), load_wh=np.zeros(2), import_price_per_wh=np.full(2, 3e-4), feed_in_tariff_per_wh=np.zeros(2),
                    batteries=(storage,), vehicles=(), inverters=(inverter,), grid=GridConnection(0.0, None))
plan = held(p)
plan.battery_grid_charge[0, 0] = 0.5
before = simulate(p, plan)
dropped = drop_cut_charge(p, plan)
after = simulate(p, dropped)
out["faelle"]["b-gekappte-stufe-bleibt"] = {"problem": enc(p), "plan": enc(plan), "sim": enc(before), "drop_cut_charge_plan": enc(dropped), "drop_cut_charge_sim": enc(after)}
# E: Fahrzeugziel kann den Strafpreis der Bezugsgrenze uebertreffen (test_peakshaving.py:490)
for price, tag in ((10.0, "standard"), (100.0, "teuer")):
    slots, rates = 16, tuple(round(0.1 * i, 1) for i in range(11))
    st = StorageParams(capacity_wh=77000.0, initial_soc_pct=5.0, min_soc_pct=5.0, max_charge_power_w=27000.0, max_discharge_power_w=27000.0, charge_rates=rates)
    car = StorageParams(capacity_wh=60000.0, initial_soc_pct=30.0, charging_efficiency=0.95, max_charge_power_w=11000.0, max_discharge_power_w=0.0, charge_rates=rates, is_vehicle=True)
    p = PlanningProblem(slot_duration_h=0.25, pv_wh=np.zeros(slots), load_wh=np.full(slots, 22000.0 * 0.25), import_price_per_wh=np.full(slots, 3e-4),
                        feed_in_tariff_per_wh=np.full(slots, 8e-5), batteries=(st,), vehicles=(car,), inverters=(InverterParams(max_power_w=24000.0, battery_index=0),),
                        grid=GridConnection(28000.0, None))
    obj = Objective(p, ObjectiveSettings(import_limit_eur_per_kwh=price, vehicle_targets=(VehicleTarget(80.0, 12),)))
    ss = SearchSettings(discharge_levels=(1.0,))
    found = DeviceSearch(p, obj, None, ss).solve()
    r = simulate(p, found.plan)
    out["faelle"][f"e-fahrzeugziel-gegen-grenze-{tag}"] = {"problem": enc(p), "objective_settings": enc(obj.settings) if hasattr(obj, "settings") else None, "search_settings": enc(ss),
        "plan": enc(found.plan), "objective": enc(found.objective), "sim": enc(r), "total_import_excess_wh": enc(r.total_import_excess_wh), "ueber_grenze": bool(r.total_import_excess_wh > 1.0)}
out_dir = Path(sys.argv[1]); out_dir.mkdir(parents=True, exist_ok=True)
(out_dir / "kernel-fix.json").write_text(json.dumps(out, separators=(",", ":"), allow_nan=False) + "\n")
print("kernel-fix", len(out["faelle"]), "ok")
