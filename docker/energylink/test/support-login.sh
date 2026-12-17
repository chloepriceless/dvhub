#!/bin/bash
# support-login.sh <image> — Shell-Test für den Fern-Support-Login (setup_support_login in dvhub-energylink.sh):
# Freigabe (SUP_READY → DVHUB_SUPPORT_SSHD_READY=1) gibt es nur im Normalfall; abgeschaltet, kaputte Config und
# Verweis statt Datei geben NICHT frei und fassen die Ziele von Verweisen nie an. Läuft ohne Netz im Image
# (alpine, root, ssh-keygen/jq/sshd wie auf dem Gerät), Funktionsblock wird aus dem echten Skript ausgeschnitten.
# MUTANT=m1|m2|m3|m4 baut je einen Fehler in den Block ein (Gegenprobe: das Ergebnis MUSS rot sein).
. "$(dirname "$0")/lib.sh"
IMG=$1; SK=$(cd "$(dirname "$0")/.." && pwd)/dvhub-energylink.sh
# Ordner im Arbeitsbaum: nur eingebundene Pfade sieht die Bau-VM.
TMPD=$(cd "$(dirname "$0")/../../.." && pwd)/bench-out/p19/tmp; mkdir -p "$TMPD"
W=$(mktemp -d "$TMPD/suplogin.XXXXXX"); trap 'rm -rf "$W"' EXIT
awk '/^# Fern-Support, zweiter Teil/{a=1} a&&/^prepare_app\(\) \{/{exit} a' "$SK" > "$W/block.sh"
[ "$(wc -l < "$W/block.sh")" -gt 50 ] || { echo "Funktionsblock nicht gefunden in $SK" >&2; exit 2; }
mut() { python3 -I - "$W/block.sh" "$1" "$2" <<'PY'
import sys; p, a, b = sys.argv[1:4]; s = open(p).read(); assert a in s, a; open(p, "w").write(s.replace(a, b, 1))
PY
}
case "${MUTANT:-}" in
  m1) mut '.support.localUser.enabled == false' '.support.localUser.enabled == "nie"' ;;       # abgeschaltet wird ignoriert
  m2) mut 'if type != "object" then "?"' 'if type != "object" then "1"' ;;                       # kaputte Config zählt als an
  m3) mut 'if [ -L "$SUP_DIR/$f" ]; then' 'if false; then'; mut '[ -f "$1" ] && [ ! -L "$1" ] && [ -s "$1" ]' '[ -s "$1" ]'   # Verweise auf Schlüsseldateien werden nirgends erkannt
      mut 'if [ -L "$f" ] || ! chmod "$m" "$f"; then' 'if ! chmod "$m" "$f"; then' ;;
  m4) mut 'if [ -L "$f" ]; then return 1; fi' ':' ;;                                             # sup_put schreibt durch Verweise
  "") ;; *) echo "MUTANT m1..m4" >&2; exit 2 ;;
esac
cat > "$W/case.sh" <<'CASE'
. /w/block.sh
log() { :; }
APP_DATA=/t/app; CONFIG_PATH=/t/config.json; RUN_USER=dvhub
prep() { # <config-inhalt>
  rm -rf /t; mkdir -p /t/app/support; printf '%s' "$1" > /t/config.json; cd /t/app/support
  for k in relay_id_ed25519 sshd_host_ed25519; do ssh-keygen -q -t ed25519 -N '' -f $k; done
  printf '[x]:1 %s\n' "$RELAY_HOSTKEY" > known_hosts; echo '{}' > relay.json
  echo "$SUPPORT_PUBKEY" > support_authorized_keys; echo VOR > /t/opfer; chown -R dvhub:dvhub /t/app; chmod 700 .; cd /
}
fall() { # <name> <erwartet READY>
  setup_support_login 1; r=$SUP_READY
  echo "FALL $1 READY=$r erwartet=$2 authkeys=$([ -e /t/app/support/support_authorized_keys ] && echo da || echo weg) opfer=$(cat /t/opfer 2>/dev/null)"
}
prep '{"httpPort":8080}';                                                     fall normal 1
sshd -t -f /t/app/support/sshd_config 2>/dev/null && echo "FALL sshd-t OK" || echo "FALL sshd-t ROT"
prep '{"support":{"localUser":{"enabled":false}}}';                           fall abgeschaltet 0
prep '[1,2]'; rm -f /t/app/support/support_authorized_keys;                    fall config-array 0
prep '{kaputt'; rm -f /t/app/support/support_authorized_keys;                  fall config-unlesbar 0
prep '{}'; ln -sf /etc/passwd /t/app/support/relay_id_ed25519.pub;            fall verweis-schluessel 0
prep '{}'; rm /t/app/support/sshd_config 2>/dev/null; ln -s /t/opfer /t/app/support/sshd_config; fall verweis-sshd_config 0
prep '{}'; rm -f /t/app/support/support_authorized_keys; ln -s /t/opfer /t/app/support/support_authorized_keys; fall verweis-authkeys 0
CASE
OUT=$(docker run --rm --network none --entrypoint bash -v "$W:/w:ro" "$IMG" /w/case.sh 2>&1)
echo "$OUT" | sed 's/^/     /'
while read -r _ name rest; do
  case "$name" in
    sshd-t) [ "${rest:-}" = OK ] && ok "sshd -t gültig" || no "sshd -t ungültig" ;;
    *) got=$(sed -n 's/.*READY=\([01]\).*/\1/p' <<<"$rest"); want=$(sed -n 's/.*erwartet=\([01]\).*/\1/p' <<<"$rest")
       [ "$got" = "$want" ] && ok "$name: READY=$got" || no "$name: READY=$got statt $want"
       case "$name" in verweis-sshd_config|verweis-authkeys) grep -q 'opfer=VOR$' <<<"$rest" && ok "$name: Ziel des Verweises unverändert" || no "$name: Ziel des Verweises überschrieben" ;; esac
       case "$name" in abgeschaltet|config-*) grep -q 'authkeys=weg' <<<"$rest" && ok "$name: kein Support-Schlüssel auf der Platte (abgeschaltet: entfernt, Config kaputt: nichts angelegt)" || no "$name: Support-Schlüssel liegt noch da" ;; esac ;;
  esac
done < <(grep '^FALL ' <<<"$OUT")
[ "$pass" -ge 10 ] || no "zu wenige Fälle ausgewertet ($pass)"
ende
