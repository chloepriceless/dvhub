#!/usr/bin/env python3
"""NumPy-/Endwert-Referenzen für tests/numpy_parity.rs (Mac-venv mit rc3-uv.lock, NumPy 2.4.6).

1. ``parity/fixtures/numpy/argsort_quantile.json``: prüft die vorhandenen Fälle (quicksort-Reihenfolge,
   Quantile, Median) gegen das laufende NumPy und ergänzt je Fall ``order_stable``
   (``np.argsort(v, kind="stable")``, seit #1518 die Sortierung der Endwertkurve).
2. ``parity/fixtures/numpy/terminal_value_curve.json``: ``build_terminal_value_curve`` der Referenz
   (``terminalvalue.py``) auf Fenstern mit vielen gleichen Preisen, die Akkugrenze schneidet mitten in
   gleich teure Slots – genau dort entscheidet die Sortierart über die Kurve. Gleitkomma als Bitmuster.

Aufruf (über ``parity/numpy/run_reference.sh``):
    HOME=$(mktemp -d) PYTHONPATH=<ref>/src $EOS_VENV/bin/python -I dump_reference.py
(-I: das Skript setzt sys.path selbst aus PYTHONPATH, siehe unten.)
"""

import json
import os
import random
import struct
import sys

for p in reversed([x for x in os.environ.get("PYTHONPATH", "").split(os.pathsep) if x]):
    sys.path.insert(0, p)

import numpy as np  # noqa: E402

from akkudoktoreos.optimization.genetic.terminalvalue import build_terminal_value_curve  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
FIX = os.path.normpath(os.path.join(HERE, "..", "fixtures", "numpy"))


def bits(x: float) -> str:
    return struct.pack(">d", float(x)).hex()


def argsort_fixture() -> None:
    path = os.path.join(FIX, "argsort_quantile.json")
    data = json.load(open(path))
    assert data["numpy"] == np.__version__, (data["numpy"], np.__version__)
    for c in data["cases"]:
        v = np.asarray(c["v"], dtype=float)
        assert [int(i) for i in np.argsort(v)] == c["order"], "quicksort-Reihenfolge weicht ab"
        qs = [float(np.quantile(v, q)) for q in (0.05, 0.25, 0.5, 0.7, 0.9, 0.95)]
        assert [bits(x) for x in qs] == [bits(x) for x in c["q"]], "Quantil weicht ab"
        assert bits(np.median(v)) == bits(c["median"]), "Median weicht ab"
        c["order_stable"] = [int(i) for i in np.argsort(v, kind="stable")]
    with open(path, "w") as f:
        json.dump(data, f, separators=(",", ":"))


def curve_fixture() -> None:
    rng = random.Random(1518)
    cases = []
    for k in range(120):
        n = rng.choice([4, 8, 16, 24, 48, 96, 192])
        levels = [round(rng.uniform(0.05, 0.45) / 1000, 7) for _ in range(rng.choice([1, 2, 3, 5]))]
        if k % 7 == 0:
            levels.append(0.0)  # -0.0 nach der Negation: Gleichstand mit +0.0
        prices = [rng.choice(levels) for _ in range(n)]
        load = [round(rng.uniform(0, 900), 3) for _ in range(n)]
        pv = [round(rng.uniform(0, 600), 3) if rng.random() < 0.4 else 0.0 for _ in range(n)]
        feed = [round(rng.uniform(-0.02, 0.12) / 1000, 7) for _ in range(n)]
        residual = sum(max(a - b, 0.0) for a, b in zip(load, pv))
        # Akkugrenze meist mitten in der Restlast, damit der Schnitt einen Gleichstand trifft.
        frac = rng.choice([0.13, 0.37, 0.5, 0.81, 1.3])
        max_energy = round(max(residual * frac, 1.0), 3)
        lcos = rng.choice([0.0, 0.036, 0.08])
        eff = rng.choice([1.0, 0.906, 0.95])
        export = k % 3 == 0
        curve = build_terminal_value_curve(
            prices_euro_per_wh=np.asarray(prices, dtype=float),
            load_wh=np.asarray(load, dtype=float),
            pv_wh=np.asarray(pv, dtype=float),
            feed_in_euro_per_wh=np.asarray(feed, dtype=float),
            max_energy_wh=max_energy,
            lcos_euro_per_kwh=lcos,
            dc_to_ac_efficiency=eff,
            grid_export_allowed=export,
        )
        neg = -np.asarray(prices, dtype=float)
        cases.append({
            "prices": prices, "load": load, "pv": pv, "feed_in": feed, "max_energy_wh": max_energy,
            "lcos": lcos, "dc_to_ac_efficiency": eff, "grid_export_allowed": export,
            "ties_matter": [int(i) for i in np.argsort(neg, kind="stable")] != [int(i) for i in np.argsort(neg)],
            "energy_wh": [bits(x) for x in curve.energy_wh],
            "value_euro": [bits(x) for x in curve.value_euro],
            "marginal_euro_per_kwh": [bits(x) for x in curve.marginal_euro_per_kwh],
            "residual_energy_wh": bits(curve.residual_energy_wh),
            "window_slots": int(curve.window_slots),
        })
    out = {"numpy": np.__version__, "source": "terminalvalue.build_terminal_value_curve", "cases": cases}
    with open(os.path.join(FIX, "terminal_value_curve.json"), "w") as f:
        json.dump(out, f, separators=(",", ":"))
    print("Endwert-Fälle", len(cases), "davon quicksort != stabil:", sum(c["ties_matter"] for c in cases))


if __name__ == "__main__":
    argsort_fixture()
    curve_fixture()
