#!/usr/bin/env bash
# dvhub-ipsec-link: gefährliche Einstellungen in jeder Schreibweise abgelehnt, geprüfte Kopie gehört root und ändert sich
# nicht mit dem Profil, gültige Profile laufen weiter. Nur künstliche Profile. Als root im Bau-Container:
#   scripts/in-builder.sh bash packaging/test/ipsec-link.sh
set -uo pipefail
cd "$(dirname "$0")/../.."
H=${HELFER:-packaging/dvhub-ipsec-link.sh}
export TMPDIR=$(mktemp -d); chmod 755 "$TMPDIR"; T=$TMPDIR/t; mkdir "$T"; trap 'rm -rf "$TMPDIR"' EXIT; chmod 755 "$T"
U=nobody; P="$T/etc/vpn/profiles"; D="$T/ipsec.d"
mkdir -p "$P/t" "$D"; chown -R "$U" "$T/etc"
export DVHUB_HELPER_TEST_CONFIG_DIR="$T/etc" DVHUB_HELPER_TEST_SERVICE_USER="$U" DVHUB_HELPER_TEST_IPSEC_D="$D"
fehler=0; n=0
ok() { n=$((n + 1)); }
no() { fehler=$((fehler + 1)); echo "FEHLER: $1"; }
lauf() { bash "$H" "$@" > "$T/aus" 2>&1; }
w() { printf "$1" > "$P/t/ipsec.conf"; chown "$U" "$P/t/ipsec.conf"; chmod 600 "$P/t/ipsec.conf"; }

ablehnen() { # <name> <profil>
  rm -f "$D"/*; w "$2"; lauf link t; rc=$?
  if [ $rc = 3 ] && [ -z "$(ls -A "$D")" ]; then ok; else no "$1: Exit $rc, $(ls -A "$D")"; fi
  ! grep -q GEHEIM "$T/aus" || no "$1: Inhalt in der Meldung"
}
K='conn t\n\tright=192.0.2.1\n'
ablehnen "einfach" "$K\tleftupdown=/tmp/GEHEIM\n"
ablehnen "rechts, Großschreibung" "$K\tRightUpDown = /tmp/GEHEIM\n"
ablehnen "Anführungszeichen" "$K\t\"leftupdown\"=/tmp/GEHEIM\n"
ablehnen "Anführungszeichen, Leerraum" "$K  \"rightupdown\" \t = \"/tmp/GEHEIM\"\n"
ablehnen "Escape im Namen" "$K\t\"left\\\\updown\"=/tmp/GEHEIM\n"
ablehnen "include" "include /tmp/GEHEIM\n$K"
ablehnen "include eingerückt, Tab" "$K\tinclude\t/tmp/GEHEIM\n"
ablehnen "include im Wert" "$K\tleftid=a include /tmp/GEHEIM\n"
ablehnen "include direkt nach =" "$K\tleftid=include /tmp/GEHEIM\n"
ablehnen "include nach conn" "conn include /tmp/GEHEIM\n$K"
ablehnen "include in Anführungszeichen als Pfad" "include \"/tmp/GEHEIM\"\n$K"
ablehnen "Fortsetzung in Anführungszeichen" "$K\t\"left\\\\\nupdown\"=/tmp/GEHEIM\n"
ablehnen "Fortsetzung" "$K\tleft\\\\\nupdown=/tmp/GEHEIM\n"
ablehnen "mehrzeilige Zeichenkette" "$K\tleftid=\"a\nleftupdown=/tmp/GEHEIM\"\n"
ablehnen "offene Zeichenkette" "$K\tleftid=\"a\n"
ablehnen "zweite Zuweisung in der Zeile" "$K\tleftid=a leftupdown=/tmp/GEHEIM\n"
ablehnen "Zeilenumbruch als Escape" "$K\tleftid=\"a\\\\nleftupdown=/tmp/GEHEIM\"\n"
ablehnen "Steuerzeichen" "$K\tleftid=a\001b\n"
ablehnen "Einstellung ohne Abschnitt" "\tleft=192.0.2.1\n"
ablehnen "CR mitten in der Zeile" "$K\tleftid=a\rleftupdown=/tmp/GEHEIM\n"

rm -f "$D"/*; w "$K"; printf 'include /tmp/GEHEIM\n' > "$P/t/ipsec.secrets"; chown "$U" "$P/t/ipsec.secrets"
lauf link t; [ $? = 3 ] && [ -z "$(ls -A "$D")" ] && ok || no "include in ipsec.secrets"
rm -f "$P/t/ipsec.secrets"; ln -s /etc/shadow "$P/t/ipsec.secrets"
lauf link t; [ $? != 0 ] && [ ! -e "$D/dvhub-t.secrets" ] && ok || no "ipsec.secrets als Verweis"
rm -f "$P/t/ipsec.secrets" "$P/t/ipsec.conf"; ln -s /etc/shadow "$P/t/ipsec.conf"
lauf link t; [ $? != 0 ] && [ -z "$(ls -A "$D")" ] && ok || no "ipsec.conf als Verweis"
rm -f "$P/t/ipsec.conf"

# Ein übliches Profil (CRLF, Kommentare, Zertifikatsnamen, Vorgaben) kommt vollständig an.
w 'version 2.0\r\n# Kommentar\r\nconfig setup\r\n\tuniqueids=no\r\n\tcharondebug="ike 1, knl 1"\r\n\r\nconn %%default\r\n  ikelifetime=60m # Dauer\r\nconn dv-tunnel\r\n    left = %%defaultroute\r\n    leftid="C=DE, O=Muster \\"X\\", CN=box"\r\n    leftcert=/etc/dvhub/vpn/profiles/t/client.crt\r\n    right=vpn.example.org\r\n    rightid=@vpn.example.org\r\n    rightsubnet=10.99.0.0/24,10.98.0.0/24\r\n    ike=aes256-sha256-modp2048!\r\n    leftfirewall=yes\r\n    nat_traversal=yes\r\n    auto=start\r\n'
printf ': PSK "GEHEIM"\n' > "$P/t/ipsec.secrets"; chown "$U" "$P/t/ipsec.secrets"
lauf link t || no "gültiges Profil abgelehnt: $(cat "$T/aus")"
cat > "$T/soll" <<'S'
config setup
	uniqueids="no"
	charondebug="ike 1, knl 1"
conn %default
	ikelifetime="60m"
conn dv-tunnel
	left="%defaultroute"
	leftid="C=DE, O=Muster \"X\", CN=box"
	leftcert="/etc/dvhub/vpn/profiles/t/client.crt"
	right="vpn.example.org"
	rightid="@vpn.example.org"
	rightsubnet="10.99.0.0/24,10.98.0.0/24"
	ike="aes256-sha256-modp2048!"
	leftfirewall="yes"
	auto="start"
S
if grep -v '^#' "$D/dvhub-t.conf" | diff "$T/soll" -; then ok; else no "gültiges Profil verändert"; fi
grep -q 'Zeile 18: unbekannte' "$T/aus" && ok || no "Hinweis auf weggelassene Einstellung: $(cat "$T/aus")"
cmp -s "$P/t/ipsec.secrets" "$D/dvhub-t.secrets" && ok || no "secrets nicht übernommen"
for f in conf secrets; do
  [ ! -L "$D/dvhub-t.$f" ] && [ "$(stat -c '%u %a' "$D/dvhub-t.$f")" = "0 600" ] && ok || no "$f gehört nicht root allein"
done
# Nach der Prüfung geändert: die Kopie bleibt.
printf '\tleftupdown=/tmp/x\n' >> "$P/t/ipsec.conf"
grep -q updown "$D/dvhub-t.conf" && no "Änderung nach der Prüfung wirkt" || ok
lauf unlink t; [ -z "$(ls -A "$D")" ] && ok || no "unlink"

# Verweise älterer Versionen
mkdir -p "$P/gut" "$P/boese"; printf "$K" > "$P/gut/ipsec.conf"; printf "$K\tleftupdown=/tmp/x\n" > "$P/boese/ipsec.conf"
printf ': PSK "GEHEIM"\n' | tee "$P/gut/ipsec.secrets" > "$P/boese/ipsec.secrets"; chown -R "$U" "$P"
ln -s "$P/gut/ipsec.conf" "$D/dvhub-name.conf"; ln -s "$P/gut/ipsec.secrets" "$D/dvhub-name.secrets"
ln -s "$P/boese/ipsec.conf" "$D/dvhub-boese.conf"; ln -s "$P/boese/ipsec.secrets" "$D/dvhub-boese.secrets"
echo fremd > "$D/andere.conf"
lauf umstellen; rc=$?
[ $rc = 0 ] && [ "$(cd "$D" && echo *)" = "andere.conf dvhub-name.conf dvhub-name.secrets" ] && [ ! -L "$D/dvhub-name.conf" ] && [ ! -L "$D/dvhub-name.secrets" ] \
  && ok || no "umstellen (Exit $rc): $(ls -l "$D"; cat "$T/aus")"
lauf umstellen; [ $? = 0 ] && [ ! -s "$T/aus" ] && ok || no "zweites Umstellen: $(cat "$T/aus")"
for a in "link" "link ../x" "link t a/b" "unlink" "anders t" "umstellen x"; do lauf $a; [ $? = 2 ] && ok || no "Aufruf $a"; done
# Ein Update nimmt keiner Anlage das laufende VPN (P2-1, P2-2).
neu() { rm -rf "$P" "$D"; mkdir -p "$P/dv" "$D"; printf "$K" > "$P/dv/ipsec.conf"; printf ': PSK "GEHEIM"\n' > "$P/dv/ipsec.secrets"
  chown -R "$U" "$P"; chmod 600 "$P"/dv/*; }
verweise() { ln -s "$P/dv/ipsec.conf" "$D/dvhub-dv.conf"; ln -s "$P/dv/ipsec.secrets" "$D/dvhub-dv.secrets"; }
# Voller Datenträger, nachgestellt: keine Datei darf über <blöcke> KiB wachsen (Schreibfehler statt Signal).
eng() { local b=$1; shift; ( ulimit -f "$b"; trap '' XFSZ; exec timeout 60 bash "$H" "$@" ) 2>&1 | cat > "$T/aus"; return "${PIPESTATUS[0]}"; }
beide_verweise() { [ -L "$D/dvhub-dv.conf" ] && [ -L "$D/dvhub-dv.secrets" ]; }
geprueft() { [ -f "$D/dvhub-dv.$1" ] && [ ! -L "$D/dvhub-dv.$1" ] && [ "$(stat -c '%u %a' "$D/dvhub-dv.$1")" = "0 600" ]; }
zeig() { echo "$1: $(ls -l "$D"; cat "$T/aus")"; }

neu; chown 0:0 "$P/dv/ipsec.secrets"; lauf link dv; rc=$?
[ $rc = 0 ] && cmp -s "$P/dv/ipsec.secrets" "$D/dvhub-dv.secrets" && geprueft conf && ok || no "$(zeig "secrets gehört root, link, Exit $rc")"
neu; chown 0:0 "$P/dv/ipsec.secrets"; verweise; lauf umstellen; rc=$?
[ $rc = 0 ] && geprueft conf && geprueft secrets && ok || no "$(zeig "secrets gehört root, umstellen, Exit $rc")"
neu; chown 0:0 "$P/dv/ipsec.secrets"; ln "$P/dv/ipsec.secrets" "$P/zweiter"; lauf link dv
[ $? != 0 ] && [ -z "$(ls -A "$D")" ] && ok || no "$(zeig "root-Datei mit zweitem Namen gelesen")"
neu; rm "$P/dv/ipsec.secrets"; ln -s /etc/shadow "$P/dv/ipsec.secrets"; verweise; lauf umstellen; rc=$?
[ $rc = 0 ] && beide_verweise && grep -q WARNUNG "$T/aus" && ok || no "$(zeig "nicht lesbares Profil: Verweise bleiben, Exit $rc")"

neu; verweise; eng 0 umstellen; rc=$?
[ $rc = 0 ] && beide_verweise && grep -q WARNUNG "$T/aus" && ok || no "$(zeig "umstellen ohne Platz, Exit $rc")"
lauf umstellen; geprueft conf && geprueft secrets && ok || no "$(zeig "umstellen, danach wieder Platz")"
# Die gelesene Datei passt noch, die neu geschriebene (mit Anführungszeichen, länger) nicht mehr.
neu; for i in $(seq 1 600); do printf '\tleftsubnet=10.0.0.0/8\n'; done >> "$P/dv/ipsec.conf"; verweise
kib=$(( $(stat -c %s "$P/dv/ipsec.conf") / 1024 + 1 )); eng $kib umstellen; rc=$?
[ $rc = 0 ] && beide_verweise && ok || no "$(zeig "abgeschnittene Fassung eingespielt, Exit $rc" | head -20)"
eng $kib link dv; [ $? = 4 ] && beide_verweise && ok || no "link ohne Platz und ohne geprüfte Kopie"

neu; lauf link dv; cp "$D/dvhub-dv.conf" "$T/vorher"; printf '\tauto=start\n' >> "$P/dv/ipsec.conf"; eng 0 link dv; rc=$?
[ $rc = 0 ] && cmp -s "$T/vorher" "$D/dvhub-dv.conf" && geprueft secrets && grep -q WARNUNG "$T/aus" && ok || no "$(zeig "geprüfte Kopie weiter nutzen, Exit $rc")"
printf '\tleftupdown=/tmp/x\n' >> "$P/dv/ipsec.conf"; lauf link dv; [ $? = 3 ] && ok || no "abgelehntes Profil trotz alter Kopie nicht gemeldet"
[ -z "$(ls -A "$D" | grep '^\.')" ] && ok || no "Zwischendateien in ipsec.d"

# Reste hart abgebrochener Läufe (können Schlüssel enthalten): nur eigene, nur wenn kein zweiter Lauf arbeitet.
reste() { neu; echo GEHEIM > "$D/.dvhub-Ab12Cd"; echo fremd > "$D/.dvhub-zu-lang1"; echo fremd > "$D/.dvhub-kurz"; echo x > "$T/ziel"; ln -s "$T/ziel" "$D/.dvhub-Link01"
  echo fremd > "$D/.dvhub-Nutzer"; chown "$U" "$D/.dvhub-Nutzer"; mkdir "$D/.dvhub-Ordner"; }
SOLL=".dvhub-Link01 .dvhub-Nutzer .dvhub-Ordner .dvhub-kurz .dvhub-zu-lang1"
liegt() { (cd "$D" && ls -A | grep '^\.' | LC_ALL=C sort | tr '\n' ' ' | sed 's/ $//'); }
for a in "link dv" "unlink dv" "umstellen"; do
  reste; lauf $a; rc=$?
  [ $rc = 0 ] && [ "$(liegt)" = "$SOLL" ] && [ "$(cat "$T/ziel")" = x ] && ok || no "$(zeig "Reste bei $a, Exit $rc")"
done
reste; ( exec 9< "$D"; flock 9; touch "$T/gesperrt"; sleep 6 ) & halter=$!
while [ ! -e "$T/gesperrt" ]; do sleep 0.1; done
sed 's/^LOCK_WAIT=.*/LOCK_WAIT=1/' "$H" > "$T/h2.sh"; bash "$T/h2.sh" link dv > "$T/aus" 2>&1; rc=$?
[ $rc = 0 ] && [ -e "$D/.dvhub-Ab12Cd" ] && geprueft conf && ok || no "$(zeig "zweiter Lauf arbeitet noch, Exit $rc")"
wait $halter
# Echt abgebrochen: SIGKILL, während die Kopie schon daliegt.
neu; mkdir -p "$T/bin"; printf '#!/bin/sh\nkill -9 $PPID\n' > "$T/bin/cmp"; chmod 755 "$T/bin" "$T/bin/cmp"
PATH="$T/bin:$PATH" bash "$H" link dv > "$T/aus" 2>&1; [ -n "$(liegt)" ] && ok || no "Voraussetzung: Rest nach SIGKILL"
lauf link dv; [ $? = 0 ] && [ -z "$(liegt)" ] && geprueft conf && ok || no "$(zeig "Rest nach SIGKILL bleibt")"
rm -rf "$TMPDIR"/tmp.*

neu; printf 'conn dv@haus\n\tright=192.0.2.1\n' > "$P/dv/ipsec.conf"; lauf link dv
[ $? = 0 ] && grep -qx 'conn dv@haus' "$D/dvhub-dv.conf" && ok || no "$(zeig "@ im Namen")"
# Ein Dateiname, der beim Öffnen wartet: nicht hängen bleiben.
neu; sed 's/\[\[ -f "\$1" \&\& /[[ /; s/READ_TIMEOUT=.*/READ_TIMEOUT=2/' "$H" > "$T/h.sh"; rm "$P/dv/ipsec.conf"; mkfifo "$P/dv/ipsec.conf"; chown "$U" "$P/dv/ipsec.conf"
timeout 20 bash "$T/h.sh" link dv > "$T/aus" 2>&1; rc=$?; [ $rc != 124 ] && [ $rc != 0 ] && ok || no "hängt an einer Warteschlange (Exit $rc)"
[ "$(ls -A "$TMPDIR")" = t ] && ok || no "Arbeitsordner mit Zugangsdaten liegen gelassen: $(ls -A "$TMPDIR")"
echo "ipsec-link: $n in Ordnung, $fehler Fehler"
[ $fehler = 0 ]
