#!/usr/bin/env bash
# freigabe.sh — prüft scripts/release/freigabe-1.1.sh ohne Netz und ohne echte Schlüssel: Mini-Repo mit eigenem
# origin/forgejo (bare), Wegwerf-Schlüssel, Attrappen für gh, curl, docker, gpgv (Antworten aus Dateien unter $T/netz).
# Geprüft: Vorprüfung verlangt draußen den Ausgangszustand, Trockenlauf schreibt nichts, lokale Schritte ohne
# Außenwirkung (Index-Sicherung + Probe, apt-Staging), Bericht mit Handbefehlen nach einem Abbruch außen.
#   bash scripts/release/test/freigabe.sh
set -uo pipefail
HIER=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SKRIPT=$HIER/../freigabe-1.1.sh
T=$(mktemp -d "${TMPDIR:-/tmp}/freigabe-test.XXXXXX") || { echo "mktemp gescheitert" >&2; exit 1; }
[ -d "$T" ] || exit 1
trap 'rm -rf "$T"' EXIT
pass=0 fail=0
ok() { echo "OK   $*"; pass=$((pass + 1)); }
no() { echo "ROT  $*"; fail=$((fail + 1)); }
erwarte() { # <name> <rc> <befehl...> — in einer Subshell; schritt_* wie im Skript mit set -e
  local n=$1 soll=$2; shift 2
  local aus rc
  case "$1" in schritt_*) aus=$( ( set -e; "$@" ) 2>&1 ); rc=$? ;; *) aus=$( ( "$@" ) 2>&1 ); rc=$? ;; esac
  if [ "$rc" = "$soll" ]; then ok "$n${aus:+ — $(printf '%s' "$aus" | tail -n 1)}"; else no "$n: rc $rc statt $soll — $(printf '%s' "$aus" | tail -n 2 | tr '\n' ' ')"; fi
}
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
export GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=commit.gpgsign GIT_CONFIG_VALUE_0=false GIT_CONFIG_KEY_1=tag.gpgsign GIT_CONFIG_VALUE_1=false

# --- Mini-Repo ----------------------------------------------------------------------------------------------------
git init -q --bare "$T/origin.git"; git init -q --bare "$T/forgejo.git"
R=$T/repo; mkdir -p "$R/testdata/vectors" "$R/release-keys" "$R/packaging/deb" "$R/scripts/release"
ssh-keygen -q -t ed25519 -N '' -C test -f "$T/rel" >/dev/null
printf 'dvhub-release namespaces="dvhub-release,dvhub-release-index" %s\n' "$(awk '{print $1" "$2}' "$T/rel.pub")" > "$R/release-keys/allowed_signers"
printf '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.1.0-dev"\n' > "$R/Cargo.toml"
printf '[[package]]\nname = "dvhub"\nversion = "1.1.0-dev"\n\n[[package]]\nname = "ascii"\nversion = "1.1.0"\n' > "$R/Cargo.lock"
printf '# Changelog\n\n## [1.1.0] - UNVERÖFFENTLICHT\n\nNeu.\n\n## [1.0.12] - 2026-12-06\n' > "$R/CHANGELOG.md"
echo "ref=0000000000000000000000000000000000000000" > "$R/testdata/vectors/PIN.txt"
echo '<html></html>' > "$R/scripts/release/apt-index.html"
git -C "$R" init -q -b release/1.1 && git -C "$R" add -A && git -C "$R" commit -q -m basis
git -C "$R" remote add origin "$T/origin.git"; git -C "$R" remote add forgejo "$T/forgejo.git"
git -C "$R" push -q origin release/1.1 release/1.1:main
mkdir -p "$T/key"; cp "$T/rel.pub" "$T/key/release_ed25519.pub"   # nur der öffentliche Teil liegt als Datei
BASIS=$(git -C "$R" rev-parse HEAD)

# --- Skript laden (nur Funktionen) und Attrappen ------------------------------------------------------------------
export GH_TOKEN=test TMPDIR=$T/tmp; mkdir -p "$TMPDIR"
set -- --repo "$R" --out "$T/out"
# shellcheck source-path=SCRIPTDIR source=../freigabe-1.1.sh
. "$SKRIPT"
set +e
OP_SOCK=$T/kein-agent RELKEY=$T/key/release_ed25519 APT_REPO=$T/apt APT_KEYRING=$T/keyring.gpg APT_URL=https://apt.test GH_DL=https://dl.test
NETZ=$T/netz; mkdir -p "$NETZ/dl.test/channels" "$NETZ/apt.test/dists/stable/main/binary-arm64" "$NETZ/apt.test/dists/stable/main/binary-amd64"
curl() { # -o DATEI, URL; Antwort aus $NETZ/<host+pfad>, fehlt die Datei: rc 22 (wie curl -f)
  local o="" u="" a
  while [ $# -gt 0 ]; do case "$1" in -o) o=$2; shift 2;; -m|-w) shift 2;; -*) shift;; *) u=$1; shift;; esac; done
  a=$NETZ/${u#https://}
  [ -f "$a" ] || return 22
  if [ -n "$o" ]; then cp "$a" "$o"; else cat "$a"; fi
}
gh() { # PR, Release, Läufe aus Dateien; --jq wie gh
  local j="." d="" a p=""
  for a in "$@"; do [ "$p" = --jq ] && j=$a; p=$a; done
  case "$1 $2" in
    "api repos/$GH_REPO/pulls/$PR") d=$T/pr.json ;;
    "api repos/$GH_REPO/releases/tags/$TAG") [ -f "$T/release-da" ] && return 0; return 1 ;;
    "api repos/$GH_REPO") echo true; return 0 ;;
    "run list") d=$T/runs.json ;;
    *) echo "gh-Attrappe: $*" >&2; return 1 ;;
  esac
  jq -r "$j" "$d"
}
docker() { # buildx imagetools inspect: da, wenn $T/hub/<ref> existiert
  [ "$1 $2 $3" = "buildx imagetools inspect" ] || { echo "docker-Attrappe: $*" >&2; return 1; }
  [ -f "$T/hub/${4//\//_}" ] && { echo '{}'; return 0; }
  echo "ERROR: $4: not found" >&2; return 1
}
gpgv() { return 0; }   # apt-Signatur: hier nicht Gegenstand
pr() { printf '{"state":"%s","merged":%s,"base":{"ref":"main"},"head":{"ref":"release/1.1","sha":"%s"},"mergeable_state":"clean"}\n' "$1" "$2" "$3" > "$T/pr.json"; }
index_signiert() { # <datei> <latest> <versionen...>
  local f=$1 l=$2; shift 2
  printf '%s\n' "$@" | jq -R . | jq -s --arg l "$l" '{latest:$l, releases: map({version:., artifacts:{}})}' > "$f"
  rm -f "$f.sig"; ssh-keygen -Y sign -q -f "$T/rel" -n dvhub-release-index "$f"
}
mkdir -p "$T/hub"; echo '[]' > "$T/runs.json"; pr open false "$BASIS"
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.0.12 1.0.12 1.0.11
for a in arm64 amd64; do printf 'Package: dvhub\nVersion: 1.0.12\nSHA256: x\n' > "$NETZ/apt.test/dists/stable/main/binary-$a/Packages"; done

# --- Ausgangszustand ------------------------------------------------------------------------------------------------
echo "== Ausgangszustand draußen"
erwarte "Tag frei" 0 a_tag
git -C "$R" tag -a v1.1.0 -m x; erwarte "Tag lokal da → Hindernis" 1 a_tag; git -C "$R" tag -d v1.1.0 >/dev/null
git -C "$R" tag v1.1.0; git -C "$R" push -q origin v1.1.0; git -C "$R" tag -d v1.1.0 >/dev/null
erwarte "Tag (leicht) auf origin → Hindernis" 1 a_tag; git -C "$R" push -q origin :refs/tags/v1.1.0
git -C "$R" tag -a v1.1.0 -m x; git -C "$R" push -q forgejo v1.1.0; git -C "$R" tag -d v1.1.0 >/dev/null
erwarte "Tag auf Forgejo → Hindernis" 1 a_tag; git -C "$R" push -q forgejo :refs/tags/v1.1.0
touch "$T/release-da"; erwarte "GitHub-Release da → Hindernis" 1 a_tag; rm "$T/release-da"
erwarte "PR offen auf HEAD" 0 a_pr
pr open false 0000000000000000000000000000000000000000; erwarte "PR auf anderem Commit → Hindernis" 1 a_pr
pr closed true "$BASIS"; erwarte "PR schon zusammengeführt → Hindernis" 1 a_pr
pr open false "$BASIS"
erwarte "Index gültig signiert, ohne 1.1.0" 0 a_index
echo kaputt > "$NETZ/dl.test/channels/index-stable.json.sig"; erwarte "Index-Signatur ungültig → Hindernis" 1 a_index
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.1.0 1.1.0 1.0.12; erwarte "Index nennt 1.1.0 → Hindernis" 1 a_index
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.0.12 1.0.12 1.0.11
erwarte "apt stable ohne 1.1.0" 0 a_apt
printf 'Package: dvhub\nVersion: 1.1.0\nSHA256: y\n' >> "$NETZ/apt.test/dists/stable/main/binary-amd64/Packages"
erwarte "apt stable amd64 mit 1.1.0 → Hindernis" 1 a_apt
printf 'Package: dvhub\nVersion: 1.0.12\nSHA256: x\n' > "$NETZ/apt.test/dists/stable/main/binary-amd64/Packages"
erwarte "Hub/GHCR ohne :1.1.0, kein Lauf" 0 a_docker
touch "$T/hub/ghcr.io_chloepriceless_dvhub:1.1.0"; erwarte "GHCR :1.1.0 da → Hindernis" 1 a_docker; rm "$T/hub/ghcr.io_chloepriceless_dvhub:1.1.0"
echo '[{"headBranch":"v1.1.0"}]' > "$T/runs.json"; erwarte "Container-Lauf zu v1.1.0 da → Hindernis" 1 a_docker; echo '[]' > "$T/runs.json"
erwarte "p_cargo: ascii 1.1.0 stört nicht" 0 p_cargo
printf '\n[[package]]\nname = "fremd"\nversion = "1.1.0-dev"\n' >> "$R/Cargo.lock"
erwarte "p_cargo: fremdes Paket mit 1.1.0-dev → Hindernis" 1 p_cargo
git -C "$R" checkout -q -- Cargo.lock

# --- Trockenlauf schreibt nichts außerhalb des Wegwerf-Ordners ------------------------------------------------------
echo "== Trockenlauf"
# Stand aller Dateien außer dem Wegwerf-Ordner (TMPDIR) vor und nach dem Trockenlauf; Protokolle liegen in TMPDIR.
stand() { find "$T" -path "$TMPDIR" -prune -o -print0 | xargs -0 stat -f '%N %m %z' 2>/dev/null | sort; }
stand > "$TMPDIR/vorher.txt"; sleep 1
( MODUS=trocken; HINDERNISSE=0; schritt_pruefen; version_vorschau; plan ) > "$TMPDIR/trocken.txt" 2>&1
stand > "$TMPDIR/nachher.txt"
diff -q "$TMPDIR/vorher.txt" "$TMPDIR/nachher.txt" >/dev/null && ok "Trockenlauf: außerhalb des Wegwerf-Ordners nichts geschrieben" \
  || { no "Trockenlauf hat geschrieben:"; diff "$TMPDIR/vorher.txt" "$TMPDIR/nachher.txt" | head -5; }
grep -q 'Schritt version (Vorschau): 1 Zeile Cargo.toml, 1 Zeilen Cargo.lock' "$TMPDIR/trocken.txt" && ok "Vorschau version (ascii bleibt)" || no "Vorschau: $(grep Vorschau "$TMPDIR/trocken.txt")"
[ "$(git -C "$R" rev-parse HEAD)" = "$BASIS" ] && ok "kein Commit im Trockenlauf" || no "Trockenlauf hat committet"
erwarte "--los: Hindernis bricht ab, nichts verändert" 1 eval 'MODUS=los; HINDERNISSE=0; pr open false 0000000000000000000000000000000000000000; schritt_pruefen'
pr open false "$BASIS"

# --- lokale Schritte ------------------------------------------------------------------------------------------------
echo "== lokal"
mkdir -p "$OUT/pakete" "$OUT/deb"
erwarte "schritt_version" 0 schritt_version
REL_SHA=$(git -C "$R" rev-parse HEAD)
grep -q '^version = "1.1.0"$' "$R/Cargo.lock" && grep -q '"1.1.0"' <<<"$(grep -A1 'name = "ascii"' "$R/Cargo.lock")" && ok "Cargo.lock: dvhub 1.1.0, ascii unverändert" || no "Cargo.lock"
# Signaturschlüssel nur über den Agenten: publish-release bekommt --key auf eine Kopie der .pub.
bash() { printf '%s\n' "$@" > "$T/publish-args"; }
pakete_veroeffentlichen >/dev/null 2>&1; unset -f bash
[ "$(sed -n '/^--key$/{n;p;}' "$T/publish-args")" = "$OUT/signkey" ] && cmp -s "$OUT/signkey" "$T/rel.pub" && cmp -s "$OUT/signkey.pub" "$T/rel.pub" \
  && ok "publish-release: --key = Kopie der .pub (Agent)" || no "publish-release ohne --key auf die .pub"
# Index: Sicherung nur gültig signiert; Probe (Attrappe für publish-release) muss alle Vorgänger behalten.
pakete_veroeffentlichen() { # Attrappe: schreibt den Probe-Index wie publish-release --dry-run --dest
  printf '%s\n' "$@" > "$T/pub-args"
  local d; d=$(sed -n '/^--dest$/{n;p;}' "$T/pub-args")
  index_signiert "$d/channels/index-stable.json" 1.1.0 ${PROBE_VERSIONEN:-1.1.0 1.0.12 1.0.11}
}
echo kaputt > "$NETZ/dl.test/channels/index-stable.json.sig"
erwarte "Index-Sicherung: Signatur ungültig → Abbruch" 1 schritt_index
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.0.12 1.0.12 1.0.11
erwarte "Index: Sicherung + Probe" 0 schritt_index
grep -qx -- --dry-run "$T/pub-args" && ok "Probe läuft als publish-release --dry-run" || no "Probe ohne --dry-run"
[ "$(jq -r .latest "$OUT/index-vorher/index-stable.json")" = 1.0.12 ] && [ -s "$OUT/index-vorher/index-stable.json.sig" ] && ok "Sicherung: altes Paar (1.0.12) mit Signatur" || no "Sicherung"
rm -rf "$OUT/index-vorher" "$OUT/index-probe"
PROBE_VERSIONEN="1.1.0 1.0.12" erwarte "Probe verliert Vorgänger 1.0.11 → Abbruch" 1 schritt_index
rm -rf "$OUT/index-vorher" "$OUT/index-probe"
unset -f pakete_veroeffentlichen
# apt-Staging: das lokale Abbild bleibt, bis der Upload durch ist.
mkdir -p "$APT_REPO/dists/stable/main/binary-arm64" "$APT_REPO/dists/stable/main/binary-amd64"; echo alt > "$APT_REPO/dists/stable/InRelease"
for a in arm64 amd64; do echo "deb $a" > "$OUT/deb/dvhub_1.1.0_$a.deb"; done
cat > "$R/packaging/deb/paketquelle.sh" <<'K'
#!/bin/sh
while [ $# -gt 0 ]; do case "$1" in --repo) r=$2; shift 2;; --*) shift 2;; *) break;; esac; done
echo neu > "$r/dists/stable/InRelease"
for d in "$@"; do a=${d##*_}; a=${a%.deb}; printf 'Package: dvhub\nVersion: 1.1.0\nSHA256: %s\n' "$(shasum -a 256 "$d" | cut -d' ' -f1)" > "$r/dists/stable/main/binary-$a/Packages"; done
K
printf '#!/bin/sh\necho "Upload gescheitert" >&2; exit 1\n' > "$R/packaging/deb/veroeffentlichen.sh"; chmod +x "$R/packaging/deb/"*.sh
erwarte "apt-Staging" 0 schritt_apt_staging
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = alt ] && ok "lokales Abbild unverändert nach Staging" || no "Staging hat das Abbild verändert"
erwarte "apt: Upload scheitert → Abbruch" 1 schritt_apt
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = alt ] && ok "lokales Abbild unverändert nach gescheitertem Upload" || no "Abbild schon ersetzt"
printf '#!/bin/sh\nexit 0\n' > "$R/packaging/deb/veroeffentlichen.sh"
erwarte "apt: Upload, dann lokales Abbild = Staging" 0 schritt_apt
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = neu ] && ok "lokales Abbild ersetzt" || no "lokales Abbild nicht ersetzt"

# --- Abbruch außen: Bericht mit Handbefehlen -------------------------------------------------------------------------
echo "== Bericht"
( WEG=$T/weg-b; mkdir -p "$WEG"; PHASE=aussen AKTUELL=apt DRAUSSEN=" push merge tag pakete" FERTIG=0; false; bericht ) > "$T/bericht.txt" 2>&1
grep -q 'ABBRUCH in Schritt apt' "$T/bericht.txt" && grep -q 'Schon draußen: push merge tag pakete' "$T/bericht.txt" && ok "Bericht nennt Schritt und was draußen ist" || no "Bericht: $(head -3 "$T/bericht.txt")"
for s in apt docker forgejo nachpruefen; do grep -q "# $s" "$T/bericht.txt" || no "Handbefehl $s fehlt"; done
grep -q '# push' "$T/bericht.txt" && no "Handbefehl für erledigten Schritt push" || ok "Handbefehle ab apt: apt, docker, forgejo, nachpruefen"
grep -q "veroeffentlichen.sh --repo $OUT/apt-arbeit" "$T/bericht.txt" && ok "Handbefehl apt nutzt das Staging" || no "Handbefehl apt"
( WEG=$T/weg-c; mkdir -p "$WEG"; PHASE=lokal AKTUELL=bauen VORHER=$BASIS FERTIG=0; false; bericht ) > "$T/bericht2.txt" 2>&1
grep -q 'nichts veröffentlicht' "$T/bericht2.txt" && grep -q "git reset --hard $BASIS" "$T/bericht2.txt" && ok "Abbruch lokal: nichts veröffentlicht, Rücksetzbefehl" || no "Bericht lokal: $(cat "$T/bericht2.txt")"
( WEG=$T/weg-d; mkdir -p "$WEG"; PHASE=aussen AKTUELL=forgejo FERTIG=1; bericht ) > "$T/bericht3.txt" 2>&1
[ ! -s "$T/bericht3.txt" ] && ok "kein Bericht nach Erfolg" || no "Bericht nach Erfolg"

echo "== $pass OK, $fail ROT"
[ "$fail" = 0 ]
