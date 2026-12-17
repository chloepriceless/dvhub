#!/bin/sh
# hunger.sh <sekunden> — Ersatz für die Autarq-App (Heartbeat!): zählt außerhalb der cgroup „stack“ Schleifendurchläufe
# und die größte Lücke zwischen zwei Herzschlägen (10-ms-Takt). Ausgabe: "iter/s=<n> luecke_max_ms=<n>"
S=${1:-30}; END=$(( $(date +%s) + S )); n=0; max=0
last=$(awk '{printf "%d",$1*1000}' /proc/uptime)
while [ "$(date +%s)" -lt "$END" ]; do
  n=$((n+1)); i=0; while [ $i -lt 200 ]; do i=$((i+1)); done
  now=$(awk '{printf "%d",$1*1000}' /proc/uptime); g=$((now-last)); [ $g -gt $max ] && max=$g; last=$now
done
echo "iter/s=$((n/S)) luecke_max_ms=$max"
