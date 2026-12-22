"""Zeitreihe für den Profil-Schatten: alle 2 s /api/status lesen und je Zeile Sekunde seit Start, meter.updatedAt und
victron.updatedAt (relativ zum Start, s) ausgeben – zeigt Takt und Lesefolge (z. B. SMA-Pacing).
  python3 zeitreihe.py <basis-url> <sekunden>"""
import json, sys, time, urllib.request

base, secs = sys.argv[1], float(sys.argv[2])
t0 = time.time()
while time.time() - t0 < secs - 1:
    try:
        req = urllib.request.Request(base + "/api/status", headers={"Authorization": "Bearer p05-schatten-token"})
        s = json.loads(urllib.request.urlopen(req, timeout=3).read())
        rel = lambda v: None if not isinstance(v, (int, float)) else round(v / 1000 - t0, 1)
        m, v = s.get("meter") or {}, s.get("victron") or {}
        print(f"{time.time() - t0:5.1f} meter={rel(m.get('updatedAt'))} ok={m.get('ok')} victron={rel(v.get('updatedAt'))}", flush=True)
    except Exception as e:  # noqa: BLE001
        print(f"{time.time() - t0:5.1f} fehler {type(e).__name__}", flush=True)
    time.sleep(2)
