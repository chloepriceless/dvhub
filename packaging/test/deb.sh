#!/usr/bin/env bash
# Prüft die Paket-Skripte (packaging/deb/debian) und die Paketquelle in einem Wegwerf-Container mit echtem apt/dpkg und
# nachgestelltem systemctl/docker: Installieren, Update behält Daten und sichert sie, Rückweg, Entfernen, kein zweites DVhub.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd); cd "$ROOT"
[ -n "${DOCKER_HOST:-}" ] || export DOCKER_HOST="unix://$HOME/.colima/rs-build/docker.sock"
B=${BUILDER:-dvhub-rs-builder:m1}; T=$(mktemp -d); trap 'rm -rf "$T"; docker rm -f "${C:-x}" >/dev/null 2>&1 || true' EXIT
A=$(docker run --rm "$B" dpkg --print-architecture)
mkdir -p "$T/root/usr/bin" "$T/root/etc" "$T/gpg" "$T/tar"; echo baum > "$T/root/usr/bin/x"; chmod 700 "$T/gpg"
COPYFILE_DISABLE=1 tar -C "$T/root" -cf "$T/tar/root.tar" .
for v in "1.1.0~dev.20261201000000.aaaaaaaa" "1.1.0~dev.20261202000000.bbbbbbbb" "1.1.0"; do
  C=$(docker create -e V="$v" -e A="$A" -e CT=1765000000 -e REV=test -e APPV=1.1.0 "$B" bash /in/bauen.sh)
  docker cp packaging/deb/. "$C:/in" >/dev/null; docker cp "$T/tar/." "$C:/wurzel" >/dev/null; docker start -a "$C" >/dev/null
  docker cp "$C:/dvhub_${v}_$A.deb" "$T/" >/dev/null; docker rm "$C" >/dev/null
done
GNUPGHOME=$T/gpg gpg --batch --quiet --passphrase '' --quick-gen-key 'Test' ed25519 sign never 2>/dev/null
packaging/deb/paketquelle.sh --repo "$T/repo" --channel dev --gnupg "$T/gpg" "$T"/*dev*.deb >/dev/null
packaging/deb/paketquelle.sh --repo "$T/repo" --channel stable --gnupg "$T/gpg" "$T/dvhub_1.1.0_$A.deb" >/dev/null
if packaging/deb/paketquelle.sh --repo "$T/repo" --channel stable --gnupg "$T/gpg" "$T"/*dev*.deb 2>/dev/null; then echo "FEHLER: dev in stable angenommen"; exit 1; fi
mkdir "$T/um"; cp "$T/dvhub_1.1.0~dev.20261201000000.aaaaaaaa_$A.deb" "$T/um/dvhub_1.1.1_$A.deb"
if packaging/deb/paketquelle.sh --repo "$T/repo" --channel stable --gnupg "$T/gpg" "$T/um/dvhub_1.1.1_$A.deb" >/dev/null 2>&1; then echo "FEHLER: umbenannter dev-Stand in stable angenommen"; exit 1; fi
[ ! -e "$T/repo/pool/stable/dvhub_1.1.1_$A.deb" ] || { echo "FEHLER: abgelehntes Paket liegt im Pool"; exit 1; }
packaging/deb/paketquelle.sh --repo "$T/repo-leer" --channel stable --gnupg "$T/gpg" >/dev/null
C=$(docker create -e DVHUB_WAIT_TRIES=0 "$B" bash /pruefen.sh)
docker cp packaging/test/deb-pruefen.sh "$C:/pruefen.sh" >/dev/null; docker cp "$T/repo" "$C:/repo" >/dev/null; docker cp "$T/repo-leer" "$C:/repo-leer" >/dev/null
docker start -a "$C"
