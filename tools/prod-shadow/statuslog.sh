#!/bin/sh
# /api/status einer DVhub-Instanz (Node oder Rust) alle 10 s mitschreiben – nur GET, nur 127.0.0.1.
#   statuslog.sh AUSGABE [PORT] [JQ-FILTER]      (Vorgabe: Port 8080 = Node, Filter neben dem Skript)
# Ausgabe: NDJSON, je Probe eine Zeile (auch bei Fehlern). Die Proben liegen auf vollen 10-s-Zeitpunkten, damit Node und
# Rust fast gleichzeitig abgefragt werden. Rotation: ab STATUSLOG_MAX_BYTES (Vorgabe 32 MiB) wird nach AUSGABE.1
# verschoben (die alte .1 fällt weg) – höchstens zwei Dateien, also höchstens das Doppelte auf der Platte.
OUT=${1:-/root/dvhub-rs-shadow/out/node.ndjson}
PORT=${2:-8080}
HERE=$(cd "$(dirname "$0")" && pwd)
FILTER=${3:-$HERE/status-filter.jq}
MAXB=${STATUSLOG_MAX_BYTES:-33554432}
while :; do
  sleep $((10 - $(date +%s) % 10))
  t0=$(date +%s%3N)
  body=$(/usr/bin/curl -s -m 5 -w '\n%{http_code} %{time_total}' "http://127.0.0.1:$PORT/api/status"); rc=$?
  meta=$(printf '%s' "$body" | tail -n1)
  line=""
  [ $rc -eq 0 ] && line=$(printf '%s' "$body" | sed '$d' | /usr/bin/jq -c --arg t0 "$t0" --arg meta "$meta" -f "$FILTER" 2>/dev/null)
  # Jede Probe ergibt eine Zeile – auch ohne Antwort (Codex bdad6e8 P2).
  if [ -n "$line" ]; then printf '%s\n' "$line" >> "$OUT"
  else echo "{\"t_ms\":$t0,\"http\":\"fail\",\"curl_rc\":$rc,\"meta\":\"$(printf '%s' "$meta" | tr -cd '0-9. ')\"}" >> "$OUT"; fi
  size=$(stat -c %s "$OUT" 2>/dev/null || echo 0)
  [ "$size" -gt "$MAXB" ] && mv -f "$OUT" "$OUT.1"
done
