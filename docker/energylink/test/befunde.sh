#!/bin/bash
# befunde.sh <image> [start-skript] — Nachweise zur Codex-Runde 14.12.2026 (voll-1.1/19-pakete.md) am Kombi-Container,
# ohne Netz. [start-skript]: anderes dvhub-energylink.sh über das im Image legen (Gegenprobe alt/neu ohne Neubau).
. "$(dirname "$0")/lib.sh"
HIER=$(cd "$(dirname "$0")/.." && pwd)
IMG=$1; SKRIPT=${2:-}; C=${NAME:-dvhub-rs-v-pakete-bef} V=${NAME:-dvhub-rs-v-pakete-bef}
M=(); [ -z "$SKRIPT" ] || M=(-v "$(cd "$(dirname "$SKRIPT")" && pwd)/$(basename "$SKRIPT"):/usr/local/bin/dvhub-energylink:ro")
start() { docker run -d --name "$C" --network none --memory=476m --memory-swap=476m --cpus=2 --restart on-failure -v "$V:/data" ${M[@]+"${M[@]}"} "$@" "$IMG" >/dev/null; }
vol() { docker run --rm --network none -v "$V:/data" --entrypoint sh "$IMG" -c "$1"; }
pgmain() { ex sh -c 'for p in /proc/[0-9]*; do case "$(tr "\0" " " < $p/cmdline 2>/dev/null)" in "postgres -D"*) basename $p;; esac; done | sort -n | head -1'; }
D=${TMPDIR:-/tmp}/bef-$$.dump; trap 'rm -f "$D"; weg' EXIT
weg
NUR=${NUR:-12345}; soll() { case "$NUR" in *"$1"*) return 0;; esac; return 1; }

if soll 1; then
echo "== 1 Compose reicht DVHUB_READ_ONLY durch"
ro() { env $1 DVHUB_ENERGYLINK_IMAGE=x docker compose -f "$HIER/compose.yml" config --format json | jq -r '.services.dvhub.environment.DVHUB_READ_ONLY // "fehlt"'; }
[ "$(ro DVHUB_READ_ONLY=1)" = 1 ] && ok "DVHUB_READ_ONLY=1 kommt im Container an" || no "DVHUB_READ_ONLY=1 geht verloren ($(ro DVHUB_READ_ONLY=1))"
[ "$(ro A=b)" != 1 ] && ok "ohne Schalter steuert der Container" || no "ohne Schalter nur lesend"

fi; if soll 2 || soll 3; then
echo "== 2 Sicherung aus der Oberfläche"
start; warte 120 store_ok || no "startet nicht mit Aufzeichnung"
sql -c 'create table bef_marke as select 4711 as x; alter table bef_marke owner to dvhub' >/dev/null
api GET /api/db/backup > "$D" 2>/dev/null; n=$(wc -c < "$D"); n=$((n))
[ "$(head -c 5 "$D")" = PGDMP ] && [ "$n" -gt 10000 ] && ok "GET /api/db/backup liefert ein pg_dump ($n Bytes)" || no "keine Sicherung ($n Bytes)"
sql -c 'drop table bef_marke' >/dev/null; docker exec -i "$C" sh -c 'cat > /tmp/bef.dump' < "$D"
# busybox-wget schneidet Binärdaten am ersten Nullbyte ab → HTTP von Hand.
r=$(ex sh -c 'T=$(jq -r .apiToken /data/config/config.json); { printf "POST /api/db/restore HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Bearer $T\r\nContent-Type: application/octet-stream\r\nContent-Length: $(stat -c %s /tmp/bef.dump)\r\n\r\n"; cat /tmp/bef.dump; sleep 30; } | nc 127.0.0.1 8080 | tail -1; rm -f /tmp/bef.dump')
[ "$(sql -c 'select x from bef_marke' 2>/dev/null)" = 4711 ] && ok "POST /api/db/restore spielt sie zurück" || no "Rückspielen: $(echo "$r" | head -c 400)"
warte 60 store_ok && ok "zeichnet danach weiter auf" || no "Aufzeichnung nach dem Rückspielen aus"

fi; if soll 3; then
echo "== 3 Temporäre Config und Speicherprofil: root schreibt durch keinen Verweis"
[ "$(ex stat -c '%a %U' /data/config/config.json)" = "600 dvhub" ] && ok "Config 0600 dvhub" || no "Config $(ex stat -c '%a %U' /data/config/config.json)"
docker stop -t 90 "$C" >/dev/null; docker rm "$C" >/dev/null
# Alle PIDs, die das Skript haben kann, vorab belegen; Token zu kurz → die Config muss neu geschrieben werden.
vol 'echo opfer > /data/secrets/opfer; chmod 600 /data/secrets/opfer; cd /data/config; for i in $(seq 1 400); do ln -s /data/secrets/opfer config.json.neu-$i; done
  rm -rf /data/db /data/app/storage-profile.json; ln -s /data/secrets/opfer /data/app/storage-profile.json.neu
  jq ".apiToken=\"kurz\"" config.json > c && cat c > config.json && rm c; chown -h dvhub:dvhub config.json.neu-* /data/app/storage-profile.json.neu'
start; warte 120 health || no "startet nicht"
[ "$(ex cat /data/secrets/opfer)" = opfer ] && [ "$(ex stat -c '%U %a' /data/secrets/opfer)" = "root 600" ] && ok "fremde Datei unberührt" || no "fremde Datei verändert ($(ex stat -c '%U %a %s' /data/secrets/opfer))"
[ "$(ex jq -r '.apiToken | length' /data/config/config.json)" = 48 ] && ex test ! -L /data/config/config.json && ok "Config trotzdem nachgezogen" || no "Config nicht nachgezogen"
ex grep -q winzig /data/app/storage-profile.json && ok "Speicherprofil angelegt" || no "Speicherprofil fehlt"
ex sh -c 'ls -A /data/config' | grep -q '^\.config' && no "temporäre Datei liegt noch da" || ok "keine temporäre Datei übrig"

fi; if soll 4; then
echo "== 4 Erweiterung lässt sich nicht anlegen: keine Schreibschleife"
weg; start; warte 120 store_ok || no "startet nicht"; docker stop -t 90 "$C" >/dev/null; docker rm "$C" >/dev/null
# Die Erweiterung fehlt in der Datenbank und ihre Steuerdatei ist unlesbar → CREATE EXTENSION scheitert dauerhaft.
docker run -d --name "$C" --network none --memory=476m --cpus=2 -v "$V:/data" ${M[@]+"${M[@]}"} --entrypoint sh "$IMG" -c '
  mv /usr/local/share/postgresql/extension/timescaledb.control /root/ 2>/dev/null
  [ -e /data/ohne ] || { touch /data/ohne; echo "drop extension if exists timescaledb cascade;" | su-exec postgres postgres --single -D /data/db -c shared_preload_libraries=timescaledb dvhub >/dev/null 2>&1; }
  exec /sbin/tini -s -- /usr/local/bin/dvhub-energylink' >/dev/null
warte 150 health || no "DVhub läuft nicht ohne Erweiterung"
zeit() { ex su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d postgres -c "select xmin::text from pg_authid where rolname='dvhub'"; }
x0=$(zeit); n0=$(docker logs "$C" 2>&1 | grep -c 'extension "timescaledb" is not available'); sleep 45; x1=$(zeit); n1=$(docker logs "$C" 2>&1 | grep -c 'extension "timescaledb" is not available')
[ -n "$x0" ] && [ "$x0" = "$x1" ] && ok "Passwörter in 45 s nicht neu geschrieben" || no "Rolle neu geschrieben ($x0 → $x1)"
[ $((n1 - n0)) -le 8 ] && ok "Versuche mit wachsendem Abstand ($((n1 - n0)) Meldungen in 45 s)" || no "$((n1 - n0)) Meldungen in 45 s"
ex mv /root/timescaledb.control /usr/local/share/postgresql/extension/; warte 200 sh -c "docker logs $C 2>&1 | grep -q 'Datenbank wieder bereit'" && ok "nach Behebung von selbst bereit" || no "bleibt aus"

fi; if soll 5; then
echo "== 5 Datenbank fällt während der Einrichtung aus: Aufzeichnung kommt wieder"
weg; start; warte 120 store_ok || no "startet nicht"
# Nach einem Neustart startet DVhub 12 s später (Attrappe). Bis dahin sperrt der Test alle Tabellen: die Einrichtung
# bleibt hängen, und genau dann stirbt PostgreSQL.
ex sh -c 'mv /usr/local/bin/dvhub /usr/local/bin/dvhub.echt; printf "#!/bin/sh\n[ \$# -gt 0 ] || sleep 12\nexec /usr/local/bin/dvhub.echt \"\$@\"\n" > /usr/local/bin/dvhub; chmod 755 /usr/local/bin/dvhub'
docker restart -t 90 "$C" >/dev/null
warte 60 sh -c "docker logs --since 20s $C 2>&1 | grep -q 'Datenbank bereit'"
docker exec -d "$C" su-exec postgres psql -Xq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c "do \$\$ declare t regclass; begin for t in select c.oid::regclass from pg_class c where c.relnamespace='public'::regnamespace and c.relkind in ('r','p') loop execute 'lock table '||t||' in access exclusive mode'; end loop; perform pg_sleep(600); end \$\$"
sleep 25
store_ok && no "Vorbereitung: Einrichtung war schon fertig, Fall trifft nicht"
ex sh -c "kill -9 $(pgmain)"; sleep 5
warte 400 store_ok && ok "zeichnet nach dem Datenbankausfall wieder auf" || no "Aufzeichnung bleibt aus"
docker logs "$C" 2>&1 | grep '\[energylink\]' | tail -8 | sed 's/^/     /'
fi
ende
