#!/bin/sh
# Messung auf einem Linux-Rechner (Container, Gerät): Simulator + poll-bench, CPU-gepinnt.
#   scripts/bench-local.sh BIN_DIR OUT_DIR SECONDS POLL_MS DELAY_US [SIM_CPU] [BENCH_CPU] [IDLE_S]
# Nur lesend: dvhub erzwingt Nur-Lesen, der Simulator lehnt Schreibversuche ab und zählt sie.
set -eu
BIN=$1; OUT=$2; SECS=$3; POLL=$4; DELAY=$5; SIMCPU=${6:-}; BCPU=${7:-}; IDLE=${8:-20}
CFG=${BENCH_CONFIG:-$(dirname "$0")/../testdata/bench/config.json}
PORT=${BENCH_PORT:-15020}
mkdir -p "$OUT"
pin() { if [ -n "$1" ] && command -v taskset >/dev/null 2>&1; then echo "taskset -c $1"; fi; }
$(pin "$SIMCPU") "$BIN/dvhub-sim" --listen 127.0.0.1:$PORT --delay-us "$DELAY" --stats-every-s 60 > "$OUT/sim.ndjson" 2> "$OUT/sim.log" &
SIM=$!
sleep 1
$(pin "$BCPU") "$BIN/dvhub" poll-bench --config "$CFG" --target 127.0.0.1:$PORT --seconds "$SECS" --poll-ms "$POLL" \
  --stats-every-s ${STATS_EVERY:-10} --idle-s "$IDLE" ${BENCH_EXTRA:-} --samples-out "$OUT/samples.ndjson" > "$OUT/bench.ndjson" 2> "$OUT/bench.log" || true
kill $SIM 2>/dev/null || true
wait $SIM 2>/dev/null || true
tail -1 "$OUT/bench.ndjson"
grep -h '"writes_rejected"' "$OUT/sim.ndjson" | tail -1 || true
