#!/bin/sh
# P1/P2 aller Referenzläufe gegen eos-genetic (Docker linux/arm64). Rechenprofil der Python-Referenz:
# seit #1518 summiert Python das Skalarprodukt in Index-Reihenfolge ohne FMA (fixed_order_dot) =
# `sequential` = NumericProfile::RELEASE; kein OpenBLAS-Kern mehr.
#   parity/core/run_parity.sh [p1|p2|run] [Verzeichnisname …]
# Daten: $CORE_OUT (Standard $P4_DATA/core, siehe parity/p4env.sh); deren REFERENCE.json wird angezeigt.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
CRATE=$(cd "$HERE/../.." && pwd)
. "$HERE/../p4env.sh"
OUT=${CORE_OUT:-$P4_DATA/core}
[ -s "$OUT/REFERENCE.json" ] && echo "Referenz: $(cat "$OUT/REFERENCE.json")" >&2
MODE=${1:-p2}
[ $# -gt 0 ] && shift
if [ $# -eq 0 ]; then
  set -- $(cd "$OUT" && for d in */; do [ -s "$d/result.json" ] && echo "${d%/}"; done)
fi
DIRS=""; for n in "$@"; do DIRS="$DIRS /ref/$n"; done
EOS_EXTRA_MOUNTS="-v $OUT:/ref:ro" "$CRATE/build-in-docker.sh" sh -c \
  "set -e; cargo build --release --bin eos-genetic-parity -q; EOS_GENETIC_DOT_KERNEL=\${EOS_GENETIC_DOT_KERNEL:-sequential} EOS_GENETIC_THREADS=\${EOS_GENETIC_THREADS:-1} ./target/release/eos-genetic-parity $MODE $DIRS"
