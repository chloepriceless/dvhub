#!/usr/bin/env python3
"""Python-Referenz für alle Fälle aus cases.json rechnen (parallel, ein Prozess je Fall).

    python3 parity/request/run_reference.py [fall …]

Voll-Ausgabe nach $P4_DATA/request/refs/ (je Referenz getrennt), gekürzte Referenz (<fall>.ref.json, ohne die doppelten
Klartext-Parameter) nach parity/fixtures/request/.
Umgebung (siehe parity/p4env.sh): Referenzquelle EOS_REF_SRC (Standard: Schnappschuss des Commits
EOS_REF_COMMIT aus ~/Projects/eos-rc3-plus-eigene), Mac-venv EOS_VENV (~/.cache/eos-venv-p4-rc3, nie eine
Arbeitsbereichs-.venv, nie `uv run`), time-machine EOS_PYDEPS_MAC. Jeder Lauf mit eigenem HOME (mktemp).
fixtures/request/REFERENCE.json nennt die Referenz der Fixtures: ein Teil-Lauf (mit Fallnamen) bricht ab, wenn
sie nicht die aktuelle ist; der Stempel wird erst nach einem fehlerfreien Lauf geschrieben.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
FIX = os.path.normpath(os.path.join(HERE, "..", "fixtures", "request"))
P4ENV = os.path.normpath(os.path.join(HERE, "..", "p4env.sh"))


def p4env():
    out = subprocess.run([P4ENV, "--show"], check=True, capture_output=True, text=True).stdout
    return dict(line.split("=", 1) for line in out.splitlines() if "=" in line)


ENV = p4env()
SRC = ENV["EOS_REF_SRC"]
PY = os.path.join(ENV["EOS_VENV"], "bin", "python")
PYDEPS = ENV["EOS_PYDEPS_MAC"]
FULL = os.path.join(ENV["P4_DATA"], "request", "refs")


def run(case):
    name = case["name"]
    job = os.path.join(FIX, f"{name}.job.json")
    full = os.path.join(FULL, f"{name}.ref.json")
    cmd = [PY, os.path.join(HERE, "dump_reference.py"), job, "--now", case["now"], "--out", full]
    home = tempfile.mkdtemp(prefix="eos-req-home-")
    if case.get("last_solution"):
        path = os.path.join(home, "last_solution.json")
        with open(path, "w") as f:
            json.dump(case["last_solution"], f)
        cmd += ["--last-solution", path]
    env = dict(os.environ, PYTHONPATH=os.pathsep.join([SRC, PYDEPS]), HOME=home, PYTHONNOUSERSITE="1",
               PYTHONDONTWRITEBYTECODE="1")
    env.pop("VIRTUAL_ENV", None)
    try:
        r = subprocess.run(cmd, env=env, capture_output=True, text=True, cwd=home)
    finally:
        shutil.rmtree(home, ignore_errors=True)
    if r.returncode != 0:
        return name, "FEHLER: " + r.stderr[-2000:]
    ref = json.load(open(full))
    ref.pop("params", None)
    with open(os.path.join(FIX, f"{name}.ref.json"), "w") as f:
        json.dump(ref, f, separators=(",", ":"))
    return name, f"optimize={ref['optimize_status']} error={ref['error']}"


def main():
    os.makedirs(FULL, exist_ok=True)
    stamp = subprocess.run([P4ENV, "--stamp-mac"], check=True, capture_output=True, text=True).stdout.strip()
    stamp_path = os.path.join(FIX, "REFERENCE.json")
    old = open(stamp_path).read().strip() if os.path.exists(stamp_path) else None
    partial = len(sys.argv) > 1
    if partial and old != stamp:
        sys.exit(f"Teil-Lauf gegen eine andere Referenz als die Fixtures (oder ein Voll-Lauf brach ab):\n"
                 f"  vorhanden: {old}\n  jetzt:     {stamp}\nalle Fälle neu rechnen.")
    if not partial:  # bis zum Erfolg als unvollständig markiert
        with open(stamp_path, "w") as f:
            f.write('{"unvollstaendig": true, "ziel": %s}\n' % stamp)
    cases = json.load(open(os.path.join(FIX, "cases.json")))
    if partial:
        cases = [c for c in cases if c["name"] in sys.argv[1:]]
    failed = []
    with ThreadPoolExecutor(max_workers=int(os.environ.get("JOBS", "6"))) as ex:
        for name, msg in ex.map(run, cases):
            print(f"{name}: {msg}")
            if msg.startswith("FEHLER"):
                failed.append(name)
    if failed:
        sys.exit(f"fehlgeschlagen: {failed} (Stempel nicht geschrieben)")
    with open(stamp_path, "w") as f:
        f.write(stamp + "\n")


if __name__ == "__main__":
    main()
