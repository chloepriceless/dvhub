#!/bin/bash
# datenplatte.sh <image> [startskript] — Startskript mit Datenplatte (USB-Speicher) gegen das echte Image, ohne Netz, nur in der
# Bau-VM (einzelne Rechte: SYS_ADMIN, kein AppArmor-Profil, Loop-Gerät 2; kein --privileged). Das Loop-Abbild steht für den Stick.
#   A Stick fehlt: keine Datenbank, DVhub läuft, nichts auf der internen Platte
#   B Stick da, aber ohne Datenbank: nichts wird angelegt (falscher/geleerter Stick)
#   C Einrichtung vor der ersten Datenbank (anlegen=ja): Datenbank entsteht auf dem Stick, einmalig; Profil nach Stickgröße
#   D Stick fällt aus und kommt wieder: DB geht von selbst an, DVhub nutzt sie; intern entsteht nie etwas
#   E zu wenig Platz intern, keine Datenplatte: keine interne Datenbank; vorhandene bleibt unberührt
export DOCKER_HOST="${DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}"
. "$(dirname "$0")/lib.sh"
IMG=$1; SK=${2:-$(cd "$(dirname "$0")/.." && pwd)/dvhub-energylink.sh}; C=dvhub-rs-usb-t V=dvhub-rs-usb-t
start() { docker run -d --name "$C" --network none --memory=476m --memory-swap=476m --cpus=2 --cap-add SYS_ADMIN --security-opt apparmor=unconfined \
  --device /dev/loop-control --device /dev/loop2 -v "$V:/data" -v "$V-img:/img" -v "$SK:/usr/local/bin/dvhub-energylink:ro" "$@" "$IMG" >/dev/null; }
vol() { docker run --rm --network none -v "$V:/data" --entrypoint sh "$IMG" -c "$1"; }
logs() { docker logs "$C" 2>&1 | grep '\[energylink\]'; }
pgup() { [ "$(docker exec "$C" su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c 'select 1' 2>/dev/null)" = 1 ]; }
aufr() { docker rm -f "$C" >/dev/null 2>&1; docker run --rm --cap-add SYS_ADMIN --device /dev/loop-control --device /dev/loop2 --entrypoint sh "$IMG" -c 'losetup -d /dev/loop2' >/dev/null 2>&1; docker volume rm "$V" "$V-img" >/dev/null 2>&1; true; }
trap aufr EXIT; aufr
# Das Image hat kein mkfs: das Abbild (300 MB, ext4) entsteht vorher mit dem Bau-Image im Volume $V-img.
abbild() { docker run --rm -v "$V-img:/img" "${BUILDER:-dvhub-rs-builder:m1}" sh -c 'truncate -s 300M /img/s.img && mkfs.ext4 -q -F /img/s.img'; }
stick() { ex sh -c 'losetup /dev/loop2 /img/s.img 2>/dev/null; mkdir -p /data/datenplatte && mount /dev/loop2 /data/datenplatte'; }

abbild || { no "Abbild nicht erzeugt"; ende; exit 1; }
echo "== A Merkdatei da, Stick fehlt"
vol 'mkdir -p /data && printf "id=abc123\n" > /data/datenplatte.merk && mkdir -p /data/datenplatte'
start; warte 150 health && ok "DVhub laeuft ohne Datenbank" || no "DVhub laeuft nicht"
sleep 8
[ "$(ex sh -c "ls -A /data/datenplatte | wc -l")" = 0 ] && ! ex test -e /data/db && ok "nichts auf die interne Platte geschrieben (kein /data/db, Mountpunkt leer)" || no "intern geschrieben: $(ex ls -A /data /data/datenplatte | tr '\n' ' ')"
logs | grep -q "keine neue Datenbank angelegt" && ok "klare Meldung im Protokoll" || { no "keine Meldung"; logs | tail -5; }
[ "$(logs | grep -c 'Datenbank nicht startbar')" = 1 ] && ok "Meldung nur einmal, nicht alle 5 s" || no "Meldung wiederholt sich"

echo "== B Stick da, aber ohne Kennung / ohne Datenbank"
stick || no "Stick nicht eingehaengt"
sleep 12; ex test -e /data/datenplatte/db && no "Datenbank ohne Kennung angelegt" || ok "ohne Kennung nichts angelegt"
ex sh -c 'printf "id=andere\n" > /data/datenplatte/DVHUB-DATENPLATTE'; sleep 12
ex test -e /data/datenplatte/db && no "Datenbank auf fremdem Stick angelegt" || ok "Stick mit falscher id: nichts angelegt"
ex sh -c 'printf "id=abc123\n" > /data/datenplatte/DVHUB-DATENPLATTE'; sleep 12
ex test -e /data/datenplatte/db && no "Datenbank ohne anlegen=ja angelegt" || ok "richtige Kennung, aber ohne anlegen=ja: nichts angelegt"
logs | grep -q "fehlt die Datenbank" && ok "Meldung: Datenbank fehlt auf der Datenplatte" || { no "keine Meldung"; logs | tail -4; }

echo "== C Einrichtung vor der ersten Datenbank (anlegen=ja)"
ex sh -c 'printf "id=abc123\nanlegen=ja\n" > /data/datenplatte/DVHUB-DATENPLATTE'
warte 120 pgup && ok "Datenbank entstand auf dem Stick" || { no "keine Datenbank"; logs | tail -5; }
ex test -s /data/datenplatte/db/PG_VERSION && ! ex test -e /data/db && ok "liegt unter /data/datenplatte/db, nichts intern" || no "falscher Ort"
! ex grep -q '^anlegen=' /data/datenplatte/DVHUB-DATENPLATTE && ok "anlegen=ja nur einmal gueltig (danach entfernt)" || no "anlegen=ja bleibt stehen"
P=$(ex cat /data/app/storage-profile.json | tr -d ' \n'); echo "     $P"
echo "$P" | grep -q '"base":"winzig"' && echo "$P" | grep -q '"mode":"auto"' && echo "$P" | grep -q 'datenplatte' && ok "Speicherprofil nach dem 300-MB-Stick (winzig, auto)" || no "Profil: $P"
warte 180 sh -c "[ \"\$(docker exec $C su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c \"select count(*) from pg_stat_activity where usename='dvhub'\")\" -ge 1 ]" && ok "DVhub nutzt die Datenbank" || no "DVhub nutzt die DB nicht"
ex readlink /run/dvhub-dbvol | grep -qx /data/datenplatte/db && ok "Platz-Wache misst die Datenplatte (/run/dvhub-dbvol -> /data/datenplatte/db)" || no "Platz-Wache"

echo "== D Stick faellt aus und kommt wieder"
ex sh -c 'pkill -9 postgres; sleep 1; umount -l /data/datenplatte'
sleep 15; health && ok "DVhub laeuft ohne Stick weiter" || no "DVhub weg"
! pgup && ok "Datenbank aus" || no "Datenbank laeuft noch"
[ "$(ex sh -c "ls -A /data/datenplatte | wc -l")" = 0 ] && ! ex test -e /data/db && ok "waehrend des Ausfalls nichts auf die interne Platte geschrieben" || no "intern geschrieben"
ex sh -c 'mount /dev/loop2 /data/datenplatte'
warte 90 pgup && ok "Datenbank geht von selbst wieder an" || { no "Datenbank blieb aus"; logs | tail -5; }
warte 240 sh -c "[ \"\$(docker exec $C su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c \"select count(*) from pg_stat_activity where usename='dvhub'\")\" -ge 1 ]" && ok "DVhub nutzt sie wieder" || no "DVhub nutzt sie nicht"
docker stop -t 90 "$C" >/dev/null; docker rm "$C" >/dev/null

echo "== E zu wenig Platz intern, keine Datenplatte"
aufr
start -e DVHUB_DB_MIN_FREE_MB=99999999; warte 150 health && ok "DVhub laeuft ohne Datenbank" || no "DVhub laeuft nicht"; sleep 8
! ex test -e /data/db && logs | grep -q "USB-Speicher wird gebraucht" && ok "keine interne Datenbank, klare Meldung (USB-Speicher noetig)" || { no "interne DB oder Meldung fehlt"; logs | tail -3; }
docker stop -t 90 "$C" >/dev/null; docker rm "$C" >/dev/null
start; warte 150 health && warte 90 pgup && ok "ohne die Grenze: Datenbank wird angelegt" || no "Datenbank nicht angelegt"
docker stop -t 90 "$C" >/dev/null; docker rm "$C" >/dev/null
start -e DVHUB_DB_MIN_FREE_MB=99999999; warte 150 health && warte 90 pgup && ok "vorhandene interne Datenbank startet trotz Grenze" || no "vorhandene Datenbank blockiert"
ende
