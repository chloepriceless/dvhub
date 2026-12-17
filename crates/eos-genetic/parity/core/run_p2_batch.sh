#!/bin/bash
# Python-Referenzläufe für eine Jobliste (Standard p2-jobs.txt), P parallel, überspringt Fertige.
#   run_p2_batch.sh [jobs.txt] [P]
#   CORE_OUT=$P4_DATA/p3 run_p2_batch.sh p3-jobs.txt 6     # P3-Referenzen
# Ausgabe: $CORE_OUT (Standard $P4_DATA/core, siehe parity/p4env.sh)/<name>/ und <name>.log.
# Fertige Läufe werden übersprungen – nur sicher, weil p4_stamp eine fremde Referenz im Ordner ablehnt.
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/../p4env.sh"
OUT=${CORE_OUT:-$P4_DATA/core}
export CORE_OUT=$OUT
p4_stamp "$OUT" || exit 1
JOBS=${1:-$HERE/p2-jobs.txt}
P=${2:-4}
mkdir -p "$OUT"
while IFS='|' read -r name args; do
  case "$name" in ''|'#'*) continue ;; esac
  [ -s "$OUT/$name/result.json" ] && continue
  while [ "$(jobs -rp | wc -l)" -ge "$P" ]; do sleep 1; done
  ( "$HERE/run_reference.sh" $args --name "$name" > "$OUT/$name.log" 2>&1 && echo "$(tail -1 "$OUT/$name.log")" || echo "FAIL $name" ) &
done < "$JOBS"
wait
echo "batch done"
