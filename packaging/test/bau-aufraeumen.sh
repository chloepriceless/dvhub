#!/usr/bin/env bash
# bau-aufraeumen.sh — packaging/build-release.sh --channel dev scheitert nicht, wenn nur das Löschen des Arbeitsordners
# hakt (macOS legt nebenher .DS_Store an: „Directory not empty“, 23.12.2026), und lässt nach einem Abbruch keinen
# Arbeitsordner liegen. Echter Paketbau in einer Kopie des Repos (Stand HEAD, dazu das Skript aus dem Arbeitsbaum);
# nur der Programmbau (docker/energylink/build.sh) ist eine Attrappe. Kein Docker, kein Netz, nichts signiert.
#   bash packaging/test/bau-aufraeumen.sh
set -uo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/bau-aufraeumen.XXXXXX") && [ -d "$T" ] || exit 1
trap 'rm -rf "$T"' EXIT
F=0; ok() { echo "ok $1"; }; rot() { echo "ROT: $1"; F=1; }
g() { git -C "$T/repo" -c user.name=t -c user.email=t@t -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"; }
git clone -q --shared --no-checkout "$ROOT" "$T/repo" && g sparse-checkout set packaging scripts docker ui-1.1 && g checkout -q --detach "$(git -C "$ROOT" rev-parse HEAD)" || exit 1
cp "$ROOT/packaging/build-release.sh" "$T/repo/packaging/"
cat > "$T/repo/docker/energylink/build.sh" <<'X'
#!/usr/bin/env bash
set -e
b=bench-out/p19/ctx-$(git rev-parse HEAD)/bins; /bin/rm -rf "$b"
for a in arm64 amd64 arm; do mkdir -p "$b/$a"; echo x > "$b/$a/dvhub"; [ "${OHNE_EEBUS:-}" ] || echo x > "$b/$a/dvhub-eebus"; done
X
g commit -qam test || exit 1
mkdir "$T/bin" "$T/tmp"
printf '#!/bin/sh\n/bin/rm "$@"\ncase "$*" in *dvhub-rel.*) echo "rm: Directory not empty" >&2; exit 1;; esac\n' > "$T/bin/rm"; chmod +x "$T/bin/rm"
bau() { (cd "$T/repo" && TMPDIR=$T/tmp bash packaging/build-release.sh --channel dev --arch arm64,amd64,armhf --no-sign --out "$1") > "$T/bau.txt" 2>&1; }

PATH=$T/bin:$PATH bau "$T/o1"; rc=$?
[ $rc = 0 ] && ok "Löschen des Arbeitsordners hakt: Bau trotzdem fertig" || rot "Bau endet mit $rc: $(tail -n 1 "$T/bau.txt")"
[ -f "$T/o1/release.json" ] && [ "$(ls "$T"/o1/*.tar.gz 2>/dev/null | wc -l | tr -d ' ')" = 3 ] && ok "drei Pakete und release.json" || rot "Pakete fehlen: $(ls "$T/o1")"
OHNE_EEBUS=1 bau "$T/o2"; rc=$?
[ $rc != 0 ] && ok "echter Fehler bleibt ein Fehler" || rot "fehlendes Programm nicht bemerkt"
[ -z "$(ls "$T/tmp")" ] && ok "nach dem Abbruch kein Arbeitsordner übrig" || rot "liegen geblieben: $(ls "$T/tmp")"
# Nicht eingecheckte Dateien sieht „git diff“ nicht: Ein liegengebliebenes Profil käme sonst signiert ins Paket.
echo '{}' > "$T/repo/packaging/hersteller/xyz-halbfertig.json"
bau "$T/o3"; rc=$?
[ $rc != 0 ] && grep -q "xyz-halbfertig" "$T/bau.txt" && ok "nicht eingechecktes Profil: Bau bricht ab und nennt es" || rot "nicht eingechecktes Profil gebaut (rc=$rc): $(tail -n 1 "$T/bau.txt")"
[ $F = 0 ] && echo "ERGEBNIS bau-aufraeumen.sh: OK" || { echo "ERGEBNIS bau-aufraeumen.sh: ROT"; exit 1; }
