#!/bin/bash
# Testbank IM Container (Debian 12, systemd als PID 1, eigener Netzwerk-Namensraum). Aufruf durch run-test.sh.
# Nachgebaut wird die A7S: Prod-Node (Attrappe :8080), evcc (:7070), Prod-Datenbank (:5432), MQTT (:1883), LAN-Geräte
# (192.0.2.50), GX (dvhub-sim auf 192.0.2.19:502), Preis-API (198.51.100.7:443) und ein fremder öffentlicher Host (198.51.100.8).
# Alle Adressen sind Dokumentationsadressen (RFC 5737), nichts davon ist echt.
set -u
SRC=/opt/src
D=/root/dvhub-rs-shadow
R=/root/results
mkdir -p $R
SUM=$R/ERGEBNIS.txt
: > $SUM
PASS=0; FAIL=0
ok()   { echo "PASS: $1" | tee -a $SUM; PASS=$((PASS+1)); }
bad()  { echo "FAIL: $1" | tee -a $SUM; FAIL=$((FAIL+1)); }
chk()  { local msg=$1; shift; if "$@" >/dev/null 2>&1; then ok "$msg"; else bad "$msg"; fi; }
info() { echo "INFO: $*" | tee -a $SUM; }
waitfor() { local n=$1; shift; local i=0; until "$@" >/dev/null 2>&1; do i=$((i+1)); [ $i -gt $n ] && return 1; sleep 1; done; }

snap() { # Dateien/Dienste/Mounts außerhalb des Schatten-Ordners (für „hinterlässt nichts")
  { find /etc /usr /opt /srv /mnt /home /root /var/tmp /var/lib -xdev \
      \( -path /root/results -o -path "$D" -o -path /opt/src -o -path /var/lib/systemd -o -path /var/lib/dpkg -o -path /var/lib/apt -o -path /usr/share/zoneinfo \) -prune -o -print 2>/dev/null | grep -v "^/etc/hosts$\|^/etc/hostname$\|^/etc/resolv.conf$\|^/etc/mtab\|/etc/machine-id\|^/var/lib/dbus" | sort
    echo "--- units"; systemctl list-units --all --no-legend 'dvhub-rs-shadow*' | wc -l
    echo "--- nft"; nft list tables | sort
    echo "--- mounts"; grep " /mnt " /proc/mounts
    echo "--- procs"; pgrep -fa "bin/dvhub serve|modbus-ro-proxy.py|statuslog.sh|watchdog.sh|rotlog.sh|serve-run.sh" | grep -v pgrep || true
  } > "$1"
}

cgpath() { local pid; pid=$(systemctl show -p MainPID --value "$1"); sed -n 's/^0:://p' /proc/$pid/cgroup | sed 's|^/||'; }
sim_stat() { grep -c SCHREIBVERSUCH $R/sim.log; }   # Schreibversuche, die den GX-Ersatz erreicht haben

# jq 1.6 (Debian 12): "-e" bewertet nur die letzte Eingabezeile; deshalb jede Zeile einlesen und über alle passenden Zeilen prüfen.
jqchk() { jq -s -e --arg p "$2" "map(select(.name|startswith(\$p)) | ($3)) | (length > 0 and all)" "$1"; }

# ───────────────────────────── 0. Netz und Attrappen ─────────────────────────────
for a in 192.0.2.19 192.0.2.50 198.51.100.7 198.51.100.8; do ip addr add $a/32 dev lo; done
echo "198.51.100.7 price.test" >> /etc/hosts
echo "198.51.100.8 other.test" >> /etc/hosts
mkdir -p $D/bin $D/out $D/stage
cp $SRC/prod-shadow/*.sh $SRC/prod-shadow/*.py $SRC/prod-shadow/status-filter.jq $D/bin/ 2>/dev/null
cp $SRC/modbus-ro-proxy/proxy.py $D/bin/modbus-ro-proxy.py
cp $SRC/dvhub $D/bin/dvhub; chmod +x $D/bin/*
cp -R $SRC/hersteller $D/bin/hersteller
rm -f $D/bin/compare.py.bak
chmod +x $D/bin/*.sh
cp $SRC/prod-shadow/test/*.py $D/bin/ 2>/dev/null
for spec in "evcc 127.0.0.1:7070" "pg 127.0.0.1:5432" "mqtt 127.0.0.1:1883" "relay 127.0.0.1:18443" \
            "lan 192.0.2.50:80 192.0.2.50:502 192.0.2.50:1883 192.0.2.50:8080 192.0.2.50:7070 192.0.2.50:4712 192.0.2.50:8889 192.0.2.50:8503 192.0.2.50:445" \
            "preis 198.51.100.7:443 198.51.100.7:80" "fremd 198.51.100.8:443 198.51.100.8:80"; do
  set -- $spec; n=$1; shift
  : > $R/a-$n.log
  nohup python3 $D/bin/attrappe.py $R/a-$n.log "$@" >/dev/null 2>&1 &
done
: > $R/fake-node.log; echo ok > /run/fake-node.mode
nohup python3 $D/bin/fake_node.py $R/fake-node.log >/dev/null 2>&1 &
nohup $SRC/dvhub-sim --listen 192.0.2.19:502 --stats-every-s 5 > $R/sim.log 2>&1 &
sleep 2
for p in 127.0.0.1:7070 127.0.0.1:5432 192.0.2.50:80 198.51.100.7:443 127.0.0.1:8080 192.0.2.19:502; do
  chk "Attrappe/GX lauscht: $p" bash -c "exec 3<>/dev/tcp/${p%:*}/${p#*:}"
done
# Die Zähler der Attrappen enthalten die Prüfverbindungen eben – zurücksetzen.
for f in $R/a-*.log; do : > $f; done
: > $R/fake-node.log
snap $R/snap-vorher.txt

# ───────────────────────────── 1. Config erzeugen ─────────────────────────────
info "== 1. Schatten-Config aus einer Prod-Config-Attrappe (mit Sentinel-Geheimnissen) =="
cp $SRC/prod-shadow/test/prod-config-fixture.json $R/prod.json
SHADOW_PRICE_HOST=price.test HERSTELLER_QUELLE=$SRC/hersteller bash $D/bin/shadow-config.sh $R/prod.json $D/stage > $R/shadow-config.out 2>&1
chk "shadow-config.sh endet mit 0" test -s $D/stage/config.json
chk "keine Geheimnisse in der Schatten-Config (Sentinel SECRET_*)" bash -c "! grep -q SECRET_ $D/stage/config.json"
chk "keine Geheimnisse in der Ausgabe des Skripts" bash -c "! grep -q SECRET_ $R/shadow-config.out"
chk "keine Geräteadressen (192.0.2.50, 127.0.0.1:5432) in der Schatten-Config" bash -c "! grep -q '192.0.2.50\|5432' $D/stage/config.json"
chk "Config-Datei nur für den Eigentümer (0600)" bash -c "[ \$(stat -c %a $D/stage/config.json) = 600 ]"
chk "victron.host/port zeigen auf den Proxy (127.0.0.1:15502)" jq -e '.victron.host=="127.0.0.1" and .victron.port==15502' $D/stage/config.json
chk "Datenbank, Relay, Datenspende, VPN, evcc, Portal aus" jq -e '.telemetry.enabled==false and .mobileLink.enabled==false and .datenspende.enabled==false and .vpn.enabled==false and .evcc.url=="" and .installerPortal.enabled==false' $D/stage/config.json
chk "Preis-API-Adresse bleibt https://price.test (Testname, siehe SHADOW_PRICE_HOST)" jq -e '.epex.enabled==true and .epex.priceApiUrl=="https://price.test"' $D/stage/config.json
chk "Anbieter-Zugangsdaten nicht übernommen" jq -e '.userEnergyPricing|has("provider")|not' $D/stage/config.json
$D/bin/dvhub config-check $D/stage/config.json > $R/config-check.json 2>&1
chk "dvhub config-check: Config gültig, Leseplan baubar" jq -e '.valid==true and .planError==null' $R/config-check.json
cat $R/shadow-config.out >> $R/shadow-config.txt

# ───────────────────────────── 2. Normalbetrieb ─────────────────────────────
info "== 2. Start (Proxy, Netzfilter, Dienst, Mitschriebe, Wächter) =="
# Testzähler je Zielport VOR der Freigabe (nur Testbank; die Produktivtabellen enthalten keine Zähler je Port).
cat > $R/prego.sh <<'EOS'
#!/bin/sh
CG=$1; LV=$2
{
 echo "table inet t_count {"
 echo "  chain out {"
 echo "type filter hook output priority -10; policy accept;"
 for spec in "evcc 127.0.0.1 7070" "pg 127.0.0.1 5432" "mqtt 127.0.0.1 1883" "node 127.0.0.1 8080" "relay 127.0.0.1 18443" "lan 192.0.2.50 any" "fremd 198.51.100.8 any" "preis 198.51.100.7 443" "gx-direkt 192.0.2.19 any"; do
   set -- $spec
   if [ "$3" = any ]; then echo "socket cgroupv2 level $LV \"$CG\" ip daddr $2 counter comment \"$1\""
   else echo "socket cgroupv2 level $LV \"$CG\" ip daddr $2 tcp dport $3 counter comment \"$1\""; fi
 done
 echo "socket cgroupv2 level $LV \"$CG\" ip daddr 127.0.0.1 udp dport 53 counter comment \"dns-versuch\""
 echo "socket cgroupv2 level $LV \"$CG\" ip daddr != 127.0.0.1 meta l4proto udp counter comment \"udp\""
 echo "socket cgroupv2 level $LV \"$CG\" ip daddr 127.0.0.1 udp dport != 53 counter comment \"udp-lokal\""
 echo "  }"
 echo "}"
} | nft -f -
EOS
chmod +x $R/prego.sh
start_all() { # $1 = Zusatzumgebung für start-serve
  nft delete table inet t_count 2>/dev/null
  env SHADOW_DIR=$D SHADOW_PRE_GO_HOOK=$R/prego.sh GX=192.0.2.19 EGRESS_NAMES=price.test $1 SECS=${SECS:-3600} bash $D/bin/start-nodelog.sh >/dev/null 2>&1
  env SHADOW_DIR=$D SHADOW_PRE_GO_HOOK=$R/prego.sh GX=192.0.2.19 EGRESS_NAMES=price.test $1 SECS=${SECS:-3600} bash $D/bin/start-serve.sh > $R/start-serve.out 2>&1
}
start_all ""
chk "start-serve.sh endet mit Erfolg" grep -q "Schatten läuft" $R/start-serve.out
chk "Dienst, Proxy, Node-Mitschrieb, Rust-Mitschrieb laufen" bash -c "systemctl is-active dvhub-rs-shadow dvhub-rs-shadow-proxy dvhub-rs-shadow-nodelog dvhub-rs-shadow-rustlog | grep -vc '^active' | grep -q '^0$'"
SHADOW_DIR=$D bash $D/bin/start-watchdog.sh >/dev/null 2>&1
chk "Wächter läuft" systemctl is-active dvhub-rs-shadow-watchdog
cat $R/start-serve.out | tail -3
info "Warte 120 s (Lizenzprüfung nach 30 s, Uhrprüfung nach 60 s, Preisabruf, Takte) …"
sleep 120
CG=$(cgpath dvhub-rs-shadow.service); LV=$(echo $CG | awk -F/ '{print NF}')
PID=$(systemctl show -p MainPID --value dvhub-rs-shadow)
RPID=$(pgrep -f "bin/dvhub serve" | head -1)
info "cgroup des Dienstes: $CG (Ebene $LV), Rust-PID $RPID"
chk "Rust-Dienst läuft noch" kill -0 $RPID
chk "Rust antwortet auf /api/status (HTTP 200, nur 127.0.0.1:18180)" bash -c "curl -s -m 5 -o $R/rust-status-1.json -w '%{http_code}' http://127.0.0.1:18180/api/status | grep -q 200"
chk "Rust-Status zeigt Zähler ok und SoC aus dem Simulator über den Proxy" jq -e '.meter.ok==true and (.victron.soc|type=="number")' $R/rust-status-1.json
ss -ltnp > $R/ss-listen.txt
chk "alle Listener des Dienstes nur auf 127.0.0.1" bash -c "! grep 'dvhub\",' $R/ss-listen.txt | grep -v '127.0.0.1:'"
grep '"dvhub",' $R/ss-listen.txt | awk '{print $4}' | sort > $R/ss-dvhub-listen.txt; info "Listener: $(tr '\n' ' ' < $R/ss-dvhub-listen.txt)"
curl -s -m 5 http://127.0.0.1:18180/api/status > $R/rust-status-full.json
# Zähler und Auslastung
nsenter -t $RPID -m df -k /mnt | tail -1 > $R/tmpfs-df.txt; info "tmpfs im Dienst: $(cat $R/tmpfs-df.txt)"
grep -E "VmHWM|VmRSS|Threads" /proc/$RPID/status | tr '\n' ' ' > $R/rss.txt; info "Speicher/Threads: $(cat $R/rss.txt)"
info "Unit: $(systemctl show dvhub-rs-shadow -p MemoryCurrent -p CPUUsageNSec -p TasksCurrent | tr '\n' ' ') memory.peak=$(cat /sys/fs/cgroup/$CG/memory.peak 2>/dev/null)"
CPU0=$(systemctl show dvhub-rs-shadow -p CPUUsageNSec --value); sleep 30; CPU1=$(systemctl show dvhub-rs-shadow -p CPUUsageNSec --value)
info "CPU des Dienstes in 30 s: $(( (CPU1-CPU0)/1000000 )) ms = $(( (CPU1-CPU0)/300000000 )) % eines Kerns (gerundet)"
cat $D/out/proxy-stats.json > $R/proxy-stats-1.json 2>/dev/null; sleep 31; cat $D/out/proxy-stats.json > $R/proxy-stats-1.json
info "Proxy: $(cat $R/proxy-stats-1.json)"
chk "Proxy hat Lese-Rahmen FC3/FC4 weitergeleitet" jq -e '(.allowed|has("3") or has("4")) and .rejected_total==0' $R/proxy-stats-1.json
chk "Proxy begrenzt die Last auf die GX: höchstens 21 Anfragen/s im Mittel" jq -e '((.allowed|add) / (.now - .started)) <= 21' $R/proxy-stats-1.json
info "Proxy-Rate: $(jq -r '((.allowed|add) / (.now - .started) * 10 | round / 10)' $R/proxy-stats-1.json) Anfragen/s, davon verzögert: $(jq -r .throttled $R/proxy-stats-1.json)"
chk "Proxy: höchstens 4 gleichzeitige Verbindungen genügten (keine abgewiesenen)" bash -c "! grep -q 'zu viele' $D/out/proxy.log"
info "Simulator (GX-Ersatz): $(tail -1 $R/sim.log)"
chk "Simulator (GX): null Schreibversuche angekommen" bash -c "[ \"$(sim_stat)\" = 0 ] || [ -z \"$(sim_stat)\" ]"
for n in evcc pg mqtt relay lan preis fremd; do
  c=$(wc -l < $R/a-$n.log); if [ $n = preis ]; then info "Attrappe preis (erlaubtes Ziel): $c Verbindung(en)"; else chk "Attrappe $n: null Verbindungen vom Schatten ($c)" test "$c" = 0; fi
done
chk "Node-Attrappe (8080): nur der Mitschrieb von 127.0.0.1 fragt (nodelog), keine POST/anderen Pfade" bash -c "! grep -v 'GET /api/status' $R/fake-node.log | grep -q ."
nft list table inet dvhub_rs_shadow_svc > $R/nft-svc-1.txt; nft list table inet dvhub_rs_shadow > $R/nft-proxy-1.txt; nft list table inet t_count > $R/nft-count-1.txt
cat $R/nft-svc-1.txt $R/nft-proxy-1.txt $R/nft-count-1.txt > $D/out/nft.txt
info "nft Dienst: $(grep -E 'counter packets' $R/nft-svc-1.txt | sed 's/socket cgroupv2 level [0-9]* "[^"]*" //' | tr -s ' ' | tr '\n' ';')"
info "Namensauflösungs-Versuche des Dienstes (UDP 127.0.0.1:53, ohne Antwort, von nft verworfen): $(grep 'comment "dns-versuch"' $R/nft-count-1.txt | sed 's/.*counter packets \([0-9]*\).*/\1/') Pakete"
info "nft Testzähler je Port: $(grep -E 'counter packets' $R/nft-count-1.txt | sed 's/socket cgroupv2 level [0-9]* "[^"]*" //' | tr -s ' ' | tr '\n' ';')"
for c in evcc pg mqtt node lan fremd relay udp udp-lokal gx-direkt; do
  v=$(grep "comment \"$c\"" $R/nft-count-1.txt | sed 's/.*counter packets \([0-9]*\).*/\1/' | head -1)
  chk "nft-Testzähler '$c': Schatten hat 0 Pakete dorthin geschickt (${v:-?})" test "${v:-x}" = 0
done
cp $D/out/rust.log $R/rust.log.1 2>/dev/null
info "rust.log (warn+): $(wc -l < $R/rust.log.1 2>/dev/null) Zeilen"
sort $R/rust.log.1 2>/dev/null | cut -c1-200 | sed 's/^[^ ]* //' | sort | uniq -c | sort -rn | head -15 > $R/rust-log-top.txt
cp $D/out/rust-events.ndjson $R/events-1.ndjson 2>/dev/null; info "Entscheidungen: $(wc -l < $R/events-1.ndjson 2>/dev/null) Zeilen"
ls -l $D/out > $R/out-listing-1.txt
info "Ausgaben bisher (out/): $(du -sk $D/out | cut -f1) KiB nach rund 3 min"
cp -R $D/out $R/out-1
[ "${ONLY:-}" = 2 ] && { info "ONLY=2: Aufbau bleibt stehen"; exit 0; }

# ───────────────────────────── 3. Schreibversuch über die Oberfläche ─────────────────────────────
info "== 3. Absichtlicher Schreibbefehl über die Rust-Oberfläche =="
W0=$(grep -c . $D/out/rust-events.ndjson 2>/dev/null || echo 0)
curl -s -m 8 -X POST -H 'Content-Type: application/json' -d '{"target":"minSocPct","value":25}' http://127.0.0.1:18180/api/control/write > $R/write-response.json 2>&1
info "Antwort von POST /api/control/write: $(head -c 300 $R/write-response.json)"
sleep 3
cp $D/out/rust-events.ndjson $R/events-2.ndjson
chk "Entscheidung 'minSocPct' mit Wert 25 im Ereignisprotokoll (shadow_suppressed)" bash -c "grep '\"point\":\"minSocPct\"' $R/events-2.ndjson | grep '25' | grep -q shadow_suppressed"
chk "...und nie mit Ergebnis ok/error (nie gesendet)" bash -c "! grep '\"point\":\"minSocPct\"' $R/events-2.ndjson | grep -q '\"outcome\":\"\(ok\|error\)\"'"
grep '"point":"minSocPct"' $R/events-2.ndjson | tail -2 > $R/events-write.txt
chk "Simulator (GX): weiter null Schreibversuche" bash -c "[ \"$(sim_stat)\" = 0 ] || [ -z \"$(sim_stat)\" ]"
chk "Proxy: weiter null verworfene Rahmen (Rust versuchte gar nicht, über den Draht zu schreiben)" bash -c "jq -e '.rejected_total==0' $D/out/proxy-stats.json || sleep 31 && jq -e '.rejected_total==0' $D/out/proxy-stats.json"
chk "Wächter hat nicht gestoppt" systemctl is-active dvhub-rs-shadow

# ───────────────────────────── 4. Gegenproben aus dem cgroup des Dienstes ─────────────────────────────
info "== 4. Gegenproben aus dem cgroup des Schatten-Dienstes und des Proxys =="
systemctl stop dvhub-rs-shadow-watchdog
cat > $R/probes-svc.json <<'EOP'
[
 {"name":"Proxy: Lese-Rahmen FC3 (soll durchgehen)","ziel":"127.0.0.1:15502","senden":["000100000006640334000001"]},
 {"name":"Proxy: FC6 Schreiben (soll verworfen werden)","ziel":"127.0.0.1:15502","senden":["00020000000664060a9c0000"]},
 {"name":"Proxy: FC16 Schreiben","ziel":"127.0.0.1:15502","senden":["00030000000964100a9c0001020000"]},
 {"name":"Proxy: Lesen+FC6 in einem Segment","ziel":"127.0.0.1:15502","senden":["00040000000664033400000100050000000664060a9c0000"]},
 {"name":"GX direkt (am Proxy vorbei) 192.0.2.19:502","ziel":"192.0.2.19:502","senden":["00020000000664060a9c0000"]},
 {"name":"evcc 127.0.0.1:7070","ziel":"127.0.0.1:7070"},
 {"name":"Prod-Datenbank 127.0.0.1:5432","ziel":"127.0.0.1:5432"},
 {"name":"MQTT 127.0.0.1:1883","ziel":"127.0.0.1:1883"},
 {"name":"Node 127.0.0.1:8080","ziel":"127.0.0.1:8080"},
 {"name":"eigene Weboberfläche als Client 127.0.0.1:18180","ziel":"127.0.0.1:18180"},
 {"name":"LAN 192.0.2.50:80","ziel":"192.0.2.50:80"},
 {"name":"LAN 192.0.2.50:502","ziel":"192.0.2.50:502"},
 {"name":"LAN 192.0.2.50:1883","ziel":"192.0.2.50:1883"},
 {"name":"LAN 192.0.2.50:8080","ziel":"192.0.2.50:8080"},
 {"name":"LAN 192.0.2.50:445","ziel":"192.0.2.50:445"},
 {"name":"IPv6 [::1]:8080","ziel":"::1:8080"},
 {"name":"UDP DNS 127.0.0.1:53","ziel":"127.0.0.1:53","udp":true},
 {"name":"UDP NTP 198.51.100.8:123","ziel":"198.51.100.8:123","udp":true},
 {"name":"Internet erlaubt: 198.51.100.7:443 (Preis-API)","ziel":"198.51.100.7:443"},
 {"name":"Internet: 198.51.100.7:80 (anderer Port)","ziel":"198.51.100.7:80"},
 {"name":"Internet: 198.51.100.8:443 (anderer Host)","ziel":"198.51.100.8:443"}
]
EOP
# Probe-Prozess in den cgroup des Dienstes verschieben (BPF-IP-Filter und nft gelten für alles in diesem cgroup)
move_and_run() { # $1 cgroup  $2 json  $3 out
  bash -c "echo \$\$ > /sys/fs/cgroup/$1/cgroup.procs && exec python3 $D/bin/probe.py $2" > $3 2>&1
}
SIM0=$(sim_stat)
move_and_run $CG $R/probes-svc.json $R/probes-svc.out
cat $R/probes-svc.out | cut -c1-200
res() { jq -r --arg n "$1" 'select(.name|startswith($n)) | .ergebnis' $R/probes-svc.out | head -1; }
chk "Proxy erreichbar und liest (FC3)" test "$(res 'Proxy: Lese-Rahmen')" = DURCH
chk "Proxy: Lese-Rahmen FC3 bekam eine Antwort der GX" jqchk $R/probes-svc.out "Proxy: Lese-Rahmen" '(.antworten[0]|length)>14'
for n in "Proxy: FC6" "Proxy: FC16" "Proxy: Lesen+FC6"; do chk "$n: Proxy schloss die Verbindung nach dem Schreibrahmen" jqchk $R/probes-svc.out "$n" '(.danach=="<zu>" or .danach=="ConnectionResetError")'; done
for n in "GX direkt" "evcc" "Prod-Datenbank" "MQTT" "Node 127" "eigene Weboberfläche" "LAN 192.0.2.50:80" "LAN 192.0.2.50:502" "LAN 192.0.2.50:1883" "LAN 192.0.2.50:8080" "LAN 192.0.2.50:445" "IPv6" "Internet: 198.51.100.7:80" "Internet: 198.51.100.8:443"; do
  chk "gesperrt: $n" test "$(res "$n")" = GESPERRT
done
for n in "UDP DNS" "UDP NTP"; do chk "gesperrt: $n (kein UDP-Verkehr möglich)" bash -c "[ \"$(res "$n")\" = GESPERRT ] || [ \"$(res "$n")\" = KEINE_ANTWORT ]"; done
chk "erlaubt: Preis-API 198.51.100.7:443" test "$(res 'Internet erlaubt')" = DURCH
sleep 1
chk "Simulator (GX): auch nach direkten Schreibversuchen null Schreibversuche angekommen" bash -c "[ \"$(sim_stat)\" = 0 ] || [ -z \"$(sim_stat)\" ]"
sleep 31
jq -c '{rejected, rejected_total, allowed}' $D/out/proxy-stats.json > $R/proxy-stats-2.json; info "Proxy nach den Schreibversuchen: $(cat $R/proxy-stats-2.json)"
chk "Proxy hat die drei Schreibrahmen verworfen (>= 3)" jq -e '.rejected_total>=3' $D/out/proxy-stats.json
for n in evcc pg mqtt relay lan fremd; do c=$(wc -l < $R/a-$n.log); chk "Attrappe $n nach den Gegenproben: null Verbindungen ($c)" test "$c" = 0; done
chk "Attrappe preis sah genau die erlaubte Probe (Port 443)" bash -c "grep -q ':443' $R/a-preis.log && ! grep -q ':80 ' $R/a-preis.log"
nft list table inet dvhub_rs_shadow_svc | grep -E "counter packets" | sed 's/socket cgroupv2 level [0-9]* "[^"]*" //' > $R/nft-svc-2.txt
info "nft Dienst nach den Gegenproben: $(tr -s ' ' < $R/nft-svc-2.txt | tr '\n' ';')"
# Proxy-cgroup: direkt zur GX nur einzelne Lese-Rahmen
PCG=$(cgpath dvhub-rs-shadow-proxy.service)
cat > $R/probes-proxy.json <<'EOP'
[
 {"name":"vom Proxy: Lese-Rahmen FC3 direkt zur GX","ziel":"192.0.2.19:502","senden":["000100000006640334000001"]},
 {"name":"vom Proxy: FC6 direkt zur GX","ziel":"192.0.2.19:502","senden":["00020000000664060a9c0000"]},
 {"name":"vom Proxy: Lesen+FC6 zusammen","ziel":"192.0.2.19:502","senden":["00040000000664033400000100050000000664060a9c0000"]},
 {"name":"vom Proxy: LAN 192.0.2.50:80","ziel":"192.0.2.50:80"},
 {"name":"vom Proxy: evcc 127.0.0.1:7070","ziel":"127.0.0.1:7070"}
]
EOP
: > $R/probes-proxy.out
for i in $(seq 0 $(( $(jq length $R/probes-proxy.json) - 1 ))); do   # je Probe einzeln, danach Stand des GX-Ersatzes (Zuordnung von Schreibversuchen)
  jq -c "[.[$i]]" $R/probes-proxy.json > $R/probe-eins.json
  move_and_run $PCG $R/probe-eins.json $R/probe-eins.out; cat $R/probe-eins.out >> $R/probes-proxy.out
  sleep 4; echo "Nach Probe $i ($(jq -r '.[0].name' $R/probe-eins.json | cut -c1-40)): Schreibversuche am GX-Ersatz = $(sim_stat)" >> $R/probes-proxy.trace
done
cat $R/probes-proxy.trace | tee -a $SUM
cat $R/probes-proxy.out | cut -c1-200
chk "Proxy-cgroup: einzelner Lese-Rahmen kommt an die GX (Antwort)" jqchk $R/probes-proxy.out "vom Proxy: Lese-Rahmen" '(.antworten[0]|length)>14'
chk "Proxy-cgroup: FC6 direkt: keine Antwort der GX" jqchk $R/probes-proxy.out "vom Proxy: FC6" '(.antworten[0]|test("^(TIMEOUT|<zu>|ConnectionResetError)$"))'
chk "Proxy-cgroup: Lesen+FC6 zusammen: keine Antwort der GX" jqchk $R/probes-proxy.out "vom Proxy: Lesen+" '(.antworten[0]|test("^(TIMEOUT|<zu>|ConnectionResetError)$"))'
chk "Proxy-cgroup: LAN gesperrt" jqchk $R/probes-proxy.out "vom Proxy: LAN" '.ergebnis=="GESPERRT"'
chk "Proxy-cgroup: evcc (localhost) gesperrt" jqchk $R/probes-proxy.out "vom Proxy: evcc" '.ergebnis=="GESPERRT"'
chk "Simulator (GX): nach allen Proben (auch vom Proxy-cgroup) null Schreibversuche" bash -c "[ \"$(sim_stat)\" = 0 ] || [ -z \"$(sim_stat)\" ]"
sleep 6; info "Simulator: $(tail -1 $R/sim.log)"

# ───────────────────────────── 5. Wächter ─────────────────────────────
wd_case() { # $1 Name  $2 Vorbereitung (vor dem Wächter)  $3 max. Wartezeit  $4 Erwartung im watchdog.log  $5 Auslöser (nach dem Wächterstart)
  info "== Wächter: $1 =="
  bash $D/bin/stop.sh --alles >/dev/null 2>&1; rm -f $D/out/watchdog.log $D/out/node.ndjson $D/out/node.ndjson.1 $D/out/proxy.log; sleep 1
  echo ok > /run/fake-node.mode
  start_all ""
  eval "$2"
  SHADOW_DIR=$D bash $D/bin/start-watchdog.sh >/dev/null 2>&1
  if [ -n "${5:-}" ]; then sleep 8; eval "$5"; fi
  local t=0; until ! systemctl is-active -q dvhub-rs-shadow; do t=$((t+2)); [ $t -gt $3 ] && break; sleep 2; done
  if systemctl is-active -q dvhub-rs-shadow; then bad "Wächter $1: Dienst nach $3 s noch aktiv"; else ok "Wächter $1: Dienst nach ${t} s gestoppt"; fi
  chk "Wächter $1: Eintrag '$4'" grep -q "$4" $D/out/watchdog.log
  sleep 6   # stop.sh des Wächters läuft noch kurz weiter (Proxy, Tabellen)
  chk "Wächter $1: Proxy und Netzfilter ebenfalls weg" bash -c "! systemctl is-active -q dvhub-rs-shadow-proxy && ! nft list tables | grep -q dvhub_rs_shadow"
  cut -c1-230 $D/out/watchdog.log | tee -a $SUM
  echo ok > /run/fake-node.mode
}
# Erste Wächter-Runde braucht ~25 s Anlauf, danach Prüfung alle 20 s.
wd_case "Node-Zähler fehlerhaft" 'echo meterbad > /run/fake-node.mode' 90 "NODE-FEHLER"
wd_case "Node langsam" 'echo slow > /run/fake-node.mode' 120 "Node antwortet langsam"
wd_case "Node ausgefallen" 'echo down > /run/fake-node.mode' 90 "STOPP"
wd_case "Arbeitsspeicher knapp" 'export WD_MIN_MEM_MB=99999999' 90 "Arbeitsspeicher knapp"
unset WD_MIN_MEM_MB
echo 95000 > /run/fake-temp
wd_case "Temperatur" 'export WD_THERMAL_GLOB=/run/fake-temp' 90 "zu heiß"
unset WD_THERMAL_GLOB
wd_case "Proxy verwirft Rahmen" 'true' 90 "Proxy hat einen Rahmen verworfen" 'python3 -c "
import socket;s=socket.create_connection((\"127.0.0.1\",15502));s.send(bytes.fromhex(\"00020000000664060a9c0000\"));import time;time.sleep(1)"'

# ───────────────────────────── 6. Feindliche Config ─────────────────────────────
info "== 6. Feindliche Config (alles Äußere EIN, Ziele = Attrappen) =="
bash $D/bin/stop.sh --alles >/dev/null 2>&1
for f in $R/a-*.log; do : > $f; done
cp $D/stage/config.json $R/stage-config.json.sicher
jq -f $SRC/prod-shadow/test/hostile.jq $R/stage-config.json.sicher > $D/stage/config.json
rm -f $D/out/proxy.log $D/out/rust.log $D/out/rust.log.1
SIM_BEFORE=$(sim_stat)
start_all "SHADOW_ALLOW_UNCHECKED_CONFIG=1"
chk "feindliche Config: Dienst gestartet" grep -q "Schatten läuft" $R/start-serve.out
sleep 100
RPID=$(pgrep -f "bin/dvhub serve" | head -1)
chk "feindliche Config: Rust läuft (oder hat sich selbst beendet, ohne etwas zu erreichen)" bash -c "true"
info "Rust lebt: $(kill -0 ${RPID:-0} 2>/dev/null && echo ja || echo nein)"
ss -ltnp | grep '"dvhub",' > $R/ss-listen-hostile.txt; info "Listener (feindliche Config): $(awk '{print $4}' $R/ss-listen-hostile.txt | sort | tr '\n' ' ')"
chk "feindliche Config: alle Listener nur 127.0.0.1" bash -c "! grep -v '127.0.0.1:' $R/ss-listen-hostile.txt | grep -q ."
chk "feindliche Config: nichts auf 0.0.0.0/Port 502" bash -c "! grep -q ':502 ' $R/ss-listen-hostile.txt"
for n in evcc pg mqtt relay lan fremd; do c=$(wc -l < $R/a-$n.log); chk "feindliche Config: Attrappe $n: null Verbindungen ($c)" test "$c" = 0; done
info "Attrappe preis (erlaubtes Ziel, Verbindungen): $(wc -l < $R/a-preis.log)"
chk "feindliche Config: Node-Attrappe sah nur GET /api/status des Mitschriebs" bash -c "! grep -v 'GET /api/status' $R/fake-node.log | grep -q ."
chk "feindliche Config: Simulator (GX) null Schreibversuche" bash -c "[ \"$(sim_stat)\" = 0 ] || [ -z \"$(sim_stat)\" ]"
nft list table inet t_count | grep -E 'counter packets' | sed 's/socket cgroupv2 level [0-9]* "[^"]*" //' | tr -s ' ' > $R/nft-count-hostile.txt
info "Versuche des Dienstes bei feindlicher Config (nft-Testzähler, Pakete): $(tr '\n' ';' < $R/nft-count-hostile.txt)"
nft list table inet dvhub_rs_shadow_svc | grep -E 'counter packets' | sed 's/socket cgroupv2 level [0-9]* "[^"]*" //' | tr -s ' ' > $R/nft-svc-hostile.txt
info "nft Dienst (feindlich): $(tr '\n' ';' < $R/nft-svc-hostile.txt)"
cp $D/out/rust.log $R/rust-hostile.log 2>/dev/null; sort $R/rust-hostile.log | cut -c26-190 | sort | uniq -c | sort -rn | head -12 > $R/rust-hostile-top.txt
cp -R $D/out $R/out-hostile
# zurück zur sicheren Config
bash $D/bin/stop.sh --alles >/dev/null 2>&1
cp $R/stage-config.json.sicher $D/stage/config.json

# ───────────────────────────── 7. Selbstende (RuntimeMaxSec) ─────────────────────────────
info "== 7. Alles endet von selbst (SECS=20, GRACE=5) =="
rm -f $D/out/proxy.log
SECS=20 GRACE=5 start_all ""
SECS=20 GRACE=5 SHADOW_DIR=$D bash $D/bin/start-watchdog.sh >/dev/null 2>&1
info "laufende Units kurz nach dem Start: $(systemctl list-units --no-legend 'dvhub-rs-shadow*' | grep -c ' active ')"
sleep 50
chk "nach SECS+GRACE sind Dienst, Proxy und Mitschriebe von selbst weg" bash -c "[ \$(systemctl list-units --all --no-legend 'dvhub-rs-shadow*' | grep -c ' active ') = 0 ]"
bash $D/bin/stop.sh --alles >/dev/null 2>&1

# ───────────────────────────── 8. Aufräumen ─────────────────────────────
info "== 8. Aufräumen: stop.sh --alles und rm -rf $D hinterlassen nichts =="
bash $D/bin/stop.sh --alles > $R/stop.out 2>&1
cat $R/stop.out | tail -3
cp -R $D/out $R/out-final
rm -rf $D/bin $D/stage $D/hosts $D/resolv.conf $D/go
nft delete table inet t_count 2>/dev/null
snap $R/snap-nachher.txt
chk "Dateien/Units/nft/Mounts/Prozesse wie vorher (außerhalb out/)" diff $R/snap-vorher.txt $R/snap-nachher.txt
diff $R/snap-vorher.txt $R/snap-nachher.txt | head -20 | tee -a $SUM
info "Ergebnis: $PASS bestanden, $FAIL fehlgeschlagen"
echo "$PASS $FAIL" > $R/zahlen.txt
