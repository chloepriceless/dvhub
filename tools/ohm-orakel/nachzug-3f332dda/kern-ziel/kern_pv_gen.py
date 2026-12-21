"""Sollwerte des Kerns mit PV-Obergrenze je Akku und Slot (EOS v0.4.2, #1692): battery_pv_charge zwischen 0 und 1.

Läuft im Bild eos-main:3f332dda (Linux/aarch64) und nutzt die Kopfzeilen von ../../nachzug-d461b80d/kern-ziel/kern_gen.py
(Serialisierung, Zufallsfälle). Aufruf wie kern_gen.py: <ziel> <zufallsfaelle> <slots> 0; Datei: kern_pv_soll.json
(gleiches Format wie kern_soll.json, aber ohne "unit"). Hex-Bitmuster, keine Rundung.
"""
import os, sys
here = os.path.dirname(os.path.abspath(__file__))
# kern_gen.py liegt im Repo unter nachzug-d461b80d/kern-ziel/; daneben (gleicher Ordner) gilt weiter, falls beide Dateien so bereitgestellt werden.
_kern = [os.path.join(here, "kern_gen.py"), os.path.normpath(os.path.join(here, "..", "..", "nachzug-d461b80d", "kern-ziel", "kern_gen.py"))]
src = open(next((q for q in _kern if os.path.exists(q)), _kern[-1])).read()
head = src.split("# --- gezielte Fälle")[0]
exec(compile(head, "kern_gen_kopf", "exec"))

def single(name, h=0.25, n=base_slots, seed=7, mutate=None, batkw=None, invkw=None, **kw):
    pv, load, price, tariff = series(n, h, seed)
    bat = StorageParams(**{**dict(capacity_wh=44240.0, initial_soc_pct=30.0, min_soc_pct=8.0, max_charge_power_w=15000.0, max_discharge_power_w=15000.0,
                                 charging_efficiency=0.96, discharging_efficiency=0.96, lcos_per_kwh=0.03), **(batkw or {})})
    iv = InverterParams(**{**dict(max_power_w=15000.0, dc_to_ac_efficiency=0.95, ac_to_dc_efficiency=0.94), **(invkw or {})})
    price = kw.pop("price", price); tariff = kw.pop("tariff", tariff); load = kw.pop("load", load)
    p = PlanningProblem(slot_duration_h=h, pv_wh=pv, load_wh=load, import_price_per_wh=price, feed_in_tariff_per_wh=tariff, batteries=(bat,), inverters=(iv,), **kw)
    plan = Plan.idle(p)
    if mutate: mutate(plan)
    add(name, p, plan)

def ceil_const(v):
    def m(q): q.battery_pv_charge[:] = v
    return m
def ceil_ramp(q):
    q.battery_pv_charge[0, :] = np.linspace(0.0, 1.0, q.battery_pv_charge.shape[1])
def ceil_mixed(q):
    q.battery_pv_charge[0, ::3] = 0.0; q.battery_pv_charge[0, 1::3] = 0.07; q.battery_pv_charge[0, 2::3] = 0.5
    q.battery_discharge_limit[0, ::2] = 0.0
def ceil_discharge(q):
    q.battery_pv_charge[:] = 0.2; q.battery_discharge_limit[:] = 1.0

single("pv_obergrenze_halb", mutate=ceil_const(0.5))
single("pv_obergrenze_klein", mutate=ceil_const(0.01))
single("pv_obergrenze_fast_eins", mutate=ceil_const(0.9999))
single("pv_obergrenze_rampe", mutate=ceil_ramp)
single("pv_obergrenze_gemischt", mutate=ceil_mixed)
single("pv_obergrenze_mit_entladen", mutate=ceil_discharge)
single("pv_obergrenze_exportgrenze", mutate=ceil_const(0.3), grid=GridConnection(None, 4000.0))
single("pv_obergrenze_exportgrenze_0", mutate=ceil_mixed, grid=GridConnection(None, 0.0))
single("pv_obergrenze_voll", mutate=ceil_const(0.4), batkw=dict(initial_soc_pct=97.0))
single("pv_obergrenze_leer", mutate=ceil_const(0.4), batkw=dict(initial_soc_pct=8.0), grid=GridConnection(None, 3000.0))
single("pv_obergrenze_kurven", mutate=ceil_mixed, grid=GridConnection(None, 5000.0),
       invkw=dict(dc_to_ac_efficiency_curve=DCAC, ac_to_dc_efficiency_curve=ACDC),
       batkw=dict(charging_efficiency_curve=CC, charge_power_limit_w_by_soc=taper(15000.0)))
single("pv_obergrenze_angebrochen", mutate=ceil_const(0.35), first_slot_fraction=0.137, grid=GridConnection(None, 4000.0))
single("pv_obergrenze_stunde", h=1.0, mutate=ceil_const(0.25), grid=GridConnection(None, 4000.0))
single("pv_obergrenze_nullwr", mutate=ceil_const(0.5), invkw=dict(max_power_w=0.0))

for k in range(n_random):
    g = np.random.default_rng([77, k])
    n = base_slots if k % 5 else base_slots + int(g.integers(1, 30))
    p = rand_problem(g, n, float(g.choice([0.25, 0.25, 0.5, 1.0])), 3000 + k, nb=None if k % 7 else 3)
    if g.random() < 0.7:
        p = dataclasses.replace(p, grid=GridConnection(p.grid.import_limit_w, float(g.choice([0.0, 2000.0, 7000.0]))))
    plan = rand_plan(g, p)
    b = len(p.batteries)
    ceilings = g.choice([0.0, 0.03, 0.2, 0.5, 0.8, 0.999, 1.0, 1.0], size=(b, n))
    plan.battery_pv_charge[:] = np.where(g.random((b, n)) < 0.6, ceilings, plan.battery_pv_charge)
    caps = np.array([s.capacity_wh for s in p.batteries + p.vehicles])
    if k % 4 == 1:
        st = int(g.integers(0, n + 1))
        add(f"pvzufall{k}_ab{st}", p, plan, st, g.uniform(0, 1, len(caps)) * caps)
    else:
        add(f"pvzufall{k}", p, plan)
json.dump(dict(platform=f"{platform.system()}/{platform.machine()}, numpy {np.__version__}", cases=cases, batch=None),
          open((os.makedirs(target, exist_ok=True) or os.path.join(target, "kern_pv_soll.json")), "w"), separators=(",", ":"))
print(len(cases), "Fälle; Abdeckung:", stats)
