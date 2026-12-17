#!/bin/bash
# stack-rss.sh <image> <kombi|ohne-db> — Speicher des ganzen Stacks auf armv7 (32 Bit, unter qemu in Colima) gegen die
# Grenze für Kleinstgeräte (Autarq PV Controller: 512 MB, ~61 % belegt; Ziel < 180 MB für unseren Stack).
#   kombi   = Kombi-Image (dvhub + PostgreSQL/TimescaleDB + dvhub-eebus) mit Füllung und Einfüge-Last
#   ohne-db = App-Image (DB=extern) ohne Datenbank: dvhub + dvhub-eebus allein (Aufzeichnung aus)
# Gemessen: Summe PSS (geteilter Speicher anteilig, das ehrliche Maß) und Summe RSS (Obergrenze, zählt geteilte
# Seiten mehrfach) aller Prozesse, dazu cgroup (anon, Dateicache) – Leerlauf, Spitze während OHMRAKEL-Läufen
# (armv7-ohmrakel-bench, gleiche Crate wie in dvhub, als eigener Prozess). Hartes Limit: MB (Vorgabe 180) – kein OOM.
# SYS_PTRACE nur, um /proc/<pid>/smaps_rollup fremder Nutzer zu lesen. Ohne Netz, nur lokal.
# ACHTUNG armv7 = NUR FUNKTIONSTEST: Die Speicherzahlen sind unter qemu-user NICHT gültig (zählt den Emulator je Prozess mit,
# 13.12.: 342 statt real weniger). Maßgeblich für Autarq (< 180 MB) ist packaging/test/autarq-180/autarq-180.sh (ganze VM).
# ACHTUNG qemu: unter qemu-user trägt JEDER Prozess den Emulator samt Übersetzungs-Cache mit (dvhub allein: arm64 nativ
# ~10 MiB RSS, unter qemu-arm ~36 MiB) – armv7-Werte hier sind eine grobe Obergrenze; arm64 nativ ist das bessere Maß
# für den Speicher der Programme selbst (32 Bit braucht eher weniger).
. "$(dirname "$0")/lib.sh"
IMG=$1 ART=$2 MB=${MB:-180} GRENZE=${GRENZE_MB:-180}
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
ARCH=$(docker image inspect -f '{{.Architecture}}' "$IMG")   # arm (32 Bit, unter qemu) oder arm64 (nativ, Vergleich)
OHM_BENCH=${OHM_BENCH:-$ROOT/bench-out/p19/werkzeug/$ARCH/ohmrakel-bench}
OHM_FIX=${OHM_FIX:-$HOME/Projects/eos-bench/ohmrakel42/rust-release/fixtures}
C=dvhub-rs-p19-v7rss-$ART V=dvhub-rs-p19-v7rss-$ART
weg; trap weg EXIT
case "$ART" in
  kombi) docker run -d --name "$C" --network none --memory="${MB}m" --memory-swap="${MB}m" --cpus=2 --cap-add SYS_PTRACE \
           -v "$V:/data" "$IMG" >/dev/null || exit 9 ;;
  ohne-db) docker run -d --name "$C" --network none --memory="${MB}m" --memory-swap="${MB}m" --cpus=2 --cap-add SYS_PTRACE \
           -v "$V-c:/etc/dvhub" -v "$V-d:/var/lib/dvhub" "$IMG" >/dev/null || exit 9 ;;
  *) echo "kombi|ohne-db" >&2; exit 2 ;;
esac
trap 'weg; docker volume rm "$V-c" "$V-d" >/dev/null 2>&1' EXIT
[ "$ARCH" = arm ] && echo "== HINWEIS: armv7 unter qemu-user – Speicherzahlen ungültig, nur Funktionstest (Messung: packaging/test/autarq-180)"
echo "== $IMG ($ART), Limit $MB MiB, $(docker image inspect -f '{{.Architecture}}/{{.Variant}}' "$IMG")"
warte 400 health >/dev/null && ok "gesund ($ARCH)" || { no "startet nicht"; docker logs "$C" 2>&1 | tail -20; ende; exit 1; }
[ "$ART" = kombi ] && { warte 120 store_ok >/dev/null && ok "zeichnet auf" || no "zeichnet nicht auf"; }
ex sh -c 'file /usr/local/bin/dvhub 2>/dev/null || head -c 20 /usr/local/bin/dvhub | od -An -tx1 | head -1' | sed 's/^/     dvhub: /' | cut -c1-120
# Eine Zeile: pss_sum rss_sum (MiB) | cgroup cur anon file
mess() { ex sh -c 'p=0; r=0; for d in /proc/[0-9]*; do [ -r $d/smaps_rollup ] || continue
    eval $(awk "/^Rss:/{print \"a=\"\$2} /^Pss:/{print \"b=\"\$2}" $d/smaps_rollup 2>/dev/null); r=$((r + ${a:-0})); p=$((p + ${b:-0})); a=0; b=0; done
  echo "$((p/1024)) $((r/1024)) $(($(cat /sys/fs/cgroup/memory.current)/1048576)) $(awk "/^anon /{print int(\$2/1048576)}" /sys/fs/cgroup/memory.stat) $(awk "/^file /{print int(\$2/1048576)}" /sys/fs/cgroup/memory.stat)"'; }
proz() { ex sh -c 'for d in /proc/[0-9]*; do [ -r $d/smaps_rollup ] || continue; b=$(awk "/^Pss:/{print int(\$2/1024)}" $d/smaps_rollup); c=$(tr "\0" " " < $d/cmdline | cut -c1-40); [ -n "$c" ] && echo "$b MiB $c"; done' | sort -rn | head -8; }
sleep 90
read -r P0 R0 G0 A0 F0 <<<"$(mess)"
echo "     Leerlauf: PSS $P0 MiB, RSS-Summe $R0 MiB | cgroup $G0 MiB (anon $A0, Dateicache $F0)"
proz | sed 's/^/       /'
if [ "$ART" = kombi ]; then
  I="insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit)"
  sql -c "$I select 'v7_'||k,'import','test','raw',t,900,k*100+extract(epoch from t)::bigint % 900,'W' from generate_series(1,38) k, generate_series(now()-interval '30 days', now(), interval '15 minutes') t" >/dev/null \
    && echo "     gefüllt: $(sql -c 'select count(*) from timeseries_samples') Messwerte" || no "füllen"
  docker exec -d "$C" sh -c 'rm -f /tmp/halt; while [ ! -e /tmp/halt ]; do su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c "insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit) select '"'"'v7l_'"'"'||k,'"'"'live'"'"','"'"'local_poll'"'"','"'"'raw'"'"',now(),5,random()*1000,'"'"'W'"'"' from generate_series(1,30) k" >/dev/null 2>&1; sleep 5; done'
fi
FIXES=""
if [ -x "$OHM_BENCH" ] && [ -d "$OHM_FIX" ]; then
  docker cp -q "$OHM_BENCH" "$C:/usr/local/bin/ohmrakel-bench"
  for f in heuteevdm24+low y34ev noev+reserve; do docker cp -q "$OHM_FIX/$f.json" "$C:/tmp/ohm-$f.json" && ex chmod 644 "/tmp/ohm-$f.json" && FIXES="$FIXES $f"; done
else no "ohmrakel-bench für armv7 fehlt ($OHM_BENCH)"; fi
MAXP=0 MAXR=0 MAXG=0
( for f in $FIXES $FIXES; do ex sh -c "su-exec dvhub ohmrakel-bench zeit --threads 1 --lauf cold --anzahl 1 /tmp/ohm-$f.json >/dev/null 2>&1; echo \"     OHMRAKEL $f rc=\$?\""; done; touch "${TMPDIR:-/tmp}/p19-v7-$$" ) &
while [ ! -e "${TMPDIR:-/tmp}/p19-v7-$$" ]; do
  read -r P R G _ _ <<<"$(mess)"; [ "${P:-0}" -gt "$MAXP" ] && MAXP=$P; [ "${R:-0}" -gt "$MAXR" ] && MAXR=$R; [ "${G:-0}" -gt "$MAXG" ] && MAXG=$G
  sleep 0.5
done; wait; rm -f "${TMPDIR:-/tmp}/p19-v7-$$"
ex touch /tmp/halt 2>/dev/null
read -r P1 R1 G1 A1 F1 <<<"$(mess)"
echo "     Spitze mit OHMRAKEL${FIXES:+ ($FIXES je 2×)}$([ "$ART" = kombi ] && echo " + Einfüge-Last"): PSS $MAXP MiB, RSS-Summe $MAXR MiB, cgroup $MAXG MiB"
echo "     danach: PSS $P1 MiB | cgroup $G1 MiB (anon $A1, Dateicache $F1), oom_kill=$(ex awk '/^oom_kill /{print $2}' /sys/fs/cgroup/memory.events), Neustarts=$(docker inspect -f '{{.RestartCount}}' "$C")"
[ "$MAXP" -gt 0 ] && [ "$MAXP" -lt "$GRENZE" ] && ok "Stack-PSS-Spitze $MAXP MiB < $GRENZE MiB" || no "Stack-PSS-Spitze $MAXP MiB ≥ $GRENZE MiB"
[ "$MAXR" -gt 0 ] && [ "$MAXR" -lt "$GRENZE" ] && ok "auch RSS-Summe (Obergrenze) $MAXR MiB < $GRENZE MiB" || echo "     Hinweis: RSS-Summe $MAXR MiB ≥ $GRENZE MiB (zählt geteilte PostgreSQL-Seiten je Prozess)"
[ "$(ex awk '/^oom_kill /{print $2}' /sys/fs/cgroup/memory.events)" = 0 ] && alive_ok=1 || alive_ok=0
[ "$alive_ok" = 1 ] && health && ok "kein OOM im Limit $MB MiB, läuft" || no "OOM oder nicht gesund im Limit $MB MiB"
ende
