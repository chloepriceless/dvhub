#!/bin/bash
# Orakel für den Rust-Port von PresenceHistory: erzeugt vektoren.json (danach `gzip -9 -n` nach testdata/ohm-presence/vektoren.json.gz).
export DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock
IMG=eos-sammel-test3:fab6332f9d8f; D=$(cd "$(dirname "$0")" && pwd); N=ohmpres-$$
docker create --init --name $N --network none --pull never --cpus 2 --memory 3g --user 0 -w /tmp --entrypoint sh $IMG \
 -c 'mkdir -p /tmp/h; export HOME=/tmp/h NUMBA_CACHE_DIR=/tmp/numba PYTHONDONTWRITEBYTECODE=1; exec /work/.venv/bin/python /tmp/gen_presence.py /tmp/cases.json /tmp/out.json' >/dev/null || exit 9
docker cp -q $D/gen_presence.py $N:/tmp/gen_presence.py; docker cp -q $D/presence-cases.json $N:/tmp/cases.json
docker start -a $N 2>&1 | tail -15; docker cp -q $N:/tmp/out.json $D/vektoren.json; docker rm $N >/dev/null
ls -la $D/vektoren.json
