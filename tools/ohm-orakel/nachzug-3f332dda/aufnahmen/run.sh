#!/bin/bash
# run.sh IN OUT [FALL...]  -- Aufnahme im Image ${ORAKEL_BILD:-eos-main:3f332dda} (Colima eos-test, ohne Netz)
set -u
export DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock
H=$(cd "$(dirname "$0")" && pwd); IN=$1; OUT=$2; shift 2; N=ohmneu-$$
docker create --init --name "$N" --network none --pull never --cpus 4 --memory 8g --user 0 -w /tmp \
  -e HOME=/tmp/h -e NUMBA_CACHE_DIR=/tmp/numba-cache -e PYTHONDONTWRITEBYTECODE=1 \
  --entrypoint /work/.venv/bin/python ${ORAKEL_BILD:-eos-main:3f332dda} /o/capture2.py /o/in /o/out "$@" >/dev/null || exit 9
S=$(mktemp -d "$H/stage.XXXX") && [ -d "$S" ] || { docker rm "$N" >/dev/null; exit 9; }
mkdir -p "$S/o/in" "$S/o/out" && cp "$H/capture2.py" "$S/o/" || { docker rm "$N" >/dev/null; rm -rf "$S"; exit 9; }
ls "$IN"/*.json >/dev/null 2>&1 && cp "$IN"/*.json "$S/o/in/" || { echo "run.sh: keine Eingaben in $IN" >&2; docker rm "$N" >/dev/null; rm -rf "$S"; exit 9; }
docker cp -q "$S/o" "$N:/" || { docker rm "$N" >/dev/null; exit 9; }
docker start -a "$N"; rc=$?
mkdir -p "$OUT" && docker cp -q "$N:/o/out/." "$OUT/" || { echo "run.sh: Ergebnisse nicht abgeholt" >&2; rc=9; }
docker rm "$N" >/dev/null; rm -rf "$S"; exit $rc
