#!/bin/sh
# api.sh <GET|POST> <pfad> [json-datei] — Aufruf der DVhub-API mit dem Token der Anlage (Token wird nie ausgegeben).
T=$(chroot /img jq -r '.apiToken // empty' /data/config/config.json)
M=$1; P=$2; B=$3
if [ "$M" = GET ]; then wget -q -T "${API_TIMEOUT:-120}" --header "Authorization: Bearer $T" -O - "http://127.0.0.1:8080$P"
else wget -q -T "${API_TIMEOUT:-120}" --header "Authorization: Bearer $T" --header "Content-Type: application/json" --post-file="${B:-/dev/null}" -O - "http://127.0.0.1:8080$P"; fi
