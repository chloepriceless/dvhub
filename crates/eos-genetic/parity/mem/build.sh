#!/bin/sh
# Baut membridge (yearbridge + Speicherzähler/Allokator-Wahl) und dvhub-optimize im Builder-Image,
# in einem Hilfs-Workspace (ws-Cargo.toml: eos-genetic + membridge), Zielordner <repo>/target-eos-mem.
#   parity/mem/build.sh cargo zigbuild --release --target aarch64-unknown-linux-musl -p membridge [--features count|mimalloc]
#   parity/mem/build.sh cargo zigbuild --release --target aarch64-unknown-linux-musl -p eos-genetic --bin dvhub-optimize
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
CRATE=$(cd "$HERE/../.." && pwd)
ROOT=$(cd "$CRATE/../.." && pwd)
TGT=${EOS_TARGET:-target-eos-mem}
mkdir -p "$ROOT/$TGT"
exec docker run --rm --platform "${EOS_PLATFORM:-linux/arm64}" \
  -v "$CRATE:/ws/eos-genetic:ro" -v "$HERE/ws-Cargo.toml:/ws/Cargo.toml:ro" -v "$HERE/membridge:/ws/membridge:ro" \
  -v "$ROOT/$TGT:/ws/target" -v eosgen-cargo-registry:/usr/local/cargo/registry -v eosgen-cargo-git:/usr/local/cargo/git \
  -e CARGO_TERM_COLOR=never -e CARGO_TARGET_DIR=/ws/target -w /ws "${EOS_BUILD_IMG:-dvhub-rs-builder:m0}" \
  sh -c '[ -f /ws/target/Cargo.lock ] && cp /ws/target/Cargo.lock /ws/Cargo.lock; "$@"; rc=$?; cp /ws/Cargo.lock /ws/target/Cargo.lock; exit $rc' sh "$@"
