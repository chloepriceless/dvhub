#!/usr/bin/env bash
# image-bau-unversioniert.sh — docker/energylink/build.sh baut nicht aus einem Arbeitsordner mit nicht eingecheckten
# Dateien in packaging/ oder ui-1.1/. Der Image-Bau nimmt die Profile (packaging/hersteller/*.json) und die
# Ergänzungen der Oberfläche (ui-1.1/) direkt aus dem Arbeitsordner; „git diff“ sieht neue Dateien nicht, ein
# liegengebliebenes Profil käme sonst ohne „-dirty“ ins Image (Befund G-6 vom 23.12.2026, Hälfte Image-Bau).
# Echtes build.sh in einer Kopie des Repos (Stand HEAD, dazu das Skript aus dem Arbeitsbaum). Es läuft nur bis zur
# Prüfung: NODE_REF zeigt ins Leere, dort endet der saubere Fall. Kein Docker, kein Netz.
#   bash packaging/test/image-bau-unversioniert.sh
set -uo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/image-bau.XXXXXX") && [ -d "$T" ] || exit 1
trap 'rm -rf "$T"' EXIT
F=0; ok() { echo "ok $1"; }; rot() { echo "ROT: $1"; F=1; }
g() { git -C "$T/repo" -c user.name=t -c user.email=t@t -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"; }
git clone -q --shared --no-checkout "$ROOT" "$T/repo" && g sparse-checkout set packaging scripts docker ui-1.1 && g checkout -q --detach "$(git -C "$ROOT" rev-parse HEAD)" || exit 1
cp "$ROOT/docker/energylink/build.sh" "$T/repo/docker/energylink/"
g commit -qam test >/dev/null 2>&1 || true   # nur wenn das Skript im Arbeitsbaum vom Stand HEAD abweicht
mkdir -p "$T/go/pkg/mod"
bau() { (cd "$T/repo" && env -u P19_DIRTY GOMODCACHE_HOST="$T/go" NODE_REF=gibt-es-nicht DOCKER_HOST=unix:///dev/null bash docker/energylink/build.sh) > "$T/bau.txt" 2>&1; }
MELDUNG="ungesicherte Änderungen"

bau; rc=$?
[ $rc != 0 ] && ! grep -q "$MELDUNG" "$T/bau.txt" && ok "sauberer Ordner: Prüfung lässt durch" || rot "sauberer Ordner abgelehnt oder Bau lief weiter (rc=$rc): $(tail -n 1 "$T/bau.txt")"
echo '{}' > "$T/repo/packaging/hersteller/xyz-halbfertig.json"
bau; rc=$?
[ $rc != 0 ] && grep -q "$MELDUNG" "$T/bau.txt" && ok "nicht eingechecktes Profil: Bau bricht ab" || rot "nicht eingechecktes Profil nicht bemerkt (rc=$rc): $(tail -n 1 "$T/bau.txt")"
rm "$T/repo/packaging/hersteller/xyz-halbfertig.json"
echo '// halbfertig' > "$T/repo/ui-1.1/xyz-halbfertig.js"
bau; rc=$?
[ $rc != 0 ] && grep -q "$MELDUNG" "$T/bau.txt" && ok "nicht eingecheckte Oberflächen-Datei: Bau bricht ab" || rot "nicht eingecheckte Oberflächen-Datei nicht bemerkt (rc=$rc): $(tail -n 1 "$T/bau.txt")"
rm "$T/repo/ui-1.1/xyz-halbfertig.js"
bau; rc=$?
[ $rc != 0 ] && ! grep -q "$MELDUNG" "$T/bau.txt" && ok "nach dem Wegräumen wieder sauber" || rot "nach dem Wegräumen weiter abgelehnt (rc=$rc): $(tail -n 1 "$T/bau.txt")"
[ $F = 0 ] && echo "ERGEBNIS image-bau-unversioniert.sh: OK" || { echo "ERGEBNIS image-bau-unversioniert.sh: ROT"; exit 1; }
