#!/bin/bash
# dvhub-energylink (DVhub 1.1, Rust) — startet und überwacht Datenbank und DVhub in EINEM Container
# (läuft unter tini, das verwaiste Prozesse einsammelt).
#
# Vorlage: docker/energylink/dvhub-energylink.sh des Node-Zweigs feat/energylink-container (104a1199) und
# docker/docker-entrypoint.sh @84694cce. Unterschiede zu 1.0.x:
#   * kein eigener EOS-Prozess: OHMRAKEL (und GENETIC) rechnen in dvhub selbst (BAUPLAN A5);
#   * kein Node: die Vorbereitung (Config, Herstellerprofile, Geräte-ID) macht dieses Skript mit jq/sha256sum;
#   * kein Node, aber Fern-Support: das Skript ruft `dvhub support-prep` als Nutzer dvhub vor `dvhub serve` auf
#     (SSH-Schlüssel und relay.json wie Node relay-sidecar.mjs; nicht-abbrechend, wie docs/abweichungen/P19.md P19-3);
#   * DVhub steuert wie 1.0.x; nur lesend allein mit DVHUB_READ_ONLY=1 (genau 1, wie Node).
#
# Start:   Datenbank -> DVhub
# Stopp:   DVhub -> Datenbank. DVhub gibt beim Beenden die Anlage frei und schreibt noch in die Datenbank.
# Ausfall: Datenbank -> nur sie startet neu, DVhub regelt weiter. DVhub -> der ganze Container endet mit einem
#          Fehler und die Plattform startet ihn neu (keine alten Helfer bleiben zurück).
# Speicher knapp: zuerst DVhub, zuletzt die Datenbank.
#
# /data hat denselben Aufbau wie der 1.0.x-Kombi-Container (Update und Rückweg = Containertausch):
#   config/ app/   DVhub      db/   PostgreSQL      secrets/  erzeugte DB-Passwörter (nur root)
#   eos/           nur 1.0.x (bleibt unangetastet liegen)
#
# Datenbank außerhalb (Mehr-Container-Compose docker/compose.yml, wie 1.0.x): Image ohne PostgreSQL (build.sh DB=extern,
# Merker /usr/share/dvhub/db-extern) oder DVHUB_DB_EXTERN=1. Dann startet das Skript nur DVhub; telemetry.database
# kommt aus DVHUB_DB_HOST/PORT/NAME/USER/PASSWORD/TIMESCALEDB (wie docker-entrypoint.sh @84694cce), die Ordner sind
# /etc/dvhub und /var/lib/dvhub wie im Node-Image (Rückweg = Image-Tag zurückstellen).
set -u
umask 022

DATA=${DVHUB_DATA_ROOT:-/data}
PGDATA=$DATA/db
SECRETS=$DATA/secrets
CONFIG_PATH=${DV_APP_CONFIG:-$DATA/config/config.json}
CONFIG_DIR=$(dirname "$CONFIG_PATH")
APP_DATA=${DV_DATA_DIR:-$DATA/app}
APP_DIR=${DVHUB_APP_DIR:-/opt/dvhub/dvhub}
RUN_USER=dvhub
PG_MAJOR=17
DB_PORT="${DB_PORT:-5433}"
SHARED=/run/dvhub-shared
DVHUB_STOP_SEC=40
DB_STOP_SEC=30

DB_EXTERN=0
{ [ -e /usr/share/dvhub/db-extern ] || [ "${DVHUB_DB_EXTERN:-}" = 1 ]; } && DB_EXTERN=1

# Datenplatte (nur .deb/Geräte): liegt die Datenbank auf einem USB-Speicher, steht intern die Merkdatei datenplatte.merk
# und auf dem Speicher die Kennung DVHUB-DATENPLATTE (gleiche id), eingehängt unter $DATA/datenplatte. Ist sie eingerichtet,
# legt dieses Skript NIE eine neue Datenbank an und schreibt nie auf die interne Platte (fehlt der Stick: DVhub läuft ohne
# Aufzeichnung, die Datenbank startet von selbst, sobald der Stick wieder da ist).
DISK_MP=$DATA/datenplatte DISK_MERK=$DATA/datenplatte.merk DISK=0 DISK_ID="" DISK_WHY="" DISK_LAST=""
KENNUNG=DVHUB-DATENPLATTE
if [ "$DB_EXTERN" = 0 ] && [ -s "$DISK_MERK" ]; then
  DISK=1 DISK_ID=$(sed -n 's/^id=//p' "$DISK_MERK" | head -n 1)
  PGDATA=$DISK_MP/db
fi

DB_PID="" APP_PID="" TICK_PID=""
DB_AT=0 DB_UP=0 DB_WAIT=2
ROLES_FOR="" SETUP_FOR="" SETUP_AT=0 SETUP_WAIT=5
STOPPING=0

log() { echo "[energylink] $*"; }
now() { printf '%(%s)T' -1; }

# Im Kernel hinterlegen, wer bei Speichermangel zuerst beendet wird (höher = eher).
run_as() { # <oom-wert> <nice> <befehl...>
  local oom=$1 nc=$2; shift 2
  echo "$oom" > /proc/self/oom_score_adj 2>/dev/null || true
  exec nice -n "$nc" "$@"
}

# ---------------------------------------------------------------------------
# Passwörter: beim ersten Start zufällig erzeugt, danach immer dieselben (gleiche Dateien wie 1.0.x).
# ---------------------------------------------------------------------------
secret() { # <name>
  local f="$SECRETS/$1"
  if [ ! -s "$f" ]; then
    od -An -N24 -tx1 /dev/urandom | tr -d ' \n' > "$f.neu" && [ "$(wc -c < "$f.neu")" -eq 48 ] \
      && chmod 600 "$f.neu" && sync && mv -f "$f.neu" "$f" || return 1
  fi
  cat "$f"
}

# ---------------------------------------------------------------------------
# Datenbank (unverändert zu 1.0.x: gleiche Version, gleiche Rollen, gleiche Einstellungen)
# ---------------------------------------------------------------------------
disk_check() {
  DISK_WHY=""
  [ -n "$DISK_ID" ] || { DISK_WHY="die Merkdatei $DISK_MERK hat keine Kennung"; return 1; }
  awk -v d="$DISK_MP" '$5 == d { f = 1 } END { exit !f }' /proc/self/mountinfo \
    || { DISK_WHY="die Datenplatte ist nicht eingehängt (USB-Speicher steckt nicht?)"; return 1; }
  [ "$(sed -n 's/^id=//p' "$DISK_MP/$KENNUNG" 2>/dev/null | head -n 1)" = "$DISK_ID" ] \
    || { DISK_WHY="auf dem eingehängten Speicher fehlt die DVhub-Kennung (falscher oder nicht lesbarer Speicher)"; return 1; }
  return 0
}

# Datenplatte fehlt: nichts anlegen, alle 5 s neu prüfen, nur bei Änderung ins Protokoll.
disk_wait() {
  DB_PID=""
  DB_AT=$(( $(now) + 5 ))
  if [ "$DISK_LAST" != "$DISK_WHY" ]; then
    DISK_LAST=$DISK_WHY
    log "FEHLER: Datenbank nicht startbar — $DISK_WHY. Es wird keine neue Datenbank angelegt; DVhub läuft ohne Aufzeichnung, die Datenbank startet von selbst, sobald der Speicher wieder da ist"
  fi
}

# Speicherprofil nach der Platte, auf der die Datenbank liegt (wie dvhub-store storage_profile.rs `profile_for_size`:
# 90 % der Herstellergröße). Nur anfassen, was wir selbst gesetzt haben (Neuinstallations-Vorgabe oder frühere
# Datenplatte-Wahl); eine Wahl des Betreibers bleibt.
profile_for_mb() { # <MiB gesamt>
  awk -v t="$1" 'function nom(g) { return int(0.9 * g * 1e9 / 1048576) }
    BEGIN { if (t <= 0) print "gross"; else if (t >= nom(64)) print "gross"; else if (t >= nom(24)) print "mittel"; else if (t >= nom(8)) print "klein"; else print "winzig" }'
}
adapt_profile() {
  local f="$APP_DATA/storage-profile.json" mine=0 kb p
  [ -e "$f" ] || return 0
  jq -e '(.setBy == "datenplatte") or (.mode == "fixed" and .decidedAt == null and .origin == "install")' "$f" >/dev/null 2>&1 && mine=1
  [ "$mine" = 1 ] || return 0
  if [ "$DISK" = 1 ]; then
    kb=$(df -Pk "$PGDATA" 2>/dev/null | awk 'NR==2 { print $2 }'); [ -n "$kb" ] || return 0
    p=$(profile_for_mb $(( kb / 1024 )))
    echo '{"version":1,"mode":"auto","base":"'"$p"'","origin":"install","decidedAt":null,"setBy":"datenplatte"}' | as_app_write "$f" 644
    log "Speicherprofil nach der Datenplatte: $p"
  elif jq -e '.setBy == "datenplatte"' "$f" >/dev/null 2>&1; then
    echo '{"version":1,"mode":"fixed","base":"winzig","origin":"install","decidedAt":null}' | as_app_write "$f" 644
    log "Speicherprofil zurück auf „winzig“ (keine Datenplatte mehr)"
  fi
}

init_db() {
  [ -s "$PGDATA/PG_VERSION" ] && return 0
  if [ "$DISK" = 1 ]; then
    # Neu anlegen nur, wenn die Einrichtung es ausdrücklich verlangt hat (Kennung „anlegen=ja“, einmalig).
    if [ "$(sed -n 's/^anlegen=//p' "$DISK_MP/$KENNUNG" 2>/dev/null | head -n 1)" != ja ]; then
      DISK_WHY="auf der Datenplatte fehlt die Datenbank ($PGDATA)"
      [ "$DISK_LAST" = "$DISK_WHY" ] || { DISK_LAST=$DISK_WHY; log "FEHLER: $DISK_WHY — es wird keine neue angelegt (Speicher prüfen, oder dvhub-datenplatte aufgeben)"; }
      return 1
    fi
    log "lege die Datenbank auf der Datenplatte an (einmalig, wie bei der Einrichtung verlangt)"
  elif [ -n "${DVHUB_DB_MIN_FREE_MB:-}" ] && [ ! -e "$PGDATA" ]; then
    local fk; fk=$(df -Pk "$DATA" 2>/dev/null | awk 'NR==2 { print $4 }')
    if [ -n "$fk" ] && [ $(( fk / 1024 )) -lt "$DVHUB_DB_MIN_FREE_MB" ]; then
      if [ "$DISK_LAST" != nospace ]; then DISK_LAST=nospace
        log "FEHLER: nur $(( fk / 1024 )) MB frei (nötig $DVHUB_DB_MIN_FREE_MB MB) — keine interne Datenbank. DVhub steuert, zeichnet aber nicht auf. Ein USB-Speicher wird gebraucht: dvhub-datenplatte liste"
      fi
      return 1
    fi
  fi
  if [ -d "$PGDATA" ] && [ -n "$(ls -A "$PGDATA" 2>/dev/null)" ]; then
    log "FEHLER: $PGDATA ist nicht leer, aber keine PostgreSQL-Datenbank — wird nicht angefasst"
    return 1
  fi
  log "lege die Datenbank an (nur beim ersten Start)"
  rm -rf "$PGDATA.neu"
  install -d -o postgres -g postgres -m 0700 "$PGDATA.neu" || return 1
  LANG=en_US.utf8 su-exec postgres initdb -D "$PGDATA.neu" --username=postgres \
    --locale=en_US.utf8 --encoding=UTF8 --auth-local=peer --auth-host=scram-sha-256 >/dev/null || return 1
  sync
  seed_profile || return 1
  [ ! -d "$PGDATA" ] || rmdir "$PGDATA" || return 1
  mv "$PGDATA.neu" "$PGDATA" || return 1
  if [ "$DISK" = 1 ]; then   # „anlegen“ gilt nur einmal: sonst entstünde nach einem Verlust der Datenbank still eine neue
    sed -i '/^anlegen=/d' "$DISK_MP/$KENNUNG" && sync
  fi
}

# Neue Datenbank: Speicherprofil „winzig“ (wie 1.0.x). Vorhandenes bleibt immer stehen.
seed_profile() {
  local f="$APP_DATA/storage-profile.json"
  [ -e "$f" ] && return 0
  install -d -o "$RUN_USER" -g "$RUN_USER" -m 0750 "$APP_DATA" || return 1
  echo '{"version":1,"mode":"fixed","base":"winzig","origin":"install","decidedAt":null,"effective":"winzig"}' \
    | as_app_write "$f" 644
}

# Speicherprofil nach Gerätespeicher (wie dvhub-store db_tuning.rs `db_budget_mb`/`memory_profile`): Budget = 25 % des
# Gesamtspeichers (oder DVHUB_DB_MEM_LIMIT: 160m, 1g, 512 …), wie Node ohne Blick auf die Container-Grenze, damit
# EnergyLink (Container 384 MB) bei „klein“ bleibt. Unter 192 MB Budget gilt „winzig“ (Autarq PV-Controller: 512 MB, Stack-Grenze 180 MB → Budget 128 MB), sonst „klein“ wie bisher. Die Werte
# stehen auf der Befehlszeile (sie gewinnen gegen ALTER SYSTEM); profil_skript.rs hält sie gleich zu db_tuning.rs.
mem_budget_mb() {
  local lim n kb
  lim=$(printf '%s' "${DVHUB_DB_MEM_LIMIT:-}" | tr 'A-Z' 'a-z' | tr -d ' ')
  n=$(awk -v l="$lim" 'BEGIN {
        if (!match(l, /^[0-9]+(\.[0-9]+)?[kmg]?b?$/)) exit
        v = l + 0; u = l; sub(/^[0-9.]+/, "", u); sub(/b$/, "", u)
        if (u == "g") v *= 1024; else if (u == "k") v /= 1024; else if (u == "") v /= 1048576
        printf "%d", int(v + 0.5) }')
  [ -z "$n" ] || { echo "$n"; return; }
  kb=$(awk '/^MemTotal:/ { print $2 }' /proc/meminfo 2>/dev/null)
  [ -n "$kb" ] || { echo 0; return; }
  echo $(( (kb + 2048) / 4096 ))
}

PG_PROFIL_WINZIG=(
  -c shared_buffers=16MB
  -c work_mem=1MB
  -c maintenance_work_mem=8MB
  -c effective_cache_size=64MB
  -c max_connections=12
  -c max_worker_processes=6
  -c autovacuum_max_workers=1
  -c timescaledb.max_background_workers=4
  -c max_parallel_workers_per_gather=0
  -c max_parallel_maintenance_workers=0
)
PG_PROFIL_KLEIN=(
  -c shared_buffers=64MB
  -c work_mem=2MB
  -c maintenance_work_mem=16MB
  -c max_parallel_workers_per_gather=0
  -c max_parallel_maintenance_workers=0
  -c autovacuum_max_workers=2
  -c timescaledb.max_background_workers=4
)

# Schreibarm (P19, gemessen mit test/schreiben.sh, docs/abweichungen/P19.md P19-14): synchronous_commit=off und
# wal_writer_delay=1s wie 1.0.x (Stromausfall verliert höchstens ~3 s der jüngsten Commits, die DB bleibt heil);
# checkpoint_timeout 60 min statt 15 min (1.0.x-Kombi; nativ 30 min): ein Viertel der Checkpoints, weniger
# Full-Page-Images; kostet nur Wiederanlauf-Zeit nach Stromausfall (≤ 60 min WAL ≈ 13 MiB bei 5-s-Last, Sekunden).
# Gemessen 2 h: Leerlauf 8,6 → 7,6 MiB/h, Last 45,1 → 40,8 MiB/h gegenüber 30 min. DB_CHECKPOINT_TIMEOUT und
# DB_WAL_WRITER_DELAY nur für Messungen (wal_writer_delay > 1 s spart mehr, verlängert aber das Verlustfenster).
# DB_SHARED_BUFFERS (nur Messungen) überschreibt shared_buffers des gewählten Profils.
start_db() {
  DB_UP=$(now)
  if [ "$DISK" = 1 ] && ! disk_check; then disk_wait; return; fi
  if ! init_db; then
    if [ "$DISK" = 1 ] || [ "$DISK_LAST" = nospace ]; then DB_PID=""; DB_AT=$(( $(now) + 30 )); else retry_db; fi
    return
  fi
  adapt_profile
  if [ "$(cat "$PGDATA/PG_VERSION")" != "$PG_MAJOR" ]; then
    log "FEHLER: Datenbank ist Version $(cat "$PGDATA/PG_VERSION"), dieses Image braucht $PG_MAJOR — Daten bleiben unverändert"
    DB_WAIT=60; retry_db; return
  fi
  install -d -o postgres -g postgres -m 2775 /var/run/postgresql
  local budget profile=("${PG_PROFIL_KLEIN[@]}") pname=klein
  budget=$(mem_budget_mb)
  if [ "$budget" -gt 0 ] && [ "$budget" -lt 192 ]; then profile=("${PG_PROFIL_WINZIG[@]}") pname=winzig; fi
  [ -z "${DB_SHARED_BUFFERS:-}" ] || profile+=(-c shared_buffers="$DB_SHARED_BUFFERS")
  log "Datenbank-Speicherprofil: $pname (Budget ${budget} MB)"
  LANG=en_US.utf8 run_as 0 0 su-exec postgres postgres -D "$PGDATA" \
    -c listen_addresses=127.0.0.1 -c port="$DB_PORT" \
    -c unix_socket_directories=/var/run/postgresql \
    -c shared_preload_libraries=timescaledb \
    "${profile[@]}" \
    -c synchronous_commit=off \
    -c wal_writer_delay="${DB_WAL_WRITER_DELAY:-1s}" \
    -c checkpoint_timeout="${DB_CHECKPOINT_TIMEOUT:-60min}" \
    -c wal_compression=on \
    -c max_wal_size=128MB -c min_wal_size=32MB \
    -c max_locks_per_transaction="${DB_MAX_LOCKS:-128}" \
    -c jit=off &
  DB_PID=$!
}

retry_db() {
  DB_PID=""
  DB_AT=$(( $(now) + DB_WAIT ))
  DB_WAIT=$(( DB_WAIT * 2 > 60 ? 60 : DB_WAIT * 2 ))
}

# Rollen und Passwörter nur einmal je Datenbankprozess (jeder Lauf schreibt Katalog und WAL), die Erweiterung wird bei
# Fehlern wiederholt; der Abstand wächst auf 10 min (SETUP_AT/SETUP_WAIT).
setup_db() {
  local sql="su-exec postgres psql -X -q -v ON_ERROR_STOP=1 -h /var/run/postgresql -p $DB_PORT -U postgres"
  [ "$SETUP_FOR" = "$DB_PID" ] || SETUP_WAIT=5
  SETUP_FOR=$DB_PID SETUP_AT=$(( $(now) + SETUP_WAIT ))
  SETUP_WAIT=$(( SETUP_WAIT * 2 > 600 ? 600 : SETUP_WAIT * 2 ))
  [ "$ROLES_FOR" = "$DB_PID" ] || { setup_roles && ROLES_FOR=$DB_PID; } || return 1
  $sql -d dvhub -c 'SET client_min_messages = warning' -c 'CREATE EXTENSION IF NOT EXISTS timescaledb'
}

setup_roles() {
  APP_PW="$DVHUB_PW" ADMIN_PW="$DB_ADMIN_PW" $sql -d postgres <<'SQL' || return 1
SET log_min_error_statement = panic;
\getenv app_pw APP_PW
\getenv admin_pw ADMIN_PW
SELECT 'CREATE ROLE dvhub LOGIN' WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'dvhub') \gexec
ALTER ROLE dvhub PASSWORD :'app_pw';
ALTER ROLE postgres PASSWORD :'admin_pw';
SELECT 'CREATE DATABASE dvhub OWNER dvhub' WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'dvhub') \gexec
SQL
}

wait_db() { # bis 120 s; nach einem Stromausfall spielt PostgreSQL erst das WAL ein
  local end=$(( $(now) + 120 ))
  while [ "$(now)" -lt "$end" ] && [ "$STOPPING" = 0 ]; do
    alive "$DB_PID" || return 1
    su-exec postgres pg_isready -q -h /var/run/postgresql -p "$DB_PORT" -U postgres && return 0
    pause 1
  done
  return 1
}

# ---------------------------------------------------------------------------
# DVhub vorbereiten (Node: docker-entrypoint.sh Schritte 1–5, 7b, 8). Alles, was in config/ und app/ schreibt,
# läuft als Nutzer dvhub — root folgt dort keinem Verweis.
# ---------------------------------------------------------------------------
as_app() { su-exec "$RUN_USER" "$@"; }
# as_app_write <datei> <rechte> (Inhalt auf stdin): alles als Nutzer dvhub — exklusive Nebendatei mit Zufallsnamen (0600),
# dann umbenennen. root öffnet in diesen Ordnern nie selbst eine Datei (ein Verweis dort führte sonst überallhin).
as_app_write() {
  as_app sh -c 't=$(mktemp "${0%/*}/.${0##*/}.XXXXXX") || exit 1
    if cat > "$t" && [ -s "$t" ] && chmod "$1" "$t" && sync && mv -f "$t" "$0"; then exit 0; fi
    rm -f "$t"; exit 1' "$1" "$2"
}

# Besitz geraderücken, aber nur, wo er falsch ist (ein chown -R je Start schriebe jede Datei-Metadaten neu).
fix_owner() { # <ordner...>
  local d
  for d in "$@"; do
    [ -d "$d" ] && [ ! -L "$d" ] || continue
    find "$d" -xdev \( ! -user "$RUN_USER" -o ! -group "$RUN_USER" \) ! -type l -exec chown -h "$RUN_USER:$RUN_USER" {} + 2>/dev/null || true
  done
}

# Config anlegen (nur wenn sie fehlt) und nachziehen: apiToken, httpPort (frische Config / Port < 1024),
# telemetry.database.* deklarativ aus DVHUB_DB_* — wie docker-entrypoint.sh Schritt 2/3. Geschrieben wird nur bei
# Änderung, atomar. Das Passwort reist über die Umgebung (nicht über die Befehlszeile).
prepare_config() {
  local fresh=0 neu
  if [ ! -e "$CONFIG_PATH" ]; then
    log "lege $CONFIG_PATH aus config.example.json an"
    as_app cp "$APP_DIR/config.example.json" "$CONFIG_PATH.neu" && as_app mv -f "$CONFIG_PATH.neu" "$CONFIG_PATH" || return 1
    fresh=1
  fi
  # Unlesbare/kaputte Config: nicht anfassen, DVhub selbst sichert sie und meldet den Fehler (wie Node).
  if ! as_app jq -e 'type == "object"' "$CONFIG_PATH" >/dev/null 2>&1; then
    log "WARNUNG: $CONFIG_PATH ist kein gültiges JSON-Objekt — bleibt unverändert, DVhub meldet den Fehler"
    return 0
  fi
  local set_db=1 h=127.0.0.1 p="$DB_PORT" n=dvhub u=dvhub ts=true
  if [ "$DB_EXTERN" = 1 ]; then
    # Nur, was gesetzt ist (ohne DVHUB_DB_HOST bleibt telemetry.database, wie es in der Config steht).
    [ -n "${DVHUB_DB_HOST:-}" ] || set_db=0
    h=${DVHUB_DB_HOST:-} p=${DVHUB_DB_PORT:-5432} n=${DVHUB_DB_NAME:-dvhub} u=${DVHUB_DB_USER:-dvhub}
    [ "${DVHUB_DB_TIMESCALEDB:-true}" = true ] || ts=false
    case "$p" in ''|*[!0-9]*) log "WARNUNG: DVHUB_DB_PORT=$p ist keine Zahl — Datenbank-Eintrag bleibt"; set_db=0 ;; esac
  fi
  # Ports, die die Plattform vorgibt, gelten bei jedem Start (nicht nur beim ersten): DVHUB_HTTP_PORT (wenn nicht die
  # Vorgabe 8080 des Images), DVHUB_HTTPS_PORT, DVHUB_MODBUS_PORT. Ungültiges wird gemeldet und übergangen.
  local ports='{}' v k
  for k in HTTP:httpPort HTTPS:httpsPort MODBUS:modbusListenPort; do
    eval "v=\${DVHUB_${k%%:*}_PORT:-}"
    [ -n "$v" ] && [ "$k=$v" != HTTP:httpPort=8080 ] || continue
    case "$v" in *[!0-9]*|??????*) v=0 ;; esac
    if [ "$v" -ge 1 ] && [ "$v" -le 65535 ]; then ports=$(printf '%s' "$ports" | jq -c --arg k "${k#*:}" --argjson v "$((10#$v))" '.[$k] = $v')
    else log "WARNUNG: DVHUB_${k%%:*}_PORT ist kein gültiger Port — übergangen"
      [ "$k" != HTTP:httpPort ] || DVHUB_HTTP_PORT=8080; [ "$k" != HTTPS:httpsPort ] || DVHUB_HTTPS_PORT=8443; fi
  done
  neu=$(PORTS="$ports" FRESH="$fresh" NEW_TOKEN="$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')" HTTP_PORT="${DVHUB_HTTP_PORT:-8080}" \
  HTTPS_PORT="${DVHUB_HTTPS_PORT:-8443}" DB_HOST="$h" DB_PORT_="$p" DB_NAME="$n" DB_USER="$u" DB_TS="$ts" SET_DB="$set_db" \
  DB_PASSWORD="$DVHUB_PW" \
    as_app jq --indent 2 '
      def lowport: (type == "number" and . > 0 and . < 1024);
      (if ((.apiToken // "") | tostring | length) < 16 then .apiToken = env.NEW_TOKEN else . end)
      | (if env.FRESH == "1" and .httpPort != (env.HTTP_PORT | tonumber) then .httpPort = (env.HTTP_PORT | tonumber) else . end)
      | (if (.httpPort | lowport) then .httpPort = (env.HTTP_PORT | tonumber) else . end)
      | (if (.httpsPort | lowport) then .httpsPort = (env.HTTPS_PORT | tonumber) else . end)
      | . + (env.PORTS | fromjson)
      | (if env.SET_DB == "1" then .telemetry = ((.telemetry // {}) | .database = ((.database // {})
          | .host = env.DB_HOST | .port = (env.DB_PORT_ | tonumber) | .name = env.DB_NAME | .user = env.DB_USER
          | (if env.DB_PASSWORD != "" then .password = env.DB_PASSWORD else . end) | .timescaledb = (env.DB_TS == "true")))
         else . end)
    ' "$CONFIG_PATH" 2>/dev/null) && [ -n "$neu" ] || { log "FEHLER: Config nicht nachgezogen"; return 1; }
  # Nur schreiben, wenn sich der Inhalt ändert (wenig Schreiben; Node schreibt ebenfalls nur bei Änderung).
  if ! printf '%s\n' "$neu" | as_app jq -e --slurpfile a "$CONFIG_PATH" -s '. == $a' >/dev/null 2>&1; then
    printf '%s\n' "$neu" | as_app_write "$CONFIG_PATH" 600 || { log "FEHLER: Config nicht geschrieben"; return 1; }
    log "Config nachgezogen (Zugang, Ports, Datenbank)"
  fi
}

# Herstellerprofile abgleichen wie scripts/reconcile-vendor-profiles.mjs: fehlt → anlegen; unverändert alte
# Version (Hash im Manifest) → neue Version; vom Betreiber geändert → neue Version als <name>.dist daneben.
# Läuft als dvhub im eigenen Ordner; ein Verweis zählt als fehlend und wird ersetzt (mv folgt keinem Verweis).
reconcile_profiles() {
  local src="$APP_DIR/hersteller" dst="$CONFIG_DIR/hersteller"
  [ -d "$src" ] || return 0
  if [ -L "$dst" ]; then log "WARNUNG: $dst war ein Verweis — durch einen eigenen Ordner ersetzt"; rm -f "$dst"; fi
  as_app mkdir -p "$dst" || { log "Herstellerprofil-Abgleich übersprungen"; return 0; }
  SRC="$src" as_app sh -c '
    cd "$0" || exit 1
    man="$SRC/.shipped-hashes.json"
    for p in "$SRC"/*.json; do
      f=${p##*/}
      shipped=$(sha256sum "$p" | cut -d" " -f1) || continue
      active=""
      if [ -f "$f" ] && [ ! -L "$f" ]; then active=$(sha256sum "$f" | cut -d" " -f1); fi
      if [ -z "$active" ]; then act=create
      elif [ "$active" = "$shipped" ]; then continue
      elif jq -e --arg f "$f" --arg h "$active" "(.profiles[\$f] // []) | any(.[]; . == \$h)" "$man" >/dev/null 2>&1; then act=update
      else act=user_edited; fi
      t=".$f.neu-$$"
      cp "$p" "$t" || { echo "[energylink]   $f: nicht geschrieben"; continue; }
      # busybox-mv folgt einem Verweis am Ziel (stat) – Verweise vorher selbst entfernen (nur der Verweis, nie das Ziel).
      case $act in user_edited) [ -L "$f.dist" ] && rm -f "$f.dist" ;; *) [ -L "$f" ] && rm -f "$f" ;; esac
      case $act in
        create) mv -f "$t" "$f" && echo "[energylink]   Herstellerprofil angelegt: $f" ;;
        update) mv -f "$t" "$f" && echo "[energylink]   Herstellerprofil aktualisiert: $f" ;;
        user_edited) mv -f "$t" "$f.dist" && echo "[energylink]   WARNUNG: $f lokal geändert — neue Version liegt als $f.dist bereit" ;;
      esac
      rm -f "$t"
    done' "$dst" || log "Herstellerprofil-Abgleich unvollständig"
}

# Geräte-ID (die Lizenz bindet daran): nur einmal erzeugen, nie ändern (gleiches Format wie 1.0.x).
ensure_appliance_id() {
  local f="$APP_DATA/appliance-id"
  [ -s "$f" ] && return 0
  tr 'A-Z' 'a-z' < /proc/sys/kernel/random/uuid | as_app sh -c 'cat > "$0.neu" && mv -f "$0.neu" "$0"' "$f" \
    && log "appliance-id erzeugt: $(cat "$f")"
}

# EEBUS-Gerätesuche (mDNS) wie docker-entrypoint.sh: Avahi des Hosts nutzen, sonst eigenes (nur wenn EEBUS an).
start_avahi() {
  command -v avahi-daemon >/dev/null 2>&1 || return 0
  [ "$(jq -r '.eebus.enabled // false' "$CONFIG_PATH" 2>/dev/null)" = true ] || return 0
  if [ -z "${DBUS_SYSTEM_BUS_ADDRESS:-}" ] && [ -S /run/dbus/system_bus_socket ] && [ ! -f /run/dbus/.dvhub-own ]; then
    log "EEBUS: nutze Avahi des Hosts (D-Bus /run/dbus)"; return 0
  fi
  [ -n "${DBUS_SYSTEM_BUS_ADDRESS:-}" ] && { log "EEBUS: nutze D-Bus des Hosts"; return 0; }
  mkdir -p /run/dbus /run/avahi-daemon
  rm -f /run/dbus/dbus.pid /run/avahi-daemon/pid
  dbus-daemon --system --fork >/dev/null 2>&1 && touch /run/dbus/.dvhub-own || log "EEBUS: dbus-daemon startet nicht"
  printf '[server]\nuse-ipv4=yes\nuse-ipv6=no\n[wide-area]\nenable-wide-area=no\n[publish]\npublish-hinfo=no\npublish-workstation=no\n[reflector]\n[rlimits]\n' \
    > /run/avahi-daemon/dvhub.conf
  avahi-daemon --daemonize --no-drop-root --no-chroot -f /run/avahi-daemon/dvhub.conf 2>/dev/null \
    && log "EEBUS: eigenes Avahi im Container gestartet" || log "EEBUS: avahi-daemon startet nicht — Kopplung nur ohne mDNS"
}

# ---------------------------------------------------------------------------
# Fern-Support, zweiter Teil: sshd_config und support_authorized_keys (1:1 docker-entrypoint.sh @84694cce, Schritt 4b).
# `dvhub support-prep` legt Schlüssel, known_hosts und relay.json an; hier kommen der Support-Schlüssel (nur wenn der
# Kunde den Login nicht abgeschaltet hat: support.localUser.enabled=false) und die sshd-Einschränkungen dazu. Den sshd
# gibt NUR ein Lauf frei, in dem jede Prüfung geklappt hat (DVHUB_SUPPORT_SSHD_READY=1 nur in der Umgebung von dvhub,
# nie auf der Platte; ein von außen gesetzter Wert zählt nicht). DVhub öffnet den Tunnel nur auf Freigabe des Nutzers.
# Der sshd lauscht nur auf 127.0.0.1, kein Port nach außen. Schlägt etwas fehl, startet DVhub trotzdem, der sshd bleibt aus.
# Der private Schlüssel des Supports existiert hier nicht; nur sein öffentlicher Teil (SUPPORT_PUBKEY) wird abgelegt.
# ---------------------------------------------------------------------------
RELAY_HOST="support.dvhub.de"
RELAY_PORT="47821"
RELAY_USER="dvhub-support"
RELAY_HOSTKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMCBb6vi0LTevujdKl0Vz9y8YvE2uMIjJvYbPZ9WDpyT"
SUPPORT_PUBKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAsaBYifIY6dFAGzDtF28qVa75IHaMRzEx5buoGDhWBN dvhub-support"
SUP_OK=1 SUP_READY=0 LOCAL_LOGIN="?"
sup_fail() { SUP_OK=0; log "Fern-Support: $1"; }
# sup_put <datei> <rechte> (Inhalt auf stdin): atomar, nie durch einen Verweis (hier schreibt root).
sup_put() {
  local f=$1 m=$2 t
  if [ -L "$f" ]; then return 1; fi
  t=$(mktemp "$f.XXXXXX") || return 1
  if cat > "$t" && chmod "$m" "$t" && chown "$RUN_USER:$RUN_USER" "$t" && mv -f "$t" "$f"; then return 0; fi
  rm -f "$t"; return 1
}
sup_file() { [ -f "$1" ] && [ ! -L "$1" ] && [ -s "$1" ]; }
sup_mode() { # <rechte> <datei …>: chmod folgt Verweisen — die nie anfassen
  local m=$1 f; shift
  for f in "$@"; do if [ -L "$f" ] || ! chmod "$m" "$f"; then sup_fail "Rechte nicht gesetzt: ${f##*/}"; fi; done
}
# Wunsch des Kunden: 1 = Login an, 0 = abgeschaltet (Schlüssel entfernen), ? = Config unlesbar (nichts anlegen).
sup_login() {
  local v
  if [ ! -e "$CONFIG_PATH" ]; then LOCAL_LOGIN=1; return 0; fi
  v=$(jq -r 'if type != "object" then "?" elif .support.localUser.enabled == false then "0" else "1" end' "$CONFIG_PATH" 2>/dev/null) || v="?"
  case "$v" in 0|1) LOCAL_LOGIN=$v ;; *) LOCAL_LOGIN="?" ;; esac
  case "$LOCAL_LOGIN" in
    1) ;;
    0) rm -f "$SUP_DIR/support_authorized_keys" || sup_fail "abgeschalteter Support-Login nicht entfernt" ;;
    *) sup_fail "Config nicht lesbar — kein Support-Login" ;;
  esac
}
setup_support_login() { # <support-prep-ok: 1|0>
  local f
  SUP_OK=1 SUP_READY=0 LOCAL_LOGIN="?"
  SUP_DIR="$APP_DATA/support"
  command -v ssh-keygen >/dev/null 2>&1 || { log "Fern-Support: kein OpenSSH im Image (schlank) — Support-Login bleibt aus"; return 0; }
  [ "$1" = 1 ] || sup_fail "support-prep fehlgeschlagen"
  if [ -L "$SUP_DIR" ] || [ ! -d "$SUP_DIR" ]; then sup_fail "Ordner support/ nicht nutzbar"; return 0; fi
  # Hier schreibt root: durch Verweise nie anlegen oder ändern; nur ein abgeschalteter Login wird noch entfernt.
  for f in relay_id_ed25519 relay_id_ed25519.pub sshd_host_ed25519 sshd_host_ed25519.pub known_hosts relay.json; do
    if [ -L "$SUP_DIR/$f" ]; then sup_fail "$f ist ein Verweis"; sup_login; return 0; fi
  done
  sup_login
  if [ "$LOCAL_LOGIN" = 1 ]; then
    printf '%s\n' "$SUPPORT_PUBKEY" | sup_put "$SUP_DIR/support_authorized_keys" 600 || sup_fail "Support-Schlüssel nicht geschrieben"
  fi
  SUP_SSHD_CONFIG="# Angelegt von dvhub-energylink bei jedem Start — nicht von Hand ändern.
ListenAddress 127.0.0.1:${DVHUB_SUPPORT_SSH_PORT:-2222}
HostKey ${SUP_DIR}/sshd_host_ed25519
PidFile none
AuthorizedKeysFile ${SUP_DIR}/support_authorized_keys
AllowUsers ${RUN_USER}
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
PermitEmptyPasswords no
AllowAgentForwarding no
AllowTcpForwarding no
X11Forwarding no
PermitTunnel no
GatewayPorts no
PermitUserEnvironment no
LogLevel INFO"
  printf '%s\n' "$SUP_SSHD_CONFIG" | sup_put "$SUP_DIR/sshd_config" 644 || sup_fail "sshd_config nicht geschrieben"
  chmod 700 "$SUP_DIR" || sup_fail "Rechte von support/ nicht gesetzt"
  sup_mode 600 "$SUP_DIR/relay_id_ed25519" "$SUP_DIR/sshd_host_ed25519"
  sup_mode 644 "$SUP_DIR/relay_id_ed25519.pub" "$SUP_DIR/sshd_host_ed25519.pub" "$SUP_DIR/known_hosts" "$SUP_DIR/sshd_config"
  if sup_file "$SUP_DIR/relay.json"; then sup_mode 644 "$SUP_DIR/relay.json"; else sup_fail "relay.json ist keine gültige Datei"; fi
  if [ "$LOCAL_LOGIN" = 1 ]; then sup_mode 600 "$SUP_DIR/support_authorized_keys"; fi
  # Freigabe: Login gewünscht, kein Schritt gescheitert, jede Datei ist genau die erwartete.
  if [ "$LOCAL_LOGIN" = 1 ] && [ "$SUP_OK" = 1 ]; then
    for f in relay_id_ed25519 relay_id_ed25519.pub sshd_host_ed25519 sshd_host_ed25519.pub known_hosts sshd_config support_authorized_keys relay.json; do
      sup_file "$SUP_DIR/$f" || sup_fail "$f fehlt, ist leer oder ein Verweis"
    done
    grep -qF "$RELAY_HOSTKEY" "$SUP_DIR/known_hosts" 2>/dev/null || sup_fail "known_hosts ohne gepinnten Schlüssel"
    [ "$(cat "$SUP_DIR/support_authorized_keys" 2>/dev/null)" = "$SUPPORT_PUBKEY" ] || sup_fail "Support-Schlüssel passt nicht"
    [ "$(cat "$SUP_DIR/sshd_config" 2>/dev/null)" = "$SUP_SSHD_CONFIG" ] || sup_fail "sshd_config passt nicht"
  fi
  if [ "$SUP_OK" = 1 ]; then
    [ "$LOCAL_LOGIN" = 1 ] && SUP_READY=1
    log "Fern-Support bereit (Relay ${RELAY_USER}@${RELAY_HOST}:${RELAY_PORT}, Support-Login $([ "$LOCAL_LOGIN" = 1 ] && echo an || echo aus))"
  else
    log "Fern-Support nicht vollständig eingerichtet — DVhub startet trotzdem, der Support-Login (sshd) bleibt aus"
  fi
  return 0
}

prepare_app() {
  install -d -m 0750 "$CONFIG_DIR" "$APP_DATA" && chown "$RUN_USER:$RUN_USER" "$CONFIG_DIR" "$APP_DATA" || return 1
  fix_owner "$CONFIG_DIR" "$APP_DATA"
  as_app mkdir -p "$CONFIG_DIR/tls" || true
  as_app find "$CONFIG_DIR" -maxdepth 1 -type f -name 'config*.json*' ! -perm 600 -exec chmod 600 {} + 2>/dev/null || true
  prepare_config || return 1
  reconcile_profiles
  ensure_appliance_id || log "WARNUNG: appliance-id nicht angelegt"
  # Fern-Support (P19-3): SSH-Schlüssel und relay.json wie Node relay-sidecar.mjs, idempotent und ohne Netz.
  # Fehler brechen den Start nicht ab; das Ergebnis-JSON wandert als Logzeile.
  local sp_out sp_ok=0
  if sp_out=$(as_app /usr/local/bin/dvhub support-prep --data-dir "$APP_DATA" 2>&1); then
    log "support-prep: $sp_out"; sp_ok=1
  else
    log "WARNUNG: support-prep fehlgeschlagen: $sp_out"
  fi
  setup_support_login "$sp_ok" || true
  start_avahi
}

# Adresse von DVhub für die eigenen Abfragen (Port aus der Config, wie dvhub-healthcheck).
app_url() {
  local p
  p=$(jq -r '.httpPort // empty' "$CONFIG_PATH" 2>/dev/null)
  case "$p" in ''|*[!0-9]*) p="${DVHUB_HTTP_PORT:-8080}" ;; esac
  echo "http://127.0.0.1:$p"
}

start_app() {
  [ "${DVHUB_READ_ONLY:-}" != 1 ] || log "ACHTUNG: DVHUB_READ_ONLY=1 — DVhub startet nur lesend (kein Schreiben an Geräte)"
  # Ports < 1024 (Modbus 502 für den Direktvermarkter) brauchen CAP_NET_BIND_SERVICE: setpriv gibt nur dieses eine
  # Recht mit (wie docker-entrypoint.sh). Fehlt es dem Container, bleibt es bei su-exec ohne Rechte.
  local drop=(su-exec "$RUN_USER")
  if command -v setpriv >/dev/null 2>&1 \
      && setpriv --reuid="$RUN_USER" --regid="$RUN_USER" --init-groups \
           --inh-caps=-all,+net_bind_service --ambient-caps=-all,+net_bind_service -- true 2>/dev/null; then
    drop=(setpriv --reuid="$RUN_USER" --regid="$RUN_USER" --init-groups
          --inh-caps=-all,+net_bind_service --ambient-caps=-all,+net_bind_service --)
  fi
  (
    unset DVHUB_DB_PASSWORD DVHUB_SUPPORT_SSHD_READY   # das Passwort steht in der Config; Freigabe nur aus diesem Lauf
    [ "$SUP_READY" = 1 ] && export DVHUB_SUPPORT_SSHD_READY=1
    # Ohne eingebaute Datenbank ist das nicht der EnergyLink: dessen lokale API nicht suchen.
    [ "$DB_EXTERN" != 1 ] || [ "${DVHUB_SPINE_API:-}" != auto ] || unset DVHUB_SPINE_API
    export DV_APP_CONFIG="$CONFIG_PATH" DV_DATA_DIR="$APP_DATA"
    # Sicherung/Wiederherstellung aus der Oberfläche und Erweiterungs-Update brauchen den Datenbank-Admin (wie 1.0.x-Kombi).
    [ "$DB_EXTERN" = 1 ] || export DVHUB_DB_ADMIN_USER=postgres DVHUB_DB_ADMIN_PASSWORD="$DB_ADMIN_PW"
    run_as 300 0 "${drop[@]}" /usr/local/bin/dvhub serve
  ) &
  APP_PID=$!
}

# DVhub sucht die Datenbank nur beim Start. Kam sie erst danach, startet der Container einmal geordnet neu
# (wie 1.0.x), außer die Aufzeichnung ist in der Config ausdrücklich aus.
check_recording() {
  [ "$APP_WITHOUT_DB" = 1 ] && [ "$(now)" -ge "$REC_AT" ] || return 0
  if [ "$DB_EXTERN" = 1 ]; then db_reachable || return 0
  else [ -n "$DB_PID" ] && [ "$DB_READY_FOR" = "$DB_PID" ] || return 0; fi
  REC_AT=$(( $(now) + 20 ))
  case "$(wget -q -T 5 -O - "$(app_url)/healthz" 2>/dev/null)" in
    *'"store":true'*) APP_WITHOUT_DB=0; log "DVhub zeichnet wieder auf" ;;
    *'"store":false'*|*'"store":null'*) REC_MISSES=$(( REC_MISSES + 1 )) ;;
  esac
  if [ "$REC_MISSES" -ge 3 ]; then
    if [ "$(jq -r '.telemetry.enabled' "$CONFIG_PATH" 2>/dev/null)" = false ]; then
      APP_WITHOUT_DB=0
      log "Aufzeichnung ist in DVhub ausgeschaltet, kein Neustart nötig"
      return 0
    fi
    # Höchstens ein Neustart je Stunde: scheitert die Einrichtung dauerhaft, soll die Regelung nicht ständig abreißen.
    local last; last=$(cat "$REC_MARK" 2>/dev/null); case "$last" in ''|*[!0-9]*) last=0 ;; esac
    if [ $(( $(now) - last )) -lt 3600 ] && [ "$last" -le "$(now)" ]; then
      [ "$REC_MISSES" != 3 ] || log "DVhub zeichnet nicht auf — der Container hat deswegen gerade erst neu gestartet, nächster Versuch frühestens nach einer Stunde"
      return 0
    fi
    now > "$REC_MARK"
    log "Die Datenbank ist wieder da, DVhub zeichnet aber nicht auf — der Container startet einmal neu"
    shutdown 75
  fi
}

# Datenbank außerhalb erreichbar? (nur TCP-Verbindung, ohne psql; Adresse aus der Config)
db_reachable() {
  local h p
  h=$(jq -r '.telemetry.database.host // empty' "$CONFIG_PATH" 2>/dev/null); p=$(jq -r '.telemetry.database.port // empty' "$CONFIG_PATH" 2>/dev/null)
  [ -n "$h" ] && [ -n "$p" ] || return 1
  timeout 3 bash -c 'exec 3<>"/dev/tcp/$1/$2"' _ "$h" "$p" 2>/dev/null
}

# ---------------------------------------------------------------------------
# Warten und Beenden
# ---------------------------------------------------------------------------
alive() { # <pid>
  local k v
  [ -n "$1" ] && [ -r "/proc/$1/status" ] || return 1
  while read -r k v; do
    if [ "$k" = State: ]; then case "$v" in Z*|X*) return 1 ;; *) return 0 ;; esac; fi
  done < "/proc/$1/status" 2>/dev/null
  return 1
}

pause() { sleep "$1" & local s=$!; wait "$s" 2>/dev/null; kill "$s" 2>/dev/null; wait "$s" 2>/dev/null; return 0; }

stop_child() { # <pid> <signal> <sekunden>
  local pid=$1 sig=$2 end=$(( $(now) + $3 ))
  alive "$pid" || return 0
  kill -s "$sig" "$pid" 2>/dev/null
  while alive "$pid"; do
    if [ "$(now)" -ge "$end" ]; then
      log "Prozess $pid reagiert nicht und wird hart beendet"
      kill -s KILL "$pid" 2>/dev/null
      return 1
    fi
    sleep 0.2
  done
}

shutdown() { # <exit-code>
  STOPPING=1
  trap '' TERM INT
  log "stoppe DVhub, dann die Datenbank"
  stop_child "$APP_PID" TERM "$DVHUB_STOP_SEC"
  log "DVhub ist beendet, schließe die Datenbank"
  stop_child "$DB_PID" INT "$DB_STOP_SEC"
  log "beendet"
  exit "$1"
}

exit_code() { # <pid>
  if [ "$ended" = "$1" ]; then rc=$ended_rc; else wait "$1" 2>/dev/null; rc=$?; fi
}

trap 'STOPPING=1' TERM INT

# ---------------------------------------------------------------------------
# Ablauf
# ---------------------------------------------------------------------------
if [ "$(id -u)" != 0 ]; then
  log "FEHLER: Der Container muss als root starten. Datenbank und DVhub laufen danach mit eigenen Nutzern ohne root."
  exit 1
fi
for d in $([ "$DB_EXTERN" = 1 ] && echo "$CONFIG_DIR $APP_DATA" || echo "$DATA"); do
  if ! awk -v d="$d" '$5 == d { f = 1 } END { exit !f }' /proc/self/mountinfo; then
    log "WARNUNG: $d ist kein Volume — beim nächsten Update gehen alle Daten verloren"
  fi
done
log "DVhub ${DVHUB_VERSION:-?} (${DVHUB_REVISION:-?}), Node-Stand ${DVHUB_NODE_REF:-?}"

install -d -m 0755 "$SHARED" || exit 1
DB_READY_FOR=""
APP_WITHOUT_DB=0 REC_AT=0 REC_MISSES=0 REC_MARK=/run/dvhub-aufzeichnung-neustart   # überlebt den Neustart, nicht den Tausch des Containers
if [ "$DB_EXTERN" = 1 ]; then
  log "Datenbank außerhalb des Containers (${DVHUB_DB_HOST:-aus der Config}:${DVHUB_DB_PORT:-})"
  DVHUB_PW="${DVHUB_DB_PASSWORD:-}"
fi
if [ "$DB_EXTERN" = 0 ]; then
install -d -m 0755 "$DATA" || exit 1
install -d -m 0700 "$SECRETS" || exit 1
ln -sfn "$PGDATA" /run/dvhub-dbvol      # Platz-Wache von DVhub: misst diese Platte
DVHUB_PW="$(secret db-dvhub)" && DB_ADMIN_PW="$(secret db-admin)" \
  || { log "FEHLER: $SECRETS ist nicht beschreibbar (Speicher voll?)"; exit 1; }

start_db
if wait_db && setup_db; then
  DB_READY_FOR=$DB_PID
  log "Datenbank bereit"
else
  APP_WITHOUT_DB=1
  [ "$STOPPING" = 1 ] || log "FEHLER: Datenbank nicht bereit — DVhub startet trotzdem und läuft ohne Aufzeichnung"
fi
fi
[ "$STOPPING" = 1 ] && shutdown 0
prepare_app || log "FEHLER: Vorbereitung unvollständig — DVhub startet trotzdem"
if [ "$DB_EXTERN" = 1 ] && [ -n "$(jq -r '.telemetry.database.host // empty' "$CONFIG_PATH" 2>/dev/null)" ] \
    && [ "$(jq -r '.telemetry.enabled' "$CONFIG_PATH" 2>/dev/null)" != false ]; then
  # Wie depends_on: bis 120 s auf die Datenbank warten; kommt sie später, startet check_recording einmal neu.
  for _ in $(seq 1 60); do db_reachable && break; [ "$STOPPING" = 1 ] && shutdown 0; pause 2; done
  db_reachable || { APP_WITHOUT_DB=1; log "WARNUNG: Datenbank nicht erreichbar — DVhub startet ohne Aufzeichnung"; }
fi
start_app
APP_AT=$(now) EXT_AT=0

while :; do
  [ "$STOPPING" = 1 ] && shutdown 0
  t=$(now)
  [ -n "$DB_PID" ] && [ $(( t - DB_UP )) -ge 300 ] && DB_WAIT=2

  if [ "$DB_EXTERN" = 0 ] && [ -z "$DB_PID" ] && [ "$t" -ge "$DB_AT" ]; then
    log "starte die Datenbank neu"
    start_db
  fi
  if [ -n "$DB_PID" ] && [ "$DB_READY_FOR" != "$DB_PID" ] && { [ "$SETUP_FOR" != "$DB_PID" ] || [ "$t" -ge "$SETUP_AT" ]; } \
      && su-exec postgres pg_isready -q -h /var/run/postgresql -p "$DB_PORT" -U postgres; then
    if setup_db; then
      DB_READY_FOR=$DB_PID
      # Auch wenn DVhub beim Start eine Datenbank hatte: fiel sie während seiner Einrichtung aus, gibt DVhub auf.
      APP_WITHOUT_DB=1 REC_AT=$(( $(now) + 60 )) REC_MISSES=0
      log "Datenbank wieder bereit"
    fi
  fi
  # Datenbank außerhalb: fällt sie kurz nach dem Start aus (DVhub richtet sie gerade ein), später prüfen, ob DVhub aufzeichnet.
  if [ "$DB_EXTERN" = 1 ] && [ "$APP_WITHOUT_DB" = 0 ] && [ $(( t - APP_AT )) -lt 300 ] && [ "$t" -ge "$EXT_AT" ] \
      && [ -n "$(jq -r '.telemetry.database.host // empty' "$CONFIG_PATH" 2>/dev/null)" ]; then
    EXT_AT=$(( t + 5 ))
    db_reachable || { APP_WITHOUT_DB=1 REC_AT=$(( t + 60 )) REC_MISSES=0; }
  fi
  check_recording

  if ! alive "$TICK_PID"; then sleep 2 & TICK_PID=$!; fi
  ended=""
  wait -n -p ended 2>/dev/null
  ended_rc=$?
  [ "$STOPPING" = 1 ] && shutdown 0

  if ! alive "$APP_PID"; then
    exit_code "$APP_PID"
    log "DVhub hat sich beendet (Code $rc) — der Container startet neu"
    [ "$rc" -eq 0 ] && rc=75
    shutdown "$rc"
  fi
  if [ -n "$DB_PID" ] && ! alive "$DB_PID"; then
    exit_code "$DB_PID"
    log "Datenbank hat sich beendet (Code $rc), Neustart in $DB_WAIT s"
    retry_db
  fi
done
