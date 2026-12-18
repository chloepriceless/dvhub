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
sys.path.insert(0, os.environ.get("ORAKEL_WORK", "/work") + "/tests")
sys.path.insert(0, str(Path(__file__).resolve().parent))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from akkudoktoreos.core.coreabc import get_config, get_ems, get_measurement, get_prediction  # noqa: E402

CFG = get_config(init=True)
EMS = get_ems(init=True)
try:
    get_measurement(init=True)
except Exception:
    pass
get_prediction(init=True)
from loguru import logger  # noqa: E402

logger.remove()

import test_searchscenarios as sc  # noqa: E402
from test_requestfixtures import BATTERY, FakeMeasurement, INVERTER, VEHICLE  # noqa: E402
from akkudoktoreos.measurement.quality import MeasurementSample  # noqa: E402
from akkudoktoreos.optimization.planner import run_planning, WarmStart  # noqa: E402
from akkudoktoreos.optimization.request import PlanningRequest, RuntimeForecasts  # noqa: E402
from akkudoktoreos.optimization.request.devices import DeviceResolver  # noqa: E402
from akkudoktoreos.optimization.request.thermal import ThermalResolver  # noqa: E402
from akkudoktoreos.optimization.kernel.problem import Plan  # noqa: E402
from akkudoktoreos.optimization.kernel.simulate import simulate  # noqa: E402
from akkudoktoreos.optimization.search.search import DeviceSearch  # noqa: E402
from akkudoktoreos.optimization.search.checks import check_plan  # noqa: E402
from akkudoktoreos.optimization.search.warmstart import shift_plan  # noqa: E402
from akkudoktoreos.optimization.objective import Objective  # noqa: E402
from akkudoktoreos.prediction.presence import PresenceEstimate  # noqa: E402
from akkudoktoreos.utils.datetimeutil import to_datetime  # noqa: E402
import akkudoktoreos.optimization.search.search as search_mod  # noqa: E402
from concurrent.futures import ThreadPoolExecutor  # noqa: E402


class Capped(ThreadPoolExecutor):
    def __init__(self, max_workers=None, *a, **k):
        super().__init__(1, *a, **k)


search_mod.ThreadPoolExecutor = Capped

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


# ------------------------------------------------------------------------------------------------ Prognosereihen
def bump(h, mu, sigma):
    return math.exp(-(((h - mu) / sigma) ** 2))


def make_series(start: str, tz: str, interval: int, hours: int, f: dict) -> dict:
    """Prognosen ab lokaler Mitternacht des Starttags (absolute Zeit; bei Zeitumstellung ist der Tag 23/25 h lang)."""
    origin = to_datetime(start, in_timezone=tz).start_of("day")
    n = hours * 3600 // interval
    pv, load, price, tariff = [], [], [], []
    kwp = f.get("pv_kwp", 6.0)
    base = f.get("load_w", 450.0)
    pk = f.get("price", "day")
    tk = f.get("tariff", "fix8")
    for i in range(n):
        t = origin.add(seconds=i * interval)
        loc = to_datetime(t, in_timezone=tz)
        h = loc.hour + loc.minute / 60
        d = i * interval // 86400
        sun = max(0.0, math.sin(math.pi * (h - 6.0) / 14.0)) ** 1.5 if 6 <= h <= 20 else 0.0
        cloud = [1.0, 0.55, 0.85, 0.3][d % 4] * f.get("sun", 1.0)
        pv.append(round(kwp * 1000 * sun * 0.7 * cloud * interval / 3600, 3))
        if "pv_neg_ab_h" in f and i * interval >= f["pv_neg_ab_h"] * 3600:
            pv[-1] = -5.0  # Nachzug d461b80d: negative PV (Eigenverbrauch des Wechselrichters) beendet den Tail
        lw = base + 300 * bump(h, 19, 2) + 150 * bump(h, 7, 1.5) + f.get("load_extra_w", 0.0) * bump(h, 12, 3)
        load.append(round(lw * interval / 3600, 3))
        dayf = 1 + 0.15 * (d % 3)
        if pk == "flat":
            p = 0.0003
        elif pk == "day":
            p = (0.00022 + 0.00012 * bump(h, 19, 2.5) + 0.00004 * bump(h, 8, 1.5) - 0.00005 * bump(h, 13, 3)) * dayf
        elif pk == "neg":
            p = 0.00022 + 0.00012 * bump(h, 19, 2.5) - 0.00032 * bump(h, 13, 2.2)
            if d % 2 == 1:
                p = 0.00015 + 0.0001 * bump(h, 18, 2)
        elif pk == "negdeep":
            p = 0.0002 - 0.0005 * bump(h, 13, 2.5) + 0.0003 * bump(h, 19, 2)
        elif pk == "spike":
            p = 0.00008 + 0.0009 * bump(h, 18.5, 1.2) + 0.0003 * bump(h, 7.5, 1)
        elif pk == "cheapnight":
            p = 0.00035 - 0.0003 * bump(h, 2.5, 2.5) + 0.0002 * bump(h, 19, 2)
        elif pk == "zero":
            p = 0.0
        else:
            raise ValueError(pk)
        price.append(round(p, 9))
        if tk == "fix8":
            tariff.append(0.00008)
        elif tk == "spot":
            tariff.append(round(p * 0.8 - 0.00002, 9))
        elif tk == "zero":
            tariff.append(0.0)
        else:
            raise ValueError(tk)
    return {"pv_forecast_wh": pv, "total_load": load, "electricity_price_per_wh": price, "feed_in_tariff_per_wh": tariff}


# ------------------------------------------------------------------------------------------------ Waermequellen-Welt
class FakeThermalMeasurement:
    def __init__(self, series):
        self.series = series

    async def get_samples(self, key, start, end, **_):
        if key not in self.series:
            raise ValueError(f"No measurement channel definition for {key!r}.")
        return [MeasurementSample(date_time=s, key=key, value=v) for s, v in self.series[key] if start <= s < end]


class FakePresence:
    away = (12, 17)

    async def forecast_zone(self, zone, *, now, starts, **kwargs):
        out = []
        for start in starts:
            loc = to_datetime(start, in_timezone=now.timezone_name)
            a = self.away is not None and self.away[0] <= loc.hour < self.away[1]
            out.append(PresenceEstimate(date_time=start, probability=0.02 if a else 0.95, require_comfort=not a, source="history"))
        return out


class FakePrediction:
    def __init__(self, tz, start, outdoor, humidity=None):
        self.tz, self.origin, self.outdoor, self.humidity = tz, to_datetime(start, in_timezone=tz).start_of("day"), outdoor, humidity

    async def update_data(self):
        pass

    async def key_to_raw_series(self, key, dropna=False):
        if key == "weather_relative_humidity":
            if self.humidity is None:
                raise KeyError(key)
        elif key != "weather_temp_air":
            raise KeyError(key)
        idx, vals = [], []
        for h in range(96):
            t = self.origin.add(hours=h)
            loc = to_datetime(t, in_timezone=self.tz)
            o = self.humidity if key == "weather_relative_humidity" else self.outdoor
            v = o["mean"] + o.get("amp", 3.0) * math.sin(2 * math.pi * (loc.hour - 9) / 24) + o.get("drift", 0.0) * (h // 24)
            vals.append(min(100.0, max(0.0, v)) if key == "weather_relative_humidity" else v)
            idx.append(t)
        return pd.Series(vals, index=pd.DatetimeIndex(idx))

    def provider_by_id(self, provider_id):
        return FakePresence()


class EmptyMeasurement:
    async def key_to_lists(self, **_):
        raise KeyError("no measurement")


def histories(now, w):
    minutes = 14 * 60

    def rows(f):
        return [(now.subtract(minutes=minutes - i), f(i)) for i in range(minutes + 1)]

    run_min = w.get("running_min", 0)
    return {
        "living-temp": rows(lambda i: w.get("room_c", 20.8)),
        "outdoor-temp": rows(lambda i: w.get("outdoor_now_c", 4.0)),
        "hp-power": rows(lambda i: 1200.0 if i > minutes - run_min else 5.0),
        "hp-heat": rows(lambda i: 3200.0 if i > minutes - run_min else 0.0),
        "air-temp": rows(lambda i: w.get("air_c", 21.0)),
    }


def profile(cop, qmax, qmin=1200.0, kind="air_to_air", ohne_min=False):
    """Waermepumpenprofil: COP-Punkte (Aussentemp, COP), max. Waermeleistung (Aussentemp, W), Mindestleistung (ohne_min: keine)."""
    doc = {
        "profile_id": "voll", "heat_pump_type": kind,
        "cop_points": [{"outdoor_temperature_c": t, "delivery_temperature_c": 20.0, "cop": c} for t, c in cop],
        "thermal_max_points": [{"outdoor_temperature_c": t, "delivery_temperature_c": 20.0, "thermal_power_w": q} for t, q in qmax],
        "thermal_min_points": [{"outdoor_temperature_c": t, "delivery_temperature_c": 20.0, "thermal_power_w": qmin} for t in (-20, 20)],
        "provenance": {"source": "scenario", "quality": "user_supplied", "electric_power_basis": "total_system"}}
    if ohne_min:
        del doc["thermal_min_points"]
    return sc.HeatPumpProfile.model_validate(doc)


COP_STD = [(-20, 2.0), (-7, 2.6), (2, 3.3), (7, 4.0), (20, 5.0)]
COP_POOR = [(-20, 1.4), (-7, 1.8), (2, 2.3), (7, 2.7), (20, 3.2)]
COP_HIGH = [(-20, 2.8), (-7, 3.5), (2, 4.4), (7, 5.2), (20, 6.4)]
COP_FLAT = [(-20, 3.0), (20, 3.0)]
COP_STEEP = [(-20, 1.6), (-5, 2.0), (0, 3.0), (5, 4.6), (20, 6.0)]
QMAX_STD = [(-20, 4000.0), (-7, 5000.0), (2, 5800.0), (7, 6300.0), (20, 7000.0)]
QMAX_SMALL = [(-20, 2000.0), (-7, 2500.0), (2, 2900.0), (7, 3150.0), (20, 3500.0)]
QMAX_BIG = [(-20, 8000.0), (-7, 10000.0), (2, 11600.0), (7, 12600.0), (20, 14000.0)]


def heat_devices(w):
    """Konfiguration der Waermequelle (heat_sources + thermal + presence) aus den Weltparametern w."""
    building = sc.HEAT_BUILDING.model_copy(update=w.get("building", {}))
    prof = profile(w.get("cop", COP_STD), w.get("qmax", QMAX_STD), w.get("qmin", 1200.0), ohne_min=w.get("ohne_min", False))
    comfort = w.get("comfort", (20.0, 21.0, 23.0))
    unocc = w.get("unocc", (17.0, 17.5, 23.0))
    zone = {"enabled": True, "room_temperature_measurement_key": "living-temp", "outdoor_temperature_measurement_key": "outdoor-temp",
            "model_reference": "calibrated", "model_parameters": building.model_dump(mode="json"),
            "comfort": {"min_temperature_c": comfort[0], "target_temperature_c": comfort[1], "max_temperature_c": comfort[2]},
            "unoccupied_comfort": {"min_temperature_c": unocc[0], "target_temperature_c": unocc[1], "max_temperature_c": unocc[2]},
            "presence_area_id": "living"}
    if "distribution" in w:
        zone["distribution"] = w["distribution"]
        zone["distribution_measurements"] = {"air_temperature_measurement_key": "air-temp"}
    source = {"kind": "heat_pump", "thermal_power_measurement_key": "hp-heat", "enabled": True,
              "max_electric_power_w": w.get("max_electric_w", 3000), "min_electric_power_w": 400, "zone_ids": ["living"],
              "electric_power_measurement_key": "hp-power",
              "heat_pump": {"custom_profile": prof.model_dump(mode="json"), "delivery_temperature_c": 20.0,
                            "electrical": sc.HEAT_ELECTRICAL.model_copy(update=w.get("electrical", {})).model_dump(mode="json")}}
    if "defrost" in w:
        source["heat_pump"]["defrost"] = w["defrost"]
    source.update(w.get("source", {}))
    extra = {"thermal": {"measurement_max_age_seconds": 300, "zones": {"living": zone}},
             "presence": {"provider": "PresenceHistory", "zones": {"living": {"measurement_key": "away"}}},
             "measurement": {"channels": {"away": {"quantity": "presence", "unit": "1"}}}}
    return source, extra


# ------------------------------------------------------------------------------------------------ Faelle
CASES: dict[str, dict] = {}
TZ = "Europe/Berlin"
START = "2026-09-16T10:00:00+02:00"


def add(name, desc, tags, devices, **kw):
    assert name not in CASES, name
    spec = {"desc": desc, "tags": sorted(tags), "devices": devices, "soc": {}, "start": START, "tz": TZ, "interval": 3600, "horizon": 24,
            "tail": 0, "terminal": "FIXED", "forecast": {}, "effort": "LOW", "cfg": {}, "heat": None, "vehicle_available": {},
            "heat_blocks": {}, "histories": {}}
    spec.update(kw)
    CASES[name] = spec


def bat(**kw):
    return {**BATTERY, **kw}


def inv(**kw):
    return {**INVERTER, **kw}


def ev(**kw):
    return {**VEHICLE, **kw}


def app(**kw):
    return {"consumption_wh": 1500, "duration_h": 2, **kw}


def base_devices(appliances=None, battery=True, vehicle=False, grid=None, bkw=None, ikw=None, vkw=None):
    d = {}
    if battery:
        d["batteries"] = {"bat1": bat(**(bkw or {}))}
        d["inverters"] = {"inv1": inv(**(ikw or {}))}
    else:
        d["inverters"] = {"inv1": {"profile_adjustment": {"nominal_power_w": 8000}}}
    if vehicle:
        d["electric_vehicles"] = {"ev1": ev(**(vkw or {}))}
    if appliances:
        d["home_appliances"] = appliances
    if grid:
        d["grid_connection"] = grid
    return d


def build_cases():
    # ---- A. Haushaltsgeraete mit Frist (Normalzeit) --------------------------------------------------------------
    S = START  # 10:00 MESZ
    dl = lambda t: f"2026-09-16T{t}+02:00"
    dl2 = lambda t: f"2026-09-17T{t}+02:00"
    for pol in ("STRICT", "BEST_EFFORT"):
        for hh, tag in (("14:00", "knapp"), ("20:00", "abend"), ("23:30", "spaet")):
            add(f"frist-{pol.lower()}-{tag}-h", f"Spuelmaschine 1500 Wh/2 h, Frist {hh} heute ({pol}), 1-h-Takt", {"appliance", "frist", pol.lower()},
                base_devices({"dw": app(deadline_datetime=dl(hh), deadline_policy=pol)}), soc={"bat1": 50})
    add("frist-strict-knapp-q", "Frist 14:00 STRICT, 15-min-Takt, Dauer 2 h", {"appliance", "frist", "strict", "q15"},
        base_devices({"dw": app(deadline_datetime=dl("14:00"), deadline_policy="STRICT")}), interval=900, soc={"bat1": 50})
    add("frist-strict-exakt-q", "Frist 12:00 = Start + Dauer genau (frueheste Moeglichkeit), 15-min", {"appliance", "frist", "strict", "q15", "rand"},
        base_devices({"dw": app(deadline_datetime=dl("12:00"), deadline_policy="STRICT")}), interval=900, soc={"bat1": 50})
    add("frist-strict-exakt-h", "Frist 12:00 = Start + Dauer genau, 1-h-Takt", {"appliance", "frist", "strict", "rand"},
        base_devices({"dw": app(deadline_datetime=dl("12:00"), deadline_policy="STRICT")}), soc={"bat1": 50})
    add("frist-strict-zu-knapp", "Frist 11:30 bei Dauer 2 h: STRICT geht nicht (Fehlerfall)", {"appliance", "frist", "strict", "fehler", "rand"},
        base_devices({"dw": app(deadline_datetime=dl("11:30"), deadline_policy="STRICT")}), soc={"bat1": 50})
    add("frist-best-zu-knapp", "Frist 11:30 bei Dauer 2 h: BEST_EFFORT startet so frueh wie moeglich", {"appliance", "frist", "best_effort", "rand"},
        base_devices({"dw": app(deadline_datetime=dl("11:30"), deadline_policy="BEST_EFFORT")}), soc={"bat1": 50})
    for pol in ("STRICT", "BEST_EFFORT"):
        add(f"frist-vorbei-{pol.lower()}", f"Frist 08:00 liegt vor dem Start 10:00 ({pol})", {"appliance", "frist", pol.lower(), "rand", "frist-vorbei"},
            base_devices({"dw": app(deadline_datetime=dl("08:00"), deadline_policy=pol)}), soc={"bat1": 50})
    add("frist-vorbei-knapp-best", "Frist 09:59:00 eine Minute vor Start, BEST_EFFORT, 15-min", {"appliance", "frist", "best_effort", "rand", "frist-vorbei", "q15"},
        base_devices({"dw": app(deadline_datetime=dl("09:59:00"), deadline_policy="BEST_EFFORT")}), interval=900, soc={"bat1": 50})
    add("frist-jenseits-horizont", "Frist morgen 20:00, Horizont nur 12 h", {"appliance", "frist", "rand", "horizont"},
        base_devices({"dw": app(deadline_datetime=dl2("20:00"), deadline_policy="STRICT")}), horizon=12, soc={"bat1": 50})
    add("frist-am-horizontende", "Frist 22:00 = Horizontende (12 h), STRICT", {"appliance", "frist", "rand", "horizont", "strict"},
        base_devices({"dw": app(deadline_datetime=dl("22:00"), deadline_policy="STRICT")}), horizon=12, soc={"bat1": 50})
    add("frist-nach-start-minuten", "Start 10:20 (Slot 0 angebrochen), Frist 13:00, 1-h-Takt", {"appliance", "frist", "teilslot"},
        base_devices({"dw": app(deadline_datetime=dl("13:00"), deadline_policy="STRICT")}), start="2026-09-16T10:20:00+02:00", soc={"bat1": 50})
    add("frist-nach-start-minuten-q", "Start 10:20 (Slot 0 angebrochen), Frist 13:00, 15-min", {"appliance", "frist", "teilslot", "q15"},
        base_devices({"dw": app(deadline_datetime=dl("13:00"), deadline_policy="STRICT")}), start="2026-09-16T10:20:00+02:00", interval=900, soc={"bat1": 50})
    for dur in (1, 3, 6, 12, 20):
        add(f"geraet-dauer-{dur}h", f"Geraet {dur} h lang, 2400 Wh, Horizont 24 h, keine Frist", {"appliance", "dauer", "rand"},
            base_devices({"dw": {"consumption_wh": 2400, "duration_h": dur}}), soc={"bat1": 50})
    add("geraet-dauer-20h-horizont-12h", "Geraet 20 h lang, Horizont nur 12 h: passt nie (Geraet laenger als Horizont)", {"appliance", "dauer", "rand", "horizont", "fehler"},
        base_devices({"dw": {"consumption_wh": 2400, "duration_h": 20}}), horizon=12, soc={"bat1": 50})
    add("geraet-dauer-13h-horizont-12h-best", "Geraet 13 h, Horizont 12 h, Frist 21:00 BEST_EFFORT", {"appliance", "dauer", "rand", "horizont", "frist", "best_effort"},
        base_devices({"dw": {"consumption_wh": 2400, "duration_h": 13, "deadline_datetime": dl("21:00"), "deadline_policy": "BEST_EFFORT"}}), horizon=12, soc={"bat1": 50})
    add("geraet-dauer-25h-konfig", "Geraet 25 h: Konfiguration lehnt ab (duration_h <= 24)", {"appliance", "dauer", "rand", "fehler", "konfig"},
        base_devices({"dw": {"consumption_wh": 2400, "duration_h": 25}}), soc={"bat1": 50})
    add("geraet-dauer-24h-exakt", "Geraet 24 h lang, Horizont 24 h: passt genau in einen Start", {"appliance", "dauer", "rand", "horizont"},
        base_devices({"dw": {"consumption_wh": 2400, "duration_h": 24}}), soc={"bat1": 50})
    add("geraet-dauer-lang-frist", "Geraet 8 h mit Frist 20:00 STRICT (nur Start 10..12)", {"appliance", "frist", "dauer", "strict"},
        base_devices({"dw": {"consumption_wh": 3200, "duration_h": 8, "deadline_datetime": dl("20:00"), "deadline_policy": "STRICT"}}), soc={"bat1": 50})
    add("geraet-lastprofil-frist", "Lastprofil 4 Werte/30 min, Frist 18:00 STRICT, 15-min", {"appliance", "frist", "profil", "q15"},
        base_devices({"dw": {"load_profile_power_w": [600.0, 2200.0, 2200.0, 900.0], "load_profile_interval_seconds": 1800,
                             "deadline_datetime": dl("18:00"), "deadline_policy": "STRICT"}}), interval=900, soc={"bat1": 50})
    add("geraet-fruehester-start-frist", "earliest_start 14:30, Frist 20:00 STRICT", {"appliance", "frist", "fruehstart"},
        base_devices({"dw": app(earliest_start_datetime=dl("14:30"), deadline_datetime=dl("20:00"), deadline_policy="STRICT")}), soc={"bat1": 50})
    add("geraet-fruehester-start-nach-frist", "earliest_start 19:00 nach Frist 18:00 (BEST_EFFORT)", {"appliance", "frist", "fruehstart", "rand", "best_effort"},
        base_devices({"dw": app(earliest_start_datetime=dl("19:00"), deadline_datetime=dl("18:00"), deadline_policy="BEST_EFFORT")}), soc={"bat1": 50})
    add("geraet-zeitfenster-frist", "Zeitfenster 12:00-18:00 und Frist 16:00 STRICT", {"appliance", "frist", "fenster"},
        base_devices({"dw": app(time_windows={"windows": [{"start_time": "12:00", "duration": "6 hours"}]}, deadline_datetime=dl("16:00"), deadline_policy="STRICT")}),
        soc={"bat1": 50})
    add("geraet-nachtfenster-frist", "Nachtfenster 22:00-06:00 ueber Mitternacht, Frist morgen 05:00 STRICT, Horizont 30 h", {"appliance", "frist", "fenster", "mitternacht"},
        base_devices({"dw": app(cycle_time_windows={"windows": [{"start_time": "22:00", "duration": "8 hours", "value": 0}]},
                                deadline_datetime=dl2("05:00"), deadline_policy="STRICT")}), horizon=30, soc={"bat1": 50})
    add("geraet-zwei-zyklen-frist", "2 Zyklen mit Fenstern 07-12/17-23, Luecke 1 h, Frist morgen 06:00 (BEST_EFFORT), 15-min, Horizont 30 h", {"appliance", "frist", "zyklen", "q15"},
        base_devices({"dw": {"load_profile_power_w": [600.0, 2200.0, 2200.0, 900.0], "load_profile_interval_seconds": 1800, "min_cycle_gap_h": 1,
                             "cycle_time_windows": {"windows": [{"start_time": "07:00", "duration": "5 hours", "value": 0}, {"start_time": "17:00", "duration": "6 hours", "value": 1}]},
                             "deadline_datetime": dl2("06:00"), "deadline_policy": "BEST_EFFORT"}}), interval=900, horizon=30, soc={"bat1": 50})
    add("geraet-drei-zyklen-gap", "3 Zyklen a 1 h, Luecke 2 h, Frist 20:00 STRICT (nicht alle passen: Planung kuerzt)", {"appliance", "frist", "zyklen", "rand"},
        base_devices({"dw": {"consumption_wh": 900, "duration_h": 1, "num_cycles": 3, "min_cycle_gap_h": 2, "deadline_datetime": dl("16:00"), "deadline_policy": "STRICT"}}), soc={"bat1": 50})
    add("geraet-taeglich-frist", "DAILY, 2 Zyklen/Tag mit Fenstern, Frist 20:00, Horizont 40 h", {"appliance", "frist", "daily", "zyklen"},
        base_devices({"dw": {"consumption_wh": 1200, "duration_h": 1, "num_cycles": 2, "schedule_mode": "DAILY", "min_cycle_gap_h": 2,
                             "cycle_time_windows": {"windows": [{"start_time": "06:00", "duration": "6 hours", "value": 0}, {"start_time": "16:00", "duration": "6 hours", "value": 1}]},
                             "deadline_datetime": dl("20:00"), "deadline_policy": "BEST_EFFORT"}}), horizon=40, soc={"bat1": 50})
    add("geraet-taeglich-ohne-frist-tail", "DAILY ohne Frist, Tail 24 h, AUTO-Endwert (Geraet im Endwert)", {"appliance", "daily", "tail", "auto"},
        base_devices({"dw": {"consumption_wh": 1000, "duration_h": 2, "schedule_mode": "DAILY"}}), horizon=24, tail=24, terminal="AUTO", soc={"bat1": 50})
    add("geraet-zwei-geraete-frist", "Spuelmaschine (Frist 17:00 STRICT) und Waschmaschine (Frist 20:00 BEST_EFFORT)", {"appliance", "frist", "mehrere"},
        base_devices({"dw": app(deadline_datetime=dl("17:00"), deadline_policy="STRICT"),
                      "wm": {"consumption_wh": 900, "duration_h": 1, "deadline_datetime": dl("20:00"), "deadline_policy": "BEST_EFFORT"}}), soc={"bat1": 50})
    add("geraet-drei-geraete-gleiche-frist", "drei Geraete, alle Frist 15:00 STRICT (Wettbewerb um billige Stunden)", {"appliance", "frist", "mehrere", "strict"},
        base_devices({f"g{i}": {"consumption_wh": 800 + 300 * i, "duration_h": 1 + i, "deadline_datetime": dl("15:00"), "deadline_policy": "STRICT"} for i in range(3)}), soc={"bat1": 50})
    now_started = "2026-09-16T09:30:00+02:00"
    add("geraet-lauf-laeuft", "Lauf seit 09:30 laeuft (Messreihe), 2400 Wh/2 h, 2 Zyklen, Luecke 1 h, Frist 20:00", {"appliance", "frist", "lauf", "zyklen"},
        base_devices({"dw": {"consumption_wh": 2400, "duration_h": 2, "min_cycle_gap_h": 1, "num_cycles": 2, "deadline_datetime": dl("20:00"), "deadline_policy": "BEST_EFFORT",
                             "run_started_measurement_key": "dw-start"}}), histories={"dw-start": [(now_started, 1.0)]}, soc={"bat1": 50})
    add("geraet-zyklus-fertig", "2 Zyklen, einer heute fertig gemeldet, Frist 20:00 STRICT", {"appliance", "frist", "zyklen", "gemeldet"},
        base_devices({"dw": {"consumption_wh": 1200, "duration_h": 1, "num_cycles": 2, "schedule_mode": "DAILY", "cycles_completed_measurement_key": "dw-done",
                             "deadline_datetime": dl("20:00"), "deadline_policy": "BEST_EFFORT"}}), histories={"dw-done": [("2026-09-16T08:00:00+02:00", 0), ("2026-09-16T09:00:00+02:00", 1)]},
        soc={"bat1": 50}, horizon=30)

    # ---- B. Zeitumstellung -----------------------------------------------------------------------------------------
    for tag, (start, day, nxt) in {"herbst": ("2026-10-24T20:00:00+02:00", "2026-10-24", "2026-10-25"),
                                    "herbst-start": ("2026-10-25T00:00:00+02:00", "2026-10-25", "2026-10-26"),
                                    "fruehjahr": ("2027-03-27T20:00:00+01:00", "2027-03-27", "2027-03-28"),
                                    "fruehjahr-start": ("2027-03-28T00:00:00+01:00", "2027-03-28", "2027-03-29")}.items():
        mp = "+02:00" if tag.startswith("herbst") else "+02:00"
        add(f"dst-{tag}-ohne-frist", f"Zeitumstellung ({tag}): Geraet 2 h ohne Frist, Horizont 30 h, 1-h", {"appliance", "dst", tag.split("-")[0]},
            base_devices({"dw": app()}), start=start, horizon=30, soc={"bat1": 50})
        add(f"dst-{tag}-ohne-frist-q", f"Zeitumstellung ({tag}): Geraet 2 h ohne Frist, 15-min", {"appliance", "dst", tag.split("-")[0], "q15"},
            base_devices({"dw": app()}), start=start, horizon=30, interval=900, soc={"bat1": 50})
    # Herbst: die Stunde 02:00-03:00 gibt es zweimal (+02:00 und +01:00)
    for tag, off in (("meszzeit", "+02:00"), ("normalzeit", "+01:00")):
        add(f"dst-herbst-frist-0230-{tag}", f"Herbst: Frist 25.10. 02:30{off} (in der doppelten Stunde), STRICT, 15-min, Start 24.10. 20:00", {"appliance", "frist", "dst", "herbst", "doppelte-stunde", "q15"},
            base_devices({"dw": app(deadline_datetime=f"2026-10-25T02:30:00{off}", deadline_policy="STRICT")}), start="2026-10-24T20:00:00+02:00", horizon=30, interval=900, soc={"bat1": 50})
        add(f"dst-herbst-frist-0230-{tag}-h", f"Herbst: Frist 25.10. 02:30{off}, STRICT, 1-h-Takt", {"appliance", "frist", "dst", "herbst", "doppelte-stunde"},
            base_devices({"dw": app(deadline_datetime=f"2026-10-25T02:30:00{off}", deadline_policy="STRICT")}), start="2026-10-24T20:00:00+02:00", horizon=30, soc={"bat1": 50})
    add("dst-herbst-frist-nach-doppelt", "Herbst: Frist 25.10. 06:00+01:00 STRICT, Geraet 3 h (25-h-Tag), 1-h", {"appliance", "frist", "dst", "herbst"},
        base_devices({"dw": {"consumption_wh": 2100, "duration_h": 3, "deadline_datetime": "2026-10-25T06:00:00+01:00", "deadline_policy": "STRICT"}}),
        start="2026-10-24T20:00:00+02:00", horizon=30, soc={"bat1": 50})
    add("dst-herbst-fenster-0230", "Herbst: Fenster 02:30 + 3 h (ueber die doppelte Stunde), 15-min, Horizont 30 h", {"appliance", "fenster", "dst", "herbst", "doppelte-stunde", "q15"},
        base_devices({"dw": app(cycle_time_windows={"windows": [{"start_time": "02:30", "duration": "3 hours", "value": 0}]})}),
        start="2026-10-24T20:00:00+02:00", horizon=30, interval=900, soc={"bat1": 50})
    add("dst-herbst-fenster-nacht-frist", "Herbst: Nachtfenster 22:00-06:00, Frist 25.10. 05:00+01:00 STRICT, 15-min", {"appliance", "fenster", "frist", "dst", "herbst", "mitternacht", "q15"},
        base_devices({"dw": app(cycle_time_windows={"windows": [{"start_time": "22:00", "duration": "8 hours", "value": 0}]},
                                deadline_datetime="2026-10-25T05:00:00+01:00", deadline_policy="STRICT")}),
        start="2026-10-24T20:00:00+02:00", horizon=30, interval=900, soc={"bat1": 50})
    add("dst-herbst-daily-zwei-zyklen", "Herbst: DAILY, 2 Zyklen (Fenster 01:00-04:00, 16:00-22:00), Horizont 48 h, 1-h", {"appliance", "daily", "dst", "herbst", "doppelte-stunde", "zyklen"},
        base_devices({"dw": {"consumption_wh": 1000, "duration_h": 1, "num_cycles": 2, "schedule_mode": "DAILY", "min_cycle_gap_h": 1,
                             "cycle_time_windows": {"windows": [{"start_time": "01:00", "duration": "3 hours", "value": 0}, {"start_time": "16:00", "duration": "6 hours", "value": 1}]}}}),
        start="2026-10-24T20:00:00+02:00", horizon=48, soc={"bat1": 50})
    add("dst-herbst-neg-preis-doppelt", "Herbst: Geraet mit Frist in der doppelten Stunde, negative Preise nachts, Batterie+EV", {"appliance", "frist", "dst", "herbst", "doppelte-stunde", "negativ", "ev", "kombi"},
        base_devices({"dw": app(deadline_datetime="2026-10-25T02:45:00+01:00", deadline_policy="STRICT")}, vehicle=True), start="2026-10-24T20:00:00+02:00", horizon=30,
        interval=900, soc={"bat1": 50, "ev1": 30}, forecast={"price": "negdeep"})
    # Fruehjahr: 02:00-03:00 faellt aus
    add("dst-fruehjahr-frist-0330", "Fruehjahr: Frist 28.03. 03:30+02:00 (direkt nach der Luecke), STRICT, 15-min", {"appliance", "frist", "dst", "fruehjahr", "luecke", "q15"},
        base_devices({"dw": app(deadline_datetime="2027-03-28T03:30:00+02:00", deadline_policy="STRICT")}), start="2027-03-27T20:00:00+01:00", horizon=30, interval=900, soc={"bat1": 50})
    add("dst-fruehjahr-frist-0330-h", "Fruehjahr: Frist 28.03. 03:30+02:00, STRICT, 1-h", {"appliance", "frist", "dst", "fruehjahr", "luecke"},
        base_devices({"dw": app(deadline_datetime="2027-03-28T03:30:00+02:00", deadline_policy="STRICT")}), start="2027-03-27T20:00:00+01:00", horizon=30, soc={"bat1": 50})
    add("dst-fruehjahr-frist-0159", "Fruehjahr: Frist 28.03. 01:59+01:00 (kurz vor der Luecke), BEST_EFFORT, 1-h", {"appliance", "frist", "dst", "fruehjahr", "luecke", "best_effort"},
        base_devices({"dw": app(deadline_datetime="2027-03-28T01:59:00+01:00", deadline_policy="BEST_EFFORT")}), start="2027-03-27T20:00:00+01:00", horizon=30, soc={"bat1": 50})
    add("dst-fruehjahr-fenster-0230", "Fruehjahr: Fenster ab 02:30 (gibt es nicht), 3 h, 15-min", {"appliance", "fenster", "dst", "fruehjahr", "luecke", "q15"},
        base_devices({"dw": app(cycle_time_windows={"windows": [{"start_time": "02:30", "duration": "3 hours", "value": 0}]})}), start="2027-03-27T20:00:00+01:00", horizon=30, interval=900, soc={"bat1": 50})
    add("dst-fruehjahr-fenster-nacht", "Fruehjahr: Nachtfenster 22:00-06:00, Frist 28.03. 05:00+02:00 STRICT, 1-h", {"appliance", "fenster", "frist", "dst", "fruehjahr", "mitternacht", "luecke"},
        base_devices({"dw": app(cycle_time_windows={"windows": [{"start_time": "22:00", "duration": "8 hours", "value": 0}]},
                                deadline_datetime="2027-03-28T05:00:00+02:00", deadline_policy="STRICT")}), start="2027-03-27T20:00:00+01:00", horizon=30, soc={"bat1": 50})
    add("dst-fruehjahr-daily-zwei-zyklen", "Fruehjahr: DAILY, 2 Zyklen (Fenster 01:00-04:00, 16:00-22:00), Horizont 48 h", {"appliance", "daily", "dst", "fruehjahr", "luecke", "zyklen"},
        base_devices({"dw": {"consumption_wh": 1000, "duration_h": 1, "num_cycles": 2, "schedule_mode": "DAILY", "min_cycle_gap_h": 1,
                             "cycle_time_windows": {"windows": [{"start_time": "01:00", "duration": "3 hours", "value": 0}, {"start_time": "16:00", "duration": "6 hours", "value": 1}]}}}),
        start="2027-03-27T20:00:00+01:00", horizon=48, soc={"bat1": 50})
    add("dst-fruehjahr-start-in-luecke", "Fruehjahr: Start 28.03. 03:00+02:00 direkt nach der Luecke, Frist 08:00 STRICT, 15-min", {"appliance", "frist", "dst", "fruehjahr", "luecke", "q15"},
        base_devices({"dw": app(deadline_datetime="2027-03-28T08:00:00+02:00", deadline_policy="STRICT")}), start="2027-03-28T03:00:00+02:00", horizon=24, interval=900, soc={"bat1": 50})
    add("dst-herbst-start-doppelt", "Herbst: Start 25.10. 02:15+02:00 (erste 02-Uhr-Stunde), Frist 25.10. 04:00+01:00 STRICT, 15-min", {"appliance", "frist", "dst", "herbst", "doppelte-stunde", "q15"},
        base_devices({"dw": app(deadline_datetime="2026-10-25T04:00:00+01:00", deadline_policy="STRICT")}), start="2026-10-25T02:15:00+02:00", horizon=24, interval=900, soc={"bat1": 50})
    add("dst-herbst-start-zweite-stunde", "Herbst: Start 25.10. 02:15+01:00 (zweite 02-Uhr-Stunde), Frist 04:00+01:00 STRICT, 15-min", {"appliance", "frist", "dst", "herbst", "doppelte-stunde", "q15"},
        base_devices({"dw": app(deadline_datetime="2026-10-25T04:00:00+01:00", deadline_policy="STRICT")}), start="2026-10-25T02:15:00+01:00", horizon=24, interval=900, soc={"bat1": 50})
    add("dst-herbst-tail-auto", "Herbst: DAILY-Geraet, Tail 24 h, AUTO-Endwert ueber die Umstellung", {"appliance", "daily", "dst", "herbst", "tail", "auto"},
        base_devices({"dw": {"consumption_wh": 1000, "duration_h": 2, "schedule_mode": "DAILY"}}), start="2026-10-24T20:00:00+02:00", horizon=24, tail=24, terminal="AUTO", soc={"bat1": 50})

    # ---- C. Waermequellen ------------------------------------------------------------------------------------------
    def heat(name, desc, tags, w=None, devices_kw=None, **kw):
        w = dict(w or {})
        source, extra = heat_devices(w)
        d = base_devices(**(devices_kw or {}))
        d["heat_sources"] = {"hp1": source}
        kw.setdefault("soc", {"bat1": 50})
        add(name, desc, {"waerme"} | set(tags), d, heat=w, cfg=extra, **kw)

    heat("heat-std", "Standard: Luft-Luft-WP 7 kW, direct (2 Zustaende), 4 C aussen, 1 h", {"direct"}, outdoor={"mean": 4.0})
    heat("heat-std-q", "wie heat-std, 15-min-Takt", {"direct", "q15"}, outdoor={"mean": 4.0}, interval=900)
    heat("heat-std-lauft", "WP lief vor Slot 0 (initial_running), 15-min", {"direct", "q15", "lauft"}, {"running_min": 100}, interval=900, outdoor={"mean": 4.0})
    for tag, cop in (("poor", COP_POOR), ("high", COP_HIGH), ("flat", COP_FLAT), ("steep", COP_STEEP)):
        heat(f"heat-cop-{tag}", f"COP-Kurve {tag}", {"cop"}, {"cop": cop}, outdoor={"mean": 1.0, "amp": 4.0})
        heat(f"heat-cop-{tag}-kalt", f"COP-Kurve {tag}, Aussentemperatur -9 C", {"cop", "kalt"}, {"cop": cop}, outdoor={"mean": -9.0, "amp": 3.0})
    for tag, q in (("klein", QMAX_SMALL), ("gross", QMAX_BIG)):
        heat(f"heat-groesse-{tag}", f"WP-Groesse {tag} (max. Waermeleistung {q[2][1]:.0f} W bei 2 C)", {"groesse"}, {"qmax": q, "max_electric_w": 5000 if tag == "gross" else 1500}, outdoor={"mean": 2.0})
    heat("heat-groesse-klein-kalt", "kleine WP, -9 C, Haus wird nicht warm (Komfortverletzung)", {"groesse", "kalt", "rand", "komfort-unter"}, {"qmax": QMAX_SMALL, "max_electric_w": 1500, "room_c": 19.0},
         outdoor={"mean": -9.0})
    for tag, b in (("leicht", {"mass_capacity_ratio": 1.5}), ("traege", {"mass_capacity_ratio": 9.0}), ("undicht", {"room_loss_per_hour": 0.3}), ("dicht", {"room_loss_per_hour": 0.05}),
                   ("gut-gekoppelt", {"room_mass_exchange_per_hour": 2.0}), ("schlecht-gekoppelt", {"room_mass_exchange_per_hour": 0.15}), ("grosser-speicher", {"mass_capacity_ratio": 12.0, "heat_gain_kelvin_per_kwh": 0.9})):
        heat(f"heat-haus-{tag}", f"Gebaeude {tag} ({b}); Waermespeicher = Gebaeudemasse", {"haus", "speicher-masse"}, {"building": b}, outdoor={"mean": 3.0})
    for tag, comfort, unocc in (("eng", (20.5, 21.0, 21.5), (17.0, 17.5, 18.0)), ("weit", (18.0, 21.0, 26.0), (14.0, 17.0, 26.0)), ("hoch", (22.0, 23.0, 25.0), (17.0, 17.5, 25.0)), ("niedrig", (16.0, 17.0, 19.0), (14.0, 14.5, 19.0))):
        heat(f"heat-grenzen-{tag}", f"Temperaturgrenzen {tag}: komfort {comfort}, abwesend {unocc}", {"grenzen"}, {"comfort": comfort, "unocc": unocc}, outdoor={"mean": 3.0})
    heat("heat-speicher-leer", "Raum startet 17.5 C (unter Komfortminimum 20 C, Speicher leer)", {"rand", "speicher-leer", "komfort-unter"}, {"room_c": 17.5}, outdoor={"mean": 3.0})
    heat("heat-speicher-voll", "Raum startet 23.5 C (ueber Komfortmaximum, Speicher voll)", {"rand", "speicher-voll", "komfort-ueber"}, {"room_c": 23.5}, outdoor={"mean": 3.0})
    heat("heat-speicher-voll-warm", "Raum 22.9 C, aussen 12 C: kein Heizbedarf", {"rand", "speicher-voll", "warm"}, {"room_c": 22.9, "outdoor_now_c": 12.0}, outdoor={"mean": 12.0, "amp": 3.0})
    heat("heat-sommer", "Aussen 24 C: kein Heizbedarf, Komfort ueber Maximum moeglich", {"rand", "warm"}, {"room_c": 22.0, "outdoor_now_c": 24.0}, outdoor={"mean": 24.0, "amp": 4.0})
    heat("heat-geblockt", "WP nachmittags gesperrt (Netzbetreiber 14-16 Uhr), 15-min", {"gesperrt", "q15"}, {}, interval=900, outdoor={"mean": 2.0},
         heat_blocks={"hp1": [["2026-09-16T14:00:00+02:00", "2026-09-16T16:00:00+02:00"]]})
    heat("heat-geblockt-lang", "WP 10 h gesperrt", {"gesperrt", "rand"}, {}, outdoor={"mean": 2.0}, heat_blocks={"hp1": [["2026-09-16T12:00:00+02:00", "2026-09-16T22:00:00+02:00"]]})
    heat("heat-elektrisch-begrenzt", "elektrische Leistung auf 1200 W begrenzt (Anlaufenergie zaehlt)", {"elektr-grenze"}, {"max_electric_w": 1200}, outdoor={"mean": 2.0}, interval=900)
    heat("heat-start-energie", "hohe Anlaufenergie 300 Wh, Hilfsleistung 120 W, Standby 25 W", {"anlauf"}, {"electrical": {"startup_energy_wh": 300.0, "running_auxiliary_power_w": 120.0, "standby_power_w": 25.0}},
         outdoor={"mean": 4.0}, interval=900)
    heat("heat-luftverteilung", "Luftverteilung (3 Zustaende)", {"air"}, {"distribution": sc.HEAT_AIR.model_dump(mode="json")}, outdoor={"mean": 3.0})
    heat("heat-luftverteilung-q", "Luftverteilung (3 Zustaende), 15-min", {"air", "q15"}, {"distribution": sc.HEAT_AIR.model_dump(mode="json")}, outdoor={"mean": 3.0}, interval=900)
    heat("heat-abwesenheit-nachts", "Anwesenheit nur abends (weg 06-18 Uhr)", {"praesenz"}, {"away": (6, 18)}, outdoor={"mean": 2.0})
    heat("heat-preis-spitze", "Preisspitze 18-19 Uhr: Vorheizen", {"preis", "spike"}, {}, outdoor={"mean": 0.0}, forecast={"price": "spike"})
    heat("heat-preis-negativ", "negative Preise mittags + PV 10 kWp: Waerme speichern", {"preis", "negativ", "pv"}, {}, outdoor={"mean": 2.0}, forecast={"price": "negdeep", "pv_kwp": 10.0, "tariff": "spot"}, interval=900)
    heat("heat-preis-flach", "flacher Preis: kein Anreiz zu verschieben", {"preis", "flat"}, {}, outdoor={"mean": 2.0}, forecast={"price": "flat"})
    heat("heat-nachtpreis", "billiger Nachtstrom (2-3 Uhr), Horizont 30 h", {"preis", "cheapnight"}, {}, outdoor={"mean": 0.0}, forecast={"price": "cheapnight"}, horizon=30)
    heat("heat-horizont-48", "Horizont 48 h, 1-h-Takt", {"horizont", "lang"}, {}, outdoor={"mean": 1.0, "drift": 1.5}, horizon=48)
    heat("heat-ohne-akku", "nur WP + Wechselrichter (ohne Akku)", {"ohne-akku"}, {}, outdoor={"mean": 2.0}, devices_kw={"battery": False}, soc={})
    heat("heat-teilslot", "Start 10:20, Slot 0 angebrochen, 15-min", {"teilslot", "q15"}, {}, outdoor={"mean": 2.0}, interval=900, start="2026-09-16T10:20:00+02:00")
    heat("heat-tail-auto", "Tail 12 h mit AUTO-Endwert und WP", {"tail", "auto"}, {}, outdoor={"mean": 2.0}, tail=12, terminal="AUTO")
    heat("heat-herbst-umstellung", "WP ueber die Herbst-Zeitumstellung (25-h-Tag), 15-min, Horizont 30 h", {"dst", "herbst", "q15"}, {}, outdoor={"mean": 5.0}, start="2026-10-24T20:00:00+02:00", horizon=30, interval=900)
    heat("heat-fruehjahr-umstellung", "WP ueber die Fruehjahrs-Zeitumstellung (23-h-Tag), 1-h, Horizont 30 h", {"dst", "fruehjahr"}, {}, outdoor={"mean": 5.0}, start="2027-03-27T20:00:00+01:00", horizon=30)

    # ---- D. Kombinationen -----------------------------------------------------------------------------------------
    heat("kombi-wp-ev", "WP + Akku + E-Auto (Abfahrt 07:00 morgen, 80 %)", {"kombi", "ev"}, {}, outdoor={"mean": 2.0}, devices_kw={"vehicle": True},
         soc={"bat1": 50, "ev1": 30}, horizon=24)
    heat("kombi-wp-geraet-frist", "WP + Spuelmaschine mit Frist 18:00 + Akku", {"kombi", "frist", "appliance"}, {}, outdoor={"mean": 2.0},
         devices_kw={"appliances": {"dw": app(deadline_datetime=dl("18:00"), deadline_policy="STRICT")}}, interval=900)
    heat("kombi-wp-ev-geraet-reserve", "WP + EV + Geraet (Frist) + Akku mit Reserve 50 % abends", {"kombi", "ev", "frist", "reserve", "appliance"}, {}, outdoor={"mean": 1.0},
         devices_kw={"vehicle": True, "appliances": {"dw": app(deadline_datetime=dl("21:00"), deadline_policy="STRICT")},
                     "bkw": {"reserve_soc_percentage": 50, "reserve_soc_time_windows": {"windows": [{"start_time": "17:00", "duration": "5 hours"}]}}},
         soc={"bat1": 60, "ev1": 40}, horizon=24)
    heat("kombi-wp-negativ-netzgrenzen", "WP + Akku, negative Preise, Netzbezug 28 kW / Einspeisung 27 kW / Netzladen 24 kW", {"kombi", "negativ", "netzgrenzen"}, {"max_electric_w": 3000}, outdoor={"mean": 2.0},
         devices_kw={"bkw": {"profile_adjustment": {"nominal_capacity_wh": 77000, "max_charge_power_w": 30000}, "max_discharge_power_w": 30000},
                     "ikw": {"profile_adjustment": {"nominal_power_w": 30000}, "max_ac_charge_power_w": 24000},
                     "grid": {"import_limit_w": 28000, "export_limit_w": 27000}},
         forecast={"price": "negdeep", "pv_kwp": 29.7, "tariff": "spot"}, soc={"bat1": 40}, interval=900)

    # ---- E. Akku / EV / Reserve / Preise / Netzgrenzen ohne WP ---------------------------------------------------
    pkinds = ("day", "neg", "negdeep", "spike", "cheapnight", "flat")
    for pk in pkinds:
        add(f"kombi-geraet-akku-ev-{pk}", f"Geraet (Frist 20:00 STRICT) + Akku + E-Auto (80 % bis 07:00), Preisform {pk}", {"kombi", "frist", "appliance", "ev", "preis"} | ({"negativ"} if pk.startswith("neg") else set()),
            base_devices({"dw": app(deadline_datetime=dl("20:00"), deadline_policy="STRICT")}, vehicle=True, vkw={"min_soc_deadline_datetime": dl2("07:00")}), soc={"bat1": 50, "ev1": 30},
            forecast={"price": pk, "tariff": "spot" if pk.startswith("neg") else "fix8"}, horizon=24)
    add("kombi-reserve-fenster", "Akku mit Reserve 60 % (17-22 Uhr) + Geraet mit Frist", {"kombi", "reserve", "frist", "appliance"},
        base_devices({"dw": app(deadline_datetime=dl("22:00"), deadline_policy="STRICT")}, bkw={"reserve_soc_percentage": 60, "reserve_soc_time_windows": {"windows": [{"start_time": "17:00", "duration": "5 hours"}]}}),
        soc={"bat1": 70}, interval=900)
    add("kombi-reserve-unter", "Reserve 80 %, Akku startet bei 40 % (Reserve ist nicht erreichbar)", {"reserve", "rand"},
        base_devices({"dw": app(deadline_datetime=dl("22:00"), deadline_policy="STRICT")}, bkw={"reserve_soc_percentage": 80, "reserve_soc_time_windows": {"windows": [{"start_time": "17:00", "duration": "5 hours"}]}}), soc={"bat1": 40})
    add("kombi-akku-voll", "Akku startet bei 100 % (voll), Geraet mit Frist, PV 12 kWp", {"rand", "speicher-voll", "frist", "appliance", "pv"},
        base_devices({"dw": app(deadline_datetime=dl("20:00"), deadline_policy="STRICT")}), soc={"bat1": 100}, forecast={"pv_kwp": 12.0})
    add("kombi-akku-leer", "Akku startet auf Minimum (10 %), Geraet mit Frist, billiger Nachtstrom", {"rand", "speicher-leer", "frist", "appliance", "preis"},
        base_devices({"dw": app(deadline_datetime=dl2("06:00"), deadline_policy="STRICT")}), soc={"bat1": 10}, forecast={"price": "cheapnight"}, horizon=24)
    add("kombi-ev-voll", "E-Auto startet bei 100 %, Frist fuer 80 % egal", {"rand", "speicher-voll", "ev"}, base_devices(vehicle=True, vkw={"min_soc_deadline_datetime": dl("18:00")}), soc={"bat1": 50, "ev1": 100})
    add("kombi-ev-leer", "E-Auto startet bei 0 %, 80 % bis morgen 07:00 (laedt nicht ganz)", {"rand", "speicher-leer", "ev"},
        base_devices(vehicle=True, vkw={"min_soc_deadline_datetime": dl2("07:00"), "profile_adjustment": {"nominal_capacity_wh": 60000, "max_charge_power_w": 3700}}), soc={"bat1": 50, "ev1": 0})
    add("kombi-ev-frist-vorbei", "E-Auto-Frist 08:00 liegt vor dem Start (wird auf Slot 0 verschoben, Warnung)", {"ev", "rand", "frist-vorbei", "frist"},
        base_devices(vehicle=True, vkw={"min_soc_deadline_datetime": dl("08:00")}), soc={"bat1": 50, "ev1": 20})
    add("kombi-ev-nicht-angesteckt", "E-Auto nur 10-12 Uhr und ab 18 Uhr angesteckt", {"ev", "verfuegbar"},
        base_devices(vehicle=True, vkw={"min_soc_deadline_datetime": dl2("07:00")}), soc={"bat1": 50, "ev1": 30},
        vehicle_available={"ev1": [True] * 2 + [False] * 6 + [True] * 16})
    add("kombi-zwei-akkus", "zwei Akkus (8 kWh / 5 kWh), zwei WR, Geraet mit Frist", {"kombi", "frist", "appliance", "2akku"},
        {"batteries": {"bat1": bat(), "bat2": {"profile_adjustment": {"nominal_capacity_wh": 5000, "max_charge_power_w": 3000}, "charge_rates": [0.0, 0.5, 1.0]}},
         "inverters": {"inv1": inv(), "inv2": {"battery_id": "bat2", "profile_adjustment": {"nominal_power_w": 5000}}},
         "home_appliances": {"dw": app(deadline_datetime=dl("20:00"), deadline_policy="STRICT")}}, soc={"bat1": 50, "bat2": 30})
    add("kombi-netzgrenzen-77kwh", "Anlage 77 kWh, Netzbezug 28 kW, Einspeisung 27 kW, Netzladen 24 kW (ein Fall), 2 Geraete mit Frist", {"netzgrenzen", "frist", "appliance", "pv", "gross"},
        {"batteries": {"bat1": bat(profile_adjustment={"nominal_capacity_wh": 77000, "max_charge_power_w": 30000}, max_discharge_power_w=30000)},
         "inverters": {"inv1": inv(profile_adjustment={"nominal_power_w": 30000}, max_ac_charge_power_w=24000)},
         "home_appliances": {"dw": app(deadline_datetime=dl("20:00"), deadline_policy="STRICT"), "wm": {"consumption_wh": 900, "duration_h": 1}},
         "grid_connection": {"import_limit_w": 28000, "export_limit_w": 27000}},
        soc={"bat1": 30}, forecast={"pv_kwp": 29.7, "price": "negdeep", "tariff": "spot", "load_w": 1500.0}, interval=900)
    add("kombi-netzgrenzen-77kwh-ev", "wie 77 kWh, zusaetzlich E-Auto 11 kW", {"netzgrenzen", "ev", "pv", "gross"},
        {"batteries": {"bat1": bat(profile_adjustment={"nominal_capacity_wh": 77000, "max_charge_power_w": 30000}, max_discharge_power_w=30000)},
         "inverters": {"inv1": inv(profile_adjustment={"nominal_power_w": 30000}, max_ac_charge_power_w=24000)},
         "electric_vehicles": {"ev1": ev(min_soc_deadline_datetime=dl2("07:00"), profile_adjustment={"nominal_capacity_wh": 60000, "max_charge_power_w": 11000})},
         "grid_connection": {"import_limit_w": 28000, "export_limit_w": 27000, "import_limit_penalty_eur_per_kwh": 20.0}},
        soc={"bat1": 30, "ev1": 20}, forecast={"pv_kwp": 29.7, "price": "cheapnight", "load_w": 2500.0}, interval=900)
    add("kombi-netzgrenzen-eng", "enge Netzgrenzen (Bezug 3 kW, Einspeisung 2 kW) mit Geraet (Frist) und Akku", {"netzgrenzen", "frist", "appliance", "rand"},
        base_devices({"dw": app(deadline_datetime=dl("20:00"), deadline_policy="STRICT")}, grid={"import_limit_w": 3000, "export_limit_w": 2000}), soc={"bat1": 50}, forecast={"pv_kwp": 9.0})
    add("kombi-keine-einspeisung", "Einspeisegrenze 0 W, Akku + Geraet", {"netzgrenzen", "rand", "appliance"},
        base_devices({"dw": app()}, grid={"import_limit_w": 20000, "export_limit_w": 0}), soc={"bat1": 20}, forecast={"pv_kwp": 9.0})
    add("kombi-pv-null-last-null", "keine PV, kleine Last, Geraet mit Frist, Preis null", {"rand", "frist", "appliance", "preis"},
        base_devices({"dw": app(deadline_datetime=dl("20:00"), deadline_policy="STRICT")}), soc={"bat1": 50}, forecast={"pv_kwp": 0.0, "load_w": 0.0, "price": "zero"})
    add("kombi-tail-auto-ev", "Tail 24 h + AUTO, EV + Geraet + Akku", {"tail", "auto", "ev", "appliance"},
        base_devices({"dw": app(deadline_datetime=dl("20:00"), deadline_policy="BEST_EFFORT")}, vehicle=True, vkw={"min_soc_deadline_datetime": dl2("07:00")}), soc={"bat1": 50, "ev1": 30}, tail=24, terminal="AUTO", horizon=24)
    for dur, mode in ((2, "ONCE"), (3, "DAILY")):
        add(f"geraet-grosser-verbrauch-{mode.lower()}", f"Grossverbraucher 11 kWh in {dur} h ({mode}) mit Netzgrenze 8 kW", {"appliance", "netzgrenzen", mode.lower()},
            base_devices({"dw": {"consumption_wh": 11000, "duration_h": dur, "schedule_mode": mode}}, grid={"import_limit_w": 8000, "export_limit_w": 5000}), soc={"bat1": 50}, horizon=30)

    # ---- F. Ergaenzung ----------------------------------------------------------------------------------------------
    add("frist-strict-mitternacht-h", "Frist 17.09. 00:00 STRICT, Horizont 24 h (Frist = Horizontende minus 10 h)", {"appliance", "frist", "strict", "mitternacht"},
        base_devices({"dw": app(deadline_datetime="2026-09-17T00:00:00+02:00", deadline_policy="STRICT")}), soc={"bat1": 50})
    add("frist-best-sehr-spaet-q", "Frist 17.09. 09:00 (jenseits Horizont 12 h), BEST_EFFORT, 15-min", {"appliance", "frist", "best_effort", "horizont", "q15"},
        base_devices({"dw": app(deadline_datetime="2026-09-17T09:00:00+02:00", deadline_policy="BEST_EFFORT")}), horizon=12, interval=900, soc={"bat1": 50})
    add("geraet-fenster-ausserhalb-horizont", "Fenster 03:00-05:00 liegt vor Start 10:00 und ausserhalb des 12-h-Horizonts", {"appliance", "fenster", "rand", "horizont", "fehler"},
        base_devices({"dw": app(time_windows={"windows": [{"start_time": "03:00", "duration": "2 hours"}]})}), horizon=12, soc={"bat1": 50})
    add("geraet-lastprofil-dst-herbst", "Lastprofil (4 x 30 min) mit Frist in der doppelten Stunde, 15-min", {"appliance", "frist", "profil", "dst", "herbst", "doppelte-stunde", "q15"},
        base_devices({"dw": {"load_profile_power_w": [600.0, 2200.0, 2200.0, 900.0], "load_profile_interval_seconds": 1800, "deadline_datetime": "2026-10-25T02:50:00+01:00", "deadline_policy": "STRICT"}}),
        start="2026-10-24T20:00:00+02:00", horizon=30, interval=900, soc={"bat1": 50})
    add("geraet-zwei-geraete-dst-fruehjahr", "zwei Geraete mit Frist ueber die Fruehjahrsumstellung (Frist 03:15+02:00 und 06:00+02:00), 15-min", {"appliance", "frist", "mehrere", "dst", "fruehjahr", "luecke", "q15"},
        base_devices({"dw": app(deadline_datetime="2027-03-28T03:15:00+02:00", deadline_policy="BEST_EFFORT"), "wm": {"consumption_wh": 900, "duration_h": 1, "deadline_datetime": "2027-03-28T06:00:00+02:00", "deadline_policy": "STRICT"}}),
        start="2027-03-27T20:00:00+01:00", horizon=30, interval=900, soc={"bat1": 50})
    add("geraet-ev-gleiche-stunden-negativ", "Geraet (Frist 15:00) + EV + Akku, tiefe negative Preise 12-15 Uhr, 15-min", {"kombi", "frist", "appliance", "ev", "negativ", "q15"},
        base_devices({"dw": app(deadline_datetime=dl("15:00"), deadline_policy="STRICT")}, vehicle=True, vkw={"min_soc_deadline_datetime": dl2("07:00")}), soc={"bat1": 50, "ev1": 30},
        forecast={"price": "negdeep", "tariff": "spot", "pv_kwp": 9.0}, interval=900)

    def heat2(name, desc, tags, w=None, **kw):
        w = dict(w or {})
        source, extra = heat_devices(w)
        d = base_devices(**kw.pop("devices_kw", {}))
        d["heat_sources"] = {"hp1": source}
        kw.setdefault("soc", {"bat1": 50})
        kw.setdefault("outdoor", {"mean": 2.0})
        add(name, desc, {"waerme"} | set(tags), d, heat=w, cfg=extra, **kw)

    heat2("heat-groesse-gross-kalt", "grosse WP (14 kW), -9 C, 15-min", {"groesse", "kalt", "q15"}, {"qmax": QMAX_BIG, "max_electric_w": 6000}, outdoor={"mean": -9.0}, interval=900)
    heat2("heat-elektrisch-begrenzt-h", "elektrisch auf 900 W begrenzt, 1-h", {"elektr-grenze", "rand"}, {"max_electric_w": 900})
    heat2("heat-preis-spitze-q", "Preisspitze 18:30 mit 15-min-Takt", {"preis", "spike", "q15"}, forecast={"price": "spike"}, interval=900)
    heat2("heat-abwesend-ganztag", "ganztags abwesend (Praesenz 0-24)", {"praesenz", "rand"}, {"away": (0, 24)})
    heat2("heat-immer-anwesend", "nie abwesend", {"praesenz"}, {"away": None})
    heat2("heat-luft-kalt-q", "Luftverteilung, -8 C, 15-min", {"air", "kalt", "q15"}, {"distribution": sc.HEAT_AIR.model_dump(mode="json")}, outdoor={"mean": -8.0}, interval=900)
    heat2("heat-start-energie-h", "hohe Anlaufenergie, 1-h", {"anlauf"}, {"electrical": {"startup_energy_wh": 300.0, "running_auxiliary_power_w": 120.0, "standby_power_w": 25.0}})
    heat2("heat-lauft-h", "WP lief vor Slot 0, 1-h", {"lauft"}, {"running_min": 100})
    heat2("heat-sommer-q", "Sommer 24 C, 15-min", {"warm", "rand", "q15"}, {"room_c": 22.0, "outdoor_now_c": 24.0}, outdoor={"mean": 24.0, "amp": 4.0}, interval=900)
    heat2("heat-gesperrt-erste-slots", "WP in den ersten 3 h gesperrt", {"gesperrt", "rand"}, heat_blocks={"hp1": [["2026-09-16T10:00:00+02:00", "2026-09-16T13:00:00+02:00"]]})
    heat2("kombi-wp-netzgrenzen-ev", "WP + Akku + EV, Bezug 8 kW (Strafe), Einspeisung 5 kW", {"kombi", "ev", "netzgrenzen"}, devices_kw={"vehicle": True, "vkw": {"min_soc_deadline_datetime": dl2("07:00")},
          "grid": {"import_limit_w": 8000, "export_limit_w": 5000, "import_limit_penalty_eur_per_kwh": 20.0}}, soc={"bat1": 50, "ev1": 30}, outdoor={"mean": -2.0}, forecast={"price": "cheapnight"}, interval=900)
    heat2("kombi-wp-reserve", "WP + Akku mit Reserve 70 % (17-23 Uhr)", {"kombi", "reserve"}, devices_kw={"bkw": {"reserve_soc_percentage": 70, "reserve_soc_time_windows": {"windows": [{"start_time": "17:00", "duration": "6 hours"}]}}}, soc={"bat1": 60})
    heat2("kombi-wp-geraet-negativ-dst", "WP + Geraet (Frist in doppelter Stunde) + EV, negative Preise, Herbst-Umstellung", {"kombi", "frist", "appliance", "ev", "negativ", "dst", "herbst", "doppelte-stunde", "q15"},
          devices_kw={"vehicle": True, "vkw": {"min_soc_deadline_datetime": "2026-10-25T07:00:00+01:00"}, "appliances": {"dw": app(deadline_datetime="2026-10-25T02:45:00+01:00", deadline_policy="STRICT")}},
          soc={"bat1": 50, "ev1": 30}, outdoor={"mean": 6.0}, forecast={"price": "negdeep", "tariff": "spot"}, start="2026-10-24T20:00:00+02:00", horizon=30, interval=900)

    # ---- G. Nachzug 0974b4cc (Koordinator 10.12.): Vollladung halten (#1554), Reserve (#1630), Fixes #1631 A-E, Frost ----------------
    def _rows(now_iso, hours_back, step_h, fn):
        n0 = to_datetime(now_iso, in_timezone=TZ)
        out = []
        k = hours_back
        while k >= 0:
            out.append((n0.subtract(minutes=round(k * 60)).isoformat(), fn(k)))
            k -= step_h
        return out

    def _soc_hist(now_iso, full_for_h=None, days=30):
        # 40 % ueber 30 Tage stuendlich; ist full_for_h gesetzt, ist der Akku seit so vielen Stunden voll (100 %).
        return _rows(now_iso, days * 24, 1.0, lambda k: 1.0 if (full_for_h is not None and k <= full_for_h) else 0.4)

    def _counter_hist(now_iso, last_increase_days_ago, days=23):
        # Zaehler 5 bis zum Anstieg, danach 6.
        return _rows(now_iso, days * 24, 1.0, lambda k: 6.0 if k <= last_increase_days_ago * 24 else 5.0)

    def fc_bat(**kw):
        d = {"max_soc_percentage": 90, "full_charge_soc_percentage": 100, "full_charge_allow_grid": True,
             "profile_adjustment": {"nominal_capacity_wh": 10000, "max_charge_power_w": 5000, "full_charge_interval_days": 21}}
        d.update(kw)
        return d

    FC_T = dict(horizon=30, interval=900, forecast={"pv_kwp": 6.0})
    FC_H = dict(horizon=30, interval=900, forecast={"pv_kwp": 0.0})  # ohne PV und mit max_soc 100: sonst scheitert die Planung in Python (siehe vollladung-halten-mit-pv-planfehler)
    add("vollladung-soc-faellig", "Vollladung (21 Tage) per SoC erkannt, zuletzt vor 20,5 Tagen voll, Netz erlaubt", {"vollladung", "soc", "frist"},
        base_devices(bkw=fc_bat()), soc={"bat1": 40},
        histories={"bat1-soc-factor": _rows(START, 30 * 24, 1.0, lambda k: 1.0 if abs(k - 20.5 * 24) < 0.5 else 0.4)}, **FC_T)
    add("vollladung-zaehler-faellig-netz", "Vollladung ueber Zaehler (completion=measurement), letzter Anstieg vor 20,5 Tagen, Netz erlaubt", {"vollladung", "zaehler", "frist"},
        base_devices(bkw=fc_bat(full_charge_completion="measurement")), soc={"bat1": 40},
        histories={"bat1-soc-factor": _soc_hist(START), "bat1-full-charge-completed": _counter_hist(START, 20.5)}, **FC_T)
    add("vollladung-zaehler-nicht-faellig", "Zaehler stieg vor 5 Tagen: Vollladung nicht faellig, keine Aenderung", {"vollladung", "zaehler"},
        base_devices(bkw=fc_bat(full_charge_completion="measurement")), soc={"bat1": 40},
        histories={"bat1-soc-factor": _soc_hist(START), "bat1-full-charge-completed": _counter_hist(START, 5.0)}, **FC_T)
    add("vollladung-halten-schaetzung", "Akku voll seit 1,5 h, Zaehler wartet, Halteschaetzung 4 h: Akku wird noch 2,5 h voll gehalten (10 Slots)", {"vollladung", "halten", "zaehler"},
        base_devices(bkw=fc_bat(max_soc_percentage=100, full_charge_completion="measurement", full_charge_hold_hours=4.0)), soc={"bat1": 99.5},
        histories={"bat1-soc-factor": _soc_hist(START, 1.5), "bat1-full-charge-completed": _counter_hist(START, 20.9)}, **FC_H)
    add("vollladung-halten-ohne-schaetzung", "wie oben ohne Halteschaetzung: genau ein Slot Halten", {"vollladung", "halten", "zaehler"},
        base_devices(bkw=fc_bat(max_soc_percentage=100, full_charge_completion="measurement")), soc={"bat1": 99.5},
        histories={"bat1-soc-factor": _soc_hist(START, 1.5), "bat1-full-charge-completed": _counter_hist(START, 20.9)}, **FC_H)
    add("vollladung-halten-ueber-max", "Akku seit 13 h voll, Hoechstdauer 12 h ueberschritten: nicht mehr halten", {"vollladung", "halten", "zaehler", "rand"},
        base_devices(bkw=fc_bat(max_soc_percentage=100, full_charge_completion="measurement", full_charge_hold_hours=4.0)), soc={"bat1": 99.5},
        histories={"bat1-soc-factor": _soc_hist(START, 13.0), "bat1-full-charge-completed": _counter_hist(START, 20.9)}, **FC_H)
    add("vollladung-halten-ohne-netz", "Zaehler wartet, Akku voll, aber Netzladen nicht erlaubt: kein erzwungenes Ziel, kein Halten", {"vollladung", "halten", "zaehler"},
        base_devices(bkw=fc_bat(max_soc_percentage=100, full_charge_completion="measurement", full_charge_allow_grid=False, full_charge_hold_hours=4.0)), soc={"bat1": 99.5},
        histories={"bat1-soc-factor": _soc_hist(START, 1.5), "bat1-full-charge-completed": _counter_hist(START, 20.9)}, **FC_H)
    add("vollladung-halten-mit-pv-planfehler", "wie vollladung-halten-schaetzung, aber mit PV (6 kWp), max_soc 90 % und SoC 100 %: Python-Planung endet mit ValueError 'full charge hold not kept' (Verhalten von upstream main, kein Fixture-Fehler)", {"vollladung", "halten", "zaehler", "fehler"},
        base_devices(bkw=fc_bat(full_charge_completion="measurement", full_charge_hold_hours=4.0)), soc={"bat1": 100},
        histories={"bat1-soc-factor": _soc_hist(START, 1.5), "bat1-full-charge-completed": _counter_hist(START, 20.9)}, **FC_T)
    add("vollladung-zaehler-ohne-messwerte", "completion=measurement, aber keine Zaehlerwerte: Frist ab dem aeltesten SoC-Wert", {"vollladung", "zaehler", "rand"},
        base_devices(bkw=fc_bat(full_charge_completion="measurement")), soc={"bat1": 40},
        histories={"bat1-soc-factor": _soc_hist(START)}, **FC_T)

    # ---- Reserve (#1630): fest, je Fenster, mit/ohne Nachladefenster, Export, Spitzenkappung -------------------------------------
    S17 = "2026-09-16T17:00:00+02:00"
    W17 = {"windows": [{"start_time": "17:00", "duration": "5 hours"}]}
    add("reserve-nachladen-guenstig", "Reserve 60 % (17-22), Start 17:00 mit 30 %: Nachladen in der billigeren ersten Fensterstunde, Tagespreis 48 h", {"reserve", "nachladen"},
        base_devices(bkw={"reserve_soc_percentage": 60, "reserve_soc_time_windows": W17}), soc={"bat1": 30}, start=S17, horizon=48, interval=900, forecast={"price": "day", "pv_kwp": 6.0})
    add("reserve-nachladen-flach", "wie oben bei flachem Preis: Fenster haelt den Start-SoC, kein Nachladen", {"reserve", "nachladen"},
        base_devices(bkw={"reserve_soc_percentage": 60, "reserve_soc_time_windows": W17}), soc={"bat1": 30}, start=S17, horizon=48, interval=900, forecast={"price": "flat", "pv_kwp": 6.0})
    add("reserve-fenster-werte", "Reserve nur je Fenster: 06-17 Uhr 20 %, 17-22 Uhr 50 % (value), kein globaler Wert, 48 h", {"reserve", "fenster-wert"},
        base_devices(bkw={"reserve_soc_percentage": None, "reserve_soc_time_windows": {"windows": [{"start_time": "06:00", "duration": "11 hours", "value": 20}, {"start_time": "17:00", "duration": "5 hours", "value": 50}]}}),
        soc={"bat1": 40}, horizon=48, interval=900, forecast={"price": "day", "pv_kwp": 6.0})
    add("reserve-fenster-fallback", "globale Reserve 30 %, Fenster 06-17 ohne value (nimmt 30), Fenster 17-22 mit value 70", {"reserve", "fenster-wert", "fallback"},
        base_devices(bkw={"reserve_soc_percentage": 30, "reserve_soc_time_windows": {"windows": [{"start_time": "06:00", "duration": "11 hours"}, {"start_time": "17:00", "duration": "5 hours", "value": 70}]}}),
        soc={"bat1": 40}, horizon=48, interval=900, forecast={"price": "day", "pv_kwp": 6.0})
    add("reserve-monat-werte", "Dezember: Fenster month=12 value 40, Fenster month=6 value 10 (nur das Dezember-Fenster greift), 48 h", {"reserve", "fenster-wert", "monat"},
        base_devices(bkw={"reserve_soc_percentage": None, "reserve_soc_time_windows": {"windows": [{"start_time": "06:00", "duration": "16 hours", "month": 12, "value": 40}, {"start_time": "06:00", "duration": "16 hours", "month": 6, "value": 10}]}}),
        soc={"bat1": 50}, start="2026-12-10T10:00:00+01:00", horizon=48, interval=900, forecast={"price": "day", "pv_kwp": 3.0})
    for ex, tar in (("erlaubt", "spot"), ("verboten", "zero")):
        add(f"reserve-export-{ex}", f"Reserve 40 % (17-22), Preisspitze, 12 kWp PV, Akku-Export {ex} (Einspeiseverguetung {'Spot' if tar == 'spot' else 'null'}), 48 h", {"reserve", "export", "spike"},
            base_devices(bkw={"reserve_soc_percentage": 40, "reserve_soc_time_windows": W17}), soc={"bat1": 70}, horizon=48, interval=900,
            forecast={"price": "spike", "pv_kwp": 12.0, "tariff": tar})
    add("reserve-spitzenkappung", "Reserve 50 % (17-22) + Netzbezugsgrenze 3 kW mit Spitzenkappung durch den Akku (shave_peak mit Reserve)", {"reserve", "peakshaving", "netzgrenzen"},
        base_devices(bkw={"reserve_soc_percentage": 50, "reserve_soc_time_windows": W17, "adapter_supports_peak_shaving": True}, grid={"import_limit_w": 3000}),
        soc={"bat1": 80}, horizon=30, interval=900, forecast={"pv_kwp": 2.0, "load_extra_w": 3500.0, "load_w": 900.0})
    add("reserve-wert-ausserhalb", "value 120 % liegt ueber max_soc: Konfigurationsfehler", {"reserve", "fehler"},
        base_devices(bkw={"reserve_soc_time_windows": {"windows": [{"start_time": "17:00", "duration": "5 hours", "value": 120}]}}), soc={"bat1": 40})

    # ---- #1631 A-E ---------------------------------------------------------------------------------------------------------------
    add("fix-b-gekappte-stufe-gesamtladung", "B: Netzbezugsgrenze 1 kW, ac_charge_limits_total_charge, Akku mit Spitzenkappung und PV-Ladung (drop_cut_charge vergleicht gespeicherte Energie)", {"fix1631", "peakshaving", "gesamtladung"},
        base_devices(bkw={"adapter_supports_peak_shaving": True}, ikw={"profile_adjustment": {"nominal_power_w": 8000, "ac_charge_limits_total_charge": True, "max_ac_charge_power_w": 3000}}, grid={"import_limit_w": 1000}),
        soc={"bat1": 55}, horizon=24, interval=900, forecast={"price": "cheapnight", "pv_kwp": 5.0, "load_w": 700.0})
    add("fix-c-dst-lauf-endet-erste-0245", "C: Lauf endet in der ersten 02:45 (MESZ), Frist zweite 02:30 (+01:00): nicht verfehlt (Instante vergleichen)", {"fix1631", "dst", "herbst", "doppelte-stunde", "frist", "q15"},
        base_devices({"dw": {"consumption_wh": 1000, "duration_h": 1, "deadline_datetime": "2026-10-25T02:30:00+01:00", "deadline_policy": "BEST_EFFORT"}}),
        start="2026-10-25T01:45:00+02:00", horizon=12, interval=900, soc={"bat1": 50})
    add("fix-c-dst-lauf-endet-zweite-0215", "C: Lauf (2 h, frueheste Startzeit 00:45 MESZ) endet in der zweiten Stunde, Frist erste 02:30 (+02:00): verfehlt", {"fix1631", "dst", "herbst", "doppelte-stunde", "frist", "q15"},
        base_devices({"dw": {"consumption_wh": 2500, "duration_h": 2, "earliest_start_datetime": "2026-10-25T00:45:00+02:00", "deadline_datetime": "2026-10-25T02:30:00+02:00", "deadline_policy": "BEST_EFFORT"}}),
        start="2026-10-25T00:45:00+02:00", horizon=12, interval=900, soc={"bat1": 50})
    add("fix-d-wertkurve-ohne-energie", "D: min_soc = max_soc = 50 % mit Tail 24 h AUTO: Wertkurve ohne nutzbare Energie, Grenzwerte 0 statt NaN", {"fix1631", "tail", "auto", "rand"},
        base_devices(bkw={"min_soc_percentage": 50, "max_soc_percentage": 50}), soc={"bat1": 50}, tail=24, terminal="AUTO", horizon=24, interval=3600, forecast={"price": "day", "pv_kwp": 6.0})
    for pen, tag in ((None, "standard"), (100.0, "teuer")):
        g = {"import_limit_w": 28000}
        if pen is not None:
            g["import_limit_penalty_eur_per_kwh"] = pen
        add(f"fix-e-ev-ziel-gegen-grenze-{tag}", f"E: Haus 22 kW, Bezugsgrenze 28 kW, 77-kWh-Akku bei 5 %, EV 60 kWh 30 -> 80 % in 3 h; Strafpreis {pen or 10.0} EUR/kWh", {"fix1631", "netzgrenzen", "ev"},
            {"batteries": {"bat1": bat(profile_adjustment={"nominal_capacity_wh": 77000, "max_charge_power_w": 27000}, max_discharge_power_w=27000, min_soc_percentage=5, charge_rates=[round(0.1 * i, 1) for i in range(11)])},
             "inverters": {"inv1": inv(profile_adjustment={"nominal_power_w": 30000})},
             "electric_vehicles": {"ev1": ev(min_soc_deadline_datetime="2026-09-16T13:00:00+02:00", min_soc_percentage=80, profile_adjustment={"nominal_capacity_wh": 60000, "max_charge_power_w": 11000})},
             "grid_connection": g},
            soc={"bat1": 5, "ev1": 30}, horizon=6, interval=900, forecast={"price": "flat", "pv_kwp": 0.0, "load_w": 22000.0, "sun": 0.0})

    # ---- Waerme: Abtauen (frost_physics, aus den Waerme-Aenderungen seit fab6332f) --------------------------------------------------
    DF = {"mode": "frost_physics", "allow_unknown_cop_basis": True}
    heat2("heat-frost-feucht", "frost_physics, 1 C, 95 % Luftfeuchte: erwartete Abtauungen", {"frost", "kalt"}, {"defrost": DF, "humidity": {"mean": 95.0, "amp": 2.0}}, outdoor={"mean": 1.0})
    heat2("heat-frost-trocken", "frost_physics, 1 C, 50 % Luftfeuchte (unter dem Feuchtetor): keine Abtauungen", {"frost", "trocken"}, {"defrost": DF, "humidity": {"mean": 50.0, "amp": 2.0}}, outdoor={"mean": 1.0})
    heat2("heat-frost-ohne-feuchte", "frost_physics ohne Feuchteprognose: Hinweis (skip-Flag), nichts addiert", {"frost", "rand"}, {"defrost": DF}, outdoor={"mean": 1.0})
    heat2("heat-frost-q-kalt", "frost_physics, -3 C, 85 % Feuchte, 15-min, 48 h", {"frost", "kalt", "q15"}, {"defrost": DF, "humidity": {"mean": 85.0, "amp": 5.0, "drift": 1.0}}, outdoor={"mean": -3.0}, interval=900, horizon=48)
    heat2("heat-frost-warm", "frost_physics bei 9 C: ausserhalb der Frostzone", {"frost", "warm"}, {"defrost": {**DF, "frost_energy_per_defrost_kwh": 0.29}, "humidity": {"mean": 95.0}}, outdoor={"mean": 9.0})

    # ---- H. Mehrere E-Autos (13.12., Paket s13/autos-orakel): Kennungen wie DVhub (ev11 = erstes Auto, ev22 = weiteres Auto am Ladepunkt 2) ----
    def zwei_autos(vkw1=None, vkw2=None, vehicle_available=None, battery=False, grid=None, **kw):
        d = base_devices(battery=battery, grid=grid)
        d["electric_vehicles"] = {"ev11": ev(**(vkw1 or {})), "ev22": ev(**{"profile_adjustment": {"nominal_capacity_wh": 40000, "max_charge_power_w": 11000}, **(vkw2 or {})})}
        d["max_electric_vehicles"] = 2
        return dict(devices=d, vehicle_available=vehicle_available or {}, **kw)

    def add2(name, desc, tags, spec):
        add(name, desc, tags, spec.pop("devices"), **spec)

    add2("zwei-autos-fristen", "zwei E-Autos angesteckt: ev11 80 % bis 07:00 morgen, ev22 (40 kWh, 11 kW) 70 % bis 18:00 heute; billiger Nachtstrom", {"ev", "2autos", "frist"},
         zwei_autos({"min_soc_deadline_datetime": dl2("07:00")}, {"min_soc_percentage": 70, "min_soc_deadline_datetime": dl("18:00")}, soc={"ev11": 30, "ev22": 20}, forecast={"price": "cheapnight"}))
    add2("zwei-autos-abwesend", "zwei E-Autos, ev22 ist 12-20 Uhr weg (vehicle_available false), beide mit Frist morgen 07:00", {"ev", "2autos", "verfuegbar"},
         zwei_autos({"min_soc_deadline_datetime": dl2("07:00")}, {"min_soc_percentage": 70, "min_soc_deadline_datetime": dl2("07:00")}, soc={"ev11": 30, "ev22": 20},
                    vehicle_available={"ev22": [True] * 2 + [False] * 8 + [True] * 14}, forecast={"price": "day"}))
    add2("zwei-autos-akku-netzgrenze", "zwei E-Autos + Hausakku, Netzbezug knapp 7,5 kW (Strafe), Einspeisung 5 kW, 15-min", {"ev", "2autos", "netzgrenzen", "kombi"},
         zwei_autos({"min_soc_deadline_datetime": dl2("07:00")}, {"min_soc_percentage": 70, "min_soc_deadline_datetime": dl2("06:00")}, battery=True, soc={"bat1": 50, "ev11": 30, "ev22": 20},
                    forecast={"price": "cheapnight"}, interval=900,
                    grid={"import_limit_w": 7500, "export_limit_w": 5000, "import_limit_penalty_eur_per_kwh": 20.0}))

    # ---- I. Nachzug d461b80d (EOS #1699, 16.12.): je Thema ein Fall, der vor dem Nachzug in Rust abweicht -----------------------
    add("n1699-akku-ueber-max", "Akku startet mit 95 % ueber max_soc 90 %: Start-SoC wird nicht mehr gekappt (problem.py), Tail 24 h AUTO", {"n1699", "soc", "tail", "auto"},
        base_devices(bkw={"max_soc_percentage": 90}), soc={"bat1": 95}, tail=24, terminal="AUTO", forecast={"price": "day", "pv_kwp": 3.0})
    add("n1699-zwei-akkus-unter-min", "zwei Akkus, bat2 mit 5 % unter min_soc 20 %: nutzbare Energie nicht negativ, Tail 24 h AUTO", {"n1699", "tail", "auto", "2akkus"},
        {"batteries": {"bat1": bat(), "bat2": bat(min_soc_percentage=20, profile_adjustment={"nominal_capacity_wh": 6000, "max_charge_power_w": 3000})},
         "inverters": {"inv1": inv(), "inv2": {"battery_id": "bat2", "profile_adjustment": {"nominal_power_w": 5000}}}}, soc={"bat1": 60, "bat2": 5}, tail=24, terminal="AUTO", forecast={"price": "day", "pv_kwp": 6.0})
    add("n1699-tail-bezugsgrenze", "Tail 24 h AUTO mit Bezugsgrenze 2 kW, Akku mit Spitzenkappung, Mittagslast 3,5 kW: Tail rechnet Bezug ueber der Grenze", {"n1699", "tail", "auto", "peakshaving", "netzgrenzen"},
        base_devices(bkw={"adapter_supports_peak_shaving": True}, grid={"import_limit_w": 2000}), soc={"bat1": 50}, tail=24, terminal="AUTO",
        forecast={"price": "day", "pv_kwp": 2.0, "load_extra_w": 3500.0})
    add("n1699-tail-negative-pv", "Tail 24 h AUTO, PV ab 30 h negativ: der Tail endet vor dem ersten negativen PV-Wert", {"n1699", "tail", "auto", "rand"},
        base_devices(), soc={"bat1": 50}, tail=24, terminal="AUTO", forecast={"price": "day", "pv_kwp": 6.0, "pv_neg_ab_h": 40})
    add("n1699-ladestufen-unter-min", "Akku-Stufen 0,005/0,01/0,05/0,5/1 bei 5 kW und min_charge_power_w 300: 0,005 und 0,01 fallen weg; E-Auto 11 kW mit 1500 W Mindestladung", {"n1699", "ladestufen", "ev"},
        base_devices(vehicle=True, bkw={"charge_rates": [0.0, 0.005, 0.01, 0.05, 0.5, 1.0], "min_charge_power_w": 300},
                     vkw={"min_charge_power_w": 1500, "charge_rates": [0.0, 0.1, 0.125, 0.25, 0.5, 1.0], "profile_adjustment": {"nominal_capacity_wh": 60000, "max_charge_power_w": 11000},
                          "min_soc_deadline_datetime": "2026-09-17T07:00:00+02:00"}), soc={"bat1": 30, "ev1": 30}, forecast={"price": "cheapnight"})
    add("n1699-ev-dauer-mitten-im-slot", "E-Auto mit min_soc_max_duration_h 3,5 bei Planung 10:40 (1-h-Slots): Frist zaehlt ab jetzt (Slot 4), ab 10:00 waere es Slot 3", {"n1699", "ev", "frist", "teilslot"},
        base_devices(vehicle=True, vkw={"min_soc_max_duration_h": 3.5, "min_soc_percentage": 60}), soc={"bat1": 50, "ev1": 30}, start="2026-09-16T10:40:00+02:00",
        forecast={"price": "day"})
    add("n1699-geraet-slot0-zwei-laeufe", "2 Laeufe a 1 h ohne Luecke bei Planung 10:40: der erste laeuft 10:40-11:40, der zweite darf erst ab 12:00 (separation.after_now)", {"n1699", "appliance", "zyklen", "teilslot"},
        base_devices({"dw": {"consumption_wh": 1000, "duration_h": 1, "num_cycles": 2, "deadline_datetime": "2026-09-16T14:00:00+02:00", "deadline_policy": "BEST_EFFORT"}}),
        soc={"bat1": 50}, start="2026-09-16T10:40:00+02:00", forecast={"price": "flat"})
    add("n1699-geraet-sofort-zu-lang", "Geraet 12 h bei Planung 10:40 und Horizont 12 h: ab jetzt passt es nicht mehr in den Horizont", {"n1699", "appliance", "dauer", "teilslot", "rand"},
        base_devices({"dw": {"consumption_wh": 2400, "duration_h": 12}}), soc={"bat1": 50}, start="2026-09-16T10:40:00+02:00", horizon=12)
    add("n1699-zyklusfenster-luecke", "Zyklusfenster mit Indizes 0 und 2 (Luecke): zwei Zyklen der Reihe nach, der zweite im Fenster von Index 2", {"n1699", "appliance", "zyklen", "fenster"},
        base_devices({"dw": {"consumption_wh": 900, "duration_h": 1, "cycle_time_windows": {"windows": [{"start_time": "11:00", "duration": "3 hours", "value": 0}, {"start_time": "17:00", "duration": "4 hours", "value": 2}]}}}),
        soc={"bat1": 50}, horizon=24)
    add("n1699-zyklusfenster-luecke-gemeldet", "DAILY, Zyklusfenster mit Indizes 0 (07-11 Uhr) und 2 (17-21 Uhr), Lauf 07:30-08:30 gemeldet: er war Zyklus 0, offen bleibt nur der Abendzyklus", {"n1699", "appliance", "zyklen", "fenster", "gemeldet"},
        base_devices({"dw": {"consumption_wh": 900, "duration_h": 1, "num_cycles": 2, "schedule_mode": "DAILY", "run_started_measurement_key": "dw-start", "cycles_completed_measurement_key": "dw-done",
                             "cycle_time_windows": {"windows": [{"start_time": "07:00", "duration": "4 hours", "value": 0}, {"start_time": "17:00", "duration": "4 hours", "value": 2}]}}}),
        histories={"dw-start": [("2026-09-16T07:30:00+02:00", 1.0), ("2026-09-16T08:30:00+02:00", 0.0)], "dw-done": [("2026-09-16T07:00:00+02:00", 0), ("2026-09-16T08:30:00+02:00", 1)]},
        soc={"bat1": 50}, horizon=24)
    add("n1699-id-kollision", "Akku bat1 und E-Auto bat1_grid: die Netzladung des Akkus und die Ladung des Autos hiessen beide bat1_grid_charge (Fehlerfall)", {"n1699", "ids", "fehler"},
        {"batteries": {"bat1": bat()}, "inverters": {"inv1": inv()}, "electric_vehicles": {"bat1_grid": ev()}}, soc={"bat1": 50, "bat1_grid": 30})
    heat2("n1699-wp-ohne-mindestmodulation", "WP-Profil ohne thermal_min_points: Tabelle beginnt bei 0 W, Massstab der Laufzeit ist der naechste Punkt", {"n1699", "ohne-min"}, {"ohne_min": True})
    heat2("n1699-sperre-ende-vor-beginn", "Sperre 16:00 bis 14:00: endet vor ihrem Beginn (Fehlerfall)", {"n1699", "gesperrt", "fehler"},
          heat_blocks={"hp1": [["2026-09-16T16:00:00+02:00", "2026-09-16T14:00:00+02:00"]]})


def prediction_hours(spec):
    return int(math.ceil((spec["horizon"] + spec["tail"] + 30) / 24.0) * 24)


# ------------------------------------------------------------------------------------------------ Lauf eines Falls
class Case:
    pass


def run_case(name: str) -> dict:
    spec = CASES[name]
    tz = spec["tz"]
    start = spec["start"]
    now = to_datetime(start, in_timezone=tz)
    interval = spec["interval"]
    predh = prediction_hours(spec)
    forecasts = make_series(start, tz, interval, predh, spec["forecast"])
    config = {"prediction": {"hours": predh},
              "optimization": {"algorithm": "OHMRAKEL42",
                               "genetic": {"horizon_hours": spec["horizon"], "tail_horizon_hours": spec["tail"], "terminal_value_mode": spec["terminal"], "interval_sec": interval},
                               "search": {"effort": spec["effort"]}},
              "devices": spec["devices"]}
    for k, v in spec["cfg"].items():
        config[k] = v
    doc = {"schema": 1, "case": name, "source": "Akkudoktor-EOS main d461b80d", "desc": spec["desc"], "tags": spec["tags"], "platform": sys.platform,
           "input": {"config": config, "soc": spec["soc"], "start": start, "timezone": tz, "interval_sec": interval, "horizon_hours": spec["horizon"], "tail_hours": spec["tail"],
                     "terminal_value_mode": spec["terminal"], "prediction_hours": predh, "forecasts": enc(forecasts), "forecast_spec": spec["forecast"],
                     "vehicle_available": spec["vehicle_available"], "heat_source_blocks": spec["heat_blocks"], "measurement_histories": spec["histories"],
                     "thermal_world": enc(spec["heat"]) if spec["heat"] is not None else None}}
    CFG.reset_settings()
    try:
        CFG.merge_settings_from_dict(config)
    except Exception as e:  # Konfigurationspruefung (pydantic)
        doc["error"] = {"stage": "config", "type": type(e).__name__, "message": " | ".join(str(e).splitlines()[1:3])}
        CFG.reset_settings()
        return doc
    EMS.set_start_datetime(now, interval)
    hist = {k: [(to_datetime(t, in_timezone=tz), v) for t, v in rows] for k, rows in spec["histories"].items()}
    DeviceResolver.measurement = FakeMeasurement(hist)
    if spec["heat"] is not None:
        w = spec["heat"]
        FakePresence.away = w.get("away", (12, 17))
        ThermalResolver.measurement = FakeThermalMeasurement(histories(now, w))
        pred = FakePrediction(tz, start, spec.get("outdoor") or {"mean": 4.0}, w.get("humidity"))
        ThermalResolver.prediction = pred
        PlanningRequest.prediction = pred
    blocks = {k: [{"start": a, "end": b} for a, b in v] for k, v in spec["heat_blocks"].items()}
    req = PlanningRequest(soc=dict(spec["soc"]), forecasts=RuntimeForecasts(**forecasts), vehicle_available=spec["vehicle_available"], heat_source_blocks=blocks)
    try:
        task = asyncio.run(req.resolve())
    except Exception as e:
        doc["error"] = {"stage": "resolve", "type": type(e).__name__, "message": str(e)}
        return doc
    task = dataclasses.replace(task, search=dataclasses.replace(task.search, time_budget_s=None))
    g = task.grid
    doc["task"] = {
        "grid": enc(g), "first_slot_fraction": enc(g.first_slot_fraction), "problem": enc(task.problem), "objective_settings": enc(task.objective),
        "search_settings": enc(task.search), "search_space": enc(task.space),
        "battery_ids": list(task.battery_ids), "vehicle_ids": list(task.vehicle_ids), "inverter_ids": list(task.inverter_ids), "appliance_ids": list(task.appliance_ids),
        "appliance_pinned_end_slots": list(task.appliance_pinned_end_slots), "appliance_inputs": enc(task.appliance_inputs),
        "thermal": [{"source_id": t.source_id, "zone_id": t.zone_id, "comfort_eur_per_kh": enc(t.comfort_eur_per_kh), "protection_eur_per_kh": enc(t.protection_eur_per_kh),
                     "bands": enc(t.bands), "presence_probability": enc(t.presence_probability), "presence_comfort_weight": enc(t.presence_comfort_weight),
                     "params": enc(t.params)} for t in task.thermal],
        "warnings": [{"code": w.code, "message": w.message, "devices": list(w.devices)} for w in task.warnings],
        "forecasts_read": enc(task.forecasts)}
    # ---- Loesung
    state = {}
    orig_solve = DeviceSearch.solve
    orig_from = DeviceSearch._search_from
    record = []

    def solve(self, *a, **k):
        r = orig_solve(self, *a, **k)
        state["found"] = r
        return r

    def search_from(self, plan, order, affected, deadline):
        out = orig_from(self, plan, order, affected, deadline)
        record.append({"order": order, "refine": self.settings.dp_transitions, "start_plan": enc(plan), "start_total_eur": enc(out.start.total_eur),
                       "final_total_eur": enc(out.breakdown.total_eur), "trace": enc([float(t) for t in out.trace]), "passes": out.stats.passes, "stop": out.stats.stop,
                       "final_plan": enc(out.plan)})
        return out

    DeviceSearch.solve, DeviceSearch._search_from = solve, search_from
    try:
        try:
            outcome = run_planning(task)
        except Exception as e:
            doc["error"] = {"stage": "planning", "type": type(e).__name__, "message": str(e)}
            return doc
        found = state["found"]
        sol = outcome.solution
        stats = {k: v for k, v in sol.statistics.items() if k != "seconds"}
        cold = {"plan": enc(outcome.plan), "objective": enc(outcome.breakdown), "start_objective": enc(found.start_objective), "trace": enc([float(t) for t in found.trace]),
                "winner": found.stats.winner, "stop": found.stats.stop, "passes": found.stats.passes, "starts": found.stats.starts,
                "accepted": dict(sorted(found.stats.accepted.items())), "rejected": dict(sorted(found.stats.rejected.items())),
                "unchanged": dict(sorted(found.stats.unchanged.items())), "pruned": dict(sorted(found.stats.pruned.items())),
                "full_simulations": found.stats.full_simulations, "partial_simulations": found.stats.partial_simulations,
                "sim": enc(outcome.result), "searches": record[:]}
        problem = task.problem
        objective = Objective(problem, task.objective)
        search = DeviceSearch(problem, objective, task.space, task.search)
        record.clear()
        start4 = shift_plan(problem, outcome.plan, 4, task.space, task.search)
        found4 = search.solve(start4)
        warm = {"shift": 4, "start": enc(start4), "plan": enc(found4.plan), "objective": enc(found4.objective), "start_objective": enc(found4.start_objective),
                "trace": enc([float(t) for t in found4.trace]), "winner": found4.stats.winner, "stop": found4.stats.stop, "passes": found4.stats.passes,
                "violations": [[v.device, int(v.index), int(v.slot), v.reason] for v in found4.violations], "searches": record[:]}
        # feste Pläne: leer, Maximalwaerme (nur WP) - Simulation als Sollwert fuer den Kern
        fixed = {"idle": enc(simulate(problem, Plan.idle(problem)))}
        if problem.thermal:
            full = Plan.idle(problem)
            half = Plan.idle(problem)
            alt = Plan.idle(problem)
            for t, unit in enumerate(problem.thermal):
                lim = unit.heat_limit_w
                full.thermal_heat_w[t] = lim
                half.thermal_heat_w[t] = lim * 0.5
                alt.thermal_heat_w[t, ::2] = lim[::2]
            fixed["heat_full"] = {"plan": enc(full), "sim": enc(simulate(problem, full)), "objective": enc(objective.evaluate(full, simulate(problem, full)))}
            fixed["heat_half"] = {"plan": enc(half), "sim": enc(simulate(problem, half)), "objective": enc(objective.evaluate(half, simulate(problem, half)))}
            fixed["heat_alternating"] = {"plan": enc(alt), "sim": enc(simulate(problem, alt)), "objective": enc(objective.evaluate(alt, simulate(problem, alt)))}
        doc["solution"] = {"cold": cold, "warm4": warm, "fixed_plans": fixed,
                           "controls": enc(sol.controls), "objective_parts": enc(sol.objective), "start_objective_eur": enc(sol.start_objective_eur),
                           "statistics": enc(stats), "warm_started": bool(sol.warm_started),
                           "warnings": [{"code": w.code, "message": w.message, "devices": list(w.devices)} for w in sol.warnings],
                           "violations": [[v.device, int(v.index), int(v.slot), v.reason] for v in check_plan(problem, outcome.plan, task.space, task.search)],
                           "appliance_start_slots": {aid: enc(outcome.plan.appliance_starts[i]) for i, aid in enumerate(task.appliance_ids)}}
    finally:
        DeviceSearch.solve, DeviceSearch._search_from = orig_solve, orig_from
    return doc


def main():
    build_cases()
    out_dir = Path(sys.argv[1])
    names = [a for a in sys.argv[2:] if not a.startswith("--")]
    if "--list" in sys.argv:
        for n, s in CASES.items():
            print(n, "|", ",".join(s["tags"]), "|", s["desc"])
        return
    names = names or list(CASES)
    out_dir.mkdir(parents=True, exist_ok=True)
    for n in names:
        doc = run_case(n)
        text = json.dumps(doc, separators=(",", ":"), allow_nan=False)
        tmp = out_dir / f".{n}.tmp"
        tmp.write_text(text + "\n")
        tmp.replace(out_dir / f"{n}.json")
        print(n, len(text), "ERROR " + doc["error"]["message"][:100] if "error" in doc else "ok", flush=True)


main()
