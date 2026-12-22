#!/usr/bin/env python3
"""Ende-zu-Ende-Referenz: ein DVhub-Auftrag (Job-JSON) durch ein echtes Python-EOS samt GA.

Wie parity/request/dump_reference.py (frisches EOS im Prozess, echte FastAPI-App, Aufrufe wie
der Rechendienst), aber der GA läuft wirklich – mit festem Seed (PUT
optimization/genetic/seed). Danach GET /v1/energy-management/plan und …/solution.
Ausgabe: {"optimize": …, "plan": …, "solution": …, "status": …, "elapsed_s": …}.

    python dump_e2e.py JOB.json --now 2026-11-10T14:39:42.537Z --seed 7 --out REF.json
Läuft im schlanken Python-Image (linux/arm64, rc3-Abhängigkeiten) über run_e2e.sh.
"""

import argparse
import json
import os
import tempfile
import time
from datetime import datetime, timezone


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
    ap.add_argument("--now", required=True)
    ap.add_argument("--seed", type=int, required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    job = json.load(open(args.job, encoding="utf-8"))
    cfg = job.get("config") or []
    pairs = list(cfg.items()) if isinstance(cfg, dict) else [tuple(p) for p in cfg]
    pairs.append(("optimization/genetic/seed", args.seed))
    pairs.append(("optimization/genetic/workers", 1))
    tz = next((v for p, v in pairs if p == "general/timezone_override"), "Europe/Berlin")
    os.environ["TZ"] = tz
    time.tzset()
    now = datetime.fromisoformat(args.now.replace("Z", "+00:00"))
    work = tempfile.mkdtemp(prefix="eos-e2e-")
    for sub in ("config", "data", "cache", "output", "home"):
        os.makedirs(os.path.join(work, sub), exist_ok=True)
    os.environ.update({
        "HOME": os.path.join(work, "home"), "EOS_DIR": work,
        "EOS_CONFIG_DIR": os.path.join(work, "config"), "EOS_DATA_DIR": os.path.join(work, "data"),
        "EOS_CACHE_DIR": os.path.join(work, "cache"), "EOS_OUTPUT_DIR": os.path.join(work, "output"),
        "EOS_SERVER__STARTUP_EOSDASH": "false", "EOS_LOGGING__CONSOLE_LEVEL": "ERROR",
    })
    import time_machine

    trav = time_machine.travel(now, tick=False)
    trav.start()
    from fastapi.testclient import TestClient

    from akkudoktoreos.core import coreabc
    from akkudoktoreos.server import eos as server

    setup_server_config(server, coreabc.get_config(init=True))
    coreabc.singletons_init()
    client = TestClient(server.app, raise_server_exceptions=False)
    status = {"puts": [], "imports": [], "measurements": []}
    for path, value in pairs:
        r = client.put(f"/v1/config/{path}", json=value)
        status["puts"].append([path, r.status_code])
    for provider, frame in (job.get("predictions") or {}).items():
        r = client.put(f"/v1/prediction/import/{provider}", params={"force_enable": "true"}, json=frame)
        status["imports"].append([provider, r.status_code])
    for m in job.get("measurements") or []:
        r = client.put("/v1/measurement/value", params={"datetime": m["datetime"], "key": m["key"], "value": str(m["value"])})
        status["measurements"].append([m["key"], r.status_code])
    t0 = time.perf_counter()
    r = client.post("/v1/optimize", json=job.get("optimize") or {})
    el = time.perf_counter() - t0
    out = {"status": status, "optimize_status": r.status_code, "elapsed_s": el}
    out["optimize"] = r.json() if r.status_code == 200 else r.text[:2000]
    p = client.get("/v1/energy-management/plan")
    s = client.get("/v1/energy-management/optimization/solution")
    out["plan"] = p.json() if p.status_code == 200 else None
    out["solution"] = s.json() if s.status_code == 200 else None
    trav.stop()
    json.dump(out, open(args.out, "w"))
    print(json.dumps({"job": os.path.basename(args.job), "status": r.status_code, "el_s": round(el, 2)}))


if __name__ == "__main__":
    main()
