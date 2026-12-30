#!/usr/bin/env bash
# freigabe-1.1.sh — gibt DVhub 1.1.x (Rust) auf allen Wegen frei: erst alles lokal, dann die Außenschritte strikt
# nacheinander, Abbruch beim ersten Fehler. Kein automatisches Fortsetzen.
#
#   scripts/release/freigabe-1.1.sh                Trockenlauf (Standard): prüft nur lesend, zeigt den Plan
#   scripts/release/freigabe-1.1.sh --los          Freigabe ausführen
#   scripts/release/freigabe-1.1.sh --nachpruefen --out DIR   nur die Schlussprüfung (lesend, z. B. nach einer Wiederherstellung von Hand)
#   Optionen: --version X.Y.Z (Vorgabe: Cargo-Version ohne -dev)  --pr N (48)  --out DIR  --repo DIR
#
# Aufrufen im Arbeitsordner mit ausgechecktem release/1.1 (sauber, gleich origin/release/1.1).
#   Vorprüfung  Werkzeuge, Schlüssel, Bau-VM, Zugänge — und ALLES draußen noch im Ausgangszustand: Tag fehlt (lokal,
#               origin, Forgejo), kein GitHub-Release, PR offen auf genau diesem Commit, Kanal-Index (gültig signiert)
#               ohne X.Y.Z, apt stable ohne X.Y.Z, Docker Hub und GHCR ohne :X.Y.Z, kein Container-Lauf zum Tag.
#               Sonst Abbruch, nichts verändert.
#   Lokal (ohne Außenwirkung; bricht hier etwas ab, ist nichts veröffentlicht):
#     version      Cargo.toml/Cargo.lock X.Y.Z-dev → X.Y.Z, CHANGELOG-Datum; Commit „release: DVhub X.Y.Z“
#     bauen        Release-Pakete arm64/amd64/armhf (stable, 1Password je Paket), .deb arm64/amd64; geprüft
#   Außen: push, rust-ci am PR abwarten. Danach, unmittelbar vor der Veröffentlichung (lokal):
#     index        alter index-stable.json + .sig nach <out>/index-vorher (Signatur geprüft); neuer Index als
#                  Trockenlauf von publish-release.sh (1Password einmal), geprüft: signiert, latest, Versionen nach
#                  der Behalte-Regel von publish-release.sh (neueste zehn)
#     apt-staging  Kopie des apt-Abbilds nach <out>/apt-arbeit, dort stable signiert und geprüft; Prüfsummen von live
#                  InRelease (dev, stable) gemerkt
#     Danach noch einmal: draußen alles im Ausgangszustand.
#   Außen, strikt nacheinander (pakete/apt vergleichen vorher Live-Index bzw. live InRelease mit dem Gemerkten):
#     merge (PR #N, Merge-Commit, sha-gebunden) → tag (annotiert, startet container.yml) → pakete
#     (GitHub-Release + Kanal-Index, 1Password einmal) → apt (Upload aus <out>/apt-arbeit, danach lokales Abbild)
#     → docker (Container-Lauf abwarten) → forgejo (main, Tag, release/1.1) → nachpruefen (alles, vollständig)
#   Abbruch (in jeder Phase): sofort Stopp. Der Bericht nennt Schritt und Fehlermeldung und gibt rohe Messwerte
#   aus (lokal, Git, PR, Tag, Release, Index + Signatur neben der Sicherung, apt, Docker, Lauf) — keine Befehle.
#   STOPP – Wiederherstellung von Hand (Claude/Christin), nicht blind fortsetzen.
#
# Immer nur ein Release gleichzeitig; ältere Tags nicht neu anstoßen (container.yml setzt :X.Y/:latest nach dem
# höchsten Tag, ohne Abgleich zwischen gleichzeitigen Läufen).
#
# Zurück (nur falls nötig, von Hand): apt — auf dem Server /root/dvhub-apt/www/aktuell auf den vorigen r-* setzen;
# Kanal-Index — alten index-stable.json(.sig) aus <out>/index-vorher hochladen; Docker — :latest per
# „docker buildx imagetools create -t …:latest …:<vorige Version>“.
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
MODUS=trocken
while [ $# -gt 0 ]; do case "$1" in
  --los) MODUS=los; shift ;;
  --dry-run|--trocken) MODUS=trocken; shift ;;
  --nachpruefen) MODUS=nachpruefen; shift ;;
  --version) VERSION=$2; shift 2 ;;
  --pr) PR=$2; shift 2 ;;
  --out) OUT=$2; shift 2 ;;
  --repo) REPO=$(git -C "$2" rev-parse --show-toplevel); shift 2 ;;
  -h|--help) sed -n '2,/^# shellcheck/p' "$0"; exit 0 ;;
  *) echo "freigabe: unbekannte Option $1 (--help)" >&2; exit 2 ;;
esac; done
cd "$REPO"

CARGO_NOW=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
VERSION=${VERSION:-${CARGO_NOW%-dev}}
[[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "freigabe: Version $VERSION ist kein X.Y.Z" >&2; exit 2; }
MINOR=${VERSION%.*}
TAG=v$VERSION
# Je Lauf ein neuer Ordner: Sicherung, Bau und Staging gehören genau zu diesem Versuch.
OUT=${OUT:-$HOME/Projects/dvhub-release-out/freigabe-$VERSION-$(date +%Y%m%d-%H%M%S)}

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
HUB=docker.io/bikinibottomcapital/dvhub
GHCR=ghcr.io/chloepriceless/dvhub
NODE_REF=$(sed -n 's/^ref=//p' testdata/vectors/PIN.txt)
BUILD_JOBS=${CARGO_BUILD_JOBS:-8}

say() { printf '\033[1;36m[freigabe]\033[0m %s\n' "$*"; }
FEHLER=""
die() { FEHLER=$*; printf '\033[1;31m[freigabe] ABBRUCH:\033[0m %s\n' "$*" >&2; exit 1; }
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
# Wegwerf-Ordner für alles Vorläufige (auch im Trockenlauf der einzige Schreibort).
WEG=$(mktemp -d "${TMPDIR:-/tmp}/dvhub-freigabe.XXXXXX") || { echo "freigabe: mktemp gescheitert" >&2; exit 1; }

# Vertrauensanker: genau die Datei, die build-release.sh ins Paket legt (release-keys/allowed_signers am Node-Pin).
ANKER=$WEG/allowed_signers
anker_laden() { git show "$NODE_REF:release-keys/allowed_signers" > "$ANKER" 2>/dev/null || : > "$ANKER"; }
anker_laden

# GitHub-Zugang wie ghx (gh ist nicht eingeloggt); nie ausgeben.
GH_TOKEN=${GH_TOKEN:-$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p')}
export GH_TOKEN

# ---------------------------------------------------------------------------------------------------------------
# Vorprüfung (nur lesend). Jede Prüfung: Text, dann Befehl; im Trockenlauf alle, mit --los bricht ein Hindernis ab.
# ---------------------------------------------------------------------------------------------------------------
HINDERNISSE=0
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
  local o; o=$(git ls-remote origin "refs/heads/$BRANCH" 2>/dev/null | cut -f1)   # ls-remote: schreibt nichts
  [ -n "$o" ] || { echo "origin/$BRANCH nicht lesbar"; return 1; }
  [ "$(git rev-parse HEAD)" = "$o" ] || { echo "HEAD $(git rev-parse --short HEAD) ≠ origin/$BRANCH ${o:0:8}"; return 1; }
  echo "$(git rev-parse --short HEAD) = origin/$BRANCH"
}
p_cargo() {
  [ "$CARGO_NOW" = "$VERSION-dev" ] || { echo "Cargo $CARGO_NOW, erwartet $VERSION-dev"; return 1; }
  # Fremde Pakete mit genau X.Y.Z-dev würden beim Setzen mitgeändert.
  local fremd; fremd=$(awk -v v="version = \"$VERSION-dev\"" '/^name = /{n=$3} $0==v && n !~ /^"dvhub/ {printf "%s ", n}' Cargo.lock)
  [ -z "$fremd" ] || { echo "Cargo.lock: fremde Pakete mit $VERSION-dev: $fremd"; return 1; }
  echo "$CARGO_NOW"
}
p_changelog() {
  local n; n=$(awk -v v="$VERSION" 'index($0, "## [" v "] - ") == 1 {f=1; next} /^## \[/ {if (f) exit} f' CHANGELOG.md | wc -c | tr -d ' ')
  grep -q "^## \[$VERSION\] - UNVERÖFFENTLICHT$" CHANGELOG.md || { echo "kein Abschnitt „## [$VERSION] - UNVERÖFFENTLICHT“"; return 1; }
  [ "$n" -lt 120000 ] || { echo "Abschnitt $n Zeichen (GitHub-Release höchstens 125 000)"; return 1; }
  echo "$n Zeichen"
}
p_workflows() {
  grep -q "tags: \['v\[0-9\]+" .github/workflows/container.yml || { echo "container.yml ohne Tag-Auslöser"; return 1; }
  grep -q 'Cargo.toml' .github/workflows/container.yml || { echo "container.yml prüft nicht die Cargo-Version"; return 1; }
  grep -q '^  workflow_call:' .github/workflows/rust-ci.yml || { echo "rust-ci.yml ohne workflow_call"; return 1; }
}
p_secret() {
  local s; s=$(gh api "repos/$GH_REPO/actions/secrets" --jq '.secrets[].name' 2>/dev/null) || { echo "Secret-Liste nicht lesbar (Rechte)"; return 1; }
  grep -qxE 'BIKINIBOTTOMCAPITAL|DOCKERHUB_TOKEN' <<<"$s" || { echo "Docker-Hub-Token fehlt als Secret"; return 1; }
  echo "Docker-Hub-Token als Secret hinterlegt"
}
p_schluessel() {
  [ -f "$RELKEY.pub" ] || { echo "$RELKEY.pub fehlt"; return 1; }
  local pub; pub=$(awk '{print $2}' "$RELKEY.pub")
  grep -qF 'namespaces="dvhub-release,dvhub-release-index"' <<<"$(grep -v '^#' "$ANKER" | grep -F "$pub")" \
    || { echo "Release-Schlüssel nicht in release-keys/allowed_signers am Node-Pin ${NODE_REF:0:8} (Boxen übernähmen fremdes Vertrauen)"; return 1; }
  [ -S "$OP_SOCK" ] || { echo "1Password-SSH-Agent läuft nicht"; return 1; }
  grep -qF "$pub" <<<"$(SSH_AUTH_SOCK=$OP_SOCK ssh-add -L 2>/dev/null || true)" || { echo "Release-Schlüssel nicht im 1Password-Agenten"; return 1; }
  echo "$(ssh-keygen -lf "$RELKEY.pub" | awk '{print $2}') im 1Password-Agenten"
}
p_apt_zugang() {
  [ -d "$APT_REPO/dists" ] || { echo "Abbild $APT_REPO fehlt"; return 1; }
  local c
  for c in dev stable; do
    [ "$(curl -fsSL -m 15 "$APT_URL/dists/$c/InRelease" | shasum -a 256 | cut -d' ' -f1)" = "$(sha256 "$APT_REPO/dists/$c/InRelease")" ] \
      || { echo "lokales Abbild ($c) weicht von $APT_URL ab"; return 1; }
  done
  cmp -s "$APT_KEYRING" "$APT_REPO/dvhub-archive-keyring.gpg" || { echo "Schlüsselbund im Abbild ≠ $APT_KEYRING"; return 1; }
  # Nur lesend (gpg im Schlüsselordner legte Agent-Sockets und Sperrdateien an): ein Schlüssel im Schlüsselbund,
  # der private Teil liegt als Datei im Schlüsselordner.
  mkdir -p "$WEG/gpg"
  [ "$(GNUPGHOME=$WEG/gpg gpg --no-autostart --batch --show-keys --with-colons "$APT_KEYRING" 2>/dev/null | grep -c '^pub')" = 1 ] \
    && compgen -G "$APT_GNUPG/private-keys-v1.d/*.key" >/dev/null \
    || { echo "apt-Signaturschlüssel fehlt in $APT_GNUPG (aus 1Password zurückholen)"; return 1; }
  local a; a=$(ssh -o BatchMode=yes -o ConnectTimeout=10 "$APT_ZIEL" 'readlink /root/dvhub-apt/www/aktuell' 2>/dev/null) \
    || { echo "SSH $APT_ZIEL gescheitert (Schlüssel, Netz)"; return 1; }
  echo "Abbild = live, Server aktuell → $a"
}
p_bau() {
  docker info >/dev/null 2>&1 || { echo "Docker $DOCKER_HOST nicht erreichbar (colima start rs-build)"; return 1; }
  docker image inspect "${BUILDER:-dvhub-rs-builder:m1}" >/dev/null 2>&1 || { echo "Bau-Image dvhub-rs-builder:m1 fehlt"; return 1; }
  [ -d "${GOMODCACHE_HOST:-$HOME/.worktrees/.dvhub-go-cache}/pkg/mod" ] || { echo "Go-Modulcache fehlt"; return 1; }
  git cat-file -e "$NODE_REF^{commit}" 2>/dev/null || { echo "Node-Pin $NODE_REF fehlt im Repo (git fetch origin main)"; return 1; }
  [ "$(docker run --rm --platform linux/amd64 alpine:3.23 uname -m 2>/dev/null)" = x86_64 ] || { echo "kein amd64 in der Bau-VM (binfmt)"; return 1; }
  local frei; frei=$(docker run --rm alpine:3.23 df -Pk / 2>/dev/null | awk 'NR==2 {print int($4/1048576)}')
  [ "${frei:-0}" -ge 15 ] || { echo "Bau-VM nur ${frei:-?} GB frei (≥ 15 GB nötig)"; return 1; }
  echo "rs-build bereit (${frei} GB frei), Node-Pin ${NODE_REF:0:8}"
}

# Ausgangszustand draußen (a_*): nichts von X.Y.Z ist veröffentlicht, der PR wartet auf genau diesen Stand.
gh_fehlt() { # <api-pfad> → 0 nur bei HTTP 404; 1, wenn es ihn gibt; 2 bei jedem anderen Fehler
  local err; if err=$(gh api "$1" 2>&1 >/dev/null); then return 1; fi
  grep -q 'HTTP 404' <<<"$err" && return 0
  return 2
}
a_tag() {
  git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && { echo "$TAG gibt es lokal"; return 1; }
  local r g
  r=$(git ls-remote origin "refs/tags/$TAG" 2>/dev/null) || { echo "origin nicht abfragbar"; return 1; }
  [ -z "$r" ] || { echo "$TAG gibt es auf origin"; return 1; }
  r=$(git ls-remote forgejo "refs/tags/$TAG" 2>/dev/null) || { echo "Forgejo nicht abfragbar"; return 1; }
  [ -z "$r" ] || { echo "$TAG gibt es auf Forgejo"; return 1; }
  if gh_fehlt "repos/$GH_REPO/releases/tags/$TAG"; then g=0; else g=$?; fi
  [ "$g" = 0 ] || { [ "$g" = 1 ] && echo "GitHub-Release $TAG gibt es" || echo "GitHub-Release $TAG nicht abfragbar"; return 1; }
  echo "$TAG frei (lokal, origin, Forgejo, GitHub-Release)"
}
a_pr() {
  [ -n "$GH_TOKEN" ] || { echo "kein Token im git-Credential-Speicher"; return 1; }
  local pr; pr=$(gh api "repos/$GH_REPO/pulls/$PR" --jq '[.state, .merged, .base.ref, .head.ref, .head.sha, .draft, (.mergeable_state // "")] | @tsv' 2>/dev/null) \
    || { echo "PR #$PR nicht lesbar"; return 1; }
  local st mg base head hs dr ms; IFS=$'\t' read -r st mg base head hs dr ms <<<"$pr"
  [ "$st" = open ] && [ "$mg" = false ] && [ "$base" = main ] && [ "$head" = "$BRANCH" ] || { echo "PR #$PR: $st, $head → $base"; return 1; }
  [ "$hs" = "${PR_SOLL:-$(git rev-parse HEAD)}" ] || { echo "PR #$PR zeigt auf ${hs:0:8}, nicht auf diesen Stand"; return 1; }
  [ "$dr" = false ] || { echo "PR #$PR ist noch ein Entwurf"; return 1; }
  [ "$ms" != dirty ] || { echo "PR #$PR hat Konflikte"; return 1; }
  [ "$(gh api "repos/$GH_REPO" --jq .allow_merge_commit)" = true ] || { echo "Merge-Commits im Repo nicht erlaubt"; return 1; }
  echo "PR #$PR offen auf ${hs:0:8} ($ms)"
}
a_index() {
  curl -fsSL -m 30 -o "$WEG/a-index.json" "$GH_DL/channels/index-stable.json" \
    && curl -fsSL -m 30 -o "$WEG/a-index.json.sig" "$GH_DL/channels/index-stable.json.sig" || { echo "index-stable.json(.sig) nicht ladbar"; return 1; }
  ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release-index -s "$WEG/a-index.json.sig" < "$WEG/a-index.json" >/dev/null 2>&1 \
    || { echo "index-stable.json: Signatur ungültig"; return 1; }
  [ "$(jq --arg v "$VERSION" '[.releases[] | select(.version == $v)] | length' "$WEG/a-index.json")" = 0 ] \
    || { echo "index-stable.json nennt $VERSION schon"; return 1; }
  echo "gültig signiert, latest $(jq -r .latest "$WEG/a-index.json"), ohne $VERSION"
}
a_apt() {
  local a p
  for a in arm64 amd64; do
    p=$(curl -fsSL -m 30 "$APT_URL/dists/stable/main/binary-$a/Packages") || { echo "apt stable $a nicht lesbar"; return 1; }
    ! awk -v v="$VERSION" '/^Package: /{d=($2=="dvhub")} /^Version: /{if (d && $2==v) f=1} END{exit !f}' <<<"$p" \
      || { echo "apt stable $a nennt dvhub $VERSION schon"; return 1; }
  done
  echo "apt stable ohne $VERSION"
}
image_fehlt() { # <ref> → 0, wenn es das Image nicht gibt; 1, wenn es da ist; 2, wenn nicht lesbar
  local out; if out=$(docker buildx imagetools inspect "$1" 2>&1); then return 1; fi
  grep -qiE 'not found|manifest unknown' <<<"$out" && return 0
  return 2
}
a_docker() {
  local r rc
  for r in "$HUB:$VERSION" "$GHCR:$VERSION"; do
    if image_fehlt "$r"; then continue; else rc=$?; fi
    [ "$rc" = 1 ] && { echo "$r gibt es schon"; return 1; }
    echo "$r nicht lesbar"; return 1
  done
  local n; n=$(gh run list -R "$GH_REPO" --workflow container.yml --limit 50 --json headBranch --jq "map(select(.headBranch == \"$TAG\")) | length" 2>/dev/null) \
    || { echo "Container-Läufe nicht lesbar"; return 1; }
  [ "$n" = 0 ] || { echo "$n Container-Lauf/Läufe zu $TAG gibt es schon"; return 1; }
  echo "Hub und GHCR ohne :$VERSION, kein Container-Lauf zu $TAG"
}
p_forgejo() { git ls-remote --exit-code forgejo refs/heads/main >/dev/null 2>&1 || { echo "Forgejo nicht erreichbar"; return 1; }; echo "erreichbar"; }

aussen_im_ausgangszustand() {
  pruefe "Tag $TAG"                      a_tag
  pruefe "PR #$PR"                       a_pr
  pruefe "Kanal-Index stable"            a_index
  pruefe "apt stable"                    a_apt
  pruefe "Docker Hub, GHCR, Container-Lauf" a_docker
}
schritt_pruefen() {
  say "Vorprüfung ($MODUS, DVhub $VERSION, Repo $REPO)"
  echo "  Voraussetzungen:"
  pruefe "Werkzeuge"                      p_werkzeuge
  pruefe "Zweig $BRANCH = origin"         p_zweig
  pruefe "Cargo-Version"                  p_cargo
  pruefe "CHANGELOG-Abschnitt $VERSION"   p_changelog
  pruefe "Workflows für 1.1"              p_workflows
  pruefe "Docker-Hub-Secret"              p_secret
  pruefe "Release-Schlüssel (1Password)"  p_schluessel
  pruefe "apt-Quelle (Abbild, Schlüssel, Server)" p_apt_zugang
  pruefe "Bau-VM rs-build"                p_bau
  pruefe "Forgejo"                        p_forgejo
  echo "  Draußen im Ausgangszustand:"
  aussen_im_ausgangszustand
  if [ "$HINDERNISSE" -gt 0 ]; then
    [ "$MODUS" = los ] && die "$HINDERNISSE Hindernis(se) — nichts verändert"
    say "Trockenlauf: $HINDERNISSE Hindernis(se) (FEHLT oben)"
  fi
  return 0
}

# ---------------------------------------------------------------------------------------------------------------
# Lokal: version, bauen, index, apt-staging
# ---------------------------------------------------------------------------------------------------------------
version_anwenden() { # <ordner mit Cargo.toml, Cargo.lock, CHANGELOG.md>
  python3 -I - "$1" "$VERSION" "$(TZ=Europe/Berlin date +%F)" <<'PY'
import sys, os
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
  local t=$WEG/vorschau; mkdir -p "$t/a"; cp Cargo.toml Cargo.lock CHANGELOG.md "$t/"; cp Cargo.toml Cargo.lock CHANGELOG.md "$t/a/"
  if [ "$CARGO_NOW" = "$VERSION-dev" ] && version_anwenden "$t"; then
    say "Schritt version (Vorschau): $(diff "$t/a/Cargo.toml" "$t/Cargo.toml" | grep -c '^>') Zeile Cargo.toml, $(diff "$t/a/Cargo.lock" "$t/Cargo.lock" | grep -c '^>') Zeilen Cargo.lock, CHANGELOG: $(grep -m1 "^## \[$VERSION\]" "$t/CHANGELOG.md")"
  else say "Schritt version (Vorschau): nicht anwendbar (Cargo $CARGO_NOW)"; fi
}
schritt_version() {
  version_anwenden "$REPO"
  git add Cargo.toml Cargo.lock CHANGELOG.md
  git commit -q -m "release: DVhub $VERSION" -m "Cargo-Version $VERSION (vorher $VERSION-dev), CHANGELOG-Abschnitt [$VERSION] datiert. Erstellt von scripts/release/freigabe-1.1.sh."
  REL_SHA=$(git rev-parse HEAD)
  say "Release-Commit ${REL_SHA:0:8}"
}
# 1Password: Kopie der .pub unter beiden Namen (KEY und KEY.pub, 0600); ssh-keygen -Y sign -f nimmt damit den
# privaten Teil aus dem Agenten, eine private Schlüsseldatei ist nicht nötig (wie bridge-release.sh).
agent_schluessel() {
  install -m 0600 "$RELKEY.pub" "$OUT/signkey" && install -m 0600 "$RELKEY.pub" "$OUT/signkey.pub"
  echo "$OUT/signkey"
}
schritt_bauen() {
  local key a f; key=$(agent_schluessel)
  say "Release-Pakete (1Password fragt EINMAL für alle Pakete)"
  SSH_AUTH_SOCK=$OP_SOCK NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS \
    packaging/build-release.sh --channel stable --arch arm64,amd64,armhf --out "$OUT/pakete" --key "$key"
  for a in arm64 amd64 armhf; do
    f=$OUT/pakete/dvhub-$VERSION-$a.tar.gz
    ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release -s "$f.sig" < "$f" >/dev/null || die "Signatur $f"
    jq -e --arg v "$VERSION" --arg s "$REL_SHA" --arg a "$a" --arg t "$TAG" \
      '.version == $v and .channel == "stable" and .tag == $t and .git_sha == $s and .arch == $a and .runtime == "rust"' \
      "$OUT/pakete/dvhub-$VERSION-$a.manifest.json" >/dev/null || die "Manifest $a passt nicht"
    [ "$(jq -r --arg a "$a" '.artifacts[$a].sha256' "$OUT/pakete/release.json")" = "$(sha256 "$f")" ] || die "release.json: Prüfsumme $a"
  done
  say "Images für die .deb (arm64, amd64; amd64 unter Emulation, dauert)"
  NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS PLATFORMS=linux/arm64 docker/energylink/build.sh
  NODE_REPO=$REPO CARGO_BUILD_JOBS=$BUILD_JOBS PLATFORMS=linux/amd64 docker/energylink/build.sh
  packaging/deb/build-deb.sh --channel stable --arch arm64,amd64 --out "$OUT/deb"
  for a in arm64 amd64; do [ -s "$OUT/deb/dvhub_${VERSION}_$a.deb" ] || die "dvhub_${VERSION}_$a.deb fehlt"; done
}
# Sicherung des Live-Index (nur ein gültig signiertes Paar) und der neue Index als Trockenlauf von publish-release.sh.
schritt_index() {
  local v=$OUT/index-vorher p=$OUT/index-probe
  mkdir -p "$v" "$p/channels"
  curl -fsSL -m 30 -o "$v/index-stable.json" "$GH_DL/channels/index-stable.json" \
    && curl -fsSL -m 30 -o "$v/index-stable.json.sig" "$GH_DL/channels/index-stable.json.sig" || die "alter Index nicht ladbar"
  ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release-index -s "$v/index-stable.json.sig" < "$v/index-stable.json" >/dev/null \
    || die "alter Index: Signatur ungültig — keine brauchbare Sicherung"
  say "alter Index gesichert: $v (latest $(jq -r .latest "$v/index-stable.json"))"
  cp "$v/index-stable.json" "$v/index-stable.json.sig" "$p/channels/"
  say "neuer Index, vorab signiert (1Password fragt einmal; danach keine Rückfrage mehr)"
  pakete_veroeffentlichen --dry-run --dest "$p"
  ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release-index -s "$p/channels/index-stable.json.sig" < "$p/channels/index-stable.json" >/dev/null \
    || die "neuer Index (Probe): Signatur ungültig"
  [ "$(jq -r .latest "$p/channels/index-stable.json")" = "$VERSION" ] || die "neuer Index (Probe): latest ist nicht $VERSION"
  # Erwartet nach der Regel von publish-release.sh (mergeIndex, KEEP=10 für stable): alte Versionen + diese,
  # neueste zuerst, die ersten zehn.
  local soll ist
  soll=$({ jq -r '.releases[].version' "$v/index-stable.json"; echo "$VERSION"; } | sort -u -V -r | awk 'NR <= 10' | tr '\n' ' ')
  ist=$(jq -r '.releases[].version' "$p/channels/index-stable.json" | tr '\n' ' ')
  [ "$ist" = "$soll" ] || die "neuer Index (Probe): Versionen „$ist“, erwartet „$soll“"
}
# Direkt vor der Veröffentlichung: der Live-Index ist noch genau das gesicherte Paar.
index_unveraendert() {
  curl -fsSL -m 30 -o "$WEG/jetzt.json" "$GH_DL/channels/index-stable.json" \
    && curl -fsSL -m 30 -o "$WEG/jetzt.json.sig" "$GH_DL/channels/index-stable.json.sig" || die "Live-Index nicht ladbar"
  cmp -s "$WEG/jetzt.json" "$OUT/index-vorher/index-stable.json" && cmp -s "$WEG/jetzt.json.sig" "$OUT/index-vorher/index-stable.json.sig" \
    || die "Live-Index hat sich seit der Sicherung geändert — nichts veröffentlicht"
}
# shellcheck disable=SC2120  # ohne Argumente = echte Veröffentlichung
pakete_veroeffentlichen() { # [weitere Argumente für publish-release.sh, z. B. --dry-run --dest DIR]
  local key; key=$(agent_schluessel)
  PATH=$NODE22:$PATH SSH_AUTH_SOCK=$OP_SOCK bash scripts/release/publish-release.sh "$OUT/pakete" --key "$key" --repo "$REPO" "$@"
}
apt_live() { # Prüfsummen von live InRelease dev + stable
  local c; for c in dev stable; do printf '%s %s\n' "$c" "$(curl -fsSL -m 30 "$APT_URL/dists/$c/InRelease" | shasum -a 256 | cut -d' ' -f1)"; done
}
apt_lokal() { local c; for c in dev stable; do printf '%s %s\n' "$c" "$(sha256 "$APT_REPO/dists/$c/InRelease")"; done; }
schritt_apt_staging() {
  local w=$OUT/apt-arbeit a h
  apt_live > "$OUT/apt-live.sha"
  [ "$(apt_lokal)" = "$(cat "$OUT/apt-live.sha")" ] || die "lokales apt-Abbild ≠ apt.dvhub.de (dev/stable)"
  cp -a "$APT_REPO" "$w"
  install -m 0644 scripts/release/apt-index.html "$w/index.html"
  packaging/deb/paketquelle.sh --repo "$w" --channel stable --gnupg "$APT_GNUPG" \
    "$OUT/deb/dvhub_${VERSION}_arm64.deb" "$OUT/deb/dvhub_${VERSION}_amd64.deb"
  gpgv --keyring "$APT_KEYRING" "$w/dists/stable/InRelease" >/dev/null 2>&1 || die "apt-Staging: InRelease nicht gültig signiert"
  for a in arm64 amd64; do
    h=$(awk -v v="$VERSION" '/^Package: /{d=($2=="dvhub")} /^Version: /{ok=d && ($2==v)} ok && /^SHA256: /{print $2; exit}' "$w/dists/stable/main/binary-$a/Packages")
    [ "$h" = "$(sha256 "$OUT/deb/dvhub_${VERSION}_$a.deb")" ] || die "apt-Staging: $a ohne dvhub $VERSION"
  done
  say "apt-Staging bereit: $w"
}

# ---------------------------------------------------------------------------------------------------------------
# Außen: push, merge, tag, pakete, apt, docker, forgejo
# ---------------------------------------------------------------------------------------------------------------
schritt_push() {
  git push origin "$REL_SHA:refs/heads/$BRANCH"
  local _; for _ in $(seq 1 30); do
    [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .head.sha)" = "$REL_SHA" ] && break; sleep 10
  done
  [ "$(gh api "repos/$GH_REPO/pulls/$PR" --jq .head.sha)" = "$REL_SHA" ] || die "PR #$PR zeigt nicht auf $REL_SHA"
  sleep 30   # bis die Prüfungen angelegt sind
  say "Warte auf die Prüfungen am PR #$PR (rust-ci, rund 30–60 min)"
  gh pr checks "$PR" -R "$GH_REPO" --watch --fail-fast --interval 60 && return 0
  # Einmal neu versuchen (Zufallsfehler wie 21.12.), erst dann abbrechen — vor dem Merge, draußen unverändert.
  # Der Lauf der roten PR-Prüfung selbst (nicht irgendein Lauf zum Commit), nur ein pull_request-Lauf auf REL_SHA.
  # gh pr checks endet mit 1, solange eine Prüfung rot ist — die Ausgabe zählt; leer (auch bei API-Fehler) → Abbruch.
  local lauf; lauf=$(gh pr checks "$PR" -R "$GH_REPO" --json state,link \
    --jq '[.[] | select(.state == "FAILURE") | .link | capture("/runs/(?<id>[0-9]+)/").id] | unique | if length == 1 then .[0] else empty end' || true)
  [ -n "$lauf" ] || die "Prüfungen am PR #$PR nicht grün (nicht genau ein roter Lauf zum Wiederholen)"
  [ "$(gh run view "$lauf" -R "$GH_REPO" --json headSha,event --jq '"\(.headSha) \(.event)"')" = "$REL_SHA pull_request" ] \
    || die "Prüfungen am PR #$PR nicht grün (roter Lauf $lauf gehört nicht zu diesem PR-Stand)"
  say "Prüfungen rot — wiederhole die fehlgeschlagenen Jobs von Lauf $lauf einmal"
  sleep 30   # laufende Jobs zu Ende kommen lassen (--fail-fast)
  gh run watch "$lauf" -R "$GH_REPO" --interval 60 >/dev/null 2>&1 || true
  gh run rerun "$lauf" -R "$GH_REPO" --failed || die "Prüfungen am PR #$PR nicht grün (Wiederholung nicht startbar)"
  sleep 30
  gh run watch "$lauf" -R "$GH_REPO" --exit-status --interval 60 >/dev/null || die "Prüfungen am PR #$PR auch in der Wiederholung nicht grün"
  # Danach noch einmal ALLE Prüfungen am PR, nicht nur den wiederholten Lauf.
  gh pr checks "$PR" -R "$GH_REPO" --watch --fail-fast --interval 60 || die "Prüfungen am PR #$PR nach der Wiederholung nicht alle grün"
}
schritt_merge() {
  # Nur genau dieser Commit (sha), als Merge-Commit: der Release-Commit bleibt unverändert in der Geschichte von main.
  gh api -X PUT "repos/$GH_REPO/pulls/$PR/merge" -f merge_method=merge -f sha="$REL_SHA" \
    -f commit_title="Merge: DVhub $VERSION (Rust) nach main (#$PR)" >/dev/null || die "PR #$PR nicht zusammengeführt"
  git fetch -q origin main
  git merge-base --is-ancestor "$REL_SHA" origin/main || die "Release-Commit nicht in origin/main"
}
schritt_tag() {
  git tag -a "$TAG" -m "DVhub $VERSION" "$REL_SHA"
  git push origin "refs/tags/$TAG"
}
schritt_pakete() {
  index_unveraendert
  say "GitHub-Release $TAG und index-stable.json (Signatur vom Anfang, keine Rückfrage)"
  DVHUB_VORSIGNIERT=$OUT/index-probe/channels DVHUB_VORSIGNIERT_PFLICHT=1 pakete_veroeffentlichen
}
schritt_apt() {
  [ "$(apt_live)" = "$(cat "$OUT/apt-live.sha")" ] || die "apt.dvhub.de hat sich seit dem Staging geändert — nichts hochgeladen"
  [ "$(apt_lokal)" = "$(cat "$OUT/apt-live.sha")" ] || die "lokales apt-Abbild hat sich seit dem Staging geändert — nichts hochgeladen"
  packaging/deb/veroeffentlichen.sh --repo "$OUT/apt-arbeit" --keyring "$APT_KEYRING" --ziel "$APT_ZIEL"
  # Das lokale Abbild erst ersetzen, wenn apt.dvhub.de genau das Staging ausliefert; vorher eine Kopie.
  local c; for c in dev stable; do
    [ "$(curl -fsSL -m 30 "$APT_URL/dists/$c/InRelease" | shasum -a 256 | cut -d' ' -f1)" = "$(sha256 "$OUT/apt-arbeit/dists/$c/InRelease")" ] \
      || die "apt.dvhub.de liefert für $c nicht das Staging aus — lokales Abbild unverändert"
  done
  cp -a "$APT_REPO" "$OUT/apt-vorher"
  rsync -a --checksum --delete "$OUT/apt-arbeit/" "$APT_REPO/"
  diff -rq "$OUT/apt-arbeit" "$APT_REPO" >/dev/null || die "lokales apt-Abbild ≠ $OUT/apt-arbeit"
}
container_lauf() { # → "id status conclusion" des jüngsten Laufs zu Tag und Release-Commit, oder leer
  gh run list -R "$GH_REPO" --workflow container.yml --limit 50 --json databaseId,headSha,headBranch,status,conclusion,createdAt \
    --jq "map(select(.headSha == \"$REL_SHA\" and .headBranch == \"$TAG\")) | sort_by(.createdAt) | last | select(. != null) | \"\(.databaseId) \(.status) \(.conclusion)\""
}
schritt_docker() {
  local l="" id _
  for _ in $(seq 1 30); do l=$(container_lauf); [ -n "$l" ] && break; sleep 10; done
  [ -n "$l" ] || die "kein Container-Lauf für $TAG gefunden"
  id=${l%% *}
  say "Warte auf den Container-Lauf $id (Tests, Bau amd64/arm64, Docker Hub + GHCR; rund 1–2 h)"
  gh run watch "$id" -R "$GH_REPO" --exit-status --interval 60 >/dev/null && return 0
  # Nur bei einem bestätigten Fehlschlag wiederholen (nicht bei Abbruch von Hand oder unklarer API-Antwort).
  [ "$(gh run view "$id" -R "$GH_REPO" --json status,conclusion --jq '"\(.status) \(.conclusion)"')" = "completed failure" ] \
    || die "Container-Lauf $id nicht grün und nicht eindeutig fehlgeschlagen: https://github.com/$GH_REPO/actions/runs/$id"
  say "Container-Lauf $id rot — wiederhole die fehlgeschlagenen Jobs einmal"
  gh run rerun "$id" -R "$GH_REPO" --failed || die "Container-Lauf $id rot, Wiederholung nicht startbar: https://github.com/$GH_REPO/actions/runs/$id"
  sleep 30
  gh run watch "$id" -R "$GH_REPO" --exit-status --interval 60 >/dev/null || die "Container-Lauf $id auch in der Wiederholung rot: https://github.com/$GH_REPO/actions/runs/$id"
}
schritt_forgejo() {
  git fetch -q origin main "$BRANCH"
  git push forgejo "origin/main:refs/heads/main" "refs/tags/$TAG" "origin/$BRANCH:refs/heads/$BRANCH"
}

# Bericht nach einem Abbruch: Schritt, Fehlermeldung, rohe Messwerte — keine Befehle, keine Urteile.
# Jede Messung prüft ihren Rückgabewert; ein Abfragefehler heißt „nicht abfragbar“.
m_wert() { local v; if v=$("$@" 2>/dev/null); then printf '%s' "${v:-leer}"; else printf 'nicht abfragbar'; fi; }
m_sha() { [ -f "$1" ] && sha256 "$1" | cut -c1-12; }   # Prüfsumme einer Datei (fehlt sie: nicht abfragbar)
m_url() { # <url> <datei> → lädt nach <datei>, gibt die Prüfsumme aus
  rm -f "$2"; curl -fsSL -m 30 -o "$2" "$1" && m_sha "$2"
}
m_ls() { local r; r=$(git ls-remote "$1" "$2") || return 1; printf '%s' "${r:-fehlt}" | cut -c1-12; }
m_gh() { if gh_fehlt "$1"; then echo fehlt; else [ $? = 1 ] && echo da || return 1; fi; }
m_image() { if image_fehlt "$1"; then echo fehlt; else [ $? = 1 ] && echo da || return 1; fi; }
m_sig() { # <json> <sig> → ja/nein (beide Dateien müssen geladen sein)
  [ -f "$1" ] && [ -f "$2" ] || return 1
  if ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release-index -s "$2" < "$1" >/dev/null 2>&1; then echo ja; else echo nein; fi
}
m_sauber() { git diff --quiet HEAD -- && echo ja || { [ $? = 1 ] && echo nein; }; }
messen() {
  local c v=$OUT/index-vorher
  echo "  lokal: Zweig $(m_wert git rev-parse --abbrev-ref HEAD), HEAD $(m_wert git rev-parse HEAD), Arbeitsbaum sauber: $(m_wert m_sauber)"
  echo "  Stand vor dem Lauf: ${VORHER:-unbekannt}; Release-Commit: ${REL_SHA:-keiner}"
  echo "  origin/$BRANCH: $(m_wert m_ls origin "refs/heads/$BRANCH"); origin/main: $(m_wert m_ls origin refs/heads/main)"
  echo "  PR #$PR: $(m_wert gh api "repos/$GH_REPO/pulls/$PR" --jq '"\(.state), merged=\(.merged), head \(.head.sha)"')"
  echo "  Tag $TAG: origin $(m_wert m_ls origin "refs/tags/$TAG"), Forgejo $(m_wert m_ls forgejo "refs/tags/$TAG")"
  echo "  GitHub-Release $TAG: $(m_wert m_gh "repos/$GH_REPO/releases/tags/$TAG")"
  echo "  Kanal-Index live:      json $(m_wert m_url "$GH_DL/channels/index-stable.json" "$WEG/m.json"), sig $(m_wert m_url "$GH_DL/channels/index-stable.json.sig" "$WEG/m.json.sig"), Signatur gültig: $(m_wert m_sig "$WEG/m.json" "$WEG/m.json.sig")"
  echo "  Kanal-Index Sicherung: json $(m_wert m_sha "$v/index-stable.json"), sig $(m_wert m_sha "$v/index-stable.json.sig")"
  echo "  Kanal-Index live: latest $(m_wert jq -er .latest "$WEG/m.json"), Versionen $(m_wert jq -er '[.releases[].version] | join(" ")' "$WEG/m.json")"
  for c in dev stable; do
    echo "  apt $c InRelease: live $(m_wert m_url "$APT_URL/dists/$c/InRelease" "$WEG/m-$c"), vor dem Staging $(m_wert awk -v c="$c" '$1 == c {print substr($2, 1, 12); f=1} END {exit !f}' "$OUT/apt-live.sha"), Staging $(m_wert m_sha "$OUT/apt-arbeit/dists/$c/InRelease"), lokal $(m_wert m_sha "$APT_REPO/dists/$c/InRelease")"
  done
  echo "  Docker: $HUB:$VERSION $(m_wert m_image "$HUB:$VERSION"), $GHCR:$VERSION $(m_wert m_image "$GHCR:$VERSION")"
  echo "  Container-Lauf zu $TAG: $(if [ -n "$REL_SHA" ]; then m_wert container_lauf; else echo 'kein Release-Commit'; fi)"
}
PHASE="" AKTUELL="" VORHER="" REL_SHA="" FERTIG=0
bericht() {
  local rc=$?
  set +e   # der Bericht misst nur; ein Messfehler bricht ihn nicht ab
  if [ "$FERTIG" != 1 ] && [ -n "$PHASE" ]; then
    echo
    say "ABBRUCH in Schritt $AKTUELL (Phase $PHASE): ${FEHLER:-Befehl scheiterte mit Rückgabewert $rc (Meldung oben)}"
    say "Gemessen:"
    messen
    say "STOPP – Wiederherstellung von Hand (Claude/Christin), nicht blind fortsetzen. Ordner: $OUT"
  fi
  rm -rf "$WEG"
  return "$rc"
}

# ---------------------------------------------------------------------------------------------------------------
# Nachprüfung: alles, was veröffentlicht wurde, vollständig
# ---------------------------------------------------------------------------------------------------------------
image_digest() { docker buildx imagetools inspect "$1" --format '{{.Manifest.Digest}}' 2>/dev/null; }
image_revs() { docker buildx imagetools inspect "$1" --format '{{json .Image}}' 2>/dev/null \
  | jq -r 'to_entries | map("\(.key)=\(.value.config.Labels["org.opencontainers.image.revision"] // "")") | sort | join(" ")'; }
hoechster_tag() { # <muster> → höchster vX.Y.Z-Tag auf origin, der zum Muster passt; Fehler, wenn nicht ermittelbar
  local r; r=$(git ls-remote --tags origin 'refs/tags/v*') || return 1
  r=$(sed -n 's,.*refs/tags/\(v[0-9]*\.[0-9]*\.[0-9]*\)$,\1,p' <<<"$r" | grep "^$1" | sort -V | tail -n 1)
  [ -n "$r" ] || return 1
  echo "$r"
}
schritt_nachpruefen() {
  local t=$WEG/nach; mkdir -p "$t"; local fehler=0
  nicht() { printf '  FEHLER %s\n' "$*"; fehler=$((fehler + 1)); }
  gut() { printf '  ok     %s\n' "$*"; }
  git fetch -q origin main "$BRANCH"
  # Git: annotierter Tag auf dem Release-Commit, in main; Forgejo gleich.
  local peeled; peeled=$(git ls-remote origin "refs/tags/$TAG^{}" | cut -f1)
  [ -n "$peeled" ] && [ "$peeled" = "$REL_SHA" ] && git merge-base --is-ancestor "$REL_SHA" origin/main \
    && gut "$TAG annotiert auf ${REL_SHA:0:8}, in origin/main" || nicht "$TAG auf origin (annotiert, ${REL_SHA:0:8}, in main)"
  [ "$(git ls-remote forgejo "refs/tags/$TAG^{}" | cut -f1)" = "$REL_SHA" ] && gut "Forgejo $TAG" || nicht "Forgejo $TAG"
  [ "$(git ls-remote forgejo refs/heads/main | cut -f1)" = "$(git rev-parse origin/main)" ] && gut "Forgejo main = GitHub main" || nicht "Forgejo main"
  [ "$(git ls-remote forgejo "refs/heads/$BRANCH" | cut -f1)" = "$(git rev-parse "origin/$BRANCH")" ] && gut "Forgejo $BRANCH = GitHub" || nicht "Forgejo $BRANCH"
  # Kanal-Index: gültig signiert, latest, je Architektur Paket + Signatur + Prüfsumme; GitHub-Release.
  if curl -fsSL -m 30 -o "$t/i.json" "$GH_DL/channels/index-stable.json" && curl -fsSL -m 30 -o "$t/i.json.sig" "$GH_DL/channels/index-stable.json.sig" \
    && ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release-index -s "$t/i.json.sig" < "$t/i.json" >/dev/null 2>&1; then
    gut "index-stable.json gültig signiert"; else nicht "index-stable.json oder Signatur"; : > "$t/i.json"; fi
  [ "$(jq -r .latest "$t/i.json" 2>/dev/null)" = "$VERSION" ] && gut "latest = $VERSION" || nicht "latest ist nicht $VERSION"
  [ "$(jq -r --arg v "$VERSION" '.releases[] | select(.version == $v) | .git_sha' "$t/i.json" 2>/dev/null)" = "$REL_SHA" ] \
    && gut "Index: git_sha = ${REL_SHA:0:8}" || nicht "Index: git_sha ≠ Release-Commit"
  local a f
  for a in arm64 amd64 armhf; do
    f=dvhub-$VERSION-$a.tar.gz
    if curl -fsSL -m 300 -o "$t/$f" "$GH_DL/$TAG/$f" && curl -fsSL -m 30 -o "$t/$f.sig" "$GH_DL/$TAG/$f.sig" \
      && [ "$(sha256 "$t/$f")" = "$(jq -r --arg v "$VERSION" --arg a "$a" '.releases[] | select(.version == $v) | .artifacts[$a].sha256' "$t/i.json")" ] \
      && [ "$(sha256 "$t/$f")" = "$(jq -r --arg a "$a" '.artifacts[$a].sha256' "$OUT/pakete/release.json")" ] \
      && ssh-keygen -Y verify -f "$ANKER" -I dvhub-release -n dvhub-release -s "$t/$f.sig" < "$t/$f" >/dev/null 2>&1; then
      gut "$f (Prüfsumme = Index = dieser Bau, Signatur)"; else nicht "$f: abrufbar, Prüfsumme (Index, dieser Bau), Signatur"; fi
    rm -f "$t/$f"
  done
  # apt: InRelease signiert, Packages passen zu InRelease, Eintrag = lokale .deb, Pool-Datei = Prüfsumme; Abbild = Staging.
  if curl -fsSL -m 30 -o "$t/InRelease" "$APT_URL/dists/stable/InRelease" && gpgv --keyring "$APT_KEYRING" "$t/InRelease" >/dev/null 2>&1; then
    gut "apt stable InRelease signiert"; else nicht "apt stable InRelease"; fi
  for a in arm64 amd64; do
    local fn h
    curl -fsSL -m 30 -o "$t/Packages-$a" "$APT_URL/dists/stable/main/binary-$a/Packages" || : > "$t/Packages-$a"
    grep -q " $(sha256 "$t/Packages-$a") .* main/binary-$a/Packages$" "$t/InRelease" && gut "apt Packages $a passt zu InRelease" || nicht "apt Packages $a ≠ InRelease"
    fn=$(awk -v v="$VERSION" '/^Package: /{d=($2=="dvhub")} /^Version: /{ok=d && ($2==v)} ok && /^Filename: /{print $2; exit}' "$t/Packages-$a")
    h=$(awk -v v="$VERSION" '/^Package: /{d=($2=="dvhub")} /^Version: /{ok=d && ($2==v)} ok && /^SHA256: /{print $2; exit}' "$t/Packages-$a")
    if [ -n "$fn" ] && [ "$h" = "$(sha256 "$OUT/deb/dvhub_${VERSION}_$a.deb")" ] && curl -fsSL -m 600 -o "$t/pool.deb" "$APT_URL/$fn" \
      && [ "$(sha256 "$t/pool.deb")" = "$h" ]; then gut "apt stable $a: $fn (Pool = Packages = lokale .deb)"; else nicht "apt stable $a: dvhub $VERSION"; fi
    rm -f "$t/pool.deb"
  done
  diff -rq "$OUT/apt-arbeit" "$APT_REPO" >/dev/null 2>&1 && gut "lokales apt-Abbild = Staging" || nicht "lokales apt-Abbild ≠ $OUT/apt-arbeit"
  # Docker: Lauf grün; Hub und GHCR :X.Y.Z mit beiden Architekturen auf dem Release-Commit; :X.Y und :latest
  # zeigen darauf, wenn X.Y.Z der höchste Tag (der Reihe) ist.
  local l; l=$(container_lauf)
  [ "${l#* }" = "completed success" ] && gut "Container-Lauf ${l%% *} grün" || nicht "Container-Lauf: ${l:-keiner}"
  local reg d al hl hr
  hl=$(hoechster_tag v) || nicht "höchster Tag auf origin nicht ermittelbar"
  hr=$(hoechster_tag "v$MINOR.") || nicht "höchster $MINOR.x-Tag auf origin nicht ermittelbar"
  for reg in "$HUB" "$GHCR"; do
    d=$(image_digest "$reg:$VERSION")
    [ "$(image_revs "$reg:$VERSION")" = "linux/amd64=$REL_SHA linux/arm64=$REL_SHA" ] && gut "$reg:$VERSION (amd64, arm64, ${REL_SHA:0:8})" || nicht "$reg:$VERSION"
    for al in latest "$MINOR"; do
      if [ "$al" = latest ] && [ -n "$hl" ] && [ "$hl" != "$TAG" ]; then continue; fi
      if [ "$al" = "$MINOR" ] && [ -n "$hr" ] && [ "$hr" != "$TAG" ]; then continue; fi
      [ -n "$d" ] && [ "$(image_digest "$reg:$al")" = "$d" ] && gut "$reg:$al = :$VERSION" || nicht "$reg:$al ≠ :$VERSION"
    done
  done
  gh release view "$TAG" -R "$GH_REPO" >/dev/null 2>&1 && gut "GitHub-Release $TAG" || nicht "GitHub-Release $TAG"
  [ "$fehler" = 0 ] || die "Nachprüfung: $fehler Fehler"
  say "Nachprüfung vollständig grün."
}

plan() {
  cat <<PLAN
Plan mit --los (Ausgaben in einem neuen Ordner $HOME/Projects/dvhub-release-out/freigabe-$VERSION-<Zeit>):
  lokal   version → bauen (1Password ×1 für alle Pakete) → index (Sicherung + Probe, vorab signiert, 1Password ×1)
          → ab hier keine Rückfrage mehr
  außen   push + rust-ci abwarten (bei Rot einmal wiederholt)
  vorher  apt-staging → Ausgangszustand erneut + Live-Index unverändert (direkt vor der Veröffentlichung)
  außen   merge PR #$PR → tag $TAG (annotiert) → pakete (Live-Index unverändert?, Signatur vom Anfang) → apt (live unverändert?)
          → docker (container.yml, bei Rot einmal wiederholt) → forgejo → nachpruefen (Index, Pakete, apt inkl. Pool, Hub + GHCR, Lauf, Git, Forgejo)
  Immer nur ein Release gleichzeitig; ältere Tags nicht neu anstoßen (die Docker-Aliase folgen dem höchsten Tag).
  Abbruch: Stopp; der Bericht nennt Schritt, Fehler und Messwerte, keine Befehle — Wiederherstellung von Hand.
PLAN
}

# Beim Einbinden (scripts/release/test/freigabe.sh) nur die Funktionen laden.
if [ "${BASH_SOURCE[0]}" != "$0" ]; then return 0; fi
trap bericht EXIT

case "$MODUS" in
  trocken)
    schritt_pruefen
    version_vorschau
    plan
    say "Trockenlauf beendet — nichts verändert. Freigabe: bash scripts/release/freigabe-1.1.sh --los"
    [ "$HINDERNISSE" = 0 ]; exit $? ;;
  nachpruefen)
    [ -d "$OUT/deb" ] || die "--nachpruefen braucht --out mit dem Ordner der Freigabe"
    REL_SHA=$(git rev-parse "$TAG^{commit}")
    schritt_nachpruefen; exit 0 ;;
esac

[ ! -e "$OUT" ] || die "$OUT gibt es schon — je Lauf ein neuer Ordner"
mkdir -p "$OUT"
exec > >(tee -a "$OUT/freigabe.log") 2>&1
say "Freigabe DVhub $VERSION beginnt $(date '+%F %T'), Ordner $OUT"
# Eine SSH-Verbindung zum apt-Server für den ganzen Lauf (ControlMaster, gleich hier geöffnet): 1Password fragt nur
# jetzt, nicht nachts beim Hochladen. ssh/rsync nutzen sie über PATH; fehlt sie, verbinden sie sich wie bisher.
# Kurzer Pfad (macOS: Socket-Pfade ≤ 104 Zeichen); der Master öffnet ohne Terminal-Kanäle (kein Hängen in $(…)).
SSH_CTL=$(mktemp -d /tmp/dvf.XXXXXX)
mkdir -p "$OUT/bin"
printf '#!/bin/sh\nexec /usr/bin/ssh -o ControlMaster=no -o ControlPath=%q "$@"\n' "$SSH_CTL/%C" > "$OUT/bin/ssh"
chmod 0755 "$OUT/bin/ssh"; export PATH="$OUT/bin:$PATH"
/usr/bin/ssh -fNM -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=30 -o ServerAliveCountMax=20 \
  -o ControlPath="$SSH_CTL/%C" -o ControlPersist=12h "$APT_ZIEL" </dev/null >/dev/null 2>&1 \
  || die "Dauerverbindung zu $APT_ZIEL nicht geöffnet — ohne sie bräuchte der nächtliche apt-Upload 1Password"
trap 'rc=$?; set +e; /usr/bin/ssh -o ControlPath="$SSH_CTL/%C" -O exit "$APT_ZIEL" >/dev/null 2>&1; rm -rf "$SSH_CTL"; (exit $rc); bericht' EXIT
schritt_pruefen
VORHER=$(git rev-parse HEAD)
PHASE=lokal
# Alles, was 1Password braucht (Pakete, Index), gleich am Anfang; danach läuft der Lauf ohne Rückfrage durch.
# Ändert sich der Live-Index bis zur Veröffentlichung, bricht schritt_pakete ab, bevor etwas hochgeht.
for AKTUELL in version bauen index; do say "=== $AKTUELL (lokal)"; "schritt_$AKTUELL"; done
say "Ab hier keine Rückfrage mehr – der Lauf geht allein weiter (CI, Merge, Tag, Pakete, apt, Docker)."
PHASE=vor_merge AKTUELL=push; say "=== push"; schritt_push
# Unmittelbar vor der Veröffentlichung (nach der langen CI): apt-Staging, Ausgangszustand.
PR_SOLL=$REL_SHA
for AKTUELL in apt_staging; do say "=== $AKTUELL (lokal)"; "schritt_$AKTUELL"; done
AKTUELL="Ausgangszustand erneut"; HINDERNISSE=0
say "Draußen noch im Ausgangszustand?"; aussen_im_ausgangszustand
[ "$HINDERNISSE" = 0 ] || die "draußen hat sich geändert"
index_unveraendert   # die Index-Signatur vom Anfang passt nur zum selben Live-Index: sonst hier, vor dem Merge, stoppen
/usr/bin/ssh -o ControlPath="$SSH_CTL/%C" -O check "$APT_ZIEL" >/dev/null 2>&1 \
  || die "Dauerverbindung zu $APT_ZIEL ist weg — vor dem Merge gestoppt (der apt-Upload bräuchte sonst 1Password)"
PHASE=aussen
for AKTUELL in merge tag pakete apt docker forgejo; do say "=== $AKTUELL"; "schritt_$AKTUELL"; done
AKTUELL=nachpruefen; schritt_nachpruefen
FERTIG=1
say "DVhub $VERSION ist freigegeben: Docker, apt stable, Kanal-Index stable, GitHub-Release $TAG."
