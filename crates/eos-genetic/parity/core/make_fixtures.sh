#!/bin/bash
# In-Repo-Kern-Fixtures neu erzeugen: Referenzläufe nach $CORE_OUT (Standard $P4_DATA/core-fixtures),
# dann params/run/result (+ p1.jsonl, wenn Spalte 3 = all) nach parity/fixtures/core/<name>/.
#   parity/core/make_fixtures.sh [name …]
# Mit Namen nur gegen dieselbe Referenz wie die übrigen Fixtures (sonst Abbruch); ohne Namen alle neu.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/../p4env.sh"
export CORE_OUT=${CORE_OUT:-$P4_DATA/core-fixtures}
FIX="$HERE/../fixtures/core"
mkdir -p "$CORE_OUT"
# Teil-Lauf nur gegen dieselbe Referenz; Voll-Lauf markiert den Ordner bis zum Erfolg als unvollständig.
if [ $# -gt 0 ]; then p4_stamp "$FIX"; else p4_stamp "$FIX" --begin; fi
while IFS='|' read -r name args files; do
  case "$name" in ''|'#'*) continue ;; esac
  if [ $# -gt 0 ]; then case " $* " in *" $name "*) ;; *) continue ;; esac; fi
  rm -rf "${CORE_OUT:?}/$name"
  "$HERE/run_reference.sh" $args --name "$name" > "$CORE_OUT/$name.log" 2>&1 || { echo "FAIL $name (siehe $CORE_OUT/$name.log)"; exit 1; }
  tail -1 "$CORE_OUT/$name.log"
  rm -rf "${FIX:?}/$name"; mkdir -p "$FIX/$name"
  cp "$CORE_OUT/$name/params.json" "$CORE_OUT/$name/run.json" "$CORE_OUT/$name/result.json" "$FIX/$name/"
  [ "$files" = all ] && cp "$CORE_OUT/$name/p1.jsonl" "$FIX/$name/"
done < "$HERE/fixture-jobs.txt"
if [ $# -eq 0 ]; then p4_stamp "$FIX" --replace; fi
