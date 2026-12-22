#!/bin/sh
# fuellen.sh [solo] — realistische Datenmenge eines Autarq nach den Datenstufen (Migration 027/028):
#   timeseries_samples      14 Tage fremde Quellen (38 Reihen à 15 min), 6-h-Chunks (56)
#   timeseries_samples_1m   14 Tage Minutenwerte der eigenen Live-Reihen (40 Reihen), 24-h-Chunks
#   timeseries_samples_15m  2 Jahre 15-min-Werte (30 Reihen), 7-Tage-Chunks (~104)
# Ältere Chunks werden danach wie im Betrieb komprimiert (Kompression nach 6 h). Ohne Rollup: direkt in die Stufentabellen.
# Mit „solo“ läuft PostgreSQL allein (ohne DVhub, ohne Hintergrund-Jobs), sonst gegen den laufenden Stack.
S="chroot /img su-exec postgres env PAGER=cat PSQL_PAGER=cat psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -v ON_ERROR_STOP=1"
T=$(date +%s)
# Erst warten, bis DVhub die Stufen-Tabellen als komprimierbare Hypertables eingerichtet hat (ensureTierStorage, erster
# Verdichtungslauf; bei Sperre wiederholt es nach einigen Minuten). Sonst scheitert compress_chunk unten (Sperr-Wettlauf
# mit den Einfügungen: lock_timeout 10 s) und die Füllung gilt zu Unrecht als unvollständig.
w=0; while [ $w -lt 900 ]; do
  [ "$($S -c "select count(*) from timescaledb_information.hypertables where hypertable_name in ('timeseries_samples_1m','timeseries_samples_15m') and compression_enabled")" = 2 ] && break
  sleep 10; w=$((w+10)); done
echo "Stufen-Kompression bereit nach ${w}s"
$S -c "truncate timeseries_samples, timeseries_samples_1m, timeseries_samples_15m" || exit 1
d=14; while [ $d -gt 0 ]; do e=$((d-2)); [ $e -lt 0 ] && e=0
  $S -c "insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit) select 'ext_'||k,'import','test','raw',t,900,(random()*9000)::int,'W' from generate_series(1,38) k, generate_series(now()-interval '$d days', now()-interval '$e days'-interval '15 minutes', interval '15 minutes') t" || echo "ROT raw $d"
  $S -c "insert into timeseries_samples_1m(series_key,scope,source,bucket_ts,n,n_num,value_sum,covered_s,res_min,value_avg,value_min,value_max,value_first,value_last,unit) select 'live_'||k,'live','local_poll',t,12,12,v*12,60,1,v,v-5,v+5,v,v,'W' from (select k,t,(random()*9000)::int v from generate_series(1,40) k, generate_series(now()-interval '$d days', now()-interval '$e days'-interval '1 minute', interval '1 minute') t) q" || echo "ROT 1m $d"
  d=$e; done
y=730; while [ $y -gt 0 ]; do z=$((y-30)); [ $z -lt 0 ] && z=0
  $S -c "insert into timeseries_samples_15m(series_key,scope,source,bucket_ts,n,n_num,value_sum,covered_s,res_min,value_avg,value_min,value_max,value_first,value_last,unit) select 'live_'||k,'live','local_poll',t,15,15,v*15,900,15,v,v-5,v+5,v,v,'W' from (select k,t,(random()*9000)::int v from generate_series(1,30) k, generate_series(now()-interval '$y days', now()-interval '$z days'-interval '15 minutes', interval '15 minutes') t) q" || echo "ROT 15m $y"
  y=$z; done
# Kompression wie im Betrieb: alles, was älter als 6 h ist (eine Tabelle nach der anderen)
for t in timeseries_samples timeseries_samples_1m timeseries_samples_15m; do
  $S -c "select count(compress_chunk(c, if_not_compressed => true)) from show_chunks('$t', older_than => interval '6 hours') c" || echo "ROT compress $t"
done
$S -c "analyze timeseries_samples, timeseries_samples_1m, timeseries_samples_15m"
echo "gefuellt in $(( $(date +%s)-T )) s: DB $($S -c "select pg_size_pretty(pg_database_size('dvhub'))"), Chunks $($S -c "select count(*)||' (komprimiert '||count(*) filter (where is_compressed)||')' from timescaledb_information.chunks")"
