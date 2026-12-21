#!/bin/sh
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
systemd-run --unit=dvhub-rs-shadow-watchdog -p Nice=5 -p MemoryMax=32M -p RuntimeMaxSec=${MAX:-$(( ${SECS:-90000} + ${GRACE:-600} ))} \
  -E SHADOW_DIR=$D -E WD_MIN_MEM_MB=${WD_MIN_MEM_MB:-300} -E WD_MIN_DISK_MB=${WD_MIN_DISK_MB:-300} -E WD_MAX_TEMP_C=${WD_MAX_TEMP_C:-80} \
  -E WD_THERMAL_GLOB=${WD_THERMAL_GLOB:-/sys/class/thermal/thermal_zone*/temp} /bin/sh $D/bin/watchdog.sh
