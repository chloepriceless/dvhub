#!/usr/bin/env bash
# post-update.sh von DVhub 1.1 (native Pakete). Läuft als root: aus dvhub-release nach dem Umschalten (vor dem
# Neustart) und bei jedem Start als ExecStartPre der Unit. Macht nur das, was 1.1 braucht, und nur, wenn es fehlt:
#   1. /usr/local/libexec/dvhub-start (Starthilfe für 1.1 UND 1.0.x)
#   2. Drop-in <unit>.d/50-dvhub-start.conf: ExecStart → dvhub-start
#      und CPUWeight für DVhub und die lokale Datenbank (10-dvhub-cpu.conf)
#   3. Box-Ausstattung wie der Node-Installer (P19-10): Hilfsskripte, dvhub-release (bash), Vertrauensanker, sudoers, Fern-Support;
#      alles nur, wenn es fehlt – eine 1.0.x-Box behält ihr Eingerichtetes, so bleibt der Rückweg ein reines Umschalten.
#   4. Herstellerprofile neben der Config abgleichen, Rechte der Config und ihrer Sicherungen (0600)
# In Ordnern, die dem Dienst- oder Support-Benutzer gehören, schreibt root nie selbst (Verweise dort führten überallhin).
# Nichts wird gelöscht.
set -u
INSTALL_DIR=${INSTALL_DIR:-/opt/dvhub}
SERVICE_NAME=${SERVICE_NAME:-${DV_SERVICE_NAME:+${DV_SERVICE_NAME%.service}}}; SERVICE_NAME=${SERVICE_NAME:-dvhub}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
LIBEXEC=${DVHUB_LIBEXEC:-/usr/local/libexec}
UNIT_DIR=${DVHUB_UNIT_DIR:-/etc/systemd/system}
log() { echo "post-update (1.1): $*"; }
# Config- und Datenordner wie die Unit (Node post-update.sh): beim Dienststart stehen DV_APP_CONFIG/DV_DATA_DIR in der
# Umgebung, aus dvhub-release nicht — dann aus der Unit (systemctl führt Drop-ins zusammen). Sonst bekäme eine Box mit
# eigenen Ordnern Hilfsskripte und Fern-Support für /etc/dvhub und /var/lib/dvhub.
unit_env() {
  local v=""
  v=$(systemctl show -p Environment --value "$SERVICE_NAME.service" 2>/dev/null | tr ' ' '\n' | sed -n "s/^$1=//p" | head -n 1)
  [ -n "$v" ] || v=$(sed -n "s/^Environment=\"\{0,1\}$1=\([^\" ]*\)\"\{0,1\}$/\1/p" "$UNIT_DIR/$SERVICE_NAME.service" 2>/dev/null | tail -n 1)
  printf '%s' "$v"
}
if [ -z "${CONFIG_DIR:-}" ] && [ -z "${CONFIG_PATH:-}" ]; then
  CONFIG_PATH=${DV_APP_CONFIG:-$(unit_env DV_APP_CONFIG)}
  [ -z "$CONFIG_PATH" ] || CONFIG_DIR=$(dirname "$CONFIG_PATH")
fi
CONFIG_DIR=${CONFIG_DIR:-/etc/dvhub}; CONFIG_PATH=${CONFIG_PATH:-$CONFIG_DIR/config.json}
DATA_DIR=${DATA_DIR:-${DV_DATA_DIR:-$(unit_env DV_DATA_DIR)}}; DATA_DIR=${DATA_DIR:-/var/lib/dvhub}
[ "$(id -u)" = 0 ] || { log "nur als root"; exit 1; }
neu=0
# Nur ersetzen, was sich geändert hat (wenig schreiben), immer über eine neue Datei + rename. Umbenannt wird nur eine
# vollständig geschriebene (voller Datenträger): sonst bleibt die alte Fassung, die halbe wird entfernt.
setze() { # <ziel> <modus> <quelle-datei>
  if [ -f "$1" ] && [ ! -L "$1" ] && cmp -s "$3" "$1" && [ "$(stat -c %a "$1")" = "$2" ] && [ "$(stat -c %u "$1")" = 0 ]; then return 0; fi
  if mkdir -p "$(dirname "$1")" && install -o root -g root -m "$2" "$3" "$1.neu-$$" && cmp -s "$3" "$1.neu-$$"; then
    sync -f "$1.neu-$$" 2>/dev/null || sync
    mv -f "$1.neu-$$" "$1" && { log "geschrieben: $1"; neu=1; return 0; }
  fi
  rm -f "$1.neu-$$"; log "FEHLER: $1 nicht geschrieben (Datenträger voll oder schreibgeschützt?) — alte Fassung bleibt"; return 1
}
SERVICE_USER=${SERVICE_USER:-$(sed -n 's/^User=//p' "$UNIT_DIR/$SERVICE_NAME.service" 2>/dev/null | head -n 1)}; SERVICE_USER=${SERVICE_USER:-dvhub}
helfer() { # <quelle> <ziel>: Platzhalter füllen wie dvhub_install_helper des Node-Installers, nur bei Änderung
  local src=$1 dest=$2 t; [ -f "$src" ] || return 0
  # Nebendatei nur im Zielordner: aus /tmp wäre das mv eine Kopie, die halb liegen bleiben kann.
  t=$(mktemp "$dest.XXXXXX") || return 1
  sed -e "s|^INSTALL_DIR=\"@INSTALL_DIR@\"\$|INSTALL_DIR=\"$INSTALL_DIR\"|" -e "s|^CONFIG_DIR=\"@CONFIG_DIR@\"\$|CONFIG_DIR=\"$CONFIG_DIR\"|" \
      -e "s|^SERVICE_USER=\"@SERVICE_USER@\"\$|SERVICE_USER=\"$SERVICE_USER\"|" -e "s|^SERVICE_NAME=\"@SERVICE_NAME@\"\$|SERVICE_NAME=\"$SERVICE_NAME\"|" \
      -e 's|^INSTALLED="@INSTALLED@"$|INSTALLED="1"|' "$src" > "$t" && chmod 0755 "$t" && chown root:root "$t" || { rm -f "$t"; return 1; }
  if [ -f "$dest" ] && [ ! -L "$dest" ] && cmp -s "$t" "$dest"; then rm -f "$t"; return 0; fi
  mv -f "$t" "$dest" || { rm -f "$t"; return 1; }
  log "geschrieben: $dest"; neu=1
}
# dvhub-release: bash-Ersatz (ohne Node). Er ersetzt auch einen Node-Helfer von 1.0.x: Nur er kennt den Rückweg einer
# git-Box, die per „migrate“ ohne vorigen Paket-Stand auf 1.1 kam (neuestes 1.0.x des Kanals, Christin 17.12.2026).
# Ein Rückweg auf 1.0.x legt dessen Node-Helfer wieder hin (post-update.sh von 1.0.x); das Zustandsformat ist dasselbe.
# Nicht, solange der Node-Helfer noch arbeitet: Während seiner Umstellung (state.json „migration“, Sperre
# /run/dvhub-release.lock mit Node-Eigentümer, Unit dvhub-release-migrate) kennt nur er Fortsetzung und Rückweg auf den
# git-Stand. Dann wechselt ein Übergabe-Dienst (systemd-run, eine Schleife) den Helfer, sobald der Node-Helfer fertig ist
# (alle 90 s, höchstens eine Stunde), mit den hier ermittelten Ordnern; sonst beim nächsten Start.
node_helfer_arbeitet() {
  [ -f "$LIBEXEC/dvhub-release" ] && head -n 1 "$LIBEXEC/dvhub-release" | grep -q node || return 1
  node_umstellung_laeuft
}
# Umstellung oder Auftrag des Node-Helfers aktiv, unabhängig davon, welcher Helfer gerade in libexec liegt.
node_umstellung_laeuft() {
  # Die Sperre teilen sich beide Helfer; nur eine Sperre ohne boot_id (Node schreibt nur die pid) eines lebenden
  # Prozesses gehört dem Node-Helfer.
  local pid
  if [ -f /run/dvhub-release.lock/owner ] && ! grep -q '"boot_id"' /run/dvhub-release.lock/owner; then
    pid=$(sed -n 's/.*"pid":[[:space:]]*\([0-9]*\).*/\1/p' /run/dvhub-release.lock/owner)
    [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && return 0
  fi
  grep -q '^  "migration": {' /var/lib/dvhub-release/state.json 2>/dev/null && return 0
  systemctl is-active --quiet dvhub-release-migrate.service 2>/dev/null && return 0
  return 1
}
# Übergabe-Dienst (siehe unten, nach dem Ende einer Node-Umstellung): nur den Updatehelfer wechseln, sonst nichts
# schreiben. Alle 90 s, höchstens 40-mal; Ende ohne Wechsel, sobald current nicht mehr auf dieses Paket zeigt (Rückweg,
# neueres Paket) oder schon ein bash-Helfer liegt (ein Dienststart dazwischen hat gewechselt, mit dessen Ordnern).
if [ "${1:-}" = --uebergabe ]; then
  for _ in $(seq 40); do
    sleep 90
    [ "$(readlink -f "$INSTALL_DIR/current" 2>/dev/null)" = "$HERE" ] || { log "dvhub-release: current ist nicht mehr $HERE — kein Wechsel"; exit 0; }
    # Nur ein sicher erkannter bash-Helfer gilt als erledigt; ein Lesefehler → nächster Versuch, ein fehlender wird gelegt.
    if [ -e "$LIBEXEC/dvhub-release" ]; then
      erste=$(head -n 1 "$LIBEXEC/dvhub-release" 2>/dev/null) || continue
      case $erste in *node*) ;; *bash*) exit 0 ;; *) continue ;; esac
    fi
    node_umstellung_laeuft && continue
    helfer "$HERE/libexec/dvhub-release" "$LIBEXEC/dvhub-release" && exit 0
    log "WARNUNG: dvhub-release nicht installiert — nächster Versuch in 90 s"
  done
  log "dvhub-release: Node-Helfer nach einer Stunde noch aktiv — Wechsel beim nächsten Start"; exit 1
fi
setze "$LIBEXEC/dvhub-start" 755 "$HERE/libexec/dvhub-start" || { log "FEHLER: dvhub-start nicht geschrieben"; exit 1; }
t=$(mktemp); trap 'rm -f "$t"' EXIT
printf '%s\n' "# DVhub 1.1 (post-update.sh): Start über dvhub-start, startet 1.1 oder 1.0.x je nach current." \
  "[Service]" "ExecStart=" "ExecStart=$LIBEXEC/dvhub-start" "Environment=INSTALL_DIR=$INSTALL_DIR" "Environment=SERVICE_NAME=$SERVICE_NAME" \
  "# 1.0.x-Units brechen nach 15 s ab; die Rücknahmen und das Leeren der Puffer dürfen im schlimmsten Fall länger dauern." \
  "TimeoutStopSec=45" \
  "# Port 502 für den Direktvermarkter und HTTP/HTTPS unter 1024 ohne root (wie node-runtime-provision.sh)." \
  "AmbientCapabilities=CAP_NET_BIND_SERVICE" > "$t" || { log "FEHLER: Drop-in nicht geschrieben (Zwischendatei)"; exit 1; }
# Bei jedem Start post-update.sh laufen lassen (Hilfsskripte, Fern-Support, unterbrochenes Update) wie die Node-Unit,
# wenn die Unit das nicht schon tut (1.0.x-Units haben es, frische 1.1-Units auch).
grep -qE '^ExecStartPre=.*post-update\.sh' "$UNIT_DIR/$SERVICE_NAME.service" 2>/dev/null || printf '%s\n' "ExecStartPre=-+/usr/bin/bash $INSTALL_DIR/current/post-update.sh" >> "$t" \
  || { log "FEHLER: Drop-in nicht geschrieben (Zwischendatei)"; exit 1; }
setze "$UNIT_DIR/$SERVICE_NAME.service.d/50-dvhub-start.conf" 644 "$t" || { log "FEHLER: Drop-in nicht geschrieben"; exit 1; }

# Rechenzeit bei Engpass (Volllast-Messung auf einem Gerät mit einem Kern): DVhub vor der Datenbank, sonst wartet die Regelung auf
# sie. Ohne Engpass wirkungslos. Nicht schärfer als 4:1: bei 20:1 kam die Datenbank während der Planrechnung (sie zählt zu DVhub)
# kaum noch dran, Verbindungen liefen in die Zeitgrenze. Nur wenn die Datenbank auf diesem Rechner als eigener Dienst läuft. Bei Debian liegen alle
# Cluster in system-postgresql.slice; das Gewicht muss an die Scheibe, am Dienst gälte es nur innerhalb von ihr. „10-“: jedes
# Drop-in des Betreibers (auch aus systemctl set-property) kommt danach und gewinnt.
PG_UNIT=${DVHUB_PG_UNIT:-/lib/systemd/system/postgresql@.service}
dbjson() { "$HERE/libexec/dvhub-json" "$CONFIG_PATH" "telemetry.$1" 2>/dev/null; }
if [ -f "$PG_UNIT" ] && [ "$(dbjson enabled)" = b:true ]; then
  case "$(dbjson database.host)" in ''|0:|s:|s:127.*|s:localhost|s:::1|s:/*)
    grep -q '^CPUWeight=' "$UNIT_DIR/$SERVICE_NAME.service" 2>/dev/null || {
      { printf '%s\n' "# DVhub 1.1 (post-update.sh): bei knapper Rechenzeit vor der Datenbank." "[Service]" "CPUWeight=200" > "$t" \
        && setze "$UNIT_DIR/$SERVICE_NAME.service.d/10-dvhub-cpu.conf" 644 "$t"; } || log "WARNUNG: CPUWeight für DVhub nicht gesetzt"; }
    { printf '%s\n' "# DVhub 1.1 (post-update.sh): bei knapper Rechenzeit nach DVhub." "[Slice]" "CPUWeight=50" > "$t" \
      && setze "$UNIT_DIR/system-postgresql.slice.d/10-dvhub-cpu.conf" 644 "$t"; } || log "WARNUNG: CPUWeight für die Datenbank nicht gesetzt" ;;
  esac
fi

# ── Box-Ausstattung wie der Node-Installer (P19-10): Hilfsskripte, dvhub-release, Vertrauensanker, sudoers, Fern-Support ──
# Nur, was fehlt oder von uns stammt; ein vorhandener Node-dvhub-release (1.0.x-Box) bleibt, solange Node da ist,
# damit der Rückweg ein reines Umschalten bleibt.
for h in dvhub-vpn dvhub-modbus-redirect dvhub-ipsec-link dvhub-apt dvhub-setcap; do
  helfer "$HERE/libexec/$h" "$LIBEXEC/$h" || log "WARNUNG: $h nicht installiert"
done
# IPsec-Verweise älterer Versionen durch geprüfte, root-eigene Kopien ersetzen (T14-2/SI-5). Ohne Verweise geschieht nichts.
if grep -q '^umstellen()' "$LIBEXEC/dvhub-ipsec-link" 2>/dev/null; then
  while IFS= read -r z; do log "$z"; done < <("$LIBEXEC/dvhub-ipsec-link" umstellen 2>&1)
fi
setze "$LIBEXEC/dvhub-json" 755 "$HERE/libexec/dvhub-json" || log "WARNUNG: dvhub-json nicht installiert"
if [ -f "$HERE/libexec/dvhub-release" ]; then
  if ! node_helfer_arbeitet; then helfer "$HERE/libexec/dvhub-release" "$LIBEXEC/dvhub-release" || log "WARNUNG: dvhub-release nicht installiert"
  # Ein Übergabe-Dienst je Paket (Ordnername); ein älterer für ein anderes Paket endet von selbst, sobald current
  # nicht mehr auf seines zeigt (Prüfung in der Schleife). Kein eingebettetes Skript: systemd-run schreibt den Befehl in
  # die Unit-Datei, systemd ersetzt dort $-Ausdrücke und Zeilenumbrüche zerlegen sie (Testbox 18.12.).
  elif uebergabe_unit=dvhub-release-uebergabe-$(printf '%s' "$(basename "$HERE")" | tr -c 'A-Za-z0-9_.-' '_'); \
      systemctl is-active --quiet "$uebergabe_unit.service" 2>/dev/null; then log "dvhub-release: Node-Helfer arbeitet noch — Wechsel ist schon geplant"
  elif command -v systemd-run >/dev/null 2>&1 && systemd-run --collect --quiet --unit="$uebergabe_unit" \
      --setenv=INSTALL_DIR="$INSTALL_DIR" --setenv=SERVICE_NAME="$SERVICE_NAME" --setenv=SERVICE_USER="$SERVICE_USER" \
      --setenv=CONFIG_DIR="$CONFIG_DIR" --setenv=CONFIG_PATH="$CONFIG_PATH" --setenv=DATA_DIR="$DATA_DIR" \
      --setenv=DVHUB_LIBEXEC="$LIBEXEC" /usr/bin/bash "$HERE/post-update.sh" --uebergabe >/dev/null 2>&1; then
    log "dvhub-release: Node-Helfer arbeitet noch — Wechsel auf den bash-Helfer alle 90 s erneut versucht (höchstens 1 h)"
  else log "dvhub-release: Node-Helfer arbeitet noch — Wechsel beim nächsten Start"; fi
fi
TRUST=${DVHUB_RELEASE_TRUST:-/etc/dvhub-release/allowed_signers}
if [ -f "$HERE/release-keys/allowed_signers" ] && ! grep -qE '^[^#]*(ssh-ed25519|ssh-rsa|ecdsa-sha2-)' "$TRUST" 2>/dev/null; then
  { install -d -o root -g root -m 0755 "$(dirname "$TRUST")" && setze "$TRUST" 644 "$HERE/release-keys/allowed_signers"; } \
    || log "WARNUNG: Vertrauensanker $TRUST nicht angelegt"
fi
# sudoers: gleiche Regeln wie der Node-Installer für die vorhandenen Hilfsskripte; nur anlegen, wenn die Datei fehlt
# (eine 1.0.x-Box behält ihre), erst in eine Nebendatei und mit visudo -c prüfen.
SUDOERS_FILE=${DVHUB_SUDOERS_FILE:-/etc/sudoers.d/${SERVICE_NAME}-service-actions}
if [ ! -e "$SUDOERS_FILE" ] && [ -d "$(dirname "$SUDOERS_FILE")" ]; then
  SC=$(command -v systemctl || echo /usr/bin/systemctl); IPSEC=$(command -v ipsec || echo /usr/sbin/ipsec)
  IPB=$(command -v ip || echo /usr/sbin/ip); PK=$(command -v pkill || echo /usr/bin/pkill); U=$SERVICE_USER
  t=$(mktemp "$(dirname "$SUDOERS_FILE")/.dvhub-sudoers.XXXXXX") && {
    r() { printf '%s ALL=(root) NOPASSWD: %s\n' "$U" "$*"; }
    { echo "# BEGIN DVHUB SUDOERS (1.1, post-update.sh) — gleiche Regeln wie der Node-Installer für die vorhandenen Hilfsskripte"
      r "$SC restart $SERVICE_NAME.service"; r "$SC is-active $SERVICE_NAME.service"; r "$SC show $SERVICE_NAME.service *"
      r "$SC start dvhub-support-tunnel.service"; r "$SC stop dvhub-support-tunnel.service"; r "$SC restart eos.service"
      for a in "openvpn up *" "openvpn down" "openvpn status" "wireguard up *" "wireguard down *" "wireguard status"; do r "$LIBEXEC/dvhub-vpn $a"; done
      for a in "up *" "down *" "status *" reload; do r "$IPSEC $a"; done
      r "$LIBEXEC/dvhub-ipsec-link link *"; r "$LIBEXEC/dvhub-ipsec-link unlink *"
      r "$LIBEXEC/dvhub-modbus-redirect add *"; r "$LIBEXEC/dvhub-modbus-redirect del"
      r "$IPB link show *"; r "$IPB addr show *"
      for a in "-15 -x charon" "-15 -x starter" "-9 -x charon" "-9 -x starter"; do r "$PK $a"; done
      r "$LIBEXEC/dvhub-release check *"; r "$LIBEXEC/dvhub-release install *"; r "$LIBEXEC/dvhub-release rollback"; r "$LIBEXEC/dvhub-release status"
      for a in refresh list-upgradable upgrade-all upgrade-security lock-held; do r "$LIBEXEC/dvhub-apt $a"; done
      r "$LIBEXEC/dvhub-setcap node"; r /usr/sbin/reboot; r "$SC restart postgresql.service"
      for a in pg_dump pg_restore psql; do printf '%s ALL=(postgres) NOPASSWD: /usr/bin/%s\n' "$U" "$a"; done
      echo "# END DVHUB SUDOERS"; } > "$t"
    chmod 440 "$t"
    # Unvollständig (voller Datenträger) wäre auch eine an der Zeilengrenze abgeschnittene Datei für visudo gültig.
    if [ "$(tail -n 1 "$t")" != "# END DVHUB SUDOERS" ]; then log "WARNUNG: sudoers nicht vollständig geschrieben — nichts angelegt"; rm -f "$t"
    elif command -v visudo >/dev/null 2>&1 && ! visudo -cf "$t" >/dev/null 2>&1; then log "sudoers: Prüfung fehlgeschlagen — nichts geschrieben"; rm -f "$t"
    else mv -f "$t" "$SUDOERS_FILE" && log "sudoers $SUDOERS_FILE angelegt"; fi
  }
fi
# Config und ihre Sicherungen nur für den Dienstbenutzer (Node dvhub_cfg_secure_file): die Gruppe dvhub, also der
# Support-Login, läse sonst Zugangsschlüssel und Passwörter. chown -h und chmod als Dienstbenutzer folgen keinem Verweis
# in fremde Dateien; nur bei Abweichung.
als_dienst() { runuser -u "$SERVICE_USER" -- "$@"; }
if id "$SERVICE_USER" >/dev/null 2>&1 && [ -d "$CONFIG_DIR" ]; then
  cfgs=(-maxdepth 1 -type f \( -name "${CONFIG_PATH##*/}*" -o -name 'config*.json*' \))   # Sicherungen: config.backup-…, ….broken-…, ….tmp
  find "$CONFIG_DIR/" "${cfgs[@]}" ! -user "$SERVICE_USER" -exec chown -h "$SERVICE_USER:$SERVICE_USER" {} +
  als_dienst find "$CONFIG_DIR/" "${cfgs[@]}" ! -perm 600 -exec chmod 600 {} + || log "WARNUNG: Rechte der Config nicht gesetzt"
  [ ! -L "$CONFIG_PATH" ] || log "HINWEIS: $CONFIG_PATH ist ein Verweis — Rechte nicht gesetzt"
fi
# Herstellerprofile abgleichen wie reconcile-vendor-profiles.mjs (und im Container): fehlt → anlegen; unveränderte alte
# Fassung (Hash im Manifest) → neue; vom Betreiber geändert → bleibt, die neue liegt als <name>.dist daneben. Ohne Profil
# neben der Config steuert DVhub nicht. Läuft als Dienstbenutzer.
profile_abgleichen() {
  local src=$HERE/dvhub/hersteller dst=$CONFIG_DIR/hersteller
  [ -d "$src" ] && [ -d "$CONFIG_DIR" ] && id "$SERVICE_USER" >/dev/null 2>&1 || return 0
  [ ! -L "$dst" ] || { als_dienst rm -f "$dst"; log "$dst war ein Verweis — durch einen eigenen Ordner ersetzt"; }
  [ ! -d "$dst" ] || [ "$(stat -c %U "$dst")" = "$SERVICE_USER" ] || chown -h "$SERVICE_USER:$SERVICE_USER" "$dst"
  # shellcheck disable=SC2016
  als_dienst bash -c '
    umask 022; src=$1; rc=0; mkdir -p "$2" && cd "$2" || exit 1
    for p in "$src"/*.json; do
      f=${p##*/}; neu=$(sha256sum "$p" | cut -d" " -f1) && [ -n "$neu" ] || { rc=1; continue; }; akt=""
      [ -f "$f" ] && [ ! -L "$f" ] && akt=$(sha256sum "$f" | cut -d" " -f1)
      [ "$akt" != "$neu" ] || continue
      ziel=$f; was="Herstellerprofil aktualisiert: $f"
      if [ -z "$akt" ]; then was="Herstellerprofil angelegt: $f"
      elif ! awk -v f="\"$f\":" -v h="\"$akt\"" "index(\$0, f) { a = 1; next } a && /]/ { exit } a && index(\$0, h) { t = 1; exit } END { exit !t }" "$src/.shipped-hashes.json" 2>/dev/null; then
        ziel=$f.dist; was="WARNUNG: $f lokal geändert — neue Fassung liegt als $f.dist bereit"
        [ -f "$ziel" ] && [ ! -L "$ziel" ] && cmp -s "$p" "$ziel" && continue
      fi
      t=$(mktemp ".$f.XXXXXX") && cat "$p" > "$t" && chmod 644 "$t" && mv -fT "$t" "$ziel" && echo "$was" || { rm -f "$t"; echo "$f: nicht geschrieben"; rc=1; }
    done; exit $rc' _ "$src" "$dst" 2>&1 | while IFS= read -r l; do log "$l"; done
  [ "${PIPESTATUS[0]}" = 0 ] || log "WARNUNG: Herstellerprofil-Abgleich unvollständig"
}
profile_abgleichen
# Fern-Support (T-0113, Node support-provision.sh): Schlüssel, Relay-Daten, Tunnel-Dienst, Login-Benutzer. Die Dateien in
# support/ legt dvhub support-prep an (als Dienstbenutzer, ohne Netz); der Login bleibt zu, bis der Kunde einen Tunnel öffnet.
if [ -x "$INSTALL_DIR/current/bin/dvhub" ] && id "$SERVICE_USER" >/dev/null 2>&1; then
  install -d -o "$SERVICE_USER" -g "$SERVICE_USER" -m 0750 "$DATA_DIR" 2>/dev/null || true
  runuser -u "$SERVICE_USER" -- env HOME=/nonexistent DV_DATA_DIR="$DATA_DIR" "$INSTALL_DIR/current/bin/dvhub" support-prep >/dev/null 2>&1 || log "WARNUNG: support-prep fehlgeschlagen"
  if [ -f "$HERE/dvhub-support-tunnel.sh" ] && [ -d "$UNIT_DIR" ]; then
    SUP_DIR=$DATA_DIR/support; RUN_SUP=/run/dvhub-support
    t=$(mktemp); if cat > "$t" <<UNIT
# Angelegt von post-update.sh (1.1, wie support-provision.sh) — Änderungen werden beim nächsten Start überschrieben.
[Unit]
Description=DVhub Fern-Support-Tunnel (zeitbegrenzt, vom Kunden bzw. Portal geöffnet)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$SERVICE_USER
Group=$SERVICE_USER
Environment=DV_DATA_DIR=$DATA_DIR
ExecStart=/usr/bin/bash $INSTALL_DIR/current/dvhub-support-tunnel.sh --service
Restart=no
RuntimeMaxSec=14460
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=$SUP_DIR -$RUN_SUP
UNIT
    then setze "$UNIT_DIR/dvhub-support-tunnel.service" 644 "$t"; else log "WARNUNG: dvhub-support-tunnel.service nicht geschrieben"; fi; rm -f "$t"
    if [ -d /etc/tmpfiles.d ]; then
      t=$(mktemp); { printf 'd %s 0700 %s %s -\n' "$RUN_SUP" "$SERVICE_USER" "$SERVICE_USER" > "$t" && setze /etc/tmpfiles.d/dvhub-support.conf 644 "$t"; } \
        || log "WARNUNG: tmpfiles-Eintrag für den Fern-Support nicht geschrieben"; rm -f "$t"
    fi
    if [ -d /run ] && { [ ! -L "$RUN_SUP" ] || rm -f -- "$RUN_SUP"; }; then
      mkdir -p -m 0700 "$RUN_SUP" && chown -h "$SERVICE_USER:$SERVICE_USER" "$RUN_SUP" && chmod 0700 "$RUN_SUP" || true
    fi
  fi
  # Login-Benutzer dvhub-support (Gruppe dvhub, kein sudo): an, solange die Config ihn nicht ausdrücklich abschaltet;
  # ist die Config da, aber unlesbar oder kaputt, bleibt alles, wie es ist (wie support-provision.sh, M31a).
  SUPPORT_PUBKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAsaBYifIY6dFAGzDtF28qVa75IHaMRzEx5buoGDhWBN dvhub-support"
  want=keep
  if [ ! -e "$CONFIG_PATH" ] && [ ! -L "$CONFIG_PATH" ]; then want=1
  elif f=$("$HERE/libexec/dvhub-json" "$CONFIG_PATH" support.localUser.enabled 2>/dev/null); then
    [ "$f" = b:false ] && want=0 || want=1
  else log "WARNUNG: Config nicht lesbar — Support-Login bleibt, wie er ist"; fi
  case "$want" in
    1) id dvhub-support >/dev/null 2>&1 || useradd --create-home --shell /bin/bash --gid "$SERVICE_USER" dvhub-support
       H=$(getent passwd dvhub-support | cut -d: -f6)
       # Das Benutzerverzeichnis gehört dem Support-Login: alles darin als er selbst; Verweise werden ersetzt, nie verfolgt.
       [ -d "$H/.ssh" ] && [ ! -L "$H/.ssh" ] && [ "$(stat -c %U "$H/.ssh")" = root ] && chown -h "dvhub-support:$SERVICE_USER" "$H/.ssh"
       # shellcheck disable=SC2016
       runuser -u dvhub-support -- bash -c '
         umask 077; cd "$1" || exit 1; [ ! -L .ssh ] || rm -f .ssh; mkdir -p .ssh && cd -P .ssh && chmod 700 . || exit 1
         if [ -f authorized_keys ] && [ ! -L authorized_keys ] && [ -O authorized_keys ] && grep -qF "$2" authorized_keys; then chmod 600 authorized_keys; exit; fi
         t=$(mktemp .ak.XXXXXX) && printf "%s\n" "$2" > "$t" && mv -fT "$t" authorized_keys || { rm -f "$t"; exit 1; }' _ "$H" "$SUPPORT_PUBKEY" \
         || log "WARNUNG: Support-Schlüssel nicht hinterlegt" ;;
    0) id dvhub-support >/dev/null 2>&1 && { userdel -r dvhub-support 2>/dev/null || userdel dvhub-support 2>/dev/null || true; } ;;
  esac
fi
if [ "$neu" = 1 ] && command -v systemctl >/dev/null && [ -d /run/systemd/system ]; then systemctl daemon-reload && log "systemd neu geladen"; fi
# Unterbrochenes Update (Stromausfall/Neustart nach dem Umschalten): dvhub-release plant die Auflösung (Gesundheitsprüfung,
# bestätigen oder zurück), nur wenn kein Auftrag läuft; blockiert den Start nicht (wie Node, post-update.sh boot-hook).
if [ -x "$LIBEXEC/dvhub-release" ] && command -v systemctl >/dev/null && [ -d /run/systemd/system ]; then
  timeout -k 3 30 "$LIBEXEC/dvhub-release" boot-hook || log "WARNUNG: dvhub-release boot-hook fehlgeschlagen (nicht fatal)"
fi
exit 0
