#!/bin/sh
# stack-up.sh <MB> [CPU-Gewicht-Stack]: den AUSGELIEFERTEN Stack (Image-Wurzel /img, Start: tini + dvhub-energylink)
# in einer cgroup mit memory.max=<MB>, swap 0 starten. /data des Containers = /sd/data (zweite Platte = „SD-Karte“).
MB=${1:-180}; CG=/sys/fs/cgroup/stack
mountpoint -q /sys/fs/cgroup || mount -t cgroup2 none /sys/fs/cgroup
echo "+memory +io +cpu" > /sys/fs/cgroup/cgroup.subtree_control 2>/dev/null
mountpoint -q /sd || { mount -o noatime /dev/vdb /sd || exit 1; }
mkdir -p /sd/data
mountpoint -q /img/proc || mount -t proc proc /img/proc
mountpoint -q /img/sys || mount -t sysfs sys /img/sys
mountpoint -q /img/dev || mount --bind /dev /img/dev
mountpoint -q /img/data || mount --bind /sd/data /img/data
# /run und /tmp liegen im Container auf der Schicht der Karte (nicht im RAM): ebenfalls auf die „SD-Karte“ legen
umount /img/run /img/tmp 2>/dev/null
mkdir -p /sd/run /sd/tmp; chmod 1777 /sd/tmp
find /sd/run /sd/tmp -mindepth 1 -delete 2>/dev/null
mountpoint -q /img/run || mount --bind /sd/run /img/run
mountpoint -q /img/tmp || mount --bind /sd/tmp /img/tmp
# erst geordnet beenden (tini bekommt TERM, DVhub gibt frei, dann die Datenbank), nach 90 s hart
if [ -d $CG ]; then
  for p in $(cat $CG/cgroup.procs 2>/dev/null); do case "$(tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null)" in /sbin/tini*) kill -TERM $p;; esac; done
  i=0; while [ -n "$(cat $CG/cgroup.procs 2>/dev/null)" ] && [ $i -lt 90 ]; do sleep 1; i=$((i+1)); done
  for p in $(cat $CG/cgroup.procs 2>/dev/null); do kill -9 $p 2>/dev/null; done; sleep 1; rmdir $CG 2>/dev/null
fi
mkdir -p $CG
echo $((MB*1048576)) > $CG/memory.max; echo 0 > $CG/memory.swap.max
[ -n "$2" ] && echo "$2" > $CG/cpu.weight
echo "stack memory.max=$(cat $CG/memory.max) swap.max=$(cat $CG/memory.swap.max)"
ENVS="TINI_SUBREAPER=1 TZ=Europe/Berlin DVHUB_VERSION=1.1.0-dev DVHUB_HTTP_PORT=8080 DV_SERVICE_USE_SUDO=0 DVHUB_RUNTIME=container DVHUB_PG_BIN_DIR=/usr/local/bin DV_APP_CONFIG=/data/config/config.json DV_DATA_DIR=/data/app DVHUB_PUBLIC_DIR=/opt/dvhub/dvhub/public DVHUB_PROFILES_DIR=/opt/dvhub/dvhub/hersteller PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin $STACK_ENV"
sh -c "echo \$\$ > $CG/cgroup.procs; cd /img/opt/dvhub/dvhub; exec setsid env -i $ENVS chroot /img /sbin/tini -- /usr/local/bin/dvhub-energylink" > /root/stack.log 2>&1 < /dev/null &
echo "gestartet"
