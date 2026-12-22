#!/bin/bash
# childwatch.sh OUT.csv [PERIOD_S] – Spitzen-RSS (VmHWM) jedes Kindprozesses `dvhub-optimize run`.
OUT=$1; PER=${2:-0.02}; echo "pid,hwm_kb,rss_last_kb,ts" > "$OUT"
declare -A H R
if command -v pgrep >/dev/null; then
  kids() { pgrep -f 'dvhub-optimize[^ ]* run '; }
else  # ohne procps: /proc ohne Unterprozesse durchsuchen
  kids() { local d a; for d in /proc/[0-9]*; do mapfile -d '' a < $d/cmdline 2>/dev/null || continue
    [[ ${a[0]:-} == *dvhub-optimize* && ${a[1]:-} == run ]] && echo ${d#/proc/}; done; }
fi
while :; do
  seen=" "
  for p in $(kids); do
    while read -r k v _; do
      case $k in VmHWM:) H[$p]=$v;; VmRSS:) R[$p]=$v;; esac
    done < /proc/$p/status 2>/dev/null
    seen+="$p "
  done
  for p in "${!H[@]}"; do
    case $seen in *" $p "*) ;; *) echo "$p,${H[$p]},${R[$p]},$(date +%s)" >> "$OUT"; unset "H[$p]" "R[$p]";; esac
  done
  sleep "$PER"
done
