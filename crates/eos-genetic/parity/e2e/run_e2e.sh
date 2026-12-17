#!/bin/sh
# Ende-zu-Ende-Parität: DVhub-Auftrag → Python-EOS (schlankes Python-Image linux/arm64, rc3-Abhängigkeiten,
# Referenzquelle; siehe parity/p4env.sh; festes Seed) vs. dvhub-optimize run.
#   parity/e2e/run_e2e.sh [seed]   (alle parity/fixtures/dvhub-job-*.json)
#   E2E_ONLY_PY=1 parity/e2e/run_e2e.sh 7   # nur die Python-Referenzen erzeugen
# Ausgabe: $E2E_OUT (Standard $P4_DATA/e2e)/seed-<seed>/. Vorhandene *.py.json werden wiederverwendet –
# nur sicher, weil p4_stamp eine fremde Referenz im Ordner ablehnt.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
CRATE=$(cd "$HERE/../.." && pwd)
. "$HERE/../p4env.sh"
OUT=${E2E_OUT:-$P4_DATA/e2e}
SEED=${1:-7}
OUT="$OUT/seed-$SEED"
mkdir -p "$OUT/jobs"
p4_stamp "$OUT"
rm -f "$OUT"/*.rs.json "$OUT/now.txt"
for f in "$CRATE"/parity/fixtures/dvhub-job-*.json; do
  n=$(basename "$f" .json)
  NOW=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['_capture']['capturedAt'])" "$f")
  python3 - "$f" "$OUT/jobs/$n.json" "$SEED" <<'PY'
import json, sys
j = json.load(open(sys.argv[1]))
cfg = j["config"]
pairs = list(cfg.items()) if isinstance(cfg, dict) else [list(p) for p in cfg]
pairs += [["optimization/genetic/seed", int(sys.argv[3])], ["optimization/genetic/workers", 1]]
j["config"] = pairs
json.dump(j, open(sys.argv[2], "w"))
PY
  [ -s "$OUT/$n.py.json" ] || docker run --rm --platform linux/arm64 \
    -v "$EOS_REF_SRC:/w/src:ro" -v "$EOS_PYDEPS:/w/pydeps:ro" \
    -v "$HERE:/w/e2e:ro" -v "$CRATE/parity/fixtures:/w/fix:ro" -v "$OUT:/out" \
    -e PYTHONPATH=/w/src:/w/pydeps -e OPENBLAS_NUM_THREADS=1 -e PYTHONDONTWRITEBYTECODE=1 \
    -e HOME=/tmp/home -e PYTHONNOUSERSITE=1 \
    --entrypoint python "$EOS_PY_IMG" /w/e2e/dump_e2e.py "/w/fix/$(basename "$f")" --now "$NOW" --seed "$SEED" --out "/out/$n.py.json"
  echo "$n $NOW" >> "$OUT/now.txt"
done
[ "${E2E_ONLY_PY:-0}" = 1 ] && exit 0
# Rechenprofil der Referenz seit #1518: sequentiell (= Release-Profil).
EOS_EXTRA_MOUNTS="-v $OUT:/e2e" "$CRATE/build-in-docker.sh" sh -c \
  'set -e; cargo build --release --bin dvhub-optimize -q; for j in /e2e/jobs/*.json; do n=$(basename $j .json); now=$(grep "^$n " /e2e/now.txt | tail -1 | cut -d" " -f2); EOS_GENETIC_DOT_KERNEL=sequential ./target/release/dvhub-optimize run --threads 1 --in $j --now $now --out /e2e/$n.rs.json || echo "{\"optimize\": null, \"plan\": null, \"solution\": null, \"error\": \"exit $?\"}" > /e2e/$n.rs.json; done'
python3 "$HERE/compare_e2e.py" "$OUT"
