#!/usr/bin/env python3
"""Python-Referenz für die Paritäts-Suite P1/P2 von eos-genetic.

Rechnet einen GENETIC-Einzelplan auf echten Prod-Daten (Eingaben wie
eos-bench/gridlimit/glplan_up.py) mit dem Referenz-EOS (P4: Zweig dvhub/rc3-plus-eigene, Commit
siehe <out>/REFERENCE.json) und schreibt nach --out/<name>/:

  params.json   GeneticOptimizationParameters (model_dump, Eingang des Laufs)
  run.json      Laufkonfiguration (genetic settings, prediction.hours, Direktvermarktung,
                Zeitzone, Start-/Beobachtungszeitpunkt, Generationen/Individuen)
  p1.jsonl      P1: bewertete Genome des echten Laufs (jede k-te Bewertung) + Zufallsgenome,
                je Genom ein/aus, Fitness als Bitmuster, extra_data
  result.json   P2: fitness_history, bestes Genom, Steuerreihen, Summen, Endwert; dazu
                `peak_shaving_wh` (D, nur mit Netzbezugsgrenze) und `diag` (wie oft D und die
                Slot-0-Teilung im Lauf gegriffen haben – Beleg, dass ein Fall sie abdeckt)

Läuft im schlanken Python-Image (linux/arm64) mit den rc3-Abhängigkeiten – siehe run_reference.sh.
E-Auto-Optionen (E und Randfälle): --ev-soc-value-steps "80:0.25,100:0.1" (``empty`` = leere Liste,
``none`` = null), --ev-initial-soc / --ev-min-soc überschreiben die Werte aus den Sessions.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
import random
import struct
import sys
import time
from pathlib import Path

BENCH = Path(os.environ.get("EOS_BENCH", "/bench"))
sys.path.insert(0, str(BENCH / "gridlimit"))
sys.path.insert(0, str(BENCH / "year2026"))
import glplan_up as gl  # noqa: E402
import numpy as np  # noqa: E402
import yloop  # noqa: E402


def nan_to_null(v):
    if isinstance(v, float) and v != v:
        return None
    if isinstance(v, dict):
        return {k: nan_to_null(x) for k, x in v.items()}
    if isinstance(v, list):
        return [nan_to_null(x) for x in v]
    return v


def fbits(x: float) -> str:
    return struct.pack(">d", float(x)).hex()


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--at", required=True)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--limit-w", default="none")
    ap.add_argument("--gens", type=int, default=200)
    ap.add_argument("--individuals", type=int, default=300)
    ap.add_argument("--no-ev", action="store_true")
    ap.add_argument("--dm", action="store_true", help="Direktvermarktung an (DC-/Exportzustände)")
    ap.add_argument("--appliance", action="store_true", help="Spülmaschine 2 kWh/3 h mit Frist")
    ap.add_argument("--terminal", default="AUTO", choices=["AUTO", "FIXED"])
    ap.add_argument("--tail-h", type=int, default=gl.TAIL_H)
    ap.add_argument("--cache", default="3000", help="fitness_cache_max_entries (none/0/N)")
    ap.add_argument("--interval", type=int, default=900)
    ap.add_argument("--sample-every", type=int, default=50)
    ap.add_argument("--random", type=int, default=200)
    ap.add_argument("--warm", default=None, help="result.json eines früheren Laufs als Warmstart")
    ap.add_argument("--extend-price", type=int, default=0,
                    help="Importpreis um N Werte verlängern (ungleich lange Reihen wie bei Providern)")
    ap.add_argument("--fit-nan-from", type=int, default=None,
                    help="Einspeisereihe ab diesem Index NaN (im params.json als null)")
    ap.add_argument("--ev-soc-value-steps", default=None,
                    help="E: Wertstufen 'soc:betrag,soc:betrag' (€/kWh), 'empty' = [], 'none' = null")
    ap.add_argument("--ev-initial-soc", type=int, default=None, help="E-Auto-SoC jetzt (überschreibt Session)")
    ap.add_argument("--ev-min-soc", type=int, default=None, help="E-Auto-Ziel-SoC (überschreibt Session)")
    # A (#1532): Frist, Max-Dauer und Ladebeginn überschreiben (ISO-Zeitpunkt oder 'none').
    ap.add_argument("--ev-deadline", default=None, help="min_soc_deadline_datetime (ISO) oder 'none'")
    ap.add_argument("--ev-max-duration-h", type=float, default=None, help="min_soc_max_duration_h [h]")
    ap.add_argument("--ev-charge-start", default=None, help="charge_start_datetime (ISO) oder 'none'")
    ap.add_argument("--name", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    sys.argv = sys.argv[:1]
    out = Path(args.out) / args.name
    out.mkdir(parents=True, exist_ok=True)

    limit_w = None if args.limit_w.lower() in ("none", "null", "") else float(args.limit_w)
    data = yloop.Data(BENCH / "gridlimit/data/year_grid.json")
    sessions = [] if args.no_ev else yloop.load_sessions(BENCH / "gridlimit/data/ev_sessions_home.json")
    t = yloop.local(args.at)
    midnight = t.replace(hour=0, minute=0, second=0, microsecond=0)
    slot = args.interval
    off = int((t - midnight).total_seconds() // gl.SLOT)
    n = off + gl.PRED_H * 4
    i_mid = data.idx(midnight)
    spot, imp_ct, fit_ct, n_real = gl.price_arrays(data, t, n, midnight)
    pv = data.pv[i_mid:i_mid + n].copy()
    load = data.base[i_mid:i_mid + n].copy()
    h_real = max(1, math.floor(((n_real - off) * gl.SLOT - gl.SLOT) / 3600))
    hours = max(1, min(h_real, gl.CTRL_MAX_H, gl.PRED_H - gl.MIN_TAIL_H))
    t_ctrl_end = t + dt.timedelta(hours=hours)
    ev = None
    ses = next((s for s in sessions if s["arrive"] <= t < s["depart"]), None)
    if ses is not None:
        ia, it = data.idx(ses["arrive"]), data.idx(t)
        done_wh = float(np.nansum(data.ev_ac[ia:it])) if it > ia else 0.0
        soc_now = min(100.0, ses["soc0"] + done_wh * gl.EV_BASE["charging_efficiency"] / gl.EV_BASE["capacity_wh"] * 100)
        ev = dict(gl.EV_BASE, initial_soc_percentage=int(round(soc_now)), min_soc_percentage=ses["target"],
                  min_soc_deadline_datetime=ses["depart"].isoformat(), charge_start_datetime=None)
    else:
        nxt = next((s for s in sessions if t < s["arrive"] < t_ctrl_end), None)
        if nxt is not None:
            ev = dict(gl.EV_BASE, initial_soc_percentage=int(round(nxt["soc0"])), min_soc_percentage=nxt["target"],
                      min_soc_deadline_datetime=nxt["depart"].isoformat(),
                      charge_start_datetime=nxt["arrive"].isoformat())
    if ev is not None:
        if args.ev_initial_soc is not None:
            ev["initial_soc_percentage"] = args.ev_initial_soc
        if args.ev_min_soc is not None:
            ev["min_soc_percentage"] = args.ev_min_soc
        for key, value in (("min_soc_deadline_datetime", args.ev_deadline),
                           ("charge_start_datetime", args.ev_charge_start)):
            if value is not None:
                ev[key] = None if value.strip().lower() == "none" else value
        if args.ev_max_duration_h is not None:
            ev["min_soc_max_duration_h"] = args.ev_max_duration_h
        if args.ev_soc_value_steps is not None:
            spec = args.ev_soc_value_steps.strip().lower()
            if spec == "none":
                ev["soc_value_steps"] = None
            elif spec == "empty":
                ev["soc_value_steps"] = []
            else:
                ev["soc_value_steps"] = [[float(a), float(b)] for a, b in (x.split(":") for x in spec.split(","))]
    elif any(v is not None for v in (args.ev_soc_value_steps, args.ev_initial_soc, args.ev_min_soc,
                                     args.ev_deadline, args.ev_max_duration_h, args.ev_charge_start)):
        raise SystemExit("E-Auto-Option ohne E-Auto-Session zu diesem Zeitpunkt")
    soc, _ = data.soc_actual(data.idx(t))
    inverter = dict(gl.INVERTER)
    if limit_w is not None:
        inverter["max_grid_import_power_w"] = limit_w
    appliances = None
    if args.appliance:
        appliances = [{
            "device_id": "dishwasher1", "consumption_wh": 2000, "duration_h": 3,
            "earliest_start_datetime": (t + dt.timedelta(hours=1)).isoformat(),
            "deadline_datetime": (t + dt.timedelta(hours=min(hours, 20))).isoformat(),
        }]

    gl.setup_env(args.seed)
    import time_machine
    from akkudoktoreos.core.coreabc import get_config, get_ems
    from akkudoktoreos.optimization.genetic import genetic as gmod
    from akkudoktoreos.optimization.genetic.genetic import GeneticOptimization
    from akkudoktoreos.optimization.genetic.geneticparams import GeneticOptimizationParameters
    from akkudoktoreos.utils.datetimeutil import to_datetime

    try:
        config = get_config()
    except RuntimeError:
        config = get_config(init=True)
    try:
        ems = get_ems()
    except RuntimeError:
        ems = get_ems(init=True)
    g = config.optimization.genetic
    g.workers = 1
    g.tail_horizon_hours = args.tail_h
    g.terminal_value_mode = args.terminal
    g.fitness_cache_max_entries = None if args.cache.lower() == "none" else int(args.cache)
    g.interval_sec = slot
    config.feedintariff.direct_marketing_enabled = bool(args.dm)
    config.optimization.self_consumption_interpolator = "numpy"
    config.prediction.hours = gl.PRED_H
    g.horizon_hours = int(hours)

    captured: list[dict] = []
    counter = {"n": 0}
    original = GeneticOptimization._evaluate_uncached

    def capture(self, individual, parameters, start_hour, worst_case):
        before = [int(v) for v in individual]
        fitness = original(self, individual, parameters, start_hour, worst_case)
        counter["n"] += 1
        if counter["n"] <= 20 or counter["n"] % args.sample_every == 0:
            extra = getattr(individual, "extra_data", None)
            captured.append({"src": "run", "k": counter["n"], "in": before, "out": [int(v) for v in individual],
                             "fitness": fbits(fitness[0]),
                             "extra": None if extra is None else [fbits(x) for x in extra]})
        return fitness

    GeneticOptimization._evaluate_uncached = capture

    # Belege für D und B4: Simulationen mit Spitzenkappung (peak_shaving_wh_per_hour > 0) und
    # Aufrufe der Slot-0-Teilung (E-Auto lädt nur im Rest von Slot 0).
    # Dazu (nur Beobachtung, rechnet nichts anders): geteilte Slot 0 mit DC-Erlaubnis 0 im Plan
    # (`split_dc_zero`) und davon die, in denen nur ein Teil sie neutral fand (`split_dc_mixed`, die
    # rc3-Regel „nur wenn jeder Teil neutral“); Simulationen, in denen die Grenze E-Auto-Laden senkte
    # (`ev_limit_sims`).
    diag = {"simulations": 0, "peak_shaving_sims": 0, "peak_shaving_wh_max": 0.0, "split_slot0_calls": 0,
            "split_dc_zero": 0, "split_dc_mixed": 0, "ev_limit_sims": 0}
    original_simulate = gmod.GeneticSimulation.simulate
    original_split = gmod._split_ev_slot_energy

    def simulate_counted(self, *a, **kw):
        out = original_simulate(self, *a, **kw)
        diag["simulations"] += 1
        ps = out.get("peak_shaving_wh_per_hour") if isinstance(out, dict) else None
        if ps is not None and len(ps) and float(np.nanmax(ps)) > 0.0:
            diag["peak_shaving_sims"] += 1
            diag["peak_shaving_wh_max"] = max(diag["peak_shaving_wh_max"], float(np.nanmax(ps)))
        if isinstance(out, dict) and out.get("ev_grid_limited_charge_factors"):
            diag["ev_limit_sims"] += 1
        return out

    def split_counted(*a, **kw):
        diag["split_slot0_calls"] += 1
        inverter, battery, hour = a[0], a[1], a[2]
        if battery is None or battery.charge_array[hour] != 0:
            return original_split(*a, **kw)
        diag["split_dc_zero"] += 1
        flips = []
        class_process = type(inverter).process_energy

        def process_observed(*pa, **pk):
            before = battery.charge_array[hour]
            flows = class_process(inverter, *pa, **pk)
            flips.append(battery.charge_array[hour] != before)
            return flows

        inverter.process_energy = process_observed
        try:
            return original_split(*a, **kw)
        finally:
            del inverter.process_energy
            if any(flips) and not all(flips):
                diag["split_dc_mixed"] += 1

    gmod.GeneticSimulation.simulate = simulate_counted
    gmod._split_ev_slot_energy = split_counted

    trav = time_machine.travel(t + dt.timedelta(seconds=2), tick=False)
    trav.start()
    try:
        ems.set_start_datetime(to_datetime(t.isoformat()))
        imp_list = [float(x) / 1e5 for x in imp_ct]
        imp_list += [imp_list[-1]] * args.extend_price
        fit_list = [float(x) / 1e5 for x in fit_ct]
        if args.fit_nan_from is not None:
            fit_list[args.fit_nan_from:] = [float("nan")] * (len(fit_list) - args.fit_nan_from)
        raw = {
            "ems": {"pv_prognose_wh": [float(x) for x in pv],
                    "strompreis_euro_pro_wh": imp_list,
                    "einspeiseverguetung_euro_pro_wh": fit_list,
                    "preis_euro_pro_wh_akku": 0.0, "gesamtlast": [float(x) for x in load]},
            "pv_akku": dict(gl.BATTERY, initial_soc_percentage=int(round(soc))),
            "inverter": inverter, "eauto": ev, "home_appliances": appliances, "temperature_forecast": None,
            "start_solution": None, "forecast_interval_seconds": gl.SLOT,
        }
        if args.warm:
            w = json.loads(Path(args.warm).read_text())
            raw["start_solution"] = [float(v) for v in w["start_solution"]]
            raw["start_solution_datetime"] = w["start_solution_datetime"]
        params = GeneticOptimizationParameters(**raw)
        start_dt = ems.start_datetime
        obs_dt = ems.observation_datetime
        run = {
            "genetic": g.model_dump(mode="json"),
            "prediction_hours": config.prediction.hours,
            "direct_marketing_enabled": bool(config.feedintariff.direct_marketing_enabled),
            "timezone": str(config.general.timezone),
            "start_datetime": start_dt.isoformat(),
            "observation_datetime": obs_dt.isoformat(),
            "seed": args.seed, "generations": args.gens, "individuals": args.individuals,
            "fallback_battery_charge_rates": None, "fallback_battery_grid_export_rates": None,
            "fallback_ev_charge_rates": None,
        }
        devs = config.devices
        if devs.batteries:
            b0 = next(iter(devs.batteries.values()))
            run["fallback_battery_charge_rates"] = b0.charge_rates
            run["fallback_battery_grid_export_rates"] = b0.grid_export_rates
        if devs.electric_vehicles:
            e0 = next(iter(devs.electric_vehicles.values()))
            run["fallback_ev_charge_rates"] = e0.charge_rates
        # NaN als null (JSON kennt kein NaN; eos-genetic liest null in Zahlenreihen als NaN).
        (out / "params.json").write_text(json.dumps(nan_to_null(params.model_dump(mode="json")), allow_nan=False))
        (out / "run.json").write_text(json.dumps(run, indent=1))
        opt = GeneticOptimization(fixed_seed=args.seed)
        t0 = time.perf_counter()
        sol = opt.optimize_ems(parameters=params, start_hour=start_dt.hour, ngen=args.gens,
                               individuals=args.individuals)
        el = time.perf_counter() - t0
        # P1: Zufallsgenome nach dem Lauf (gleicher Optimiererzustand)
        rnd = random.Random(1000 + args.seed)
        total_states = opt._battery_state_layout().total_states
        ce = opt.control_end_slot
        for k in range(args.random):
            genome = [rnd.randint(0, total_states - 1) for _ in range(ce)]
            if opt.optimize_ev:
                genome += [rnd.randint(0, len(opt.ev_possible_charge_values) - 1) for _ in range(ce)]
            for gene in opt.appliance_layout.genes:
                genome.append(rnd.randint(0, len(gene.allowed_start_slots) - 1))
            ind = gmod.creator.Individual(genome)
            before = list(genome)
            fitness = original(opt, ind, params, 0, False)
            extra = getattr(ind, "extra_data", None)
            captured.append({"src": "random", "k": k, "in": before, "out": [int(v) for v in ind],
                             "fitness": fbits(fitness[0]),
                             "extra": None if extra is None else [fbits(x) for x in extra]})
    finally:
        trav.stop()
        GeneticOptimization._evaluate_uncached = original
        gmod.GeneticSimulation.simulate = original_simulate
        gmod._split_ev_slot_energy = original_split

    with open(out / "p1.jsonl", "w") as f:
        for c in captured:
            f.write(json.dumps(c) + "\n")
    r = sol.result
    tv = sol.terminal_value
    res = {
        "elapsed_s": el, "evaluations": counter["n"],
        "fitness_history": sol.fitness_history,
        "start_solution": [int(v) for v in sol.start_solution],
        "start_solution_datetime": sol.start_solution_datetime.isoformat(),
        "ac_charge": [fbits(v) for v in sol.ac_charge],
        "dc_charge": [fbits(v) for v in sol.dc_charge],
        "discharge_allowed": [fbits(v) for v in sol.discharge_allowed],
        "battery_grid_export_factor": [fbits(v) for v in sol.battery_grid_export_factor],
        "ev_charge_hours_float": None if sol.ev_charge_hours_float is None else [fbits(v) for v in sol.ev_charge_hours_float],
        "total_costs": fbits(r.total_costs), "total_revenue": fbits(r.total_revenue),
        "total_balance": fbits(r.total_balance), "total_losses": fbits(r.total_losses),
        "grid_consumption_wh": [fbits(v) for v in r.grid_consumption_wh_per_hour],
        "battery_soc": [fbits(v) for v in r.battery_soc_per_hour],
        "tv_mode": tv.mode if tv else None,
        "tv_credited": None if tv is None else fbits(tv.credited_euro),
        "tv_battery_wh": None if tv is None else fbits(tv.battery_energy_wh),
        # Tail-Plan (TailValueCurve.diagnostic_plan): Floats bitgenau, Ganzzahlen/Texte wie geliefert.
        "tail_plan": None if tv is None else [
            {k: (fbits(v) if isinstance(v, float) else v) for k, v in s.model_dump().items()}
            for s in (tv.tail_plan or [])
        ],
        "extra_data": {k: [fbits(x) for x in v] for k, v in sol.extra_data.items()},
        "appliance_starts": {k: [d.isoformat() for d in v] for k, v in (sol.appliance_starts or {}).items()},
        "net_euro": r.total_balance - (tv.credited_euro if tv is not None else 0.0),
        "peak_shaving_wh": None if getattr(r, "peak_shaving_wh_per_hour", None) is None
        else [fbits(v) for v in r.peak_shaving_wh_per_hour],
        "diag": diag,
        "ru_maxrss_kb": __import__("resource").getrusage(__import__("resource").RUSAGE_SELF).ru_maxrss,
    }
    (out / "result.json").write_text(json.dumps(res))
    print(json.dumps({"name": args.name, "el_s": round(el, 2), "evals": counter["n"], "captured": len(captured),
                      "best": sol.fitness_history["min"][-1], "diag": diag}))


if __name__ == "__main__":
    main()
