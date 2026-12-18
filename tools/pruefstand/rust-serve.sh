#!/bin/sh
# Rust-DVhub im Prüfstand (Entscheidung P00 zu WUNSCH-P20-2): Container OHNE Netz (--network none) im Colima-Profil
# rs-build (Rückfall dvhub-build); erreichbar nur über 127.0.0.1:<port> des Macs:
#   Mac 127.0.0.1:<port> --(Lima-Weiterleitung)--> VM 127.0.0.1:<port> --(uds-relay, --network host)-->
#   Unix-Socket im Volume <name>-sock --(uds-relay im Netz-losen Container)--> dvhub serve 127.0.0.1:<port>
# Anfragen kommen bei dvhub als 127.0.0.1 an; nach außen gibt es keine Route (nur lo im Container).
# Simulator (dvhub-sim, eingefrorene Zeit) läuft im selben Container; DB nur per Unix-Socket-Volume (PRUEFSTAND_PG_SOCK_VOL).
#
#   tools/pruefstand/rust-serve.sh start <name> <port> [dvhub-serve-Optionen …]
#   tools/pruefstand/rust-serve.sh stop  <name>
# Umgebung:
#   PRUEFSTAND_MOUNTS      Doppelpunkt-Liste von Mac-Pfaden, die unter GLEICHEM Pfad eingehängt werden (Config, public/,
#                          Profile, Datenverzeichnis); das Repo ist immer dabei (nur lesend). Schreibbar: PRUEFSTAND_RW.
#   PRUEFSTAND_SIM         "<port> <freeze-t-s>" startet dvhub-sim --listen 127.0.0.1:<port> --freeze-t-s <t>
#   PRUEFSTAND_PG_SOCK_VOL Volume mit dem Postgres-Socket (wird unter /run/postgresql eingehängt)
#   PRUEFSTAND_ENV         Leerzeichen-Liste KEY=WERT für dvhub (z. B. "TZ=Europe/Berlin DV_DATA_DIR=/pfad");
#                          DVHUB_PRUEF_AUSFUEHRER=1 ist immer gesetzt und nicht abschaltbar (P16 führt nichts aus)
#   PRUEFSTAND_BIN         Programm im target-Volume (Vorgabe /target/debug/dvhub)
#   PRUEFSTAND_NUR_PRUEFEN 1 = nur die Pfad-Prüfung (unten), keine Container starten
# Pfad-Prüfung vor dem Start (Runde 7): Colima teilt nur /Users – ein Mac-Pfad außerhalb (z. B. /private/tmp) kommt im
# Container als LEERES Verzeichnis an, dvhub lief dann still mit leerer Config. Darum: jede Einhängung, die Config
# (--config, DV_APP_CONFIG), public/ und Profile (--public/--profiles, DVHUB_PUBLIC_DIR/DVHUB_PROFILES_DIR) müssen auf
# dem Mac da und im Container gleich lesbar sein, DV_DATA_DIR zusätzlich beschreibbar – sonst Abbruch mit Meldung.
# Rigs (Config, Daten) unter ~/.worktrees/<wt>/ ablegen, nicht unter /tmp.
# Vorher bauen: scripts/in-builder.sh cargo build -p dvhub -p dvhub-sim  (Binaries aus dem target-Volume des Worktrees,
# /target/debug, glibc/aarch64; Volume wie in-builder.sh: rs-target-<NN> bzw. DVHUB_RS_TARGET_VOL).
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
IMAGE=${DVHUB_RS_BUILDER:-dvhub-rs-builder:m1}
if [ -z "${DOCKER_HOST:-}" ]; then
  for p in rs-build dvhub-build; do
    if [ -S "$HOME/.colima/$p/docker.sock" ]; then DOCKER_HOST="unix://$HOME/.colima/$p/docker.sock"; export DOCKER_HOST; break; fi
  done
fi
cmd=${1:-}; name=${2:-}
[ -n "$name" ] || { echo "rust-serve.sh start|stop <name> [port …]" >&2; exit 2; }
case "$name" in (*[!a-z0-9-]*) echo "Name nur a-z0-9-" >&2; exit 2;; esac
if [ "$cmd" = stop ]; then
  docker rm -f "$name-fwd" "$name-app" >/dev/null 2>&1 || true
  docker volume rm "$name-sock" >/dev/null 2>&1 || true
  exit 0
fi
[ "$cmd" = start ] || { echo "start|stop" >&2; exit 2; }
port=${3:?Port fehlt}; shift 3
case "$port" in (18099|8503|8504|27*|28*) echo "Port $port ist gesperrt" >&2; exit 2;; esac
base=$(basename "$ROOT")
case "$base" in (rs-*) tvol="rs-target-${base#rs-}";; (*) tvol="rs-target-$(printf %s "$base" | tr -c 'a-zA-Z0-9_.-' '-')";; esac
tvol=${DVHUB_RS_TARGET_VOL:-$tvol}
mounts="-v $ROOT:$ROOT:ro -v $tvol:/target:ro"
# Zu prüfende Pfade: "<art> <pfad>" je Zeile; art r = lesbar, w = lesbar + beschreibbar.
need=""
add_need() { [ -n "$2" ] && need="$need
$1 $2"; }
old_ifs=$IFS; IFS=:
for m in ${PRUEFSTAND_MOUNTS:-}; do [ -n "$m" ] && { mounts="$mounts -v $m:$m:ro"; add_need r "$m"; }; done
for m in ${PRUEFSTAND_RW:-}; do [ -n "$m" ] && { mounts="$mounts -v $m:$m"; add_need w "$m"; }; done
IFS=$old_ifs
pg=""; [ -n "${PRUEFSTAND_PG_SOCK_VOL:-}" ] && pg="-v ${PRUEFSTAND_PG_SOCK_VOL}:/run/postgresql"
envs=""; data_dir=""; cfg=""
for e in ${PRUEFSTAND_ENV:-}; do
  envs="$envs -e $e"
  case "$e" in
    (DV_DATA_DIR=*) data_dir=${e#*=}; add_need w "$data_dir";;
    (DV_APP_CONFIG=*) cfg=${e#*=}; add_need r "$cfg";;
    (DVHUB_PUBLIC_DIR=*|DVHUB_PROFILES_DIR=*) add_need r "${e#*=}";;
  esac
done
prev=""
for a in "$@"; do
  case "$prev" in (--config) cfg=$a; add_need r "$a";; (--public|--profiles) add_need r "$a";; esac
  case "$a" in (--config=*) cfg=${a#*=}; add_need r "$cfg";; (--public=*|--profiles=*) add_need r "${a#*=}";; esac
  prev=$a
done
# 1) auf dem Mac vorhanden; je Pfad Art und Eintragszahl (Verzeichnis) als Erwartung für den Container.
expect=""; err=""
while read -r art p; do
  [ -n "$p" ] || continue
  case "$p" in (/*) ;; (*) err="$err
  $p: Pfad nicht absolut (im Container gilt -w $ROOT)";; esac
  if [ -f "$p" ]; then expect="$expect
$art f 0 $p"
  elif [ -d "$p" ]; then expect="$expect
$art d $(ls -A "$p" | wc -l | tr -d ' ') $p"
  else err="$err
  $p: fehlt auf dem Mac"; fi
done <<EOT
$need
EOT
if [ -n "$err" ]; then printf 'rust-serve.sh: Pfade fehlen, Start abgebrochen:%s\n' "$err" >&2; exit 1; fi
# 2) im Container mit denselben Einhängungen: gleiche Art, lesbar, Verzeichnis nicht leer, wenn es auf dem Mac
#    Einträge hat (ein nicht geteilter Pfad kommt als leeres Verzeichnis an), w = beschreibbar.
if [ -n "$expect" ]; then
  # shellcheck disable=SC2086
  bad=$(printf '%s\n' "$expect" | docker run --rm -i --network none $mounts "$IMAGE" sh -c '
    while read -r art typ n p; do
      [ -n "$p" ] || continue
      if [ "$typ" = f ]; then
        { [ -f "$p" ] && [ -r "$p" ]; } || { echo "  $p: Datei im Container nicht lesbar (kommt als $( [ -d "$p" ] && echo Verzeichnis || echo nichts) an)"; continue; }
      else
        { [ -d "$p" ] && [ -r "$p" ]; } || { echo "  $p: Verzeichnis im Container nicht lesbar"; continue; }
        if [ "$n" -gt 0 ] && [ -z "$(ls -A "$p" 2>/dev/null)" ]; then echo "  $p: Verzeichnis im Container nicht lesbar (leer, auf dem Mac $n Einträge)"; continue; fi
      fi
      if [ "$art" = w ]; then
        t="$p/.rust-serve-schreibprobe"; [ "$typ" = f ] && t="$p"
        if [ "$typ" = d ]; then { : > "$t" && rm -f "$t"; } 2>/dev/null || echo "  $p: im Container nicht beschreibbar (über PRUEFSTAND_RW einhängen)"; fi
      fi
    done') || { echo "rust-serve.sh: Pfad-Prüfung im Container lief nicht (Image $IMAGE, Docker $DOCKER_HOST)" >&2; exit 1; }
  if [ -n "$bad" ]; then
    printf 'rust-serve.sh: Pfade im Container nicht lesbar, Start abgebrochen:\n%s\n' "$bad" >&2
    echo "  Colima teilt nur /Users – Rigs unter ~/.worktrees/<wt>/ ablegen (nicht /tmp, /private/tmp)." >&2
    exit 1
  fi
fi
if [ -z "$data_dir" ] && [ -n "$cfg" ] && [ ! -w "$(dirname "$cfg")" ]; then
  echo "rust-serve.sh: Warnung – ohne DV_DATA_DIR schreibt dvhub in $(dirname "$cfg") (nicht beschreibbar)" >&2
fi
echo "rust-serve.sh: Pfade im Container lesbar ($(printf '%s\n' "$expect" | grep -c . | tr -d ' ') geprüft)"
[ "${PRUEFSTAND_NUR_PRUEFEN:-0}" = 1 ] && exit 0
bin=${PRUEFSTAND_BIN:-/target/debug/dvhub}
docker run --rm -v "$tvol":/target:ro "$IMAGE" test -x "$bin" \
  || { echo "$bin fehlt im Volume $tvol (erst bauen: scripts/in-builder.sh cargo build -p dvhub -p dvhub-sim)" >&2; exit 1; }
sim=""
if [ -n "${PRUEFSTAND_SIM:-}" ]; then
  sp=${PRUEFSTAND_SIM%% *}; st=${PRUEFSTAND_SIM#* }
  sim="/target/debug/dvhub-sim --listen 127.0.0.1:$sp --freeze-t-s $st & "
fi
args=""; for a in "$@"; do args="$args '$(printf %s "$a" | sed "s/'/'\\\\''/g")'"; done
docker rm -f "$name-fwd" "$name-app" >/dev/null 2>&1 || true
docker volume create "$name-sock" >/dev/null
# shellcheck disable=SC2086
# DVHUB_PRUEF_AUSFUEHRER=1 (WUNSCH-P16-3 Nr. 3): P16 führt im Prüfstand nichts aus (Neustart, VPN, Support-Helfer);
# nach $envs, damit PRUEFSTAND_ENV es nicht abschalten kann.
docker run -d --name "$name-app" --network none -e TZ=Europe/Berlin $envs -e DVHUB_PRUEF_AUSFUEHRER=1 $mounts $pg \
  -v "$name-sock":/sock -w "$ROOT" "$IMAGE" sh -c "$sim python3 $ROOT/tools/pruefstand/uds-relay.py unix2tcp /sock/http.sock 127.0.0.1:$port & exec $bin serve --listen 127.0.0.1:$port $args" >/dev/null
docker run -d --name "$name-fwd" --network host -v "$name-sock":/sock -v "$ROOT:$ROOT:ro" "$IMAGE" \
  python3 "$ROOT/tools/pruefstand/uds-relay.py" tcp2unix "127.0.0.1:$port" /sock/http.sock >/dev/null
echo "$name: http://127.0.0.1:$port (Container ohne Netz; Logs: docker logs $name-app)"
