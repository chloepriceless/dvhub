#!/bin/sh
# nft-Regeln für den Rust-Dienst im Schatten (`dvhub serve`, Netzebene, unabhängig vom Programm):
#   nft-serve-rules.sh TABELLE CGROUP EBENE PROXY_PORT "LISTENER_PORTS" [INTERNET_IP ...] | nft -f -
# Aus dem cgroup des Dienstes ist erlaubt:
#   1. TCP nach 127.0.0.1:PROXY_PORT (Nur-Lese-Proxy zur GX) – nichts anderes auf localhost (evcc, Node, Datenbank …),
#   2. Antworten der eigenen Listener (TCP-Quellport in LISTENER_PORTS, nur an 127.0.0.0/8, nur bestehende Verbindungen),
#   3. TCP :443 zu den INTERNET_IPs (Preis-API; Adressen trägt das Startskript ein, Namen löst es selbst auf – der Dienst hat
#      kein DNS: seine /etc/hosts ist eine Datei mit genau diesen Namen).
# Alles andere wird verworfen und gezählt (LAN komplett, UDP, IPv6, jeder andere localhost-Port).
T=$1; CG=$2; LEVEL=$3; PROXY=$4; LPORTS=$5; shift 5
M="socket cgroupv2 level $LEVEL \"$CG\""
echo "table inet $T {"
echo "  set internet_ok { type ipv4_addr; flags interval; auto-merge;"
if [ $# -gt 0 ]; then
  printf '    elements = { '; first=1
  for ip in "$@"; do [ $first = 1 ] || printf ', '; first=0; printf '%s' "$ip"; done
  echo ' }'
fi
echo "  }"
echo "  chain out {"
echo "    type filter hook output priority 0; policy accept;"
echo "    $M meta nfproto ipv6 counter drop comment \"kein IPv6\""
echo "    $M ip daddr 127.0.0.1 tcp dport $PROXY counter accept comment \"Nur-Lese-Proxy zur GX\""
echo "    $M ip daddr 127.0.0.0/8 tcp sport { $LPORTS } ct state established counter accept comment \"Antworten der eigenen Listener\""
echo "    $M ip daddr @internet_ok tcp dport 443 counter accept comment \"Preis-API (nur bekannte Adressen)\""
echo "    $M limit rate 6/minute burst 6 packets log prefix \"dvhub-rs-shadow verworfen: \" level info"
echo "    $M counter drop comment \"alles andere\""
echo "  }"
echo "}"
