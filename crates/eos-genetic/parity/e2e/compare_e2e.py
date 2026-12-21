#!/usr/bin/env python3
"""Vergleicht optimize/plan/solution (Python-EOS vs. dvhub-optimize). Ausgenommen: IDs und
Erzeugungszeitpunkte (Uhr/Zufall je Lauf)."""
import json, math, sys
from pathlib import Path
IGNORE_KEYS = {"id", "generated_at", "valid_from_generated"}
def walk(a, b, path, out, stats):
    if isinstance(a, dict) and isinstance(b, dict):
        ka, kb = set(a), set(b)
        for k in sorted(ka ^ kb):
            out.append(f"{path}/{k}: Schlüssel nur in {'py' if k in ka else 'rs'}")
        for k in a:
            if k in b and k not in IGNORE_KEYS:
                walk(a[k], b[k], f"{path}/{k}", out, stats)
        return
    if isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append(f"{path}: Länge {len(a)} vs {len(b)}"); return
        for i, (x, y) in enumerate(zip(a, b)):
            walk(x, y, f"{path}[{i}]", out, stats)
        return
    if isinstance(a, bool) or isinstance(b, bool):
        stats["other"] += 1
        if a is not b: out.append(f"{path}: {a!r} vs {b!r}")
        return
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        stats["num"] += 1
        if type(a) is not type(b): stats["typ"] += 1
        if not (a == b or (isinstance(a, float) and isinstance(b, float) and math.isnan(a) and math.isnan(b))):
            out.append(f"{path}: {a!r} vs {b!r}")
        return
    stats["other"] += 1
    if a != b: out.append(f"{path}: {str(a)[:80]!r} vs {str(b)[:80]!r}")
d = Path(sys.argv[1]); total_ok = 0; n = 0
for py in sorted(d.glob("*.py.json")):
    name = py.name[:-8]; rs = d / f"{name}.rs.json"
    if not rs.exists():
        print(name, "Rust fehlt"); n += 1; continue
    P = json.loads(py.read_text()); R = json.loads(rs.read_text())
    res = {}
    for part in ("optimize", "plan", "solution"):
        out, stats = [], {"num": 0, "typ": 0, "other": 0}
        walk(P[part], R[part], part, out, stats)
        res[part] = (len(out), stats, out[:4])
    ok = all(v[0] == 0 for v in res.values()); n += 1; total_ok += ok
    print(name, "GLEICH" if ok else "ABWEICHUNG", f"py {P['elapsed_s']:.1f}s", {k: (v[0], v[1]) for k, v in res.items()})
    for k, v in res.items():
        for line in v[2]: print("   ", line)
print("E2E", total_ok, "/", n)
sys.exit(0 if n > 0 and total_ok == n else 1)
