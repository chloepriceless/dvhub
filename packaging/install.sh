#!/usr/bin/env bash
# install.sh — frische native Installation von DVhub 1.1 aus einem Release-Paket (packaging/build-release.sh), ohne
# Node und ohne 1.0.x-Vorstand. Gleiches Layout wie die 1.0.x-Pakete (dvhub-release): /opt/dvhub/releases/<version>,
# /opt/dvhub/current → releases/<version>, Unit dvhub.service, /etc/dvhub/config.json, /var/lib/dvhub. Läuft als root.
#
#   install.sh <paket.tar.gz> [--allowed-signers DATEI | --unsigniert] [--kanal dev|stable] [--db auto|ja|nein]
#              [--http-port 8080] [--kein-start]
#
# Signatur: <paket>.sig (ssh-keygen; Namensraum stable dvhub-release, dev dvhub-release-dev) gegen --allowed-signers;
# ohne Prüfung nur mit ausdrücklichem --unsigniert. --kanal (Vorgabe dev) muss immer zum Kanal im Manifest passen,
# auch mit --unsigniert. Datenbank (--db auto): läuft ein lokales PostgreSQL, legt das Skript Rolle und
# Datenbank „dvhub“ an (Passwort zufällig, nur in der Config), nimmt TimescaleDB, wenn das Paket der Box sie anbietet,
# und stellt PostgreSQL schreibarm ein (conf.d/dvhub-writes.conf, wie pg-write-tuning.sh des Node-Stands); sonst
# läuft DVhub ohne Aufzeichnung. Wiederholbar: gleiches Paket → nichts ändert sich; anderes Paket → Wechsel wie über
# „Update“ (dvhub-release: Gesundheitsprüfung, automatisch zurück, Rückweg möglich, ältere Stände werden aufgeräumt).
# Der Inhalt einer vorhandenen Config bleibt immer unverändert; Ordner, Benutzer und eigene Environment-Zeilen einer
# vorhandenen Unit ebenso.
# 1.1 steuert wie 1.0.x; nur lesend allein mit DVHUB_READ_ONLY=1 in der Unit.
set -euo pipefail
SERVICE_NAME=${SERVICE_NAME:-dvhub} UNIT_DIR=${DVHUB_UNIT_DIR:-/etc/systemd/system}
UNIT=$UNIT_DIR/$SERVICE_NAME.service LIBEXEC=/usr/local/libexec
alt() { { sed -n "s/^Environment=\"\{0,1\}$1=\([^\" ]*\)\"\{0,1\}$/\1/p" "$UNIT" 2>/dev/null || true; } | tail -n 1; }   # Wert aus der vorhandenen Unit
INSTALL_DIR=${INSTALL_DIR:-$(alt INSTALL_DIR)}; INSTALL_DIR=${INSTALL_DIR:-/opt/dvhub}
CFG=""; [ -n "${CONFIG_DIR:-}" ] || { CFG=$(alt DV_APP_CONFIG); CONFIG_DIR=${CFG%/*}; }
CONFIG_DIR=${CONFIG_DIR:-/etc/dvhub}; CFG=${CFG:-$CONFIG_DIR/config.json}
DATA_DIR=${DATA_DIR:-$(alt DV_DATA_DIR)}; DATA_DIR=${DATA_DIR:-/var/lib/dvhub}
[ -n "${SERVICE_USER:-}" ] || SERVICE_USER=$({ sed -n 's/^User=//p' "$UNIT" 2>/dev/null || true; } | tail -n 1); SERVICE_USER=${SERVICE_USER:-dvhub}
PAKET="" SIGNERS="" UNSIGNIERT=0 KANAL=dev DB=auto HTTP_PORT=8080 START=1
log() { echo "install (1.1): $*"; }
die() { echo "install (1.1): FEHLER: $*" >&2; exit 1; }
while [ $# -gt 0 ]; do case "$1" in
  --allowed-signers) SIGNERS=$2; shift 2;; --unsigniert) UNSIGNIERT=1; shift;; --kanal) KANAL=$2; shift 2;;
  --db) DB=$2; shift 2;; --http-port) HTTP_PORT=$2; shift 2;; --kein-start) START=0; shift;;
  -*) die "unbekannte Option $1";; *) PAKET=$1; shift;; esac; done
[ -n "$PAKET" ] && [ -f "$PAKET" ] || die "Aufruf: $0 <paket.tar.gz> [--allowed-signers DATEI | --unsigniert] [--db auto|ja|nein]"
[ "$(id -u)" = 0 ] || die "nur als root"
case "$DB" in auto|ja|nein) ;; *) die "--db auto|ja|nein";; esac
case "$KANAL" in dev|stable) ;; *) die "--kanal dev|stable";; esac
case "$HTTP_PORT" in ''|*[!0-9]*) die "--http-port: Zahl";; esac
command -v systemctl >/dev/null && [ -d /run/systemd/system ] || die "braucht systemd"

# 0. Zur Prüfung nur ssh-keygen (openssh-client), falls es fehlt; alles Weitere erst nach der Prüfung (Schritt 1b).
if [ "$UNSIGNIERT" != 1 ] && ! command -v ssh-keygen >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then
  { timeout 60 apt-get update -qq >/dev/null 2>&1 || true; DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends openssh-client >/dev/null 2>&1; } || true
fi

# 1. Paket prüfen: Signatur, Manifest (Name, Laufzeit, Architektur). Geprüft und ausgepackt wird dieselbe Kopie in einem
# Ordner, den nur root erreicht: am Ursprungsort könnte die Datei zwischen Prüfung und Auspacken getauscht werden.
TMPD=$(mktemp -d /var/tmp/dvhub-install.XXXXXX); T=""; trap 'rm -rf "$TMPD" ${T:+"$T"}' EXIT
cp -- "$PAKET" "$TMPD/paket.tar.gz" || die "Paket nicht kopierbar (Platz in /var/tmp?)"
[ ! -f "$PAKET.sig" ] || cp -- "$PAKET.sig" "$TMPD/paket.tar.gz.sig"
if [ -n "$SIGNERS" ] && [ -f "$SIGNERS" ]; then cp -- "$SIGNERS" "$TMPD/signers"; SIGNERS=$TMPD/signers; fi
PAKET=$TMPD/paket.tar.gz
if [ "$UNSIGNIERT" = 1 ]; then log "WARNUNG: Signatur nicht geprüft (--unsigniert)"
else
  [ -f "$SIGNERS" ] || die "--allowed-signers DATEI fehlt (oder ausdrücklich --unsigniert)"
  [ -f "$PAKET.sig" ] || die "Signatur <paket>.sig fehlt"
  # Namensräume wie dvhub-release und publish-release.sh: stable dvhub-release (Release-Schlüssel), dev dvhub-release-dev.
  case "$KANAL" in stable) NS=dvhub-release ;; *) NS=dvhub-release-dev ;; esac
  ssh-keygen -Y verify -f "$SIGNERS" -I dvhub-release -n "$NS" -s "$PAKET.sig" < "$PAKET" >/dev/null 2>&1 \
    || die "Signatur ungültig (Namensraum $NS)"
  log "Signatur gültig"
fi
MAN=$(tar -xzOf "$PAKET" ./.dvhub-release.json 2>/dev/null || tar -xzOf "$PAKET" .dvhub-release.json 2>/dev/null) || die "kein .dvhub-release.json im Paket"
feld() { printf '%s\n' "$MAN" | sed -n "s/^  \"$1\": \"\([^\"]*\)\",\{0,1\}$/\1/p" | head -n 1; }
VERSION=$(feld version) ARCH=$(feld arch) RUNTIME=$(feld runtime)
[ "$(feld name)" = dvhub ] && [ "$RUNTIME" = rust ] || die "kein DVhub-1.1-Paket (name/runtime)"
# Kanal unabhängig von der Signatur: der Namensraum allein sagt nicht, dass das Paket zu diesem Kanal gehört.
[ "$(feld channel)" = "$KANAL" ] || die "Paket ist Kanal '$(feld channel)', verlangt --kanal $KANAL"
case "$VERSION" in ''|*/*|.*|*[!A-Za-z0-9.+_-]*) die "Version im Manifest unzulässig";; esac
HOST_ARCH=$(dpkg --print-architecture 2>/dev/null || uname -m)
case "$HOST_ARCH" in aarch64) HOST_ARCH=arm64;; x86_64) HOST_ARCH=amd64;; armv7l|armhf) HOST_ARCH=armhf;; esac
case "$(uname -m)" in armv6*) die "Dieses Gerät hat einen ARMv6-Prozessor (z. B. Raspberry Pi Zero oder Pi 1). DVhub 1.1 braucht mindestens ARMv7, z. B. Pi Zero 2 W, Pi 2, 3, 4 oder 5.";; esac
[ "$ARCH" = "$HOST_ARCH" ] || die "Paket für $ARCH, diese Box ist $HOST_ARCH"
log "DVhub $VERSION ($ARCH)"

# 1b. Pakete (erst nach der Paketprüfung: ein abgelehntes Paket darf nichts installieren), die der Node-Installer ebenfalls einrichtet und die diese Funktionen brauchen: sudo (Oberfläche → Dienst),
# SSH-Server/-Client und autossh (Fern-Support), OpenVPN/strongSwan/WireGuard (VPN), curl (Paket-Download über https).
# Nur, was fehlt; ohne apt oder ohne Netz nur ein Hinweis (die Box funktioniert dann ohne diese Funktionen).
FEHLEN=""
for pr in "sudo:sudo" "sshd:openssh-server" "ssh:openssh-client" "autossh:autossh" "openvpn:openvpn" "ipsec:strongswan" "wg:wireguard-tools" "curl:curl"; do
  command -v "${pr%%:*}" >/dev/null 2>&1 || [ -x "/usr/sbin/${pr%%:*}" ] || FEHLEN="$FEHLEN ${pr#*:}"
done
if [ -n "$FEHLEN" ]; then
  if command -v apt-get >/dev/null 2>&1 && { timeout 60 apt-get update -qq >/dev/null 2>&1 || true; DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends $FEHLEN >/dev/null 2>&1; }; then log "installiert:$FEHLEN"
  else log "HINWEIS: nicht installiert (kein apt oder kein Netz):$FEHLEN — Update-Knopf, VPN oder Fern-Support gehen erst damit"; fi
fi

# 2. Dienstbenutzer und Ordner (Programm gehört root, Config/Daten dem Dienstbenutzer).
id -u "$SERVICE_USER" >/dev/null 2>&1 || { useradd -r -M -d "$DATA_DIR" -s /usr/sbin/nologin -U "$SERVICE_USER"; log "Benutzer $SERVICE_USER angelegt"; }
install -d -o root -g root -m 0755 "$INSTALL_DIR" "$INSTALL_DIR/releases"
for d in "$CONFIG_DIR" "$DATA_DIR"; do
  [ ! -L "$d" ] || die "$d ist ein Verweis"
  install -d -o "$SERVICE_USER" -g "$SERVICE_USER" -m 0750 "$d"
done

# 3. Programmstand auspacken (neben dem Ziel, dann umbenennen) und current umschalten.
NEU=0 REL="$INSTALL_DIR/releases/$VERSION"
if [ -d "$REL" ] && [ -f "$REL/.dvhub-release.json" ] && [ "$(cat "$REL/.dvhub-release.json")" = "$MAN" ]; then
  log "Stand $VERSION liegt schon da"
else
  T=$(mktemp -d "$INSTALL_DIR/releases/.neu-XXXXXX")
  tar -xzf "$PAKET" -C "$T" --no-same-owner --no-same-permissions && chown -R 0:0 "$T" && chmod -R go-w "$T" && chmod 0755 "$T"
  [ -x "$T/bin/dvhub" ] && [ -x "$T/libexec/dvhub-start" ] && [ -x "$T/post-update.sh" ] || die "Paket unvollständig"
  [ ! -e "$REL" ] || mv -f "$REL" "$REL.alt-$(date +%Y%m%d%H%M%S)"
  sync -f "$T" 2>/dev/null || sync; mv "$T" "$REL"; T=""; NEU=1
  log "ausgepackt nach $REL"
fi
# Läuft hier schon ein anderer Stand aus einem Paket, schaltet Schritt 7 über dvhub-release um (mit Rückweg).
VORHER=$(readlink "$INSTALL_DIR/current" 2>/dev/null || true); VORHER=${VORHER#releases/}; WECHSEL=0
if [ -n "$VORHER" ] && [ "$VORHER" != "$VERSION" ] && [ -f "$INSTALL_DIR/releases/$VORHER/.dvhub-release.json" ]; then
  WECHSEL=1
  [ "$START" = 1 ] || { log "DVhub $VERSION liegt bereit, $VORHER läuft weiter (--kein-start: kein Wechsel ohne Gesundheitsprüfung)"; exit 0; }
elif [ "$VORHER" != "$VERSION" ]; then
  ln -sfn "releases/$VERSION" "$INSTALL_DIR/.current-neu" && mv -fT "$INSTALL_DIR/.current-neu" "$INSTALL_DIR/current"; NEU=1
  log "current → releases/$VERSION"
fi
# Wie die 1.0.x-Pakete: /opt/dvhub/<eintrag> → current/<eintrag> (nur anlegen, was fehlt).
for n in $(ls "$INSTALL_DIR/current/"); do [ -e "$INSTALL_DIR/$n" ] || [ -L "$INSTALL_DIR/$n" ] || ln -s "current/$n" "$INSTALL_DIR/$n"; done

# 4. Datenbank (lokales PostgreSQL), nur für eine neue Config.
DBJSON='"telemetry": {"enabled": false}'
pg() { runuser -u postgres -- psql -X -q -v ON_ERROR_STOP=1 "$@"; }
pg_da() { command -v psql >/dev/null && runuser -u postgres -- psql -XAtqc 'select 1' >/dev/null 2>&1; }
if [ -e "$CFG" ] || [ -L "$CFG" ]; then
  log "Config $CFG vorhanden — bleibt unverändert"; DB=bestand
elif [ "$DB" != nein ]; then
  if pg_da; then
    PGPORT_=$(runuser -u postgres -- psql -XAtqc 'show port')
    PW=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
    APP_PW="$PW" pg -d postgres <<'SQL'
SET log_min_error_statement = panic;
\getenv app_pw APP_PW
SELECT 'CREATE ROLE dvhub LOGIN' WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'dvhub') \gexec
ALTER ROLE dvhub PASSWORD :'app_pw';
SELECT 'CREATE DATABASE dvhub OWNER dvhub' WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'dvhub') \gexec
SQL
    TS=false
    if [ "$(runuser -u postgres -- psql -XAtqc "select count(*) from pg_available_extensions where name='timescaledb'")" = 1 ]; then
      pg -d dvhub -c 'SET client_min_messages = warning' -c 'CREATE EXTENSION IF NOT EXISTS timescaledb' && TS=true \
        || log "WARNUNG: TimescaleDB angeboten, aber nicht anlegbar (shared_preload_libraries?) — DVhub läuft ohne"
    else log "TimescaleDB nicht vorhanden — DVhub zeichnet in einfachen Tabellen auf"; fi
    DBJSON="\"telemetry\": {\"enabled\": true, \"database\": {\"host\": \"127.0.0.1\", \"port\": $PGPORT_, \"name\": \"dvhub\", \"user\": \"dvhub\", \"password\": \"$PW\", \"timescaledb\": $TS}}"
    DB=ja; log "Datenbank dvhub auf Port $PGPORT_ eingerichtet (TimescaleDB: $TS)"
  elif [ "$DB" = ja ]; then die "--db ja, aber kein laufendes lokales PostgreSQL"
  else DB=nein; log "kein lokales PostgreSQL — DVhub läuft ohne Aufzeichnung"; fi
fi
if [ "$DB" = ja ] || { [ "$DB" = bestand ] && pg_da && [ "$(runuser -u postgres -- psql -XAtqc "select count(*) from pg_roles where rolname='dvhub'")" = 1 ]; }; then
  # Schreibarm (Befund P19, 08.12.2026): siehe docs/abweichungen/P19.md P19-14. Datei nur bei Änderung schreiben.
  CONF_DIR=$(dirname "$(runuser -u postgres -- psql -XAtqc 'show config_file')")/conf.d
  if [ -d "$CONF_DIR" ] && [ ! -L "$CONF_DIR/dvhub-writes.conf" ]; then
    W=$(mktemp); printf '%s\n' "# DVhub 1.1 (install.sh): PostgreSQL schreibarm (SD-Karte, eMMC). Wird bei jedem install.sh überschrieben." \
      "synchronous_commit = off" "wal_writer_delay = 1s" "checkpoint_timeout = 60min" "wal_compression = on" \
      "min_wal_size = 32MB" "max_wal_size = 128MB" "shared_buffers = 64MB" "work_mem = 2MB" "maintenance_work_mem = 16MB" \
      "max_parallel_workers_per_gather = 0" "max_parallel_maintenance_workers = 0" "autovacuum_max_workers = 2" > "$W"
    if ! cmp -s "$W" "$CONF_DIR/dvhub-writes.conf"; then
      install -o root -g root -m 0644 "$W" "$CONF_DIR/.dvhub-writes.neu" && mv -f "$CONF_DIR/.dvhub-writes.neu" "$CONF_DIR/dvhub-writes.conf"
      systemctl restart postgresql && log "PostgreSQL schreibarm eingestellt und neu gestartet ($CONF_DIR/dvhub-writes.conf)"
    fi
    rm -f "$W"
  else log "WARNUNG: kein conf.d für PostgreSQL gefunden — Schreib-Einstellungen nicht gesetzt"; fi
fi

# 5. Config anlegen (nur wenn sie fehlt): Zugangsschlüssel zufällig, 0600, Dienstbenutzer.
if [ ! -e "$CFG" ] && [ ! -L "$CFG" ]; then
  umask 077; C=$(mktemp "$CONFIG_DIR/.config-neu-XXXXXX")
  printf '{\n  "httpPort": %s,\n  "apiToken": "%s",\n  %s\n}\n' "$HTTP_PORT" "$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')" "$DBJSON" > "$C"
  chown "$SERVICE_USER:$SERVICE_USER" "$C" && chmod 0600 "$C" && sync -f "$C" 2>/dev/null; mv "$C" "$CFG"; umask 022
  log "Config $CFG angelegt"
fi
PORT=$("$REL/libexec/dvhub-json" "$CFG" httpPort 2>/dev/null || true); PORT=${PORT#[ns]:}; case "$PORT" in ''|*[!0-9]*) PORT=8080;; esac

# 6. Unit + Starthilfe (post-update.sh des Pakets: /usr/local/libexec/dvhub-start und Drop-in), nur bei Änderung.
U=$(mktemp); W=""
# Eigene Environment-Zeilen des Betreibers (z. B. DVHUB_READ_ONLY=1) übernehmen. Sie stehen vor unseren: bei gleichem
# Namen gilt der letzte Eintrag, also unserer.
eigene_umgebung() {
  local z n
  while IFS= read -r z; do
    n=${z#Environment=}; n=${n#[\"\']}; n=${n%%=*}
    case "$z" in
      Environment=*' '*) ;;   # mehrere Werte in einer Zeile: ganz übernehmen
      Environment=*) case " INSTALL_DIR SERVICE_NAME DV_APP_CONFIG DV_DATA_DIR DV_ENABLE_SERVICE_ACTIONS DV_SERVICE_NAME DV_SERVICE_USE_SUDO " in *" $n "*) continue;; esac;;
      EnvironmentFile=*|PassEnvironment=*|UnsetEnvironment=*) ;;
      *) continue;;
    esac
    printf '%s\n' "$z"
  done < "$UNIT"
}
EIGEN=""; [ ! -f "$UNIT" ] || EIGEN=$(eigene_umgebung)
cat > "$U" <<UNIT
# DVhub 1.1 (install.sh). Start über dvhub-start: 1.1 aus current/bin/dvhub.
[Unit]
Description=DVhub
After=network-online.target postgresql.service
Wants=network-online.target
[Service]
Type=simple
User=$SERVICE_USER
Group=$SERVICE_USER
WorkingDirectory=$DATA_DIR
ExecStart=/usr/local/libexec/dvhub-start
ExecStartPre=-+/usr/bin/bash $INSTALL_DIR/current/post-update.sh${EIGEN:+
$EIGEN}
Environment=INSTALL_DIR=$INSTALL_DIR
Environment=SERVICE_NAME=$SERVICE_NAME
Environment=DV_APP_CONFIG=$CFG
Environment=DV_DATA_DIR=$DATA_DIR
Environment=DV_ENABLE_SERVICE_ACTIONS=1
Environment=DV_SERVICE_NAME=$SERVICE_NAME.service
Environment=DV_SERVICE_USE_SUDO=1
Restart=always
RestartSec=2
TimeoutStopSec=90
PrivateTmp=yes
ProtectHome=yes
[Install]
WantedBy=multi-user.target
UNIT
if ! cmp -s "$U" "$UNIT"; then
  install -o root -g root -m 0644 "$U" "$UNIT_DIR/.$SERVICE_NAME.service.neu" && mv -f "$UNIT_DIR/.$SERVICE_NAME.service.neu" "$UNIT"
  NEU=1; log "Unit $SERVICE_NAME.service geschrieben"
fi
rm -f "$U"
post_update() { INSTALL_DIR=$INSTALL_DIR SERVICE_NAME=$SERVICE_NAME DVHUB_UNIT_DIR=$UNIT_DIR SERVICE_USER=$SERVICE_USER CONFIG_PATH=$CFG CONFIG_DIR=$CONFIG_DIR DATA_DIR=$DATA_DIR "$INSTALL_DIR/current/post-update.sh" | sed 's/^/  /'; }
[ "$WECHSEL" = 1 ] || post_update   # beim Wechsel macht das dvhub-release nach dem Umschalten
systemctl daemon-reload
# Vertrauen für spätere Updates (dvhub-release-Format): nur, wenn mitgegeben.
if [ -n "$SIGNERS" ]; then install -d -m 0755 /etc/dvhub-release; cmp -s "$SIGNERS" /etc/dvhub-release/allowed_signers || install -m 0644 "$SIGNERS" /etc/dvhub-release/allowed_signers; fi

# SSH-Server für den Fern-Support-Tunnel wie der Node-Installer: der Tunnel bildet relay:<shellPort> → 127.0.0.1:22 ab.
systemctl enable --now ssh 2>/dev/null || systemctl enable --now sshd 2>/dev/null || true

# 7. Starten und auf /healthz warten (ohne curl: bash /dev/tcp).
[ "$START" = 1 ] || { log "fertig (nicht gestartet, --kein-start)"; exit 0; }
systemctl enable -q "$SERVICE_NAME"
if [ "$WECHSEL" = 1 ]; then
  # Der Pakethelfer aus dem neuen (geprüften) Paket, mit den Ordnern dieser Box: der installierte kennt „local“ vielleicht noch nicht.
  sed -e "s|^INSTALL_DIR=\"@INSTALL_DIR@\"\$|INSTALL_DIR=\"$INSTALL_DIR\"|" -e "s|^CONFIG_DIR=\"@CONFIG_DIR@\"\$|CONFIG_DIR=\"$CONFIG_DIR\"|" \
      -e "s|^SERVICE_USER=\"@SERVICE_USER@\"\$|SERVICE_USER=\"$SERVICE_USER\"|" -e "s|^SERVICE_NAME=\"@SERVICE_NAME@\"\$|SERVICE_NAME=\"$SERVICE_NAME\"|" \
      -e 's|^INSTALLED="@INSTALLED@"$|INSTALLED="1"|' "$REL/libexec/dvhub-release" > "$TMPD/dvhub-release"
  cp "$REL/libexec/dvhub-json" "$TMPD/dvhub-json"; chmod 0755 "$TMPD/dvhub-release" "$TMPD/dvhub-json"
  log "wechsle von $VORHER auf $VERSION"
  bash "$TMPD/dvhub-release" _job local "$VERSION" 2>&1 | sed 's/^/  /' || die "Wechsel auf $VERSION nicht gelungen, es läuft $(readlink "$INSTALL_DIR/current") (Meldung oben)"
  log "DVhub $VERSION läuft, zurück geht es mit: $LIBEXEC/dvhub-release rollback"; exit 0
fi
if [ "$NEU" = 1 ] || ! systemctl -q is-active "$SERVICE_NAME"; then systemctl restart "$SERVICE_NAME"; fi
hz() { local r; exec 3<>"/dev/tcp/127.0.0.1/$PORT" || return 1
  printf 'GET /healthz HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n' >&3; r=$(timeout 5 head -n 1 <&3 || true); exec 3>&-
  case "$r" in "HTTP/1."?" 200"*) return 0;; esac; return 1; }
for i in $(seq 1 120); do if hz 2>/dev/null; then log "DVhub $VERSION läuft (http://<box>:$PORT, Gesundheit 127.0.0.1:$PORT/healthz nach ${i}s)"; exit 0; fi; sleep 1; done
journalctl -u "$SERVICE_NAME" --no-pager -n 20 2>/dev/null || true
die "DVhub antwortet nach 120 s nicht auf 127.0.0.1:$PORT/healthz"
