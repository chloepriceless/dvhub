#!/bin/sh
# Spuren aller portierten Node-Testdateien schreiben. Aufruf: run-all.sh <node-worktree>/dvhub <ausgabe-ordner>
set -eu
NODE_DIR=$1; OUT=$2; HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT"
cd "$NODE_DIR"
for f in sungrow-ems sungrow-second sungrow-master-allein-nach-frist sungrow-nur-master-slave-altbefehl sungrow-external-forced-zurueckgestellt sungrow-h9-modus2-uebernehmen sungrow-two-wr-default-forced sungrow-sg1-kein-waechter sungrow-m37-m36 sungrow-functions; do
  env TZ=UTC SG_TRACE_OUT="$OUT/$f.json" DVHUB_TEST_NUR_LOCALHOST=1 NODE_OPTIONS="--require $NODE_DIR/test/helpers/nur-localhost.cjs" \
    PATH=/opt/homebrew/opt/node@22/bin:$PATH nice -n 15 node --import "$HERE/register.mjs" --test-reporter=spec "test/$f.test.js" > "$OUT/$f.log" 2>&1 || echo "ROT: $f"
  gzip -9 -n -f "$OUT/$f.json"
  printf '%s %s %s\n' "$f" "$(sed -n 's/^ℹ fail /fail /p' "$OUT/$f.log")" "$(wc -c < "$OUT/$f.json.gz")"
done
