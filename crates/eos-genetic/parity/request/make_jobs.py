#!/usr/bin/env python3
"""Testaufträge für die Parität der Eingabeschicht erzeugen.

(a) aus echten Prod-Schnappschüssen (~/Projects/eos-bench/capture/snap-*): was DVhubs
    EOS-Fassade (eos-remote.js, runRemote) für diesen Stand geschickt hätte – Konfiguration
    in REMOTE_FORWARD_PATHS-Reihenfolge mit den Gerätefeldern, die eos-config-sync.js setzt,
    Prognosen als DataFrame-JSON (UTC-„Z“, Fenster jetzt−6 h … jetzt+8 d, höchstens 2000 Zeilen).
(b) synthetische Fälle (Raster, Lücken, Sommer-/Winterzeit, E-Auto, Vollladung, Geräte,
    Warmstart, Fehlerfälle).
(c) vorhandene echte DVhub-Aufträge parity/fixtures/dvhub-job-*.json.

Ausgabe: parity/fixtures/request/<fall>.job.json und cases.json ({name, now, last_solution}).
"""

import glob
import json
import math
import os
from datetime import datetime, timedelta, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.normpath(os.path.join(HERE, "..", "fixtures", "request"))
CAPTURE = os.path.expanduser("~/Projects/eos-bench/capture")
UTC = timezone.utc

REMOTE_FORWARD_PATHS = [
    "devices/max_batteries", "devices/max_inverters", "devices/batteries", "devices/inverters",
    "devices/max_electric_vehicles", "devices/electric_vehicles", "devices/max_home_appliances",
    "devices/home_appliances", "general/timezone_override", "optimization/algorithm",
    "optimization/genetic/interval_sec", "optimization/genetic/horizon_hours", "optimization/genetic/generations",
    "optimization/genetic/individuals", "optimization/self_consumption_interpolator", "pvforecast/provider",
    "load/provider", "elecprice/provider", "feedintariff/provider", "feedintariff/direct_marketing_enabled",
]
COLUMNS = {
    "PVForecastImport": "pvforecast_ac_power",
    "LoadImport": "loadforecast_power_w",
    "ElecPriceImport": "elecprice_marketprice_wh",
    "FeedInTariffImport": "feed_in_tariff_wh",
}
BAT_FIELDS = ["device_id", "capacity_wh", "charging_efficiency", "discharging_efficiency",
              "levelized_cost_of_storage_amt_kwh", "max_charge_power_w", "min_charge_power_w", "charge_rates",
              "min_soc_percentage", "max_soc_percentage"]
EV_FIELDS = BAT_FIELDS + ["min_soc_deadline_datetime", "charge_start_datetime"]
INV_FIELDS = ["device_id", "max_power_w", "battery_id", "ac_to_dc_efficiency", "dc_to_ac_efficiency",
              "dc_to_ac_efficiency_curve", "dc_to_ac_efficiency_reference_load_fraction", "max_ac_charge_power_w",
              "max_grid_import_power_w"]


def iso_z(dt):
    return dt.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def frame(provider, rows, tz="Europe/Berlin"):
    col = COLUMNS[provider]
    return {"data": {iso_z(t): {col: v} for t, v in rows}, "dtypes": {col: "float64"}, "tz": tz, "datetime_columns": []}


def facade_rows(series, now):
    """predictionsForJob(): jetzt−6 h … jetzt+8 d, sortiert, höchstens 2000, nur endliche Werte."""
    out = []
    for ts, v in series:
        if not isinstance(v, (int, float)) or not math.isfinite(v):
            continue
        if now - timedelta(hours=6) <= ts <= now + timedelta(days=8):
            out.append((ts, v))
    out.sort(key=lambda x: x[0])
    return out[:2000]


def pick(d, fields):
    return {k: d[k] for k in fields if k in d}


def snapshot_jobs():
    cases = []
    base_cfg = None
    for snap in sorted(glob.glob(os.path.join(CAPTURE, "snap-*"))):
        name = os.path.basename(snap)
        cfg_path = os.path.join(snap, "prod_config_live.json")
        if os.path.exists(cfg_path):
            cfg = json.load(open(cfg_path))
            base_cfg = base_cfg or cfg
        else:
            cfg = base_cfg
        stamp = name.split("-")[1]
        if stamp.endswith("Z"):
            now = datetime.strptime(stamp, "%Y%m%dT%H%M%SZ").replace(tzinfo=UTC)
        else:
            # Ortszeit Berlin (Winterzeit, +01:00) im Namen.
            now = datetime.strptime(stamp, "%Y%m%dT%H%M").replace(tzinfo=timezone(timedelta(hours=1)))
            now = now + timedelta(seconds=17)
        dev = cfg["devices"]
        config = {}
        config["devices/max_batteries"] = len(dev["batteries"])
        config["devices/max_inverters"] = len(dev["inverters"])
        config["devices/batteries"] = {k: pick(v, BAT_FIELDS) for k, v in dev["batteries"].items()}
        config["devices/inverters"] = {k: pick(v, INV_FIELDS) for k, v in dev["inverters"].items()}
        evs = dev.get("electric_vehicles") or {}
        config["devices/max_electric_vehicles"] = len(evs)
        config["devices/electric_vehicles"] = {k: pick(v, EV_FIELDS) for k, v in evs.items()}
        config["devices/max_home_appliances"] = 0
        config["devices/home_appliances"] = {}
        config["general/timezone_override"] = cfg["general"].get("timezone_override") or "Europe/Berlin"
        config["optimization/algorithm"] = "GENETIC"
        g = cfg["optimization"]["genetic"]
        config["optimization/genetic/interval_sec"] = g["interval_sec"]
        config["optimization/genetic/horizon_hours"] = g["horizon_hours"]
        config["optimization/genetic/generations"] = g["generations"]
        config["optimization/genetic/individuals"] = g["individuals"]
        config["optimization/self_consumption_interpolator"] = cfg["optimization"].get("self_consumption_interpolator", "numpy")
        for sec in ("pvforecast", "load", "elecprice", "feedintariff"):
            config[f"{sec}/provider"] = cfg[sec]["provider"]
        config["feedintariff/direct_marketing_enabled"] = bool(cfg["feedintariff"].get("direct_marketing_enabled"))
        predictions = {}
        for provider, col in COLUMNS.items():
            data = json.load(open(os.path.join(snap, col + ".json")))["data"]
            series = [(datetime.fromisoformat(k), v) for k, v in data.items()]
            predictions[provider] = frame(provider, facade_rows(series, now))
        soc = {"battery1": 50}
        sp = os.path.join(snap, "soc.json")
        if os.path.exists(sp):
            soc = json.load(open(sp))["soc"]
        for ev in evs:
            soc.setdefault(ev, 40)
        job = {"config": config, "predictions": predictions, "measurements": [], "optimize": {"soc": soc}}
        cases.append((name, job, now.isoformat(), None))
    return cases


# ---------------------------------------------------------------------------------------------
# synthetische Fälle
# ---------------------------------------------------------------------------------------------

BERLIN_WINTER = timezone(timedelta(hours=1))


def series(start, hours, step, fn):
    n = int(hours * 3600 / step)
    return [(start + timedelta(seconds=i * step), fn(i, i * step / 3600.0)) for i in range(n)]


def pv_fn(i, h):
    x = (h % 24) - 12.0
    return max(0.0, 6000.0 * math.cos(x / 7.0 * math.pi / 2)) if abs(x) < 7 else 0.0


def load_fn(i, h):
    return 350.0 + 120.0 * math.sin(h / 3.7) + (i % 7) * 13.3


def price_fn(i, h):
    ct = 22.0 + 9.5 * math.sin(h / 4.1) + (i % 5) * 0.37
    return ct / 100 / 1000  # wie DVhub (JS): ct/kWh → €/Wh


def tariff_fn(i, h):
    return 7.78 / 100 / 1000


def base_config(interval=900, horizon=24, dm=True, extra=None):
    cfg = [
        ["devices/max_batteries", 1],
        ["devices/max_inverters", 1],
        ["devices/batteries", {"battery1": {
            "device_id": "battery1", "capacity_wh": 10000, "charging_efficiency": math.sqrt(0.9),
            "discharging_efficiency": math.sqrt(0.9), "levelized_cost_of_storage_amt_kwh": 0.036,
            "max_charge_power_w": 5000, "min_charge_power_w": 50, "charge_rates": [1.0],
            "min_soc_percentage": 5, "max_soc_percentage": 100}}],
        ["devices/inverters", {"inverter1": {
            "device_id": "inverter1", "max_power_w": 10000, "battery_id": "battery1", "ac_to_dc_efficiency": 1.0,
            "dc_to_ac_efficiency": 0.95, "max_ac_charge_power_w": 0}}],
        ["devices/max_electric_vehicles", 0],
        ["devices/electric_vehicles", {}],
        ["devices/max_home_appliances", 0],
        ["devices/home_appliances", {}],
        ["general/timezone_override", "Europe/Berlin"],
        ["optimization/algorithm", "GENETIC"],
        ["optimization/genetic/interval_sec", interval],
        ["optimization/genetic/horizon_hours", horizon],
        ["optimization/genetic/generations", 200],
        ["optimization/genetic/individuals", 300],
        ["optimization/self_consumption_interpolator", "numpy"],
        ["pvforecast/provider", "PVForecastImport"],
        ["load/provider", "LoadImport"],
        ["elecprice/provider", "ElecPriceImport"],
        ["feedintariff/provider", "FeedInTariffImport"],
        ["feedintariff/direct_marketing_enabled", dm],
    ]
    for p, v in extra or []:
        cfg.append([p, v])
    return cfg


def set_cfg(cfg, path, value):
    for pair in cfg:
        if pair[0] == path:
            pair[1] = value
            return cfg
    cfg.append([path, value])
    return cfg


def preds(start, hours=72, pv_step=900, load_step=900, price_step=900, tariff_step=900, tz="Europe/Berlin", mutate=None):
    p = {
        "PVForecastImport": series(start, hours, pv_step, pv_fn),
        "LoadImport": series(start, hours, load_step, load_fn),
        "ElecPriceImport": series(start, min(hours, 48), price_step, price_fn),
        "FeedInTariffImport": series(start, min(hours, 48), tariff_step, tariff_fn),
    }
    if mutate:
        mutate(p)
    return {k: frame(k, v, tz) for k, v in p.items()}


def job(cfg, predictions, optimize=None, measurements=None):
    return {"config": cfg, "predictions": predictions, "measurements": measurements or [], "optimize": {"soc": {"battery1": 55}} if optimize is None else optimize}


def synthetic():
    c = []
    day = datetime(2026, 11, 10, 0, 0, tzinfo=BERLIN_WINTER)
    p0 = day - timedelta(hours=6)
    now = "2026-11-10T12:07:31.250+01:00"

    c.append(("s900_q15", job(base_config(900), preds(p0)), now, None))
    c.append(("s3600_q15", job(base_config(3600), preds(p0)), now, None))
    c.append(("s900_hourly", job(base_config(900), preds(p0, pv_step=3600, load_step=3600, price_step=3600, tariff_step=3600)), now, None))
    c.append(("s3600_hourly", job(base_config(3600), preds(p0, pv_step=3600, load_step=3600, price_step=3600, tariff_step=3600)), now, None))
    c.append(("s900_mixed", job(base_config(900, 30), preds(p0, load_step=3600, tariff_step=3600)), "2026-11-10T00:00:00+01:00", None))
    c.append(("s3600_halfhour_now", job(base_config(3600, 12), preds(p0, pv_step=1800)), "2026-11-10T13:59:59.999+01:00", None))

    def gap_tail(p):  # Lücke hinter dem Steuerzeitraum: Lauf geht durch
        p["LoadImport"] = [r for r in p["LoadImport"] if not (datetime(2026, 11, 11, 20, tzinfo=BERLIN_WINTER) <= r[0] < datetime(2026, 11, 11, 21, 30, tzinfo=BERLIN_WINTER))]
    c.append(("gap_tail", job(base_config(900, 24), preds(p0, mutate=gap_tail)), now, None))

    def gap_ctrl(p):  # Lücke im Steuerzeitraum: Fehler
        p["ElecPriceImport"] = [r for r in p["ElecPriceImport"] if r[0] != datetime(2026, 11, 10, 18, 15, tzinfo=BERLIN_WINTER)]
    c.append(("gap_ctrl", job(base_config(900, 24), preds(p0, mutate=gap_ctrl)), now, None))
    c.append(("gap_ctrl_hourly", job(base_config(3600, 24), preds(p0, mutate=gap_ctrl)), now, None))

    # NaN-Stützstelle (PV mit zweiter Spalte, ac = null) im Schwanz und im Steuerzeitraum.
    def pv_nan(stamps):
        def m(p):
            rows = {}
            for t, v in p["PVForecastImport"]:
                rows[t] = {"pvforecast_ac_power": None if t in stamps else v, "pvforecast_dc_power": v * 1.05}
            p["_pv_rows"] = rows
        return m

    def with_pv_rows(pr, mut):
        out = preds(p0)
        p = {"PVForecastImport": series(p0, 72, 900, pv_fn)}
        mut(p)
        out["PVForecastImport"] = {"data": {iso_z(t): r for t, r in p["_pv_rows"].items()}, "dtypes": {"pvforecast_ac_power": "float64", "pvforecast_dc_power": "float64"}, "tz": "Europe/Berlin", "datetime_columns": []}
        return out
    c.append(("nan_tail", job(base_config(900, 12), with_pv_rows(None, pv_nan({datetime(2026, 11, 11, 9, 0, tzinfo=BERLIN_WINTER)}))), now, None))
    c.append(("nan_ctrl", job(base_config(900, 12), with_pv_rows(None, pv_nan({datetime(2026, 11, 10, 13, 30, tzinfo=BERLIN_WINTER)}))), now, None))
    c.append(("null_only_row", job(base_config(900, 12), (lambda pr: (pr["LoadImport"]["data"].__setitem__(next(iter(pr["LoadImport"]["data"])), {"loadforecast_power_w": None}), pr)[1])(preds(p0))), now, None))

    # Unregelmäßiges Raster (Ausreißer 5 min) und sub-sekündliche Zeitstempel.
    def irregular(p):
        p["PVForecastImport"].append((datetime(2026, 11, 10, 15, 5, tzinfo=BERLIN_WINTER), 1234.5))
        p["PVForecastImport"].sort(key=lambda x: x[0])
    c.append(("irregular_5min", job(base_config(900, 12), preds(p0, mutate=irregular)), now, None))

    # Sommer-/Winterzeit
    fall = datetime(2026, 10, 24, 18, 0, tzinfo=UTC)
    c.append(("dst_fall_before", job(base_config(900, 24), preds(fall, hours=80)), "2026-10-25T01:40:00+02:00", None))
    c.append(("dst_fall_repeat", job(base_config(900, 24), preds(fall, hours=80)), "2026-10-25T02:20:00+01:00", None))
    c.append(("dst_fall_hourly_3600", job(base_config(3600, 24), preds(fall, hours=80, pv_step=3600, load_step=3600, price_step=3600, tariff_step=3600)), "2026-10-25T02:59:00+02:00", None))
    c.append(("dst_fall_evening", job(set_cfg(base_config(900, 24), "prediction/hours", 30), preds(fall, hours=80)), "2026-10-24T21:10:00+02:00", None))
    spring = datetime(2026, 3, 28, 18, 0, tzinfo=UTC)
    c.append(("dst_spring_before", job(base_config(900, 24), preds(spring, hours=80)), "2026-03-29T01:50:00+01:00", None))
    c.append(("dst_spring_after", job(base_config(3600, 24), preds(spring, hours=80)), "2026-03-29T03:05:00+02:00", None))
    c.append(("dst_spring_hourly", job(set_cfg(base_config(900, 20), "prediction/hours", 21), preds(spring, hours=80, pv_step=3600, load_step=3600)), "2026-03-28T23:30:00+01:00", None))

    # E-Auto mit Abfahrt und Ladestart, SoC aus dem Rumpf
    ev = {"ev11": {"device_id": "ev11", "capacity_wh": 50000, "charging_efficiency": 0.88, "discharging_efficiency": 0.88,
                   "max_charge_power_w": 11000, "min_charge_power_w": 50, "charge_rates": [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0],
                   "min_soc_percentage": 80, "max_soc_percentage": 100,
                   "min_soc_deadline_datetime": "2026-11-11T06:30:00.000Z", "charge_start_datetime": "2026-11-10T17:45:00Z"}}
    cfg = base_config(900, 30, extra=[["prediction/hours", 72]])
    set_cfg(cfg, "devices/max_electric_vehicles", 1)
    set_cfg(cfg, "devices/electric_vehicles", ev)
    c.append(("ev_deadline", job(cfg, preds(p0), {"soc": {"battery1": 37, "ev11": 22}}), now, None))
    ev2 = json.loads(json.dumps(ev))
    ev2["ev11"]["min_soc_deadline_datetime"] = "2026-11-11T07:00:00"  # ohne Zone = Ortszeit
    ev2["ev11"]["charge_start_datetime"] = None
    ev2["ev11"]["min_soc_max_duration_h"] = 9.5
    cfg = base_config(900, 30)
    set_cfg(cfg, "devices/max_electric_vehicles", 1)
    set_cfg(cfg, "devices/electric_vehicles", ev2)
    c.append(("ev_naive_deadline_no_ev_soc", job(cfg, preds(p0), {"soc": {"battery1": 37}}), now, None))

    # P4 E: Wertstufen über dem Ziel-SoC am E-Auto (gültig, leer/null, Ziel schon erreicht, abgelehnt).
    def ev_cfg(**fields):
        e = json.loads(json.dumps(ev))
        e["ev11"].update(fields)
        cfg = base_config(900, 30)
        set_cfg(cfg, "devices/max_electric_vehicles", 1)
        set_cfg(cfg, "devices/electric_vehicles", e)
        return cfg
    ev_soc = {"soc": {"battery1": 37, "ev11": 22}}
    c.append(("ev_soc_value_steps", job(ev_cfg(soc_value_steps=[[85, 0.25], [95, 0.12]]), preds(p0), ev_soc), now, None))
    c.append(("ev_soc_value_empty", job(ev_cfg(soc_value_steps=[]), preds(p0), ev_soc), now, None))
    c.append(("ev_soc_value_null", job(ev_cfg(soc_value_steps=None), preds(p0), ev_soc), now, None))
    c.append(("ev_soc_value_reached", job(ev_cfg(soc_value_steps=[[100, 0.2]]), preds(p0), {"soc": {"battery1": 37, "ev11": 90}}), now, None))
    c.append(("err_ev_soc_value_rising", job(ev_cfg(soc_value_steps=[[85, 0.1], [95, 0.2]]), preds(p0), ev_soc), now, None))
    c.append(("err_ev_soc_value_unsorted", job(ev_cfg(soc_value_steps=[[95, 0.2], [85, 0.1]]), preds(p0), ev_soc), now, None))
    c.append(("err_ev_soc_value_range", job(ev_cfg(soc_value_steps=[[120, 0.1]]), preds(p0), ev_soc), now, None))
    c.append(("err_ev_soc_value_negative", job(ev_cfg(soc_value_steps=[[90, -0.1]]), preds(p0), ev_soc), now, None))
    c.append(("ev_soc_value_infinite_dropped", job(ev_cfg(soc_value_steps=[[90, 1e307]]), preds(p0), ev_soc), now, None))
    sv_bat = json.loads(json.dumps(base_config(900, 24)[2][1]))
    sv_bat["battery1"]["soc_value_steps"] = [[90, 0.2]]
    c.append(("battery_soc_value_steps", job(set_cfg(base_config(900, 24), "devices/batteries", sv_bat), preds(p0)), now, None))

    # P4 C/D: Netzbezugsgrenze am Wechselrichter (D hat kein Eingabefeld, wirkt über die Grenze).
    def limit_cfg(limit):
        inv = json.loads(json.dumps(base_config(900, 24)[3][1]))
        inv["inverter1"]["max_grid_import_power_w"] = limit
        cfg = ev_cfg(soc_value_steps=[[85, 0.25]])
        return set_cfg(cfg, "devices/inverters", inv)
    c.append(("gridlimit_8000_ev", job(limit_cfg(8000), preds(p0), ev_soc), now, None))
    c.append(("gridlimit_zero", job(limit_cfg(0), preds(p0), ev_soc), now, None))
    c.append(("gridlimit_negzero", job(limit_cfg(-0.0), preds(p0), ev_soc), now, None))
    c.append(("err_gridlimit_bool", job(limit_cfg(True), preds(p0), ev_soc), now, None))
    c.append(("err_gridlimit_negative", job(limit_cfg(-5), preds(p0), ev_soc), now, None))

    # Vollladung (Messwerte des SoC im Auftrag). P4: rc3 kennt full_charge_* nicht (#1486 ist main).
    bat = base_config(3600, 24)[2][1]
    fb = json.loads(json.dumps(bat))
    fb["battery1"].update({"full_charge_interval_days": 14, "full_charge_soc_percentage": 100, "full_charge_detect_percentage": 98,
                           "full_charge_allow_grid": True, "max_soc_percentage": 90})
    cfg = set_cfg(base_config(3600, 24), "devices/batteries", fb)
    meas = [{"key": "battery1-soc-factor", "datetime": "2026-10-27T13:00:00Z", "value": 0.99},
            {"key": "battery1-soc-factor", "datetime": "2026-11-02T13:00:00Z", "value": 0.5},
            {"key": "battery1-soc-factor", "datetime": "2026-11-10T11:05:00.500Z", "value": 0.43}]
    c.append(("fullcharge_due_grid", job(cfg, preds(p0), {}, meas), now, None))
    fb2 = json.loads(json.dumps(fb))
    fb2["battery1"].update({"full_charge_interval_days": 20.5, "full_charge_allow_grid": False})
    cfg = set_cfg(base_config(3600, 24), "devices/batteries", fb2)
    c.append(("fullcharge_oldest_pv_only", job(cfg, preds(p0), {}, meas[1:]), now, None))
    fb3 = json.loads(json.dumps(fb))
    fb3["battery1"].update({"full_charge_interval_days": 15})
    cfg = set_cfg(base_config(3600, 24), "devices/batteries", fb3)
    c.append(("fullcharge_not_due_stale_soc", job(cfg, preds(p0), {}, meas[:2]), now, None))

    # SoC aus frischem Messwert, veraltet, fehlend
    m_fresh = [{"key": "battery1-soc-factor", "datetime": "2026-11-10T11:04:00Z", "value": 0.29},
               {"key": "battery1-soc-factor", "datetime": "2026-11-10T11:06:00Z", "value": 0.31}]
    c.append(("soc_measured_fresh", job(base_config(900, 24), preds(p0), {}, m_fresh), now, None))
    c.append(("soc_measured_stale", job(base_config(900, 24), preds(p0), {}, [{"key": "battery1-soc-factor", "datetime": "2026-11-10T10:50:00Z", "value": 0.8}]), now, None))
    c.append(("soc_missing", job(base_config(900, 24), preds(p0), {}), now, None))

    # P4/R3: rc3-Verhalten der Anfrage, klein gehalten (Stundenraster, 12 h + 24 h Prognose).
    small = lambda extra=None: base_config(3600, 12, extra=[["prediction/hours", 24]] + (extra or []))  # noqa: E731
    sp0 = preds(p0, hours=48, pv_step=3600, load_step=3600, price_step=3600, tariff_step=3600)
    # rc3 ohne #1447: der jüngste Datensatz im Fenster zählt, auch wenn er keinen SoC trägt → 0 %.
    m_newer = [{"key": "battery1-soc-factor", "datetime": "2026-11-10T11:04:00Z", "value": 0.29},
               {"key": "battery1-power-l1-w", "datetime": "2026-11-10T11:06:00Z", "value": 1200.0}]
    c.append(("soc_measured_newer_record", job(small(), sp0, {}, m_newer), now, None))
    # Strafen-Prüfung beim Setzen (_reject_bool_penalty, _validate_penalties): erst ein gültiger Wert, dann
    # nur abgelehnte – ein fälschlich angenommener würde den gültigen überschreiben.
    pen = "optimization/genetic/penalties"
    c.append(("penalties_checked", job(small([
        [pen, {"grid_import_limit_excess": "5", "ev_soc_miss": True}],
        [pen, {"grid_import_limit_excess": True}],
        [pen + "/grid_import_limit_excess", -1],
        [pen, {"grid_import_limit_excess": "inf"}],
        [pen, {"grid_import_limit_excess": "abc"}],
        [pen, {"grid_import_limit_excess": -0.5}],
        [pen, {"grid_import_limit_excess": None}],
    ]), sp0), now, None))
    # #1486 ist main: full_charge_*/cell_chemistry nimmt rc3 an und verwirft sie (extra="ignore"), auch ungültige.
    fbad = json.loads(json.dumps(base_config(3600, 12)[2][1]))
    fbad["battery1"].update({"full_charge_soc_percentage": 500, "full_charge_interval_days": -3, "cell_chemistry": "XYZ",
                             "full_charge_allow_grid": "kaputt"})
    c.append(("fullcharge_invalid_ignored", job(set_cfg(small(), "devices/batteries", fbad), sp0), now, None))
    # Tiefpfad auf ein main-Feld: rc3 kennt den Schlüssel nicht (Review 5710e17 [P2]); der gültige Wert danach zählt.
    c.append(("fullcharge_deep_path_rejected", job(small([
        ["devices/batteries/battery1/full_charge_detect_percentage", 98],
        ["devices/batteries/battery1/cell_chemistry", "LFP"],
        ["devices/batteries/battery1/max_soc_percentage", 90],
    ]), sp0), now, None))
    # Unbekannte Pfade auf allen Ebenen (Review 00dd9e7 [P3]): rc3 antwortet auf jeden abgelehnten PUT mit 400.
    c.append(("err_put_unknown_paths", job(small([
        ["gibt/es/nicht", 1],
        ["general/foo", 1],
        ["optimization/nonsense", 1],
        ["optimization/genetic/nonsense", 5],
        ["devices/foo", 1],
        ["prediction/foo", 1],
        ["ems/foo", 1],
        ["devices/inverters/inverter1/foo", 1],
        ["devices/batteries/battery1/foo", 1],
    ]), sp0), now, None))
    # (rc3 legt bei einem Tiefpfad unter einem fehlenden Gerät das Gerät trotz Ablehnung an – nicht nachgebildet.)
    # Ganzer Abschnitt devices in einem PUT (Review 9f70eb5 [P2]), danach ein Tiefpfad unter einem Zahlenfeld.
    whole = {"max_batteries": 1, "max_inverters": 1, "max_electric_vehicles": 0, "max_home_appliances": 0,
             "batteries": base_config(3600, 12)[2][1], "inverters": base_config(3600, 12)[3][1],
             "electric_vehicles": {}, "home_appliances": {}}
    whole["batteries"] = json.loads(json.dumps(whole["batteries"]))
    whole["batteries"]["battery1"]["max_soc_percentage"] = 85
    c.append(("put_whole_devices_section", job(small([["devices", whole], ["devices/max_batteries/x", 1]]), sp0), now, None))
    # E mit Lax-Zahlen (Text/Ganzzahl → float), Ziel nicht erreicht.
    lax = ev_cfg(soc_value_steps=[[85, "0.25"], ["95", 0.12]])
    lax = [p for p in lax if p[0] not in ("optimization/genetic/interval_sec", "optimization/genetic/horizon_hours")]
    lax += [["optimization/genetic/interval_sec", 3600], ["optimization/genetic/horizon_hours", 12], ["prediction/hours", 24]]
    c.append(("ev_soc_value_lax", job(lax, sp0, ev_soc), now, None))
    # Grenze als Text "-0" → +0 W, danach false (abgelehnt, die "-0"-Fassung bleibt).
    inv0 = json.loads(json.dumps(base_config(3600, 12)[3][1]))
    inv0["inverter1"]["max_grid_import_power_w"] = "-0"
    invf = json.loads(json.dumps(inv0))
    invf["inverter1"]["max_grid_import_power_w"] = False
    c.append(("gridlimit_text_negzero_then_false", job(small([["devices/inverters", inv0], ["devices/inverters", invf]]), sp0), now, None))

    # Haushaltsgeräte mit Fenster und erledigten Zyklen
    apps = {"dishwasher": {"device_id": "dishwasher", "consumption_wh": 1500, "duration_h": 2, "earliest_start_datetime": "2026-11-10T11:30:00Z", "deadline_datetime": "2026-11-11T05:00:00Z"},
            "washer": {"device_id": "washer", "consumption_wh": 900, "duration_h": 1, "num_cycles": 2}}
    cfg = base_config(3600, 24)
    set_cfg(cfg, "devices/max_home_appliances", 2)
    set_cfg(cfg, "devices/home_appliances", apps)
    meas = [{"key": "washer.cycles_completed", "datetime": "2026-11-09T20:00:00Z", "value": 2},
            {"key": "washer.cycles_completed", "datetime": "2026-11-10T09:00:00.250Z", "value": 1},
            {"key": "dishwasher.cycles_completed", "datetime": "2026-11-10T12:00:00Z", "value": 1}]
    c.append(("appliances_cycles", job(cfg, preds(p0), None, meas), now, None))
    cfg2 = json.loads(json.dumps(cfg))
    meas2 = meas + [{"key": "washer.cycles_completed", "datetime": "2026-11-10T10:00:00Z", "value": 3}]
    c.append(("appliances_bad_count", job(cfg2, preds(p0), None, meas2), now, None))

    # Warmstart
    genome = [float(i % 7) for i in range(200)]
    c.append(("warm_body_only", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 55}, "start_solution": genome}), now, None))
    c.append(("warm_body_dt", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 55}, "start_solution": genome, "start_solution_datetime": "2026-11-10T11:45:00+01:00"}), now, None))
    c.append(("warm_last_solution", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 55}}), now, {"start_solution": genome, "start_solution_datetime": "2026-11-10T10:30:00Z"}))
    c.append(("warm_short", job(base_config(900, 24), preds(p0), {"start_solution": [1.0]}), now, None))

    # Prognosehorizont-Grenzen
    c.append(("pred_hours_equal_horizon", job(base_config(900, 24, extra=[["prediction/hours", 24]]), preds(p0)), now, None))
    c.append(("pred_hours_too_short", job(base_config(900, 24, extra=[["prediction/hours", 12]]), preds(p0)), now, None))
    c.append(("pred_hours_zero", job(base_config(900, 24, extra=[["prediction/hours", 0]]), preds(p0)), now, None))
    c.append(("horizon_zero", job(base_config(900, 0), preds(p0)), now, None))
    c.append(("price_short", job(base_config(900, 36), preds(p0)), now, None))

    # Zeitzone UTC, Wechselrichter mit Kurve und Netzbezugsgrenze, DM aus, Strafwerte, Seed
    cfg = base_config(900, 24, dm=False, extra=[["optimization/genetic/seed", 42], ["optimization/genetic/penalties", {"ev_soc_miss": 12, "ac_charge_break_even": "1.5"}],
                                               ["optimization/genetic/terminal_value_mode", "FIXED"], ["optimization/genetic/terminal_value_euro_per_kwh", 0.21],
                                               ["prediction/historic_hours", 0], ["ems/mode", "DISABLED"], ["database/autosave_interval_sec", None], ["measurement/historic_hours", 48]])
    set_cfg(cfg, "general/timezone_override", "UTC")
    set_cfg(cfg, "devices/inverters", {"inverter1": {"device_id": "inverter1", "max_power_w": 24000.0, "battery_id": "battery1", "ac_to_dc_efficiency": 1.0,
                                                     "dc_to_ac_efficiency": 0.906, "dc_to_ac_efficiency_curve": [[0.0367, 0.908], [0.1303, 0.953], [0.9202, 0.888]],
                                                     "dc_to_ac_efficiency_reference_load_fraction": 0.5884, "max_ac_charge_power_w": 12000, "max_grid_import_power_w": 29000}})
    c.append(("utc_curve_seed", job(cfg, preds(p0, tz="UTC")), "2026-11-10T23:59:59Z", None))

    # Vom Rumpf gelieferte Prognosen
    sup = {"pv_forecast_wh": [1.0] * 200, "gesamtlast": [300.5] * 230, "temperature_forecast": [5.0, None, 7.5]}
    c.append(("body_forecasts", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 55}, "forecasts": sup}), now, None))

    # Fehlerfälle
    two = base_config(900, 24)
    set_cfg(two, "devices/max_batteries", 2)
    b2 = json.loads(json.dumps(two[2][1]))
    b2["battery2"] = dict(b2["battery1"], device_id="battery2")
    set_cfg(two, "devices/batteries", b2)
    c.append(("err_two_batteries", job(two, preds(p0)), now, None))
    mx = base_config(900, 24)
    set_cfg(mx, "devices/max_batteries", 0)
    c.append(("err_max_exceeded", job(mx, preds(p0)), now, None))
    c.append(("err_unknown_soc", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 50, "zz": 3, "ev9": 1}}), now, None))
    mis = base_config(900, 24)
    set_cfg(mis, "devices/inverters", {"inverter1": {"device_id": "inverter1", "max_power_w": 10000, "battery_id": "battery9"}})
    c.append(("err_inverter_battery", job(mis, preds(p0)), now, None))
    noinv = base_config(900, 24)
    set_cfg(noinv, "devices/inverters", {})
    c.append(("err_no_inverter", job(noinv, preds(p0)), now, None))
    nopow = base_config(900, 24)
    set_cfg(nopow, "devices/inverters", {"inverter1": {"device_id": "inverter1", "battery_id": "battery1"}})
    c.append(("err_inverter_no_power", job(nopow, preds(p0)), now, None))
    c.append(("err_soc_range", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 150}}), now, None))
    c.append(("err_body_extra", job(base_config(900, 24), preds(p0), {"soc": {"battery1": 5}, "foo": 1}), now, None))
    c.append(("err_put_interval", job(base_config(1800, 24), preds(p0)), now, None))
    c.append(("err_put_frac_capacity", job(set_cfg(base_config(900, 24), "devices/batteries", {"battery1": {"capacity_wh": 9999.5}}), preds(p0)), now, None))
    neg = base_config(900, 24)
    set_cfg(neg, "devices/batteries", {"battery1": {"capacity_wh": 9000, "levelized_cost_of_storage_amt_kwh": -0.01}})
    c.append(("err_negative_lcos", job(neg, preds(p0)), now, None))
    c.append(("err_unknown_measurement", job(base_config(900, 24), preds(p0), None, [{"key": "ev11-soc-factor", "datetime": "2026-11-10T11:00:00Z", "value": 0.5}]), now, None))
    noprov = base_config(900, 24)
    noprov = [p for p in noprov if p[0] != "feedintariff/provider"]
    c.append(("err_no_feedin_provider", job(noprov, preds(p0)), now, None))

    def neg_load(p):
        p["LoadImport"] = [(t, -5.0 if t == datetime(2026, 11, 10, 20, 0, tzinfo=BERLIN_WINTER) else v) for t, v in p["LoadImport"]]
    c.append(("err_negative_load", job(base_config(900, 24), preds(p0, mutate=neg_load)), now, None))
    return c


def dvhub_jobs():
    out = []
    for path in sorted(glob.glob(os.path.join(HERE, "..", "fixtures", "dvhub-job-*.json"))):
        j = json.load(open(path))
        now = j.get("now") or (j.get("_capture") or {}).get("capturedAt")
        name = os.path.splitext(os.path.basename(path))[0]
        out.append((name, {k: j[k] for k in ("config", "predictions", "measurements", "optimize") if k in j}, now, j.get("last_solution")))
    return out


def main():
    os.makedirs(OUT, exist_ok=True)
    cases = []
    for name, j, now, last in snapshot_jobs() + synthetic() + dvhub_jobs():
        if now is None:
            continue
        with open(os.path.join(OUT, f"{name}.job.json"), "w") as f:
            json.dump(j, f, separators=(",", ":"))
        cases.append({"name": name, "now": now, "last_solution": last})
    with open(os.path.join(OUT, "cases.json"), "w") as f:
        json.dump(cases, f, indent=1)
    print(len(cases), "Fälle")


if __name__ == "__main__":
    main()
