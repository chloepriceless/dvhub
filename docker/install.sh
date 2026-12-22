#!/bin/sh
# DVhub als Docker-Suite installieren (DVhub + TimescaleDB). Seit 1.1 ohne EOS-Container: der Planer (OHMRAKEL)
# rechnet in DVhub; ein EOS-Container aus 1.0.x wird beim Update entfernt (--remove-orphans).
#
#   curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash
#
# Optionen (nach „bash -s --“):
#   --dir <pfad>     Installationsordner (Standard: ./dvhub)
#   --tag <tag>      DVhub-Image-Tag (Standard: latest; z. B. 1.1.0 fest). Rückweg auf 1.0.x: von Hand, README
#   --no-eos         ohne Wirkung seit 1.1 (es gibt keinen EOS-Container mehr); bleibt für alte Aufrufe
#   --port <port>    Webport von DVhub (Standard: 8080)
#
# Nach einem erfolgreichen Update entfernt der Installer die alten, nicht mehr
# benannten Images dieser Suite (DVHUB_KEEP_OLD_IMAGES=1 oder eine Datei
# .keep-old-images im Ordner schaltet das ab).
#
# Idempotent: ein zweiter Lauf im selben Ordner behält .env (Passwörter!) und
# die Daten; er holt compose.yml neu und aktualisiert die Images.
set -eu

REPO_RAW="${DVHUB_REPO_RAW:-https://raw.githubusercontent.com/chloepriceless/dvhub/main}"
DIR="./dvhub"
TAG=""
NO_EOS=0
PORT=""

while [ $# -gt 0 ]; do
  case "$1" in
    --dir) DIR="$2"; shift 2 ;;
    --tag) TAG="$2"; shift 2 ;;
    --no-eos) NO_EOS=1; shift ;;
    --port) PORT="$2"; shift 2 ;;
    -h|--help) sed -n '2,18p' "$0" 2>/dev/null || true; exit 0 ;;
    *) echo "Unbekannte Option: $1" >&2; exit 2 ;;
  esac
done

say() { printf '\033[1;36m[dvhub]\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m[dvhub]\033[0m %s\n' "$*" >&2; exit 1; }

command -v docker >/dev/null 2>&1 || die "Docker fehlt — https://docs.docker.com/engine/install/"
docker compose version >/dev/null 2>&1 || die "Docker Compose (Plugin) fehlt — https://docs.docker.com/compose/install/linux/"
docker info >/dev/null 2>&1 || die "Docker läuft nicht oder keine Rechte (als root oder Mitglied der Gruppe docker ausführen)"
command -v curl >/dev/null 2>&1 || die "curl fehlt"

# Compose ≥ 2.23: die DB-Einrichtung steckt als „configs.content“ in compose.yml.
CV="$(docker compose version --short 2>/dev/null | sed 's/^v//')"
CMAJ="$(echo "$CV" | cut -d. -f1)"; CMIN="$(echo "$CV" | cut -d. -f2)"
if [ "${CMAJ:-0}" -lt 2 ] || { [ "${CMAJ:-0}" -eq 2 ] && [ "${CMIN:-0}" -lt 23 ]; }; then
  die "Docker Compose $CV ist zu alt — mindestens 2.23 nötig (Docker aktualisieren)"
fi

# Rückweg auf 1.0.x geht nur von Hand (README, „Docker“): 1.0.x braucht seine eigene compose.yml mit EOS-Container.
# Ein ausdrückliches --tag gilt für alle compose-Aufrufe (exportiert, schlägt .env und eine alte Umgebung).
[ -n "$TAG" ] && export DVHUB_TAG="$TAG"
# Reste des EOS-Containers aus 1.0.x (eigene Überlagerung oder compose.eos-localnative.yml): compose bräche ohne
# erkennbaren Grund ab oder startete einen EOS-Container ohne sein Wächter-Skript. Darum vorher prüfen und sagen, was
# weg muss. Gelöscht oder umgeschrieben wird nichts.
eos_rest() { # eos_rest DATEI — wahr, wenn sie den alten Dienst eos anpasst (ohne eigenes Image) oder den Wächter startet
  awk '
    /^[[:space:]]*(#.*)?$/ { next }
    /dvhub-eos-watch\.py/ { watch = 1 }
    { match($0, /^[[:space:]]*/); ind = RLENGTH }
    ind == 0 { svc = ($0 ~ /^services:[[:space:]]*(#.*)?$/); si = 0; in_eos = 0; next }
    !svc { next }
    si == 0 { si = ind }
    ind == si {
      in_eos = ($0 ~ /^[[:space:]]*["\047]?eos["\047]?[[:space:]]*:/)
      if (in_eos) { eos = 1; ki = 0; if ($0 ~ /(image|build|extends)[[:space:]]*:/) own = 1 }
      next
    }
    in_eos { if (ki == 0) ki = ind; if (ind == ki && $0 ~ /^[[:space:]]*(image|build|extends)[[:space:]]*:/) own = 1 }
    END { exit !(eos && (!own || watch)) }
  ' "$1"
}
envwert() { # envwert KEY — letzter Wert aus der .env im Ordner, ohne Anführungszeichen und Kommentar
  [ -f "$DIR/.env" ] || return 0
  sed -n "s/^[[:space:]]*\(export[[:space:]]\{1,\}\)\{0,1\}$1[[:space:]]*=[[:space:]]*//p" "$DIR/.env" | tail -n 1 \
    | tr -d '\r' | sed 's/[[:space:]]\{1,\}#.*$//; s/[[:space:]]*$//; s/^"\(.*\)"$/\1/; s/^'\''\(.*\)'\''$/\1/'
}
eos_reste_pruefen() {
  quelle="Umgebungsvariable COMPOSE_FILE"; liste="${COMPOSE_FILE:-}"
  if [ -z "$liste" ]; then liste="$(envwert COMPOSE_FILE)"; quelle="$DIR/.env (Zeile COMPOSE_FILE)"; fi
  if [ -n "$liste" ]; then
    sep="${COMPOSE_PATH_SEPARATOR:-$(envwert COMPOSE_PATH_SEPARATOR)}"
    dateien="$(printf '%s' "$liste" | tr "${sep:-:}" '\n')"
  else   # ohne COMPOSE_FILE lädt compose neben compose.yml die erste vorhandene Überlagerung
    dateien=""
    for f in compose.override.yml compose.override.yaml docker-compose.override.yml docker-compose.override.yaml; do
      if [ -f "$DIR/$f" ]; then dateien="$f"; break; fi
    done
  fi
  funde=""
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    case "$f" in /*) p="$f" ;; *) p="$DIR/${f#./}" ;; esac
    if [ "${f##*/}" = compose.eos-localnative.yml ]; then
      funde="$funde
  - $quelle bindet $f ein: diesen Eintrag dort streichen (bleibt nur compose.yml, kann COMPOSE_FILE ganz weg)."
    elif [ -f "$p" ] && ! [ "$p" -ef "$DIR/compose.yml" ] && eos_rest "$p"; then
      funde="$funde
  - $p: den Block services.eos entfernen. Steht sonst nichts darin, die Datei umbenennen (mv $p $p.1.0)${liste:+ und ihren Eintrag aus $quelle streichen}."
    fi
  done <<EOF
$dateien
EOF
  [ -z "$funde" ] || die "EOS rechnet seit 1.1 in DVhub mit, einen EOS-Container gibt es nicht mehr. Nichts geändert. Bitte zuerst:$funde
Für den Rückweg auf 1.0.x vorher eine Kopie der Dateien aufheben. Danach den Installer erneut ausführen."
}
eos_reste_pruefen
# Vor jeder Änderung: welches DVhub-Image würde compose starten? Geprüft in einer Wegwerf-Kopie des Ordners (seine
# Dateien: .env, compose.override.yml …) mit der neuen compose.yml — compose wählt dort Dateien und Umgebung genau
# wie später bei pull/up (kein eigenes -f; COMPOSE_FILE aus Umgebung oder .env gilt mit). Erst danach echt ersetzen.
PRUEF="$(mktemp -d)"
trap 'rm -rf "$PRUEF"' EXIT
if [ -d "$DIR" ]; then find "$DIR" -maxdepth 1 \( -type f -o -type l \) -exec cp -pL {} "$PRUEF/" \; ; fi   # -L: verlinkte .env mit ihrem Inhalt
say "Lade compose.yml"
curl -fsSL -o "$PRUEF/compose.yml.neu" "$REPO_RAW/docker/compose.yml"
cp "$PRUEF/compose.yml.neu" "$PRUEF/compose.yml"
if [ ! -f "$PRUEF/.env" ]; then   # Erstinstallation: .env wie unten aus der Vorlage, Passwörter nur als Platzhalter
  curl -fsSL -o "$PRUEF/.env" "$REPO_RAW/docker/.env.example"
  printf 'DB_ADMIN_PASSWORD=pruefen\nDVHUB_DB_PASSWORD=pruefen\n' >> "$PRUEF/.env"
fi
DVHUB_IMG="$(cd "$PRUEF" && docker compose config --format json 2>/dev/null \
  | awk '/^    "dvhub": \{/ {f=1} f && /^      "image": / {sub(/^      "image": "/, ""); sub(/",?$/, ""); print; exit}')" || true
[ -n "$DVHUB_IMG" ] || die "DVhub-Image nicht ermittelbar (docker compose config) — nichts geändert"
# Tag: ohne @digest-Anhang, nur nach dem letzten „/“ (ein Registry-Port ist kein Tag); ohne Tag gilt latest.
IMG_NAME="${DVHUB_IMG%%@*}"; IMG_NAME="${IMG_NAME##*/}"
case "$IMG_NAME" in *:*) IMG_TAG="${IMG_NAME##*:}" ;; *) IMG_TAG=latest ;; esac
case "$IMG_TAG" in
  1.0|1.0.*) die "DVhub $IMG_TAG (1.0.x) installiert dieser Installer nicht — Rückweg auf 1.0.x von Hand (README, Abschnitt Docker); auf 1.1 wechseln: --tag latest" ;;
esac

mkdir -p "$DIR"
cd "$DIR"
say "Ordner: $(pwd), Image $DVHUB_IMG"
cp "$PRUEF/compose.yml.neu" compose.yml.new
mv compose.yml.new compose.yml

rand() { (openssl rand -hex 24 2>/dev/null) || (head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n'); }
# .env neu schreiben: Zwischendatei mit den Rechten der .env (cp -p; sonst
# tauschte mv die 600 der Passwortdatei gegen die umask-Rechte), dann atomar
# umbenennen — ein Abbruch lässt die alte .env vollständig stehen.
envrewrite() { # envrewrite SED-SKRIPT
  rm -f .env.tmp && cp -p .env .env.tmp && sed "$1" .env > .env.tmp && mv .env.tmp .env
}
setenv() { # setenv KEY VALUE — Zeile ersetzen oder anhängen
  if grep -q "^$1=" .env; then
    envrewrite "s|^$1=.*|$1=$2|"
  else
    printf '%s=%s\n' "$1" "$2" >> .env
  fi
}

if [ -f .env ]; then
  say ".env vorhanden — Passwörter und Einstellungen bleiben"
else
  say "Lege .env an (zufällige Passwörter)"
  curl -fsSL -o .env "$REPO_RAW/docker/.env.example"
  setenv DB_ADMIN_PASSWORD "$(rand)"
  setenv DVHUB_DB_PASSWORD "$(rand)"
  chmod 600 .env
fi
# Update (2026-10-15): die Versionen, die DVhub vorgibt, mit der neuen
# .env.example abgleichen — die .env bleibt sonst auf den Ständen der
# Erstinstallation stehen. EOS folgt der Vorgabe (DVhub bestimmt, welches EOS
# passt); TimescaleDB nur aufwärts und nur bei gleicher PostgreSQL-Hauptversion
# (eine neuere Datenbank lässt sich nicht zurückstufen; die Erweiterung hebt
# DVhub beim Start selbst an). Eigene Stände: DVHUB_PIN_VERSIONS=1 in .env.
if [ -f .env ] && [ "$(grep '^DVHUB_PIN_VERSIONS=' .env | cut -d= -f2)" != 1 ] \
  && curl -fsSL -o .env.example.new "$REPO_RAW/docker/.env.example" 2>/dev/null; then
  exv() { grep "^$1=" .env.example.new | head -1 | cut -d= -f2-; }
  cur() { grep "^$1=" .env | head -1 | cut -d= -f2-; }
  # EOS als Ganzes: Repo, Git-Tag und Docker-Tag gehören zusammen (1.0.10:
  # Vanilla v0.4.0rc3 → DVhub-EOS aus dem Fork, Docker-Tag = Git-Tag ohne
  # „dvhub-eos-“). Nur Gleichheit zählt — die Versionsnummer von DVhub-EOS
  # (0.3.0.dev…) ist der Zahl nach kleiner als 0.4.0rc3, der Stand aber neuer.
  # Nennt die Vorgabe keinen EOS_IMAGE_TAG, fällt die Zeile weg (compose nimmt
  # dann EOS_TAG).
  NEW_EOS="$(exv EOS_TAG)"; OLD_EOS="$(cur EOS_TAG)"
  if [ -n "$NEW_EOS" ] && [ -n "$OLD_EOS" ]; then
    if [ "$OLD_EOS" != "$NEW_EOS" ]; then
      say "EOS: $OLD_EOS → $NEW_EOS"
      setenv EOS_TAG "$NEW_EOS"
    fi
    NEW_EOS_REPO="$(exv EOS_REPO)"
    if [ -n "$NEW_EOS_REPO" ] && [ "$(cur EOS_REPO)" != "$NEW_EOS_REPO" ]; then
      setenv EOS_REPO "$NEW_EOS_REPO"
    fi
    NEW_EOS_IMG="$(exv EOS_IMAGE_TAG)"
    if [ -n "$NEW_EOS_IMG" ]; then
      if [ "$(cur EOS_IMAGE_TAG)" != "$NEW_EOS_IMG" ]; then setenv EOS_IMAGE_TAG "$NEW_EOS_IMG"; fi
    elif grep -q '^EOS_IMAGE_TAG=' .env; then
      envrewrite '/^EOS_IMAGE_TAG=/d'
    fi
  fi
  NEW_TS="$(exv TIMESCALE_TAG)"; OLD_TS="$(cur TIMESCALE_TAG)"
  if [ -n "$NEW_TS" ] && [ -n "$OLD_TS" ] && [ "$OLD_TS" != "$NEW_TS" ]; then
    if [ "${OLD_TS#*-}" = "${NEW_TS#*-}" ] \
      && [ "$(printf '%s\n%s\n' "${OLD_TS%%-*}" "${NEW_TS%%-*}" | sort -V | tail -1)" = "${NEW_TS%%-*}" ]; then
      say "TimescaleDB: $OLD_TS → $NEW_TS"
      setenv TIMESCALE_TAG "$NEW_TS"
    else
      say "TimescaleDB: $OLD_TS bleibt (Vorgabe $NEW_TS ist älter oder eine andere PostgreSQL-Hauptversion)"
    fi
  fi
  rm -f .env.example.new
fi
[ -n "$TAG" ] && setenv DVHUB_TAG "$TAG"
[ -n "$PORT" ] && setenv DVHUB_HTTP_PORT "$PORT"
[ "$NO_EOS" = 1 ] && setenv COMPOSE_PROFILES ""

# Images der laufenden Suite vor dem Update merken: nach einem erfolgreichen
# Update werden sie entfernt, wenn sie keinen Namen mehr haben (S9 b,
# Speicher-Konzept 23.11.2026 — auf Prod lagen 13,8 GB alte Images).
OLD_IMAGES="$(docker compose images -q 2>/dev/null | sort -u || true)"

say "Lade Images (DVhub, TimescaleDB)"
docker compose pull
say "Starte"
# --remove-orphans: Die compose.yml von 1.1 hat keinen EOS-Container mehr (OHMRAKEL rechnet in DVhub); ein alter
# EOS-Container aus 1.0.x bliebe sonst ungenutzt stehen (Update-Test 17.12.2026, F3).
docker compose up -d --remove-orphans

HTTP_PORT="$(grep '^DVHUB_HTTP_PORT=' .env | cut -d= -f2)"
say "Warte auf DVhub …"
i=0
while [ $i -lt 60 ]; do
  cid="$(docker compose ps -q dvhub 2>/dev/null || true)"
  st="$( [ -n "$cid" ] && docker inspect --format '{{.State.Health.Status}}' "$cid" 2>/dev/null || true)"
  [ "$st" = healthy ] && break
  i=$((i + 1)); sleep 3
done
[ "${st:-}" = healthy ] || die "DVhub ist nicht gesund geworden — Logs: docker compose -f $(pwd)/compose.yml logs dvhub"

# Alte Images der Suite aufräumen — nur wenn DVhub gesund läuft (sonst bleibt
# der Rückweg), nur die vorher von dieser Suite benutzten, nur ohne Namen
# (ein Tag wie :test-4 bleibt) und nie eines, das noch läuft (kein -f).
# Abschalten: DVHUB_KEEP_OLD_IMAGES=1 oder Datei .keep-old-images im Ordner.
if [ "${DVHUB_KEEP_OLD_IMAGES:-0}" != 1 ] && [ ! -e .keep-old-images ] && [ -n "$OLD_IMAGES" ]; then
  NOW_IMAGES="$(docker compose images -q 2>/dev/null | sort -u || true)"
  for img in $OLD_IMAGES; do
    case " $(echo $NOW_IMAGES) " in *" $img "*) continue ;; esac
    tags="$(docker image inspect -f '{{len .RepoTags}}' "$img" 2>/dev/null || echo x)"
    [ "$tags" = 0 ] || continue
    if docker image rm "$img" >/dev/null 2>&1; then say "Altes Image entfernt: $img"; fi
  done
fi

IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
say "Fertig. DVhub läuft: http://${IP:-<host>}:${HTTP_PORT:-8080}"
say "Aktualisieren:  diesen Befehl erneut ausführen (holt compose.yml, Images und Versionen):"
say "  curl -fsSL $REPO_RAW/docker/install.sh | bash -s -- --dir $(pwd)"
say "API-Token:      docker compose -f $(pwd)/compose.yml exec dvhub jq -r .apiToken /etc/dvhub/config.json   (1.1)"
say "                docker compose -f $(pwd)/compose.yml exec dvhub node -p 'require(\"/etc/dvhub/config.json\").apiToken'   (1.0.x)"
