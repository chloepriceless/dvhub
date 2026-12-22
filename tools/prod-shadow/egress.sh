#!/bin/sh
# Internet-Ziele des Schatten-Dienstes: Namen außerhalb der Sandbox auflösen (nur öffentliche IPv4-Adressen),
# daraus die /etc/hosts des Dienstes und die Adressliste für nft/IPAddressAllow bauen. Der Dienst selbst hat kein DNS.
#   egress.sh dump  HOSTSDATEI NAME...        # schreibt HOSTSDATEI und gibt die IPs aus
set -eu
case ${1:-} in
dump)
  OUT=$2; shift 2
  tmp=$(mktemp)
  echo "127.0.0.1 localhost" > "$tmp"
  ips=""
  for name in "$@"; do
    case $name in *[!a-zA-Z0-9.-]*|"") echo "ungültiger Name" >&2; exit 2 ;; esac
    for ip in $(getent ahostsv4 "$name" | awk '{print $1}' | sort -u); do
      case $ip in
        10.*|127.*|169.254.*|192.168.*|172.1[6-9].*|172.2[0-9].*|172.3[01].*|0.*|22[4-9].*|2[3-5][0-9].*|100.6[4-9].*|100.[7-9][0-9].*|100.1[01][0-9].*|100.12[0-7].*)
          echo "$name zeigt auf eine nichtöffentliche Adresse ($ip) – verworfen" >&2; continue ;;
      esac
      echo "$ip $name" >> "$tmp"
      ips="$ips $ip"
    done
  done
  cat "$tmp" > "$OUT"; rm -f "$tmp"
  echo $ips | tr ' ' '\n' | sort -u | tr '\n' ' '; echo
  ;;
*) echo "egress.sh dump"; exit 2 ;;
esac
