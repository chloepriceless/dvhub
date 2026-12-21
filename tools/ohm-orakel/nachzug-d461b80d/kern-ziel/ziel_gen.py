"""Sollwerte für objective/terminalvalue/tailvalue aus dem echten Python-OHMRAKEL42 (feste Eingaben, NaN = null)."""
import json, math, os, sys
from pathlib import Path
HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, "/tmp")
import ohm_core as oc
oc.isolate()
os.environ["NUMBA_CACHE_DIR"] = str(HERE / "numba-cache")
import realcfg
from akkudoktoreos.core.coreabc import get_config, get_ems
realcfg.assert_own(get_config(init=True)); get_ems(init=True)
import numpy as np
import akkudoktoreos
from akkudoktoreos.devices.models.appliance import ApplianceParams
from akkudoktoreos.devices.models.inverter import InverterParams
from akkudoktoreos.devices.models.storage import StorageParams
from akkudoktoreos.optimization import objective as ob, tailvalue as tv, terminalvalue as te
from akkudoktoreos.optimization.kernel.problem import GridConnection, Plan, PlanningProblem
from akkudoktoreos.optimization.kernel.simulate import simulate

rng = np.random.default_rng(4211)

def j(v):
    if isinstance(v, (np.bool_, bool)): return bool(v)
    if isinstance(v, (int, np.integer)): return int(v)
    if isinstance(v, (float, np.floating)):
        v = float(v)
        if math.isnan(v): return None
        if math.isinf(v): return "inf" if v > 0 else "-inf"  # 097d796a: skipped sale actions in replay_tail
        return v
    if isinstance(v, np.ndarray): return [j(x) for x in v.tolist()]
    if isinstance(v, (list, tuple)): return [j(x) for x in v]
    if isinstance(v, dict): return {k: j(x) for k, x in v.items()}
    return v

def storage(b):
    return j({k: getattr(b, k) for k in ("capacity_wh initial_soc_pct min_soc_pct max_soc_pct charging_efficiency discharging_efficiency "
        "max_charge_power_w max_discharge_power_w lcos_per_kwh charge_rates charge_power_limit_w_by_soc discharge_power_limit_w_by_soc "
        "charging_efficiency_curve discharging_efficiency_curve is_vehicle available discharge_floor_pct").split()})

def inverter(i):
    return j({k: getattr(i, k) for k in ("max_power_w battery_index dc_to_ac_efficiency ac_to_dc_efficiency dc_to_ac_efficiency_curve "
        "ac_to_dc_efficiency_curve max_ac_charge_power_w ac_charge_limits_total_charge dc_to_ac_efficiency_reference_load_fraction").split()})

out = {"python": sys.version.split()[0], "numpy": np.__version__, "source": str(akkudoktoreos.__file__)}

# --- interpolate: Ränder, Knickstellen, doppelte Stützstellen, Zufall
rows = []
grids = [([], []), ([1.5], [2.5]), ([0.0, 1.0, 2.5, 2.5, 4.0], [0.0, 0.3, 0.7, 0.9, 1.1]),
         ([-2.0, -1.0, 0.1, 7.3], [0.4, -0.2, 0.9, 0.1])]
xr = np.cumsum(rng.uniform(1, 400, 101)); grids.append((xr.tolist(), np.cumsum(rng.normal(0.01, 0.03, 101)).tolist()))
for xp, fp in grids:
    xp, fp = np.array(xp, dtype=float), np.array(fp, dtype=float)
    xs = [0.0, -0.0, -1.0, 1e9, -1e9, 1e-300]
    for p in xp: xs += [float(p), float(np.nextafter(p, np.inf)), float(np.nextafter(p, -np.inf))]
    if len(xp): xs += rng.uniform(xp[0] - 1, xp[-1] + 1, 150).tolist()
    for clamp in (True, False):
        rows.append({"xp": xp, "fp": fp, "clamp": clamp, "x": xs, "y": [te.interpolate(xp, fp, x, clamp) for x in xs]})
out["interpolate"] = j(rows)
base = rng.uniform(0, 9, 10)
out["trailing"] = j([{"values": base, "end": e, "window": w, "y": te.trailing_window(base, e, w)}
                     for e, w in ((10, 4), (12, 4), (3, 8), (0, 4), (10, 0), (10, 10))])

out["tail_actions"] = [{"charge": c, "export": e, "dm": dm, "sw": sw, "y": tv.tail_actions(c, e, dm, sw)}
    for c, e in (([0.0, 0.5, 1.0], [0.0, 1.0]), ([1.0], [0.3, 1.0]), ([], [])) for dm in (False, True) for sw in (True, False)]
# --- combine_batteries
def bat(**k):
    return StorageParams(**{**dict(capacity_wh=10240.0, initial_soc_pct=43.7, min_soc_pct=7.0, max_soc_pct=97.0, charging_efficiency=0.947,
        discharging_efficiency=0.953, max_charge_power_w=5100.0, max_discharge_power_w=4900.0, lcos_per_kwh=0.031), **k})
limit_a = tuple(float(x) for x in np.where(np.arange(101) > 90, 5100.0 * (101 - np.arange(101)) / 11.0, 5100.0))
limit_b = tuple(float(x) for x in 3333.3 - np.abs(np.arange(101) - 47.1) * 11.7)
eff_c = ((0.05, 0.81), (0.2, 0.93), (0.6, 0.962), (1.0, 0.941)); eff_i = ((0.02, 0.62), (0.1, 0.89), (0.4, 0.966), (1.0, 0.948))
b1, b2 = bat(), bat(capacity_wh=7700.3, initial_soc_pct=81.1, min_soc_pct=12.3, max_soc_pct=100.0, charging_efficiency=0.913,
                    discharging_efficiency=0.927, max_charge_power_w=3333.3, max_discharge_power_w=3666.7, lcos_per_kwh=0.0177)
b3 = bat(capacity_wh=5119.7, initial_soc_pct=19.9, max_charge_power_w=0.1, max_discharge_power_w=1999.9, lcos_per_kwh=0.1)
la, lb = dict(charge_power_limit_w_by_soc=limit_a, discharge_power_limit_w_by_soc=limit_b), dict(charge_power_limit_w_by_soc=limit_b)
i1 = InverterParams(10000.0, 0, 0.961, 0.957, max_ac_charge_power_w=4800.0)
i2 = InverterParams(6666.6, 1, 0.943, 0.939, max_ac_charge_power_w=3100.1, ac_charge_limits_total_charge=True)
i3 = InverterParams(3000.3, 2, 0.971, 0.0)
out["combine"] = []
for bs, us in [((b1,), (i1,)), ((b1, b2), (i2, i1)), ((b1, b2, b3), (i1, i2, i3)),
               ((bat(**la), bat(capacity_wh=3000.1, **la), bat(capacity_wh=0.3, charge_rates=(0.0, 0.5, 1.0), **lb)), (i1, i2, i3)),
               ((bat(charging_efficiency_curve=eff_c), bat(charging_efficiency_curve=eff_c, discharging_efficiency_curve=eff_c)),
                (InverterParams(8000.0, 0, dc_to_ac_efficiency_curve=eff_i, ac_to_dc_efficiency_curve=eff_i),
                 InverterParams(4000.0, 1, dc_to_ac_efficiency_curve=eff_i))),
               ((bat(capacity_wh=0.0), bat(capacity_wh=0.0)), (InverterParams(0.0, 0), InverterParams(0.0, 1)))]:
    c, u = te.combine_batteries(bs, us)
    out["combine"].append({"batteries": [storage(b) for b in bs], "inverters": [inverter(i) for i in us],
                           "battery": storage(c), "inverter": inverter(u)})

# --- ganze Zielfunktionen
def series(n, slot_h, kind):
    t = np.arange(n) * slot_h + 5.3
    pv = np.maximum(np.sin((t % 24 - 6) / 12 * np.pi), 0.0) * 7300.0 * slot_h * rng.uniform(0.4, 1.0, n)
    load = (420.0 + 900.0 * rng.random(n) ** 3) * slot_h
    price = (0.27 + 0.09 * np.sin(t / 24 * 4 * np.pi) + rng.normal(0, 0.015, n)) / 1000.0
    tariff = np.full(n, 0.0786) / 1000.0 if kind == "fix" else price - 0.19 / 1000.0
    if kind == "neg":
        low = (t % 24 > 11) & (t % 24 < 15)
        price = np.where(low, -0.041 / 1000.0, price); tariff = np.where(low, -0.093 / 1000.0, tariff)
    price[3:9] = price[3]  # gleiche Preise: Gleichstand
    return pv, load, price, tariff

def rand_plan(p, mode):
    plan = Plan.idle(p)
    if mode == 0: return plan
    if p.slots == 8:  # Dauerladen: Höchststand erst am Ende, Netzladen auch in Slot 0
        plan.battery_grid_charge[:] = 0.25 * mode; plan.vehicle_charge[:] = 1.0
        return plan
    b, n = len(p.batteries), p.slots
    plan.battery_grid_charge[:] = np.where(rng.random((b, n)) < 0.25, rng.choice([0.3, 0.5, 1.0], (b, n)), 0.0)
    plan.battery_discharge_limit[:] = rng.choice([0.0, 0.4, 1.0], (b, n)); plan.battery_pv_charge[:] = rng.choice([0.0, 1.0], (b, n))
    if p.direct_marketing: plan.battery_export[:] = np.where(rng.random((b, n)) < 0.2, rng.choice([0.5, 1.0], (b, n)), 0.0)
    plan.vehicle_charge[:] = rng.choice([0.0, 0.0, 0.5, 1.0], plan.vehicle_charge.shape)
    for a in range(plan.appliance_starts.shape[0]):
        for c in range(plan.appliance_starts.shape[1]): plan.appliance_starts[a, c] = int(rng.integers(-1, n))
    return plan

CURVE = ("energy_wh", "value_eur", "operating_eur", "continuation_eur", "clamp_at_zero", "residual_energy_wh")
PARTS = [f for f in ob.ObjectiveBreakdown.__dataclass_fields__]
ev = StorageParams(capacity_wh=60000.0, initial_soc_pct=31.0, charging_efficiency=0.9, max_charge_power_w=11000.0,
                   max_discharge_power_w=0.0, is_vehicle=True, charge_rates=(0.0, 0.5, 1.0))
app = ApplianceParams(run_energy_wh=(310.0, 820.5, 120.25))
T, VT, FT = ob.TerminalValueSettings, ob.VehicleTarget, ob.FullChargeTarget
from akkudoktoreos.optimization.reserve import reserve_targets as RT
import dataclasses
def reserved(b, n, lo, hi, pct):
    """Wie devices._reserve: Reserve auf [min, max] geklemmt, Untergrenze in den Akku, Ziele in die Bewertung."""
    pct = min(max(pct, b.min_soc_pct), b.max_soc_pct)
    t = RT(pct, [lo <= k < hi for k in range(n)], b.initial_soc_pct)
    return dataclasses.replace(b, discharge_floor_pct=t.floor_percent), t
A = dict(mode="AUTO", fixed_price_per_wh=0.00021)
curved = bat(charging_efficiency_curve=eff_c, discharging_efficiency_curve=eff_c, **la)
icurved = InverterParams(9000.0, 0, dc_to_ac_efficiency_curve=eff_i, ac_to_dc_efficiency_curve=eff_i, max_ac_charge_power_w=4200.0)
one = dict(batteries=(b1,), inverters=(i1,)); two = dict(batteries=(b1, b2), inverters=(i1, i2))
L = dict(lookahead=True, tail_charge_rates=(0.0, 0.5, 1.0), tail_export_rates=(0.0, 0.5, 1.0))
cases = [  # Name, Slots, Schwanz, Slotdauer, Preisart, Problem, Einstellungen
 ("fest", 48, 0, 0.25, "fix", dict(one, vehicles=(ev,), grid=GridConnection(6000.0, 5000.0), first_slot_fraction=0.37),
  dict(terminal_value=T(fixed_price_per_wh=0.00019), vehicle_targets=(VT(62.0, 30),), full_charge_targets=(FT(99.0, 40),))),
 ("auto-konkav", 60, 0, 0.25, "fix", dict(one), dict(terminal_value=T(**A, window_slots=40))),
 ("auto-konkav-dv", 48, 12, 0.25, "spot", dict(one, direct_marketing=True), dict(terminal_value=T(**A, window_slots=30))),
 ("schwanz", 40, 48, 0.25, "fix", dict(one), dict(terminal_value=T(**A, **L))),
 ("schwanz-negativ-dv", 40, 96, 0.25, "neg", dict(one, direct_marketing=True), dict(terminal_value=T(**A, **L), full_charge_targets=(FT(95.0, 500),))),
 ("schwanz-negativ", 40, 96, 0.25, "neg", dict(one), dict(terminal_value=T(**A, **L), vehicle_targets=())),
 ("schwanz-leer", 36, 0, 0.25, "neg", dict(one, direct_marketing=True), dict(terminal_value=T(**A, **L))),
 ("zwei-akkus-schwanz-dv", 40, 60, 0.25, "neg", dict(two, direct_marketing=True, vehicles=(ev,)),
  dict(terminal_value=T(**A, **L), vehicle_targets=(VT(50.0),), full_charge_targets=(None, FT(98.0, 20)))),
 ("zwei-akkus-fest", 30, 0, 1.0, "spot", dict(two, grid=GridConnection(3000.0, None)), dict(terminal_value=T(fixed_price_per_wh=0.00023), ac_break_even_factor=1.7)),
 ("kennlinien-schwanz-dv", 24, 24, 1.0, "neg", dict(batteries=(curved,), inverters=(icurved,), direct_marketing=True, appliances=(app, app), appliance_cycles=(2, 1)),
  dict(terminal_value=T(**A, **L, window_slots=24, appliance_estimate_window_wh=rng.uniform(0, 200, 24), appliance_estimate_tail_wh=rng.uniform(0, 200, 24)))),
 ("ohne-akku", 20, 8, 0.25, "spot", dict(inverters=(InverterParams(8000.0, None),), vehicles=(ev,)), dict(terminal_value=T(**A, **L), vehicle_targets=(VT(20.0, 5),))),
 ("frist-nach-horizont", 8, 0, 0.25, "spot", dict(one, vehicles=(ev,), first_slot_fraction=0.5),
  dict(terminal_value=T(**A, window_slots=8), vehicle_targets=(VT(90.0, 500),), full_charge_targets=(FT(99.9, 500),))),
 # --- new in 097d796a: sale in the lookahead and in the continuation, export levels, export limits ---
 ("schwanz-dv-grenze", 40, 96, 0.25, "neg", dict(one, direct_marketing=True, grid=GridConnection(None, 3000.0)), dict(terminal_value=T(**A, **L))),
 ("schwanz-dv-grenze0", 40, 96, 0.25, "neg", dict(one, direct_marketing=True, grid=GridConnection(None, 0.0)), dict(terminal_value=T(**A, **L))),
 ("schwanz-dv-schmal", 40, 48, 0.25, "spot", dict(batteries=(b1,), inverters=(InverterParams(1500.0, 0, 0.961, 0.957, dc_to_ac_efficiency_curve=eff_i),), direct_marketing=True),
  dict(terminal_value=T(**A, lookahead=True, tail_charge_rates=(0.5, 1.0), tail_export_rates=(1.0, 0.75, 0.5, 0.25)))),
 ("zwei-akkus-schwanz-dv-kurve", 40, 60, 0.25, "spot",
  dict(batteries=(b1, bat(capacity_wh=7700.3, max_discharge_power_w=900.0, lcos_per_kwh=0.0177)),
       inverters=(InverterParams(10000.0, 0, 0.961, 0.957, dc_to_ac_efficiency_curve=eff_i), InverterParams(6666.6, 1, 0.943, 0.939, dc_to_ac_efficiency_curve=eff_i)), direct_marketing=True),
  dict(terminal_value=T(**A, lookahead=True, tail_charge_rates=(1.0,), tail_export_rates=(1.0, 0.5, 0.25), tail_pv_charge_switchable=False), full_charge_targets=(None, None))),
 ("konkav-dv-grenze", 48, 12, 0.25, "spot", dict(one, direct_marketing=True, grid=GridConnection(None, 800.0)), dict(terminal_value=T(**A, window_slots=30))),
 ("schwanz-dv-ohne-verkauf", 40, 48, 0.25, "spot", dict(one, direct_marketing=True), dict(terminal_value=T(**A, lookahead=True, tail_export_rates=()))),
 ("schwanz-nicht-schaltbar", 40, 48, 0.25, "fix", dict(one), dict(terminal_value=T(**A, **L, tail_pv_charge_switchable=False))),
]
# --- new in release 5ac39467: reserve for unplanned consumption (floor in the battery, targets in the objective) ---
_r1, _t1 = reserved(b1, 48, 10, 30, 55.0)
_r2, _t2 = reserved(b1, 40, 0, 12, 60.0)            # starts in the window below the reserve (relaxed)
_r3, _t3 = reserved(b2, 40, 25, 40, 70.0)           # window to the end of the horizon
_r4, _t4 = reserved(b1, 30, 5, 9, 3.0)              # below min_soc: clamped to min_soc
cases += [
 ("reserve-fest", 48, 0, 0.25, "spot", dict(batteries=(_r1,), inverters=(i1,)), dict(terminal_value=T(fixed_price_per_wh=0.00019), reserve_targets=(_t1,))),
 ("reserve-unter-start", 40, 48, 0.25, "fix", dict(batteries=(_r2,), inverters=(i1,)), dict(terminal_value=T(**A, **L), reserve_targets=(_t2,), reserve_miss_eur_per_pct_h=3.7)),
 ("reserve-zwei-akkus-dv", 40, 60, 0.25, "neg", dict(batteries=(b1, _r3), inverters=(i1, i2), direct_marketing=True, vehicles=(ev,)),
  dict(terminal_value=T(**A, **L), vehicle_targets=(VT(50.0),), full_charge_targets=(FT(97.0, 30), None), reserve_targets=(None, _t3))),
 ("reserve-min", 30, 0, 1.0, "spot", dict(batteries=(_r4,), inverters=(i1,), grid=GridConnection(3000.0, None)), dict(terminal_value=T(fixed_price_per_wh=0.00023), reserve_targets=(_t4,))),
]
out["cases"] = []
for name, n, tail, slot_h, kind, pkw, skw in cases:
    pv, load, price, tariff = series(n + tail, slot_h, kind)
    p = PlanningProblem(slot_duration_h=slot_h, pv_wh=pv[:n], load_wh=load[:n], import_price_per_wh=price[:n], feed_in_tariff_per_wh=tariff[:n],
                        tail_pv_wh=pv[n:], tail_load_wh=load[n:], tail_import_price_per_wh=price[n:], tail_feed_in_tariff_per_wh=tariff[n:], **pkw)
    s = ob.ObjectiveSettings(**skw)
    o = ob.Objective(p, s)
    t = s.terminal_value
    d = {"name": name, "problem": {"slot_duration_h": p.slot_duration_h, "pv_wh": p.pv_wh, "load_wh": p.load_wh,
         "import_price_per_wh": p.import_price_per_wh, "feed_in_tariff_per_wh": p.feed_in_tariff_per_wh,
         "first_slot_fraction": p.first_slot_fraction, "direct_marketing": p.direct_marketing, "tail_pv_wh": p.tail_pv_wh,
         "tail_load_wh": p.tail_load_wh, "tail_import_price_per_wh": p.tail_import_price_per_wh,
         "tail_feed_in_tariff_per_wh": p.tail_feed_in_tariff_per_wh, "import_limit_w": p.grid.import_limit_w,
         "export_limit_w": p.grid.export_limit_w, "batteries": [storage(b) for b in p.batteries],
         "vehicles": [storage(b) for b in p.vehicles], "inverters": [inverter(i) for i in p.inverters],
         "appliances": [list(a.run_energy_wh) for a in p.appliances], "appliance_cycles": list(p.appliance_cycles)},
         "settings": {"mode": t.mode, "fixed_price_per_wh": t.fixed_price_per_wh, "lookahead": t.lookahead, "window_slots": t.window_slots,
                      "tail_charge_rates": t.tail_charge_rates, "tail_export_rates": t.tail_export_rates, "tail_pv_switchable": t.tail_pv_charge_switchable,
                      "window_estimate": t.appliance_estimate_window_wh, "tail_estimate": t.appliance_estimate_tail_wh,
                      "vehicle_targets": [None if v is None else [v.target_soc_pct, v.deadline_slot] for v in s.vehicle_targets],
                      "full_charge_targets": [None if v is None else [v.target_soc_pct, v.deadline_slot] for v in s.full_charge_targets],
                      "ac_break_even_factor": s.ac_break_even_factor,
                      "reserve_targets": [None if v is None else [v.floor_percent, v.required_percent, v.relaxed_slots] for v in s.reserve_targets],
                      "reserve_miss": s.reserve_miss_eur_per_pct_h},
         "curve": {k: getattr(o.curve, k) for k in CURVE}, "battery_columns": o._battery_columns,
         "vehicle_columns": o._vehicle_columns, "break_even_best": o._break_even_best,
         "break_even_cost": [o.break_even_cost_per_level(b) for b in range(len(p.batteries))], "plans": []}
    plans = [rand_plan(p, m) for m in range(4)]
    batch = o.evaluate_batch(plans)
    finals = []
    for index, plan in enumerate(plans):
        full = simulate(p, plan); finals.append(full.final_soc_wh)
        item = {"plan": {k: getattr(plan, k) for k in ("battery_grid_charge", "battery_discharge_limit", "battery_pv_charge",
                "battery_export", "vehicle_charge", "appliance_starts")}, "batch": [getattr(batch, k)[index] for k in PARTS], "runs": []}
        for start in (0, 1, n // 2, n - 1):
            r = full if start == 0 else simulate(p, plan, start, full.soc_wh[:, start])
            earlier = full.soc_pct[:, :start] if start else None
            res = o.evaluate(plan, r, earlier)
            item["runs"].append({"start": start, "balance": r.total_balance_eur, "excess": r.total_import_excess_wh,
                "soc_pct": np.concatenate([r.soc_pct, r.vehicle_soc_pct]), "earlier": None if earlier is None else earlier,
                "initial": None if start == 0 else full.soc_wh[:, start], "final_soc_wh": r.final_soc_wh, "parts": [getattr(res, k) for k in PARTS],
                "energy": o.terminal_energy_wh(r.final_soc_wh), "credit": o.terminal_credit(r.final_soc_wh)})
        d["plans"].append(item)
    states = np.concatenate([np.array(finals), np.array(finals)[:1] * rng.uniform(0, 2, (40, 1))]) if finals[0].size else np.zeros((3, 0))
    d["credit_many"] = {"states": states, "y": o.terminal_credit_many(states)}
    tr = o.curve.trace
    if tr is not None:
        starts = [float(tr.states[0]), float(tr.states[0] + 0.437 * (tr.states[-1] - tr.states[0])), float(tr.states[-1])]
        d["value_table_rows"] = {str(k): tr.value_table[k] for k in (0, 1, len(tr.arrays[0]) // 2, len(tr.arrays[0]))}
        d["replay"] = []
        for st in starts:
            steps, cand = np.zeros((len(tr.arrays[0]), tv.RP_COLUMNS)), np.zeros((len(tr.arrays[0]), tr.actions.shape[0]))
            tv.replay_tail(*tr.arrays, tr.states, tr.value_table, tr.actions, tr.constants, *tr.kernel_args, st, steps, cand, tr.import_excess_eur_per_wh)
            d["replay"].append({"start": st, "steps": steps, "candidates": cand})
    dg = tv.tail_diagnostics(o.curve)
    d["diagnostics"] = None if dg is None else dg.model_dump()
    d["tail_plans"] = []
    for e in (-50.0, 0.0, 3210.7, 1e6):
        rows = [r.model_dump() for r in tv.tail_plan(o.curve, e, p.slots * p.slot_duration_h)]
        d["tail_plans"].append({"energy": e, "hours": p.slots * p.slot_duration_h, "rows": rows})
    out["cases"].append(j(d))
    print(name, len(o.curve.energy_wh), o.curve.clamp_at_zero, [round(x, 4) for x in batch.total_eur], file=sys.stderr)
os.makedirs(sys.argv[1], exist_ok=True); Path(sys.argv[1], "soll.json").write_text(json.dumps(out, allow_nan=False))
