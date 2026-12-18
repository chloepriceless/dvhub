"""Sollwerte des Kerns aus den echten Python-Funktionen (OHMRAKEL42, seit Release 5ac39467 mit Entladeuntergrenze/Reserve).

Referenz ist Linux/aarch64 (Image eos-bench-ohm:d3745ea0), auf dem Mac weicht np.interp durch FMA in der letzten Stelle ab.
Aufruf: linux.sh gen.py /k/<ziel.json> <zufallsfaelle> <slots> <einzelaufrufe>
Alle Gleitkommazahlen stehen als 16 Hex-Zeichen (Bitmuster), damit nichts gerundet wird.
"""
import dataclasses, json, math, os, platform, sys
import numpy as np
from akkudoktoreos.devices.models import inverter as inv, storage as sto, appliance as app
from akkudoktoreos.devices.models.appliance import ApplianceParams
from akkudoktoreos.devices.models.inverter import InverterParams
from akkudoktoreos.devices.models.storage import StorageParams
from akkudoktoreos.optimization.kernel import core
from akkudoktoreos.optimization.kernel.problem import GridConnection, Plan, PlanningProblem
from akkudoktoreos.optimization.kernel.selfconsumption import expected_direct_power_w, load_table
from akkudoktoreos.optimization.kernel.simulate import simulate, simulate_batch, initial_state

target, n_random, base_slots, n_calls = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
rng = np.random.default_rng(4242)
hx = lambda a: np.asarray(a, dtype=">f8").tobytes().hex()
opt = lambda v: None if v is None else hx(v)
curve = lambda c: None if c is None else hx([x for p in c for x in p])

def storage(**k): return StorageParams(**k)
def ser_storage(s):
    return dict(scalars=hx([s.capacity_wh, s.initial_soc_pct, s.min_soc_pct, s.max_soc_pct, s.charging_efficiency, s.discharging_efficiency,
                            s.max_charge_power_w, s.max_discharge_power_w, s.lcos_per_kwh]), rates=hx(s.charge_rates),
                cl=opt(s.charge_power_limit_w_by_soc), dl=opt(s.discharge_power_limit_w_by_soc), cc=curve(s.charging_efficiency_curve),
                dc=curve(s.discharging_efficiency_curve), vehicle=s.is_vehicle, peak=s.peak_shaving, step=opt(s.charge_power_step_w), available=None if s.available is None else [bool(v) for v in s.available],
                floor=opt(s.discharge_floor_pct))
def ser_inverter(i):
    return dict(scalars=hx([i.max_power_w, i.dc_to_ac_efficiency, i.ac_to_dc_efficiency, i.dc_to_ac_efficiency_reference_load_fraction]),
                battery=i.battery_index, d=curve(i.dc_to_ac_efficiency_curve), a=curve(i.ac_to_dc_efficiency_curve), max_ac=opt(i.max_ac_charge_power_w),
                total=i.ac_charge_limits_total_charge)
def ser_problem(p):
    return dict(slot_h=hx(p.slot_duration_h), pv=hx(p.pv_wh), load=hx(p.load_wh), price=hx(p.import_price_per_wh), tariff=hx(p.feed_in_tariff_per_wh),
                batteries=[ser_storage(s) for s in p.batteries], vehicles=[ser_storage(s) for s in p.vehicles], inverters=[ser_inverter(i) for i in p.inverters],
                appliances=[dict(run=hx(a.run_energy_wh), pinned=opt(a.pinned_load_wh)) for a in p.appliances], cycles=list(p.appliance_cycles),
                imp=opt(p.grid.import_limit_w), exp=opt(p.grid.export_limit_w), first=hx(p.first_slot_fraction), dm=p.direct_marketing)
def ser_plan(p):
    return dict(grid=hx(p.battery_grid_charge), limit=hx(p.battery_discharge_limit), pv=hx(p.battery_pv_charge), export=hx(p.battery_export),
                vehicle=hx(p.vehicle_charge), starts=[[int(v) for v in r] for r in p.appliance_starts], cycles=int(p.appliance_starts.shape[1]))
FIELDS = ("load_wh grid_import_wh grid_export_wh cost_eur revenue_eur losses_wh appliance_wh import_price_per_wh feed_in_tariff_per_wh import_excess_wh "
          "export_curtailed_wh energy_balance_residual_wh vehicle_loss_wh soc_pct vehicle_soc_pct soc_wh battery_power_w battery_discharge_ac_wh "
          "battery_pv_charge_wh battery_grid_charge_ac_wh vehicle_power_w charge_raw_wh charge_stored_wh discharge_raw_wh discharge_dc_wh final_soc_wh "
          "total_cost_eur total_revenue_eur total_balance_eur total_losses_wh total_import_excess_wh total_export_curtailed_wh").split()
cases = []
stats = {}
def add(name, p, plan, start=0, soc=None, ref=None):
    r = simulate(p, plan, start, soc, slot_soc_wh=ref)
    for k, v in dict(charge=r.charge_raw_wh, discharge=r.discharge_raw_wh, gridcharge=r.battery_grid_charge_ac_wh, pvcharge=r.battery_pv_charge_wh,
                     vehicle=r.vehicle_power_w, excess=r.import_excess_wh, curtailed=r.export_curtailed_wh, appliance=r.appliance_wh,
                     feedin=r.grid_export_wh, imp=r.grid_import_wh).items():
        stats[k] = stats.get(k, 0) + int(np.count_nonzero(v))
    cases.append(dict(name=name, problem=ser_problem(p), plan=ser_plan(plan), start=start, soc=opt(soc), ref=opt(ref),
                      expected={f: hx(getattr(r, f)) for f in FIELDS}))

DCAC = ((0.02, 0.62), (0.05, 0.80), (0.1, 0.89), (0.25, 0.945), (0.6, 0.96), (1.0, 0.948))
ACDC = ((0.03, 0.70), (0.1, 0.90), (0.4, 0.955), (0.7, 0.955), (1.0, 0.93))
CC = ((0.0, 0.80), (0.1, 0.93), (0.37, 0.975), (1.0, 0.94))
DC = ((0.05, 0.85), (0.2, 0.96), (0.5, 0.97), (1.0, 0.925))
def taper(w, hi=True):
    return tuple(float(w * (1.0 if s < 80 else max(0.05, (100 - s) / 20)) if hi else w * min(1.0, 0.1 + s / 25)) for s in range(101))

def series(n, h, seed):
    g = np.random.default_rng(seed)
    t = np.arange(n) * h + g.uniform(0, 24)
    pv = np.maximum(0.0, np.sin((t % 24 - 6) / 12 * math.pi)) * g.uniform(2000, 22000) * g.uniform(0.2, 1, n) * h
    pv[(t % 24 < 6) | (t % 24 > 18)] = 0.0
    load = (g.uniform(150, 900) + g.exponential(700, n)) * h
    price = (0.28 + 0.12 * np.sin(t / 24 * 4 * math.pi) + g.normal(0, 0.05, n)) / 1000
    tariff = price * 0.5 - 0.00006 + g.normal(0, 0.00004, n) if g.random() < 0.6 else np.full(n, 0.0000786)
    return pv, load, price, tariff

def rand_storage(g, vehicle, n):
    pw = float(g.choice([2000.0, 4600.0, 5000.0, 11000.0, 24000.0]))
    return StorageParams(
        capacity_wh=float(g.choice([0.0, 5120.0, 10000.0, 44240.0, 77000.0], p=[0.04, 0.24, 0.24, 0.24, 0.24])),
        initial_soc_pct=float(g.choice([0.0, 100.0, g.uniform(0, 100)])), min_soc_pct=0.0 if vehicle else float(g.choice([0.0, 5.0, 20.0])),
        max_soc_pct=float(g.choice([80.0, 100.0, 95.5])), charging_efficiency=float(g.uniform(0.85, 0.99)),
        discharging_efficiency=float(g.uniform(0.85, 0.99)), max_charge_power_w=pw, max_discharge_power_w=0.0 if vehicle else pw * float(g.choice([0.5, 1.0])),
        lcos_per_kwh=float(g.choice([0.0, 0.03, 0.12])), charge_rates=tuple(g.choice([0.0, 0.0625, 0.125, 0.1875, 0.25, 0.3, 0.5, 0.75, 1.0, 1.0], size=int(g.integers(1, 9)))) ,
        charge_power_limit_w_by_soc=taper(pw * 1.1) if g.random() < 0.4 else None,
        discharge_power_limit_w_by_soc=taper(pw, False) if g.random() < 0.4 else None,
        charging_efficiency_curve=CC if g.random() < 0.4 else None, discharging_efficiency_curve=DC if g.random() < 0.4 else None,
        is_vehicle=vehicle, available=tuple(bool(v) for v in g.random(n - int(g.integers(0, 4))) < 0.7) if vehicle and g.random() < 0.7 else None)

def rand_problem(g, n, h, seed, nb=None):
    pv, load, price, tariff = series(n, h, seed)
    nb = int(g.integers(0, 4)) if nb is None else nb
    nv = int(g.integers(0, 3)); extra = int(g.random() < 0.3) or int(nb == 0)
    order = [int(i) for i in g.permutation(nb)]
    invs = []
    for b in order + [None] * extra:
        invs.append(InverterParams(
            max_power_w=float(g.choice([3000.0, 5000.0, 8000.0, 15000.0, 30000.0])), battery_index=b, dc_to_ac_efficiency=float(g.choice([1.0, 0.95])),
            ac_to_dc_efficiency=float(g.choice([1.0, 0.93, 0.0], p=[0.45, 0.45, 0.1])), dc_to_ac_efficiency_curve=DCAC if g.random() < 0.5 else None,
            ac_to_dc_efficiency_curve=ACDC if g.random() < 0.5 else None, max_ac_charge_power_w=float(g.choice([0.0, 2500.0, 9000.0])) if g.random() < 0.4 else None,
            ac_charge_limits_total_charge=bool(g.random() < 0.4)))
    na = int(g.integers(0, 3))
    apps = tuple(ApplianceParams(tuple(float(v) for v in g.uniform(0, 900, int(g.integers(1, 7)))),
                                 tuple(float(v) for v in g.uniform(0, 300, int(g.integers(1, n + 5)))) if g.random() < 0.4 else None) for _ in range(na))
    return PlanningProblem(
        slot_duration_h=h, pv_wh=pv, load_wh=load, import_price_per_wh=price, feed_in_tariff_per_wh=tariff,
        batteries=tuple(rand_storage(g, False, n) for _ in range(nb)), vehicles=tuple(rand_storage(g, True, n) for _ in range(nv)), inverters=tuple(invs),
        appliances=apps, appliance_cycles=tuple(int(g.integers(1, 4)) for _ in range(na)),
        grid=GridConnection(float(g.choice([1500.0, 8000.0])) if g.random() < 0.5 else None, float(g.choice([0.0, 2000.0, 7000.0])) if g.random() < 0.5 else None),
        first_slot_fraction=1.0 if g.random() < 0.4 else float(g.uniform(0.01, 1.0)), direct_marketing=bool(g.random() < 0.6))

def rand_plan(g, p):
    plan = Plan.idle(p); n = p.slots; b = len(p.batteries)
    lv = [0.0, 0.0, 0.0625, 0.1, 0.25, 0.5, 0.75, 1.0]
    plan.battery_grid_charge[:] = g.choice(lv, size=(b, n)) * (g.random((b, n)) < 0.4)
    plan.battery_discharge_limit[:] = g.choice([0.0, 0.2, 0.5, 1.0, 1.0], size=(b, n))
    plan.battery_pv_charge[:] = g.random((b, n)) < 0.75
    plan.battery_export[:] = g.choice([0.0, 0.25, 0.5, 1.0, 1.5], size=(b, n)) * (g.random((b, n)) < 0.5)
    plan.vehicle_charge[:] = g.choice([0.0, 0.1, 0.375, 0.5, 1.0], size=plan.vehicle_charge.shape)
    plan.appliance_starts[:] = g.integers(-2, n + 3, size=plan.appliance_starts.shape)
    return plan

# --- gezielte Fälle: ein Akku, je eine Steuerung ---
def single(name, h=0.25, n=base_slots, seed=7, mutate=None, batkw=None, invkw=None, **kw):
    pv, load, price, tariff = series(n, h, seed)
    bat = StorageParams(**{**dict(capacity_wh=44240.0, initial_soc_pct=55.0, min_soc_pct=8.0, max_charge_power_w=15000.0, max_discharge_power_w=15000.0,
                                 charging_efficiency=0.96, discharging_efficiency=0.96, lcos_per_kwh=0.03), **(batkw or {})})
    iv = InverterParams(**{**dict(max_power_w=15000.0, dc_to_ac_efficiency=0.95, ac_to_dc_efficiency=0.94), **(invkw or {})})
    price = kw.pop("price", price); tariff = kw.pop("tariff", tariff); load = kw.pop("load", load)
    p = PlanningProblem(slot_duration_h=h, pv_wh=pv, load_wh=load, import_price_per_wh=price, feed_in_tariff_per_wh=tariff, batteries=(bat,), inverters=(iv,), **kw)
    plan = Plan.idle(p)
    if mutate: mutate(plan)
    add(name, p, plan)
def hold(q): q.battery_discharge_limit[:] = 0.0
def gridc(q): q.battery_grid_charge[0, ::2] = 0.5; q.battery_grid_charge[0, 1::4] = 1.0; q.battery_discharge_limit[0, ::2] = 0.0
def export(q): q.battery_export[:] = 1.0; q.battery_pv_charge[0, ::3] = 0.0
neg = -np.linspace(0.05, 0.01, base_slots) / 1000
single("idle"); single("halten", mutate=hold); single("netzladen", mutate=gridc); single("export_ohne_dv", mutate=export)
single("export_dv", mutate=export, direct_marketing=True, seed=11, tariff=np.full(base_slots, 0.0001))
single("negativ_dv", mutate=export, direct_marketing=True, price=neg, tariff=neg)
single("negativ_ohne_dv", mutate=gridc, price=neg, tariff=neg)
single("angebrochen", mutate=gridc, first_slot_fraction=0.137)
single("grenzen", mutate=gridc, grid=GridConnection(3000.0, 1500.0), direct_marketing=True)
single("exportgrenze_dv", mutate=export, grid=GridConnection(None, 4000.0), direct_marketing=True, tariff=np.full(base_slots, 0.0001))
single("kurven", mutate=gridc, invkw=dict(dc_to_ac_efficiency_curve=DCAC, ac_to_dc_efficiency_curve=ACDC, max_ac_charge_power_w=7000.0),
       batkw=dict(charging_efficiency_curve=CC, discharging_efficiency_curve=DC, charge_power_limit_w_by_soc=taper(15000.0), discharge_power_limit_w_by_soc=taper(15000.0, False)))
single("gesamtlimit", mutate=gridc, invkw=dict(ac_charge_limits_total_charge=True))
single("unter_reserve", h=1.0, batkw=dict(initial_soc_pct=3.0, min_soc_pct=20.0))
single("leerer_akku", batkw=dict(capacity_wh=0.0))
# --- neu im Release 5ac39467: Entladeuntergrenze (Reserve) und Fix (a) ---
def window(n, lo, hi, pct): return tuple(pct if lo <= j < hi else 0.0 for j in range(n))
single("reserve_last", batkw=dict(initial_soc_pct=70.0, discharge_floor_pct=window(base_slots, 3, 12, 45.0)))
single("reserve_unter_start", batkw=dict(initial_soc_pct=30.0, discharge_floor_pct=window(base_slots, 0, 9, 40.0)))
single("reserve_export_dv", mutate=export, direct_marketing=True, tariff=np.full(base_slots, 0.0001),
       batkw=dict(initial_soc_pct=80.0, discharge_floor_pct=window(base_slots, 2, 14, 50.0)))
single("reserve_kurz", batkw=dict(initial_soc_pct=90.0, discharge_floor_pct=(60.0, 60.0, 0.0, 70.0)))
single("reserve_spitze", mutate=hold, grid=GridConnection(800.0, None), batkw=dict(peak_shaving=True, initial_soc_pct=60.0,
       discharge_floor_pct=window(base_slots, 0, base_slots, 55.0)))
single("reserve_unter_min", batkw=dict(initial_soc_pct=40.0, min_soc_pct=20.0, discharge_floor_pct=window(base_slots, 0, base_slots, 10.0)))
single("nullwr_kurve_spitze", mutate=gridc, grid=GridConnection(2000.0, None), batkw=dict(peak_shaving=True),
       invkw=dict(max_power_w=0.0, ac_to_dc_efficiency_curve=ACDC))
single("nullwr_kurve_spitze_fein", mutate=gridc, grid=GridConnection(2600.0, None), first_slot_fraction=0.4,
       batkw=dict(peak_shaving=True, charge_power_step_w=100.0), invkw=dict(max_power_w=0.0, ac_to_dc_efficiency_curve=ACDC, max_ac_charge_power_w=9000.0))

# --- Zufallsfälle, dazu Teilläufe und Läufe mit Bezugsladestand ---
batch = None
for k in range(n_random):
    g = np.random.default_rng([99, k])
    n = base_slots if k % 5 else base_slots + int(g.integers(1, 30))
    p = rand_problem(g, n, float(g.choice([0.25, 0.25, 0.5, 1.0])), 1000 + k, nb=5 if k % 16 == 9 else None)
    if k % 2 == 0:  # new in 3b1a6da5: peak shaving and fine steps at a tight grid import limit (own random numbers)
        g2 = np.random.default_rng([55, k])
        batteries = tuple(dataclasses.replace(b, peak_shaving=bool(g2.random() < 0.7),
                                              charge_power_step_w=float(g2.choice([50.0, 130.0, 1000.0])) if g2.random() < 0.7 else None)
                          for b in p.batteries)
        p = dataclasses.replace(p, batteries=batteries, grid=GridConnection(float(g2.choice([0.0, g2.uniform(100, 1500), g2.uniform(500, 9000)])), p.grid.export_limit_w))
    if k % 3 == 0:  # new in release 5ac39467: discharge floors (own random numbers)
        g3 = np.random.default_rng([31, k])
        batteries = tuple(dataclasses.replace(b, discharge_floor_pct=tuple(float(v) if g3.random() < 0.6 else 0.0
                                                                            for v in g3.uniform(0, 100, n - int(g3.integers(0, 4)))))
                          if g3.random() < 0.8 else b for b in p.batteries)
        p = dataclasses.replace(p, batteries=batteries)
    plan = rand_plan(g, p)
    caps = np.array([s.capacity_wh for s in p.batteries + p.vehicles])
    if k % 4 == 1:
        st = int(g.integers(0, n + 1))
        add(f"zufall{k}_ab{st}", p, plan, st, g.uniform(0, 1, len(caps)) * caps)
    elif k % 4 == 2:
        st = int(g.integers(0, 4))
        add(f"zufall{k}_bezug", p, plan, st, g.uniform(0, 1, len(caps)) * caps, np.ascontiguousarray(g.uniform(0, 1, (len(caps), n - st)) * caps[:, None]))
    else:
        add(f"zufall{k}", p, plan)
g = np.random.default_rng(5); p = rand_problem(g, base_slots, 0.25, 5, nb=2); plans = [rand_plan(g, p) for _ in range(5)] + [Plan.idle(p)]
b = simulate_batch(p, plans)
batch = dict(problem=ser_problem(p), plans=[ser_plan(q) for q in plans], expected=[hx(getattr(b, f)) for f in FIELDS[-6:]])

# --- Einzelfunktionen ---
g = np.random.default_rng(77)
sts = [rand_storage(g, v, 12) for v in (False,) * 7 + (True,) * 3] + [StorageParams(capacity_wh=10000.0, charging_efficiency_curve=((0.013, 0.7), (0.5, 0.9)), discharging_efficiency_curve=((0.5, 0.91),))]
ivs = [InverterParams(max_power_w=float(w), battery_index=0, dc_to_ac_efficiency=0.95, ac_to_dc_efficiency=e, dc_to_ac_efficiency_curve=d, ac_to_dc_efficiency_curve=a, max_ac_charge_power_w=m, dc_to_ac_efficiency_reference_load_fraction=r)
       for w, e, d, a, m, r in ((15000, .94, DCAC, ACDC, None, .06), (5000, 1., None, None, 2500., .06), (8000, 0., DCAC[:2], ACDC[:2], 0., .3), (0, .9, DCAC, ACDC, 4000., .06),
                                (12000, .9, ((.5, .93),), ((.5, .9),), None, .06), (10000, .9, ((0.0, .5), (.1, .99), (.2, .6), (1., .9)), ((0.0, .5), (.1, .99), (.2, .6), (1., .9)), None, .15))]
ivs.append(InverterParams(max_power_w=5000.0, battery_index=None))
F, T, R, A = sto.pack_storages(tuple(sts), 0.25, 12); IF, CX, CY = inv.pack_inverters(tuple(ivs))
axis, levels, values = load_table()
calls = {k: [] for k in "discharge charge rest wr direkt ac boden".split()}
for _ in range(n_calls):
    s = int(g.integers(len(sts))); i = int(g.integers(len(ivs))); cap = F[s, 0]; scale = float(g.choice([1.0, g.uniform(0.02, 1)])); h = 0.25
    soc0 = float(g.choice([g.uniform(0, 1.02) * cap, cap, 0.0], p=[.9, .05, .05])); already = float(g.choice([0.0, g.uniform(0, 600)])); done = already * 0.9
    req = float(g.choice([g.uniform(0, 50), g.uniform(0, 8000)])); lim = float(g.choice([1.0, 0.5, g.uniform(0, 1)]))
    fr = [float(x) for x in (s, i, soc0, already, done, req, lim, h, scale)]
    soc = np.array([0.0] * len(sts)); soc[s] = soc0; raw = np.zeros(len(sts)); raw[s] = already; dc = np.zeros(len(sts)); dc[s] = done
    o = sto.discharge(F, T, soc, raw, dc, s, req, h, scale, lim); calls["discharge"] += fr + [*o, soc[s], raw[s], dc[s]]
    soc[s], raw[s], dc[s] = soc0, already, done
    o = core.discharge_to_ac(F, T, soc, raw, dc, IF, CX, CY, i, s, req, lim, h, scale); calls["ac"] += fr + [*o, soc[s], raw[s], dc[s]]
    by = bool(g.random() < 0.5); capr = float(g.choice([math.inf, g.uniform(0, 3000)]))
    soc[s], raw[s], dc[s] = soc0, already, done; cr = np.full(len(sts), capr)
    o = sto.charge(F, T, R, soc, raw, dc, cr, s, req, lim, by, h, scale); calls["charge"] += fr + [1.0 if by else 0.0, capr, *o, soc[s], raw[s], dc[s]]
    calls["rest"] += fr + [sto.discharge_slot_cap_wh(F, T, soc0, s, h, scale), sto.discharging_efficiency_at(F, T, s, req, scale),
                           sto.rated_discharge_energy_dc_wh(F, T, s, scale), sto.remaining_discharge_energy_dc_wh(F, T, soc0, already, s, h, scale),
                           core.rated_export_energy_ac_wh(F, T, IF, CX, CY, i, s, lim, h, scale)]  # new in 097d796a
    g4 = np.random.default_rng([13, len(calls["boden"])])  # new in release 5ac39467: discharge floor
    fl = float(g4.choice([0.0, g4.uniform(0, 1.05) * cap, soc0, sts[s].min_soc_pct / 100.0 * cap * 0.5]))
    soc[s], raw[s], dc[s] = soc0, already, done
    o1 = sto.discharge(F, T, soc, raw, dc, s, req, h, scale, lim, fl); b1 = [*o1, soc[s], raw[s], dc[s]]
    soc[s], raw[s], dc[s] = soc0, already, done
    o2 = core.discharge_to_ac(F, T, soc, raw, dc, IF, CX, CY, i, s, req, lim, h, scale, fl); b2 = [*o2, soc[s], raw[s], dc[s]]
    calls["boden"] += fr + [fl] + b1 + b2 + [sto.remaining_discharge_energy_dc_wh(F, T, soc0, already, s, h, scale, fl)]
    nd, na = int(IF[i, inv.F_DC_TO_AC_POINTS]), int(IF[i, inv.F_AC_TO_DC_POINTS]); rated = IF[i, 0] * h * scale
    up = float(g.choice([req, req * 0.97, req * 0.5, 1e9]))
    calls["wr"] += fr + [up, inv.dc_to_ac_efficiency_at(IF, CX, CY, i, req, h, scale), inv.ac_charge_factor(IF, F[s, 3], i, lim),
                         inv.solve_ac_for_dc_energy(CX, CY, i, nd, req, rated, up) if nd else 0.0,
                         inv.solve_ac_for_charge_dc_energy(CX, CY, i, na, req, rated) if na else 0.0]
    ml = float(g.choice([g.uniform(0, 5000), 0.0, axis[int(g.integers(len(axis)))], -3.0, g.uniform(3400, 20000), axis[-1]], p=[.6, .04, .15, .02, .15, .04])); pw = float(g.choice([g.uniform(0, 15000), 0.0, g.uniform(0, 500)], p=[.5, .05, .45]))
    calls["direkt"] += [ml, pw, expected_direct_power_w(ml, pw, axis, levels, values)]
apps = (ApplianceParams((100.5, 200.25, 0.1)), ApplianceParams((1.1,), (5.0, 6.5, 7.75)), ApplianceParams((3.3,) * 5, tuple(float(x) for x in range(14))))
RE, RS, PI = app.pack_appliances(apps, 12)
loads = []
for a, starts in ((0, [0, 1, 11, -1]), (0, [12, 13]), (1, [2, 2, 5]), (2, [8, 10, -2]), (2, [])):
    out = np.full(12, 9.9); app.appliance_load_wh(RE, RS, PI, np.array(starts, dtype=np.int64), a, 12, out)
    loads.append(dict(a=a, starts=starts, out=hx(out)))
unit = dict(storages=[ser_storage(s) for s in sts], inverters=[ser_inverter(i) for i in ivs], appliances=[dict(run=hx(a.run_energy_wh), pinned=opt(a.pinned_load_wh)) for a in apps],
            fields=hx(F), tables=hx(T), rates=hx(R), available=hx(A), ifields=hx(IF), cx=hx(CX), cy=hx(CY), run=hx(RE), slots=[int(v) for v in RS], pinned=hx(PI),
            reference=hx([inv.reference_dc_to_ac_efficiency(i, 0.25) for i in ivs[:-1]]), calls={k: hx(v) for k, v in calls.items()}, loads=loads)
plat = f"{platform.system()}/{platform.machine()}, numpy {np.__version__}"
json.dump(dict(platform=plat, cases=cases, batch=batch, unit=unit), open((os.makedirs(target, exist_ok=True) or os.path.join(target, "kern_soll.json")), "w"), separators=(",", ":"))
print(plat, "|", len(cases), "Fälle;", n_calls, "Einzelaufrufe je Gruppe; Abdeckung (Slots ungleich 0):", stats)
