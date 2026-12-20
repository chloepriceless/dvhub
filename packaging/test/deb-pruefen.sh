#!/bin/bash
# Läuft im Wegwerf-Container (deb.sh).
set -u
n=0; ok() { n=$((n+1)); echo "ok $n $1"; }; rot() { echo "ROT: $1"; exit 1; }
printf '#!/bin/sh\ncase "$1" in is-enabled) cat /dienst.enabled 2>/dev/null; exit 0;; is-active) [ ! -e /dienst.aus ]; exit;; esac\necho "$*" >> /systemctl.log\n' > /usr/bin/systemctl
printf '#!/bin/sh\ncat /docker.ps 2>/dev/null\n' > /usr/bin/docker; chmod +x /usr/bin/systemctl /usr/bin/docker
: > /docker.ps
# Der Bau-Container hat kein systemd: leeres Ersatzpaket, damit die Abhängigkeit des Pakets erfüllt ist.
if [ "$(dpkg-query -W -f='${db:Status-Status}' systemd 2>/dev/null)" != installed ]; then
  mkdir -p /ersatz/DEBIAN
  printf 'Package: systemd\nVersion: 257\nArchitecture: all\nMaintainer: Test <test@example.invalid>\nDescription: Ersatz nur fuer den Test\n' > /ersatz/DEBIAN/control
  dpkg-deb --build /ersatz /ersatz.deb >/dev/null && dpkg -i /ersatz.deb >/dev/null || rot "Ersatzpaket systemd"
fi
cp /repo/dvhub-archive-keyring.gpg /usr/share/keyrings/; chmod -R a+rX /repo /repo-leer
quelle() { echo "deb [signed-by=/usr/share/keyrings/dvhub-archive-keyring.gpg] file:/repo${2:+-$2} $1 main" > /etc/apt/sources.list.d/dvhub.list
  apt-get -o Dir::Etc::sourcelist=/etc/apt/sources.list.d/dvhub.list -o Dir::Etc::sourceparts=- update >/tmp/u 2>&1 && ! grep -qE '^(W|E):' /tmp/u || { cat /tmp/u; rot "apt update $1"; }; }
ver() { dpkg-query -W -f='${db:Status-Status} ${Version}' dvhub 2>/dev/null; }
A1=1.1.0~dev.20261201000000.aaaaaaaa A2=1.1.0~dev.20261202000000.bbbbbbbb
quelle stable leer; apt-cache show dvhub >/dev/null 2>&1 && rot "leerer Kanal bietet Pakete"; ok "leerer Kanal ist gültig"
# Kein zweites DVhub
quelle dev
echo "dvhub-dvhub-1 bikinibottomcapital/dvhub:1.0.12" > /docker.ps
apt-get -y install dvhub >/tmp/i 2>&1 && rot "neben Docker installiert"; grep -q "laeuft hier schon in Docker (dvhub-dvhub-1)" /tmp/i || { cat /tmp/i; rot "Meldung Docker"; }
for i in dvhub-rs-p19-energylink:9e76517a7 spinecoreacr.azurecr.io/local-app-dvhub:1.1.0; do echo "kombi $i" > /docker.ps
  apt-get -y install dvhub >/tmp/i 2>&1 && rot "neben $i installiert"; grep -q "laeuft hier schon in Docker (kombi)" /tmp/i || rot "Meldung $i"; done
[ ! -e /usr/lib/dvhub ] && ok "neben Docker abgelehnt, nichts ausgepackt" || rot "Reste nach Abbruch"
: > /docker.ps; mkdir -p /opt/dvhub/current; apt-get -y install dvhub >/tmp/i 2>&1 && rot "neben install.sh installiert"; ok "neben install.sh abgelehnt"
rm -r /opt/dvhub/current; mkdir -p /var/lib/dvhub; echo 1 > /var/lib/dvhub/license_state.json
apt-get -y install dvhub >/tmp/i 2>&1 && rot "über fremde Daten installiert"; [ -s /var/lib/dvhub/license_state.json ] && ok "fremde Daten unberührt" || rot "fremde Daten weg"
rm -r /var/lib/dvhub
echo "grafana grafana/grafana:11" > /docker.ps
# Installieren, Update, Rückweg
apt-get -y install "dvhub=$A1" >/tmp/i 2>&1 || { cat /tmp/i; rot "Installation"; }
[ "$(ver)" = "installed $A1" ] && grep -q "restart dvhub.service" /systemctl.log && ok "installiert und gestartet" || rot "$(ver)"
! grep -q EMBED /etc/default/dvhub && ok "ohne SmartHub keine Einbettung" || rot "Einbettung an"
mkdir -p /var/lib/dvhub/{config,app,db}; echo alt > /var/lib/dvhub/config/config.json; echo L > /var/lib/dvhub/app/license_state.json; echo D > /var/lib/dvhub/db/PG_VERSION
echo "EIGEN=1" >> /etc/default/dvhub; : > /systemctl.log
# Eingerichtete Datenplatte: Merkdatei (intern) und Mount-Unit muessen jedes Update ueberleben.
echo "id=x" > /var/lib/dvhub/datenplatte.merk; echo "[Mount]" > /etc/systemd/system/var-lib-dvhub-datenplatte.mount
apt-get -y upgrade dvhub >/tmp/i 2>&1 || { cat /tmp/i; rot "Update"; }
[ "$(ver)" = "installed $A2" ] || rot "Update: $(ver)"
[ "$(head -n1 /systemctl.log)" = "stop dvhub.service" ] && ok "Update: erst gestoppt, dann getauscht" || { cat /systemctl.log; rot "Reihenfolge"; }
[ "$(cat /var/lib/dvhub/config/config.json)" = alt ] && [ -e /var/lib/dvhub/db/PG_VERSION ] && grep -q EIGEN=1 /etc/default/dvhub && ok "Update behält Daten und Einstellungen" || rot "Daten"
[ "$(cat /var/lib/dvhub/datenplatte.merk)" = id=x ] && [ -s /etc/systemd/system/var-lib-dvhub-datenplatte.mount ] && [ -x /usr/sbin/dvhub-datenplatte ] && [ -s /usr/lib/systemd/system/dvhub-datenplatte-sync.service ] && ok "Update behält die Datenplatte-Einrichtung, Befehl und Sync-Dienst sind da" || rot "Datenplatte nach Update"
S=/var/lib/dvhub/sicherung-vor-update; [ "$(cat $S/VERSION)" = "$A1" ] && [ -s $S/config/config.json ] && [ -s $S/app/license_state.json ] && [ ! -e $S/db ] && [ "$(stat -c %a $S)" = 700 ] && ok "Sicherung vor dem Update" || rot "Sicherung"
apt-get -y --allow-downgrades install "dvhub=$A1" >/tmp/i 2>&1 && [ "$(ver)" = "installed $A1" ] && [ "$(cat /var/lib/dvhub/config/config.json)" = alt ] && ok "Rückweg auf die alte Version" || { cat /tmp/i; rot "Rückweg"; }
# Sicherung scheitert: Update muss abbrechen.
mv /usr/bin/cp /usr/bin/cp.echt; printf '#!/bin/sh\nexit 1\n' > /usr/bin/cp; chmod +x /usr/bin/cp; : > /systemctl.log
apt-get -y install "dvhub=$A2" >/tmp/i 2>&1 && rot "Update ohne Sicherung"; [ "$(tail -n1 /systemctl.log)" = "start dvhub.service" ] && [ "$(ver)" = "installed $A1" ] && ok "abgebrochenes Update: alte Version läuft weiter" || { cat /tmp/i /systemctl.log; rot "abgebrochenes Update"; }
mv /usr/bin/cp.echt /usr/bin/cp
# Zu wenig Platz auf der Systemplatte: preinst bricht mit klarer Meldung ab, bevor etwas ausgepackt wird.
printf '#!/bin/sh\necho "Dateisystem 1024-Blöcke Benutzt Verfügbar Kapazität Eingehängt auf"; echo "x 100000 99000 1000 99%% /usr/lib"\n' > /usr/bin/df.fake; mv /usr/bin/df /usr/bin/df.echt; mv /usr/bin/df.fake /usr/bin/df; chmod +x /usr/bin/df; : > /systemctl.log
apt-get -y install "dvhub=$A2" >/tmp/i 2>&1 && rot "Update bei vollem Datentraeger"
grep -q "Zu wenig freier Platz auf der Systemplatte: 0 MB frei, gebraucht werden etwa" /tmp/i && [ "$(tail -n1 /systemctl.log)" = "start dvhub.service" ] && [ "$(ver)" = "installed $A1" ] && ok "zu wenig Platz: Abbruch mit klarer Meldung, alte Version läuft weiter" || { cat /tmp/i /systemctl.log; rot "Platzprüfung"; }
mv -f /usr/bin/df.echt /usr/bin/df
# ARMv6 (Pi Zero v1, Pi 1): dpkg meldet armhf, das Programm braucht aber ARMv7 – preinst lehnt mit klarer Meldung ab.
mv /usr/bin/uname /usr/bin/uname.echt; printf '#!/bin/sh\n[ "$1" = -m ] && { echo armv6l; exit 0; }\nexec /usr/bin/uname.echt "$@"\n' > /usr/bin/uname; chmod +x /usr/bin/uname; : > /systemctl.log
apt-get -y install "dvhub=$A2" >/tmp/i 2>&1 && rot "Update auf ARMv6"
grep -q "ARMv6-Prozessor" /tmp/i && [ "$(ver)" = "installed $A1" ] && ok "ARMv6: Abbruch mit klarer Meldung, alte Version bleibt" || { cat /tmp/i; rot "ARMv6-Prüfung"; }
mv -f /usr/bin/uname.echt /usr/bin/uname
# Dienst aus, DVhub läuft inzwischen in Docker: Update abgelehnt, der alte Dienst bleibt aus.
echo "kombi bikinibottomcapital/dvhub:1.1.0" > /docker.ps; : > /dienst.aus; : > /systemctl.log
apt-get -y install "dvhub=$A2" >/tmp/i 2>&1 && rot "Update neben Docker"
! grep -qE "^(re)?start" /systemctl.log && [ "$(ver)" = "installed $A1" ] && ok "Update neben Docker abgelehnt, kein zweites DVhub gestartet" || { cat /tmp/i /systemctl.log; rot "zweites DVhub"; }
: > /docker.ps
# Absichtlich abgeschalteter Dienst bleibt nach dem Update aus; alte Reste der Sicherung stören nicht.
echo disabled > /dienst.enabled; : > /systemctl.log; mkdir -p /var/lib/dvhub/sicherung-vor-update.neu/config; echo R > /var/lib/dvhub/sicherung-vor-update.neu/config/rest
apt-get -y install "dvhub=$A2" >/tmp/i 2>&1; ! grep -qE "^(enable|restart|start)" /systemctl.log && [ "$(ver)" = "installed $A2" ] && ok "abgeschalteter Dienst bleibt aus" || { cat /tmp/i /systemctl.log; rot "abgeschalteter Dienst"; }
[ ! -e /var/lib/dvhub/sicherung-vor-update/config/rest ] && ok "Sicherung ohne alte Reste" || rot "alte Reste in der Sicherung"
rm /dienst.enabled /dienst.aus; [ "$(stat -c %a /etc/default/dvhub)" = 600 ] && ok "Einstellungen nur für root lesbar" || rot "Rechte /etc/default/dvhub"
quelle stable; apt-cache policy dvhub | grep -q "Candidate: 1.1.0$" && ! apt-cache madison dvhub | grep -q 'dev\..*repo' && ok "stable bietet nur 1.1.0" || { apt-cache policy dvhub; rot "stable"; }
apt-get -y upgrade dvhub >/tmp/i 2>&1; [ "$(ver)" = "installed 1.1.0" ] && ok "dev geht auf das fertige 1.1.0 über" || rot "$(ver)"
# Entfernen und Neuinstallation
dpkg --remove dvhub >/dev/null 2>&1; [ -s /var/lib/dvhub/config/config.json ] && [ ! -e /usr/lib/dvhub ] && grep -q "disable --now dvhub.service" /systemctl.log && ok "Entfernen behält die Daten" || rot "Entfernen"
mkdir -p /opt/smarthub; mv /etc/default/dvhub /tmp/; apt-get -y install dvhub >/tmp/i 2>&1; [ "$(cat /var/lib/dvhub/config/config.json)" = alt ] && grep -q "^DVHUB_EMBED_SAME_HOST=1" /etc/default/dvhub && ok "Neuinstallation macht weiter, im SmartHub einbettbar" || { cat /tmp/i; rot "Neuinstallation"; }
dpkg --remove dvhub >/dev/null 2>&1; mkdir -p /opt/dvhub/current; dpkg --purge dvhub >/dev/null 2>&1; [ -s /var/lib/dvhub/config/config.json ] && ok "Purge lässt Daten eines DVhub aus install.sh stehen" || rot "Purge löscht fremde Daten"
rm -r /opt/dvhub/current; apt-get -y install dvhub >/tmp/i 2>&1 || { cat /tmp/i; rot "Installation nach Purge"; }
dpkg --purge dvhub >/dev/null 2>&1; [ ! -e /var/lib/dvhub ] && [ ! -e /etc/default/dvhub ] && ok "Purge räumt alles weg" || rot "Purge"
# Datenplatte schon vor der ersten Datenbank vorgeben: scheitert das (hier: Geraet gibt es nicht), geht die Installation trotzdem durch.
mkdir -p /etc/default; printf "DVHUB_DATENPLATTE=/dev/gibt-es-nicht\nDVHUB_DATENPLATTE_LOESCHEN=/dev/gibt-es-nicht\n" > /etc/default/dvhub
apt-get -y install dvhub >/tmp/i 2>&1 || { cat /tmp/i; rot "Installation mit Vorgabe"; }
grep -q "Datenplatte /dev/gibt-es-nicht nicht eingerichtet" /tmp/i && grep -q "kein Datentraeger" /tmp/i && [ ! -e /var/lib/dvhub/datenplatte.merk ] && ok "Vorgabe in /etc/default/dvhub wird versucht, Fehlschlag stoppt die Installation nicht" || { cat /tmp/i; rot "Vorgabe"; }
grep -q "^DVHUB_DATENPLATTE=" /etc/default/dvhub && ! grep -q "^DVHUB_DATENPLATTE_LOESCHEN=" /etc/default/dvhub && ok "Erlaubnis zum Löschen gilt nur einmal" || rot "Erlaubnis zum Löschen bleibt stehen"
dpkg --purge dvhub >/dev/null 2>&1
echo "ERGEBNIS deb.sh: $n Prüfungen OK"
