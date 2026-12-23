#!/bin/bash
# voller-datentraeger.sh — post-update.sh bei vollem Datenträger: Startdatei, Drop-ins, Unit, sudoers und
# Vertrauensanker bleiben in der alten Fassung, nichts Halbes bleibt liegen, der Fehler steht im Protokoll.
# Nichts wird wirklich gefüllt: ein nachgemachtes install/cat bricht nach wenigen Bytes ab, printf/echo über BASH_ENV.
# root, install, stat, chown, Benutzer und systemctl sind Attrappen; geschrieben wird nur in einen Wegwerf-Ordner.
set -u
P=$(cd "$(dirname "$0")/.." && pwd -P)
W=$(mktemp -d) && [ -d "$W" ] || { echo "FEHLER: mktemp -d fehlgeschlagen"; exit 1; }
trap 'rm -rf "$W"' EXIT
rot=0; ok() { echo "OK   $*"; }; no() { echo "ROT  $*"; rot=1; }
mkdir -p "$W/paket/libexec" "$W/paket/release-keys" "$W/bin"; cp "$P/post-update.sh" "$W/paket/"; cp "$P/dvhub-start" "$P/dvhub-json" "$W/paket/libexec/"
echo "dvhub-release ssh-ed25519 AAAATESTTESTTESTTESTTESTTEST test" > "$W/paket/release-keys/allowed_signers"
att() { printf '#!/bin/sh\n%s\n' "$2" > "$W/bin/$1"; chmod 755 "$W/bin/$1"; }
att systemctl 'exit 3'
for n in chown sync runuser visudo userdel useradd getent; do att $n 'exit 0'; done
att id 'case "$1" in -u) echo 0;; dvhub) exit 0;; *) exit 1;; esac'
att stat 'case "$2" in %u) echo 0;; %U) echo dvhub;; %a) [ -x "$3" ] && echo 755 || echo 644;; esac'
att cat 'if [ $# = 0 ] && [ -n "${VOLL_CAT:-}" ]; then head -c 60; echo "cat: kein Platz" >&2; exit 1; fi; exec /bin/cat "$@"'
# install [-d] -o … -g … -m <modus> <quelle> <ziel>: nur innerhalb des Wegwerf-Ordners; Ziel mit $VOLL_ZIEL → halb, Fehler
cat > "$W/bin/install" <<'X'
#!/bin/sh
d=0; m=755
while [ $# -gt 0 ]; do case "$1" in -d) d=1; shift;; -o|-g) shift 2;; -m) m=$2; shift 2;; *) break;; esac; done
if [ $d = 1 ]; then case "$1" in "$W"/*) mkdir -p "$1";; esac; exit 0; fi
case "$2" in "$W"/*) ;; *) exit 1;; esac
if [ -n "${VOLL_ZIEL:-}" ]; then case "$2" in *"$VOLL_ZIEL"*) head -c 9 "$1" > "$2"; echo "install: kein Platz" >&2; exit 1;; esac; fi
cp "$1" "$2" && chmod "$m" "$2"
X
chmod 755 "$W/bin/install"
# mktemp im Zielordner scheitert ($VOLL_MKTEMP); ein mv über Dateisystemgrenzen (anderer Ordner) bricht dann halb ab.
att mktemp 'if [ -n "${VOLL_MKTEMP:-}" ]; then case "${1:-}" in *"$VOLL_MKTEMP"*) echo "mktemp: kein Platz" >&2; exit 1;; esac; fi; exec /usr/bin/mktemp "$@"'
att mv 'for z; do v=${q:-}; q=$z; done; if [ -n "${VOLL_MKTEMP:-}" ]; then case "$z" in *"$VOLL_MKTEMP"*) [ "$(dirname "$v")" = "$(dirname "$z")" ] || { head -c 9 "$v" > "$z"; echo "mv: kein Platz" >&2; exit 1; };; esac; fi; exec /bin/mv "$@"'
# Ab dem ersten Text mit $VOLL_TEXT scheitert jedes Schreiben in eine Datei (Ausgabe des Laufs geht durch eine Pipe).
cat > "$W/voll.sh" <<'X'
printf() { if [ -n "${VOLL_TEXT:-}" ] && [ -f /dev/stdout ] && { [ -n "${IST_VOLL:-}" ] || [[ "$*" == *"$VOLL_TEXT"* ]]; }; then IST_VOLL=1; builtin printf '[Service]\nExecStart=\n'; return 1; fi; builtin printf "$@"; }
echo() { if [ -n "${IST_VOLL:-}" ] && [ -f /dev/stdout ]; then return 1; fi; builtin echo "$@"; }
X

box() { # <name>: frische Box mit alten Fassungen aller Dateien
  B=$W/$1; U=$B/units; mkdir -p "$U/dvhub.service.d" "$U/system-postgresql.slice.d" "$B/libexec" "$B/etc" "$B/pg" "$B/opt/current/bin" "$B/var"
  printf '#!/bin/sh\n' > "$B/opt/current/bin/dvhub"; chmod 755 "$B/opt/current/bin/dvhub"; : > "$W/paket/dvhub-support-tunnel.sh"
  printf '{"telemetry":{"enabled":true,"database":{"host":"127.0.0.1"}},"support":{"localUser":{"enabled":false}}}\n' > "$B/etc/config.json"
  : > "$B/pg/postgresql@.service"; printf '[Service]\nUser=dvhub\n' > "$U/dvhub.service"
  for f in libexec/dvhub-start units/dvhub.service.d/50-dvhub-start.conf units/dvhub.service.d/10-dvhub-cpu.conf units/system-postgresql.slice.d/10-dvhub-cpu.conf units/dvhub-support-tunnel.service; do echo "ALTE FASSUNG $f" > "$B/$f"; done
}
lauf() { # [VAR=wert …]
  env W="$W" PATH="$W/bin:$PATH" BASH_ENV="$W/voll.sh" DVHUB_LIBEXEC="$B/libexec" DVHUB_UNIT_DIR="$U" DVHUB_PG_UNIT="$B/pg/postgresql@.service" \
    INSTALL_DIR="$B/opt" CONFIG_DIR="$B/etc" DATA_DIR="$B/var" SERVICE_USER=dvhub SERVICE_NAME=dvhub DVHUB_SUDOERS_FILE="$B/sudoers" \
    DVHUB_RELEASE_TRUST="$B/trust/allowed_signers" "$@" bash "$W/paket/post-update.sh" 2>&1 | /bin/cat > "$B/out"
  RC=${PIPESTATUS[0]}
}
alt() { [ "$(/bin/cat "$B/$1" 2>/dev/null)" = "ALTE FASSUNG $1" ]; }
reste() { find "$B" -name '*.neu-*'; }
gemeldet() { grep -qE '(FEHLER|WARNUNG).*'"$1" "$B/out"; }
pruefe() { # <Fall> <Datei> <Meldung>
  alt "$2" && ok "$1: alte Fassung bleibt" || no "$1: $2 ersetzt durch „$(head -c 60 "$B/$2" 2>/dev/null | tr '\n' ' ')“"
  [ -z "$(reste)" ] && ok "$1: nichts Halbes liegt herum" || no "$1: Rest $(reste)"
  gemeldet "$3" && ok "$1: gemeldet" || no "$1: keine Meldung ($(tail -n 2 "$B/out" | tr '\n' ' '))"
}
S=libexec/dvhub-start D=units/dvhub.service.d/50-dvhub-start.conf A=units/dvhub.service.d/10-dvhub-cpu.conf
DB=units/system-postgresql.slice.d/10-dvhub-cpu.conf SU=units/dvhub-support-tunnel.service

box gut; lauf
{ ! alt $S && ! alt $D && ! alt $A && ! alt $DB && ! alt $SU && [ -s "$B/sudoers" ] && [ -s "$B/trust/allowed_signers" ] && [ $RC = 0 ]; } \
  && ok "mit Platz: alles geschrieben" || { no "mit Platz: nicht alles geschrieben (rc=$RC)"; tail -n 5 "$B/out"; }
box start; lauf VOLL_ZIEL=libexec/dvhub-start; pruefe "dvhub-start" $S dvhub-start
[ $RC != 0 ] && ok "dvhub-start: Rückgabe ≠ 0" || no "dvhub-start: Rückgabe 0"
box dropin; lauf VOLL_ZIEL=50-dvhub-start.conf; pruefe "Drop-in ExecStart (Kopie)" $D Drop-in
box cpu; lauf VOLL_ZIEL=dvhub.service.d/10-dvhub-cpu.conf; pruefe "Drop-in CPU (Kopie)" $A CPUWeight
box text; lauf "VOLL_TEXT=Start über dvhub-start"; pruefe "Drop-in ExecStart (Zwischendatei)" $D Drop-in
box cputext; lauf "VOLL_TEXT=knapper Rechenzeit vor"; pruefe "Drop-in CPU (Zwischendatei)" $A CPUWeight
box dbtext; lauf "VOLL_TEXT=Rechenzeit nach DVhub"; pruefe "Drop-in CPU Datenbank (Zwischendatei)" $DB CPUWeight
box unit; lauf VOLL_CAT=1; pruefe "Fern-Support-Unit (Zwischendatei)" $SU dvhub-support-tunnel
box sudo; lauf "VOLL_TEXT=ALL=(root)"
[ ! -e "$B/sudoers" ] && ok "sudoers: keine halbe Datei angelegt" || no "sudoers: halbe Datei angelegt ($(wc -l < "$B/sudoers") Zeilen)"
gemeldet sudoers && ok "sudoers: gemeldet" || no "sudoers: keine Meldung"
box anker; lauf VOLL_ZIEL=trust/allowed_signers
[ ! -e "$B/trust/allowed_signers" ] && ok "Vertrauensanker: keine halbe Datei" || no "Vertrauensanker: halb angelegt („$(/bin/cat "$B/trust/allowed_signers")“)"
gemeldet Vertrauensanker && ok "Vertrauensanker: gemeldet" || no "Vertrauensanker: keine Meldung"
printf '#!/bin/sh\n# neue Fassung dvhub-vpn\n' > "$W/paket/libexec/dvhub-vpn"
box helfer; printf 'ALTE FASSUNG libexec/dvhub-vpn\n' > "$B/libexec/dvhub-vpn"; lauf VOLL_MKTEMP=libexec/dvhub-vpn
alt libexec/dvhub-vpn && ok "Hilfsskript: alte Fassung bleibt" || no "Hilfsskript: ersetzt durch „$(/bin/cat "$B/libexec/dvhub-vpn" 2>/dev/null)“"
gemeldet dvhub-vpn && ok "Hilfsskript: gemeldet" || no "Hilfsskript: keine Meldung"
exit $rot
