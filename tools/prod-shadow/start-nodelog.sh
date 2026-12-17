#!/bin/sh
# Node-/api/status alle 10 s mitschreiben (nur GET auf 127.0.0.1:8080, Ausgabe rotierend, höchstens 2 × 32 MiB).
set -eu
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
systemd-run --unit=dvhub-rs-shadow-nodelog -p Nice=10 -p CPUQuota=5% -p MemoryMax=32M -p RuntimeMaxSec=${MAX:-$(( ${SECS:-90000} + ${GRACE:-600} ))} \
  -p IPAddressDeny=any -p IPAddressAllow=localhost -p ProtectSystem=strict -p ReadWritePaths=$D/out -p PrivateTmp=yes \
  -p NoNewPrivileges=yes -p CapabilityBoundingSet= -p RestrictAddressFamilies=AF_INET -p IOSchedulingClass=idle \
  /bin/sh $D/bin/statuslog.sh $D/out/node.ndjson ${NODE_PORT:-8080}
