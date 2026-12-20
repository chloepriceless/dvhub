#!/usr/bin/env bash
# freigabe-1.1.sh — gibt DVhub 1.1.x (Rust) auf allen Wegen frei, in fester Reihenfolge, mit Abbruch beim ersten Fehler.
#
#   scripts/release/freigabe-1.1.sh               Trockenlauf (Standard): prüft alles nur lesend, zeigt den Plan
#   scripts/release/freigabe-1.1.sh --los         Freigabe ausführen (danach erneut aufrufen setzt nach einem Abbruch fort)
#   Optionen: --version X.Y.Z (Vorgabe: Cargo-Version ohne -dev)  --pr N (48)  --out DIR  --repo DIR
#
# Aufrufen im Arbeitsordner, in dem der Zweig release/1.1 ausgecheckt ist (sauber, gleich origin/release/1.1).
# Schritte mit --los (jeder fertige Schritt steht in <out>/stand; ein erneuter Aufruf überspringt ihn):
#    1 pruefen     alles Nötige da (Schlüssel, Zugänge, Bau-VM, PR, nichts schon veröffentlicht)
#    2 version     Cargo.toml/Cargo.lock X.Y.Z-dev → X.Y.Z, CHANGELOG-Datum; Commit „release: DVhub X.Y.Z“ (lokal)
#    3 bauen       Release-Pakete arm64/amd64/armhf (stable, Release-Schlüssel über 1Password: eine Freigabe je Paket),
#                  EnergyLink-Images arm64/amd64 und daraus die .deb (stable); Signaturen und Manifeste geprüft
#    4 push        release/1.1 pushen, auf alle Prüfungen am PR warten (rust-ci)
#    5 merge       PR in main zusammenführen (Merge-Commit, nur genau dieser Commit)
#    6 tag         Tag vX.Y.Z auf den Release-Commit, pushen → startet .github/workflows/container.yml
#    7 pakete      GitHub-Release vX.Y.Z mit den Paketen, channels/index-stable.json (1Password: eine Freigabe)
#    8 apt         apt.dvhub.de Kanal stable (lokales Abbild, signieren, hochladen; vorher Kopie des Abbilds)
#    9 docker      auf den Container-Lauf warten (Docker Hub :X.Y.Z, :X.Y, :latest)
#   10 forgejo     main, Tag und release/1.1 nach Forgejo spiegeln
#   11 nachpruefen Index (Signatur, Pakete, Prüfsummen), apt (InRelease, Packages), Docker-Tags, Git-Stände
#
# Zurück (nur falls nötig, von Hand): apt — auf dem Server /root/dvhub-apt/www/aktuell auf den vorigen r-* setzen;
# Kanal-Index — publish-release.sh legt das alte Paar bei Fehlern selbst zurück, sonst alten index-stable.json(.sig)
# aus <out>/index-vorher hochladen; Docker — :latest per „docker buildx imagetools create -t …:latest …:1.0.12“.
# Nichts hiervon gibt Schlüssel aus; GitHub-Zugang aus dem git-Credential-Speicher (wie ghx).
# shellcheck disable=SC1111  # deutsche Anführungszeichen in Meldungen sind gewollt
set -euo pipefail
export LC_ALL=C

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO=$(git -C "$HERE/../.." rev-parse --show-toplevel)
GH_REPO=chloepriceless/dvhub
PR=48
BRANCH=release/1.1
VERSION=""
OUT=""
LOS=0
while [ $# -gt 0 ]; do case "$1" in
  --los) LOS=1; shift ;;
  --dry-run|--trocken) LOS=0; shift ;;
  --version) VERSION=$2; shift 2 ;;
  --pr) PR=$2; shift 2 ;;
  --out) OUT=$2; shift 2 ;;
  --repo) REPO=$(git -C "$2" rev-parse --show-toplevel); shift 2 ;;
  -h|--help) sed -n 2,26p "$0"; exit 0 ;;
  *) echo "freigabe: unbekannte Option $1 (--help)" >&2; exit 2 ;;
esac; done
cd "$REPO"

CARGO_NOW=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
VERSION=${VERSION:-${CARGO_NOW%-dev}}
[[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "freigabe: Version $VERSION ist kein X.Y.Z" >&2; exit 2; }
MINOR=${VERSION%.*}
TAG=v$VERSION
OUT=${OUT:-${DVHUB_FREIGABE_OUT:-$HOME/Projects/dvhub-release-out/freigabe-$VERSION}}
STAND=$OUT/stand

export DOCKER_HOST=${DVHUB_FREIGABE_DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}
NODE22=/opt/homebrew/opt/node@22/bin
OP_SOCK="$HOME/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"
RELKEY=$HOME/.config/dvhub-release/release_ed25519
APT_REPO=${DVHUB_APT_REPO:-$HOME/.local/share/dvhub-apt/repo}
APT_GNUPG=$HOME/.config/dvhub-release/apt-gnupg
APT_KEYRING=$HOME/.config/dvhub-release/dvhub-archive-keyring.gpg
APT_ZIEL=${DVHUB_APT_ZIEL:-root@167.235.147.246}
APT_URL=https://apt.dvhub.de
GH_DL=https://github.com/$GH_REPO/releases/download
HUB_REPO=bikinibottomcapital/dvhub
NODE_REF=$(sed -n 's/^ref=//p' testdata/vectors/PIN.txt)
BUILD_JOBS=${CARGO_BUILD_JOBS:-8}

say() { printf '\033[1;36m[freigabe]\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m[freigabe] ABBRUCH:\033[0m %s\n' "$*" >&2; exit 1; }
erledigt() { [ -f "$STAND" ] && grep -qx "$1" "$STAND"; }
fertig() { echo "$1" >> "$STAND"; say "Schritt $1 fertig"; }
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }

# GitHub-Zugang wie ghx (gh ist nicht eingeloggt); nie ausgeben.
GH_TOKEN=${GH_TOKEN:-$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p')}
export GH_TOKEN

# ---------------------------------------------------------------------------------------------------------------
# 1. Prüfen — nur lesend. Jede Prüfung: Text, dann Befehl. Im Trockenlauf werden alle gezeigt, mit --los bricht ein
# einziges Hindernis ab. Prüfungen für schon erledigte Schritte entfallen (Fortsetzen nach einem Abbruch).
# ---------------------------------------------------------------------------------------------------------------
HINDERNISSE=0
pruefe() { # <text> <befehl...>
  local text=$1; shift
  local aus
  if aus=$("$@" 2>&1); then printf '  ok     %s%s\n' "$text" "${aus:+ — $aus}"
  else printf '  FEHLT  %s%s\n' "$text" "${aus:+ — $(printf '%s' "$aus" | tail -n 3 | tr '\n' ' ')}"; HINDERNISSE=$((HINDERNISSE + 1)); fi
}
hinweis() { printf '  info   %s\n' "$*"; }

p_werkzeuge() {
  local f=""; for w in git gh docker gpg gpgv ssh-keygen ssh rsync python3 curl shasum jq; do command -v "$w" >/dev/null || f="$f $w"; done
  [ -x "$NODE22/node" ] || f="$f node@22"
  [ -z "$f" ] || { echo "fehlt:$f"; return 1; }
}
p_zweig() {
  local b; b=$(git rev-parse --abbrev-ref HEAD)
  [ "$b" = "$BRANCH" ] || { echo "ausgecheckt ist $b"; return 1; }
  git diff --quiet HEAD -- || { echo "ungesicherte Änderungen"; return 1; }
  git rev-parse --short HEAD
}
p_origin() {
  git fetch -q origin "$BRANCH" main 2>/dev/null || { echo "git fetch origin gescheitert"; return 1; }
  local o; o=$(git rev-parse "origin/$BRANCH")
  if erledigt version; then
    [ "$(git rev-parse HEAD)" = "$o" ] || [ "$(git rev-parse HEAD^)" = "$o" ] || { echo "HEAD passt weder zu origin/$BRANCH noch eins dahinter"; return 1; }
  else
    [ "$(git rev-parse HEAD)" = "$o" ] || { echo "HEAD $(git rev-parse --short HEAD) ≠ origin/$BRANCH $(git rev-parse --short "$o") — erst pushen bzw. ziehen"; return 1; }
  fi
  echo "origin/$BRANCH $(git rev-parse --short "$o")"
}
p_cargo() {
  if erledigt version; then [ "$CARGO_NOW" = "$VERSION" ] || { echo "Cargo $CARGO_NOW, erwartet $VERSION"; return 1; }
  else [ "$CARGO_NOW" = "$VERSION-dev" ] || { echo "Cargo $CARGO_NOW, erwartet $VERSION-dev"; return 1; }; fi
  local fremd; fremd=$(python3 -I - "$CARGO_NOW" <<'PY'
import re, sys
v = sys.argv[1]; name = None; out = []
for l in open("Cargo.lock", encoding="utf-8"):
    m = re.match(r'name = "(.*)"', l)
    if m: name = m.group(1)
    if l.strip() == f'version = "{v}"' and not (name or "").startswith("dvhub"): out.append(name)
print(" ".join(out))
PY
)
  [ -z "$fremd" ] || { echo "Cargo.lock: fremde Pakete mit $CARGO_NOW: $fremd"; return 1; }
  echo "$CARGO_NOW"
}
p_changelog() {
  local n; n=$(awk -v v="$VERSION" 'index($0, "## [" v "] - ") == 1 {f=1; next} /^## \[/ {if (f) exit} f' CHANGELOG.md | wc -c | tr -d ' ')
  grep -q "^## \[$VERSION\] - " CHANGELOG.md || { echo "kein Abschnitt ## [$VERSION]"; return 1; }
  [ "$n" -lt 120000 ] || { echo "Abschnitt $n Zeichen (GitHub-Release höchstens 125 000)"; return 1; }
  erledigt version || grep -q "^## \[$VERSION\] - UNVERÖFFENTLICHT$" CHANGELOG.md || { echo "Platzhalter „UNVERÖFFENTLICHT“ fehlt"; return 1; }
  echo "$n Zeichen"
}
p_workflows() {
  grep -q "tags: \['v\[0-9\]+" .github/workflows/container.yml || { echo "container.yml ohne Tag-Auslöser"; return 1; }
  grep -q 'Cargo.toml' .github/workflows/container.yml || { echo "container.yml prüft nicht die Cargo-Version"; return 1; }
  grep -q '^  workflow_call:' .github/workflows/rust-ci.yml || { echo "rust-ci.yml ohne workflow_call"; return 1; }
}
p_github() {
  [ -n "$GH_TOKEN" ] || { echo "kein Token im git-Credential-Speicher"; return 1; }
  local pr; pr=$(gh api "repos/$GH_REPO/pulls/$PR" --jq '[.state, .merged, .base.ref, .head.ref, (.mergeable_state // "")] | @tsv') || { echo "PR #$PR nicht lesbar"; return 1; }
  local st mg base head ms; IFS=$'\t' read -r st mg base head ms <<<"$pr"
  if erledigt merge; then [ "$mg" = true ] || { echo "PR #$PR nicht zusammengeführt"; return 1; }; echo "PR #$PR zusammengeführt"; return 0; fi
  [ "$st" = open ] && [ "$base" = main ] && [ "$head" = "$BRANCH" ] || { echo "PR #$PR: $st, $head → $base"; return 1; }
  [ "$ms" != dirty ] || { echo "PR #$PR hat Konflikte"; return 1; }
  [ "$(gh api "repos/$GH_REPO" --jq .allow_merge_commit)" = true ] || { echo "Merge-Commits im Repo nicht erlaubt"; return 1; }
  echo "PR #$PR offen ($head → $base, $ms)"
}
p_secret() {
  local s; s=$(gh api "repos/$GH_REPO/actions/secrets" --jq '.secrets[].name' 2>/dev/null) || { echo "Secret-Liste nicht lesbar (Rechte)"; return 1; }
  grep -qxE 'BIKINIBOTTOMCAPITAL|DOCKERHUB_TOKEN' <<<"$s" || { echo "Docker-Hub-Token fehlt als Secret"; return 1; }
  echo "Docker-Hub-Token als Secret hinterlegt"
}
p_tag() {
  if erledigt tag; then git ls-remote --exit-code --tags origin "refs/tags/$TAG" >/dev/null || { echo "$TAG fehlt auf origin"; return 1; }; echo "$TAG gepusht"; return 0; fi
  ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || { echo "$TAG gibt es lokal schon"; return 1; }
  ! git ls-remote --exit-code --tags origin "refs/tags/$TAG" >/dev/null || { echo "$TAG gibt es auf origin schon"; return 1; }
  echo "$TAG noch frei"
}
p_index() {
  local l; l=$(curl -fsSL -m 20 "$GH_DL/channels/index-stable.json" | jq -r .latest) || { echo "index-stable.json nicht lesbar"; return 1; }
  erledigt pakete || [ "$l" != "$VERSION" ] || { echo "index-stable.json nennt schon $VERSION"; return 1; }
  echo "index-stable.json latest = $l"
}
p_hub() {
  local c; c=$(curl -s -o /dev/null -w '%{http_code}' -m 15 "https://hub.docker.com/v2/repositories/$HUB_REPO/tags/$VERSION")
  erledigt docker || [ "$c" = 404 ] || { echo "Docker Hub :$VERSION antwortet $c (gibt es schon?)"; return 1; }
  echo "Docker Hub :$VERSION → $c"
}
p_schluessel() {
  [ -f "$RELKEY.pub" ] || { echo "$RELKEY.pub fehlt"; return 1; }
  local pub; pub=$(awk '{print $2}' "$RELKEY.pub")
  local anker; anker=$(git show "$NODE_REF:release-keys/allowed_signers" | grep -v '^#' | grep -F "$pub" || true)
  grep -qF 'namespaces="dvhub-release,dvhub-release-index"' <<<"$anker" \
    || { echo "Release-Schlüssel nicht in release-keys/allowed_signers des Node-Pins (Boxen übernähmen fremdes Vertrauen)"; return 1; }
  [ -S "$OP_SOCK" ] || { echo "1Password-SSH-Agent läuft nicht"; return 1; }
  local agent; agent=$(SSH_AUTH_SOCK=$OP_SOCK ssh-add -L 2>/dev/null || true)
  grep -qF "$pub" <<<"$agent" || { echo "Release-Schlüssel nicht im 1Password-Agenten"; return 1; }
  echo "$(ssh-keygen -lf "$RELKEY.pub" | awk '{print $2}') im 1Password-Agenten"
}
p_apt() {
  [ -d "$APT_REPO/dists" ] || { echo "Abbild $APT_REPO fehlt"; return 1; }
  local c
  for c in dev stable; do
    [ "$(curl -fsSL -m 15 "$APT_URL/dists/$c/InRelease" | shasum -a 256 | cut -d' ' -f1)" = "$(sha256 "$APT_REPO/dists/$c/InRelease")" ] \
      || erledigt apt || { echo "lokales Abbild ($c) weicht von $APT_URL ab"; return 1; }
  done
  cmp -s "$APT_KEYRING" "$APT_REPO/dvhub-archive-keyring.gpg" || { echo "Schlüsselbund im Abbild ≠ $APT_KEYRING"; return 1; }
  [ "$(GNUPGHOME=$APT_GNUPG gpg --batch --list-secret-keys --with-colons 2>/dev/null | grep -c '^sec')" = 1 ] \
    || { echo "apt-Signaturschlüssel fehlt in $APT_GNUPG (aus 1Password zurückholen)"; return 1; }
  local a; a=$(ssh -o BatchMode=yes -o ConnectTimeout=10 "$APT_ZIEL" 'readlink /root/dvhub-apt/www/aktuell' 2>/dev/null) \
    || { echo "SSH $APT_ZIEL gescheitert (Schlüssel, Netz)"; return 1; }
  # Signiert der Schlüssel ohne Rückfrage? Nur zur Info (mit Passphrase fragt pinentry beim Schritt apt).
  local pp="ohne Rückfrage"
  printf 'probe\n' | GNUPGHOME=$APT_GNUPG gpg --batch --pinentry-mode error --clearsign -o /dev/null 2>/dev/null || pp="fragt nach Passphrase"
  GNUPGHOME=$APT_GNUPG gpgconf --kill gpg-agent 2>/dev/null || true
  echo "Abbild = live, Server aktuell → $a, apt-Schlüssel signiert $pp"
}
p_bau() {
  docker info >/dev/null 2>&1 || { echo "Docker $DOCKER_HOST nicht erreichbar (colima start rs-build)"; return 1; }
  docker image inspect dvhub-rs-builder:m1 >/dev/null 2>&1 || { echo "Bau-Image dvhub-rs-builder:m1 fehlt"; return 1; }
  docker image inspect "${BUILDER:-dvhub-rs-builder:m1}" >/dev/null 2>&1 || { echo "Bau-Image für .deb fehlt"; return 1; }
  [ -d "${GOMODCACHE_HOST:-$HOME/.worktrees/.dvhub-go-cache}/pkg/mod" ] || { echo "Go-Modulcache fehlt"; return 1; }
  git cat-file -e "$NODE_REF^{commit}" 2>/dev/null || { echo "Node-Pin $NODE_REF fehlt im Repo (git fetch origin main)"; return 1; }
  [ "$(docker run --rm --platform linux/amd64 alpine:3.23 uname -m 2>/dev/null)" = x86_64 ] || { echo "kein amd64 in der Bau-VM (binfmt)"; return 1; }
  local frei; frei=$(docker run --rm alpine:3.23 df -Pk / 2>/dev/null | awk 'NR==2 {print int($4/1048576)}')
  [ "${frei:-0}" -ge 15 ] || { echo "Bau-VM nur ${frei:-?} GB frei (≥ 15 GB nötig)"; return 1; }
  echo "rs-build bereit (${frei} GB frei), Node-Pin ${NODE_REF:0:8}"
}
p_forgejo() { git ls-remote --exit-code forgejo refs/heads/main >/dev/null 2>&1 || { echo "Forgejo nicht erreichbar"; return 1; }; echo "erreichbar"; }

schritt_pruefen() {
  say "Prüfungen ($([ "$LOS" = 1 ] && echo Freigabe || echo Trockenlauf), DVhub $VERSION, Repo $REPO)"
  pruefe "Werkzeuge"                         p_werkzeuge
  pruefe "Zweig $BRANCH sauber"              p_zweig
  erledigt push || pruefe "Stand = origin/$BRANCH" p_origin
  pruefe "Cargo-Version"                     p_cargo
  pruefe "CHANGELOG-Abschnitt $VERSION"      p_changelog
  pruefe "Workflows für 1.1 (container.yml, rust-ci.yml)" p_workflows
  pruefe "GitHub-Zugang und PR #$PR"         p_github
  erledigt docker || pruefe "Docker-Hub-Secret" p_secret
  pruefe "Tag $TAG"                          p_tag
  pruefe "Kanal-Index stable"                p_index
  pruefe "Docker Hub $HUB_REPO:$VERSION"     p_hub
  erledigt pakete || pruefe "Release-Schlüssel (1Password)" p_schluessel
  erledigt apt || pruefe "apt-Quelle (Abbild, Schlüssel, Server)" p_apt
  erledigt bauen || pruefe "Bau-VM rs-build"  p_bau
  pruefe "Forgejo"                           p_forgejo
  if [ "$HINDERNISSE" -gt 0 ]; then
    [ "$LOS" = 1 ] && die "$HINDERNISSE Hindernis(se) — nichts verändert"
    say "Trockenlauf: $HINDERNISSE Hindernis(se) (FEHLT oben)"
  fi
}

# ---------------------------------------------------------------------------------------------------------------
# 2. Version setzen
# ---------------------------------------------------------------------------------------------------------------
version_anwenden() { # <ordner mit Cargo.toml, Cargo.lock, CHANGELOG.md>
  python3 -I - "$1" "$VERSION" "$(TZ=Europe/Berlin date +%F)" <<'PY'
import re, sys, os
d, v, heute = sys.argv[1:4]
def rw(name, f):
    p = os.path.join(d, name); s = open(p, encoding="utf-8").read(); n = f(s)
    if n == s: sys.exit(f"{name}: nichts geändert")
    open(p, "w", encoding="utf-8").write(n)
def cargo(s):
    i = s.index("[workspace.package]"); j = s.index(f'version = "{v}-dev"\n', i)
    return s[:j] + f'version = "{v}"\n' + s[j + len(f'version = "{v}-dev"\n'):]
rw("Cargo.toml", cargo)
rw("Cargo.lock", lambda s: s.replace(f'version = "{v}-dev"\n', f'version = "{v}"\n'))
rw("CHANGELOG.md", lambda s: s.replace(f"## [{v}] - UNVERÖFFENTLICHT\n", f"## [{v}] - {heute}\n", 1))
PY
}
schritt_version() {
  if [ "$LOS" != 1 ]; then
    local t; t=$(mktemp -d); cp Cargo.toml Cargo.lock CHANGELOG.md "$t/"
    mkdir -p "$t/a"; cp Cargo.toml Cargo.lock CHANGELOG.md "$t/a/"
    if [ "$CARGO_NOW" = "$VERSION-dev" ] && version_anwenden "$t"; then
      say "Schritt version (Vorschau): $(diff "$t/a/Cargo.toml" "$t/Cargo.toml" | grep -c '^>') Zeile Cargo.toml, $(diff "$t/a/Cargo.lock" "$t/Cargo.lock" | grep -c '^>') Zeilen Cargo.lock, CHANGELOG: $(grep -m1 "^## \[$VERSION\]" "$t/CHANGELOG.md")"
    else say "Schritt version (Vorschau): nicht anwendbar (Cargo $CARGO_NOW)"; fi
    rm -rf "$t"; return 0
  fi
  version_anwenden "$REPO"
  git add Cargo.toml Cargo.lock CHANGELOG.md
  git commit -q -m "release: DVhub $VERSION" -m "Cargo-Version $VERSION (vorher $VERSION-dev), CHANGELOG-Abschnitt [$VERSION] datiert. Erstellt von scripts/release/freigabe-1.1.sh."
  CARGO_NOW=$VERSION
  say "Release-Commit $(git rev-parse --short HEAD)"
}

# ---------------------------------------------------------------------------------------------------------------
# 3. Bauen und signieren (lokal, nichts wird veröffentlicht)
# ---------------------------------------------------------------------------------------------------------------
schritt_bauen() {
  local sha; sha=$(git rev-parse HEAD)
  [ "$CARGO_NOW" = "$VERSION" ] || die "Cargo-Version $CARGO_NOW — erst Schritt version"
  mkdir -p "$OUT"
  install -m 0600 "$RELKEY.pub" "$OUT/signkey.pub"   # build-release.sh verlangt 0600; signiert wird über den Agenten
  say "Release-Pakete (1Password fragt je Paket nach)"
  SSH_AUTH_SOCK=$OP_SOCK NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS \
    packaging/build-release.sh --channel stable --arch arm64,amd64,armhf --out "$OUT/pakete" --key "$OUT/signkey.pub"
  printf 'dvhub-release namespaces="dvhub-release" %s\n' "$(awk '{print $1" "$2}' "$RELKEY.pub")" > "$OUT/allowed-pakete"
  local a f
  for a in arm64 amd64 armhf; do
    f=$OUT/pakete/dvhub-$VERSION-$a.tar.gz
    ssh-keygen -Y verify -f "$OUT/allowed-pakete" -I dvhub-release -n dvhub-release -s "$f.sig" < "$f" >/dev/null || die "Signatur $f"
    jq -e --arg v "$VERSION" --arg s "$sha" --arg a "$a" --arg t "$TAG" \
      '.version == $v and .channel == "stable" and .tag == $t and .git_sha == $s and .arch == $a and .runtime == "rust"' \
      "$OUT/pakete/dvhub-$VERSION-$a.manifest.json" >/dev/null || die "Manifest $a passt nicht"
  done
  jq -e --arg v "$VERSION" '.version == $v and .channel == "stable" and (.artifacts | keys | sort) == ["amd64","arm64","armhf"]' \
    "$OUT/pakete/release.json" >/dev/null || die "release.json unvollständig"
  say "Images für die .deb (arm64, amd64; amd64 unter Emulation, dauert)"
  NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS PLATFORMS=linux/arm64 docker/energylink/build.sh
  NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS PLATFORMS=linux/amd64 docker/energylink/build.sh
  packaging/deb/build-deb.sh --channel stable --arch arm64,amd64 --out "$OUT/deb"
  for a in arm64 amd64; do [ -s "$OUT/deb/dvhub_${VERSION}_$a.deb" ] || die "dvhub_${VERSION}_$a.deb fehlt"; done
  echo "$sha" > "$OUT/bau.sha"
}
gebaut_passt() { [ "$(cat "$OUT/bau.sha" 2>/dev/null)" = "$(git rev-parse HEAD)" ] || die "Bau in $OUT gehört nicht zu HEAD — $OUT/stand ohne „bauen“ neu starten"; }

# ---------------------------------------------------------------------------------------------------------------
# 4.–6. GitHub: push + Prüfungen, merge, tag
# ---------------------------------------------------------------------------------------------------------------
schritt_push() {
  gebaut_passt
  local sha; sha=$(git rev-parse HEAD)
  git push origin "HEAD:refs/heads/$BRANCH"
  local _; for _ in $(seq 1 30); do
    [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .head.sha)" = "$sha" ] && break; sleep 10
  done
  [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .head.sha)" = "$sha" ] || die "PR #$PR zeigt nicht auf $sha"
  sleep 30   # bis die Prüfungen angelegt sind
  say "Warte auf die Prüfungen am PR #$PR (rust-ci, rund 30–60 min)"
  gh pr checks "$PR" -R "$GH_REPO" --watch --fail-fast --interval 60 || die "Prüfungen am PR #$PR nicht grün"
}
schritt_merge() {
  gebaut_passt
  local sha; sha=$(git rev-parse HEAD)
  if [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .merged)" != true ]; then
    # Nur genau dieser Commit (sha), als Merge-Commit: der Release-Commit bleibt unverändert in der Geschichte von main.
    gh api -X PUT "repos/$GH_REPO/pulls/$PR/merge" -f merge_method=merge -f sha="$sha" \
      -f commit_title="Merge: DVhub $VERSION (Rust) nach main (#$PR)" >/dev/null || die "PR #$PR nicht zusammengeführt"
  fi
  git fetch -q origin main
  git merge-base --is-ancestor "$sha" origin/main || die "Release-Commit nicht in origin/main"
}
schritt_tag() {
  gebaut_passt
  local sha; sha=$(git rev-parse HEAD)
  git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || git tag -a "$TAG" -m "DVhub $VERSION" "$sha"
  [ "$(git rev-parse "$TAG^{commit}")" = "$sha" ] || die "$TAG zeigt nicht auf $sha"
  git push origin "refs/tags/$TAG"
}

# ---------------------------------------------------------------------------------------------------------------
# 7.–9. Veröffentlichen: Pakete + Kanal-Index, apt, Docker abwarten
# ---------------------------------------------------------------------------------------------------------------
schritt_pakete() {
  gebaut_passt
  mkdir -p "$OUT/index-vorher"
  curl -fsSL -m 30 -o "$OUT/index-vorher/index-stable.json" "$GH_DL/channels/index-stable.json" || true
  curl -fsSL -m 30 -o "$OUT/index-vorher/index-stable.json.sig" "$GH_DL/channels/index-stable.json.sig" || true
  say "GitHub-Release $TAG und index-stable.json (1Password fragt einmal nach)"
  PATH=$NODE22:$PATH SSH_AUTH_SOCK=$OP_SOCK bash scripts/release/publish-release.sh "$OUT/pakete" --repo "$REPO"
}
schritt_apt() {
  gebaut_passt
  [ -d "$OUT/apt-vorher" ] || cp -a "$APT_REPO" "$OUT/apt-vorher"
  install -m 0644 scripts/release/apt-index.html "$APT_REPO/index.html"
  packaging/deb/paketquelle.sh --repo "$APT_REPO" --channel stable --gnupg "$APT_GNUPG" \
    "$OUT/deb/dvhub_${VERSION}_arm64.deb" "$OUT/deb/dvhub_${VERSION}_amd64.deb"
  packaging/deb/veroeffentlichen.sh --repo "$APT_REPO" --keyring "$APT_KEYRING" --ziel "$APT_ZIEL"
}
schritt_docker() {
  local sha id=""; sha=$(git rev-parse "$TAG^{commit}")
  for _ in $(seq 1 30); do
    id=$(gh run list -R "$GH_REPO" --workflow container.yml --event push --limit 20 --json databaseId,headSha \
      --jq "map(select(.headSha == \"$sha\")) | .[0].databaseId // empty")
    [ -n "$id" ] && break; sleep 10
  done
  [ -n "$id" ] || die "kein Container-Lauf für $TAG gefunden (Actions → Container)"
  say "Warte auf den Container-Lauf $id (Tests, Bau amd64/arm64, Docker Hub; rund 1–2 h)"
  gh run watch "$id" -R "$GH_REPO" --exit-status --interval 60 >/dev/null || die "Container-Lauf $id rot: https://github.com/$GH_REPO/actions/runs/$id"
}

# ---------------------------------------------------------------------------------------------------------------
# 10. Forgejo, 11. Nachprüfen
# ---------------------------------------------------------------------------------------------------------------
schritt_forgejo() {
  git fetch -q origin main "$BRANCH"
  git push forgejo origin/main:refs/heads/main
  git push forgejo "refs/tags/$TAG"
  git push forgejo "origin/$BRANCH:refs/heads/$BRANCH"
}
schritt_nachpruefen() {
  local t; t=$(mktemp -d); local fehler=0
  nicht() { printf '  FEHLER %s\n' "$*"; fehler=$((fehler + 1)); }
  # Kanal-Index: Signatur mit dem Anker der Boxen, latest, je Architektur Paket + Signatur + Prüfsumme.
  curl -fsSL -m 30 -o "$t/i.json" "$GH_DL/channels/index-stable.json" && curl -fsSL -m 30 -o "$t/i.json.sig" "$GH_DL/channels/index-stable.json.sig" \
    || nicht "index-stable.json nicht abrufbar"
  if ssh-keygen -Y verify -f release-keys/allowed_signers -I dvhub-release -n dvhub-release-index -s "$t/i.json.sig" < "$t/i.json" >/dev/null 2>&1; then
    echo "  ok     index-stable.json signiert (Release-Schlüssel)"; else nicht "Signatur index-stable.json"; fi
  [ "$(jq -r .latest "$t/i.json")" = "$VERSION" ] && echo "  ok     latest = $VERSION" || nicht "latest ist $(jq -r .latest "$t/i.json")"
  local a f
  for a in arm64 amd64 armhf; do
    f=dvhub-$VERSION-$a.tar.gz
    curl -fsSL -m 300 -o "$t/$f" "$GH_DL/$TAG/$f" && curl -fsSL -m 30 -o "$t/$f.sig" "$GH_DL/$TAG/$f.sig" || { nicht "$f nicht abrufbar"; continue; }
    [ "$(sha256 "$t/$f")" = "$(jq -r --arg v "$VERSION" --arg a "$a" '.releases[] | select(.version == $v) | .artifacts[$a].sha256' "$t/i.json")" ] \
      && ssh-keygen -Y verify -f release-keys/allowed_signers -I dvhub-release -n dvhub-release -s "$t/$f.sig" < "$t/$f" >/dev/null 2>&1 \
      && echo "  ok     $f (Prüfsumme wie Index, Signatur)" || nicht "$f: Prüfsumme oder Signatur"
    rm -f "$t/$f"
  done
  # apt: signiertes InRelease, je Architektur die Version und die Datei.
  if curl -fsSL -m 30 -o "$t/InRelease" "$APT_URL/dists/stable/InRelease" && gpgv --keyring "$APT_KEYRING" "$t/InRelease" >/dev/null 2>&1; then
    echo "  ok     apt stable InRelease signiert"; else nicht "apt stable InRelease"; fi
  for a in arm64 amd64; do
    local p; p=$(curl -fsSL -m 30 "$APT_URL/dists/stable/main/binary-$a/Packages" || true)
    local fn; fn=$(printf '%s\n' "$p" | awk -v v="$VERSION" '/^Version: /{ok=($2==v)} ok && /^Filename: /{print $2; exit}')
    local h; h=$(printf '%s\n' "$p" | awk -v v="$VERSION" '/^Version: /{ok=($2==v)} ok && /^SHA256: /{print $2; exit}')
    if [ -n "$fn" ] && [ "$h" = "$(sha256 "$OUT/deb/dvhub_${VERSION}_$a.deb")" ] \
      && [ "$(curl -s -o /dev/null -w '%{http_code}' -I -m 30 "$APT_URL/$fn")" = 200 ]; then echo "  ok     apt stable $a: $fn"
    else nicht "apt stable $a: dvhub $VERSION fehlt oder Prüfsumme anders"; fi
  done
  # Docker Hub: Version, Minor und latest zeigen auf denselben Index mit amd64 + arm64.
  local d1 d2 d3 ar
  d1=$(curl -fsSL -m 15 "https://hub.docker.com/v2/repositories/$HUB_REPO/tags/$VERSION" | jq -r .digest 2>/dev/null || true)
  d2=$(curl -fsSL -m 15 "https://hub.docker.com/v2/repositories/$HUB_REPO/tags/$MINOR" | jq -r .digest 2>/dev/null || true)
  d3=$(curl -fsSL -m 15 "https://hub.docker.com/v2/repositories/$HUB_REPO/tags/latest" | jq -r .digest 2>/dev/null || true)
  ar=$(curl -fsSL -m 15 "https://hub.docker.com/v2/repositories/$HUB_REPO/tags/$VERSION" | jq -r '[.images[].architecture] | sort | join(",")' 2>/dev/null || true)
  if [ -n "$d1" ] && [ "$d1" != null ] && [ "$d1" = "$d2" ] && [ "$d1" = "$d3" ] && [ "$ar" = amd64,arm64 ]; then
    echo "  ok     Docker Hub :$VERSION = :$MINOR = :latest ($ar)"; else nicht "Docker Hub: $VERSION=$d1 $MINOR=$d2 latest=$d3 ($ar)"; fi
  # Git: Tag auf origin und Forgejo, main enthält den Release-Commit, Forgejo-main = GitHub-main.
  git fetch -q origin main
  local sha; sha=$(git rev-parse "$TAG^{commit}")
  [ "$(git ls-remote origin "refs/tags/$TAG^{}" | cut -f1)" = "$sha" ] && git merge-base --is-ancestor "$sha" origin/main \
    && echo "  ok     $TAG auf origin, in main" || nicht "$TAG/main auf origin"
  [ "$(git ls-remote forgejo refs/heads/main | cut -f1)" = "$(git rev-parse origin/main)" ] && echo "  ok     Forgejo main = GitHub main" || nicht "Forgejo main"
  gh release view "$TAG" -R "$GH_REPO" --json assets --jq '.assets | length' >/dev/null 2>&1 && echo "  ok     GitHub-Release $TAG" || nicht "GitHub-Release $TAG"
  rm -rf "$t"
  [ "$fehler" = 0 ] || die "Nachprüfung: $fehler Fehler"
}

# ---------------------------------------------------------------------------------------------------------------
plan() {
  cat <<EOF
Plan mit --los (Ausgaben in $OUT, Protokoll $OUT/freigabe.log):
   2 version     Commit „release: DVhub $VERSION“ (Cargo.toml, Cargo.lock, CHANGELOG-Datum)
   3 bauen       packaging/build-release.sh --channel stable --arch arm64,amd64,armhf (1Password ×3)
                 docker/energylink/build.sh arm64 + amd64 → packaging/deb/build-deb.sh --channel stable --arch arm64,amd64
   4 push        git push origin HEAD:$BRANCH; gh pr checks $PR --watch
   5 merge       PR #$PR → main (Merge-Commit, sha-gebunden)
   6 tag         $TAG → origin (startet container.yml)
   7 pakete      scripts/release/publish-release.sh: GitHub-Release $TAG + channels/index-stable.json (1Password ×1)
   8 apt         paketquelle.sh --channel stable → veroeffentlichen.sh --ziel $APT_ZIEL (Abbild vorher nach $OUT/apt-vorher)
   9 docker      gh run watch (container.yml): $HUB_REPO:$VERSION, :$MINOR, :latest (amd64, arm64)
  10 forgejo     main, $TAG, $BRANCH → forgejo
  11 nachpruefen Index + Pakete + Signaturen, apt InRelease/Packages, Docker-Tags, Git
EOF
  if [ -f "$STAND" ]; then say "schon erledigt: $(tr '\n' ' ' < "$STAND")"; fi
}

SCHRITTE=(version bauen push merge tag pakete apt docker forgejo nachpruefen)
if [ "$LOS" != 1 ]; then
  schritt_pruefen
  schritt_version
  plan
  say "Trockenlauf beendet — nichts verändert. Freigabe: bash scripts/release/freigabe-1.1.sh --los"
  [ "$HINDERNISSE" = 0 ]; exit $?
fi

mkdir -p "$OUT"
exec > >(tee -a "$OUT/freigabe.log") 2>&1
say "Freigabe DVhub $VERSION beginnt $(date '+%F %T')"
schritt_pruefen
for s in "${SCHRITTE[@]}"; do
  if erledigt "$s"; then say "Schritt $s schon erledigt"; continue; fi
  say "=== Schritt $s"
  "schritt_$s"
  fertig "$s"
done
say "DVhub $VERSION ist freigegeben: Docker, apt stable, Kanal-Index stable, GitHub-Release $TAG."
