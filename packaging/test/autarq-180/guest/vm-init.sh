#!/bin/sh
# vm-init.sh <sim-port-auf-dem-mac> <uhrzeit> [1 = Datenplatte ist neu und leer, formatieren]: Grundzustand nach dem Start der VM (cgroup v2, Datenplatte, Relay zum Simulator,
# Uhr). DVhub spricht das Victron-Gerät immer auf Port 502 an (Profilwert); der Simulator läuft auf dem Mac (127.0.0.1),
# die VM erreicht ihn über ein Relay 10.9.9.9:502 -> 10.0.2.2:<port>.
SIM=$1; NOW=$2
[ -n "$NOW" ] && date -s "$NOW" >/dev/null
mountpoint -q /sys/fs/cgroup || mount -t cgroup2 none /sys/fs/cgroup
echo "+memory +io +cpu" > /sys/fs/cgroup/cgroup.subtree_control 2>/dev/null
mkdir -p /sd
if ! mountpoint -q /sd && [ "${3:-0}" = 1 ]; then
  # Doppelt gesichert: nur auf Ansage UND nur, wenn am Anfang der Platte wirklich nichts steht.
  [ "$(dd if=/dev/vdb bs=1M count=4 2>/dev/null | tr -d '\000' | wc -c)" = 0 ] && mkfs.ext4 -q /dev/vdb
fi
mountpoint -q /sd || mount -o noatime /dev/vdb /sd || { echo "init-FEHLER: /dev/vdb nicht einhängbar"; exit 1; }
ip addr add 10.9.9.9/32 dev lo 2>/dev/null
pkill -f "nc -ll -s 10.9.9.9" 2>/dev/null
(setsid nc -ll -s 10.9.9.9 -p 502 -e nc 10.0.2.2 "$SIM" >/dev/null 2>&1 &)
echo init-ok
