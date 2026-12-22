#!/bin/sh
# Budget-Gate (ARCHITEKTUR.md §8): Binary-Größe je Ziel und RSS unter Last. Bricht ab bei
# Überschreitung des Budgets oder > 10 % gegenüber budget/baseline.json.
#   scripts/budget-gate.sh
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SIZES="$ROOT/bench-out/cross/sizes.json"
[ -f "$SIZES" ] || "$ROOT/scripts/cross-build.sh"
OUT="$ROOT/bench-out/budget"
rm -rf "$OUT"; mkdir -p "$OUT"
# Last: Prod-Leseplan (14 Anfragen/Takt), einmal Prod-Takt 2 s, einmal 20-fach (100 ms).
# Gemessen wird das Binary der eigenen Architektur (sonst misst man den Emulator mit).
"$ROOT/scripts/in-builder.sh" sh -c 'case $(uname -m) in aarch64) T=aarch64-unknown-linux-musl;; x86_64) T=x86_64-unknown-linux-musl;; *) T=armv7-unknown-linux-musleabihf;; esac; echo "Budget-Messung mit $T"; \
  scripts/bench-local.sh bench-out/cross/$T bench-out/budget/prod 40 2000 1000 "" "" 5 >/dev/null && \
  BENCH_PORT=15021 BENCH_EXTRA="--raw-interval-ms 0" scripts/bench-local.sh bench-out/cross/$T bench-out/budget/stress 20 2000 0 "" "" 2 >/dev/null' || true
python3 - "$SIZES" "$OUT" "$ROOT/budget/baseline.json" <<'PY'
import json,sys,os
sizes=json.load(open(sys.argv[1])); out=sys.argv[2]; base_p=sys.argv[3]
base=json.load(open(base_p)) if os.path.exists(base_p) else {}
# Absolutes Binary-Budget 25 -> 32 MiB am 09.12.2026: HiGHS 1.12.0 (Wärme-LP, bitgleich zu scipy) kostet +3,9/+4,7 MB (Christin/Koordinator: ok).
BUDGET={"binary_bytes":32*1024*1024,"rss_kb_load":20*1024,"hwm_kb_stress":50*1024,"anon_kb_load":4*1024,"anon_kb_stress":8*1024}
fail=[]
def end(p):
    rows=[json.loads(l) for l in open(p) if l.strip()]
    e=[r for r in rows if r.get("event")=="end"]
    if not e: fail.append(f"{p}: kein Ende (Lauf gescheitert)"); return {}
    return e[-1]
prod=end(os.path.join(out,"prod","bench.ndjson")); stress=end(os.path.join(out,"stress","bench.ndjson"))
# Nur gültig, wenn wirklich gepollt wurde: keine Fehler, Zähler ok, genug Takte (Codex d0bbcbe P2).
for name,e,min_cycles in (("prod",prod,15),("stress",stress,500)):
    if not e: continue
    if e.get("errors_total",1)!=0 or not e.get("meter_ok"): fail.append(f"{name}: Poll-Fehler ({e.get('errors_total')}) oder Zähler nicht ok – Messung ungültig")
    if e.get("cycles",0)<min_cycles: fail.append(f"{name}: nur {e.get('cycles')} Takte (< {min_cycles}) – Messung ungültig")
res={"sizes":sizes,"prod":prod,"stress":stress}
for t,v in sizes.items():
    if v["dvhub"]>BUDGET["binary_bytes"]: fail.append(f"{t}: Binary {v['dvhub']} > Budget")
    b=base.get("sizes",{}).get(t,{}).get("dvhub")
    if b and v["dvhub"]>b*1.10: fail.append(f"{t}: Binary +{(v['dvhub']/b-1)*100:.0f} % gegenüber Basis")
if prod and prod.get("max_rss_kb_seen",0)>BUDGET["rss_kb_load"]: fail.append(f"RSS unter Prod-Last {prod['max_rss_kb_seen']} kB > Budget")
if stress and stress.get("hwm_kb",0)>BUDGET["hwm_kb_stress"]: fail.append(f"Spitze unter Stress {stress['hwm_kb']} kB > Budget")
# Anonymer Speicher (RssAnon, ohne Programmseiten) – der Teil, der auf Kleinstgeräten (Autarq: Stack < 180 MB) wirklich
# kostet; der RSS enthält die Seiten der 27-MB-Datei. Nur absolute Grenze, keine Basis (S13-Autarq).
if prod and prod.get("max_anon_kb_seen",0)>BUDGET["anon_kb_load"]: fail.append(f"anonymer Speicher unter Prod-Last {prod['max_anon_kb_seen']} kB > Budget {BUDGET['anon_kb_load']} kB")
if stress and stress.get("max_anon_kb_seen",0)>BUDGET["anon_kb_stress"]: fail.append(f"anonymer Speicher unter Stress {stress['max_anon_kb_seen']} kB > Budget {BUDGET['anon_kb_stress']} kB")
bp=base.get("prod",{}).get("max_rss_kb_seen")
if prod and bp and prod["max_rss_kb_seen"]>bp*1.10: fail.append(f"RSS +{(prod['max_rss_kb_seen']/bp-1)*100:.0f} % gegenüber Basis")
json.dump(res,open(os.path.join(out,"result.json"),"w"),indent=1)
print(json.dumps({"sizes":{k:v["dvhub"] for k,v in sizes.items()},"prod_rss_kb":prod.get("max_rss_kb_seen"),"prod_anon_kb":prod.get("max_anon_kb_seen"),"prod_cycle_us_p95":prod.get("cycle_us_p95"),"stress_hwm_kb":stress.get("hwm_kb"),"stress_cpu_pct":stress.get("cpu_pct_avg")}))
if fail:
    print("✗ Budget:"); [print("   ",f) for f in fail]; sys.exit(1)
print("Budget ok")
PY
