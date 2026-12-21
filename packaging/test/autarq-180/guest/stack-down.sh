#!/bin/sh
# stack-down.sh — Stack geordnet beenden (TERM an tini, 90 s warten, dann hart)
CG=/sys/fs/cgroup/stack
[ -d $CG ] || exit 0
for p in $(cat $CG/cgroup.procs 2>/dev/null); do case "$(tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null)" in /sbin/tini*) kill -TERM $p;; esac; done
i=0; while [ -n "$(cat $CG/cgroup.procs 2>/dev/null)" ] && [ $i -lt 90 ]; do sleep 1; i=$((i+1)); done
for p in $(cat $CG/cgroup.procs 2>/dev/null); do kill -9 $p 2>/dev/null; done
echo gestoppt
