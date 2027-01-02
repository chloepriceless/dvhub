#!/bin/bash
# update-deb.sh <alt.deb> <ordner-neu> — echtes Update auf der Testbox: letztes Release -> neuer Stand -> Neustart -> Rückweg -> wieder vor.
# Vergleicht jedes Mal Einstellungen, Messwerte, Geräte-ID und VPN-Profile. Ohne Netz, nur künstliche Daten, nur arm64.
# <ordner-neu>: build-deb.sh --channel dev. Box: BoxNamen.Dockerfile als dvhub-rs-box-namen:bookworm.
set -u
R=$(cd "$(dirname "$0")/../.." && pwd); T=$R/packaging/test; ALT=$1 NEU=$2
export DOCKER_HOST=${DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}; . "$R/docker/energylink/test/lib.sh"
C=upd111-deb; W=$(mktemp -d); mkdir -p $W; V=$C-daten; NV=$(cat $NEU/VERSION)
trap '[ "${BEHALTEN:-}" ] || { docker rm -f $C >/dev/null 2>&1; docker volume rm $V >/dev/null 2>&1; rm -rf $W; }' EXIT
docker rm -f $C >/dev/null 2>&1; docker volume rm $V >/dev/null 2>&1
docker run -d --name $C --network none --privileged --cgroupns=private --memory=1g --tmpfs /run --tmpfs /run/lock -v $V:/var/lib/dvhub dvhub-rs-box-namen:bookworm >/dev/null || exit 9
warte 60 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null
docker cp -q $ALT $C:/root/alt.deb; docker cp -q $NEU/dvhub_${NV}_arm64.deb $C:/root/neu.deb
cr() { ex chroot /usr/lib/dvhub "$@"; }
hz() { cr /usr/bin/wget -q -T 5 -O - "http://127.0.0.1:8080$1" 2>/dev/null; }
speichert() { hz /healthz | grep -q '"store":true'; }
ver() { hz /health | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' | head -1; }
psq() { local p; p=$(ex systemctl show -p MainPID --value dvhub); docker exec -i $C nsenter -t $p -m -r chroot . /sbin/su-exec postgres /usr/local/bin/psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub "$@"; }
echo "== 1 altes Paket installieren (echtes Release-Paket)"; s=$(date +%s)
ex dpkg -i /root/alt.deb > $W/i.txt 2>&1 && ok "installiert ($(( $(date +%s)-s )) s)" || { no "install alt"; tail -8 $W/i.txt; }
AV=$(ex dpkg-query -W -f='${Version}' dvhub)   # Version des alten Pakets
warte 90 speichert && ok "$AV läuft mit Datenbank ($(ver))" || { no "$AV ohne Datenbank"; ex journalctl -u dvhub --no-pager | tail -15; exit 1; }
echo "== 2 Kundendaten (künstlich)"
ex systemctl stop dvhub; CF=/var/lib/dvhub/config/config.json; OW=$(ex stat -c '%u:%g' $CF); MO=$(ex stat -c %a $CF); docker cp -q $C:$CF $W/c.json; python3 -I $T/update-daten.py setzen $W/c.json; docker cp -q $W/c.json $C:$CF
ex sh -ec "chown $OW $CF; chmod $MO $CF; mkdir -p /var/lib/dvhub/config/vpn/profiles; printf 'client\nremote 192.0.2.3 1194\n' > /var/lib/dvhub/config/vpn/profiles/alt.ovpn; chown -R $OW /var/lib/dvhub/config/vpn; echo 'DVHUB_KUNDE=bleibt' >> /etc/default/dvhub"
ex systemctl start dvhub; warte 90 speichert && ok "$AV läuft mit Kunden-Config" || no "$AV startet mit Kunden-Config nicht"
psq < $T/update-daten.sql > $W/sql.txt 2>&1; head -5 $W/sql.txt
zaehl() { psq -c "select count(*)||' '||coalesce(md5(string_agg(t::text,'|' order by t::text)),'-') from timeseries_samples t where series_key like 'upd111%'" 2>&1 | tail -1; }
D0=$(zaehl); echo "     Messwerte: $D0"; [ "${D0%% *}" -ge 1000 ] 2>/dev/null && ok "Messwerte angelegt" || no "keine Messwerte"
docker cp -q $C:$CF $W/c-alt.json; ids() { ex sh -c 'cat /var/lib/dvhub/app/appliance-id 2>/dev/null; sha256sum /var/lib/dvhub/config/vpn/profiles/alt.ovpn /etc/default/dvhub' | tr '\n' ' '; }; ID=$(ids)
pruefe() { # <name> <version>
  warte 90 speichert && ok "$1 läuft, Datenbank an" || no "$1 ohne Datenbank"; v=$(ver); case "$v" in "v$2"|"v$2+"*) true;; *) false;; esac && ok "meldet v$2" || no "meldet $(ver), erwartet v$2"
  docker cp -q $C:$CF $W/c-neu.json; python3 -I $T/update-daten.py vergleich $W/c-alt.json $W/c-neu.json > $W/vgl.txt; cat $W/vgl.txt; grep -q "ABWEICHUNGEN 0" $W/vgl.txt && ok "Einstellungen unverändert" || no "Einstellungen geändert (siehe oben)"
  [ "$(zaehl)" = "$D0" ] && ok "Messwerte unverändert" || no "Messwerte: $(zaehl)"; [ "$(ids)" = "$ID" ] && ok "Geräte-ID, OpenVPN-Profil, /etc/default gleich" || no "Geräte-ID/OpenVPN/default geändert"
  [ "$(ex systemctl show -p NRestarts --value dvhub)" = 0 ] && ok "keine Absturz-Neustarts" || no "Neustarts: $(ex systemctl show -p NRestarts --value dvhub)"
  echo "     Meldungen: $(ex journalctl -u dvhub --since "$T0" --no-pager | grep -E ' (WARN|ERROR) |panic|WARNUNG|FEHLER|FATAL' | sed -E 's/^.*\]: //; s/[0-9T:.-]{20,}Z//' | sort | uniq -c | sort -rn | head -8 | cut -c1-230)"; }
schritt() { T0=$(ex date '+%F %T'); s=$(date +%s); ex dpkg "$@" > $W/d.txt 2>&1 && ok "dpkg ok ($(( $(date +%s)-s )) s): $(tail -1 $W/d.txt | cut -c1-120)" || { no "dpkg: $(tail -5 $W/d.txt)"; }; }
APP=$(sed -n 's/^version = "\(.*\)"$/\1/p' $R/Cargo.toml | head -1)
echo "== 3 Update auf $NV"; schritt -i /root/neu.deb; pruefe 1.1.1-dev $APP
[ "$(ex cat /var/lib/dvhub/sicherung-vor-update/VERSION)" = "$AV" ] && ok "Sicherung vor dem Update liegt da ($AV)" || no "keine Sicherung von $AV"
ex systemctl is-active dvhub-netzdateien >/dev/null && ok "neuer Dienst dvhub-netzdateien läuft" || no "dvhub-netzdateien läuft nicht"
ex sh -c 'echo "192.0.2.99 upd111.test" >> /etc/hosts'; sleep 5; P=$(ex systemctl show -p MainPID --value dvhub); ex grep -q upd111.test /proc/$P/root/etc/hosts && ok "neue /etc/hosts kommt im Dienst an" || no "neue /etc/hosts kommt nicht an"
echo "== 4 Neustart des Geräts"; T0=$(ex date '+%F %T'); docker restart -t 90 $C >/dev/null; warte 90 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null; pruefe "nach Neustart" $APP
echo "== 5 Rückweg auf $AV"; schritt -i --force-downgrade /root/alt.deb; pruefe "$AV" "$AV"
echo "== 6 wieder vor"; schritt -i /root/neu.deb; pruefe 1.1.1-dev $APP
ende
