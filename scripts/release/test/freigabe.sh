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
pr() { printf '{"state":"%s","merged":%s,"base":{"ref":"main"},"head":{"ref":"release/1.1","sha":"%s"},"mergeable_state":"clean","draft":%s}\n' "$1" "$2" "$3" "${4:-false}" > "$T/pr.json"; }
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
pr open false "$BASIS" true; erwarte "PR ist noch ein Entwurf → Hindernis" 1 a_pr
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

# --- Abbruch: Bericht nennt Schritt, Fehler, rohe Messwerte — keine Befehle -----------------------------------------
echo "== Bericht"
keine_befehle() { ! grep -qE 'git (reset|push|tag)|force-with-lease|--los|veroeffentlichen\.sh|publish-release|gh (api|workflow|run)|rsync|= Sicherung|= Staging' "$1"; }
kurz() { shasum -a 256 "$1" | cut -c1-12; }
bericht_lauf() { # <datei> <phase> <schritt> [fehler]
  ( WEG=$T/weg-$RANDOM; mkdir -p "$WEG"; PHASE=$2 AKTUELL=$3 VORHER=$BASIS FEHLER=${4:-} FERTIG=0; false; bericht ) > "$1" 2>&1
}
bericht_lauf "$T/b1.txt" aussen apt "apt.dvhub.de hat sich geändert"
grep -q 'ABBRUCH in Schritt apt (Phase aussen): apt.dvhub.de hat sich geändert' "$T/b1.txt" && grep -q 'STOPP – Wiederherstellung von Hand' "$T/b1.txt" \
  && ok "Bericht: Schritt, Fehlermeldung, Stopp" || no "Bericht: $(cat "$T/b1.txt")"
keine_befehle "$T/b1.txt" && ok "Bericht: keine Befehle, keine Gleichheitsurteile" || no "Bericht nennt Befehle/Urteile: $(cat "$T/b1.txt")"
grep -q "Kanal-Index live: *json $(kurz "$NETZ/dl.test/channels/index-stable.json"), sig $(kurz "$NETZ/dl.test/channels/index-stable.json.sig"), Signatur gültig: ja" "$T/b1.txt" \
  && grep -q "Kanal-Index Sicherung: json $(kurz "$OUT/index-vorher/index-stable.json"), sig $(kurz "$OUT/index-vorher/index-stable.json.sig")" "$T/b1.txt" \
  && ok "Bericht: Index json + sig live neben der Sicherung, Signatur gültig" || no "Index-Messung: $(grep Kanal "$T/b1.txt")"
grep -q "apt stable InRelease: live $(kurz "$NETZ/apt.test/dists/stable/InRelease"), vor dem Staging [0-9a-f]\{12\}, Staging $(kurz "$OUT/apt-arbeit/dists/stable/InRelease"), lokal $(kurz "$APT_REPO/dists/stable/InRelease")" "$T/b1.txt" \
  && grep -q 'GitHub-Release v1.1.0: fehlt' "$T/b1.txt" && grep -q "lokal: Zweig release/1.1, HEAD $REL_SHA, Arbeitsbaum sauber: ja" "$T/b1.txt" \
  && ok "Bericht: apt-Prüfsummen, Release, lokaler Stand roh" || no "Messung: $(cat "$T/b1.txt")"
# Abfragefehler → „nicht abfragbar“ (nie eine Prüfsumme einer leeren Antwort, nie „fehlt“)
mv "$NETZ/apt.test/dists/dev/InRelease" "$T/dev.bak"; echo kaputt > "$T/sig.bak"; cp "$NETZ/dl.test/channels/index-stable.json.sig" "$T/sig.gut"; cp "$T/sig.bak" "$NETZ/dl.test/channels/index-stable.json.sig"
touch "$T/gh-502"; git -C "$R" remote set-url forgejo "$T/gibtsnicht.git"
bericht_lauf "$T/b2.txt" vor_merge push
grep -q 'apt dev InRelease: live nicht abfragbar' "$T/b2.txt" && grep -q 'GitHub-Release v1.1.0: nicht abfragbar' "$T/b2.txt" && grep -q 'Forgejo nicht abfragbar' "$T/b2.txt" \
  && grep -q 'Signatur gültig: nein' "$T/b2.txt" && grep -q 'Rückgabewert 1' "$T/b2.txt" \
  && ok "Bericht: Abfragefehler → nicht abfragbar, falsche Signatur → nein" || no "Abfragefehler: $(cat "$T/b2.txt")"
keine_befehle "$T/b2.txt" && ok "Bericht vor dem Merge: auch keine Rücksetzbefehle" || no "vor dem Merge nennt Befehle: $(cat "$T/b2.txt")"
mv "$T/dev.bak" "$NETZ/apt.test/dists/dev/InRelease"; cp "$T/sig.gut" "$NETZ/dl.test/channels/index-stable.json.sig"; rm -f "$T/gh-502"
git -C "$R" remote set-url forgejo "$T/forgejo.git"
bericht_lauf "$T/b3.txt" lokal bauen
grep -q 'ABBRUCH in Schritt bauen (Phase lokal)' "$T/b3.txt" && keine_befehle "$T/b3.txt" && ok "Abbruch lokal: Bericht ohne Befehle" || no "Bericht lokal: $(cat "$T/b3.txt")"
( WEG=$T/weg-d; mkdir -p "$WEG"; PHASE=aussen AKTUELL=forgejo FERTIG=1; bericht ) > "$T/bericht3.txt" 2>&1
[ ! -s "$T/bericht3.txt" ] && ok "kein Bericht nach Erfolg" || no "Bericht nach Erfolg"

echo "== $pass OK, $fail ROT"
[ "$fail" = 0 ]
