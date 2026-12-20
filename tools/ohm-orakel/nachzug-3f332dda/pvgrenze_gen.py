"""Sollwerte fuer die PV-Ladegrenze (EOS v0.4.2, #1692) aus den echten Python-Funktionen im Bild eos-main:3f332dda.

Schreibt <ziel>/pvgrenze.json (crates/eos-ohmrakel/src/search/testdata/pvgrenze.json). Aufbau je Fall wie suche.json
(problem, objective_settings, search_settings, search_space, runs), dazu:
  checks   - rohe Plaene mit Obergrenzen zwischen 0 und 1: check_plan, repair_plan, check_plan der Reparatur
  actions  - battery_actions fuer jeden Akku (Stufenzahl None und 2) auf dem reparierten Plan
  waiting  - end_waiting / feed_in_first auf Plaenen, die auf die abgeregelte PV warten
  release  - release_pv_limit (ohne Frist) und die Hilfsfunktion _export_limit_ceiling je Akku
Aufruf im Container: python pvgrenze_gen.py /tmp/out   (drun3.sh, ohne Netz)
Zahlen stehen als repr() (kuerzeste Darstellung, rundet ohne Verlust), nan/inf als Text.
"""
import dataclasses, json, sys, time
from pathlib import Path

out = Path(sys.argv[1]); sys.argv = sys.argv[:1]
import numpy as np
from akkudoktoreos.devices.models.inverter import InverterParams
from akkudoktoreos.devices.models.storage import StorageParams
from akkudoktoreos.optimization.kernel.problem import GridConnection, Plan, PlanningProblem
from akkudoktoreos.optimization.kernel.simulate import simulate
from akkudoktoreos.optimization.objective import FullChargeTarget, Objective, ObjectiveSettings, TerminalValueSettings, VehicleTarget
from akkudoktoreos.optimization.search import actions as act
from akkudoktoreos.optimization.search.actions import battery_actions, end_waiting, feed_in_first, release_pv_limit
from akkudoktoreos.optimization.search.checks import check_plan, repair_plan
from akkudoktoreos.optimization.search.search import DeviceRef, DeviceSearch
from akkudoktoreos.optimization.search.settings import SearchSettings, SearchSpace
from akkudoktoreos.optimization.search.warmstart import empty_plan, shift_plan
from concurrent.futures import ThreadPoolExecutor
import akkudoktoreos.optimization.search.search as _s

class Capped(ThreadPoolExecutor):  # ein Strang: weniger Speicher, Ergebnis haengt nicht von der Zeit ab
    def __init__(self, max_workers=None, *a, **k):
        super().__init__(1, *a, **k)
_s.ThreadPoolExecutor = Capped

def num(x):
    x = float(x)
    if x != x: return "NaN"
    if x in (float("inf"), float("-inf")): return "Infinity" if x > 0 else "-Infinity"
    return repr(x)

def enc(x):
    if x is None or isinstance(x, (str, bool)): return x
    if isinstance(x, np.bool_): return bool(x)
    if isinstance(x, (int, np.integer)): return int(x)
    if isinstance(x, (float, np.floating)): return num(x)
    if isinstance(x, np.ndarray):
        flat = [enc(v) for v in x.ravel(order="C").tolist()]
        return flat if x.ndim == 1 else {"shape": list(x.shape), "data": flat}
    if dataclasses.is_dataclass(x): return {f.name: enc(getattr(x, f.name)) for f in dataclasses.fields(x)}
    if isinstance(x, dict): return {str(k): enc(v) for k, v in x.items()}
    if isinstance(x, (tuple, list)): return [enc(v) for v in x]
    raise TypeError(type(x))

def table(t): return {"values": enc(t.values), "valid": enc(t.valid), "extra": enc(t.extra)}
def viol(vs): return [[v.device, v.index, v.slot, v.reason] for v in vs]

def bat(cap=10000.0, soc=30.0, **k):
    return StorageParams(**{**dict(capacity_wh=cap, initial_soc_pct=soc, min_soc_pct=10.0, max_soc_pct=100.0, charging_efficiency=0.95,
        discharging_efficiency=0.95, max_charge_power_w=5000.0, max_discharge_power_w=5000.0, lcos_per_kwh=0.01,
        charge_rates=(0.0, 0.25, 0.5, 0.75, 1.0)), **k})

def car(cap, soc, **k):
    return StorageParams(**{**dict(capacity_wh=cap, initial_soc_pct=soc, min_soc_pct=0.0, max_soc_pct=90.0, charging_efficiency=0.9,
        max_charge_power_w=11000.0, charge_rates=(0.0, 0.4, 0.55, 0.7, 0.85, 1.0), is_vehicle=True), **k})

def inv(i, **k):
    return InverterParams(**{**dict(max_power_w=6000.0, battery_index=i, dc_to_ac_efficiency=0.96, ac_to_dc_efficiency=0.95,
        max_ac_charge_power_w=4500.0), **k})

def sun(n, h, peak, seed, first_hour=0.0):
    """Sonnentag ueber n Slots der Laenge h: Spitze `peak` W, Wolken durch Zufall, Verbrauch 300-1100 W."""
    r = np.random.default_rng(seed)
    t = (np.arange(n) * h + first_hour) % 24
    shape = np.maximum(0.0, np.sin((t - 6.0) / 12.0 * np.pi))
    pv = np.round(shape * peak * h * r.uniform(0.85, 1.05, n), 3)
    load = np.round((300 + 800 * r.random(n)) * h, 3)
    price = np.round((0.0002 + 0.0001 * r.random(n)), 7)
    return dict(pv_wh=pv, load_wh=load, import_price_per_wh=price)

TV = TerminalValueSettings("FIXED", 0.00015)
def case(name, n, h, peak, seed, batteries, inverters, grid, tariff=0.00008, vehicles=(), dm=False, first=1.0, objective=None,
         settings=None, first_hour=0.0, **kw):
    s = sun(n, h, peak, seed, first_hour)
    tar = tariff if isinstance(tariff, list) else [tariff] * n
    p = PlanningProblem(slot_duration_h=h, feed_in_tariff_per_wh=tar, **s, batteries=batteries, vehicles=vehicles, inverters=inverters,
                        grid=grid, first_slot_fraction=first, direct_marketing=dm, **kw)
    return name, p, objective or ObjectiveSettings(TV), settings or SearchSettings(dp_transitions=4000, discharge_levels=(0.5, 1.0))

def limit(*flags, **k): return SearchSettings(dp_transitions=4000, discharge_levels=(0.5, 1.0), battery_pv_limitable=tuple(flags), **k)
def cases():
    n, h = 24, 1.0
    yield case("sommer_abregelung", n, h, 12000.0, 1, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(None, 4000.0), settings=limit(True))
    yield case("sommer_abregelung_viertel", 48, 0.25, 12000.0, 2, (bat(14000.0, 25.0),), (inv(0, max_power_w=10000.0),),
               GridConnection(None, 4000.0), settings=limit(True), first=0.6)
    yield case("tag_ohne_abregelung", n, h, 4000.0, 3, (bat(),), (inv(0),), GridConnection(None, 30000.0), settings=limit(True))
    yield case("einspeisegrenze_null", n, h, 9000.0, 4, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(None, 0.0), settings=limit(True))
    yield case("akku_fast_voll", n, h, 12000.0, 5, (bat(8000.0, 92.0),), (inv(0, max_power_w=10000.0),), GridConnection(None, 3500.0), settings=limit(True))
    yield case("negative_preise", n, h, 12000.0, 6, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(None, 4000.0),
               tariff=[(-0.00006 if 10 <= i <= 14 else 0.00008) for i in range(n)], settings=limit(True))
    yield case("zwei_akkus", n, h, 16000.0, 7, (bat(8000.0, 20.0), bat(6000.0, 40.0, max_charge_power_w=3000.0, max_discharge_power_w=3000.0)),
               (inv(0, max_power_w=8000.0), inv(1, max_power_w=6000.0)), GridConnection(None, 5000.0), settings=limit(True, True))
    yield case("zwei_akkus_einer_begrenzbar", n, h, 16000.0, 8, (bat(8000.0, 20.0), bat(6000.0, 40.0)),
               (inv(0, max_power_w=8000.0), inv(1, max_power_w=6000.0)), GridConnection(None, 5000.0), settings=limit(True, False))
    yield case("auto_und_akku", n, h, 14000.0, 9, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(9000.0, 4500.0),
               vehicles=(car(50000.0, 40.0, available=tuple(i < 8 or i > 17 for i in range(n))),), settings=limit(True),
               objective=ObjectiveSettings(TV, vehicle_targets=(VehicleTarget(60.0, 22),)))
    yield case("nicht_schaltbar", n, h, 12000.0, 10, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(None, 4000.0),
               settings=limit(True, pv_charge_switchable=False))
    yield case("direktvermarktung", n, h, 12000.0, 11, (bat(12000.0, 50.0),), (inv(0, max_power_w=10000.0),), GridConnection(None, 4000.0),
               dm=True, tariff=[(0.0003 if i % 5 == 0 else 0.00006) for i in range(n)], settings=limit(True))
    yield case("gehaltene_vollladung", n, h, 12000.0, 12, (bat(full_charge_hold_slots=3),), (inv(0, max_power_w=10000.0),),
               GridConnection(None, 4000.0), settings=limit(True),
               objective=ObjectiveSettings(TV, full_charge_targets=(FullChargeTarget(100.0, 20),)))
    yield case("kein_exportlimit", n, h, 12000.0, 13, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(9000.0, None), settings=limit(True))
    yield case("ohne_begrenzung_eingestellt", n, h, 12000.0, 14, (bat(),), (inv(0, max_power_w=10000.0),), GridConnection(None, 4000.0))

def rough_plan(p, seed, st):
    """Zufallsplan mit Obergrenzen zwischen 0 und 1 (fuer check_plan/repair_plan)."""
    r = np.random.default_rng(seed)
    plan = Plan.idle(p); b = len(p.batteries); n = p.slots
    plan.battery_grid_charge[:] = r.choice([0.0, 0.0, 0.25, 0.5, 1.0], size=(b, n)) * (r.random((b, n)) < 0.2)
    plan.battery_discharge_limit[:] = r.choice([0.0, 0.5, 1.0, 0.3], size=(b, n))
    plan.battery_pv_charge[:] = r.choice([0.0, 0.1, 0.35, 0.8, 1.0, 1.0, 0.9999999999], size=(b, n))
    plan.battery_export[:] = r.choice([0.0, 0.0, 0.0, 0.5, 1.0], size=(b, n)) * (r.random((b, n)) < 0.3)
    plan.vehicle_charge[:] = r.choice([0.0, 0.4, 1.0, 0.123], size=plan.vehicle_charge.shape)
    if r.random() < 0.5 and b: plan.battery_pv_charge[0, ::5] = np.nan
    return plan

def waiting_plan(p, plan, value):
    w = plan.copy()
    w.battery_pv_charge[:] = value
    return w

doc = {"cases": []}
for name, p, obj, st in cases():
    t0 = time.time()
    o = Objective(p, obj); sp = SearchSpace.default(p)
    c = {"name": name, "problem": enc(p), "objective_settings": enc(obj), "search_settings": enc(st), "search_space": enc(sp)}
    c["possible"] = [bool(act.pv_limit_possible(p, st, b)) for b in range(len(p.batteries))]
    # check_plan / repair_plan
    checks = []
    for seed in (1, 2, 3):
        rough = rough_plan(p, seed, st)
        try:
            vs = viol(check_plan(p, rough, sp, st)); fixed = repair_plan(p, rough, sp, st)
        except Exception as e:  # NaN im Plan: Python meldet den Fehler, den lesen wir mit
            checks.append({"rough": enc(rough), "error": str(e)}); continue
        checks.append({"rough": enc(rough), "violations": vs, "repaired": enc(fixed), "repaired_violations": viol(check_plan(p, fixed, sp, st))})
    c["checks"] = checks
    base = repair_plan(p, rough_plan(p, 9, st), sp, st)
    base = base.copy()
    base.battery_pv_charge[:] = np.where(base.battery_pv_charge > 0, 1.0, 0.0)
    e = empty_plan(p, sp, st)
    c["empty"] = enc(e); c["base"] = enc(base)
    c["actions"] = [[table(battery_actions(p, o, st, base, b, k)) for k in (None, 2)] for b in range(len(p.batteries))]
    c["actions_empty"] = [[table(battery_actions(p, o, st, e, b, k)) for k in (None, 2)] for b in range(len(p.batteries))]
    # Hilfsfunktion und Warte-/Freigabe-Plaene
    ceil = []
    for b in range(len(p.batteries)):
        sim = simulate(p, e)
        row = {}
        if act.pv_limit_possible(p, st, b):
            for lim in (0.0, 1.0):
                row[str(lim)] = enc(act._export_limit_ceiling(p, e, b, lim))
            row["soc"] = enc(act._export_limit_ceiling(p, e, b, 1.0, sim.soc_wh))
        ceil.append(row)
    c["ceiling"] = ceil
    wait = []
    for value in (0.0, 0.3, 0.6):
        w = waiting_plan(p, e, value)
        f = feed_in_first(p, w, st)
        wait.append({"in": enc(w), "end_waiting": enc(end_waiting(p, w, st)), "feed_in_first": None if f is None else enc(f)})
    f = feed_in_first(p, e, st)
    wait.append({"in": enc(e), "end_waiting": enc(end_waiting(p, e, st)), "feed_in_first": None if f is None else enc(f)})
    c["waiting"] = wait
    rel = []
    for x in (e, waiting_plan(p, e, 0.2), waiting_plan(p, e, 0.5), base, waiting_plan(p, base, 0.4)):
        rel.append({"in": enc(x), "out": enc(release_pv_limit(p, o, x, st, None))})
    c["release"] = rel
    # Suche
    def record(found):
        s = found.stats
        return {"plan": enc(found.plan), "total_eur": num(found.objective.total_eur), "start_total_eur": num(found.start_objective.total_eur),
                "trace": enc([float(t) for t in found.trace]), "winner": s.winner, "stop": s.stop, "passes": s.passes, "starts": s.starts,
                "accepted": enc(s.accepted), "rejected": enc(s.rejected), "unchanged": enc(s.unchanged), "pruned": enc(s.pruned),
                "full_simulations": s.full_simulations, "partial_simulations": s.partial_simulations,
                "violations": viol(found.violations)}
    cold = DeviceSearch(p, o, sp, st).solve()
    runs = [{"start": None, "affected": [], "compare": True, **record(cold)}]
    aff = [DeviceRef("vehicle", 0)] if p.vehicles else [DeviceRef("battery", 0)]
    for shift, a, cmp in ((1, [], True), (4, aff, True), (4, aff, False)):
        start = shift_plan(p, cold.plan, shift, sp, st)
        f = DeviceSearch(p, o, sp, dataclasses.replace(st, warm_start_compare=cmp)).solve(start, affected=a)
        runs.append({"start": enc(start), "affected": [[r.kind, r.index] for r in a], "compare": cmp, **record(f)})
    c["runs"] = runs
    doc["cases"].append(c)
    print(name, round(time.time() - t0, 1), "s", [(r["total_eur"], r["winner"], len(r["violations"])) for r in runs], flush=True)
# dpkernel._usable: Aktion (Netz, Entladen, PV-Obergrenze, Export) in vollem, leerem und mittlerem Zustand
from akkudoktoreos.optimization.search import dpkernel
usable = []
for action in [(g, d, v, e) for g in (0.0, 0.5) for d in (0.0, 0.6, 1.0) for v in (0.0, 0.3, 0.9999999, 1.0) for e in (0.0, 1.0)]:
    for state in (0.0, 1e-7, 500.0, 999.0, 1000.0):
        for vehicle in (False, True):
            usable.append([list(action), state, 0.0, 1000.0, vehicle, bool(dpkernel._usable(np.array(action), state, 0.0, 1000.0, vehicle))])
doc["usable"] = usable
# solution.battery_operation: Betriebsart und Faktor (oder Fehlertext) fuer Steuerwerte mit und ohne Ausfuehrung der PV-Grenze
from akkudoktoreos.optimization.solution import battery_operation
operation = []
for g in (0.0, 0.5):
    for d in (0.0, 0.4, 1.0):
        for p in (0.0, 1e-10, 0.25, 0.9999999999, 1.0):
            for e in (0.0, 0.5):
                for carries in (False, True):
                    try:
                        mode, factor = battery_operation(g, d, p, e, carries_pv_limit=carries)
                        operation.append({"g": g, "d": d, "p": p, "e": e, "carries": carries, "mode": str(mode.value if hasattr(mode, "value") else mode), "factor": factor})
                    except ValueError as exc:
                        operation.append({"g": g, "d": d, "p": p, "e": e, "carries": carries, "error": str(exc)})
out.mkdir(parents=True, exist_ok=True)
(out / "betriebsarten.json").write_text(json.dumps(operation, separators=(",", ":")) + "\n")
(out / "pvgrenze.json").write_text(json.dumps(doc, separators=(",", ":"), allow_nan=False) + "\n")
