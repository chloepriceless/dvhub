#!/usr/bin/env bash
# Prüft dvhub-datenplatte (packaging/deb) und die Paket-Skripte rund um die Datenplatte in einem Wegwerf-Container mit
# echten Loop-Abbildern als USB-Stick. Nur in der Bau-VM: der Container bekommt einzelne Rechte (SYS_ADMIN, kein AppArmor-
# Profil, Loop-Geräte 2-7), nicht --privileged. Systemd und der Dienst sind Attrappen (siehe datenplatte-innen.sh).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd); cd "$ROOT"
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-build/docker.sock"
B=${BUILDER:-dvhub-rs-builder:m1}; C=""
trap 'docker rm -f "$C" >/dev/null 2>&1 || true' EXIT
DEV=(); for i in 2 3 4 5 6 7; do DEV+=(--device "/dev/loop$i"); done
C=$(docker create --cap-add SYS_ADMIN --security-opt apparmor=unconfined --device /dev/loop-control "${DEV[@]}" "$B" bash /t/datenplatte-innen.sh)
T=$(mktemp -d); mkdir -p "$T/t/deb" "$T/t/energylink"
cp packaging/test/datenplatte-innen.sh "$T/t/"; cp packaging/deb/dvhub-datenplatte "$T/t/deb/"; cp -R packaging/deb/debian "$T/t/deb/"
cp docker/energylink/dvhub-energylink.sh "$T/t/energylink/"
docker cp "$T/t" "$C:/t" >/dev/null; rm -rf "$T"
docker start -a "$C"
