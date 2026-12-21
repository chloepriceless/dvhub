#!/usr/bin/env python3
"""P3-Auswertung: Netto-Kosten je Plan (Bilanz minus Endwert-Gutschrift), Rust (Release-Profil)
gegen Python-Referenz bei gleichem Seed, umgerechnet auf €/Tag über die Planlänge."""
import json, sys, statistics
from pathlib import Path
p3 = Path(sys.argv[1])
rows = []
for line in (p3 / "p3-rust.jsonl").read_text().splitlines():
    r = json.loads(line)
    name = r["dir"].split("/")[-1]
    py = json.loads((p3 / name / "result.json").read_text())
    run = json.loads((p3 / name / "run.json").read_text())
    days = run["genetic"]["horizon_hours"] / 24.0
    d = r["net_euro"] - py["net_euro"]
    rows.append({"name": name, "py": py["net_euro"], "rs": r["net_euro"], "diff": d, "diff_per_day": d / days,
                 "same": abs(d) < 1e-12, "rs_s": r["el_s"], "py_s": py["elapsed_s"]})
diffs = [x["diff_per_day"] for x in rows]
worse = [x for x in rows if x["diff"] > 0.2]
out = {
    "plans": len(rows), "identisch": sum(x["same"] for x in rows),
    "mittel_diff_eur_pro_tag": statistics.mean(diffs), "median_diff_eur_pro_tag": statistics.median(diffs),
    "min_diff_eur_pro_tag": min(diffs), "max_diff_eur_pro_tag": max(diffs),
    "mittel_abs_diff_eur_pro_plan": statistics.mean(abs(x["diff"]) for x in rows),
    "faelle_ueber_0_2_eur_schlechter": [(x["name"], round(x["diff"], 4)) for x in worse],
    "rust_schlechter": sum(x["diff"] > 1e-9 for x in rows), "rust_besser": sum(x["diff"] < -1e-9 for x in rows),
    "laufzeit_py_s_mittel": statistics.mean(x["py_s"] for x in rows), "laufzeit_rs_s_mittel": statistics.mean(x["rs_s"] for x in rows),
}
(p3 / "p3-report.json").write_text(json.dumps({"summary": out, "rows": rows}, indent=1))
print(json.dumps(out, indent=1))
