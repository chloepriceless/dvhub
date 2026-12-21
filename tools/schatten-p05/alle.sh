#!/bin/sh
# Alle Modbus-Herstellerprofile nacheinander durch profil.sh (Node 84694cce vs. Rust gegen sim_alle.py), Zusammenfassung
# je Profil: Schreibzugriffe und gleich/verschieden. MQTT-Profile laufen über mqtt.sh (PROFILE=bridge-mqtt|dvhub-mqtt).
#   NODE_DIR=~/.worktrees/node-84694cce-05/dvhub tools/schatten-p05/alle.sh [mild|wild]
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VARIANT=${1:-mild}
OUT="$ROOT/.cache/p05-profil/zusammenfassung-$VARIANT.txt"
mkdir -p "$ROOT/.cache/p05-profil"; : > "$OUT"
for f in "$ROOT"/testdata/hersteller/*.json; do
  p=$(basename "$f" .json)
  case "$p" in (bridge-mqtt|dvhub-mqtt) continue;; esac
  r=$("$ROOT/tools/schatten-p05/profil.sh" "$p" "$VARIANT" 2>/dev/null | grep -E '^Schreibzugriffe|^gleich' | tr '\n' ' ')
  echo "$p: $r" | tee -a "$OUT"
done
