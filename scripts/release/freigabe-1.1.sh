#!/usr/bin/env bash
# freigabe-1.1.sh — gibt DVhub 1.1.x (Rust) auf allen Wegen frei, in fester Reihenfolge, mit Abbruch beim ersten Fehler.
#
#   scripts/release/freigabe-1.1.sh               Trockenlauf (Standard): prüft alles nur lesend, zeigt den Plan
#   scripts/release/freigabe-1.1.sh --los         Freigabe ausführen (danach erneut aufrufen setzt nach einem Abbruch fort)
#   Optionen: --version X.Y.Z (Vorgabe: Cargo-Version ohne -dev)  --pr N (48)  --out DIR  --repo DIR
#
# Aufrufen im Arbeitsordner, in dem der Zweig release/1.1 ausgecheckt ist (sauber, gleich origin/release/1.1).
# Schritte mit --los, in dieser Reihenfolge:
#    1 pruefen     alles Nötige da (Schlüssel, Zugänge, Bau-VM, PR) — nur für Schritte, die noch offen sind
#    2 version     Cargo.toml/Cargo.lock X.Y.Z-dev → X.Y.Z, CHANGELOG-Datum; Commit „release: DVhub X.Y.Z“ (lokal)
#    3 bauen       Release-Pakete arm64/amd64/armhf (stable, Release-Schlüssel über 1Password: eine Freigabe je Paket),
#                  EnergyLink-Images arm64/amd64 und daraus die .deb (stable); Signaturen und Manifeste geprüft
#    4 push        release/1.1 pushen, auf alle Prüfungen am PR warten (rust-ci)
#    5 merge       PR in main zusammenführen (Merge-Commit, nur genau dieser Commit)
#    6 tag         Tag vX.Y.Z auf den Release-Commit, pushen → startet .github/workflows/container.yml
#    7 pakete      GitHub-Release vX.Y.Z mit den Paketen, channels/index-stable.json (1Password: eine Freigabe);
#                  vorher signierte Kopie des alten Index nach <out>/index-vorher (Pflicht)
#    8 apt         apt.dvhub.de Kanal stable: in einer Arbeitskopie des Abbilds signieren und hochladen; das lokale
#                  Abbild wird erst nach dem Hochladen ersetzt
#    9 docker      auf den Container-Lauf warten (Docker Hub :X.Y.Z, :X.Y, :latest)
#   10 forgejo     main, Tag und release/1.1 nach Forgejo spiegeln
#   11 nachpruefen Index (Signatur, Pakete, Prüfsummen), apt (InRelease, Packages), Docker-Tags, Git-Stände
#
# Fortsetzen nach einem Abbruch: einfach erneut aufrufen. Jeder Schritt prüft vorher selbst den Stand draußen
# (ist_<schritt>): schon erledigt mit genau diesem Commit bzw. diesen Prüfsummen → übersprungen; etwas anderes
# veröffentlicht (Widerspruch) → Abbruch ohne Änderung; sonst wird er ausgeführt und danach dieselbe Prüfung verlangt.
# <out>/stand ist nur ein Protokoll.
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
  -h|--help) sed -n 2,35p "$0"; exit 0 ;;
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
protokoll() { mkdir -p "$OUT"; echo "$(date '+%F %T') $*" >> "$STAND"; }
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }

# GitHub-Zugang wie ghx (gh ist nicht eingeloggt); nie ausgeben.
GH_TOKEN=${GH_TOKEN:-$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p')}
export GH_TOKEN

# Release-Commit: erst nach Schritt version bekannt (HEAD mit „release: DVhub X.Y.Z“), davor leer.
REL_SHA=""
rel_sha_bestimmen() {
  REL_SHA=""
  if [ "$CARGO_NOW" = "$VERSION" ] && [ "$(git log -1 --format=%s HEAD)" = "release: DVhub $VERSION" ]; then REL_SHA=$(git rev-parse HEAD); fi
}

# ---------------------------------------------------------------------------------------------------------------
# Stand draußen je Schritt: ist_<schritt> gibt einen kurzen Text aus und meldet 0 = erledigt (genau dieser Commit,
# diese Prüfsummen), 1 = offen, 2 = Widerspruch (anderes veröffentlicht oder nicht lesbar → Abbruch). Nur lesend.
# Vor dem Schritt version (REL_SHA leer) ist alles unter dieser Version schon Veröffentlichte ein Widerspruch.
# ---------------------------------------------------------------------------------------------------------------
ist_version() {
  if [ -n "$REL_SHA" ]; then echo "Release-Commit ${REL_SHA:0:8}"; return 0; fi
  [ "$CARGO_NOW" = "$VERSION-dev" ] && { echo "Cargo $CARGO_NOW"; return 1; }
  echo "Cargo $CARGO_NOW, HEAD „$(git log -1 --format=%s HEAD)“ — weder $VERSION-dev noch Release-Commit"; return 2
}
bau_pruefen() { # Pakete, Manifeste, release.json und .deb in $OUT passen zu REL_SHA
  [ "$(cat "$OUT/bau.sha" 2>/dev/null)" = "$REL_SHA" ] || { echo "kein Bau für ${REL_SHA:0:8} in $OUT"; return 1; }
  printf 'dvhub-release namespaces="dvhub-release" %s\n' "$(awk '{print $1" "$2}' "$RELKEY.pub")" > "$OUT/allowed-pakete"
  local a f
  for a in arm64 amd64 armhf; do
    f=$OUT/pakete/dvhub-$VERSION-$a.tar.gz
    ssh-keygen -Y verify -f "$OUT/allowed-pakete" -I dvhub-release -n dvhub-release -s "$f.sig" < "$f" >/dev/null 2>&1 \
      || { echo "Signatur $f"; return 1; }
    jq -e --arg v "$VERSION" --arg s "$REL_SHA" --arg a "$a" --arg t "$TAG" \
      '.version == $v and .channel == "stable" and .tag == $t and .git_sha == $s and .arch == $a and .runtime == "rust"' \
      "$OUT/pakete/dvhub-$VERSION-$a.manifest.json" >/dev/null 2>&1 || { echo "Manifest $a passt nicht"; return 1; }
    [ "$(jq -r --arg a "$a" '.artifacts[$a].sha256' "$OUT/pakete/release.json" 2>/dev/null)" = "$(sha256 "$f")" ] \
      || { echo "release.json: Prüfsumme $a passt nicht"; return 1; }
  done
  jq -e --arg v "$VERSION" --arg s "$REL_SHA" '.version == $v and .channel == "stable" and .git_sha == $s and (.artifacts | keys | sort) == ["amd64","arm64","armhf"]' \
    "$OUT/pakete/release.json" >/dev/null 2>&1 || { echo "release.json unvollständig"; return 1; }
  for a in arm64 amd64; do [ -s "$OUT/deb/dvhub_${VERSION}_$a.deb" ] || { echo "dvhub_${VERSION}_$a.deb fehlt"; return 1; }; done
  echo "Pakete und .deb für ${REL_SHA:0:8}"
}
ist_bauen() { [ -n "$REL_SHA" ] || { echo "nach Schritt version"; return 1; }; bau_pruefen; }
pr_lesen() { # → PR_STATE PR_MERGED PR_BASE PR_HEAD PR_HEADSHA PR_MS
  local pr; pr=$(gh api "repos/$GH_REPO/pulls/$PR" --jq '[.state, .merged, .base.ref, .head.ref, .head.sha, (.mergeable_state // "")] | @tsv' 2>/dev/null) || return 1
  IFS=$'\t' read -r PR_STATE PR_MERGED PR_BASE PR_HEAD PR_HEADSHA PR_MS <<<"$pr"
}
ist_merge() {
  pr_lesen || { echo "PR #$PR nicht lesbar"; return 2; }
  if [ "$PR_MERGED" = true ]; then
    [ -n "$REL_SHA" ] || { echo "PR #$PR ist schon zusammengeführt, aber ohne Release-Commit"; return 2; }
    git fetch -q origin main 2>/dev/null || { echo "git fetch origin main gescheitert"; return 2; }
    [ "$PR_HEADSHA" = "$REL_SHA" ] && git merge-base --is-ancestor "$REL_SHA" origin/main \
      && { echo "PR #$PR mit ${REL_SHA:0:8} in main"; return 0; }
    echo "PR #$PR zusammengeführt mit ${PR_HEADSHA:0:8}, nicht mit dem Release-Commit ${REL_SHA:0:8}"; return 2
  fi
  [ "$PR_STATE" = open ] || { echo "PR #$PR geschlossen, nicht zusammengeführt"; return 2; }
  echo "PR #$PR offen"; return 1
}
ist_push() {
  local m; if m=$(ist_merge); then echo "$m"; return 0; elif [ $? = 2 ]; then echo "$m"; return 2; fi
  [ -n "$REL_SHA" ] || { echo "nach Schritt version"; return 1; }
  git fetch -q origin "$BRANCH" 2>/dev/null || { echo "git fetch origin $BRANCH gescheitert"; return 2; }
  local o; o=$(git rev-parse "origin/$BRANCH")
  if [ "$o" != "$REL_SHA" ]; then
    git merge-base --is-ancestor "$o" "$REL_SHA" && { echo "origin/$BRANCH ${o:0:8} liegt vor dem Release-Commit"; return 1; }
    echo "origin/$BRANCH ${o:0:8} ist weder der Release-Commit noch sein Vorfahr"; return 2
  fi
  pr_lesen || { echo "PR #$PR nicht lesbar"; return 2; }   # ist_merge lief in einer Subshell
  [ "$PR_HEADSHA" = "$REL_SHA" ] || { echo "gepusht, PR zeigt noch ${PR_HEADSHA:0:8}"; return 1; }
  gh pr checks "$PR" -R "$GH_REPO" >/dev/null 2>&1 && { echo "gepusht, Prüfungen grün"; return 0; }
  echo "gepusht, Prüfungen nicht (alle) grün"; return 1
}
ist_tag() {
  local r l
  r=$(git ls-remote origin "refs/tags/$TAG^{}" 2>/dev/null | cut -f1)
  [ -n "$r" ] || r=$(git ls-remote origin "refs/tags/$TAG" 2>/dev/null | cut -f1)
  l=$(git rev-parse -q --verify "refs/tags/$TAG^{commit}" 2>/dev/null || true)
  if [ -n "$r" ]; then
    [ -n "$REL_SHA" ] && [ "$r" = "$REL_SHA" ] && { echo "$TAG auf origin = ${REL_SHA:0:8}"; return 0; }
    echo "$TAG auf origin zeigt auf ${r:0:8}"; return 2
  fi
  if [ -n "$l" ]; then
    [ -n "$REL_SHA" ] && [ "$l" = "$REL_SHA" ] && { echo "$TAG lokal da, noch nicht auf origin"; return 1; }
    echo "$TAG lokal zeigt auf ${l:0:8}"; return 2
  fi
  echo "$TAG frei"; return 1
}
ist_pakete() {
  local i; i=$(curl -fsSL -m 30 "$GH_DL/channels/index-stable.json") || { echo "index-stable.json nicht lesbar"; return 2; }
  local n; n=$(jq --arg v "$VERSION" '[.releases[] | select(.version == $v)] | length' <<<"$i" 2>/dev/null) || { echo "index-stable.json kaputt"; return 2; }
  [ "$n" -gt 0 ] || { echo "index-stable.json: latest $(jq -r .latest <<<"$i"), ohne $VERSION"; return 1; }
  [ -n "$REL_SHA" ] && [ -f "$OUT/pakete/release.json" ] || { echo "index-stable.json nennt schon $VERSION (nicht aus diesem Bau)"; return 2; }
  local a
  for a in arm64 amd64 armhf; do
    [ "$(jq -r --arg v "$VERSION" --arg a "$a" '[.releases[] | select(.version == $v)][0].artifacts[$a].sha256' <<<"$i")" \
      = "$(jq -r --arg a "$a" '.artifacts[$a].sha256' "$OUT/pakete/release.json")" ] \
      || { echo "index-stable.json nennt $VERSION mit anderer Prüfsumme ($a)"; return 2; }
  done
  echo "index-stable.json nennt $VERSION mit den Prüfsummen dieses Baus (latest $(jq -r .latest <<<"$i"))"; return 0
}
ist_apt() {
  local a p h da=0
  for a in arm64 amd64; do
    p=$(curl -fsSL -m 30 "$APT_URL/dists/stable/main/binary-$a/Packages") || { echo "apt stable $a nicht lesbar"; return 2; }
    h=$(printf '%s\n' "$p" | awk -v v="$VERSION" '/^Package: /{d=($2=="dvhub")} /^Version: /{ok=d && ($2==v)} ok && /^SHA256: /{print $2; exit}')
    [ -n "$h" ] || continue
    [ -n "$REL_SHA" ] && [ -f "$OUT/deb/dvhub_${VERSION}_$a.deb" ] && [ "$h" = "$(sha256 "$OUT/deb/dvhub_${VERSION}_$a.deb")" ] \
      || { echo "apt stable $a nennt dvhub $VERSION mit anderer Datei"; return 2; }
    da=$((da + 1))
  done
  [ "$da" = 2 ] && { echo "apt stable nennt dvhub $VERSION (arm64, amd64) mit diesen .deb"; return 0; }
  [ "$da" = 0 ] && { echo "apt stable ohne $VERSION"; return 1; }
  echo "apt stable nennt $VERSION nur für eine Architektur"; return 2
}
ist_docker() {
  local out
  if ! out=$(docker buildx imagetools inspect "docker.io/$HUB_REPO:$VERSION" --format '{{json .Image}}' 2>&1); then
    grep -qiE 'not found|manifest unknown' <<<"$out" && { echo "Docker Hub :$VERSION gibt es nicht"; return 1; }
    echo "Docker Hub :$VERSION nicht lesbar"; return 2
  fi
  local revs; revs=$(jq -r 'if has("config") then {"?": .} else . end | to_entries | map("\(.key)=\(.value.config.Labels["org.opencontainers.image.revision"] // "")") | sort | join(" ")' <<<"$out")
  [ -n "$REL_SHA" ] && [ "$revs" = "linux/amd64=$REL_SHA linux/arm64=$REL_SHA" ] && { echo "Docker Hub :$VERSION = ${REL_SHA:0:8} (amd64, arm64)"; return 0; }
  echo "Docker Hub :$VERSION ist ein anderer Stand ($revs)"; return 2
}
ist_forgejo() {
  [ -n "$REL_SHA" ] || { echo "nach Schritt version"; return 1; }
  local t m o
  t=$(git ls-remote forgejo "refs/tags/$TAG^{}" 2>/dev/null | cut -f1)
  [ -z "$t" ] || [ "$t" = "$REL_SHA" ] || { echo "Forgejo: $TAG zeigt auf ${t:0:8}"; return 2; }
  m=$(git ls-remote forgejo refs/heads/main 2>/dev/null | cut -f1); o=$(git rev-parse -q --verify origin/main 2>/dev/null || true)
  [ -n "$t" ] && [ -n "$o" ] && [ "$m" = "$o" ] && { echo "Forgejo: $TAG und main wie GitHub"; return 0; }
  echo "Forgejo noch nicht gespiegelt"; return 1
}
ist_nachpruefen() { echo "läuft immer"; return 1; }

# ---------------------------------------------------------------------------------------------------------------
# 1. Prüfen — nur lesend. Erst der Stand draußen je Schritt, dann die Voraussetzungen nur der offenen Schritte. Im
# Trockenlauf werden alle gezeigt, mit --los bricht ein einziges Hindernis (auch ein Widerspruch) ab.
# ---------------------------------------------------------------------------------------------------------------
HINDERNISSE=0
OFFEN=" "
offen() { case "$OFFEN" in *" $1 "*) return 0 ;; esac; return 1; }
pruefe() { # <text> <befehl...>
  local text=$1; shift
  local aus
  if aus=$("$@" 2>&1); then printf '  ok     %s%s\n' "$text" "${aus:+ — $aus}"
  else printf '  FEHLT  %s%s\n' "$text" "${aus:+ — $(printf '%s' "$aus" | tail -n 3 | tr '\n' ' ')}"; HINDERNISSE=$((HINDERNISSE + 1)); fi
}

p_werkzeuge() {
  local f=""; for w in git gh docker gpg gpgv ssh-keygen ssh rsync python3 curl shasum jq; do command -v "$w" >/dev/null || f="$f $w"; done
  [ -x "$NODE22/node" ] || f="$f node@22"
  docker buildx version >/dev/null 2>&1 || f="$f docker-buildx"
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
  if [ -n "$REL_SHA" ]; then
    [ "$REL_SHA" = "$o" ] || [ "$(git rev-parse "$REL_SHA^")" = "$o" ] || { echo "Release-Commit passt weder zu origin/$BRANCH noch eins dahinter"; return 1; }
  else
    [ "$(git rev-parse HEAD)" = "$o" ] || { echo "HEAD $(git rev-parse --short HEAD) ≠ origin/$BRANCH $(git rev-parse --short "$o") — erst pushen bzw. ziehen"; return 1; }
  fi
  echo "origin/$BRANCH $(git rev-parse --short "$o")"
}
# Pakete außer dvhub-*, deren Version beim Setzen mitgeändert würde (nur die zu ersetzende -dev-Version zählt).
cargo_fremde() { # <version>
  python3 -I - "$1" <<'PY'
import re, sys
v = sys.argv[1]; name = None; out = []
for l in open("Cargo.lock", encoding="utf-8"):
    m = re.match(r'name = "(.*)"', l)
    if m: name = m.group(1)
    if l.strip() == f'version = "{v}"' and not (name or "").startswith("dvhub"): out.append(name)
print(" ".join(out))
PY
}
p_cargo() {
  [ "$CARGO_NOW" = "$VERSION-dev" ] || { echo "Cargo $CARGO_NOW, erwartet $VERSION-dev"; return 1; }
  local fremd; fremd=$(cargo_fremde "$VERSION-dev")
  [ -z "$fremd" ] || { echo "Cargo.lock: fremde Pakete mit $VERSION-dev: $fremd"; return 1; }
  echo "$CARGO_NOW"
}
p_changelog() {
  local n; n=$(awk -v v="$VERSION" 'index($0, "## [" v "] - ") == 1 {f=1; next} /^## \[/ {if (f) exit} f' CHANGELOG.md | wc -c | tr -d ' ')
  grep -q "^## \[$VERSION\] - " CHANGELOG.md || { echo "kein Abschnitt ## [$VERSION]"; return 1; }
  [ "$n" -lt 120000 ] || { echo "Abschnitt $n Zeichen (GitHub-Release höchstens 125 000)"; return 1; }
  [ -n "$REL_SHA" ] || grep -q "^## \[$VERSION\] - UNVERÖFFENTLICHT$" CHANGELOG.md || { echo "Platzhalter „UNVERÖFFENTLICHT“ fehlt"; return 1; }
  echo "$n Zeichen"
}
p_workflows() {
  grep -q "tags: \['v\[0-9\]+" .github/workflows/container.yml || { echo "container.yml ohne Tag-Auslöser"; return 1; }
  grep -q 'Cargo.toml' .github/workflows/container.yml || { echo "container.yml prüft nicht die Cargo-Version"; return 1; }
  grep -q '^  workflow_call:' .github/workflows/rust-ci.yml || { echo "rust-ci.yml ohne workflow_call"; return 1; }
}
p_github() {
  [ -n "$GH_TOKEN" ] || { echo "kein Token im git-Credential-Speicher"; return 1; }
  pr_lesen || { echo "PR #$PR nicht lesbar"; return 1; }
  [ "$PR_STATE" = open ] && [ "$PR_BASE" = main ] && [ "$PR_HEAD" = "$BRANCH" ] || { echo "PR #$PR: $PR_STATE, $PR_HEAD → $PR_BASE"; return 1; }
  [ "$PR_MS" != dirty ] || { echo "PR #$PR hat Konflikte"; return 1; }
  [ "$(gh api "repos/$GH_REPO" --jq .allow_merge_commit)" = true ] || { echo "Merge-Commits im Repo nicht erlaubt"; return 1; }
  echo "PR #$PR offen ($PR_HEAD → $PR_BASE, $PR_MS)"
}
p_secret() {
  local s; s=$(gh api "repos/$GH_REPO/actions/secrets" --jq '.secrets[].name' 2>/dev/null) || { echo "Secret-Liste nicht lesbar (Rechte)"; return 1; }
  grep -qxE 'BIKINIBOTTOMCAPITAL|DOCKERHUB_TOKEN' <<<"$s" || { echo "Docker-Hub-Token fehlt als Secret"; return 1; }
  echo "Docker-Hub-Token als Secret hinterlegt"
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
      || { echo "lokales Abbild ($c) weicht von $APT_URL ab"; return 1; }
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

SCHRITTE=(version bauen push merge tag pakete apt docker forgejo nachpruefen)
schritt_pruefen() {
  say "Prüfungen ($([ "$LOS" = 1 ] && echo Freigabe || echo Trockenlauf), DVhub $VERSION, Repo $REPO)"
  rel_sha_bestimmen
  OFFEN=" "
  local s t rc
  echo "  Stand draußen:"
  for s in "${SCHRITTE[@]}"; do
    [ "$s" = nachpruefen ] && continue
    if t=$("ist_$s"); then rc=0; else rc=$?; fi
    case $rc in
      0) printf '  erledigt  %-8s %s\n' "$s" "$t" ;;
      1) printf '  offen     %-8s %s\n' "$s" "$t"; OFFEN="$OFFEN$s " ;;
      *) printf '  FEHLT     %-8s Widerspruch: %s\n' "$s" "$t"; HINDERNISSE=$((HINDERNISSE + 1)) ;;
    esac
  done
  echo "  Voraussetzungen der offenen Schritte:"
  pruefe "Werkzeuge"                                p_werkzeuge
  pruefe "Zweig $BRANCH sauber"                     p_zweig
  if offen push; then    pruefe "Stand = origin/$BRANCH" p_origin; fi
  if offen version; then pruefe "Cargo-Version"          p_cargo; fi
  pruefe "CHANGELOG-Abschnitt $VERSION"             p_changelog
  if offen tag; then     pruefe "Workflows für 1.1 (container.yml, rust-ci.yml)" p_workflows; fi
  if offen merge; then   pruefe "GitHub-Zugang und PR #$PR" p_github; fi
  if offen docker; then  pruefe "Docker-Hub-Secret"      p_secret; fi
  if offen bauen || offen pakete; then pruefe "Release-Schlüssel (1Password)" p_schluessel; fi
  if offen apt; then     pruefe "apt-Quelle (Abbild, Schlüssel, Server)" p_apt; fi
  if offen bauen; then   pruefe "Bau-VM rs-build"        p_bau; fi
  pruefe "Forgejo"                                  p_forgejo
  if [ "$HINDERNISSE" -gt 0 ]; then
    [ "$LOS" = 1 ] && die "$HINDERNISSE Hindernis(se) — nichts verändert"
    say "Trockenlauf: $HINDERNISSE Hindernis(se) (FEHLT oben)"
  fi
  return 0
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
version_vorschau() {
  local t; t=$(mktemp -d); cp Cargo.toml Cargo.lock CHANGELOG.md "$t/"
  mkdir -p "$t/a"; cp Cargo.toml Cargo.lock CHANGELOG.md "$t/a/"
  if [ "$CARGO_NOW" = "$VERSION-dev" ] && version_anwenden "$t"; then
    say "Schritt version (Vorschau): $(diff "$t/a/Cargo.toml" "$t/Cargo.toml" | grep -c '^>') Zeile Cargo.toml, $(diff "$t/a/Cargo.lock" "$t/Cargo.lock" | grep -c '^>') Zeilen Cargo.lock, CHANGELOG: $(grep -m1 "^## \[$VERSION\]" "$t/CHANGELOG.md")"
  else say "Schritt version (Vorschau): nicht anwendbar (Cargo $CARGO_NOW)"; fi
  rm -rf "$t"
}
schritt_version() {
  version_anwenden "$REPO"
  git add Cargo.toml Cargo.lock CHANGELOG.md
  git commit -q -m "release: DVhub $VERSION" -m "Cargo-Version $VERSION (vorher $VERSION-dev), CHANGELOG-Abschnitt [$VERSION] datiert. Erstellt von scripts/release/freigabe-1.1.sh."
  CARGO_NOW=$VERSION
  say "Release-Commit $(git rev-parse --short HEAD)"
}

# ---------------------------------------------------------------------------------------------------------------
# 3. Bauen und signieren (lokal, nichts wird veröffentlicht)
# ---------------------------------------------------------------------------------------------------------------
# Signaturschlüssel für 1Password: Kopie der .pub unter beiden Namen (KEY und KEY.pub, 0600). ssh-keygen -Y sign -f
# nimmt damit den privaten Teil aus dem Agenten; eine private Schlüsseldatei ist nicht nötig (wie bridge-release.sh).
agent_schluessel() {
  mkdir -p "$OUT"
  install -m 0600 "$RELKEY.pub" "$OUT/signkey" && install -m 0600 "$RELKEY.pub" "$OUT/signkey.pub"
  echo "$OUT/signkey"
}
schritt_bauen() {
  [ "$CARGO_NOW" = "$VERSION" ] || die "Cargo-Version $CARGO_NOW — erst Schritt version"
  local key; key=$(agent_schluessel)
  say "Release-Pakete (1Password fragt je Paket nach)"
  rm -rf "$OUT/pakete" "$OUT/deb" "$OUT/bau.sha"
  SSH_AUTH_SOCK=$OP_SOCK NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS \
    packaging/build-release.sh --channel stable --arch arm64,amd64,armhf --out "$OUT/pakete" --key "$key"
  say "Images für die .deb (arm64, amd64; amd64 unter Emulation, dauert)"
  NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS PLATFORMS=linux/arm64 docker/energylink/build.sh
  NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS PLATFORMS=linux/amd64 docker/energylink/build.sh
  packaging/deb/build-deb.sh --channel stable --arch arm64,amd64 --out "$OUT/deb"
  git rev-parse HEAD > "$OUT/bau.sha"
}

# ---------------------------------------------------------------------------------------------------------------
# 4.–6. GitHub: push + Prüfungen, merge, tag (jeder Befehl wiederholbar: gleicher Commit, gleiches Ergebnis)
# ---------------------------------------------------------------------------------------------------------------
schritt_push() {
  git push origin "$REL_SHA:refs/heads/$BRANCH"
  local _; for _ in $(seq 1 30); do
    [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .head.sha)" = "$REL_SHA" ] && break; sleep 10
  done
  [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .head.sha)" = "$REL_SHA" ] || die "PR #$PR zeigt nicht auf $REL_SHA"
  sleep 30   # bis die Prüfungen angelegt sind
  say "Warte auf die Prüfungen am PR #$PR (rust-ci, rund 30–60 min)"
  gh pr checks "$PR" -R "$GH_REPO" --watch --fail-fast --interval 60 || die "Prüfungen am PR #$PR nicht grün"
}
schritt_merge() {
  # Nur genau dieser Commit (sha), als Merge-Commit: der Release-Commit bleibt unverändert in der Geschichte von main.
  gh api -X PUT "repos/$GH_REPO/pulls/$PR/merge" -f merge_method=merge -f sha="$REL_SHA" \
    -f commit_title="Merge: DVhub $VERSION (Rust) nach main (#$PR)" >/dev/null || die "PR #$PR nicht zusammengeführt"
}
schritt_tag() {
  git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || git tag -a "$TAG" -m "DVhub $VERSION" "$REL_SHA"
  git push origin "refs/tags/$TAG"
}

# ---------------------------------------------------------------------------------------------------------------
# 7.–9. Veröffentlichen: Pakete + Kanal-Index, apt, Docker abwarten
# ---------------------------------------------------------------------------------------------------------------
index_sicherung_gut() { # <ordner> → signiertes Paar mit dem Release-Schlüssel, nennt $VERSION nicht als latest
  [ -s "$1/index-stable.json" ] && [ -s "$1/index-stable.json.sig" ] \
    && ssh-keygen -Y verify -f release-keys/allowed_signers -I dvhub-release -n dvhub-release-index \
         -s "$1/index-stable.json.sig" < "$1/index-stable.json" >/dev/null 2>&1 \
    && [ "$(jq -r .latest "$1/index-stable.json" 2>/dev/null)" != "$VERSION" ]
}
index_sichern() {
  local v=$OUT/index-vorher
  if index_sicherung_gut "$v"; then say "Sicherung des alten Index liegt schon in $v"; return 0; fi
  local t; t=$(mktemp -d)
  curl -fsSL -m 30 -o "$t/index-stable.json" "$GH_DL/channels/index-stable.json" \
    && curl -fsSL -m 30 -o "$t/index-stable.json.sig" "$GH_DL/channels/index-stable.json.sig" \
    || { rm -rf "$t"; die "alter index-stable.json(.sig) nicht ladbar — ohne Sicherung kein neuer Index"; }
  index_sicherung_gut "$t" || { rm -rf "$t"; die "alter index-stable.json: Signatur ungültig oder schon $VERSION — keine brauchbare Sicherung"; }
  rm -rf "$v"; mkdir -p "$v"; mv "$t/index-stable.json" "$t/index-stable.json.sig" "$v/"; rm -rf "$t"
  say "alter Index gesichert: $v (latest $(jq -r .latest "$v/index-stable.json"))"
}
# shellcheck disable=SC2120  # Argumente nur aus dem Test (--dry-run --dest)
pakete_veroeffentlichen() { # [weitere Argumente für publish-release.sh, z. B. --dry-run --dest DIR]
  local key; key=$(agent_schluessel)
  PATH=$NODE22:$PATH SSH_AUTH_SOCK=$OP_SOCK bash scripts/release/publish-release.sh "$OUT/pakete" --key "$key" --repo "$REPO" "$@"
}
schritt_pakete() {
  index_sichern
  say "GitHub-Release $TAG und index-stable.json (1Password fragt einmal nach)"
  pakete_veroeffentlichen
}
# apt: alles in einer Arbeitskopie; das lokale Abbild (Vergleichsstand für die nächste Freigabe) wird erst ersetzt,
# wenn der Server genau diese Fassung ausliefert.
apt_abbild_uebernehmen() {
  local w=$OUT/apt-arbeit
  [ -f "$w/dists/stable/InRelease" ] || return 0
  [ "$(curl -fsSL -m 15 "$APT_URL/dists/stable/InRelease" | shasum -a 256 | cut -d' ' -f1)" = "$(sha256 "$w/dists/stable/InRelease")" ] || return 0
  cmp -s "$w/dists/stable/InRelease" "$APT_REPO/dists/stable/InRelease" && return 0
  [ -d "$OUT/apt-vorher" ] || cp -a "$APT_REPO" "$OUT/apt-vorher"
  rsync -a --checksum --delete "$w/" "$APT_REPO/"   # --checksum: gleiche Größe und Sekunde hieße sonst „unverändert“
  say "lokales apt-Abbild = ausgelieferter Stand ($APT_REPO)"
}
schritt_apt() {
  local w=$OUT/apt-arbeit
  [ -d "$OUT/apt-vorher" ] || cp -a "$APT_REPO" "$OUT/apt-vorher"
  rm -rf "$w"; cp -a "$APT_REPO" "$w"
  install -m 0644 scripts/release/apt-index.html "$w/index.html"
  packaging/deb/paketquelle.sh --repo "$w" --channel stable --gnupg "$APT_GNUPG" \
    "$OUT/deb/dvhub_${VERSION}_arm64.deb" "$OUT/deb/dvhub_${VERSION}_amd64.deb"
  packaging/deb/veroeffentlichen.sh --repo "$w" --keyring "$APT_KEYRING" --ziel "$APT_ZIEL"
  apt_abbild_uebernehmen
}
# Container-Lauf zum Release-Commit: Tag-Push oder von Hand wiederholt (workflow_dispatch auf den Tag); der jüngste zählt.
container_lauf() { # → "id status conclusion" oder leer
  gh run list -R "$GH_REPO" --workflow container.yml --limit 50 --json databaseId,headSha,headBranch,event,status,conclusion,createdAt \
    --jq "map(select(.headSha == \"$REL_SHA\" and .headBranch == \"$TAG\" and (.event == \"push\" or .event == \"workflow_dispatch\"))) | sort_by(.createdAt) | last | select(. != null) | \"\(.databaseId) \(.status) \(.conclusion)\""
}
schritt_docker() {
  local l="" id st co _
  for _ in $(seq 1 30); do l=$(container_lauf); [ -n "$l" ] && break; sleep 10; done
  [ -n "$l" ] || die "kein Container-Lauf für $TAG gefunden (Actions → Container)"
  read -r id st co <<<"$l"
  if [ "$st" = completed ] && [ "$co" != success ]; then
    die "jüngster Container-Lauf $id ist $co: https://github.com/$GH_REPO/actions/runs/$id — wiederholen mit „gh workflow run container.yml -R $GH_REPO --ref $TAG“, dann dieses Skript erneut"
  fi
  say "Warte auf den Container-Lauf $id (Tests, Bau amd64/arm64, Docker Hub; rund 1–2 h)"
  gh run watch "$id" -R "$GH_REPO" --exit-status --interval 60 >/dev/null || die "Container-Lauf $id rot: https://github.com/$GH_REPO/actions/runs/$id"
}

# ---------------------------------------------------------------------------------------------------------------
# 10. Forgejo, 11. Nachprüfen
# ---------------------------------------------------------------------------------------------------------------
schritt_forgejo() {
  git fetch -q origin main "$BRANCH"
  git push forgejo "origin/main:refs/heads/main"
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
  # apt: signiertes InRelease, je Architektur die Version und die Datei; lokales Abbild = ausgeliefert.
  if curl -fsSL -m 30 -o "$t/InRelease" "$APT_URL/dists/stable/InRelease" && gpgv --keyring "$APT_KEYRING" "$t/InRelease" >/dev/null 2>&1; then
    echo "  ok     apt stable InRelease signiert"; else nicht "apt stable InRelease"; fi
  cmp -s "$t/InRelease" "$APT_REPO/dists/stable/InRelease" && echo "  ok     lokales apt-Abbild = ausgelieferter Stand" || nicht "lokales apt-Abbild ≠ $APT_URL"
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
  [ "$(git ls-remote origin "refs/tags/$TAG^{}" | cut -f1)" = "$REL_SHA" ] && git merge-base --is-ancestor "$REL_SHA" origin/main \
    && echo "  ok     $TAG auf origin, in main" || nicht "$TAG/main auf origin"
  [ "$(git ls-remote forgejo refs/heads/main | cut -f1)" = "$(git rev-parse origin/main)" ] && echo "  ok     Forgejo main = GitHub main" || nicht "Forgejo main"
  gh release view "$TAG" -R "$GH_REPO" --json assets --jq '.assets | length' >/dev/null 2>&1 && echo "  ok     GitHub-Release $TAG" || nicht "GitHub-Release $TAG"
  rm -rf "$t"
  [ "$fehler" = 0 ] || die "Nachprüfung: $fehler Fehler"
}

# ---------------------------------------------------------------------------------------------------------------
plan() {
  cat <<PLAN
Plan mit --los (Ausgaben in $OUT, Protokoll $OUT/freigabe.log); erledigte Schritte (oben) werden übersprungen:
   2 version     Commit „release: DVhub $VERSION“ (Cargo.toml, Cargo.lock, CHANGELOG-Datum)
   3 bauen       packaging/build-release.sh --channel stable --arch arm64,amd64,armhf (1Password ×3)
                 docker/energylink/build.sh arm64 + amd64 → packaging/deb/build-deb.sh --channel stable --arch arm64,amd64
   4 push        Release-Commit → origin $BRANCH; gh pr checks $PR --watch
   5 merge       PR #$PR → main (Merge-Commit, sha-gebunden)
   6 tag         $TAG → origin (startet container.yml)
   7 pakete      alter Index (signiert) → $OUT/index-vorher; publish-release.sh: GitHub-Release $TAG + channels/index-stable.json (1Password ×1)
   8 apt         Arbeitskopie $OUT/apt-arbeit: paketquelle.sh --channel stable → veroeffentlichen.sh --ziel $APT_ZIEL → lokales Abbild ersetzen
   9 docker      gh run watch (container.yml, jüngster Lauf zu $TAG): $HUB_REPO:$VERSION, :$MINOR, :latest (amd64, arm64)
  10 forgejo     main, $TAG, $BRANCH → forgejo
  11 nachpruefen Index + Pakete + Signaturen, apt InRelease/Packages, Docker-Tags, Git
PLAN
}

# Beim Einbinden (scripts/release/test/freigabe.sh) nur die Funktionen laden.
if [ "${BASH_SOURCE[0]}" != "$0" ]; then return 0; fi

if [ "$LOS" != 1 ]; then
  schritt_pruefen
  if offen version; then version_vorschau; fi
  plan
  say "Trockenlauf beendet — nichts verändert. Freigabe: bash scripts/release/freigabe-1.1.sh --los"
  [ "$HINDERNISSE" = 0 ]; exit $?
fi

mkdir -p "$OUT"
exec > >(tee -a "$OUT/freigabe.log") 2>&1
say "Freigabe DVhub $VERSION beginnt $(date '+%F %T')"
schritt_pruefen
for s in "${SCHRITTE[@]}"; do
  rel_sha_bestimmen
  if t=$("ist_$s"); then rc=0; else rc=$?; fi
  case $rc in
    0) say "Schritt $s schon erledigt — $t"
       if [ "$s" = apt ]; then apt_abbild_uebernehmen; fi
       continue ;;
    1) ;;
    *) die "Schritt $s: Widerspruch — $t" ;;
  esac
  say "=== Schritt $s ($t)"
  "schritt_$s"
  protokoll "$s ausgeführt"
  [ "$s" = nachpruefen ] && break
  # Danach muss der Stand draußen „erledigt“ sein (kurz nachfassen, falls GitHub noch nachzieht).
  rel_sha_bestimmen
  for _ in 1 2 3 4 5 6; do if t=$("ist_$s"); then rc=0; break; else rc=$?; [ "$rc" = 1 ] || break; sleep 10; fi; done
  [ "$rc" = 0 ] || die "nach Schritt $s ist der Stand nicht erledigt: $t"
  say "Schritt $s fertig — $t"
done
say "DVhub $VERSION ist freigegeben: Docker, apt stable, Kanal-Index stable, GitHub-Release $TAG."
