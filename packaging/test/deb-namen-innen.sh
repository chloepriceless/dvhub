#!/bin/bash
# Läuft in der Wegwerf-Box (deb-namen.sh).
set -u
n=0; rot=0; ok() { n=$((n+1)); echo "ok $n $1"; }; no() { rot=$((rot+1)); echo "ROT: $1"; }
umount /etc/resolv.conf /etc/hosts 2>/dev/null   # Docker bindet beide selbst ein
cat > /root/dns.pl <<'P'
use IO::Socket::INET;
my $s = IO::Socket::INET->new(LocalAddr => $ARGV[0], LocalPort => 53, Proto => 'udp') or die $!;
while (my $c = $s->recv(my $q, 512)) {
  my $e = index($q, "\0", 12) + 5; my $a = substr($q, $e - 4, 2) eq "\0\1";
  $s->send(substr($q, 0, 2) . "\x81\x80\0\1" . ($a ? "\0\1" : "\0\0") . "\0\0\0\0" . substr($q, 12, $e - 12)
    . ($a ? "\xc0\x0c\0\1\0\1\0\0\0\1\0\4" . pack('C4', 192, 0, 2, 77) : ''), 0, $c);
}
P
systemd-run -q --unit=dns-attrappe perl /root/dns.pl 127.0.0.2; sleep 1
im() { local p; p=$(systemctl show -p MainPID --value dvhub); nsenter -t "$p" -m -r -w -- "$@"; }
geht() { im timeout 2 getent hosts "$1" 2>/dev/null | grep -q "$2"; }   # ohne Nameserver wartet musl sonst lange
warte() { local i; for i in $(seq 12); do geht "$1" "$2" && return 0; sleep 0.5; done; return 1; }
prueft() { warte "$1" "$2" && ok "$3" || { no "$3"; echo "  Gerät:"; cat /etc/resolv.conf; echo "  Dienst:"; im cat /etc/resolv.conf; }; }
leer() { printf '# noch kein DHCP\n' > "$1"; }
gut() { printf 'nameserver 127.0.0.2\n' > "$1"; }
pid() { systemctl show -p MainPID --value dvhub; }

echo "== $(. /etc/os-release; echo "$PRETTY_NAME"), systemd $(systemctl --version | head -n1 | cut -d' ' -f2)"
rm -f /etc/resolv.conf; leer /etc/resolv.conf; printf '127.0.0.1 localhost\n' > /etc/hosts
DVHUB_WAIT_TRIES=0 dpkg -i /root/dvhub.deb > /tmp/i 2>&1 || cat /tmp/i
[ "$(systemctl is-active dvhub)" = active ] && ok "Dienst läuft" || { no "Dienst"; systemctl status dvhub --no-pager; exit 1; }
P0=$(pid)
geht dv.test 192.0.2.77 && no "Name schon ohne DNS auflösbar (Test taugt nicht)" || ok "ohne DNS keine Auflösung"

echo "-- einfache Datei"
gut /etc/resolv.neu; mv /etc/resolv.neu /etc/resolv.conf; prueft dv.test 192.0.2.77 "Datei im Betrieb ersetzt"
leer /etc/resolv.neu; mv /etc/resolv.neu /etc/resolv.conf; sleep 5; geht dv.test 192.0.2.77 && no "alter Stand bleibt" || ok "auch der zweite Wechsel kommt an"
gut /etc/resolv.conf; prueft dv.test 192.0.2.77 "Datei im Betrieb überschrieben"
rm /etc/resolv.conf; sleep 5; geht dv.test 192.0.2.77 && ok "Datei fehlt: letzter Stand gilt" || no "Datei fehlt"
gut /etc/resolv.conf
{ cat /etc/hosts; echo "192.0.2.5 zaehler.test"; } > /etc/hosts.neu; mv /etc/hosts.neu /etc/hosts; prueft zaehler.test 192.0.2.5 "/etc/hosts ersetzt"
# Werbeblocker-Liste: kommt an und kostet danach keine Rechenzeit.
cp /etc/hosts /root/hosts.klein
{ seq -f '0.0.0.0 werbung-%.0f.test' 20000; echo "192.0.2.6 speicher.test"; } >> /etc/hosts; prueft speicher.test 192.0.2.6 "/etc/hosts mit 20 000 Zeilen"
takte() { awk '{print $14+$15+$16+$17}' "/proc/$(systemctl show -p MainPID --value dvhub-netzdateien)/stat"; }
sleep 4; t=$(takte); sleep 15; t=$(( $(takte) - t )); echo "  Rechenzeit in 15 s: $t/100 s"
[ $t -lt 50 ] && ok "große Datei ohne Dauerlast" || no "Dauerlast durch große Datei"
cat /root/hosts.klein > /etc/hosts
for i in $(seq 30); do printf 'nameserver 127.0.0.9\n# %s\n' "$i" > /etc/r.neu; mv /etc/r.neu /etc/resolv.conf; sleep 0.05; done
gut /etc/r.neu; mv /etc/r.neu /etc/resolv.conf; prueft dv.test 192.0.2.77 "nach 30 schnellen Wechseln gilt der letzte"

echo "-- direkt nach dem Dienststart (Stromausfall: DNS kommt kurz nach DVhub)"
fehlt=0
for i in $(seq 12); do
  systemctl reset-failed dvhub 2>/dev/null; systemctl restart dvhub; sleep "0.$((RANDOM % 9))"
  echo "# $i" > /etc/r.neu; mv /etc/r.neu /etc/resolv.conf
  for k in $(seq 60); do im cat /etc/resolv.conf 2>/dev/null | grep -qx "# $i" && break; sleep 0.1; done; [ "$k" -lt 60 ] || fehlt=$((fehlt+1))
done
[ $fehlt = 0 ] && ok "12 Wechsel kurz nach dem Start: keiner verloren" || no "$fehlt von 12 Wechseln verloren"
P0=$(pid)
echo "-- Verweis nach /run (Datei dahinter wird ersetzt)"
mkdir -p /run/systemd/resolve; leer /run/systemd/resolve/stub-resolv.conf; ln -sf ../run/systemd/resolve/stub-resolv.conf /etc/r.neu; mv -T /etc/r.neu /etc/resolv.conf; sleep 5
geht dv.test 192.0.2.77 && no "Umstellung auf Verweis" || ok "Umstellung von Datei auf Verweis kommt an"
gut /run/systemd/resolve/n; mv /run/systemd/resolve/n /run/systemd/resolve/stub-resolv.conf; prueft dv.test 192.0.2.77 "Ziel des Verweises ersetzt"
rm -rf /run/systemd/resolve

echo "-- systemd-resolved (echt)"
# systemd-resolved fragt nur mit einer Netzschnittstelle, die oben ist.
ip link add t9 type dummy; ip addr add 192.0.2.20/24 dev t9; ip link set t9 up; ip route add default via 192.0.2.1
mkdir -p /etc/systemd/resolved.conf.d; printf '[Resolve]\nDNS=127.0.0.2\nDNSSEC=no\n' > /etc/systemd/resolved.conf.d/t.conf
systemctl start systemd-resolved; sleep 2; ln -sf ../run/systemd/resolve/stub-resolv.conf /etc/resolv.conf
for i in $(seq 20); do im grep -q 127.0.0.53 /etc/resolv.conf && break; sleep 0.5; done
im grep -q 127.0.0.53 /etc/resolv.conf && ok "Dienst sieht den Stub 127.0.0.53" || no "Stub nicht sichtbar"
prueft dv.test 192.0.2.77 "Name über systemd-resolved"
systemctl stop systemd-resolved; rm -f /etc/resolv.conf; leer /etc/resolv.conf; sleep 5

echo "-- NetworkManager (echt)"
ip link del t9; printf '[main]\nrc-manager=%s\n' symlink > /etc/NetworkManager/conf.d/t.conf   # ohne das Hilfsprogramm resolvconf
systemctl start NetworkManager; sleep 2
nmcli con add type dummy ifname t14d con-name t14 ipv4.method manual ipv4.addresses 192.0.2.10/24 ipv4.gateway 192.0.2.1 ipv4.dns 127.0.0.2 >/dev/null; nmcli con up t14 >/dev/null 2>&1
prueft dv.test 192.0.2.77 "NetworkManager setzt DNS"; grep -q NetworkManager /etc/resolv.conf && ok "Datei stammt von NetworkManager" || no "NetworkManager schrieb nichts"
ln -sf ../run/NetworkManager/resolv.conf /etc/r.neu; mv -T /etc/r.neu /etc/resolv.conf; sleep 5
nmcli con mod t14 ipv4.dns 127.0.0.9; nmcli con up t14 >/dev/null 2>&1; sleep 5; geht dv.test 192.0.2.77 && no "Verweis auf /run/NetworkManager: alter Stand" || ok "Verweis auf /run/NetworkManager: Wechsel kommt an"
nmcli con mod t14 ipv4.dns 127.0.0.2; nmcli con up t14 >/dev/null 2>&1; prueft dv.test 192.0.2.77 "Verweis auf /run/NetworkManager: zurück"
nmcli con delete t14 >/dev/null; systemctl stop NetworkManager

echo "-- Rahmen"
[ "$(pid)" = "$P0" ] && ok "Dienst lief durch" || no "Dienst neu gestartet"
im sh -c "[ ! -e /run/dvhub-netz ] && [ ! -e /run/NetworkManager ] && [ ! -e /run/systemd/resolve ]" && ok "nichts weiter aus /run sichtbar" || no "/run sichtbar"
im sh -c 'echo x >> /etc/resolv.conf' 2>/dev/null && no "Datei im Dienst schreibbar" || ok "Dateien im Dienst nur lesbar"
rm -f /etc/resolv.conf; systemctl restart dvhub; sleep 1; [ "$(systemctl is-active dvhub)" = active ] && ok "Neustart ohne /etc/resolv.conf" || { no "ohne Datei kein Start"; systemctl reset-failed dvhub; }
gut /etc/resolv.conf; prueft dv.test 192.0.2.77 "Datei entsteht erst nach dem Start"
systemctl stop dvhub; [ "$(systemctl is-active dvhub-netzdateien.service)" = inactive ] && ok "Beobachtung endet mit dem Dienst" || no "Beobachtung läuft weiter"
systemctl start dvhub; prueft dv.test 192.0.2.77 "nach Stopp und Start"
systemctl --failed --no-legend | grep dvhub && no "fehlgeschlagene Units" || ok "keine fehlgeschlagenen Units"
dpkg --purge dvhub >/dev/null 2>&1; [ ! -e /usr/libexec/dvhub-netzdateien ] && ! systemctl is-active -q dvhub-netzdateien.service && ok "Entfernen räumt auf" || no "Reste nach dem Entfernen"
echo "ERGEBNIS deb-namen.sh: $n OK, $rot rot"; [ $rot = 0 ]
