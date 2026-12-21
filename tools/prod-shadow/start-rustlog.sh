#!/bin/sh
# Rust-/api/status des Schattens alle 10 s mitschreiben (nur GET auf 127.0.0.1:18180), gleicher Takt wie der Node-Mitschrieb.
set -eu
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
systemd-run --unit=dvhub-rs-shadow-rustlog -p Nice=10 -p CPUQuota=5% -p MemoryMax=32M -p RuntimeMaxSec=${MAX:-$(( ${SECS:-90000} + ${GRACE:-600} ))} \
  -p IPAddressDeny=any -p IPAddressAllow=localhost -p ProtectSystem=strict -p ReadWritePaths=$D/out -p PrivateTmp=yes \
  -p NoNewPrivileges=yes -p CapabilityBoundingSet= -p RestrictAddressFamilies=AF_INET -p IOSchedulingClass=idle \
  /bin/sh $D/bin/statuslog.sh $D/out/rust-status.ndjson ${SHADOW_HTTP_PORT:-18180}
