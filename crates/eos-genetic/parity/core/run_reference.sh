#!/bin/sh
# Python-Referenz eines Kern-Laufs (P1/P2/P3) in linux/arm64: schlankes Python-Image (per Digest) +
# rc3-Abhängigkeiten ($EOS_PYDEPS) + Referenzquelle ($EOS_REF_SRC, nur lesend). Siehe parity/p4env.sh.
#   parity/core/run_reference.sh --at 2026-11-05T03:00 --seed 1 --name s1 [--gens 40 --individuals 60 ...]
# Ausgabe: $CORE_OUT (Standard $P4_DATA/core, je Referenz getrennt)/<name>/
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/../p4env.sh"
OUT=${CORE_OUT:-$P4_DATA/core}
BENCH=${EOS_BENCH_DIR:-$HOME/Projects/eos-bench}
mkdir -p "$OUT"
p4_stamp "$OUT"
# Ohne HOME-Schreibzugriff und ohne Bytecode im Quell-Schnappschuss; eigenes HOME je Lauf im Container.
exec docker run --rm --platform linux/arm64 ${DOCKER_OPTS:-} \
  -v "$EOS_REF_SRC:/w/src:ro" \
  -v "$BENCH/gridlimit:/bench/gridlimit:ro" \
  -v "$BENCH/year2026:/bench/year2026:ro" \
  -v "$BENCH/cases:/bench/cases:ro" \
  -v "$EOS_PYDEPS:/w/pydeps:ro" \
  -v "$HERE:/w/parity:ro" -v "$OUT:/out" \
  -e PYTHONPATH=/w/src:/w/pydeps -e OPENBLAS_NUM_THREADS=1 -e EOS_BENCH=/bench -e PYTHONDONTWRITEBYTECODE=1 \
  -e HOME=/tmp/home -e PYTHONNOUSERSITE=1 \
  --entrypoint python "$EOS_PY_IMG" /w/parity/dump_core.py --out /out "$@"
