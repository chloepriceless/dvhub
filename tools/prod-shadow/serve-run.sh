#!/bin/sh
# Läuft IM Dienst (Sandbox, von start-serve.sh per systemd-run gestartet): Arbeitsordner im tmpfs einrichten und
# `dvhub serve` starten. Schreiben darf der Dienst nur in /mnt (tmpfs, harte Größe) und in $D/out (begrenzte Ausgaben).
set -eu
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
W=/mnt/dvhub
# Zweite Absicherung zur Umgebung der Unit: ohne beide Schalter wird nicht gestartet.
[ "${DVHUB_READ_ONLY:-}" = 1 ] && [ "${DVHUB_SHADOW:-}" = 1 ] || { echo "DVHUB_READ_ONLY=1 und DVHUB_SHADOW=1 fehlen"; exit 1; }
# Erst losgehen, wenn start-serve.sh die nft-Regeln für diesen Dienst eingerichtet hat (Datei `go`, höchstens 60 s warten).
i=0; until [ -e "$D/go" ]; do i=$((i+1)); [ $i -gt 120 ] && { echo "keine Freigabe (go) – Abbruch"; exit 1; }; sleep 0.5; done
mkdir -p "$W/public"
cp -R "$D/stage/." "$W/"
export DV_DATA_DIR=$W DV_APP_CONFIG=$W/config.json DVHUB_PUBLIC_DIR=$W/public DVHUB_PROFILES_DIR=$W/hersteller
"$D/bin/dvhub" serve --listen "127.0.0.1:${SHADOW_HTTP_PORT:-18180}" 2>&1 | "$D/bin/rotlog.sh" "$D/out/rust.log"
