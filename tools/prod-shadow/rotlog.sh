#!/bin/sh
# Standardeingabe in eine Datei schreiben, mit Obergrenze: ab ROTLOG_MAX_BYTES (Vorgabe 4 MiB) nach DATEI.1 verschieben
# (die alte .1 fällt weg) – höchstens zwei Dateien. Aufruf: dvhub … 2>&1 | rotlog.sh DATEI
OUT=${1:?DATEI}
MAXB=${ROTLOG_MAX_BYTES:-4194304}
n=0
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$OUT"
  n=$((n + 1))
  if [ $((n % 50)) -eq 0 ]; then
    size=$(stat -c %s "$OUT" 2>/dev/null || echo 0)
    [ "$size" -gt "$MAXB" ] && mv -f "$OUT" "$OUT.1"
  fi
done
