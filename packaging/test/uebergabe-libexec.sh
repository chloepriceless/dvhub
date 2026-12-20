#!/bin/bash
# uebergabe-libexec.sh [post-update.sh] — Codex Sammel 20.12.2026, P3: Der Übergabe-Dienst (systemd-run, solange der
# Node-Helfer arbeitet) muss DVHUB_LIBEXEC mitbekommen, sonst prüft und schreibt er /usr/local/libexec statt des
# gewählten Ordners. Läuft als root in einem Linux-Container (z. B. scripts/in-builder.sh), mit einem falschen systemd-run,
# das seine Argumente aufschreibt. Ohne Argument gilt ../post-update.sh; mit einem alten Stand zeigt es ROT.
set -u
P=$(cd "$(dirname "$0")/.." && pwd -P); SRC=${1:-$P/post-update.sh}
# Als root: ohne gültigen Wegwerf-Ordner nichts anlegen (ein leeres $W ließe die Dateien unter /bin landen).
W=$(mktemp -d) || { echo "FEHLER: mktemp -d fehlgeschlagen"; exit 1; }
case $W in /?*) [ -d "$W" ] || { echo "FEHLER: $W fehlt"; exit 1; } ;; *) echo "FEHLER: kein gültiger Wegwerf-Ordner"; exit 1 ;; esac
trap 'rm -rf "$W"' EXIT
HERE=$W/paket; LIB=$W/eigenes-libexec; mkdir -p "$HERE/libexec" "$LIB" "$W/bin" "$W/units" || exit 1
cp "$SRC" "$HERE/post-update.sh"
cp "$P/dvhub-start" "$HERE/libexec/dvhub-start"; cp "$P/dvhub-release" "$HERE/libexec/dvhub-release"
# Ein Node-Helfer mit laufender Umstellung im gewählten Ordner.
printf '#!/usr/bin/env node\n' > "$LIB/dvhub-release"; chmod 755 "$LIB/dvhub-release"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" > "%s/systemd-run.args"\n' "$W" > "$W/bin/systemd-run"; chmod 755 "$W/bin/systemd-run"
# Falsches systemctl: Die Umstellung des Node-Helfers (dvhub-release-migrate) läuft, der Übergabe-Dienst noch nicht. Der
# echte Zustand der Maschine (/var/lib/dvhub-release) bleibt unberührt.
printf '#!/bin/sh\ncase "$*" in *dvhub-release-migrate.service*) exit 0 ;; *) exit 3 ;; esac\n' > "$W/bin/systemctl"; chmod 755 "$W/bin/systemctl"
PATH="$W/bin:$PATH" DVHUB_LIBEXEC="$LIB" DVHUB_UNIT_DIR="$W/units" INSTALL_DIR="$W/opt" CONFIG_DIR="$W/etc" DATA_DIR="$W/var" \
  SERVICE_USER=root SERVICE_NAME=dvhub DVHUB_SUDOERS_FILE="$W/sudoers" DVHUB_RELEASE_TRUST="$W/trust" \
  bash "$HERE/post-update.sh" >"$W/out" 2>&1
if [ ! -f "$W/systemd-run.args" ]; then echo "ROT: systemd-run wurde nicht aufgerufen"; cat "$W/out"; exit 2; fi
if grep -qx -- "--setenv=DVHUB_LIBEXEC=$LIB" "$W/systemd-run.args"; then echo "GRUEN: Übergabe-Dienst bekommt DVHUB_LIBEXEC=$LIB"; exit 0; fi
echo "ROT: Übergabe-Dienst ohne DVHUB_LIBEXEC; Argumente:"; cat "$W/systemd-run.args"; exit 1
