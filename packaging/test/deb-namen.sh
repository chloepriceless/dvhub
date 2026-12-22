#!/usr/bin/env bash
# deb-namen.sh [debian:bookworm|debian:trixie] — Namensauflösung im .deb-Dienst, wenn das Gerät /etc/resolv.conf oder
# /etc/hosts im Betrieb ersetzt (T14-1). Echtes systemd, echte Paket-Skripte, als Wurzelverzeichnis ein kleines Alpine mit
# Platzhalter statt DVhub. Ohne Netz; Nameserver ist eine Attrappe auf 127.0.0.2 in der Box.
#   UNIT=<datei>: andere dvhub.service.in (Gegenprobe mit dem alten Stand).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd); cd "$ROOT"
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-build/docker.sock"
BASE=${1:-debian:bookworm}; IMG=dvhub-rs-box-namen:${BASE##*:}; B=${BUILDER:-dvhub-rs-builder:m1}; X=dvhub-rs-box-namen-$$
T=$(mktemp -d); C=x; S=x; trap 'rm -rf "$T"; docker rm -f "$X" "$C" "$S" >/dev/null 2>&1 || true' EXIT
docker image inspect "$IMG" >/dev/null 2>&1 || docker build -q -t "$IMG" --build-arg "BASE=$BASE" - < packaging/test/BoxNamen.Dockerfile >/dev/null
A=$(docker run --rm "$B" dpkg --print-architecture)
# Wurzelverzeichnis des Dienstes und Paket mit dem echten bauen.sh.
S=$(docker create alpine:3.23 sh -c 'mkdir -p /opt/dvhub/dvhub; printf "#!/bin/sh\nshift 2; exec \"\$@\"\n" > /sbin/tini; printf "#!/bin/sh\nexec sleep 100000\n" > /usr/local/bin/dvhub-energylink; chmod +x /sbin/tini /usr/local/bin/dvhub-energylink')
docker start -a "$S"; mkdir "$T/tar"; docker export "$S" > "$T/tar/root.tar"
cp -R packaging/deb "$T/in"; [ -z "${UNIT:-}" ] || cp "$UNIT" "$T/in/dvhub.service.in"
C=$(docker create -e V=1.1.1 -e A="$A" -e CT=1765000000 -e REV=test -e APPV=1.1.1 "$B" bash /in/bauen.sh)
docker cp "$T/in/." "$C:/in" >/dev/null; docker cp "$T/tar/." "$C:/wurzel" >/dev/null; docker start -a "$C" >/dev/null
docker cp "$C:/dvhub_1.1.1_$A.deb" "$T/dvhub.deb" >/dev/null

docker run -d --name "$X" --network none --privileged --cgroupns=private --tmpfs /run --tmpfs /run/lock --tmpfs /tmp "$IMG" >/dev/null
ex() { docker exec -i "$X" "$@"; }
for _ in $(seq 60); do ex systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break; sleep 1; done
docker cp "$T/dvhub.deb" "$X:/root/dvhub.deb" >/dev/null; docker cp packaging/test/deb-namen-innen.sh "$X:/root/innen.sh" >/dev/null
ex bash /root/innen.sh
