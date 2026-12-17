#!/bin/sh
# Prod-Schatten dvhub-rs (nur lesend) starten. Reihenfolge: Proxy -> nft-Netzfilter -> Rust-Kern.
# Alle drei Units enden spätestens nach RuntimeMaxSec von selbst.
set -eu
D=/root/dvhub-rs-shadow
CFG=/var/lib/docker/volumes/dvhub_dvhub-config/_data
# Adresse der GX (IPv4) kommt aus der Umgebung – interne Topologie gehört nicht ins Repo (check-secrets.sh).
GX=${GX:?GX=<IPv4 der GX> setzen, z. B. GX=192.168.1.19}
case $GX in *[!0-9.]*) echo "GX ist keine IPv4-Adresse: $GX"; exit 1 ;; esac   # auch kein Zeilenumbruch
echo "$GX" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$' || { echo "GX ist keine IPv4-Adresse: $GX"; exit 1; }
SECS=${SECS:-90000}             # Rust-Laufzeit (25 h = 1 h Probe + 24 h)
MAX=$((SECS + 600))
mkdir -p $D/out
COMMON="-p ProtectSystem=strict -p ReadWritePaths=$D/out -p ProtectHome=read-only -p PrivateTmp=yes -p NoNewPrivileges=yes -p RuntimeMaxSec=$MAX -p Nice=10 -p IOSchedulingClass=idle"
# 1) Nur-Lese-Proxy: einziger Weg zur GX, nur FC 3/4 mit Länge 6, darf nur die GX und localhost erreichen.
systemd-run --unit=dvhub-rs-shadow-proxy $COMMON -p CPUQuota=10% -p MemoryMax=48M \
  -p IPAddressDeny=any -p IPAddressAllow=127.0.0.0/8 -p IPAddressAllow=$GX/32 -p CapabilityBoundingSet= \
  -p StandardOutput=append:$D/out/proxy.log -p StandardError=append:$D/out/proxy.log \
  /usr/bin/python3 -I $D/bin/modbus-ro-proxy.py 127.0.0.1:15502 $GX:502 $D/out/proxy-stats.json
# Warten, bis der Proxy lauscht (Python startet unter CPUQuota langsam).
i=0; until ss -ltn | grep -q '127.0.0.1:15502 '; do i=$((i+1)); [ $i -gt 60 ] && { echo 'Proxy lauscht nicht'; exit 1; }; sleep 0.5; done
# 2) Netzebene (unabhängig vom Proxy-Code): aus dem Proxy-cgroup zur GX:502 nur Segmente mit genau
#    einer 12-Byte-Lese-Anfrage FC 3/4 oder ohne Nutzlast (siehe nft-rules.sh).
$D/bin/nft-rules.sh dvhub_rs_shadow system.slice/dvhub-rs-shadow-proxy.service $GX 502 | nft -f -
nft list table inet dvhub_rs_shadow >/dev/null
# 3) Rust-Kern: nur localhost (Proxy; systemd-IP-Filter per cgroup-BPF), Config nur lesend, schreiben nur nach out/.
systemd-run --unit=dvhub-rs-shadow $COMMON -p CPUQuota=20% -p MemoryMax=64M \
  -p IPAddressDeny=any -p IPAddressAllow=localhost -p ReadOnlyPaths=$CFG \
  -p CapabilityBoundingSet=CAP_DAC_READ_SEARCH \
  -E DVHUB_READ_ONLY=1 \
  -p StandardOutput=append:$D/out/rust-stats.ndjson -p StandardError=append:$D/out/rust.log \
  $D/bin/dvhub poll-bench --config $CFG/config.json --target 127.0.0.1:15502 \
    --seconds $SECS --stats-every-s 60 --full-out $D/out/rust-full.ndjson
systemctl is-active dvhub-rs-shadow-proxy dvhub-rs-shadow
