#!/bin/sh
# Testbank des Prod-Schattens auf dem Mac (Colima-Profil rs-build, nie ein Gerät): startet einen Debian-Container mit systemd
# als PID 1 in einem eigenen Netzwerk-Namensraum, kopiert Programme und Skripte hinein und führt inside.sh aus.
#   tools/prod-shadow/test/run-test.sh [ERGEBNISORDNER]
# Voraussetzung: bench-out/cross/aarch64-unknown-linux-musl/{dvhub,dvhub-sim} (scripts/cross-build.sh aarch64-unknown-linux-musl),
# Image dvhub-rs-shadowtest:1 (docker build -t dvhub-rs-shadowtest:1 tools/prod-shadow/test).
set -eu
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
OUT=${1:-$ROOT/bench-out/shadow-test-$(date +%Y%m%d-%H%M%S)}
export DOCKER_HOST=${DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}
NAME=dvhub-rs-shadowtest-$$
mkdir -p "$OUT"
docker run -d --name $NAME --privileged --cgroupns=host --tmpfs /run --tmpfs /run/lock --tmpfs /tmp dvhub-rs-shadowtest:1 >/dev/null
[ -n "${KEEP:-}" ] || trap 'docker rm -f $NAME >/dev/null 2>&1 || true' EXIT
i=0; until docker exec $NAME systemctl is-system-running 2>/dev/null | grep -Eq 'running|degraded'; do i=$((i+1)); [ $i -gt 60 ] && { echo "systemd startet nicht"; exit 1; }; sleep 1; done
docker exec $NAME mkdir -p /opt/src
docker cp "$ROOT/tools/prod-shadow" $NAME:/opt/src/prod-shadow
docker cp "$ROOT/tools/modbus-ro-proxy" $NAME:/opt/src/modbus-ro-proxy
docker cp "$ROOT/bench-out/cross/aarch64-unknown-linux-musl/dvhub" $NAME:/opt/src/dvhub
docker cp "$ROOT/bench-out/cross/aarch64-unknown-linux-musl/dvhub-sim" $NAME:/opt/src/dvhub-sim
docker cp "$ROOT/testdata/hersteller" $NAME:/opt/src/hersteller
docker exec -e ONLY="${ONLY:-}" $NAME bash /opt/src/prod-shadow/test/inside.sh || true
docker cp $NAME:/root/results/. "$OUT"/
echo "Ergebnisse: $OUT"
tail -5 "$OUT/ERGEBNIS.txt"
echo "Container: $NAME"
