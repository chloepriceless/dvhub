#!/bin/bash
# Läuft im Wegwerf-Container (datenplatte.sh). Loop-Abbilder als USB-Sticks, Attrappen für systemctl/chroot/wget.
set -u
n=0; ok() { n=$((n+1)); echo "ok $n $1"; }; rot() { echo "ROT: $1"; exit 1; }
D=/t/deb/dvhub-datenplatte; DATA=/var/lib/dvhub; MP=$DATA/datenplatte; MERK=$DATA/datenplatte.merk
U=/etc/systemd/system/var-lib-dvhub-datenplatte.mount
export DVHUB_WAIT_TRIES=2 DVHUB_USB_ALS="loop2 loop3 loop4 loop5 loop6"
LOOPS="2 3 4 5 6 7"
trap 'umount -l $MP 2>/dev/null; for i in $LOOPS; do umount -l /dev/loop$i 2>/dev/null; losetup -d /dev/loop$i 2>/dev/null; done' EXIT

# --- Attrappen -----------------------------------------------------------------------------------------------------
mkdir -p /fake /usr/local/bin /etc/systemd/system
cat > /usr/local/bin/systemctl <<'SC'
#!/bin/bash
echo "$*" >> /fake/systemctl.log
DATA=/var/lib/dvhub
pgdir() { if [ -s $DATA/datenplatte.merk ]; then echo $DATA/datenplatte/db; else echo $DATA/db; fi; }
case "$1" in
  is-active) [ -e /fake/aktiv ]; exit ;;
  show) cat /fake/mainpid 2>/dev/null; exit 0 ;;
  stop) case "$2" in
      dvhub.service) rm -f /fake/aktiv; [ -s /fake/pg.pid ] && kill "$(cat /fake/pg.pid)" 2>/dev/null; rm -f /fake/pg.pid $DATA/db/postmaster.pid $DATA/datenplatte/db/postmaster.pid ;;
      *.mount) umount "$DATA/datenplatte" 2>/dev/null ;; esac; exit 0 ;;
  start|restart) case "$2" in
      dvhub.service) : > /fake/aktiv; [ ! -e /fake/startfail ] || exit 0
        d=$(pgdir)
        # wie das Startskript: ohne eingehaengten Stick keine Datenbank
        if [ -s $DATA/datenplatte.merk ] && ! awk -v m="$DATA/datenplatte" '$5 == m { f = 1 } END { exit !f }' /proc/self/mountinfo; then exit 0; fi
        [ -d "$d" ] || { mkdir -p "$d"; echo 17 > "$d/PG_VERSION"; }
        sleep 600 & echo $! > /fake/pg.pid; { cat /fake/pg.pid; echo "${d}"; } > "$d/postmaster.pid" ;;
      *.mount) f=/etc/systemd/system/$2; w=$(sed -n 's/^What=//p' $f); m=$(sed -n 's/^Where=//p' $f); o=$(sed -n 's/^Options=//p' $f)
        mkdir -p "$m"; mount -o "$o" "$(blkid -U "${w##*/}")" "$m" ;; esac; exit 0 ;;
  enable) echo "$2" >> /fake/enabled ;;
  disable) sed -i "\#^$2\$#d" /fake/enabled 2>/dev/null ;;
esac
exit 0
SC
cat > /usr/local/bin/chroot <<'SC'
#!/bin/sh
shift; exec "$@"
SC
cat > /usr/local/bin/wget <<'SC'
#!/bin/sh
[ -e /fake/aktiv ] && echo '{"uptimeSec":3}'
exit 0
SC
chmod +x /usr/local/bin/*; ln -sf /usr/local/bin/wget /usr/bin/wget
# /dev/disk/by-uuid gibt es im Container nicht (kein udev): Verweise selbst anlegen, wo die Unit sie erwartet.
mkdir -p /dev/disk/by-uuid
: > /fake/systemctl.log

img() { # <loop-nr> <MB> -> /dev/loopN neu und leer
  umount -l /dev/loop$1 2>/dev/null; losetup -d /dev/loop$1 2>/dev/null; rm -f /fake/s$1.img
  truncate -s ${2}M /fake/s$1.img && losetup /dev/loop$1 /fake/s$1.img
}
uuid_link() { for x in "$@"; do u=$(blkid -o value -s UUID $x); [ -z "$u" ] || ln -sf $x /dev/disk/by-uuid/$u; done; }
fixture_db() { # interne Datenbank mit echten Besitzern/Rechten
  rm -rf $DATA/db; mkdir -p $DATA/db/global $DATA/db/base/1 $DATA/config $DATA/app
  echo 17 > $DATA/db/PG_VERSION; head -c 8192 /dev/urandom > $DATA/db/global/pg_control
  head -c 5000000 /dev/urandom > $DATA/db/base/1/1234; echo "x" > $DATA/db/base/1/9; chown -R 70:70 $DATA/db; chmod 700 $DATA/db
  echo '{"a":1}' > $DATA/config/config.json; echo L > $DATA/app/license_state.json
}
alles_zu() { : > /fake/systemctl.log; rm -f /fake/aktiv /fake/enabled /fake/startfail /fake/pg.pid /fake/mainpid; pkill sleep 2>/dev/null; sleep 0.2
  umount -l $MP 2>/dev/null; rm -rf $MP $MERK $U; }
eh() { awk -v m="$1" '$5 == m { f = 1 } END { exit !f }' /proc/self/mountinfo; }
pg_lebt() { kill -0 "$(head -n1 $1/postmaster.pid)" 2>/dev/null; }
einrichten() { uuid_link /dev/loop2 /dev/loop4 /dev/loop6; $D einrichten "$@"; }

# --- 1 Auswahl: nur USB, nie die Systemplatte ----------------------------------------------------------------------
fixture_db
img 2 300; mkfs.ext4 -q -F /dev/loop2; mkdir -p /fake/m2 && mount /dev/loop2 /fake/m2 && echo hallo > /fake/m2/datei && umount /fake/m2
img 3 300; mkfs.ext3 -q -F /dev/loop3; mkdir -p /boot; mount /dev/loop3 /boot             # „Systemplatte“ (gilt als USB, ist aber /boot)
img 4 300; mkfs.ext3 -q -F /dev/loop4; mkdir -p /fake/m4 && mount /dev/loop4 /fake/m4 && echo wichtig > /fake/m4/fotos && umount /fake/m4
img 5 300; mkfs.ext4 -q -F /dev/loop5; mkdir -p /mnt/stick; mount /dev/loop5 /mnt/stick   # vom Benutzer eingehängt
img 6 300                                                                                  # leer, ohne Dateisystem
img 7 300; mkfs.ext4 -q -F /dev/loop7                                                      # kein USB (nicht in DVHUB_USB_ALS)
L=$($D liste 2>&1)
echo "$L" | sed 's/^/     /'
echo "$L" | grep -q '^/dev/loop2 .*ext4.*Daten: ja, 1 Eintraege' && ok "liste: ext4-Stick mit Daten" || rot "liste loop2"
echo "$L" | grep -q '^/dev/loop4 .*ext3' && ok "liste: anderes Dateisystem" || rot "liste loop4"
echo "$L" | grep -q '^/dev/loop6 .*ohne Dateisystem' && ok "liste: leerer Datentraeger" || rot "liste loop6"
echo "$L" | grep -q '^/dev/loop5 .*eingehaengt' && ok "liste: eingehaengter Stick gekennzeichnet" || rot "liste loop5"
! echo "$L" | grep -q 'loop3' && ! echo "$L" | grep -q 'loop7' && ok "liste: Systemplatte (/boot) und Nicht-USB fehlen" || rot "System/Nicht-USB sichtbar"
for x in /dev/loop3 /dev/loop7 /dev/loop5; do $D einrichten $x >/tmp/o 2>&1 && rot "$x angenommen"; done
[ ! -e $MERK ] && ok "Systemplatte, Nicht-USB und eingehaengter Stick abgelehnt, nichts eingerichtet" || rot "Merkdatei"
umount /boot; umount /mnt/stick; losetup -d /dev/loop3; losetup -d /dev/loop5

# --- 2 Nie still formatieren ---------------------------------------------------------------------------------------
alles_zu; : > /fake/aktiv
$D einrichten /dev/loop4 >/tmp/o 2>&1 && rot "ext3 ohne --formatieren angenommen"
grep -q 'ext3' /tmp/o && grep -q -- '--formatieren' /tmp/o && [ "$(blkid -o value -s TYPE /dev/loop4)" = ext3 ] && ok "fremdes Dateisystem: ohne --formatieren nichts passiert" || { cat /tmp/o; rot "still formatiert?"; }
$D einrichten /dev/loop4 --formatieren >/tmp/o 2>&1 </dev/null && rot "formatiert ohne Bestaetigung"
grep -q 'ALLES geloescht' /tmp/o && grep -q 'ja-loeschen=/dev/loop4' /tmp/o && [ "$(blkid -o value -s TYPE /dev/loop4)" = ext3 ] && ok "--formatieren ohne Eingabe des Namens: warnt, loescht nichts" || { cat /tmp/o; rot "Warnung/Abbruch"; }
$D einrichten /dev/loop4 --formatieren --ja-loeschen=/dev/loop9 >/tmp/o 2>&1 </dev/null && rot "falscher Name angenommen"
[ "$(blkid -o value -s TYPE /dev/loop4)" = ext3 ] && ok "falscher Name bei --ja-loeschen: abgelehnt" || rot "formatiert trotz falschem Namen"
[ ! -e $MERK ] || rot "Merkdatei nach Abbruechen"
[ -z "$(grep -E '^(stop|start) ' /fake/systemctl.log)" ] && ok "Abbrueche haben DVhub nicht angefasst" || { cat /fake/systemctl.log; rot "Dienst angefasst"; }

# --- 3 Umzug einer bestehenden Datenbank (Stick ext4 mit fremden Dateien) ------------------------------------------
alles_zu; fixture_db; : > /fake/aktiv
einrichten /dev/loop2 >/tmp/o 2>&1 || { cat /tmp/o; rot "Einrichten"; }
sed 's/^/     /' /tmp/o
eh $MP && [ "$(cat $MP/datei)" = hallo ] && ok "Stick eingehaengt, fremde Dateien unberuehrt" || rot "nicht eingehaengt"
UU=$(blkid -o value -s UUID /dev/loop2)
[ "$(sed -n 's/^id=//p' $MERK)" = "$(sed -n 's/^id=//p' $MP/DVHUB-DATENPLATTE)" ] && [ -n "$(sed -n 's/^id=//p' $MERK)" ] && grep -q "^uuid=$UU" $MERK && ok "Merkdatei intern + Kennung auf dem Stick (gleiche id)" || rot "Kennung"
diff <(cd $DATA/db && find . -printf '%P %y %m %U %G\n' | sort) <(cd $MP/db && find . -printf '%P %y %m %U %G\n' | grep -v postmaster.pid | sort) >/dev/null && cmp $DATA/db/base/1/1234 $MP/db/base/1/1234 && [ "$(stat -c %u:%a $MP/db)" = 70:700 ] && ok "Datenbank vollstaendig und mit Besitzer/Rechten (70, 700) auf dem Stick" || rot "Kopie"
grep -q "^What=/dev/disk/by-uuid/$UU" $U && grep -q '^Options=noatime' $U && grep -q 'WantedBy=dev-disk-by.x2duuid-' $U && ! grep -qE '^(Requires|RequiredBy)' $U && grep -q '^BindsTo=dev-disk-by' $U && ok "Mount-Unit: per UUID, noatime, haengt den Boot nicht auf (kein Requires)" || { cat $U; rot "Unit"; }
grep -q 'var-lib-dvhub-datenplatte.mount' /fake/enabled && ok "Unit eingeschaltet" || rot "nicht enabled"
L=$(grep -E '^(stop dvhub|start dvhub|start var-lib)' /fake/systemctl.log | tr '\n' ' ')
echo "$L" | grep -qE 'stop dvhub.*start var-lib.*start dvhub' && ok "Reihenfolge: Dienst stoppen, einhaengen, kopieren, Dienst starten" || { echo "$L"; rot "Reihenfolge"; }
[ -s $DATA/db/PG_VERSION ] && [ "$(cat $DATA/config/config.json)" = '{"a":1}' ] && [ -s $DATA/app/license_state.json ] && ok "interne Kopie, Config und Lizenz bleiben intern" || rot "intern veraendert"
grep -q 'aufraeumen' /tmp/o && ok "Hinweis auf aufraeumen" || rot "kein Hinweis"
pg_lebt $MP/db && ok "Datenbank laeuft auf dem Stick (postmaster.pid)" || rot "DB nicht auf Stick"
$D einrichten /dev/loop2 >/tmp/o 2>&1 && rot "zweites Einrichten"; grep -q 'schon eingerichtet' /tmp/o && ok "doppeltes Einrichten abgelehnt" || rot "Meldung"
$D status >/tmp/o 2>&1 && grep -q 'eingehaengt: ja' /tmp/o && grep -q 'Interne Kopie noch da' /tmp/o && ok "status ok" || { cat /tmp/o; rot "status"; }

# --- 4 Speicherprofil nach der Platte, auf der die Datenbank liegt --------------------------------------------------
eval "$(sed -n '/^profile_for_mb() {/,/^}/p' /t/energylink/dvhub-energylink.sh)"
P=$(for t in 1000 6865 6866 20598 20599 54930 54931; do printf '%s ' $(profile_for_mb $t); done)
[ "$P" = "winzig winzig klein klein mittel mittel gross " ] && ok "Profil nach Plattengroesse (Grenzen wie storage_profile.rs: 6866/20599/54931 MB)" || rot "Profil: $P"
KB=$(df -Pk $MP/db | awk 'NR==2{print $2}'); [ "$(profile_for_mb $((KB/1024)))" = winzig ] && ok "300-MB-Stick: winzig, gemessen auf dem DB-Ordner ($((KB/1024)) MB)" || rot "Profil Stick"

# Eine ausdrueckliche Wahl des Kunden (ohne Marke setBy, mit decidedAt) ueberschreibt der Start nie; die eigene Marke schon.
eval "$(sed -n '/^adapt_profile() {/,/^}/p' /t/energylink/dvhub-energylink.sh)"
log() { :; }; as_app_write() { cat > "$1"; }; APP_DATA=/fake/app; PGDATA=$MP/db; DISK=1; mkdir -p $APP_DATA
echo '{"version":1,"mode":"fixed","base":"gross","origin":"install","decidedAt":"2026-12-15T10:00:00Z"}' > $APP_DATA/storage-profile.json
H=$(md5sum < $APP_DATA/storage-profile.json); adapt_profile
[ "$(md5sum < $APP_DATA/storage-profile.json)" = "$H" ] && ok "adapt_profile: ausdrueckliche Wahl (ohne setBy) bleibt unberuehrt" || rot "Wahl ueberschrieben"
echo '{"version":1,"mode":"auto","base":"gross","origin":"install","decidedAt":null,"setBy":"datenplatte"}' > $APP_DATA/storage-profile.json
adapt_profile; [ "$(jq -r '.base + .setBy' $APP_DATA/storage-profile.json)" = winzigdatenplatte ] && ok "adapt_profile: eigene Marke wird weiter nach der Platte angepasst" || rot "eigene Marke"
DISK=0; rm -rf $APP_DATA

# --- 5 aufraeumen, zurueck ---------------------------------------------------------------------------------------
$D aufraeumen </dev/null >/tmp/o 2>&1 && rot "aufraeumen ohne Bestaetigung"; [ -s $DATA/db/PG_VERSION ] && ok "aufraeumen fragt nach (nicht interaktiv: --ja)" || rot "ohne Frage geloescht"
$D aufraeumen --ja >/tmp/o 2>&1 && [ ! -e $DATA/db ] && [ -s $MP/db/PG_VERSION ] && ok "aufraeumen: intern weg, Stick bleibt" || { cat /tmp/o; rot "aufraeumen"; }
echo neu > $MP/db/base/1/9    # neue Daten nur auf dem Stick
$D zurueck >/tmp/o 2>&1 || { cat /tmp/o; rot "zurueck"; }
[ "$(cat $DATA/db/base/1/9)" = neu ] && [ ! -e $MERK ] && [ ! -e $U ] && ! eh $MP && pg_lebt $DATA/db && ok "zurueck: Datenbank intern (neuester Stand), Merkdatei und Unit weg, Dienst laeuft" || { cat /tmp/o; rot "zurueck"; }
mount /dev/loop2 /fake/m2 && [ -s /fake/m2/db/PG_VERSION ] && [ "$(cat /fake/m2/datei)" = hallo ] && ok "zurueck loescht nichts auf dem Stick" || rot "Stick veraendert"; umount /fake/m2

# --- 6 Fehler beim Umzug: Rueckweg, interne Datenbank unberuehrt ---------------------------------------------------
# (loop2 hat jetzt noch eine alte DVhub-Datenbank: ohne --vorhandene-nutzen wird sie nie angefasst)
alles_zu; fixture_db; : > /fake/aktiv
einrichten /dev/loop2 >/tmp/o 2>&1 && rot "Stick mit alter Datenbank ohne --vorhandene-nutzen angenommen"
grep -q 'vorhandene-nutzen' /tmp/o && [ ! -e $MERK ] && ok "Stick mit vorhandener DVhub-Datenbank: nur mit --vorhandene-nutzen" || { cat /tmp/o; rot "alte DB"; }
alles_zu; fixture_db; : > /fake/aktiv; : > /fake/startfail
HASH=$(cd $DATA/db && find . -type f | sort | xargs cat | md5sum)
einrichten /dev/loop6 --formatieren --ja-loeschen=/dev/loop6 >/tmp/o 2>&1 </dev/null && rot "Einrichten trotz Startfehler"
[ ! -e $MERK ] && [ ! -e $U ] && ! eh $MP && [ "$(cd $DATA/db && find . -type f | sort | xargs cat | md5sum)" = "$HASH" ] && ok "Start scheitert: zurueck auf intern, alte Datenbank bitgleich" || { cat /tmp/o; rot "kein Rueckweg"; }
grep -q "Zurueck auf die interne Platte" /tmp/o && [ -e /fake/aktiv ] && ok "Meldung, und DVhub laeuft wie vorher" || { cat /tmp/o /fake/systemctl.log; rot "Meldung/Dienst"; }
mount /dev/loop6 /fake/m2 && [ ! -e /fake/m2/db ] && [ ! -e /fake/m2/DVHUB-DATENPLATTE ] && ok "Stick ohne Reste des Versuchs" || rot "Reste auf dem Stick"; umount /fake/m2
rm -f /fake/startfail
# unvollstaendige Kopie
cat > /usr/local/bin/cp <<'SC'
#!/bin/sh
/bin/cp "$@"; rc=$?; for l; do :; done; rm -f "$l/base/1/1234"; exit $rc
SC
chmod +x /usr/local/bin/cp; alles_zu; : > /fake/aktiv
einrichten /dev/loop6 >/tmp/o 2>&1 && rot "unvollstaendige Kopie angenommen"; rm -f /usr/local/bin/cp
grep -q 'nicht vollstaendig' /tmp/o && [ ! -e $MERK ] && [ -s $DATA/db/base/1/1234 ] && ok "unvollstaendige Kopie erkannt, nichts umgeschaltet" || { cat /tmp/o; rot "Kopiepruefung"; }
# zu klein
alles_zu; img 6 40; mkfs.ext4 -q -F /dev/loop6; : > /fake/aktiv
einrichten /dev/loop6 >/tmp/o 2>&1 && rot "zu kleiner Stick angenommen"; grep -q 'zu wenig Platz' /tmp/o && [ ! -e $MERK ] && ok "zu kleiner Stick: abgelehnt, intern unveraendert" || { cat /tmp/o; rot "zu klein"; }

# --- 6b Fremde Ordner auf dem Stick bleiben Byte fuer Byte erhalten (zu wenig Platz UND genug Platz) -----------------
stick_fremd() { # <loop> <MB> <variante>: ext4-Stick mit fremden Daten, deren Pfad DVhub gern haette
  img $1 $2; mkfs.ext4 -q -F /dev/loop$1; mount /dev/loop$1 /fake/m2
  echo urlaub > /fake/m2/foto.txt
  case "$3" in
    db) mkdir -p /fake/m2/db/sub; echo fremd > /fake/m2/db/sub/a; echo mehr > /fake/m2/db/b ;;
    neu) mkdir -p /fake/m2/db.neu/x; echo fremd > /fake/m2/db.neu/x/a ;;
    kennung) echo "gehoert mir" > /fake/m2/DVHUB-DATENPLATTE ;;
  esac
  umount /fake/m2
}
stick_hash() { mount -o ro,noload /dev/loop$1 /fake/m2; (cd /fake/m2 && find . -printf '%p %y %m %s\n' | sort; find . -type f -exec md5sum {} + | sort) | md5sum; umount /fake/m2; }
for MB in 40 300; do for V in db neu kennung; do
  alles_zu; fixture_db; : > /fake/aktiv; stick_fremd 6 $MB $V; H=$(stick_hash 6); HI=$(cd $DATA/db && find . -type f ! -name postmaster.pid | sort | xargs cat | md5sum)
  einrichten /dev/loop6 >/tmp/o 2>&1 && rot "fremder Inhalt ($V, $MB MB) angenommen"
  [ "$(stick_hash 6)" = "$H" ] && [ ! -e $MERK ] && [ ! -e $U ] && ! eh $MP && [ -e /fake/aktiv ] && [ "$(cd $DATA/db && find . -type f ! -name postmaster.pid | sort | xargs cat | md5sum)" = "$HI" ] \
    && ok "fremd ($V, $MB MB): Stick Byte fuer Byte erhalten, nichts eingerichtet, DVhub laeuft weiter" || { cat /tmp/o; rot "fremd $V $MB MB veraendert"; }
  if [ "$MB" = 300 ]; then grep -q 'nicht von DVhub' /tmp/o && ok "fremd ($V): klare Meldung" || { cat /tmp/o; rot "Meldung $V"; }; fi
done; done
# Eigene Spur aus einem abgebrochenen Lauf (db.neu + Spurdatei) wird aufgeraeumt, die Einrichtung klappt.
alles_zu; fixture_db; : > /fake/aktiv; img 6 300; mkfs.ext4 -q -F /dev/loop6; mount /dev/loop6 /fake/m2
mkdir -p /fake/m2/db.neu/base; echo halb > /fake/m2/db.neu/base/x; echo dvhub-datenplatte-spur > /fake/m2/db.neu.dvhub; echo fest > /fake/m2/foto.txt; umount /fake/m2
einrichten /dev/loop6 >/tmp/o 2>&1 || { cat /tmp/o; rot "eigene Spur: Einrichten"; }
[ -s $MP/db/PG_VERSION ] && [ ! -e $MP/db/base/x ] && [ ! -e $MP/db.neu ] && [ ! -e $MP/db.neu.dvhub ] && [ "$(cat $MP/foto.txt)" = fest ] && ok "eigene Spur eines abgebrochenen Laufs (db.neu): aufgeraeumt, Rest unberuehrt" || { cat /tmp/o; rot "eigene Spur"; }
alles_zu
# zurueck: Reste eines frueheren Laufs (db.alt) werden nicht ueberschrieben/verschachtelt.
alles_zu; fixture_db; : > /fake/aktiv; img 2 300; mkfs.ext4 -q -F /dev/loop2; einrichten /dev/loop2 >/dev/null 2>&1 || rot "Einrichten fuer db.alt-Test"
mkdir -p $DATA/db.alt; echo einzige > $DATA/db.alt/rest
$D zurueck >/tmp/o 2>&1 && rot "zurueck trotz db.alt angenommen"
[ "$(cat $DATA/db.alt/rest)" = einzige ] && [ -e $MERK ] && [ ! -e $DATA/db.alt/db ] && ok "zurueck: vorhandenes db.alt wird nicht angefasst, abgelehnt" || { cat /tmp/o; rot "db.alt"; }
rm -rf $DATA/db.alt

# --- 7 Einrichten VOR der ersten Datenbank ---------------------------------------------------------------------------
alles_zu; rm -rf $DATA/db; img 6 300
einrichten /dev/loop6 --formatieren --ja-loeschen=/dev/loop6 </dev/null >/tmp/o 2>&1 || { cat /tmp/o; rot "frisch einrichten"; }
[ "$(blkid -o value -s TYPE /dev/loop6)" = ext4 ] && grep -q '^anlegen=ja' $MP/DVHUB-DATENPLATTE && [ ! -e $MP/db ] && [ ! -e $DATA/db ] && ok "frisch: Stick formatiert (ausdruecklich), nichts kopiert, Anlage auf dem Stick verlangt" || { cat /tmp/o; rot "frisch"; }
[ ! -e /fake/aktiv ] && ok "DVhub war aus und bleibt aus (postinst startet es)" || rot "Dienst gestartet"
alles_zu

# --- 8 Dienst-Sicht: eingehaengter Stick muss im Dienst sichtbar werden --------------------------------------------
mkdir -p /fake/proc/42 /fake/proc/43; echo "1 2 3:4 / /data/datenplatte rw - ext4 x y" > /fake/proc/42/mountinfo; echo "1 2 3:4 / /data rw - ext4 x y" > /fake/proc/43/mountinfo
echo "id=x" > $MERK; : > /fake/aktiv; : > /fake/systemctl.log
echo 42 > /fake/mainpid; DVHUB_PROC=/fake/proc $D sync; ! grep -q restart /fake/systemctl.log && ok "sync: Dienst sieht den Stick, kein Neustart" || rot "unnoetiger Neustart"
echo 43 > /fake/mainpid; DVHUB_PROC=/fake/proc $D sync >/tmp/o; grep -q 'restart --no-block dvhub.service' /fake/systemctl.log && ok "sync: Dienst sieht den Stick nicht, gezielter Neustart" || rot "kein Neustart"
rm -f $MERK /fake/mainpid /fake/aktiv

# --- 9 Stick fehlt: status, zurueck ------------------------------------------------------------------------------
alles_zu; fixture_db; : > /fake/aktiv; img 2 300; mkfs.ext4 -q -F /dev/loop2; einrichten /dev/loop2 >/dev/null 2>&1 || rot "Einrichten fuer Stick-Fehlt-Test"
systemctl stop dvhub.service; umount $MP
$D status >/tmp/o 2>&1 && rot "status meldet ok ohne Stick"; grep -q 'Stick fehlt' /tmp/o && ok "status: Stick fehlt, klar gemeldet" || { cat /tmp/o; rot "status"; }
$D zurueck >/tmp/o 2>&1 && rot "zurueck ohne Stick"; grep -q 'aufgeben' /tmp/o && [ -e $MERK ] && ok "zurueck ohne Stick: abgelehnt, Hinweis auf aufgeben" || rot "zurueck ohne Stick"
[ "$(ls -A $MP | wc -l)" = 0 ] && ok "Mountpunkt ohne Stick bleibt leer (nichts auf die interne Platte geschrieben)" || rot "Mountpunkt nicht leer"

# --- 10 purge loescht nie Daten auf dem Stick ----------------------------------------------------------------------
mount -o noatime /dev/loop2 $MP; echo bleibt > $MP/datei2
( cd $MP && exec sleep 30 ) & sleep 0.5       # haelt den Stick besetzt: Aushaengen scheitert
sh /t/deb/debian/postrm purge >/tmp/o 2>&1
[ "$(cat $MP/datei2 2>/dev/null)" = bleibt ] && [ -s $MP/db/PG_VERSION ] && ok "purge bei besetztem Stick: Daten auf dem Stick unberuehrt" || { cat /tmp/o; rot "purge hat auf dem Stick geloescht"; }
pkill sleep; sleep 0.3; umount -l $MP 2>/dev/null
mkdir -p $DATA $MP; mount -o noatime /dev/loop2 $MP; echo bleibt > $MP/datei3; echo id=x > $MERK
sh /t/deb/debian/postrm purge >/tmp/o 2>&1
mount /dev/loop2 /fake/m2 && [ "$(cat /fake/m2/datei3)" = bleibt ] && [ -s /fake/m2/db/PG_VERSION ] && [ ! -e $DATA ] && [ ! -e $U ] && ok "purge: Datenplatte ausgehaengt, /var/lib/dvhub weg, Stick komplett erhalten" || { cat /tmp/o; rot "purge"; }; umount /fake/m2

echo "ERGEBNIS datenplatte.sh: $n Pruefungen OK"
