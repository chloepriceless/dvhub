#!/bin/bash
# run.sh IN OUT [FALL...]  -- Aufnahme im Image ${ORAKEL_BILD:-eos-main:d461b80d} (Colima eos-test, ohne Netz)
set -u
export DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock
H=$(cd "$(dirname "$0")" && pwd); IN=$1; OUT=$2; shift 2; N=ohmneu-$$
docker create --init --name "$N" --network none --pull never --cpus 4 --memory 8g --user 0 -w /tmp \
  -e HOME=/tmp/h -e NUMBA_CACHE_DIR=/tmp/numba-cache -e PYTHONDONTWRITEBYTECODE=1 \
  --entrypoint /work/.venv/bin/python ${ORAKEL_BILD:-eos-main:d461b80d} /o/capture2.py /o/in /o/out "$@" >/dev/null || exit 9
S=$(mktemp -d "$H/stage.XXXX"); mkdir -p "$S/o/in" "$S/o/out"; cp "$H/capture2.py" "$S/o/"; cp "$IN"/*.json "$S/o/in/"
docker cp -q "$S/o" "$N:/" || { docker rm "$N" >/dev/null; exit 9; }
docker start -a "$N"; rc=$?
mkdir -p "$OUT"; docker cp -q "$N:/o/out/." "$OUT/"; docker rm "$N" >/dev/null; rm -rf "$S"; exit $rc
