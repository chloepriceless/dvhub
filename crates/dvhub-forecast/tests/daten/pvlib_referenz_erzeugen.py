#!/usr/bin/env python3
"""Erzeugt pvlib_referenz.json mit dem ECHTEN Node-Skript pv_forecast.py (Node 84694cce,
services/python-bridge/scripts/pv_forecast.py) und pvlib 0.16.1 / pandas 2.3.3 / numpy 2.4.6 / h5py 3.16.0
(python/requirements.lock). Aufruf: python3 pvlib_referenz_erzeugen.py <pfad/pv_forecast.py> > pvlib_referenz.json
Das Wetter ist rein rechnerisch (Klarhimmel-Skalierung mit festem Wolkenmuster), keine Kundendaten."""
import importlib.util, json, math, sys

spec = importlib.util.spec_from_file_location("pv_forecast", sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
import pandas as pd
import pvlib


def weather(lat, lon, day, step_min, hours, alt_m=0.0):
    """Wetterzeilen im Format der DB (UTC) – Klarhimmel mal Wolkenfaktor, Temperatur- und Windgang."""
    idx = pd.date_range(day, periods=hours * 60 // step_min, freq=f"{step_min}min", tz="UTC")
    cs = pvlib.location.Location(lat, lon, altitude=alt_m).get_clearsky(idx)
    rows = []
    for k, (t, r) in enumerate(cs.iterrows()):
        cloud = 0.35 + 0.65 * abs(math.sin(k * 0.37))  # festes, deterministisches Muster
        hr = t.hour + t.minute / 60
        rows.append({
            "timestamp": t.strftime("%Y-%m-%dT%H:%M:%S.000Z"),
            "ghi": round(r.ghi * cloud, 1), "dni": round(r.dni * cloud * cloud, 1),
            "dhi": round(r.dhi + (r.ghi - r.dhi) * (1 - cloud) * 0.3, 1),
            "temperature": round(8 + 10 * math.sin((hr - 9) / 24 * 2 * math.pi), 1),
            "wind_speed": round(2 + 1.5 * math.sin(k * 0.11), 1),
        })
    return rows


def case(name, lat, lon, day, step, hours, **kw):
    p = {"lat": lat, "lon": lon, "start": day, "periods": 288, "weather": weather(lat, lon, day, step, hours)}
    p.update(kw)
    p.setdefault("strings", [])
    out = m.compute_multi_string(p) if p["strings"] else m.compute_pv_forecast(p)
    return {"name": name, "input": p, "output": out}


cases = [
    case("sommer_56_15min", 48.15, 9.48, "2026-06-21", 15, 24, kwp=10.0, tilt=35, azimuth=180),
    case("winter_60min", 52.52, 13.405, "2026-12-13", 60, 30, kwp=7.5, tilt=35, azimuth=180),
    case("detailliert_drei_flaechen", 51.0, 10.0, "2026-04-03", 30, 24, kwp=18.0, tilt=35, azimuth=180,
         strings=[{"kwp": 6.0, "tiltDeg": 25, "azimuthDeg": 90}, {"kwp": 8.0, "tiltDeg": 40, "azimuthDeg": 180},
                  {"kwp": 4.0, "tiltDeg": 60, "azimuthDeg": 270}]),
    case("flach_und_senkrecht", 47.0, 8.0, "2026-09-22", 60, 24, kwp=5.0, tilt=0, azimuth=180,
         strings=[{"kwp": 2.0, "tiltDeg": 0, "azimuthDeg": 180}, {"kwp": 3.0, "tiltDeg": 90, "azimuthDeg": 180}]),
    case("sueden_kapstadt", -33.92, 18.42, "2026-12-21", 30, 24, kwp=12.0, tilt=30, azimuth=0),
    case("westen_kalifornien", 37.77, -122.42, "2026-03-20", 60, 30, kwp=4.0, tilt=20, azimuth=270),
    case("polartag_nordnorwegen", 69.65, 18.96, "2026-06-21", 60, 24, kwp=3.0, tilt=45, azimuth=180),
    case("polarnacht_nordnorwegen", 69.65, 18.96, "2026-12-21", 60, 24, kwp=3.0, tilt=45, azimuth=180),
    case("aequator", 0.5, 25.0, "2026-03-20", 30, 24, kwp=9.0, tilt=10, azimuth=180),
    case("hoehe_alpen_2000m", 46.5, 10.5, "2026-12-20", 15, 24, kwp=6.0, tilt=60, azimuth=180),
    case("null_kwp", 48.0, 9.0, "2026-06-01", 60, 24, kwp=0.0, tilt=35, azimuth=180),
]
json.dump({"quelle": "pv_forecast.py @84694cce mit pvlib 0.16.1, pandas 2.3.3, numpy 2.4.6", "faelle": cases},
          sys.stdout, separators=(",", ":"))
