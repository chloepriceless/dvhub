#!/bin/sh
# Baut/testet eos-genetic im Docker (kein Rust auf dem Mac). Eigener Zielordner je Aufrufer
# (EOS_TARGET, Standard target-eos), gemeinsamer Cargo-Registry-Cache.
#
# Solange das Wurzel-Cargo.toml die Crate noch nicht als Mitglied führt, baut das Skript in
# einem Hilfs-Workspace /ws (Kopie der Wurzel-Cargo.toml mit members = ["crates/eos-genetic"]),
# ohne Dateien des Workspace-Agenten zu ändern.
# Eingehängt wird nur das Nötigste: die Crate (rw), die Wurzel-Cargo.toml (ro) und der eigene
# Zielordner. Weitere Pfade nur gezielt und lesend über EOS_EXTRA_MOUNTS, z. B.
#   EOS_EXTRA_MOUNTS="-v $HOME/Projects/eos-bench/native/m2:/m2:ro"
#   ./build-in-docker.sh cargo test
#   EOS_TARGET=target-eos-sol ./build-in-docker.sh cargo build --release
set -eu
CRATE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$CRATE/../.." && pwd)
TGT=${EOS_TARGET:-target-eos}
IMG=${EOS_BUILD_IMG:-dvhub-rs-builder:m0}
# Fehlt das gemeinsame Builder-Image, wird es aus docker/builder.Dockerfile gebaut.
if [ "$IMG" = dvhub-rs-builder:m0 ] && ! docker image inspect "$IMG" >/dev/null 2>&1; then
  docker build --platform "${EOS_PLATFORM:-linux/arm64}" -t "$IMG" -f "$ROOT/docker/builder.Dockerfile" "$ROOT/docker" >&2
fi
TTY=""
[ -t 0 ] && TTY="-i"
exec docker run --rm $TTY --platform ${EOS_PLATFORM:-linux/arm64} ${EOS_DOCKER_OPTS:-} \
  -v "$CRATE:/ws/crates/eos-genetic" -v "$ROOT/Cargo.toml:/root-Cargo.toml:ro" \
  -v "$ROOT/$TGT:/ws/target" ${EOS_EXTRA_MOUNTS:-} \
  -v eosgen-cargo-registry:/usr/local/cargo/registry -v eosgen-cargo-git:/usr/local/cargo/git \
  -e CARGO_TERM_COLOR=never -e CARGO_PROFILE_RELEASE_OPT_LEVEL=3 -e CARGO_PROFILE_RELEASE_PANIC=unwind \
  -w /ws "$IMG" sh -c 'sed "s#^members = .*#members = [\"crates/eos-genetic\"]#" /root-Cargo.toml > /ws/Cargo.toml && [ -f /ws/target/Cargo.lock ] && cp /ws/target/Cargo.lock /ws/Cargo.lock; "$@"; rc=$?; cp /ws/Cargo.lock /ws/target/Cargo.lock 2>/dev/null; exit $rc' sh "$@"
