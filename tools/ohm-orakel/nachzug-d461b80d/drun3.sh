#!/bin/bash
# drun3.sh IMG SCRIPT ARGS... ; GR = Docker-Grenzen des Platzes (cpuset/memory), OUTDIR Ziel
export DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock
IMG=$1; S=$2; shift 2; N=ohmnz-$$-$RANDOM
docker create --init --name $N --network none --pull never $GR --user 0 -w /tmp --entrypoint sh $IMG \
 -c 'mkdir -p /tmp/h; export HOME=/tmp/h NUMBA_CACHE_DIR=/tmp/numba PYTHONDONTWRITEBYTECODE=1; exec /work/.venv/bin/python "$@"' sh /tmp/s.py /tmp/out "$@" >/dev/null || exit 9
for f in ${EXTRA:-}; do docker cp -q "$f" $N:/tmp/ || { docker rm $N >/dev/null; exit 9; }; done
docker cp -q "$S" $N:/tmp/s.py || { docker rm $N >/dev/null; exit 9; }
docker start -a $N; rc=$?
mkdir -p "$OUTDIR"; docker cp -q $N:/tmp/out/. "$OUTDIR/" 2>/dev/null; docker rm $N >/dev/null; exit $rc
