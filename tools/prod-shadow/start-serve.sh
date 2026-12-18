#!/bin/sh
# Prod-Schatten, voller Dienst (`dvhub serve`), nur lesend. Reihenfolge: Proxy -> nft (Proxy) -> Internet-Namen -> nft (Dienst)
# -> Dienst. Alle Units enden spätestens nach RuntimeMaxSec von selbst. Nichts hiervon fasst Node, evcc oder die Prod-Datenbank an.
#   GX=<IPv4 der GX> [SECS=90000] /root/dvhub-rs-shadow/bin/start-serve.sh
# Voraussetzung: $D/stage/config.json (von shadow-config.sh) und $D/bin/dvhub.
set -eu
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
GX=${GX:?GX=<IPv4 der GX> setzen, z. B. GX=192.168.1.19}
case $GX in *[!0-9.]*) echo "GX ist keine IPv4-Adresse: $GX"; exit 1 ;; esac
echo "$GX" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$' || { echo "GX ist keine IPv4-Adresse: $GX"; exit 1; }
SECS=${SECS:-90000}
MAX=$((SECS + ${GRACE:-600}))   # RuntimeMaxSec: Rückfall, wenn SECS vorbei ist (alles endet von selbst)
HTTP_PORT=${SHADOW_HTTP_PORT:-18180}
SUPPORT_PORT=${SHADOW_SUPPORT_PORT:-18181}
PROXY_PORT=15502
EGRESS_NAMES=${EGRESS_NAMES:-dvhub.online}
T_PROXY=dvhub_rs_shadow
T_SVC=dvhub_rs_shadow_svc
[ -r "$D/stage/config.json" ] || { echo "$D/stage/config.json fehlt (shadow-config.sh)"; exit 1; }
[ -x "$D/bin/dvhub" ] || { echo "$D/bin/dvhub fehlt"; exit 1; }
# Der Dienst darf nur starten, wenn die Config wirklich lokal und lesend ist.
# Nur für die Testbank: SHADOW_ALLOW_UNCHECKED_CONFIG=1 lässt eine absichtlich feindliche Config zu, um zu beweisen, dass
# Sandbox und Netzfilter auch dann halten (tools/prod-shadow/test). Auf der A7S nie setzen.
[ "${SHADOW_ALLOW_UNCHECKED_CONFIG:-}" = 1 ] || jq -e --argjson pp "$PROXY_PORT" --slurpfile prof "$D/stage/hersteller/victron.json" '($prof[0].victron.port == $pp) and (.victron.host == "127.0.0.1") and (.victron.port == '$PROXY_PORT') and ([.. | objects | select(has("host")) | select(.host != "127.0.0.1" and .host != "")] | length == 0) and ((.meter.host // "127.0.0.1") == "127.0.0.1") and ((.meter.port // '$PROXY_PORT') == '$PROXY_PORT') and (.telemetry.enabled == false) and (.mobileLink.enabled == false)
       and (.datenspende.enabled == false) and (.vpn.enabled == false) and (.evcc.url == "") and (.installerPortal.enabled == false)' \
  "$D/stage/config.json" >/dev/null || { echo "stage/config.json ist keine Schatten-Config (shadow-config.sh)"; exit 1; }
mkdir -p "$D/out"
rm -f "$D/go"
SDV=$(systemctl --version | awk 'NR==1{print $2}')
# Gemeinsame Härtung beider Units.
COMMON="-p ProtectSystem=strict -p ProtectHome=read-only -p PrivateTmp=yes -p PrivateDevices=yes -p NoNewPrivileges=yes -p ProtectKernelTunables=yes -p ProtectKernelModules=yes -p ProtectControlGroups=yes -p RestrictNamespaces=yes -p LockPersonality=yes -p RuntimeMaxSec=$MAX -p Nice=10 -p IOSchedulingClass=idle -p TasksMax=64 -p LimitNOFILE=1024"
cleanup_partial() { "$D/bin/stop.sh" >/dev/null 2>&1 || true; }
trap 'rc=$?; [ $rc -eq 0 ] || { echo "Start gescheitert (rc=$rc) – räume auf"; cleanup_partial; }' EXIT
cgpath() { # absoluter cgroup-Pfad (ab /sys/fs/cgroup) und Tiefe der Haupt-PID einer Unit
  pid=$(systemctl show -p MainPID --value "$1"); [ "${pid:-0}" -gt 0 ] || return 1
  p=$(sed -n 's/^0:://p' /proc/$pid/cgroup); echo "${p#/}"
}
# 1) Nur-Lese-Proxy: einziger Weg zur GX.
systemd-run --unit=dvhub-rs-shadow-proxy $COMMON -p CPUQuota=10% -p MemoryMax=48M \
  -p IPAddressDeny=any -p IPAddressAllow=127.0.0.0/8 -p IPAddressAllow=$GX/32 -p CapabilityBoundingSet= -p RestrictAddressFamilies=AF_INET \
  -p ReadWritePaths=$D/out -p StandardOutput=append:$D/out/proxy.log -p StandardError=append:$D/out/proxy.log \
  /usr/bin/python3 -I $D/bin/modbus-ro-proxy.py 127.0.0.1:$PROXY_PORT $GX:${GX_PORT:-502} $D/out/proxy-stats.json
i=0; until ss -ltn | grep -q "127.0.0.1:$PROXY_PORT "; do i=$((i+1)); [ $i -gt 60 ] && { echo 'Proxy lauscht nicht'; exit 1; }; sleep 0.5; done
CG=$(cgpath dvhub-rs-shadow-proxy.service); LV=$(echo "$CG" | awk -F/ '{print NF}')
"$D/bin/nft-rules.sh" $T_PROXY "$CG" $GX ${GX_PORT:-502} "$LV" | nft -f -
nft list table inet $T_PROXY >/dev/null
# 2) Internet-Namen auflösen (außerhalb der Sandbox) -> /etc/hosts des Dienstes + Menge internet_ok.
: > "$D/hosts"; : > "$D/resolv.conf"
IPS=$("$D/bin/egress.sh" dump "$D/hosts" $EGRESS_NAMES)
IPAL=""; for ip in $IPS; do IPAL="$IPAL -p IPAddressAllow=$ip/32"; done
# 3) Dienst: Lese-Schalter in der Umgebung, Sandbox, IP-Filter (cgroup-BPF), eigene Datei-/Namensansicht.
SOCKB=""; [ "${SDV:-0}" -ge 249 ] && SOCKB="-p SocketBindDeny=any -p SocketBindAllow=tcp:$HTTP_PORT -p SocketBindAllow=tcp:$SUPPORT_PORT -p SocketBindAllow=tcp:15020"
systemd-run --unit=dvhub-rs-shadow $COMMON -p CPUQuota=${CPUQUOTA:-30%} -p MemoryMax=${MEMMAX:-160M} -p MemoryHigh=${MEMHIGH:-128M} \
  -p IPAddressDeny=any -p IPAddressAllow=localhost $IPAL -p CapabilityBoundingSet= -p RestrictAddressFamilies=AF_INET \
  $SOCKB -p TemporaryFileSystem=/mnt:size=${TMPFS_SIZE:-48M},mode=0700 -p ReadWritePaths=$D/out \
  -p BindReadOnlyPaths=$D/hosts:/etc/hosts -p BindReadOnlyPaths=$D/resolv.conf:/etc/resolv.conf \
  -E SHADOW_DIR=$D -E SHADOW_HTTP_PORT=$HTTP_PORT -E DVHUB_READ_ONLY=1 -E DVHUB_SHADOW=1 -E LOG_LEVEL=warn \
  -E DVHUB_SUPPORT_WEB_PORT=$SUPPORT_PORT -E DVHUB_LISTEN_HOST=127.0.0.1 -E TZ=${TZ:-Europe/Berlin} \
  -E DVHUB_SHADOW_EVENTS=$D/out/rust-events.ndjson -E DVHUB_SHADOW_EVENTS_MAX_BYTES=4194304 -E ROTLOG_MAX_BYTES=4194304 \
  /bin/sh $D/bin/serve-run.sh
# Der Dienst wartet auf die Datei `go` (serve-run.sh): erst die nft-Regeln für seinen cgroup, dann die Freigabe.
i=0; until CG=$(cgpath dvhub-rs-shadow.service) && [ -n "$CG" ]; do i=$((i+1)); [ $i -gt 60 ] && { echo 'Dienst nicht gestartet'; exit 1; }; sleep 0.5; done
LV=$(echo "$CG" | awk -F/ '{print NF}')
"$D/bin/nft-serve-rules.sh" $T_SVC "$CG" "$LV" $PROXY_PORT "$HTTP_PORT, $SUPPORT_PORT" $IPS | nft -f -
nft list table inet $T_SVC >/dev/null
# Testbank-Haken: wird mit cgroup-Pfad und -Tiefe aufgerufen, bevor der Dienst freigegeben wird (z. B. zusätzliche Zähler).
[ -z "${SHADOW_PRE_GO_HOOK:-}" ] || "$SHADOW_PRE_GO_HOOK" "$CG" "$LV"
touch "$D/go"
i=0; until ss -ltn | grep -q "127.0.0.1:$HTTP_PORT "; do i=$((i+1)); [ $i -gt 120 ] && { echo 'Dienst lauscht nicht'; exit 1; }; sleep 0.5; done
systemctl is-active dvhub-rs-shadow-proxy dvhub-rs-shadow
MAX=$MAX SHADOW_DIR=$D SHADOW_HTTP_PORT=$HTTP_PORT "$D/bin/start-rustlog.sh"
trap - EXIT
echo "Schatten läuft: Web http://127.0.0.1:$HTTP_PORT, endet spätestens nach ${MAX}s"
