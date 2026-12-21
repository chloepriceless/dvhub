#!/bin/bash
# compose-rueckweg.sh <app-image:tag> <node-image:tag> [db-image:tag] — Mehr-Container-Compose (docker/compose.yml):
# 1.0.13 mit SEINER compose.yml (@84694cce) → 1.1 mit docker/compose.yml → wieder 1.0.13 → wieder 1.1, immer mit
# denselben Volumes und derselben .env. Geprüft: gesund + Aufzeichnung, Messwerte und Tabellen ohne Verlust,
# Geräte-ID und Zugangsschlüssel gleich, 1.1 als dvhub ohne DB-Passwort in der Umgebung und nur lesend.
# Ohne Netz: Test-Überlagerung setzt die DB auf network_mode none (keine veröffentlichten Ports) und DVhub in deren
# Netz (127.0.0.1:5432 statt Host-Netz) – Ports nur im Container. Mutationen: P19_MUT=daten|id (in der 1.1-Phase).
set -u
. "$(dirname "$0")/../energylink/test/lib.sh"
AIMG=$1 NIMG=$2 DBIMG=${3:-docker.io/bikinibottomcapital/timescaledb-slim:2.30.2-pg17}
ROOT=$(cd "$(dirname "$0")/../.." && pwd); NODE_REPO=${NODE_REPO:-$HOME/Projects/DVhub}
NODE_REF=$(sed -n 's/^ref=//p' "$ROOT/testdata/vectors/PIN.txt")
P=dvhub-rs-p19-compose; C=$P-dvhub-1 D=$P-db-1
W=$(mktemp -d "${TMPDIR:-/tmp}/p19-compose.XXXXXX")
aufraeumen() { docker compose -p "$P" -f "$W/node.yml" -f "$W/test.yml" --env-file "$W/env" down -v >/dev/null 2>&1; rm -rf "$W"; }
trap aufraeumen EXIT
git -C "$NODE_REPO" show "$NODE_REF:docker/compose.yml" > "$W/node.yml" || exit 9
cp "$ROOT/docker/compose.yml" "$W/rust.yml"
cat > "$W/test.yml" <<'EOF'
services:
  db:
    network_mode: none
    ports: !reset []
  dvhub:
    network_mode: "service:db"
    cap_add: !override [SYS_PTRACE]   # nur Test: /proc/<pid>/environ von dvhub lesen (setpriv macht es „nicht dumpbar“)
    devices: !reset []
    environment:
      DVHUB_DB_PORT: "5432"
EOF
pw() { od -An -N24 -tx1 /dev/urandom | tr -d ' \n'; }
setenv() { # <image> <tag>
  { echo "DB_ADMIN_PASSWORD=$A_PW"; echo "DVHUB_DB_PASSWORD=$D_PW"; echo "DVHUB_IMAGE=$1"; echo "DVHUB_TAG=$2"
    echo "TIMESCALE_IMAGE=${DBIMG%:*}"; echo "TIMESCALE_TAG=${DBIMG##*:}"; echo "COMPOSE_PROFILES="; } > "$W/env"; }
A_PW=$(pw) D_PW=$(pw)
auf() { # <compose-datei> <image:tag>
  setenv "${2%:*}" "${2##*:}"
  docker compose -p "$P" -f "$W/$1" -f "$W/test.yml" --env-file "$W/env" up -d >"$W/up.log" 2>&1 || { tail -5 "$W/up.log"; return 1; }
}
ab() { docker compose -p "$P" -f "$W/$1" -f "$W/test.yml" --env-file "$W/env" stop -t 60 >/dev/null 2>&1
       docker compose -p "$P" -f "$W/$1" -f "$W/test.yml" --env-file "$W/env" rm -f >/dev/null 2>&1; }
dsql() { docker exec -i "$D" psql -XAtq -U postgres -d dvhub "$@"; }
bereit() { warte 240 health && warte 120 store_ok; }
snap() {
  dsql -F ' ' -c "select table_schema||'.'||table_name, (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', table_schema, table_name), false, true, '')))[1]::text from information_schema.tables where table_schema in ('public','shared') and table_type = 'BASE TABLE' order by 1" </dev/null
  echo "ts_summe $(dsql -c "select count(*)||':'||coalesce(sum(value_num),0)::bigint from timeseries_samples where series_key like 'rueck_%'" </dev/null)"
}
vergleich() { awk 'NR==FNR { a[$1]=$2; next } { b[$1]=$2 } END { for (t in a) { if (!(t in b)) { print "fehlt " t; r=1 } else if (t != "ts_summe" && b[t]+0 < a[t]+0) { print "weniger " t " " a[t] " -> " b[t]; r=1 } else if (t == "ts_summe" && a[t] != b[t]) { print "Messwerte " a[t] " -> " b[t]; r=1 } } exit r }' "$1" "$2"; }
gid() { ex cat /var/lib/dvhub/appliance-id 2>/dev/null; }
tok() { ex sh -c 'sed -n "s/.*\"apiToken\": *\"\([^\"]*\)\".*/\1/p" /etc/dvhub/config.json | head -1 | sha256sum | cut -c1-16'; }
pruef() { # <phase>
  local i t; i=$(gid); t=$(tok)
  [ -n "$ID" ] && [ "$i" = "$ID" ] && ok "$1: Geräte-ID gleich" || no "$1: Geräte-ID geändert"
  [ "$t" = "$TOK" ] && ok "$1: Zugangsschlüssel gleich" || no "$1: Zugangsschlüssel geändert"
  snap > "$W/snap-$1"; vergleich "$W/snap-0" "$W/snap-$1" > "$W/v-$1" && ok "$1: keine Tabelle verliert Zeilen, Messwerte gleich" || { no "$1: Datenverlust"; head -3 "$W/v-$1" | sed 's/^/       /'; }
}

echo "== 1 1.0.13 mit seiner compose.yml ($NIMG, DB $DBIMG)"
auf node.yml "$NIMG" && bereit && ok "1.0.13 gesund, zeichnet auf" || { no "1.0.13 startet nicht"; docker logs "$C" 2>&1 | tail -20; ende; exit 1; }
I="insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit)"
dsql -c "$I select 'rueck_'||k,'import','test','raw',t,900,(k*1000+extract(epoch from t)::bigint % 9000),'W' from generate_series(1,20) k, generate_series(date_trunc('hour',now())-interval '30 days', date_trunc('hour',now())-interval '1 day', interval '15 minutes') t" >/dev/null \
  && ok "DB gefüllt ($(dsql -c "select count(*) from timeseries_samples") Messwerte)" || no "DB füllen"
warte 60 sh -c "docker exec $C test -s /var/lib/dvhub/appliance-id" >/dev/null; ID=$(gid); TOK=$(tok)
snap > "$W/snap-0"
ab node.yml
echo "== 2 Update: 1.1 mit docker/compose.yml ($AIMG)"
auf rust.yml "$AIMG" && bereit && ok "1.1 gesund, zeichnet auf (gleiche DB im eigenen Container)" || { no "1.1 nicht gesund"; docker logs "$C" 2>&1 | tail -20; }
p=$(pidvon "/usr/local/bin/dvhub serve")
[ -n "$p" ] && [ "$(ex stat -c %U "/proc/$p")" = dvhub ] && ok "dvhub serve läuft als dvhub" || no "dvhub serve nicht als dvhub (pid ${p:-?})"
if ex sh -c "tr '\0' '\n' < /proc/$p/environ" > "$W/environ" 2>/dev/null && grep -q '^DV_APP_CONFIG=' "$W/environ"; then
  grep -q '^DVHUB_DB_PASSWORD=' "$W/environ" && no "DB-Passwort in der Umgebung von dvhub" || ok "kein DB-Passwort in der Umgebung von dvhub"
  grep -q '^DVHUB_READ_ONLY=1' "$W/environ" && no "läuft nur lesend" || ok "steuert wie 1.0.x (kein DVHUB_READ_ONLY)"
else no "Umgebung von dvhub nicht lesbar"; fi
rm -f "$W/environ"
docker logs "$C" 2>&1 | grep -q "Datenbank außerhalb des Containers" && ok "Start-Skript im Modus „Datenbank außerhalb“" || no "Modus nicht erkannt"
docker logs "$C" 2>&1 | grep -q "kein Volume" && no "Volume-Warnung trotz Volumes" || ok "keine Volume-Warnung"
pruef 1.1
case "${P19_MUT:-}" in
  daten) dsql -c "delete from timeseries_samples where ctid in (select ctid from timeseries_samples where series_key like 'rueck_%' limit 500)" >/dev/null; echo "     MUTATION daten" ;;
  id) ex sh -c 'echo 00000000-0000-4000-8000-000000000000 > /var/lib/dvhub/appliance-id'; echo "     MUTATION id" ;;
esac
ab rust.yml
echo "== 3 Rückweg: 1.0.13 mit seiner compose.yml"
auf node.yml "$NIMG" && bereit && ok "1.0.13 nach dem Rückweg gesund, zeichnet auf" || { no "1.0.13 nach dem Rückweg nicht gesund"; docker logs "$C" 2>&1 | tail -20; }
pruef rueck
ab node.yml
echo "== 4 wieder 1.1"
auf rust.yml "$AIMG" && bereit && ok "1.1 erneut gesund, zeichnet auf" || no "1.1 erneut nicht gesund"
pruef wieder
echo "     Volumes: $(docker volume ls -q --filter "name=$P" | tr '\n' ' ')"
ende
