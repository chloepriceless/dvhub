#!/bin/bash
# cpu-vorrang.sh — post-update.sh legt CPUWeight für DVhub und die lokale Datenbank an (nativ, getrennte Dienste): richtige
# Dateien, nur bei lokaler Datenbank, eigene Vorgaben des Betreibers bleiben, der zweite Lauf ändert nichts.
# Läuft als root in einem Linux-Container (scripts/in-builder.sh), ohne systemd, alles in einem Wegwerf-Ordner.
set -u
P=$(cd "$(dirname "$0")/.." && pwd -P)
W=$(mktemp -d) && [ -d "$W" ] || { echo "FEHLER: mktemp -d fehlgeschlagen"; exit 1; }
trap 'rm -rf "$W"' EXIT
rot=0; ok() { echo "OK   $*"; }; no() { echo "ROT  $*"; rot=1; }
mkdir -p "$W/paket/libexec" "$W/bin"; cp "$P/post-update.sh" "$W/paket/"; cp "$P/dvhub-start" "$P/dvhub-json" "$W/paket/libexec/"
printf '#!/bin/sh\nexit 3\n' > "$W/bin/systemctl"; chmod 755 "$W/bin/systemctl"
fall() { # <name> <config-json> [unit-zeile]: frische Box, einmal post-update.sh
  B=$W/$1; U=$B/units; mkdir -p "$U" "$B/etc" "$B/pg"; printf '%s\n' "$2" > "$B/etc/config.json"
  : > "$B/pg/postgresql@.service"; printf '[Service]\nUser=root\n%s\n' "${3:-}" > "$U/dvhub.service"; lauf
}
lauf() {
  PATH="$W/bin:$PATH" DVHUB_LIBEXEC="$B/libexec" DVHUB_UNIT_DIR="$U" DVHUB_PG_UNIT="$B/pg/postgresql@.service" INSTALL_DIR="$B/opt" \
    CONFIG_DIR="$B/etc" DATA_DIR="$B/var" SERVICE_USER=root SERVICE_NAME=dvhub DVHUB_SUDOERS_FILE="$B/sudoers" DVHUB_RELEASE_TRUST="$B/trust" \
    bash "$W/paket/post-update.sh" > "$B/out" 2>&1
}
hat() { grep -qx "$2" "$1" 2>/dev/null; }
APP=dvhub.service.d/10-dvhub-cpu.conf; DB=system-postgresql.slice.d/10-dvhub-cpu.conf
AN='{"telemetry":{"enabled":true,"database":{"host":"127.0.0.1"}}}'

fall lokal "$AN"
hat "$U/$APP" CPUWeight=400 && ok "DVhub 400" || { no "DVhub ohne CPUWeight"; tail -5 "$B/out"; }
# Alle PostgreSQL-Cluster liegen in system-postgresql.slice; am Dienst selbst gälte das Gewicht nur innerhalb dieser Scheibe.
hat "$U/$DB" CPUWeight=20 && hat "$U/$DB" '\[Slice\]' && ok "Datenbank 20 an der Scheibe" || no "Datenbank ohne CPUWeight"
a=$(find "$U" -type f -exec stat -c '%n %Y %i' {} + | sort); lauf
[ "$a" = "$(find "$U" -type f -exec stat -c '%n %Y %i' {} + | sort)" ] && ok "zweiter Lauf schreibt nichts" || no "zweiter Lauf schreibt"

fall fern '{"telemetry":{"enabled":true,"database":{"host":"192.0.2.10"}}}'
[ ! -e "$U/$DB" ] && [ ! -e "$U/$APP" ] && ok "Datenbank auf anderem Rechner: nichts" || no "Datenbank auf anderem Rechner"
fall ohne '{"telemetry":{"enabled":false}}'
[ ! -e "$U/$DB" ] && [ ! -e "$U/$APP" ] && ok "ohne Aufzeichnung: nichts" || no "ohne Aufzeichnung"
fall kaputt '{"telemetry":'
[ ! -e "$U/$DB" ] && [ ! -e "$U/$APP" ] && ok "Config nicht lesbar: nichts" || no "Config nicht lesbar"
fall eigen "$AN" CPUWeight=50
[ ! -e "$U/$APP" ] && hat "$U/$DB" CPUWeight=20 && ok "CPUWeight in der Unit des Betreibers gilt weiter" || no "eigene Vorgabe überschrieben"
exit $rot
