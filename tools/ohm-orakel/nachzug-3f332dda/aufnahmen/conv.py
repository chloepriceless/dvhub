"""rec/ (capture2.py) -> fx/ (Format testdata/ohm-engine)."""
import hashlib, json, sys
from pathlib import Path
cases, rec, out = map(Path, sys.argv[1:4]); out.mkdir(exist_ok=True)
def fingerprint(case):
    # Wie capture2.py: Zeitpunkt und alle Anfragen samt Rümpfen.
    return hashlib.sha256(json.dumps({"now": case["now"], "exchange": case["exchange"]}).encode()).hexdigest()
files = sorted(rec.glob("*.json"))
if not files:
    sys.exit(f"conv.py: keine Aufnahmen in {rec}")
for f in files:
    r = json.loads(f.read_text()); c = json.loads((cases / f.name).read_text())
    ex = []
    # Die Aufnahme muss zur heutigen Eingabe gehören, sonst stünde eine neue Anfrage neben alten Antworten und Kern-Eingaben.
    if r.get("input") != fingerprint(c):
        sys.exit(f"conv.py: {f.name}: Aufnahme gehört nicht zur Fall-Datei (Fingerabdruck fehlt oder weicht ab); neu aufnehmen")
    # Veraltete oder unvollständige Aufnahme: keine stillschweigend gekürzte Fassung schreiben.
    if len(c["exchange"]) != len(r["replies"]):
        sys.exit(f"conv.py: {f.name}: {len(c['exchange'])} Austausche, aber {len(r['replies'])} Antworten (Aufnahme neu erzeugen)")
    for number, (st, rep) in enumerate(zip(c["exchange"], r["replies"])):
        if (st["method"], st["path"]) != (rep["method"], rep["path"]):
            sys.exit(f"conv.py: {f.name}: Austausch {number}: {st['method']} {st['path']} gegen {rep['method']} {rep['path']}")
        e = {"method": st["method"], "path": st["path"], "body": st.get("body"), "status": rep["status"]}
        if st["path"].startswith("/v1/energy-management") and rep["status"] == 200:
            e["reply"] = rep["body"]
        if st["path"] == "/v1/optimize" and rep["status"] == 200:
            # Eine erfolgreiche Optimierung ohne aufgezeichnete Kern-Eingabe wäre ein Fall ohne Prüfwert (null nur bei Fehlerantworten wie 503).
            if not r["kernel"]:
                sys.exit(f"conv.py: {f.name}: Austausch {number}: erfolgreiche /v1/optimize-Antwort ohne Kern-Eingabe (Aufnahme neu erzeugen)")
            # Nur die Felder, die DVhub liest und die unser Dienst liefert (ohm_engine/outcome.rs `optimize`).
            e["reply"] = {k: rep["body"][k] for k in ("start_solution", "start_solution_datetime", "interval_seconds", "first_slot_fraction", "controls_start_at_now")}
        if st["path"] == "/v1/config" and st["method"] == "GET" and rep["status"] == 200:
            eff = {}
            for g in ("batteries", "electric_vehicles", "inverters"):
                for i, d in ((rep["body"].get("devices") or {}).get(g) or {}).items():
                    eff[f"{g}/{i}"] = {k: v for k, v in d.items() if k.startswith("effective_")}
            e["effective"] = eff
        ex.append(e)
    (out / f.name).write_text(json.dumps({"name": r["name"], "now": r["now"], "exchange": ex, "kernel": r["kernel"][0] if r["kernel"] else None}))
print("ok")
