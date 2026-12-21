"""rec/ (capture.py) -> fx/ (Format testdata/ohm-engine)."""
import json, sys
from pathlib import Path
cases, rec, out = map(Path, sys.argv[1:4]); out.mkdir(exist_ok=True)
for f in sorted(rec.glob("*.json")):
    r = json.loads(f.read_text()); c = json.loads((cases / f.name).read_text())
    ex = []
    for st, rep in zip(c["exchange"], r["replies"]):
        assert st["path"] == rep["path"]
        e = {"method": st["method"], "path": st["path"], "body": st.get("body"), "status": rep["status"]}
        if st["path"].startswith("/v1/energy-management") and rep["status"] == 200:
            e["reply"] = rep["body"]
        if st["path"] == "/v1/config" and st["method"] == "GET" and rep["status"] == 200:
            eff = {}
            for g in ("batteries", "electric_vehicles", "inverters"):
                for i, d in ((rep["body"].get("devices") or {}).get(g) or {}).items():
                    eff[f"{g}/{i}"] = {k: v for k, v in d.items() if k.startswith("effective_")}
            e["effective"] = eff
        ex.append(e)
    (out / f.name).write_text(json.dumps({"name": r["name"], "now": r["now"], "exchange": ex, "kernel": r["kernel"][0] if r["kernel"] else None}))
print("ok")
