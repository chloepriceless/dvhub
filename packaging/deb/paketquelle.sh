#!/usr/bin/env bash
# paketquelle.sh — signierte apt-Quelle aus fertigen .deb-Dateien, getrennt nach Kanal. Nur lokal; veröffentlicht nichts.
#   packaging/deb/paketquelle.sh --repo DIR --channel dev|stable --gnupg DIR [--keep N] PAKET.deb …
# Aufbau: pool/<kanal>/*.deb, dists/<kanal>/{Release,InRelease,main/binary-<arch>/Packages[.gz]}, dvhub-archive-keyring.gpg.
# Ältere Versionen bleiben liegen (Vorgabe die letzten 5 je Architektur), damit `apt install dvhub=<version>` zurück kann.
# Auf dem Gerät (/etc/apt/sources.list.d/dvhub.list):
#   deb [signed-by=/usr/share/keyrings/dvhub-archive-keyring.gpg] https://apt.dvhub.de stable main
set -euo pipefail
HIER=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO="" CHANNEL="" GNUPG="" KEEP=5
while [ $# -gt 0 ]; do case "$1" in
  --repo) REPO=$2; shift 2;; --channel) CHANNEL=$2; shift 2;; --gnupg) GNUPG=$2; shift 2;; --keep) KEEP=$2; shift 2;;
  -*) sed -n 2,4p "$0" >&2; exit 2;; *) break;; esac; done
case "$CHANNEL" in dev|stable) ;; *) echo "paketquelle: --channel dev|stable" >&2; exit 2;; esac
[ -n "$REPO" ] && [ -d "$GNUPG" ] || { echo "paketquelle: --repo und --gnupg (Schlüsselordner) nötig" >&2; exit 2; }
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-build/docker.sock"
P=$REPO/pool/$CHANNEL; mkdir -p "$P" "$REPO/dists"
C=$(docker create -e CHANNEL="$CHANNEL" -e KEEP="$KEEP" "${BUILDER:-dvhub-rs-builder:m1}" bash /in/verzeichnis.sh)
trap 'docker rm -f "$C" >/dev/null 2>&1 || true' EXIT
docker cp "$HIER/." "$C:/in" >/dev/null; docker cp "$P/." "$C:/pool" >/dev/null
for d in "$@"; do docker cp "$d" "$C:/pool/" >/dev/null; done
docker start -a "$C"   # bricht ab, wenn ein dev-Stand in stable liegt; erst danach kommen die Pakete in den Pool
[ $# -eq 0 ] || cp "$@" "$P/"
T=$(mktemp -d); docker cp "$C:/dist" "$T/" >/dev/null
export GNUPGHOME=$GNUPG
gpg --batch --yes --clearsign -o "$T/dist/InRelease" "$T/dist/Release"
gpg --batch --yes --export > "$REPO/dvhub-archive-keyring.gpg"; gpgconf --kill gpg-agent || true
# Was das Verzeichnis nicht mehr nennt, ist über --keep hinaus: nur melden, nicht löschen.
[ ! -s "$T/dist/zu-alt" ] || { echo "paketquelle: nicht mehr im Verzeichnis (kann weg):"; cat "$T/dist/zu-alt"; }
rm -f "$T/dist/zu-alt"
mkdir -p "$REPO/dists/$CHANNEL"; cp -R "$T/dist/." "$REPO/dists/$CHANNEL/"; rm -rf "$T"
echo "paketquelle: $CHANNEL in $REPO aktualisiert"
