# Bau-Umgebung für dvhub-rs: Rust + musl-Cross-Ziele über cargo-zigbuild, qemu-user für
# armv7-Tests, cargo-deny/cargo-audit. Läuft in Colima/Docker, nichts wird global auf dem
# Mac installiert. Rust und zig sind fest; cargo-zigbuild/-deny/-audit nehmen die jeweils
# neueste Fassung (alte cargo-audit lesen neue Advisory-Einträge nicht), `scripts/ci.sh` protokolliert
# die Versionen.
FROM rust:1.99.1-slim-bookworm

ARG ZIG_VERSION=0.13.0.post1
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3-pip ca-certificates file qemu-user-static procps git jq \
 && pip3 install --break-system-packages --no-cache-dir "ziglang==${ZIG_VERSION}" \
 && rm -rf /var/lib/apt/lists/*

RUN rustup component add clippy rustfmt \
 && rustup target add armv7-unknown-linux-musleabihf aarch64-unknown-linux-musl x86_64-unknown-linux-musl

RUN cargo install --locked cargo-zigbuild \
 && cargo install --locked cargo-deny \
 && cargo install --locked cargo-audit \
 && rm -rf /usr/local/cargo/registry /usr/local/cargo/git

# C++-Übersetzer für crates/dvhub-highs (HiGHS 1.12.0 wird aus den Quellen gebaut): nativer Bau und native Tests
# (`cargo test`) brauchen ein c++; die Cross-Ziele (cargo-zigbuild) bringen zig mit. Eigene Schicht am Ende, damit
# die langen `cargo install`-Schichten oben im Build-Cache bleiben (Image-Tag m1, seit 09.12.2026).
RUN apt-get update \
 && apt-get install -y --no-install-recommends g++ \
 && rm -rf /var/lib/apt/lists/*

# armv7-Tests laufen unter qemu-user (Zeiten nicht repräsentativ, nur Funktion).
ENV CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUNNER=qemu-arm-static
WORKDIR /w
