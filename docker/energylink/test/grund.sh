#!/bin/bash
# grund.sh <image> [mb] — Grundprüfung des 1.1-Kombi-Containers ohne Netz (Vorlage test-grund.sh, Node-Kombi):
# Erststart, Ports, Nutzer, Rechte, Geheimnisse, nur lesend, Ausfall DB/DVhub, Stopp-Reihenfolge, Update, Stromausfall.
. "$(dirname "$0")/lib.sh"
IMG=$1 MB=${2:-476}; C=dvhub-rs-p19-grund V=dvhub-rs-p19-grund
weg
start() { docker run -d --name "$C" --network none --memory="${MB}m" --memory-swap="${MB}m" --cpus=2 --pids-limit=200 \
  --restart on-failure -v "$V:/data" "$@" "$IMG" >/dev/null; }
echo "== Image $(docker image inspect -f '{{.Id}}' "$IMG") Limit ${MB} MB"
start || exit 9
echo "== 1 Erststart"
if warte 180 health; then ok "DVhub antwortet"; else no "DVhub antwortet"; docker logs "$C" 2>&1 | tail -40; weg; ende; exit 1; fi
warte 60 store_ok && ok "DVhub zeichnet auf (store:true)" || no "DVhub zeichnet auf"
warte 60 sh -c "[ \"\$(docker exec $C su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c 'select count(*) from timescaledb_information.hypertables')\" -ge 1 ]" \
  && ok "Hypertables angelegt" || no "Hypertables angelegt"
echo "     Hypertables=$(sql -c "select count(*) from timescaledb_information.hypertables") Tabellen=$(sql -c "select count(*) from pg_tables where schemaname in ('public','shared')") Ext=$(sql -c "select extversion from pg_extension where extname='timescaledb'")"
[ "$(sql -c "select rolsuper from pg_roles where rolname='dvhub'")" = f ] && ok "Rolle dvhub ist kein Superuser" || no "Rolle dvhub ist Superuser"
echo "== Lauschende Ports"; P=$(ports); echo "     $(echo "$P" | tr '\n' ' ')"
echo "$P" | grep -q '^0\.0\.0\.0:8080$' && ok "Weboberfläche auf 8080" || no "Weboberfläche fehlt auf 8080"
fremd=$(echo "$P" | grep -v '^0\.0\.0\.0:8080$' | grep -v '^127\.0\.0\.1:' | grep -v '^\[0000000000000000FFFF00000100007F\]' || true)
[ -z "$fremd" ] && ok "alles außer 8080 nur auf 127.0.0.1" || no "offen nach außen: $fremd"
echo "== Prozesse (Nutzer, oom, RSS, Befehl)"
ex sh -c 'for p in /proc/[0-9]*; do c=$(tr "\0" " " < $p/cmdline 2>/dev/null | cut -c1-60); [ -n "$c" ] && echo "$(stat -c %U $p) oom=$(cat $p/oom_score_adj) rss=$(($(awk "/VmRSS/{print \$2}" $p/status)/1024))MB $c"; done' 2>/dev/null | sort | grep -v 'sh -c for' | sed 's/^/     /'
for x in "/usr/local/bin/dvhub serve:dvhub" "postgres -D:postgres"; do P1=$(pidvon "${x%%:*}"); U=$(ex stat -c %U "/proc/$P1" 2>/dev/null)
  [ "$U" = "${x##*:}" ] && ok "${x%%:*} läuft als $U" || no "${x%%:*} läuft als '$U' statt ${x##*:}"; done
A=$(pidvon "/usr/local/bin/dvhub serve")
root=$(ex sh -c 'for p in /proc/[0-9]*; do [ "$(stat -c %u $p)" = 0 ] && tr "\0" " " < $p/cmdline; echo; done' 2>/dev/null | grep -vE '^$|^/sbin/tini|^/bin/bash /usr/local/bin/dvhub-energylink|^sleep |^sh -c for' || true)
[ -z "$root" ] && ok "kein weiterer Prozess als root" || no "als root: $root"
echo "== Steuern wie 1.0.x"
docker logs "$C" 2>&1 | grep -q "nur lesend" && no "startet nur lesend" || ok "startet nicht im Lese-Modus"
echo "     (Umgebung von dvhub ist ohne SYS_PTRACE nicht lesbar – beide Richtungen prüft sonder.sh Teil A)"
echo "== Rechte"; ex sh -c 'stat -c "     %a %U %n" /data/* /data/secrets/*'
docker inspect "$C" --format '{{json .Config.Env}}' | grep -qi PASSWORD && no "Passwörter in der Container-Umgebung" || ok "keine Passwörter in der Container-Umgebung"
S=$(ex cat /data/secrets/db-admin); docker logs "$C" 2>&1 | grep -qF "$S" && no "Passwort steht im Protokoll" || ok "Passwort nicht im Protokoll"
ex sh -c 'for p in /proc/[0-9]*; do tr "\0" " " < $p/cmdline; echo; done' 2>/dev/null | grep -qF "$S" && no "Passwort in einer Befehlszeile" || ok "Passwort in keiner Befehlszeile"
unset S
chk "App-Anmeldung an der DB ohne Passwort wird abgelehnt" sh -c "! docker exec $C su-exec dvhub psql -w -XAt -h 127.0.0.1 -p 5433 -U dvhub -d dvhub -c 'select 1'"
chk "Nutzer dvhub darf secrets nicht lesen" sh -c "! docker exec $C su-exec dvhub cat /data/secrets/db-admin"
chk "Nutzer dvhub darf db nicht lesen" sh -c "! docker exec $C su-exec dvhub ls /data/db"
chk "Nutzer dvhub darf das Programm nicht ändern" sh -c "! docker exec $C su-exec dvhub sh -c ': >> /usr/local/bin/dvhub'"
echo "     Speicher: $(mem)"
echo "== 2 Datenbank stirbt hart"; D=$(pidvon "postgres -D")
sql -c "create table if not exists zz_probe(x int); insert into zz_probe values (42); select pg_switch_wal()" >/dev/null; sleep 3; ex kill -9 "$D"
dbneu() { local n; n=$(pidvon "postgres -D"); [ -n "$n" ] && [ "$n" != "$D" ] && [ "$(sql -c 'select x from zz_probe limit 1')" = 42 ]; }
warte 90 dbneu && ok "DB läuft wieder, Daten da" || no "DB läuft wieder, Daten da"
[ "$(pidvon "/usr/local/bin/dvhub serve")" = "$A" ] && ok "DVhub lief weiter" || no "DVhub lief weiter"; chk "DVhub antwortet" health
verb() { [ "$(sql -c "select count(*) from pg_stat_activity where usename='dvhub'")" -ge 1 ]; }
warte 90 verb && ok "DVhub ist wieder mit der DB verbunden" || no "DVhub ist NICHT wieder mit der DB verbunden"
warte 60 store_ok && ok "DVhub zeichnet wieder auf" || no "DVhub zeichnet nicht wieder auf"
echo "== 3 DVhub stirbt"; R0=$(docker inspect -f '{{.RestartCount}}' "$C"); I0=$(ex cat /data/app/appliance-id); ex kill -9 "$A"
r1() { [ "$(docker inspect -f '{{.RestartCount}}' "$C")" -gt "$R0" ] && health; }
warte 120 r1 && ok "Container neu gestartet, DVhub antwortet" || no "Container neu gestartet, DVhub antwortet"
[ "$(ex cat /data/app/appliance-id)" = "$I0" ] && [ "$(sql -c 'select x from zz_probe limit 1')" = 42 ] && ok "Geräte-ID und Daten unverändert" || no "Geräte-ID und Daten unverändert"
docker logs "$C" 2>&1 | grep -q "database system was shut down" && ok "DB wurde beim DVhub-Neustart sauber beendet" || no "DB wurde beim DVhub-Neustart nicht sauber beendet"
echo "== 4 Geordneter Stopp"; T0=$(date +%s); docker stop -t 90 "$C" >/dev/null; echo "     Dauer $(( $(date +%s) - T0 ))s, Code $(docker inspect -f '{{.State.ExitCode}} oom={{.State.OOMKilled}}' "$C")"
L=$(docker logs --tail 30 "$C" 2>&1); echo "$L" | grep -nE "DVhub ist beendet|database system is shut down|\[energylink\] (stoppe|beendet)" | sed 's/^/     /'
echo "$L" | awk '/DVhub ist beendet/{a=NR} /database system is shut down/{b=NR} END{exit !(a&&b&&a<b)}' && ok "erst DVhub fertig, dann DB zu" || no "erst DVhub fertig, dann DB zu"
[ "$(docker inspect -f '{{.State.ExitCode}}' "$C")" = 0 ] && ok "Exit-Code 0" || no "Exit-Code nicht 0"
echo "== 5 Update: neuer Container, gleiches Volume"; docker rm "$C" >/dev/null; start; warte 120 health && ok "startet" || no "startet nicht"
[ "$(ex cat /data/app/appliance-id)" = "$I0" ] && [ "$(sql -c 'select x from zz_probe limit 1')" = 42 ] && ok "Geräte-ID und Daten nach Update da" || no "Geräte-ID und Daten nach Update da"
docker logs "$C" 2>&1 | grep -q "Config nachgezogen" && no "Config ohne Änderung neu geschrieben" || ok "Config beim zweiten Start nicht neu geschrieben"
echo "== 6 Stromausfall (harter Abbruch)"; docker kill "$C" >/dev/null; docker start "$C" >/dev/null
warte 120 health && [ "$(sql -c 'select x from zz_probe limit 1')" = 42 ] && ok "läuft wieder, Daten da" || no "läuft wieder, Daten da"
echo "     Speicher: $(mem)"; echo "     Platz: $(ex du -sm /data /data/db | tr '\n' ' ')"
weg; ende
