#!/usr/bin/env python3
"""Referenz der Eingabeschicht: ein Auftrag (Job-JSON) durch ein echtes Python-EOS.

Baut in DIESEM Prozess ein frisches EOS auf (eigenes Temp-Verzeichnis), spielt den Auftrag
genau wie der Rechendienst über die echte FastAPI-App ein (PUT /v1/config/<pfad>,
PUT /v1/prediction/import/<Provider>?force_enable=true, PUT /v1/measurement/value) und ruft
POST /v1/optimize. Der GA läuft NICHT: `GeneticOptimization.optimize_ems` ist ersetzt und hält
nur die fertigen `GeneticOptimizationParameters` fest. „Jetzt“ kommt von time_machine.

Ausgabe (JSON): Statuscodes aller Aufrufe, Fehler von resolve(), die Parameter
(`model_dump(mode="json")` und dieselbe Struktur mit Gleitkommazahlen als Bitmuster),
Laufwerte (Start/Beobachtung, wirksame GENETIC-Einstellungen, prediction.hours,
Direktvermarktung, Zeitzone, Generationen, Seed, Rückfall-Laderaten) und die
Konfigurationsabschnitte, die `effective_config()` nachbilden soll.

Aufruf (eine Referenz je Prozess, EOS hält Singletons) über run_reference.py, dort mit der
Referenzquelle und der Mac-venv aus parity/p4env.sh und eigenem HOME je Lauf:
    PYTHONPATH=<ref>/src:<time-machine> <venv>/bin/python dump_reference.py JOB.json \
        --now 2026-11-10T12:07:31.250+01:00 [--last-solution LAST.json] [--out REF.json]
"""

import argparse
import json
import math
import os
import struct
import sys
import tempfile
import time
from datetime import datetime, timezone


def job_timezone(config_pairs):
    tz = None
    for path, value in config_pairs:
        if path.strip("/") == "general/timezone_override":
            tz = value
        elif path.strip("/") == "general" and isinstance(value, dict) and "timezone_override" in value:
            tz = value["timezone_override"]
    return tz if isinstance(tz, str) and tz else "Europe/Berlin"


def config_pairs_of(job):
    cfg = job.get("config")
    if cfg is None:
        return []
    if isinstance(cfg, dict):
        return list(cfg.items())
    return [tuple(p) for p in cfg]


def bits(x):
    return "0x%016x" % struct.unpack("<Q", struct.pack("<d", float(x)))[0]


def typed(value):
    """Python-Wert → JSON mit Typkennung: Gleitkomma als Bitmuster, Zeitpunkte als ISO."""
    import numpy as np
    import pendulum

    if value is None or isinstance(value, bool) or isinstance(value, str):
        return value
    if isinstance(value, (int, np.integer)) and not isinstance(value, bool):
        return int(value)
    if isinstance(value, (float, np.floating)):
        return {"f": bits(value)}
    if isinstance(value, (pendulum.DateTime, datetime)):
        return {"dt": value.isoformat(), "ts": value.timestamp()}
    if isinstance(value, dict):
        return {str(k): typed(v) for k, v in value.items()}
    if isinstance(value, (list, tuple, np.ndarray)):
        return [typed(v) for v in list(value)]
    if hasattr(value, "value"):  # Enum
        return typed(value.value)
    return repr(value)


def setup_server_config(server, config_eos):
    """Server-Konfiguration wie beim Start: main hat dafür ``setup_eos_config``; rc3 macht dieselben
    Schritte direkt in ``run_eos()`` (Logging aus der Konfiguration, Host/Port-Vorgaben)."""
    if hasattr(server, "setup_eos_config"):
        server.setup_eos_config(config_eos)
        return
    server.logger.remove()
    server.logging_track_config(config_eos, "logging", None, None)
    config_eos.track_nested_value("/logging", server.logging_track_config)
    if config_eos.server.host is None:
        config_eos.set_nested_value("server/host", server.get_default_host())
    if config_eos.server.port is None:
        config_eos.set_nested_value("server/port", 8503)
    if config_eos.server.eosdash_host is None:
        config_eos.set_nested_value("server/eosdash_host", config_eos.server.host)
    if config_eos.server.eosdash_port is None:
        config_eos.set_nested_value("server/eosdash_port", config_eos.server.port + 1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("job")
    ap.add_argument("--now", required=True, help="ISO mit Offset oder Unix-ms")
    ap.add_argument("--last-solution", default=None)
    ap.add_argument("--out", default=None)
    args = ap.parse_args()

    with open(args.job, encoding="utf-8") as f:
        job = json.load(f)
    pairs = config_pairs_of(job)

    try:
        now_ms = int(args.now)
        now = datetime.fromtimestamp(now_ms / 1000, tz=timezone.utc)
    except ValueError:
        now = datetime.fromisoformat(args.now)
        now_ms = round(now.timestamp() * 1000)

    # Ortszeit des Prozesses = Lauf-Zeitzone (zeitzonenlose Eingaben gelten in EOS als Ortszeit).
    os.environ["TZ"] = job_timezone(pairs)
    time.tzset()
    work = tempfile.mkdtemp(prefix="eos-req-")
    for sub in ("config", "data", "cache", "output", "home"):
        os.makedirs(os.path.join(work, sub), exist_ok=True)
    os.environ.update(
        {
            "HOME": os.path.join(work, "home"),
            "EOS_DIR": work,
            "EOS_CONFIG_DIR": os.path.join(work, "config"),
            "EOS_DATA_DIR": os.path.join(work, "data"),
            "EOS_CACHE_DIR": os.path.join(work, "cache"),
            "EOS_OUTPUT_DIR": os.path.join(work, "output"),
            "EOS_SERVER__STARTUP_EOSDASH": "false",
            "EOS_LOGGING__CONSOLE_LEVEL": "ERROR",
        }
    )

    import time_machine

    traveller = time_machine.travel(now, tick=False)
    traveller.start()

    from fastapi.testclient import TestClient

    from akkudoktoreos.core import coreabc
    from akkudoktoreos.core.ems import EnergyManagement
    from akkudoktoreos.optimization.genetic import configrequest
    from akkudoktoreos.optimization.genetic import genetic as genetic_module
    from akkudoktoreos.server import eos as server

    setup_server_config(server, coreabc.get_config(init=True))
    coreabc.singletons_init()

    captured = {}
    original_resolve = configrequest.ConfigOptimizationRequest.resolve

    async def resolve_and_capture(self):
        try:
            return await original_resolve(self)
        except Exception as exc:  # noqa: BLE001
            captured["error"] = f"{type(exc).__name__}: {exc}"
            raise

    configrequest.ConfigOptimizationRequest.resolve = resolve_and_capture

    def fake_optimize_ems(self, parameters, start_hour=None, worst_case=False, ngen=None, individuals=None):
        captured["parameters"] = parameters
        captured["start_hour"] = start_hour
        captured["ngen"] = ngen
        captured["individuals"] = individuals
        captured["fixed_seed"] = getattr(self, "fixed_seed", None)
        raise RuntimeError("parity: parameters captured")

    genetic_module.GeneticOptimization.optimize_ems = fake_optimize_ems

    if args.last_solution:
        from types import SimpleNamespace

        from akkudoktoreos.optimization.genetic.geneticparams import GeneticOptimizationParameters

        with open(args.last_solution, encoding="utf-8") as f:
            last = json.load(f)
        EnergyManagement._genetic_solution = SimpleNamespace(
            start_solution=last.get("start_solution"),
            start_solution_datetime=GeneticOptimizationParameters.transform_start_solution_datetime(
                last.get("start_solution_datetime")
            ),
        )

    client = TestClient(server.app, raise_server_exceptions=False)
    out = {"now_ms": now_ms, "tz_env": os.environ["TZ"], "puts": [], "imports": [], "measurements": []}

    def detail(r):
        try:
            d = r.json()
        except Exception:  # noqa: BLE001
            return r.text[:500]
        if isinstance(d, dict):
            return str(d.get("detail") or d.get("title") or d)[:500]
        return str(d)[:500]

    for path, value in pairs:
        r = client.put(f"/v1/config/{path}", json=value)
        out["puts"].append({"path": path, "status": r.status_code, "detail": None if r.status_code < 300 else detail(r)})
    for provider, frame in (job.get("predictions") or {}).items():
        r = client.put(f"/v1/prediction/import/{provider}", params={"force_enable": "true"}, json=frame)
        out["imports"].append({"provider": provider, "status": r.status_code, "detail": None if r.status_code < 300 else detail(r)})
    for m in job.get("measurements") or []:
        r = client.put("/v1/measurement/value", params={"datetime": m["datetime"], "key": m["key"], "value": str(m["value"])})
        out["measurements"].append({"key": m["key"], "status": r.status_code, "detail": None if r.status_code < 300 else detail(r)})

    r = client.post("/v1/optimize", json=job.get("optimize") or {})
    out["optimize_status"] = r.status_code
    out["optimize_detail"] = detail(r)
    out["error"] = captured.get("error")

    config = coreabc.get_config()
    ems = coreabc.get_ems()
    out["run"] = {
        "start_datetime": typed(EnergyManagement._start_datetime),
        "observation_datetime": typed(EnergyManagement._observation_datetime),
        "genetic": typed(config.optimization.genetic.model_dump(mode="python")),
        "prediction_hours": config.prediction.hours,
        "direct_marketing_enabled": bool(config.feedintariff.direct_marketing_enabled),
        "timezone": config.general.timezone,
        "ngen": captured.get("ngen"),
        "individuals": captured.get("individuals"),
        "fixed_seed": captured.get("fixed_seed"),
        "start_hour": captured.get("start_hour"),
    }
    batteries = list((config.devices.batteries or {}).values())
    evs = list((config.devices.electric_vehicles or {}).values())
    out["run"]["fallback_battery_charge_rates"] = typed(batteries[0].charge_rates) if batteries else None
    out["run"]["fallback_battery_grid_export_rates"] = (
        typed(batteries[0].grid_export_rates) if batteries else None
    )
    out["run"]["fallback_ev_charge_rates"] = typed(evs[0].charge_rates) if evs else None

    params = captured.get("parameters")
    if params is not None:
        out["params"] = json.loads(params.model_dump_json())
        out["params_typed"] = typed(params.model_dump(mode="python"))
    else:
        out["params"] = None
        out["params_typed"] = None

    full = json.loads(config.model_dump_json())
    out["config"] = {
        k: full.get(k)
        for k in (
            "general",
            "devices",
            "optimization",
            "prediction",
            "measurement",
            "ems",
            "pvforecast",
            "load",
            "elecprice",
            "feedintariff",
        )
    }

    traveller.stop()
    text = json.dumps(out, indent=1, sort_keys=False, allow_nan=True, default=str)
    if args.out:
        with open(args.out, "w", encoding="utf-8") as f:
            f.write(text + "\n")
    else:
        sys.stdout.write(text + "\n")


if __name__ == "__main__":
    main()
