#!/usr/bin/env bash
# freigabe.sh — prüft scripts/release/freigabe-1.1.sh ohne Netz und ohne echte Schlüssel: Mini-Repo mit eigenem
# origin/forgejo (bare), Wegwerf-Schlüssel, Attrappen für gh, curl, docker, gpgv (Antworten aus Dateien unter $T/netz).
# Geprüft: Vorprüfung verlangt draußen den Ausgangszustand, Trockenlauf schreibt nichts, lokale Schritte ohne
# Außenwirkung (Index-Sicherung + Probe, apt-Staging), Bericht nach einem Abbruch (misst, keine Folgeschritte).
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
NODE_REF=$BASIS; anker_laden   # Vertrauensanker wie im Skript: release-keys/allowed_signers am Node-Pin
OP_SOCK=$T/kein-agent RELKEY=$T/key/release_ed25519 APT_REPO=$T/apt APT_KEYRING=$T/keyring.gpg APT_URL=https://apt.test GH_DL=https://dl.test
NETZ=$T/netz; mkdir -p "$NETZ/dl.test/channels" "$NETZ/apt.test/dists/dev" "$NETZ/apt.test/dists/stable/main/binary-arm64" "$NETZ/apt.test/dists/stable/main/binary-amd64"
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
    "api repos/$GH_REPO/releases/tags/$TAG")
      [ -f "$T/release-da" ] && return 0
      [ -f "$T/gh-502" ] && { echo "gh: Bad Gateway (HTTP 502)" >&2; return 1; }
      echo "gh: Not Found (HTTP 404)" >&2; return 1 ;;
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
touch "$T/gh-502"; erwarte "GitHub-API 502 ≠ fehlt → Hindernis" 1 a_tag; rm "$T/gh-502"
git -C "$R" remote set-url origin "$T/gibtsnicht.git"; erwarte "origin nicht abfragbar ≠ fehlt → Hindernis" 1 a_tag
git -C "$R" remote set-url origin "$T/origin.git"
git -C "$R" remote set-url forgejo "$T/gibtsnicht.git"; erwarte "Forgejo nicht abfragbar ≠ fehlt → Hindernis" 1 a_tag
git -C "$R" remote set-url forgejo "$T/forgejo.git"
# Vertrauensanker: zählt die Datei am Node-Pin, nicht die im Arbeitsbaum. Pin-Commit mit anderer allowed_signers.
printf 'fremd namespaces="dvhub-release,dvhub-release-index" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFremdFremdFremdFremdFremdFremdFremdFremd\n' > "$T/fremd-signers"
PIN_FREMD=$(git -C "$R" commit-tree -p "$BASIS" -m pin "$(git -C "$R" mktree <<<"$(git -C "$R" ls-tree HEAD | grep -v 'release-keys$')
040000 tree $(git -C "$R" mktree <<<"100644 blob $(git -C "$R" hash-object -w "$T/fremd-signers")	allowed_signers")	release-keys")")
aus=$( (NODE_REF=$PIN_FREMD; anker_laden; p_schluessel) 2>&1 ); rc=$?
[ "$rc" = 1 ] && grep -q 'nicht in release-keys/allowed_signers am Node-Pin' <<<"$aus" && grep -q "$(awk '{print $2}' "$T/rel.pub")" "$R/release-keys/allowed_signers" \
  && ok "Anker am Pin ohne Release-Schlüssel → Hindernis (Arbeitsbaum hätte ihn)" || no "Anker am Pin: rc $rc — $aus"
aus=$( (NODE_REF=$BASIS; anker_laden; p_schluessel) 2>&1 )
grep -q '1Password-SSH-Agent läuft nicht' <<<"$aus" && ok "Anker am Pin mit Schlüssel → weiter bis zur Agent-Prüfung" || no "Anker am Pin (gut): $aus"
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
PR_SOLL=$REL_SHA   # im Skript nach dem Push
# Index: Sicherung nur gültig signiert; Probe (Attrappe für publish-release) nach der Behalte-Regel (neueste zehn).
bash() { # Attrappe für publish-release.sh: merkt den Aufruf; mit --dest (Probe) schreibt sie den Index dorthin
  printf '%s\n' "$@" > "$T/pub-args"; touch "$T/publish-lief"
  local d; d=$(sed -n '/^--dest$/{n;p;}' "$T/pub-args")
  # shellcheck disable=SC2086
  [ -z "$d" ] || index_signiert "$d/channels/index-stable.json" 1.1.0 ${PROBE_VERSIONEN:-1.1.0 1.0.12 1.0.11}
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
VOLL="1.0.12 1.0.11 1.0.10 1.0.9 1.0.8 1.0.7 1.0.6 1.0.5 1.0.4 1.0.3"
# shellcheck disable=SC2086
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.0.12 $VOLL
PROBE_VERSIONEN="1.1.0 ${VOLL% 1.0.3}" erwarte "voller Index (10): Probe behält die neuesten zehn → ok" 0 schritt_index
rm -rf "$OUT/index-vorher" "$OUT/index-probe"
PROBE_VERSIONEN="1.1.0 $VOLL" erwarte "voller Index: Probe mit elf Versionen → Abbruch" 1 schritt_index
rm -rf "$OUT/index-vorher" "$OUT/index-probe"
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.0.12 1.0.12 1.0.11
erwarte "Index: Sicherung + Probe (für pakete)" 0 schritt_index
index_signiert "$NETZ/dl.test/channels/index-stable.json" 1.0.12 1.0.12
rm -f "$T/publish-lief"
erwarte "pakete: Live-Index seit der Sicherung geändert → Abbruch" 1 schritt_pakete
[ -e "$T/publish-lief" ] && no "publish-release lief trotzdem" || ok "publish-release lief nicht"
cp "$OUT/index-vorher/index-stable.json" "$OUT/index-vorher/index-stable.json.sig" "$NETZ/dl.test/channels/"
erwarte "pakete: Live-Index = Sicherung → veröffentlicht" 0 schritt_pakete
[ -e "$T/publish-lief" ] && ok "publish-release lief" || no "publish-release lief nicht"
unset -f bash
# apt: Staging merkt live InRelease (dev, stable); Upload nur, wenn unverändert; lokales Abbild erst, wenn live = Staging.
mkdir -p "$APT_REPO/dists/dev" "$APT_REPO/dists/stable/main/binary-arm64" "$APT_REPO/dists/stable/main/binary-amd64"
echo alt > "$APT_REPO/dists/stable/InRelease"; echo dev > "$APT_REPO/dists/dev/InRelease"
cp "$APT_REPO/dists/stable/InRelease" "$NETZ/apt.test/dists/stable/InRelease"; cp "$APT_REPO/dists/dev/InRelease" "$NETZ/apt.test/dists/dev/InRelease"
for a in arm64 amd64; do echo "deb $a" > "$OUT/deb/dvhub_1.1.0_$a.deb"; done
cat > "$R/packaging/deb/paketquelle.sh" <<'K'
#!/bin/sh
while [ $# -gt 0 ]; do case "$1" in --repo) r=$2; shift 2;; --*) shift 2;; *) break;; esac; done
echo neu > "$r/dists/stable/InRelease"
for d in "$@"; do a=${d##*_}; a=${a%.deb}; printf 'Package: dvhub\nVersion: 1.1.0\nSHA256: %s\n' "$(shasum -a 256 "$d" | cut -d' ' -f1)" > "$r/dists/stable/main/binary-$a/Packages"; done
K
chmod +x "$R/packaging/deb/paketquelle.sh"
upload() { # <was der Server danach ausliefert: staging|alt>
  printf '#!/bin/sh\ntouch "%s"\n' "$T/upload-lief" > "$R/packaging/deb/veroeffentlichen.sh"
  [ "$1" = staging ] && printf 'cp "%s" "%s"\n' "$OUT/apt-arbeit/dists/stable/InRelease" "$NETZ/apt.test/dists/stable/InRelease" >> "$R/packaging/deb/veroeffentlichen.sh"
  chmod +x "$R/packaging/deb/"*.sh; rm -f "$T/upload-lief"
}
erwarte "apt-Staging" 0 schritt_apt_staging
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = alt ] && ok "lokales Abbild unverändert nach Staging" || no "Staging hat das Abbild verändert"
echo dev2 > "$NETZ/apt.test/dists/dev/InRelease"; upload staging
erwarte "apt: live dev seit dem Staging geändert → Abbruch" 1 schritt_apt
[ -e "$T/upload-lief" ] && no "trotzdem hochgeladen" || ok "nichts hochgeladen"
cp "$APT_REPO/dists/dev/InRelease" "$NETZ/apt.test/dists/dev/InRelease"
upload alt
erwarte "apt: Server liefert nach dem Upload nicht das Staging → Abbruch" 1 schritt_apt
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = alt ] && [ ! -e "$OUT/apt-vorher" ] && ok "lokales Abbild unverändert" || no "Abbild schon ersetzt"
upload staging
erwarte "apt: Upload, live = Staging, dann lokales Abbild" 0 schritt_apt
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = neu ] && [ "$(cat "$OUT/apt-vorher/dists/stable/InRelease")" = alt ] && ok "lokales Abbild ersetzt, altes in apt-vorher" || no "lokales Abbild"

# --- Abbruch: Bericht misst, nennt keine Folgeschritte -------------------------------------------------------------
echo "== Bericht"
keine_folgebefehle() { ! grep -qE 'veroeffentlichen\.sh|publish-release|gh api -X PUT|git tag -a|git push forgejo|gh workflow run' "$1"; }
( WEG=$T/weg-b; mkdir -p "$WEG"; PHASE=aussen AKTUELL=apt DRAUSSEN=" push merge tag pakete" FEHLER="apt.dvhub.de hat sich geändert" FERTIG=0; false; bericht ) > "$T/bericht.txt" 2>&1
grep -q 'ABBRUCH in Schritt apt: apt.dvhub.de hat sich geändert' "$T/bericht.txt" && grep -q 'STOPP — Wiederherstellung von Hand' "$T/bericht.txt" \
  && ok "außen: Schritt, Fehlermeldung, Stopp" || no "Bericht außen: $(cat "$T/bericht.txt")"
grep -q 'apt stable InRelease: .* = Staging' "$T/bericht.txt" && grep -q 'GitHub-Release v1.1.0: fehlt' "$T/bericht.txt" && grep -q 'Kanal-Index stable: latest 1.0.12, 1.1.0 nicht genannt, = Sicherung' "$T/bericht.txt" \
  && ok "außen: draußen gemessen (apt = Staging, Release fehlt, Index = Sicherung)" || no "Messung: $(cat "$T/bericht.txt")"
keine_folgebefehle "$T/bericht.txt" && ! grep -q 'git reset' "$T/bericht.txt" && ok "außen: keine Befehle für Folgeschritte" || no "außen nennt Befehle"
( WEG=$T/weg-c; mkdir -p "$WEG"; PHASE=lokal AKTUELL=bauen VORHER=$BASIS FERTIG=0; false; bericht ) > "$T/bericht2.txt" 2>&1
grep -q 'nichts veröffentlicht' "$T/bericht2.txt" && grep -q "git reset --hard $BASIS" "$T/bericht2.txt" && ok "Abbruch lokal: nichts veröffentlicht, Rücksetzbefehl" || no "Bericht lokal: $(cat "$T/bericht2.txt")"
# vor dem Merge, Push gescheitert (origin noch auf dem alten Stand): nur lokal zurücksetzen
pr open false "$BASIS"
( WEG=$T/weg-e; mkdir -p "$WEG"; PHASE=vor_merge AKTUELL=push VORHER=$BASIS FERTIG=0; false; bericht ) > "$T/bericht4.txt" 2>&1
grep -q 'nachweislich nur der Push' "$T/bericht4.txt" && grep -q "git reset --hard $BASIS" "$T/bericht4.txt" && ! grep -q force-with-lease "$T/bericht4.txt" \
  && ok "vor dem Merge, Push nicht draußen: nur reset + Neustart" || no "Bericht Push gescheitert: $(cat "$T/bericht4.txt")"
# vor dem Merge, CI rot (Push draußen, sonst nichts): Push zurück, reset, Neustart mit derselben PR
git -C "$R" push -q origin "$REL_SHA:refs/heads/release/1.1"
( WEG=$T/weg-f; mkdir -p "$WEG"; PR=77; pr open false "$REL_SHA"; PHASE=vor_merge AKTUELL=push VORHER=$BASIS FEHLER="Prüfungen am PR #77 nicht grün" FERTIG=0; false; bericht ) > "$T/bericht5.txt" 2>&1
grep -q "force-with-lease=release/1.1:$REL_SHA origin $BASIS" "$T/bericht5.txt" && grep -q -- '--los --pr 77 ' "$T/bericht5.txt" && keine_folgebefehle "$T/bericht5.txt" \
  && ok "vor dem Merge, nur Push draußen: Rücksetzbefehle, Neustart mit --pr 77" || no "Bericht CI rot: $(cat "$T/bericht5.txt")"
# vor dem Merge, aber draußen mehr als der Push (GitHub-Release da): Stopp ohne Befehle
touch "$T/release-da"; pr open false "$REL_SHA"
( WEG=$T/weg-g; mkdir -p "$WEG"; PHASE=vor_merge AKTUELL=index VORHER=$BASIS FERTIG=0; false; bericht ) > "$T/bericht6.txt" 2>&1
grep -q 'STOPP — Wiederherstellung von Hand' "$T/bericht6.txt" && ! grep -qE 'force-with-lease|git reset' "$T/bericht6.txt" \
  && ok "vor dem Merge, mehr als der Push draußen: Stopp ohne Befehle" || no "Bericht mehr draußen: $(cat "$T/bericht6.txt")"
rm -f "$T/release-da"; git -C "$R" push -q -f origin "$BASIS:refs/heads/release/1.1"; pr open false "$BASIS"
( WEG=$T/weg-d; mkdir -p "$WEG"; PHASE=aussen AKTUELL=forgejo FERTIG=1; bericht ) > "$T/bericht3.txt" 2>&1
[ ! -s "$T/bericht3.txt" ] && ok "kein Bericht nach Erfolg" || no "Bericht nach Erfolg"

echo "== $pass OK, $fail ROT"
[ "$fail" = 0 ]
