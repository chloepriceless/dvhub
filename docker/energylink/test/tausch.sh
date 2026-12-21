#!/bin/bash
# tausch.sh <image> [altes image] — Containertausch wie beim EnergyLink: gleicher Datenordner, neuer Container.
# Der Betreiber bestimmt die Stoppfrist; geprüft wird die Docker-Vorgabe (10 s) unter Schreiblast und der harte Abbruch
# (Frist 0 = SIGKILL). Danach müssen Zugang, Kennung, Konfiguration und gespeicherte Daten da sein.
. "$(dirname "$0")/lib.sh"
IMG=$1 ALT=${2:-$1}
C=dvhub-rs-p19-tausch V=dvhub-rs-p19-tausch
weg; trap weg EXIT
start() { docker run -d --name "$C" --network none --memory=476m --memory-swap=476m --cpus=2 -v "$V:/data" "$1" >/dev/null; }
last() { docker exec -d "$C" sh -c 'while :; do su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c "insert into tausch_last(x) select g from generate_series(1,2000) g" >/dev/null 2>&1 || exit; done'; }
abdruck() { ex sh -c 'jq -r .apiToken /data/config/config.json | sha256sum; cd /data; find . -path ./db -prune -o -type f \( -path "./secrets/*" -o -name "*key*" -o -name "*.pem" -o -name "*-id*" -o -name "*_id*" \) -print | sort | xargs sha256sum'; }
start "$ALT"; warte 150 store_ok || { no "startet nicht"; ende; exit 1; }
sql -c 'create table tausch_marke as select 4711 as x; create table tausch_last(n bigserial, x int)' >/dev/null
A0=$(abdruck)
for frist in vorgabe 0; do
  echo "== Tausch mit Frist: $frist"
  last; sleep 8; N0=$(sql -c 'select count(*) from tausch_last'); sleep 5   # synchronous_commit=off: höchstens ~3 s offen
  T0=$(python3 -c 'import time;print(time.time())')
  if [ "$frist" = vorgabe ]; then docker stop "$C" >/dev/null; else docker kill -s KILL "$C" >/dev/null; fi
  D=$(python3 -c "import time;print(round(time.time()-$T0,1))"); RC=$(docker inspect -f '{{.State.ExitCode}}' "$C")
  echo "     Ende nach ${D}s, Code $RC"; docker logs "$C" 2>&1 | grep '\[energylink\]' | tail -4 | sed 's/^/     /'
  [ "$frist" = 0 ] || { [ "$RC" = 0 ] && ok "endet geordnet innerhalb von 10 s (${D}s)" || no "in 10 s nicht fertig (Code $RC)"; }
  docker rm "$C" >/dev/null; start "$IMG"
  warte 150 store_ok && ok "neuer Container zeichnet auf" || no "neuer Container zeichnet nicht auf"
  [ "$(sql -c 'select x from tausch_marke')" = 4711 ] && ok "Daten da" || no "Daten fehlen"
  N1=$(sql -c 'select count(*) from tausch_last'); [ "${N1:-0}" -ge "$N0" ] && ok "kein Verlust älter als 5 s ($N0 → $N1 Zeilen)" || no "Zeilen verloren ($N0 → $N1)"
  [ "$(abdruck)" = "$A0" ] && ok "Zugang und Kennung unverändert" || no "Zugang oder Kennung geändert"
done
ende
