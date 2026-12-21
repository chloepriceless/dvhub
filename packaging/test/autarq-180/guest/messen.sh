#!/bin/sh
# messen.sh <csv> [sekunden=2] — tastet die cgroup „stack“ ab, bis /tmp/messen.stop existiert. Je Zeile:
#   t (Unix-Sekunden), cg_cur, anon, file, shmem, kernel (MiB), ev_oom_kill, ev_high, ev_max, pss_dvhub, pss_pg_haupt, pss_pg_rest,
#   pss_sonst, pss_summe (MiB), cpu_usec, wr_sect (vdb = „SD-Karte“, geschriebene Sektoren), rd_sect, nproc
# PSS je Prozess aus smaps_rollup (geteilter Speicher anteilig = ehrliches Maß); je Tastung ein Durchlauf über alle PIDs.
OUT=$1; STEP=${2:-2}; CG=/sys/fs/cgroup/stack
rm -f /tmp/messen.stop
echo "t,cg_cur,anon,file,shmem,kernel,oom_kill,high,max,pss_dvhub,pss_pg_main,pss_pg_rest,pss_other,pss_sum,cpu_usec,wr_sect,rd_sect,nproc" > $OUT
T0=$(date +%s)
while [ ! -e /tmp/messen.stop ]; do
  ms=$(awk '/^anon /{a=$2}/^file /{f=$2}/^shmem /{s=$2}/^kernel /{k=$2}END{printf "%d,%d,%d,%d",a/1048576,f/1048576,s/1048576,k/1048576}' $CG/memory.stat)
  ev=$(awk '/^oom_kill /{o=$2}/^high /{h=$2}/^max /{m=$2}END{print o+0","h+0","m+0}' $CG/memory.events)
  cur=$(($(cat $CG/memory.current)/1048576))
  pss=$(for p in $(cat $CG/cgroup.procs); do
      [ -r /proc/$p/smaps_rollup ] || continue
      c=$(tr '\0' ' ' < /proc/$p/cmdline | cut -c1-60)
      k=$(awk '/^Pss:/{print $2}' /proc/$p/smaps_rollup 2>/dev/null)
      case "$c" in
        /usr/local/bin/dvhub\ serve*|/usr/local/bin/dvhub\ *) g=dvhub;;
        postgres\ -D*|*/postgres\ -D*) g=pgmain;;
        postgres:*) g=pgrest;;
        *) g=other;;
      esac
      echo "$g ${k:-0}"
    done | awk '{s[$1]+=$2}END{printf "%.1f,%.1f,%.1f,%.1f", s["dvhub"]/1024, s["pgmain"]/1024, s["pgrest"]/1024, s["other"]/1024}')
  sum=$(echo "$pss" | awk -F, '{printf "%.1f",$1+$2+$3+$4}')
  cpu=$(awk '/^usage_usec/{print $2}' $CG/cpu.stat)
  io=$(awk '{print $7","$3}' /sys/block/vdb/stat)
  echo "$(date +%s),$cur,$ms,$ev,$pss,$sum,$cpu,$io,$(wc -w < $CG/cgroup.procs)" >> $OUT
  sleep $STEP
done
