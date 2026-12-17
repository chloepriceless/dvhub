#!/bin/sh
# nft-Regeln für den Schatten (Netzebene, unabhängig vom Proxy-Code) erzeugen:
#   nft-rules.sh TABELLE CGROUP ZIEL_IP ZIEL_PORT [EBENE] | nft -f -   (EBENE = cgroup-Tiefe, Vorgabe 2)
# Aus dem cgroup an ZIEL:PORT gehen nur TCP-Segmente ohne Nutzlast (SYN/ACK/FIN) oder mit GENAU einer
# vollständigen 12-Byte-Lese-Anfrage (MBAP Protokoll 0, Länge 6, FC 3/4). Die Nutzlast-Länge folgt aus
# ip length − 20 − 4·tcp doff (IP-Optionen werden verworfen). Alles andere – zusammengelegte Rahmen,
# Bruchstücke, andere FC, IPv6 – wird verworfen (fail-closed).
T=$1; CG=$2; IP=$3; PORT=$4; LEVEL=${5:-2}   # LEVEL = Tiefe des cgroups ab der Wurzel (system.slice/x.service = 2)
M="socket cgroupv2 level $LEVEL \"$CG\" ip daddr $IP tcp dport $PORT"
echo "table inet $T {"
echo "  chain out {"
echo "    type filter hook output priority 0; policy accept;"
echo "    $M ip hdrlength != 5 counter drop comment \"IP-Optionen\""
d=5
while [ $d -le 15 ]; do
  echo "    $M tcp doff $d ip length $((20 + 4 * d)) counter accept comment \"ohne Nutzlast doff $d\""
  echo "    $M tcp doff $d ip length $((32 + 4 * d)) @ih,16,16 0 @ih,32,16 6 @ih,56,8 { 3, 4 } counter accept comment \"eine Lese-Anfrage doff $d\""
  d=$((d + 1))
done
echo "    $M counter drop comment \"alles andere\""
echo "    socket cgroupv2 level $LEVEL \"$CG\" ip daddr 127.0.0.0/8 tcp flags & (syn | ack) == syn counter drop comment \"Proxy öffnet nie selbst Verbindungen nach localhost\""
echo "    socket cgroupv2 level $LEVEL \"$CG\" meta l4proto udp counter drop comment \"kein UDP\""
echo "    socket cgroupv2 level $LEVEL \"$CG\" meta nfproto ipv6 counter drop comment \"kein IPv6\""
echo "  }"
echo "}"
