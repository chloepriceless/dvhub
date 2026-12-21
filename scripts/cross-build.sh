#!/bin/sh
# Statische Release-Builds (musl) für armv7, aarch64, x86_64 im Bau-Container (cargo-zigbuild).
# Ausgabe: bench-out/cross/<ziel>/{dvhub,dvhub-sim} + Größen in bench-out/cross/sizes.json
#   scripts/cross-build.sh [ziel …]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGETS=${*:-"armv7-unknown-linux-musleabihf aarch64-unknown-linux-musl x86_64-unknown-linux-musl"}
mkdir -p "$ROOT/bench-out/cross"
"$ROOT/scripts/in-builder.sh" sh -c '
set -e
echo "{" > bench-out/cross/sizes.json.tmp
first=1
for t in '"$TARGETS"'; do
  s=$(date +%s)
  cargo zigbuild -q --release --locked -p dvhub -p dvhub-sim --target $t
  mkdir -p bench-out/cross/$t
  cp $CARGO_TARGET_DIR/$t/release/dvhub $CARGO_TARGET_DIR/$t/release/dvhub-sim bench-out/cross/$t/
  sz=$(stat -c %s bench-out/cross/$t/dvhub); ssz=$(stat -c %s bench-out/cross/$t/dvhub-sim)
  echo "$t dvhub=$sz dvhub-sim=$ssz $(( $(date +%s)-s ))s $(file -b bench-out/cross/$t/dvhub | cut -d, -f1-2,4)"
  [ $first = 1 ] || echo "," >> bench-out/cross/sizes.json.tmp; first=0
  printf "\"%s\":{\"dvhub\":%s,\"dvhub_sim\":%s}" $t $sz $ssz >> bench-out/cross/sizes.json.tmp
done
echo "}" >> bench-out/cross/sizes.json.tmp
mv bench-out/cross/sizes.json.tmp bench-out/cross/sizes.json
'
