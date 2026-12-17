#!/bin/bash
# schreiben.sh <image> [minuten] [last 0|1] [docker-args…] — Schreibmenge des Kombi-Containers im Dauerzustand
# (Christins Regel „wenig schreiben“: SD/eMMC). Ablauf: Start, gesund + Aufzeichnung, 60 s, CHECKPOINT (Start-Schmutz
# aus Erweiterung/Migrationen raus), dann <minuten> (Vorgabe 60, mindestens zwei checkpoint_timeout) messen:
# Platte (cgroup io.stat), WAL (Bytes, Full-Page-Images, Schreibaufrufe), Checkpoint-Seiten, Hintergrund-Seiten.
# last=1: alle 5 s 30 Messwerte in einer Transaktion (wie der 5-s-Takt von DVhub mit Geräten). Ohne Netz, nur lokal.
# Umgebung: NAME (Container/Volume), MB (476), DB_CHECKPOINT_TIMEOUT (an das Image durchgereicht, wenn gesetzt),
#   GRENZE_KIB_H (Platte je Stunde; darüber ROT).
. "$(dirname "$0")/lib.sh"
IMG=$1 MIN=${2:-60} LAST=${3:-0}; shift; [ $# -gt 0 ] && shift; [ $# -gt 0 ] && shift
C=${NAME:-dvhub-rs-p19-schreiben} V=${NAME:-dvhub-rs-p19-schreiben}
weg; trap weg EXIT
docker run -d --name "$C" --network none --memory="${MB:-476}m" --memory-swap="${MB:-476}m" --cpus=2 \
  ${DB_CHECKPOINT_TIMEOUT:+-e DB_CHECKPOINT_TIMEOUT="$DB_CHECKPOINT_TIMEOUT"} -v "$V:/data" "$@" "$IMG" >/dev/null || exit 9
warte 180 health >/dev/null && warte 60 store_ok >/dev/null || { no "startet nicht"; ende; exit 1; }
sleep 60
io() { ex sh -c 'awk "{for(i=2;i<=NF;i++){split(\$i,a,\"=\"); if(a[1]==\"wbytes\")w+=a[2]; if(a[1]==\"wios\")o+=a[2]}} END{print w+0, o+0}" /sys/fs/cgroup/io.stat'; }
Q="select (select wal_bytes||' '||wal_fpi||' '||wal_write from pg_stat_wal), (select num_timed+num_requested||' '||buffers_written from pg_stat_checkpointer), (select buffers_clean from pg_stat_bgwriter)"
echo "== $IMG, $MIN min, last=$LAST, $(sql -c "select string_agg(name||'='||setting||coalesce(unit,''), ' ' order by name) from pg_settings where name in ('checkpoint_timeout','wal_writer_delay','synchronous_commit','max_wal_size','wal_compression')")"
sql -c "CHECKPOINT" >/dev/null; sleep 5
if [ "$LAST" = 1 ]; then
  docker exec -d "$C" sh -c 'while :; do su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c "insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit) select '"'"'last_'"'"'||k,'"'"'live'"'"','"'"'local_poll'"'"','"'"'raw'"'"',now(),5,random()*1000,'"'"'W'"'"' from generate_series(1,30) k" >/dev/null 2>&1; sleep 5; done'
fi
read -r W0 O0 <<<"$(io)"; read -r A0 F0 WW0 K0 B0 G0 <<<"$(sql -F ' ' -c "$Q")"; T0=$(date +%s)
sleep $((MIN * 60))
read -r W1 O1 <<<"$(io)"; read -r A1 F1 WW1 K1 B1 G1 <<<"$(sql -F ' ' -c "$Q")"; S=$(( $(date +%s) - T0 ))
echo "     Platte $(( (W1-W0)*3600/S/1024 )) KiB/h ($(( (O1-O0)*3600/S )) Vorgänge/h, ≈ $(( (W1-W0)*86400/S/1048576 )) MiB/Tag) in ${S} s"
echo "     WAL $(( (A1-A0)*3600/S/1024 )) KiB/h, Full-Page-Images $((F1-F0)), WAL-Schreibaufrufe $((WW1-WW0)) | Checkpoints $((K1-K0)), Seiten $((B1-B0)) ($(( (B1-B0)*8*3600/S )) KiB/h) | Hintergrund-Seiten $((G1-G0))"
K=$(( (W1-W0)*3600/S/1024 ))
if [ -n "${GRENZE_KIB_H:-}" ]; then [ "$K" -le "$GRENZE_KIB_H" ] && ok "Platte $K KiB/h ≤ Grenze $GRENZE_KIB_H" || no "Platte $K KiB/h > Grenze $GRENZE_KIB_H"; fi
ende
