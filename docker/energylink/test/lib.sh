# Gemeinsame Helfer der Container-Prüfungen (P19). Einbinden mit: . "$(dirname "$0")/lib.sh"
# Alle Prüfungen laufen ohne Netz (--network none), nur in Colima (Vorgabe Profil rs-p19), nie gegen Geräte.
# Container und Volumes heißen dvhub-rs-p19-* und werden am Ende wieder entfernt.
set -u
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-p19/docker.sock"
pass=0 fail=0
ok() { echo "OK   $*"; pass=$((pass + 1)); }
no() { echo "ROT  $*"; fail=$((fail + 1)); }
chk() { local n="$1"; shift; if "$@" >/dev/null 2>&1; then ok "$n"; else no "$n"; fi; }
ex() { docker exec "$C" "$@"; }
warte() { local s=$1 i; shift; for i in $(seq 1 "$s"); do "$@" >/dev/null 2>&1 && { echo "     (nach ${i}s)"; return 0; }; sleep 1; done; return 1; }
sql() { docker exec -i "$C" su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub "$@"; }
health() { ex wget -q -T 5 -O /dev/null http://127.0.0.1:8080/healthz; }
store_ok() { ex wget -q -T 5 -O - http://127.0.0.1:8080/healthz 2>/dev/null | grep -q '"store":true'; }
# Erste PID, deren Befehlszeile mit <text> beginnt.
pidvon() { docker exec "$C" sh -c "for p in /proc/[0-9]*; do [ \"\$(tr '\\0' ' ' < \$p/cmdline 2>/dev/null | cut -c1-${#1})\" = \"$1\" ] && basename \$p; done | sort -n | head -1"; }
mem() { ex sh -c 'echo "cur=$(($(cat /sys/fs/cgroup/memory.current)/1048576)) peak=$(($(cat /sys/fs/cgroup/memory.peak 2>/dev/null || echo 0)/1048576)) anon=$(awk "/^anon /{print int(\$2/1048576)}" /sys/fs/cgroup/memory.stat) file=$(awk "/^file /{print int(\$2/1048576)}" /sys/fs/cgroup/memory.stat) shmem=$(awk "/^shmem /{print int(\$2/1048576)}" /sys/fs/cgroup/memory.stat) kern=$(awk "/^kernel /{print int(\$2/1048576)}" /sys/fs/cgroup/memory.stat) oom_kill=$(awk "/^oom_kill /{print \$2}" /sys/fs/cgroup/memory.events)"'; }
# Lauschende TCP-Adressen (hex aus /proc, ohne ss): „ip:port“ je Zeile.
ports() { ex sh -c 'cat /proc/net/tcp /proc/net/tcp6 2>/dev/null' | awk '$4 == "0A" { print $2 }' | while IFS=: read -r a p; do
  if [ ${#a} = 8 ]; then ip=$(printf '%d.%d.%d.%d' 0x${a:6:2} 0x${a:4:2} 0x${a:2:2} 0x${a:0:2}); else ip="[$a]"; fi
  echo "$ip:$((16#$p))"; done | sort -u; }
# Aufruf der API mit dem Token der Anlage (nie ausgeben): api <methode> <pfad> [json-datei-im-container]
api() { docker exec -e M="$1" -e P="$2" -e B="${3:-}" "$C" sh -c '
  c="${DV_APP_CONFIG:-/data/config/config.json}"
  if command -v jq >/dev/null; then T=$(jq -r ".apiToken // empty" "$c")
  else T=$(node -e "process.stdout.write(String(JSON.parse(require(\"fs\").readFileSync(process.argv[1])).apiToken||\"\"))" "$c"); fi
  if [ "$M" = GET ]; then wget -q -T 60 --header "Authorization: Bearer $T" -O - "http://127.0.0.1:8080$P"
  else wget -q -T 60 --header "Authorization: Bearer $T" --header "Content-Type: application/json" --post-file="$B" -O - "http://127.0.0.1:8080$P"; fi'; }
weg() { docker rm -f "$C" >/dev/null 2>&1; docker volume rm "$V" >/dev/null 2>&1; return 0; }
ende() { echo "ERGEBNIS $pass OK, $fail ROT"; [ "$fail" = 0 ]; }
