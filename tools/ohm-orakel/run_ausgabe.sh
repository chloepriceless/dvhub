#!/bin/bash
# Orakel für die Wärme-Ausgabe: erzeugt je Fall und Variante (mit, ohne, verstoss, solver) eine JSON; zu testdata/ohm-ausgabe/<fall>.json.gz gebündelt.
# run_ausgabe.sh AUSGABEORDNER FALL...   gen_ausgabe.py im Container (Image fab6332f, ohne Netz) und Ergebnisse nach AUSGABEORDNER holen.
set -u
export DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock
V=$(cd "$(dirname "$0")" && pwd); IMG=eos-sammel-test3:fab6332f9d8f
OUT=$1; shift
mkdir -p "$OUT"
N=ohmausgabe-$$
docker create --init --name "$N" --network none --pull never --cpus 4 --memory 6g --memory-swap 6g --user 0 -w /tmp --entrypoint sh $IMG \
  -c 'mkdir -p /tmp/h; export HOME=/tmp/h NUMBA_CACHE_DIR=/tmp/numba PYTHONDONTWRITEBYTECODE=1; exec /work/.venv/bin/python "$@"' sh /tmp/gen_ausgabe.py "/tmp/out" "$@" > /dev/null || exit 9
docker cp -q "$V/gen_ausgabe.py" "$N:/tmp/gen_ausgabe.py" || exit 9
docker start -a "$N"; rc=$?
docker cp -q "$N:/tmp/out/." "$OUT/"; docker rm "$N" > /dev/null
exit $rc
