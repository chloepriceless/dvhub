#!/bin/bash
# update-nativ.sh <altes-paket.tar.gz> <ordner-neu> <wegwerf-schlüssel> — echtes Update auf der Testbox: letztes Release -> neuer Stand -> Neustart -> Rückweg -> wieder vor.
# Vergleicht jedes Mal Einstellungen, Messwerte, Geräte-ID und VPN-Profile. Ohne Netz, nur künstliche Daten, nur arm64.
# <ordner-neu>: build-release.sh --channel dev --arch arm64 --key <schlüssel> --allowed-signers <Zeile zum Schlüssel>.
# Box: BoxFrisch.Dockerfile als dvhub-rs-p19-boxfrisch:2.
set -u
R=$(cd "$(dirname "$0")/../.." && pwd); T=$R/packaging/test; ALT=$1 NEU=$2 KEY=$3
export DOCKER_HOST=${DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}; . "$R/docker/energylink/test/lib.sh"
C=upd111-nativ; RV=$(cat $NEU/VERSION); W=$(mktemp -d); mkdir -p $W/pub/channels $W/pub/p
trap '[ "${BEHALTEN:-}" ] || { docker rm -f $C $C-quelle >/dev/null 2>&1; rm -rf $W; }' EXIT
NEUP=$NEU/dvhub-$RV-arm64.tar.gz
sig() { rm -f "$1.sig"; ssh-keygen -q -Y sign -f $KEY -n "$2" "$1" 2>/dev/null; }
cp $ALT $W/alt.tar.gz; sig $W/alt.tar.gz dvhub-release; cp $NEUP $W/pub/p/; sig $W/pub/p/${NEUP##*/} dvhub-release-dev
python3 -I - $W/pub $RV <<'PY'
import hashlib,json,sys
pub,v=sys.argv[1:]; f=f"dvhub-{v}-arm64.tar.gz"; b=open(f"{pub}/p/{f}","rb").read()
json.dump({"format":1,"channel":"dev","latest":v,"releases":[{"version":v,"tag":None,"git_sha":"0"*40,"date":"2026-12-22T00:00:00Z","node_engine":"","changes":[],
 "artifacts":{"arm64":{"url":f"../p/{f}","sha256":hashlib.sha256(b).hexdigest(),"size":len(b),"sig":f"../p/{f}.sig"}}}]},open(f"{pub}/channels/index-dev-v2.json","w"),indent=2)
PY
sig $W/pub/channels/index-dev-v2.json dvhub-release-index-dev
tar -xzOf $ALT install.sh > $W/install.sh 2>/dev/null || tar -xzOf $ALT ./install.sh > $W/install.sh
docker rm -f $C $C-quelle >/dev/null 2>&1
docker run -d --name $C --network none --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock --memory=1g dvhub-rs-p19-boxfrisch:2 >/dev/null || exit 9
warte 60 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null
for f in alt.tar.gz alt.tar.gz.sig install.sh; do docker cp -q $W/$f $C:/root/$f; done; echo "dvhub-release namespaces=\"dvhub-release,dvhub-release-index,dvhub-release-dev,dvhub-release-index-dev\" $(cat $KEY.pub)" > $W/allowed_signers; docker cp -q $W/allowed_signers $C:/root/allowed_signers
hz() { ex bash -c "exec 3<>/dev/tcp/127.0.0.1/8080 || exit 1; printf 'GET $1 HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n' >&3; timeout 5 cat <&3" 2>/dev/null; }
speichert() { hz /healthz | grep -q '"store":true'; }
ver() { hz /health | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' | head -1; }
psq() { ex runuser -u postgres -- psql -XAtq -d dvhub "$@"; }
akt() { ex readlink /opt/dvhub/current; }
echo "== 1 1.1.0 installieren (echtes Release-Paket)"
ex bash /root/install.sh /root/alt.tar.gz --kanal stable --allowed-signers /root/allowed_signers > $W/i.txt 2>&1 && ok "1.1.0 installiert" || { no "install 1.1.0"; tail -15 $W/i.txt; exit 1; }
warte 60 speichert && ok "1.1.0 läuft mit Datenbank ($(ver))" || no "1.1.0 ohne Datenbank"
echo "== 2 Kundendaten anlegen (künstlich)"
ex systemctl stop dvhub; docker cp -q $C:/etc/dvhub/config.json $W/c.json; python3 -I $T/update-daten.py setzen $W/c.json; docker cp -q $W/c.json $C:/etc/dvhub/config.json
ex bash -ec '
  P=/etc/dvhub/vpn/profiles; mkdir -p $P/gut $P/boese /etc/ipsec.d
  printf "conn gut\n\tleft=%%defaultroute\n\tright=192.0.2.1\n\tleftid=anlage-test\n\tauto=add\n" > $P/gut/ipsec.conf; printf ": PSK \"NUR-TEST\"\n" > $P/gut/ipsec.secrets
  printf "conn boese\n\tright=192.0.2.2\n\tleftupdown=/tmp/x\n" > $P/boese/ipsec.conf; printf ": PSK \"NUR-TEST2\"\n" > $P/boese/ipsec.secrets
  printf "client\nremote 192.0.2.3 1194\n" > $P/alt.ovpn
  for n in gut boese; do ln -s $P/$n/ipsec.conf /etc/ipsec.d/dvhub-$n.conf; ln -s $P/$n/ipsec.secrets /etc/ipsec.d/dvhub-$n.secrets; done
  chown -R dvhub:dvhub /etc/dvhub; chmod 600 /etc/dvhub/config.json $P/*/* $P/alt.ovpn
  f=$(ls /etc/dvhub/hersteller/victron*.json | head -1); sed -i "1s/{/{ \"_kunde\": \"eigene Anpassung\",/" $f; echo $f > /root/profil; echo "# eigene Regel" >> /etc/sudoers.d/dvhub-service-actions
  cp /root/allowed_signers /etc/dvhub-release/allowed_signers
  printf "base_url=http://127.0.0.1:31980\nhealth_timeout_s=120\npost_update_timeout_s=60\n" > /etc/dvhub-release/release.conf'
ex systemctl start dvhub; warte 60 speichert && ok "1.1.0 läuft mit Kunden-Config" || no "1.1.0 startet mit Kunden-Config nicht"
SP=$(psq -c "select string_agg(column_name||':'||data_type||':'||is_nullable,' ' order by ordinal_position) from information_schema.columns where table_name='timeseries_samples'"); echo "     Spalten: $SP"
psq -c "select tablename from pg_tables where schemaname='public' order by 1" > $W/tab-alt.txt
docker exec -i $C runuser -u postgres -- psql -XAtq -d dvhub < $T/update-daten.sql > $W/sql.txt 2>&1; cat $W/sql.txt | head -5
zaehl() { psq -c "select count(*)||' '||coalesce(md5(string_agg(t::text,'|' order by t::text)),'-') from timeseries_samples t where series_key like 'upd111%'"; }
D0=$(zaehl); echo "     Messwerte: $D0"; [ "${D0%% *}" -ge 1000 ] 2>/dev/null && ok "Messwerte angelegt" || no "keine Messwerte"
docker cp -q $C:/etc/dvhub/config.json $W/c-alt.json; ID=$(ex cat /var/lib/dvhub/appliance-id 2>/dev/null); SU=$(ex sha256sum /etc/sudoers.d/dvhub-service-actions | cut -c1-16); SK=$(ex sha256sum /var/lib/dvhub/support/relay_id_ed25519 | cut -c1-16)
docker run -d --name $C-quelle --network container:$C --entrypoint sleep ${QUELLE_IMAGE:-dvhub-rs-builder:m1} infinity >/dev/null || no "Quelle"; docker cp -q $W/pub $C-quelle:/pub; quelle() { docker exec -d $C-quelle python3 -m http.server 31980 --bind 127.0.0.1 --directory /pub; }; quelle; sleep 1
L=/usr/local/libexec; dv() { ex runuser -u dvhub -- sudo -n $L/dvhub-release "$@"; }
job() { dv "$@" > $W/start.json 2>&1 || { tail -3 $W/start.json; return 1; }; local st i; sleep 2
  for i in $(seq 200); do st=$(dv status 2>/dev/null | tr -d '\n'); case "$st" in *'"running":false'*) case "$st" in *'"state": "running"'*|*'"state": "queued"'*) ;; *) break;; esac;; esac; sleep 1; done
  echo "     Auftrag: $(printf '%s' "$st" | sed -n 's/.*"state": "\([a-z_]*\)".*"message": "\([^"]*\)".*/\1 — \2/p' | head -c 200)"; case "$st" in *'"state": "ok"'*) return 0;; *) return 1;; esac; }
pruefe() { # <version> <ordner>
  warte 60 speichert && ok "$1 läuft, Datenbank an" || no "$1 ohne Datenbank"
  v=$(ver); case "$v" in "v$2"|"v$2+"*) true;; *) false;; esac && ok "meldet v$2" || no "meldet $(ver), erwartet v$2"; [ "$(akt)" = "releases/$2" ] && ok "current stimmt" || no "current $(akt)"
  docker cp -q $C:/etc/dvhub/config.json $W/c-neu.json; python3 -I $T/update-daten.py vergleich $W/c-alt.json $W/c-neu.json > $W/vgl.txt; cat $W/vgl.txt; grep -q "ABWEICHUNGEN 0" $W/vgl.txt && ok "Einstellungen unverändert" || no "Einstellungen geändert (siehe oben)"
  [ "$(zaehl)" = "$D0" ] && ok "Messwerte unverändert" || no "Messwerte: $(zaehl)"
  [ "$(ex cat /var/lib/dvhub/appliance-id 2>/dev/null)" = "$ID" ] && ok "Geräte-ID gleich" || no "Geräte-ID geändert"
  [ "$(ex sha256sum /etc/sudoers.d/dvhub-service-actions | cut -c1-16)" = "$SU" ] && ok "sudo-Regeln unverändert" || no "sudo-Regeln geändert"
  [ "$(ex sha256sum /var/lib/dvhub/support/relay_id_ed25519 | cut -c1-16)" = "$SK" ] && ok "Support-Schlüssel gleich" || no "Support-Schlüssel anders"
  ex sh -c 'grep -q "eigene Anpassung" $(cat /root/profil)' && ok "eigenes Herstellerprofil bleibt" || no "eigenes Herstellerprofil überschrieben"
  ex cmp -s /etc/dvhub/vpn/profiles/alt.ovpn - </dev/null; [ "$(ex stat -c '%U %a' /etc/dvhub/vpn/profiles/alt.ovpn)" = "dvhub 600" ] && ok "OpenVPN-Profil da" || no "OpenVPN-Profil"
  [ "$(ex systemctl show -p NRestarts --value dvhub)" = 0 ] && ok "keine Absturz-Neustarts" || no "Neustarts: $(ex systemctl show -p NRestarts --value dvhub)"
  echo "     Meldungen: $(ex journalctl -u dvhub --since "$T0" --no-pager | grep -E ' (WARN|ERROR) |panic|WARNUNG|FEHLER' | sed -E 's/^.*dvhub[^:]*: //; s/[0-9T:.-]{20,}Z//' | sort | uniq -c | sort -rn | head -8 | cut -c1-230)"; }
vpn() { ex sh -c 'cd /etc/ipsec.d; stat -c "     %N %U:%G %a" dvhub-* 2>/dev/null'; }
echo "== 3 Update über den Weg der Oberfläche"; vpn; T0=$(ex date '+%F %T'); s=$(date +%s)
dv check dev > $W/chk.json 2>&1; grep -q '"updateAvailable":true' $W/chk.json && ok "Update gefunden" || no "check: $(head -c 300 $W/chk.json)"
job install latest dev && ok "Update-Auftrag ok ($(( $(date +%s)-s )) s)" || no "Update-Auftrag"; pruefe 1.1.1-dev $RV
echo "== 4 VPN-Umstellung"; vpn
for e in conf secrets; do [ "$(ex stat -c '%F %U %a' /etc/ipsec.d/dvhub-gut.$e 2>/dev/null)" = "regular file root 600" ] && [ "$(ex sh -c "grep -v '^#' /etc/ipsec.d/dvhub-gut.$e | tr -d '\"'")" = "$(ex sh -c "tr -d '\"' < /etc/dvhub/vpn/profiles/gut/ipsec.$e")" ] && ok "gut.$e: root-eigene Kopie, Inhalt gleich" || no "gut.$e: $(ex stat -c '%F %U %a' /etc/ipsec.d/dvhub-gut.$e 2>&1)"; done
ex sh -c '! ls /etc/ipsec.d/dvhub-boese.* 2>/dev/null' >/dev/null && ok "Profil mit Skriptaufruf entfernt" || no "boese liegt noch da"
ex journalctl --since "$T0" --no-pager | grep -E "ipsec-link" | sed 's/^.*post-update/post-update/' | sort -u | cut -c1-220 | sed 's/^/     /' | head -6
echo "== 5 Neustart der Box"; T0=$(ex date '+%F %T'); docker restart -t 60 $C >/dev/null; docker restart -t 1 $C-quelle >/dev/null; quelle; warte 90 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null; pruefe "nach Box-Neustart" $RV
echo "== 6 Rückweg auf 1.1.0"; T0=$(ex date '+%F %T'); job rollback && ok "Rückweg-Auftrag ok" || no "Rückweg-Auftrag"; pruefe 1.1.0 1.1.0; vpn
echo "== 7 wieder vor"; T0=$(ex date '+%F %T'); job install latest dev && ok "zweites Update ok" || no "zweites Update"; pruefe 1.1.1-dev $RV; vpn
ende
