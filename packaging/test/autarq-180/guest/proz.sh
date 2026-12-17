#!/bin/sh
# proz.sh — PSS/anon je Prozess der cgroup (MiB), absteigend
for p in $(cat /sys/fs/cgroup/stack/cgroup.procs); do
  [ -r /proc/$p/smaps_rollup ] || continue
  awk -v p=$p -v c="$(tr '\0' ' ' < /proc/$p/cmdline | cut -c1-70)" '/^Pss:/{a=$2}/^Pss_Anon:/{b=$2}/^Pss_Shmem:/{s=$2}/^Rss:/{r=$2}END{printf "%6.1f pss %6.1f anon %6.1f shmem %6.1f rss  %s %s\n",a/1024,b/1024,s/1024,r/1024,p,c}' /proc/$p/smaps_rollup
done | sort -rn
