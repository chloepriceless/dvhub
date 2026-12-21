#!/usr/bin/env bash
# Baut den 1.0.13-Node-Kombi-Container (Rückweg-Gegenstück) nur lokal: Dateien des Node-Zweigs
# feat/energylink-container (Vorgabe 104a1199, nur gelesen per git archive) mit dem Node-App-Image am Pin.
#   docker/energylink/test/node-kombi-bau.sh [tag]
# Umgebung: NODE_APP_IMAGE (Vorgabe bikinibottomcapital/dvhub:p14a-p3-test-1 = 84694cce, 1.0.13, nur arm64),
#           KOMBI_REF (104a1199), NODE_REPO, BINS_DIR (dvhub-optimize, sha256 aus eos-version.env am Pin geprüft).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd); cd "$ROOT"
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-p19/docker.sock"
NODE_REPO=${NODE_REPO:-$HOME/Projects/DVhub}
NODE_REF=$(sed -n 's/^ref=//p' testdata/vectors/PIN.txt)
KOMBI_REF=${KOMBI_REF:-104a1199}
APP=${NODE_APP_IMAGE:-bikinibottomcapital/dvhub:p14a-p3-test-1}
TAG=${1:-dvhub-rs-p19-node1013:${NODE_REF:0:9}}
BINS_DIR=${BINS_DIR:-$HOME/.cache/dvhub-a14-build/assets}
rev=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$APP")
[ "$rev" = "$NODE_REF" ] || { echo "App-Image $APP ist $rev, Pin ist $NODE_REF" >&2; exit 1; }
CTX=bench-out/p19/node-kombi-$KOMBI_REF
rm -rf "$CTX"; mkdir -p "$CTX/bins"
git -C "$NODE_REPO" archive "$KOMBI_REF" docker/energylink | tar -x -C "$CTX"
env_pin() { git -C "$NODE_REPO" show "$NODE_REF:eos-version.env" | sed -n "s/^$1=//p"; }
for k in AARCH64 X86_64; do f=$(env_pin EOS_NATIVE_BIN_$k); cp "$BINS_DIR/$f" "$CTX/bins/"; done
docker buildx build --platform linux/arm64 \
  --build-context app="docker-image://$APP" \
  --build-context ts="docker-image://docker.io/bikinibottomcapital/timescaledb-slim:2.30.2-pg17" \
  --build-context bins="$CTX/bins" \
  --build-arg NODE_IMAGE=node:22-alpine3.23 \
  --build-arg VCS_REF="$NODE_REF" --build-arg APP_VERSION=1.0.13 \
  --build-arg EOS_NATIVE_BIN_VERSION="$(env_pin EOS_NATIVE_BIN_VERSION)" \
  --build-arg EOS_NATIVE_BIN_X86_64="$(env_pin EOS_NATIVE_BIN_X86_64)" \
  --build-arg EOS_NATIVE_BIN_X86_64_SHA256="$(env_pin EOS_NATIVE_BIN_X86_64_SHA256)" \
  --build-arg EOS_NATIVE_BIN_AARCH64="$(env_pin EOS_NATIVE_BIN_AARCH64)" \
  --build-arg EOS_NATIVE_BIN_AARCH64_SHA256="$(env_pin EOS_NATIVE_BIN_AARCH64_SHA256)" \
  -f "$CTX/docker/energylink/Dockerfile" -t "$TAG" --load "$CTX/docker/energylink"
echo "node-kombi-bau.sh: fertig $TAG"
