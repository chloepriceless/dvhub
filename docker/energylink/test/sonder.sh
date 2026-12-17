#!/bin/bash
# sonder.sh <image> — Sonderfälle des 1.1-Kombi-Containers ohne Netz (Vorlage test-sonder.sh, Node-Kombi), dazu
# „nur lesend“ in beide Richtungen (mit SYS_PTRACE, nur dafür: die Umgebung von dvhub ist sonst nicht lesbar).
. "$(dirname "$0")/lib.sh"
IMG=$1; C=dvhub-rs-p19-sonder V=dvhub-rs-p19-sonder
start() { docker run -d --name "$C" --network none --memory=476m --memory-swap=476m --cpus="${CPUS:-2}" --restart on-failure -v "$V:/data" "$@" "$IMG" >/dev/null; }
vol() { docker run --rm --network none -v "$V:/data" --entrypoint sh "$IMG" -c "$1"; }
stopp() { docker stop -t 90 "$C" >/dev/null; docker rm "$C" >/dev/null; }
umgebung() { local p; p=$(pidvon "/usr/local/bin/dvhub serve"); [ -n "$p" ] && ex sh -c "tr '\0' '\n' < /proc/$p/environ"; }
gesund() { ex /usr/local/bin/dvhub-healthcheck; }
weg

echo "== V OpenVPN richtet den Tunnel unter --script-security 0 selbst ein (wie dvhub-vpn es startet)"
docker run --rm --network none --cap-add NET_ADMIN --device /dev/net/tun --entrypoint sh "$IMG" -c '
  timeout 5 openvpn --dev tun9 --dev-type tun --proto udp --remote 127.0.0.1 --ifconfig 10.99.0.1 10.99.0.2 --script-security 0 \
    --allow-deprecated-insecure-static-crypto >/tmp/o 2>&1 & sleep 3; ip -br addr show tun9 2>/dev/null | grep -q 10.99.0.1 || { wait; tail -3 /tmp/o; exit 1; }' \
  && ok "Tunnel steht" || no "kein Tunnel"

echo "== A Steuern ist die Vorgabe, nur lesend allein mit DVHUB_READ_ONLY=1"
for w in "" 0 1; do
  weg; start --cap-add SYS_PTRACE ${w:+-e DVHUB_READ_ONLY=$w}; warte 120 health >/dev/null || no "startet nicht (DVHUB_READ_ONLY='$w')"
  E=$(umgebung) || { no "Umgebung von dvhub nicht lesbar ('$w')"; continue; }
  hat=$(echo "$E" | grep -c '^DVHUB_READ_ONLY=1$')
  if [ "$w" = 1 ]; then
    [ "$hat" = 1 ] && docker logs "$C" 2>&1 | grep -q "startet nur lesend" && ok "DVHUB_READ_ONLY=1 → nur lesend" || no "DVHUB_READ_ONLY=1 kommt nicht an"
  else
    [ "$hat" = 0 ] && ! docker logs "$C" 2>&1 | grep -q "startet nur lesend" && ok "DVHUB_READ_ONLY='$w' → steuert" || no "DVHUB_READ_ONLY='$w' → nur lesend"
  fi
  [ "$w" = "" ] && { S2=$(ex cat /data/secrets/db-dvhub); echo "$E" | grep -qF "$S2" && no "DB-Passwort in der Umgebung von dvhub" || ok "DB-Passwort nicht in der Umgebung von dvhub"; unset S2; }
done
weg

echo "== B Profil und Schreibprotokoll"; start; warte 120 health && ok startet || no startet; sleep 5
ex grep -q '"effective": *"winzig"' /data/app/storage-profile.json && ok "Profil winzig" || no "Profil: $(ex cat /data/app/storage-profile.json)"
[ "$(sql -c 'show max_wal_size')" = 128MB ] && ok "max_wal_size 128MB" || no "max_wal_size $(sql -c 'show max_wal_size')"
api GET /api/storage/status | head -c 300 | sed 's/^/     storage\/status: /'; echo

echo "== C Profil von Hand gewählt bleibt, auch wenn die DB neu angelegt wird"; stopp
vol 'printf "{\"version\":1,\"mode\":\"fixed\",\"base\":\"klein\",\"origin\":\"install\",\"effective\":\"klein\"}" > /data/app/storage-profile.json; chown dvhub:dvhub /data/app/storage-profile.json; mv /data/db /data/db.weg'
start; warte 120 health && ok startet || no startet; ex grep -q '"base": *"klein"' /data/app/storage-profile.json && ok "bleibt klein" || no "überschrieben: $(ex cat /data/app/storage-profile.json)"

echo "== D Fremder Inhalt in /data/db wird nicht angefasst, DVhub läuft"; weg; vol 'mkdir -p /data/db && echo wichtig > /data/db/fremd.txt'; start
warte 150 health && ok "DVhub läuft ohne DB" || no "DVhub läuft ohne DB"
[ "$(ex sh -c 'ls /data/db; cat /data/db/fremd.txt' | tr '\n' ' ')" = "fremd.txt wichtig " ] && ok "Inhalt unverändert" || no "Inhalt verändert"

echo "== E Abgebrochene Ersteinrichtung (Reste in db.neu)"; weg; vol 'mkdir -p /data/db.neu/base && echo x > /data/db.neu/PG_VERSION'; start; warte 120 health && ok startet || no startet
warte 30 sh -c "[ \"\$(docker exec $C su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c 'select 1')\" = 1 ]" && ok "DB eingerichtet" || no "DB eingerichtet"
ex test -e /data/db.neu && no "db.neu noch da" || ok "Reste weg"

echo "== F Falsche PostgreSQL-Version: Daten bleiben"; stopp; vol 'echo 16 > /data/db/PG_VERSION'
S1=$(vol 'cd /data/db && find . -type f | sort | xargs md5sum | md5sum'); start; warte 150 health && ok "DVhub läuft ohne DB" || no "DVhub läuft ohne DB"
docker logs "$C" 2>&1 | grep -q "Daten bleiben unver" && ok "klare Meldung" || no "keine klare Meldung"; stopp
[ "$S1" = "$(vol 'cd /data/db && find . -type f | sort | xargs md5sum | md5sum')" ] && ok "alle Dateien gleich" || no "Dateien verändert"

echo "== G DB startet erst später: DVhub muss sie danach nutzen"
vol 'echo 17 > /data/db/PG_VERSION; echo "kaputt = = 1" >> /data/db/postgresql.auto.conf'; start; warte 150 health && ok "DVhub läuft ohne DB" || no "DVhub läuft ohne DB"
ex sh -c 'sed -i "/kaputt/d" /data/db/postgresql.auto.conf'
warte 90 sh -c "[ \"\$(docker exec $C su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c 'select 1')\" = 1 ]" && ok "DB von selbst gestartet" || no "DB nicht von selbst gestartet"
verb() { [ "$(sql -c "select count(*) from pg_stat_activity where usename='dvhub'")" -ge 1 ] && store_ok; }
warte 180 verb && ok "DVhub nutzt die DB wieder" || no "DVhub nutzt die DB NICHT"
echo "     Neustarts: $(docker inspect -f '{{.RestartCount}}' "$C")"; docker logs "$C" 2>&1 | grep "\[energylink\]" | tail -6 | sed 's/^/     /'

echo "== P Ports der Plattform gelten bei jedem Start"; weg; start; warte 120 health >/dev/null; stopp
start -e DVHUB_HTTP_PORT=8090 -e DVHUB_MODBUS_PORT=1502 -e DVHUB_HTTPS_PORT=quatsch; warte 120 gesund && ok "gesund auf neuem Port" || no "nicht gesund"
P=$(ex jq -c '[.httpPort,.modbusListenPort]' /data/config/config.json); [ "$P" = "[8090,1502]" ] && ok "Config $P" || no "Config $P"
ex wget -qO /dev/null http://127.0.0.1:8090/healthz && ! ex wget -qO /dev/null http://127.0.0.1:8080/healthz 2>/dev/null && ok "nur 8090 antwortet" || no "falscher Port"
docker logs "$C" 2>&1 | grep -q "DVHUB_HTTPS_PORT ist kein gültiger Port" && ok "ungültiger Port gemeldet" || no "keine Meldung"; stopp
start; warte 120 gesund && [ "$(ex jq .httpPort /data/config/config.json)" = 8090 ] && ok "ohne Vorgabe bleibt der letzte Port" || no "Port nach Start ohne Vorgabe"

echo "== H Ohne Volume: Warnung"; weg; docker run -d --name "$C" --network none "$IMG" >/dev/null; sleep 4
docker logs "$C" 2>&1 | grep -q "kein Volume" && ok Warnung || no "keine Warnung"

echo "== I Stopp während der Ersteinrichtung"; weg; CPUS=0.3 start; sleep 2; T=$(date +%s); docker stop -t 90 "$C" >/dev/null
echo "     Stopp dauerte $(( $(date +%s) - T ))s, Code $(docker inspect -f '{{.State.ExitCode}}' "$C")"; docker start "$C" >/dev/null
warte 150 health && warte 30 store_ok && ok "danach normaler Start" || no "danach kein normaler Start"

echo "== J Mitgebrachte Config (native 1.0.x, Ports 80/443, alter DB-Zugang) wird angepasst, sonst nichts"; weg
vol 'mkdir -p /data/config && printf "{\"httpPort\":80,\"httpsPort\":443,\"apiToken\":\"kurz\",\"telemetry\":{\"enabled\":true,\"database\":{\"host\":\"/var/run/postgresql\",\"name\":\"dvhub\"}},\"eigenes\":{\"bleibt\":[1,2.5,\"ä\"]}}\n" > /data/config/config.json'
start; warte 120 health && ok "startet mit mitgebrachter Config" || no "startet nicht"; warte 30 store_ok && ok "zeichnet auf" || no "zeichnet nicht auf"
J=$(ex jq -c '{h:.httpPort,s:.httpsPort,t:(.apiToken|length),db:(.telemetry.database|{host,port,name,user,timescaledb,pw:(.password|length)}),e:.eigenes}' /data/config/config.json)
[ "$J" = '{"h":8080,"s":8443,"t":48,"db":{"host":"127.0.0.1","port":5433,"name":"dvhub","user":"dvhub","timescaledb":true,"pw":48},"e":{"bleibt":[1,2.5,"ä"]}}' ] \
  && ok "Ports, Token, DB-Zugang angepasst, Fremdes bleibt" || no "Config: $J"

echo "== K Herstellerprofile: Betreiber-Änderung bleibt, unverändertes altes Profil wird erneuert"; stopp
vol 'cd /data/config/hersteller && echo "{\"eigen\":1}" > victron.json && cp /opt/dvhub/dvhub/hersteller/fronius.json fronius.json && printf " " >> fronius.json && rm -f sungrow.json && ln -s /data/secrets/db-admin sungrow.json'
start; warte 120 health && ok startet || no startet
ex grep -q eigen /data/config/hersteller/victron.json && ex test -f /data/config/hersteller/victron.json.dist && ok "geändertes Profil bleibt, neue Version als .dist" || no "geändertes Profil überschrieben oder kein .dist"
ex test ! -L /data/config/hersteller/sungrow.json && ex cmp -s /data/config/hersteller/sungrow.json /opt/dvhub/dvhub/hersteller/sungrow.json && ok "Verweis durch echtes Profil ersetzt (kein Schreiben durch den Verweis)" || no "Verweis nicht ersetzt"
[ "$(ex stat -c %U /data/secrets/db-admin)" = root ] && [ "$(ex stat -c %s /data/secrets/db-admin)" = 48 ] && ok "Ziel des Verweises unberührt" || no "Ziel des Verweises verändert"
weg; ende
