#!/bin/sh
# fuellen.sh — gefüllte Datenbank wie ein Jahr Betrieb: ~3 Mio. Zeilen in timeseries_samples (38 Reihen à 15 min über
# 365 Tage, dazu 40 Minutenreihen der letzten 30 Tage). Im Fenster von 5–10 Tagen, damit max_locks nicht reißt.
S="chroot /img su-exec postgres env PAGER=cat PSQL_PAGER=cat psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -v ON_ERROR_STOP=1"
I="insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit)"
T=$(date +%s)
x=365; while [ $x -gt 31 ]; do y=$((x-10)); [ $y -lt 31 ] && y=31
  echo "select 1;" | $S >/dev/null
  $S -c "$I select 'lang_'||k,'import','test','raw',t,900,(random()*9000)::int,'W' from generate_series(1,38) k, generate_series(now()-interval '$x days', now()-interval '$y days'-interval '15 minutes', interval '15 minutes') t on conflict do nothing" || echo "ROT alt $x"
  x=$y; done
x=30; while [ $x -gt 0 ]; do y=$((x-5))
  $S -c "$I select 'lang_'||k,'import','test','raw',t,900,(random()*9000)::int,'W' from generate_series(1,38) k, generate_series(now()-interval '$x days', now()-interval '$y days'-interval '15 minutes', interval '15 minutes') t on conflict do nothing" || echo "ROT neu $x"
  $S -c "$I select 'last_'||k,'live','local_poll','raw',t,60,(random()*9000)::int,'W' from generate_series(1,40) k, generate_series(now()-interval '$x days', now()-interval '$y days'-interval '1 minute', interval '1 minute') t on conflict do nothing" || echo "ROT roh $x"
  x=$y; done
echo "gefuellt in $(( $(date +%s)-T )) s: $($S -c 'select count(*) from timeseries_samples') Zeilen, DB $($S -c "select pg_size_pretty(pg_database_size('dvhub'))")"
