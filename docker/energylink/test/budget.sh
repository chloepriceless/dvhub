#!/bin/bash
# budget.sh <image> <mb> <kerne> — Budget-Messung wie runde-spine/test-spine.sh (Node-Kombi): RAM, CPU (Spitzen über
# 1/10/60 s), Platte und Schreibmenge im Leerlauf und unter Last. Ohne Netz, nur lokal; kein echtes Gerät.
# Last: ~3 Mio. Messwerte wie nach einem Jahr, Komprimierung Block für Block, OHMRAKEL-Läufe (Rust-Kern) und
# API-Abfragen gleichzeitig. Der Optimierer rechnet in 1.1 in dvhub selbst; hier läuft derselbe Kern als eigener
# Prozess (`ohmrakel-bench`, gleiche Crate, opt-level 3) mit den Aufnahmen aus eos-bench – Summe RAM = dvhub + Kern.
# CSV/Parquet-Export ist in Rust portiert (routes.rs /api/history/raw/export.csv|.parquet) und läuft wie in der
# Node-Messung in der Last mit.
# Umgebung: LEER_S (Leerlauf-Messung, 180), WARM_S (Wartezeit nach dem Start vor der Leerlauf-Messung, 0),
#   NUR_LEER=1 (nur Leerlauf, z. B. zum Vergleich mit dem 1.0.13-Kombi-Image), NAME (Container/Volume),
#   OHM_BENCH (Pfad zu ohmrakel-bench für die Plattform), OHM_FIX (Aufnahmen)
. "$(dirname "$0")/lib.sh"
IMG=$1 MB=$2 KERNE=$3; C=${NAME:-dvhub-rs-p19-budget} V=${NAME:-dvhub-rs-p19-budget}; rot=0
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
OHM_BENCH=${OHM_BENCH:-$ROOT/bench-out/p19/werkzeug/arm64/ohmrakel-bench}
OHM_FIX=${OHM_FIX:-$HOME/Projects/eos-bench/ohmrakel42/rust-release/fixtures}
LEER_S=${LEER_S:-180} WARM_S=${WARM_S:-0}
pgw() { sql -F ' ' -c "select (select wal_bytes from pg_stat_wal), (select buffers_written from pg_stat_checkpointer), (select buffers_clean from pg_stat_bgwriter)" 2>/dev/null; }
r() { echo "ROT  $*"; rot=1; }
# Nach einem fehlgeschlagenen Abruf: Grund (Statuszeile oder wget-Meldung) des nächsten Versuchs, damit FEHLER erklärbar ist.
# 429 ist gewollt (Rate-Limit wie Node: 600 Anfragen/min je Adresse, auch im LAN) und kein Fehler; der Dauerabruf der Last
# überschreitet es. Nur andere Antworten bleiben „FEHLER“.
fehl() { local g; g=$(probe "$2"); case "$g" in *429*) echo "     $1 429 (Rate-Limit, wie Node)";; *) echo "     $1 FEHLER: $g";; esac; }
probe() { docker exec -e P="$1" "$C" sh -c 'T=$(jq -r ".apiToken // empty" "${DV_APP_CONFIG:-/data/config/config.json}"); wget -S -T 20 --header "Authorization: Bearer $T" -O /dev/null "http://127.0.0.1:8080$P" 2>&1 | grep -m1 "HTTP/\|wget:"' 2>&1 | head -n 1; }
io() { ex sh -c 'awk "{for(i=2;i<=NF;i++){split(\$i,a,\"=\"); if(a[1]==\"wbytes\")w+=a[2]; if(a[1]==\"wios\")o+=a[2]}} END{print w+0, o+0}" /sys/fs/cgroup/io.stat'; }
weg
docker run -d --name "$C" --network none --memory="${MB}m" --memory-swap="${MB}m" --cpus="$KERNE" -v "$V:/data" "$IMG" >/dev/null || exit 9
warte 120 health >/dev/null; warte 60 store_ok >/dev/null; sleep 12
echo "== Limit ${MB} MiB, $KERNE Kern(e), Leerlauf frisch: $(mem)"
echo "     Image: $(docker image inspect -f '{{.Size}}' "$IMG" | awk '{printf "%.0f MB entpackt", $1/1e6}')"
sampler() { docker exec -d "$C" sh -c "rm -f /tmp/halt; while [ ! -e /tmp/halt ]; do read u _ < /proc/uptime; echo \"\$u \$(awk '/^usage_usec/{print \$2}' /sys/fs/cgroup/cpu.stat) \$(cat /sys/fs/cgroup/memory.current) \$(awk '/^file /{f=\$2} /^shmem /{h=\$2} END{print f-h}' /sys/fs/cgroup/memory.stat)\"; sleep 1; done > /tmp/cpu-$1"; }
auswert() { ex touch /tmp/halt; sleep 2; ex cat "/tmp/cpu-$1" | python3 -I -c "
import sys
d=[list(map(float,l.split())) for l in sys.stdin if len(l.split())==4]
if len(d)<3: print('     ROT: zu wenig Messpunkte'); sys.exit()
def sp(w):
    m=0
    for i in range(len(d)):
        j=next((k for k in range(i+1,len(d)) if d[k][0]-d[i][0]>=w-0.2),None)
        if j is not None: m=max(m,(d[j][1]-d[i][1])/1e6/(d[j][0]-d[i][0]))
    return m
t=d[-1][0]-d[0][0]
print('     CPU $1: %.0f s, Mittel %.3f Kerne, Spitze 1 s %.2f, 10 s %.2f, 60 s %.2f Kerne | RAM-Spitze gesamt %.0f MiB, ohne Dateicache %.0f MiB'%(t,(d[-1][1]-d[0][1])/1e6/t,sp(1),sp(10),sp(60),max(x[2] for x in d)/1048576,max(x[2]-x[3] for x in d)/1048576))"; }
[ "$WARM_S" = 0 ] || { sleep "$WARM_S"; echo "     nach ${WARM_S} s Einlaufen: $(mem)"; }
# Erst den Start-Schmutz wegschreiben (Erweiterung/Migrationen ≈ 1 400 Katalog-Seiten, sonst landen sie im ersten
# Checkpoint nach 15 min und verfälschen jedes Fenster, das ihn enthält). Dauerzustand genauer: test/schreiben.sh.
sql -c "CHECKPOINT" >/dev/null 2>&1; sleep 3
read -r W0 O0 <<<"$(io)"; read -r A0 B0 K0 <<<"$(pgw)"; sampler leerlauf; sleep "$LEER_S"; auswert leerlauf; read -r W1 O1 <<<"$(io)"; read -r A1 B1 K1 <<<"$(pgw)"
echo "     Schreiben Leerlauf: $(( (W1 - W0) / 1024 )) KiB, $(( O1 - O0 )) Vorgänge in ${LEER_S} s (≈ $(( (W1 - W0) * 3600 / LEER_S / 1048576 )) MiB/h, ohne Geräte)"
echo "     davon PostgreSQL: WAL $(( (${A1:-0} - ${A0:-0}) / 1024 )) KiB, Checkpoint-Seiten $(( ${B1:-0} - ${B0:-0} )), Hintergrund-Seiten $(( ${K1:-0} - ${K0:-0} )) (je 8 KiB)"
ex sh -c 'for p in /proc/[0-9]*; do w=$(awk "/^write_bytes/{print \$2}" $p/io 2>/dev/null); [ "${w:-0}" -gt 1048576 ] && echo "$((w/1048576)) MiB $(tr "\0" " " < $p/cmdline | cut -c1-50)"; done' 2>/dev/null | sort -rn | head -6 | sed 's/^/       je Prozess seit Start: /'
if [ "${NUR_LEER:-0}" = 1 ]; then weg; echo "ERGEBNIS $([ $rot = 0 ] && echo OK || echo ROT)"; exit $rot; fi
T=$(date +%s)
# Aufbau wie nach einem Jahr (wie test-spine.sh): alte 15-min-Werte in 30-Tage-Blöcken, junge in 6-h-Blöcken, Rohwerte.
I="insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit)"
sql -c "select set_chunk_time_interval('timeseries_samples', interval '30 days')" >/dev/null
for ((x=365; x>31; x-=10)); do y=$((x-10)); [ $y -lt 31 ] && y=31
  sql -c "$I select 'lang_'||k,'import','test','raw',t,900,(random()*9000)::int,'W' from generate_series(1,38) k, generate_series(now()-interval '$x days', now()-interval '$y days'-interval '15 minutes', interval '15 minutes') t" >/dev/null || r "Füllen alt ab Tag $x"
done
sql -c "select set_chunk_time_interval('timeseries_samples', interval '6 hours')" >/dev/null
for ((x=30; x>0; x-=5)); do y=$((x-5))
  sql -c "$I select 'lang_'||k,'import','test','raw',t,900,(random()*9000)::int,'W' from generate_series(1,38) k, generate_series(now()-interval '$x days', now()-interval '$y days'-interval '15 minutes', interval '15 minutes') t" >/dev/null || r "Füllen neu ab Tag $x"
  sql -c "$I select 'last_'||k,'live','local_poll','raw',t,60,(random()*9000)::int,'W' from generate_series(1,40) k, generate_series(now()-interval '$x days', now()-interval '$y days'-interval '1 minute', interval '1 minute') t" >/dev/null || r "Füllen roh ab Tag $x"
done
echo "== gefüllt in $(( $(date +%s) - T ))s: Zeilen=$(sql -c "select count(*) from timeseries_samples") Blöcke=$(sql -c "select count(*) from show_chunks('timeseries_samples')") DB=$(sql -c "select pg_size_pretty(pg_database_size('dvhub'))") WAL=$(ex du -sm /data/db/pg_wal | cut -f1)MB $(mem)"
FIXES=""
if [ -x "$OHM_BENCH" ] && [ -d "$OHM_FIX" ]; then
  docker cp -q "$OHM_BENCH" "$C:/usr/local/bin/ohmrakel-bench"
  for f in heuteevdm24+low y34ev noev+reserve; do docker cp -q "$OHM_FIX/$f.json" "$C:/tmp/ohm-$f.json" && ex chmod 644 "/tmp/ohm-$f.json" && FIXES="$FIXES $f"; done
  echo "== OHMRAKEL allein (1 Thread, nice 10, oom 800 wie EOS in 1.0.x)"
  for f in $FIXES; do ex sh -c "echo 800 > /proc/self/oom_score_adj; s=\$(awk '{printf \"%d\", \$1*1000}' /proc/uptime); nice -n 10 su-exec dvhub ohmrakel-bench zeit --threads 1 --lauf cold --anzahl 1 /tmp/ohm-$f.json >/tmp/ohm-$f.out 2>&1 & p=\$!; m=0; while [ -r /proc/\$p/status ] && ! grep -q '^State:.*Z' /proc/\$p/status; do v=\$(awk '/VmHWM/{print \$2}' /proc/\$p/status 2>/dev/null); [ \${v:-0} -gt \$m ] && m=\$v; sleep 0.05; done; wait \$p; r=\$?; e=\$(awk '{printf \"%d\", \$1*1000}' /proc/uptime); echo \"     $f: rc=\$r \$((e-s)) ms Spitze=\$((m/1024)) MB | \$(tail -n 1 /tmp/ohm-$f.out | cut -c1-100)\""; done
else
  echo "     (ohne OHMRAKEL: $OHM_BENCH oder $OHM_FIX fehlt)"
fi
echo "== alles gleichzeitig"; read -r W2 O2 <<<"$(io)"; sampler last
( for f in $FIXES $FIXES; do ex sh -c "echo 800 > /proc/self/oom_score_adj; nice -n 10 su-exec dvhub ohmrakel-bench zeit --threads 1 --lauf cold --anzahl 1 /tmp/ohm-$f.json >/dev/null 2>&1; echo \"     OHMRAKEL $f rc=\$?\""; done ) & a=$!
( sql -c "do \$\$ declare c regclass; begin for c in select show_chunks('timeseries_samples', older_than => interval '1 day') loop perform compress_chunk(c, if_not_compressed => true); commit; end loop; end \$\$" 2>&1 | tail -1
  echo "     komprimierte Blöcke: $(sql -c "select count(*) from timescaledb_information.chunks where hypertable_name='timeseries_samples' and is_compressed")" ) & b=$!
( n=0; while kill -0 $a 2>/dev/null || kill -0 $b 2>/dev/null; do api GET /api/status >/dev/null 2>&1 || fehl /api/status /api/status; n=$((n+1)); done; echo "     /api/status: $n Abrufe" ) & c=$!
# Rohdaten-Export (wie Node in der Last): von 30 Tage zurück bis jetzt, Reihenfolge DESC fest im Handler raw_export;
# nur der Zeitraum wird per from-Parameter gesetzt (ISO 8601, wie parse_raw_query ihn liest).
F=$(sql -c "select to_char(now() - interval '30 days', 'YYYY-MM-DD')") || r "from-Datum fehlgeschlagen"
[ -n "$F" ] || r "from-Datum leer"
( if [ -n "$F" ]; then n=0; while kill -0 $a 2>/dev/null || kill -0 $b 2>/dev/null; do api GET "/api/history/raw/export.csv?from=$F" >/dev/null 2>&1 || fehl /api/history/raw/export.csv "/api/history/raw/export.csv?from=$F"; api GET "/api/history/raw/export.parquet?from=$F" >/dev/null 2>&1 || fehl /api/history/raw/export.parquet "/api/history/raw/export.parquet?from=$F"; n=$((n+1)); done; echo "     /api/history/raw/export: $n Abrufe (je csv+parquet)"; else echo "     /api/history/raw/export ohne from-Datum nicht gestartet"; fi ) & d=$!
( while kill -0 $a 2>/dev/null || kill -0 $b 2>/dev/null; do s=$(python3 -I -c 'import time;print(time.time())'); ex wget -q -T 20 -O /dev/null http://127.0.0.1:8080/healthz 2>/dev/null || echo "     healthz FEHLER"; python3 -I -c "import time;print(round((time.time()-$s)*1000))"; sleep 2; done | awk '/FEHLER/{print;next}{n++; if($1>m)m=$1}END{print "     healthz: "n" Abfragen, langsamste "m" ms (samt docker exec)"}' ) & e=$!
wait $a $b; wait $c $d $e; auswert last; read -r W3 O3 <<<"$(io)"
echo "     Schreiben unter Last: $(( (W3 - W2) / 1048576 )) MiB, $(( O3 - O2 )) Vorgänge"
echo "     gedrosselt: $(ex awk '/^nr_periods|^nr_throttled|^throttled_usec/{printf "%s=%s ",$1,$2}' /sys/fs/cgroup/cpu.stat)"
echo "== nach Last: $(mem) DB=$(sql -c "select pg_size_pretty(pg_database_size('dvhub'))") WAL=$(ex du -sm /data/db/pg_wal | cut -f1)MB /data=$(ex du -sm /data | cut -f1)MB"
ex sh -c 'for p in /proc/[0-9]*; do c=$(tr "\0" " " < $p/cmdline 2>/dev/null | cut -c1-30); case "$c" in "/usr/local/bin/dvhub serve"*|node*|postgres*) echo "     $c HWM=$(($(awk "/VmHWM/{print \$2}" $p/status)/1024))MB RSS=$(($(awk "/VmRSS/{print \$2}" $p/status)/1024))MB";; esac; done'
echo "     Neustarts=$(docker inspect -f '{{.RestartCount}} läuft={{.State.Running}} oom={{.State.OOMKilled}}' "$C")"
docker logs "$C" 2>&1 | grep -E "\[energylink\].*(beendet|FEHLER)|out of memory|terminated by signal|panicked" | head
docker logs "$C" 2>&1 | grep -q 'out of shared memory' && r "out of shared memory"
[ "$(docker inspect -f '{{.RestartCount}}{{.State.OOMKilled}}{{.State.Running}}' "$C")" = 0falsetrue ] || r "Neustart/OOM"
[ "$(ex awk '/^oom_kill /{print $2}' /sys/fs/cgroup/memory.events)" = 0 ] || r "oom_kill"
health || r "DVhub antwortet nach der Last nicht"
weg; echo "ERGEBNIS $([ $rot = 0 ] && echo OK || echo ROT)"; exit $rot
