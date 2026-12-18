#!/bin/sh
# Kompatibilitätstest in Docker (kein Rust auf dem Mac): echtes Akkudoktor-EOS als Referenz
# (Standard: P4-Referenz „rc3 + unsere“ aus parity/p4env.sh im schlanken Python-Image) und ein
# Node-Container mit DVhubs Modulen und dem Linux-Programm dvhub-optimize.
# Nichts davon spricht mit echten Geräten. Eingebunden wird nur das Nötige: Programmordner,
# DVhub-Baum und parity/ dieser Crate (lesend), Ausgabeordner (und ggf. fixtures/) schreibend.
#
#   EOS_TARGET=target-eos-fac ./build-in-docker.sh cargo build --release   # vorher
#   parity/compat/run-compat.sh [ausgabeordner]
#
# Umgebung: COMPAT_VARIANTS (battery,ev,appliance), COMPAT_SAVE_NATIVE_JOBS=1 (native Aufträge
# nach parity/fixtures/dvhub-job-native-*.json), NODE_IMAGE, EOS_TARGET, p4env.sh-Variablen;
# EOS_IMAGE=<fertiges EOS-Image> nimmt statt der Referenzquelle ein Image (z. B. Vanilla-rc3).
set -eu
CRATE=$(cd "$(dirname "$0")/../.." && pwd)
. "$CRATE/parity/p4env.sh"
ROOT=$(cd "$CRATE/../.." && pwd)
TGT=${EOS_TARGET:-target-eos-fac}
OUT=${1:-$P4_DATA/facade/compat-$(date +%Y%m%dT%H%M%S)}
NODE_IMAGE=${NODE_IMAGE:-node:22-bookworm-slim}
NET=eosfac-compat
EOS_NAME=eosfac-compat-eos
DVHUB_DIR=${DVHUB_DIR:-$HOME/Projects/DVhub-release-110/dvhub}

[ -x "$ROOT/$TGT/release/dvhub-optimize" ] || { echo "fehlt: $ROOT/$TGT/release/dvhub-optimize (erst bauen)"; exit 2; }
mkdir -p "$OUT"
cleanup() { docker rm -f "$EOS_NAME" >/dev/null 2>&1 || true; docker network rm "$NET" >/dev/null 2>&1 || true; }
trap cleanup EXIT INT TERM
cleanup
docker network create "$NET" >/dev/null
if [ -n "${EOS_IMAGE:-}" ]; then
  docker run -d --name "$EOS_NAME" --network "$NET" --platform linux/arm64 \
    -e EOS_SERVER__STARTUP_EOSDASH=false -e EOS_LOGGING__CONSOLE_LEVEL=WARNING "$EOS_IMAGE" >/dev/null
else
  # Wie das rc3-Image (python -m akkudoktoreos.server.eos --host 0.0.0.0), Quelle und
  # Abhängigkeiten nur lesend eingebunden, Daten im Container.
  # Arbeitsverzeichnis wie das Image (/opt/eos dort): sonst ändert der Start Besitzrechte ab „/“.
  docker run -d --name "$EOS_NAME" --network "$NET" --platform linux/arm64 -w /tmp/eos \
    -v "$EOS_REF_SRC:/w/src:ro" -v "$EOS_PYDEPS:/w/pydeps:ro" \
    -e PYTHONPATH=/w/src:/w/pydeps -e PYTHONDONTWRITEBYTECODE=1 -e PYTHONNOUSERSITE=1 -e HOME=/tmp/home \
    -e OPENBLAS_NUM_THREADS=1 -e EOS_DIR=/tmp/eos -e EOS_DATA_DIR=/tmp/eos/data -e EOS_CONFIG_DIR=/tmp/eos/config \
    -e EOS_CACHE_DIR=/tmp/eos/data/cache -e EOS_OUTPUT_DIR=/tmp/eos/data/output -e MPLCONFIGDIR=/tmp/eos/mpl \
    -e EOS_SERVER__STARTUP_EOSDASH=false -e EOS_LOGGING__CONSOLE_LEVEL=WARNING \
    --entrypoint python "$EOS_PY_IMG" -m akkudoktoreos.server.eos --host 0.0.0.0 >/dev/null
fi

SAVE=""
FIX_MOUNT=""
if [ "${COMPAT_SAVE_NATIVE_JOBS:-}" = 1 ]; then
  SAVE=/fixtures
  FIX_MOUNT="-v $CRATE/parity/fixtures:/fixtures"
fi
# shellcheck disable=SC2086
docker run --rm --network "$NET" --platform linux/arm64 \
  -v "$ROOT/$TGT/release:/bin-eos:ro" -v "$DVHUB_DIR:/dvhub:ro" -v "$CRATE/parity:/parity:ro" \
  -v "$OUT:/out" $FIX_MOUNT \
  -e COMPAT_EOS_URL="http://$EOS_NAME:8503" \
  -e DVHUB_OPTIMIZE_BIN=/bin-eos/dvhub-optimize \
  -e DVHUB_DIR=/dvhub \
  -e COMPAT_OUT=/out -e COMPAT_VARIANTS="${COMPAT_VARIANTS:-battery,ev,appliance}" \
  -e COMPAT_SAVE_NATIVE_JOBS="$SAVE" -e TZ=Europe/Berlin \
  "$NODE_IMAGE" sh -c "
    for i in \$(seq 1 240); do node -e \"fetch('http://$EOS_NAME:8503/v1/health').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))\" && break; sleep 0.5; done
    node /parity/compat/dvhub-local-native.mjs"
