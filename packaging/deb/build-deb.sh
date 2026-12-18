#!/usr/bin/env bash
# build-deb.sh — Debian-Paket `dvhub` (DVhub, PostgreSQL/TimescaleDB, EEBUS; kein Docker nötig) aus dem geprüften
# EnergyLink-Image desselben Commits. Der Dienst läuft in /usr/lib/dvhub (RootDirectory), alle Daten in /var/lib/dvhub.
# Nur lokal; veröffentlicht nichts.
#   packaging/deb/build-deb.sh [--arch arm64,amd64] [--channel dev|stable] [--image NAME:TAG] [--out DIR]
# Version: dev 1.1.0~dev.<Commit-Zeit UTC>.<sha8> (sortiert vor 1.1.0), RC 1.1.0~rc.1 im Kanal dev, stable 1.1.0.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd); cd "$ROOT"
ARCHS=arm64 CHANNEL=dev IMAGE="" OUT=""
while [ $# -gt 0 ]; do case "$1" in
  --arch) ARCHS=$2; shift 2;; --channel) CHANNEL=$2; shift 2;; --image) IMAGE=$2; shift 2;; --out) OUT=$2; shift 2;;
  *) sed -n 2,7p "$0" >&2; exit 2;; esac; done
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-build/docker.sock"
BUILDER=${BUILDER:-dvhub-rs-builder:m1}
SHA=$(git rev-parse HEAD); CT=$(git show -s --format=%ct HEAD)
CARGO=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
source packaging/version.sh
release_versions "$CARGO" "$CHANNEL" "$CT" "$SHA"
V=$DEB_VERSION
OUT=${OUT:-bench-out/p19/deb/$V}; mkdir -p "$OUT"
for a in ${ARCHS//,/ }; do
  case "$a" in arm64) SUF="" ;; amd64) SUF=-amd64 ;; *) echo "build-deb: Architektur $a unbekannt" >&2; exit 2 ;; esac
  IMG=${IMAGE:-dvhub-rs-p19-energylink:${SHA:0:9}$SUF}
  # Das Paket muss genau dieser Stand sein: Commit, Architektur und eingebaute Datenbank stehen im Image.
  GOT=$(docker image inspect "$IMG" --format '{{index .Config.Labels "org.opencontainers.image.revision"}} {{.Architecture}} {{index .Config.Labels "net.dvhub.db"}}')
  [ "$GOT" = "$SHA $a intern" ] || { echo "build-deb: $IMG ist '$GOT', gebraucht '$SHA $a intern' (docker/energylink/build.sh)" >&2; exit 1; }
  SRC=$(docker create --platform "linux/$a" "$IMG"); BAU=$(docker create -e V="$V" -e A="$a" -e CT="$CT" -e REV="$SHA" -e APPV="$CARGO" "$BUILDER" bash /in/bauen.sh)
  trap 'docker rm -f $SRC $BAU >/dev/null 2>&1 || true' EXIT
  docker cp packaging/deb/. "$BAU:/in" >/dev/null
  T=$(mktemp -d); docker export "$SRC" > "$T/root.tar"; docker cp "$T/." "$BAU:/wurzel" >/dev/null; rm -rf "$T"
  docker start -a "$BAU"
  docker cp "$BAU:/dvhub_${V}_$a.deb" "$OUT/" >/dev/null
  docker rm -f "$SRC" "$BAU" >/dev/null; trap - EXIT
done
echo "$V" > "$OUT/VERSION"; ls -l "$OUT"
