#!/bin/bash
# replay.sh JOBS N OUT.csv BRIDGE [ARGS]  – N Pläne (zyklisch) in EINEN Prozess, RSS nach jedem Plan.
# Braucht bash ≥ 4 (coproc, mapfile) – Linux/eHive; auf dem Mac replay.py nehmen.
# Umgebung: CACHE=k ersetzt fitness_cache_max_entries in jedem Auftrag (DVhub: 0).
set -u
JOBS=$1; N=$2; OUT=$3; shift 3
mapfile -t L < <(grep -v '^[[:space:]]*$' "$JOBS")
if [ -n "${CACHE:-}" ]; then
  for k in "${!L[@]}"; do L[$k]=$(printf '%s' "${L[$k]}" | sed -E "s/\"fitness_cache_max_entries\": ?(null|-?[0-9]+)/\"fitness_cache_max_entries\": $CACHE/"); done
fi
coproc BR { exec "$@"; }
pid=$BR_PID
st() { awk '/^VmRSS/{r=$2} /^VmHWM/{h=$2} END{print r","h}' /proc/$pid/status; }
echo "i,job,rss_kb,hwm_kb,el,evals,cache_keys,live_kb,peak_kb" > "$OUT"
echo "0,-1,$(st),0,0,0,0,0" >> "$OUT"
for ((i=0;i<N;i++)); do
  k=$((i % ${#L[@]}))
  printf '%s\n' "${L[$k]}" >&"${BR[1]}"
  IFS= read -r rep <&"${BR[0]}" || { echo "bridge died" >&2; exit 1; }
  case $rep in *'"ok":true'*) ;; *) echo "error: ${rep:0:300}" >&2; exit 1;; esac
  g() { printf '%s' "$rep" | grep -oE "\"$1\":[-0-9.e]+" | head -1 | cut -d: -f2; }
  echo "$((i+1)),$k,$(st),$(g el),$(g evaluations),$(g cache_keys),$(g live_kb),$(g peak_kb)" >> "$OUT"
done
eval "exec ${BR[1]}>&-"
wait $pid
