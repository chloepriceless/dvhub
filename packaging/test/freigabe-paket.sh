#!/usr/bin/env bash
# freigabe-paket.sh — Sperren für stable-Pakete, ohne echten Bau:
#   build-release.sh --channel stable: ein vorhandener Tag vX.Y.Z muss den gebauten Commit benennen; liegen im
#     Ausgabeordner schon Pakete/release.json der Version, bricht es ab (kein Mischen). Geprüft in einem Mini-Repo,
#     der Programmbau (docker/energylink/build.sh) ist eine Attrappe, die nur ihr Erreichen meldet.
#   install.sh: --kanal muss zum Kanal im Manifest passen, auch mit --unsigniert (Debian-Container, root).
#   bash packaging/test/freigabe-paket.sh
set -uo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/freigabe-paket.XXXXXX") || { echo "mktemp gescheitert" >&2; exit 1; }
[ -d "$T" ] || exit 1
trap 'rm -rf "$T"' EXIT
pass=0 fail=0
ok() { echo "OK   $*"; pass=$((pass + 1)); }
no() { echo "ROT  $*"; fail=$((fail + 1)); }
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
export GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=commit.gpgsign GIT_CONFIG_VALUE_0=false GIT_CONFIG_KEY_1=tag.gpgsign GIT_CONFIG_VALUE_1=false

# --- build-release.sh (stable) --------------------------------------------------------------------------------------
echo "== build-release.sh stable"
R=$T/repo; mkdir -p "$R/packaging" "$R/docker/energylink" "$R/testdata/vectors"
cp "$ROOT/packaging/build-release.sh" "$ROOT/packaging/version.sh" "$R/packaging/"
printf '[workspace.package]\nversion = "1.1.0"\n' > "$R/Cargo.toml"
echo "ref=0000000000000000000000000000000000000000" > "$R/testdata/vectors/PIN.txt"
printf '#!/bin/sh\necho PROGRAMMBAU-ERREICHT\nexit 1\n' > "$R/docker/energylink/build.sh"; chmod +x "$R/docker/energylink/build.sh"
git -C "$R" init -q && git -C "$R" add -A && git -C "$R" commit -q -m eins
ALT=$(git -C "$R" rev-parse HEAD)
git -C "$R" commit -q --allow-empty -m zwei
bau() { (cd "$R" && bash packaging/build-release.sh --channel stable --no-sign --out "$1") > "$T/bau.txt" 2>&1; }
erreicht() { grep -q PROGRAMMBAU-ERREICHT "$T/bau.txt"; }

git -C "$R" tag -a v1.1.0 -m x "$ALT"
bau "$T/o1"; erreicht && no "Tag v1.1.0 auf älterem Commit: trotzdem gebaut" \
  || { grep -q 'v1.1.0 zeigt auf' "$T/bau.txt" && ok "Tag v1.1.0 auf älterem Commit → Abbruch vor dem Bau" || no "Tag anderswo: $(cat "$T/bau.txt")"; }
git -C "$R" tag -d v1.1.0 >/dev/null; git -C "$R" tag -a v1.1.0 -m x HEAD
bau "$T/o2"; erreicht && ok "Tag v1.1.0 auf diesem Commit → baut" || no "Tag hier: $(cat "$T/bau.txt")"
git -C "$R" tag -d v1.1.0 >/dev/null
bau "$T/o3"; erreicht && ok "ohne Tag → baut" || no "ohne Tag: $(cat "$T/bau.txt")"

mkdir -p "$T/o4"; : > "$T/o4/dvhub-1.1.0-arm64.tar.gz"
bau "$T/o4"; erreicht && no "Ordner mit arm64-Paket: trotzdem gebaut (release.json mischt)" \
  || { grep -q 'schon Pakete' "$T/bau.txt" && ok "Ordner mit Paket der Version → Abbruch vor dem Bau" || no "Ordner belegt: $(cat "$T/bau.txt")"; }
mkdir -p "$T/o5"; echo '{}' > "$T/o5/release.json"
bau "$T/o5"; erreicht && no "Ordner mit release.json: trotzdem gebaut" || ok "Ordner mit release.json → Abbruch vor dem Bau"
mkdir -p "$T/o6"; : > "$T/o6/dvhub-1.0.12-arm64.tar.gz"
bau "$T/o6"; erreicht && no "Ordner mit Paket einer anderen Version: trotzdem gebaut" || ok "Paket einer anderen Version im Ordner → Abbruch vor dem Bau"
git -C "$R" tag v1.1.0 "$(git -C "$R" rev-parse HEAD^{tree})"
bau "$T/o7"; erreicht && no "Tag auf einen Baum: trotzdem gebaut" || { grep -q 'keinen Commit' "$T/bau.txt" && ok "Tag ohne Commit → Abbruch" || no "Tag ohne Commit: $(cat "$T/bau.txt")"; }
git -C "$R" tag -d v1.1.0 >/dev/null

# --- install.sh: Kanal gegen das Manifest ---------------------------------------------------------------------------
echo "== install.sh --kanal"
P=$T/paket; mkdir -p "$P/inhalt"
paket() { # <datei> <kanal> — Manifest mit Architektur „keine“: die Prüfung endet danach spätestens an der Architektur
  printf '{\n  "format": 1,\n  "name": "dvhub",\n  "version": "1.1.0",\n  "channel": "%s",\n  "arch": "keine",\n  "runtime": "rust",\n  "files": []\n}\n' "$2" > "$P/inhalt/.dvhub-release.json"
  tar -czf "$P/$1" -C "$P/inhalt" ./.dvhub-release.json
}
paket dev.tar.gz dev; paket stable.tar.gz stable
cp "$ROOT/packaging/install.sh" "$P/install.sh"
box() { # <paket> <argumente…> — als root in Debian mit systemd-Attrappe (Dateien per tar, ohne Mount); Ausgabe nach $T/box.txt
  local p=$1; shift
  tar -C "$P" -cf - install.sh dev.tar.gz stable.tar.gz | docker run --rm -i debian:bookworm sh -c \
    'mkdir -p /p /run/systemd/system && tar -xf - -C /p && printf "#!/bin/sh\nexit 0\n" > /usr/local/bin/systemctl && chmod +x /usr/local/bin/systemctl && exec bash /p/install.sh "$@"' \
    sh "/p/$p" "$@" > "$T/box.txt" 2>&1
}
docker image inspect debian:bookworm >/dev/null 2>&1 || { echo "debian:bookworm fehlt (docker pull debian:bookworm)"; exit 1; }
box dev.tar.gz --unsigniert --kanal stable
grep -q "Paket ist Kanal 'dev', verlangt --kanal stable" "$T/box.txt" && ok "dev-Paket, --unsigniert --kanal stable → abgelehnt" || no "dev als stable: $(tail -2 "$T/box.txt")"
box stable.tar.gz --unsigniert
grep -q "Paket ist Kanal 'stable', verlangt --kanal dev" "$T/box.txt" && ok "stable-Paket ohne --kanal (dev) → abgelehnt" || no "stable als dev: $(tail -2 "$T/box.txt")"
box stable.tar.gz --unsigniert --kanal stable
grep -q 'Paket für keine' "$T/box.txt" && ok "stable-Paket mit --kanal stable → Kanal passt (weiter bis zur Architektur)" || no "stable passend: $(tail -2 "$T/box.txt")"
box dev.tar.gz --unsigniert --kanal test
grep -q -- '--kanal dev|stable' "$T/box.txt" && ok "--kanal test → abgelehnt" || no "--kanal test: $(tail -2 "$T/box.txt")"

echo "== $pass OK, $fail ROT"
[ "$fail" = 0 ]
