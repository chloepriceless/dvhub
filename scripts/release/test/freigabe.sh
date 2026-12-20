#!/usr/bin/env bash
# freigabe.sh — prüft scripts/release/freigabe-1.1.sh ohne Netz und ohne echte Schlüssel: Mini-Repo mit eigenem
# origin/forgejo (bare), Wegwerf-Schlüssel, Attrappen für gh, curl und docker (Antworten aus Dateien unter $T/netz).
# Schwerpunkt: Fortsetzen nach einem Abbruch (jeder Schritt erkennt seinen Stand draußen: erledigt, offen, Widerspruch),
# Signaturschlüssel nur über den Agenten, Sicherung des alten Index, apt in einer Arbeitskopie.
#   bash scripts/release/test/freigabe.sh
set -uo pipefail
HIER=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SKRIPT=$HIER/../freigabe-1.1.sh
T=$(mktemp -d "${TMPDIR:-/tmp}/freigabe-test.XXXXXX"); trap 'rm -rf "$T"' EXIT
pass=0 fail=0
ok() { echo "OK   $*"; pass=$((pass + 1)); }
no() { echo "ROT  $*"; fail=$((fail + 1)); }
erwarte() { # <name> <rc> <befehl...> — in einer Subshell (die() beendet nur sie); Schritte wie im Skript mit set -e,
  local n=$1 soll=$2; shift 2   # ist_*/p_* wie dort ohne (sie laufen nur in if-Bedingungen)
  local aus rc
  case "$1" in schritt_*|index_sichern) aus=$( ( set -e; "$@" ) 2>&1 ); rc=$? ;; *) aus=$( ( "$@" ) 2>&1 ); rc=$? ;; esac
  if [ "$rc" = "$soll" ]; then ok "$n${aus:+ — $(printf '%s' "$aus" | tail -n 1)}"; else no "$n: rc $rc statt $soll — $(printf '%s' "$aus" | tail -n 2 | tr '\n' ' ')"; fi
}

export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
export GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=commit.gpgsign GIT_CONFIG_VALUE_0=false GIT_CONFIG_KEY_1=tag.gpgsign GIT_CONFIG_VALUE_1=false
# --- Mini-Repo ----------------------------------------------------------------------------------------------------
G() { git -c user.name=t -c user.email=t@t -c commit.gpgsign=false -c tag.gpgsign=false "$@"; }
git init -q --bare "$T/origin.git"; git init -q --bare "$T/forgejo.git"
R=$T/repo; mkdir -p "$R/testdata/vectors" "$R/release-keys" "$R/packaging/deb" "$R/scripts/release"
ssh-keygen -q -t ed25519 -N '' -C test -f "$T/rel" >/dev/null
printf 'dvhub-release namespaces="dvhub-release,dvhub-release-index" %s\n' "$(awk '{print $1" "$2}' "$T/rel.pub")" > "$R/release-keys/allowed_signers"
printf '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.1.0-dev"\n' > "$R/Cargo.toml"
printf '[[package]]\nname = "dvhub"\nversion = "1.1.0-dev"\n\n[[package]]\nname = "ascii"\nversion = "1.1.0"\n' > "$R/Cargo.lock"
printf '# Changelog\n\n## [Unreleased]\n\n## [1.1.0] - UNVERÖFFENTLICHT\n\nNeu.\n\n## [1.0.12] - 2026-12-06\n' > "$R/CHANGELOG.md"
echo "ref=0000000000000000000000000000000000000000" > "$R/testdata/vectors/PIN.txt"
echo '<html></html>' > "$R/scripts/release/apt-index.html"
G -C "$R" init -q -b release/1.1 && G -C "$R" add -A && G -C "$R" commit -q -m basis
G -C "$R" remote add origin "$T/origin.git"; G -C "$R" remote add forgejo "$T/forgejo.git"
G -C "$R" push -q origin release/1.1 release/1.1:main
mkdir -p "$T/key/.config"; cp "$T/rel.pub" "$T/key/release_ed25519.pub"   # nur der öffentliche Teil liegt als Datei

# --- Skript laden (nur Funktionen) und Attrappen ------------------------------------------------------------------
export GH_TOKEN=test
set -- --repo "$R" --out "$T/out"
# shellcheck source-path=SCRIPTDIR source=../freigabe-1.1.sh
. "$SKRIPT"
set +e
RELKEY=$T/key/release_ed25519 APT_REPO=$T/apt APT_KEYRING=$T/keyring.gpg APT_URL=https://apt.test GH_DL=https://dl.test
NETZ=$T/netz; mkdir -p "$NETZ"
curl() { # -o DATEI, URL; Antwort aus $NETZ/<host+pfad>, fehlt die Datei: rc 22 (wie curl -f)
  local o="" u="" a
  while [ $# -gt 0 ]; do case "$1" in -o) o=$2; shift 2;; -m|-w) shift 2;; -*) shift;; *) u=$1; shift;; esac; done
  a=$NETZ/${u#https://}
  [ -f "$a" ] || return 22
  if [ -n "$o" ]; then cp "$a" "$o"; else cat "$a"; fi
}
gh() { # gh api …/pulls/N und gh run list aus Dateien, --jq wie gh; gh pr checks per $T/checks-rc
  local jq_ausdruck="." datei="" a
  for a in "$@"; do [ "${prev:-}" = --jq ] && jq_ausdruck=$a; prev=$a; done; prev=""
  case "$1 $2" in
    "api repos/$GH_REPO/pulls/$PR") datei=$T/pr.json ;;
    "run list") datei=$T/runs.json ;;
    "pr checks") return "$(cat "$T/checks-rc" 2>/dev/null || echo 8)" ;;
    *) echo "gh-Attrappe: $*" >&2; return 1 ;;
  esac
  jq -r "$jq_ausdruck" "$datei"
}
docker() { # nur buildx imagetools inspect: Antwort aus $T/hub.json, fehlt sie: not found
  [ "$1 $2 $3" = "buildx imagetools inspect" ] || { echo "docker-Attrappe: $*" >&2; return 1; }
  [ -f "$T/hub.json" ] || { echo "ERROR: docker.io/x:1.1.0: not found" >&2; return 1; }
  cat "$T/hub.json"
}
pr() { printf '{"state":"%s","merged":%s,"base":{"ref":"main"},"head":{"ref":"release/1.1","sha":"%s"},"mergeable_state":"clean"}\n' "$1" "$2" "$3" > "$T/pr.json"; }
rc_von() { if "$@" >/dev/null 2>&1; then echo 0; else echo $?; fi; }

# --- vor dem Schritt version ------------------------------------------------------------------------------------
echo "== vor version"
rel_sha_bestimmen
[ -z "$REL_SHA" ] && ok "REL_SHA leer vor version" || no "REL_SHA vor version: $REL_SHA"
erwarte "version offen" 1 ist_version
erwarte "p_cargo: ascii 1.1.0 stört nicht (nur $VERSION-dev zählt)" 0 p_cargo
printf '\n[[package]]\nname = "fremd"\nversion = "1.1.0-dev"\n' >> "$R/Cargo.lock"
erwarte "p_cargo: fremdes Paket mit 1.1.0-dev wird gemeldet" 1 p_cargo
G -C "$R" checkout -q -- Cargo.lock
mkdir -p "$NETZ/dl.test/channels"
printf '{"latest":"1.0.12","releases":[{"version":"1.0.12","artifacts":{}}]}\n' > "$NETZ/dl.test/channels/index-stable.json"
erwarte "pakete offen (Index ohne 1.1.0)" 1 ist_pakete
erwarte "docker offen (Hub ohne :1.1.0)" 1 ist_docker
printf '{"linux/amd64":{"config":{"Labels":{"org.opencontainers.image.revision":"abc"}}}}' > "$T/hub.json"
erwarte "docker vor version, Hub hat :1.1.0 → Widerspruch" 2 ist_docker
rm -f "$T/hub.json"
pr open false "$(G -C "$R" rev-parse HEAD)"
erwarte "merge offen (PR offen)" 1 ist_merge

# --- Schritt version (P1: Fortsetzen danach darf nicht an Cargo.lock scheitern) ------------------------------------
echo "== nach version"
erwarte "schritt_version" 0 schritt_version
CARGO_NOW=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$R/Cargo.toml" | head -n 1)
rel_sha_bestimmen
REL=$(G -C "$R" rev-parse HEAD)
[ "$REL_SHA" = "$REL" ] && ok "REL_SHA = Release-Commit" || no "REL_SHA $REL_SHA ≠ $REL"
erwarte "version erledigt (Release-Commit)" 0 ist_version
grep -q '^version = "1.1.0"$' "$R/Cargo.lock" && grep -q 'name = "ascii"' "$R/Cargo.lock" && ok "Cargo.lock: dvhub 1.1.0, ascii unverändert" || no "Cargo.lock"
OFFEN=" "; HINDERNISSE=0
( set -e; schritt_pruefen ) > "$T/pruefen.txt" 2>&1
grep -q 'Cargo-Version' "$T/pruefen.txt" && no "Prüfung Cargo-Version läuft trotz erledigtem version" || ok "Prüfung Cargo-Version entfällt nach version (kein Fehlalarm über ascii 1.1.0)"
grep -q 'FEHLT     version' "$T/pruefen.txt" && no "version als Widerspruch" || ok "version nicht als Widerspruch"

# --- push / merge (P2: zusammengeführt, aber nicht vermerkt) -----------------------------------------------------
echo "== push, merge"
erwarte "push offen (origin hinter dem Release-Commit)" 1 ist_push
G -C "$R" push -q origin "$REL:refs/heads/release/1.1"
pr open false "$REL"; echo 8 > "$T/checks-rc"
erwarte "push offen (gepusht, Prüfungen laufen)" 1 ist_push
echo 0 > "$T/checks-rc"
erwarte "push erledigt (gepusht, Prüfungen grün)" 0 ist_push
G -C "$R" push -q origin "$REL:refs/heads/main"; pr closed true "$REL"
erwarte "merge erledigt (PR zusammengeführt, Commit in main)" 0 ist_merge
erwarte "push gilt mit dem Merge als erledigt" 0 ist_push
pr closed true "$(G -C "$R" rev-parse HEAD^)"
erwarte "merge mit anderem Kopf → Widerspruch" 2 ist_merge
pr closed false "$REL"
erwarte "PR geschlossen ohne Merge → Widerspruch" 2 ist_merge
pr closed true "$REL"

# --- tag (P2: lokal angelegt, Push gescheitert) --------------------------------------------------------------------
echo "== tag"
erwarte "tag offen (frei)" 1 ist_tag
G -C "$R" tag -a v1.1.0 -m x "$REL"
erwarte "tag lokal am Release-Commit, nicht gepusht → offen (wiederholbar)" 1 ist_tag
erwarte "schritt_tag wiederholt nur den Push" 0 schritt_tag
erwarte "tag erledigt (origin = Release-Commit)" 0 ist_tag
G -C "$R" push -q origin ":refs/tags/v1.1.0"; G -C "$R" tag -d v1.1.0 >/dev/null
G -C "$R" tag -a v1.1.0 -m x "$REL^"
erwarte "tag lokal an anderem Commit → Widerspruch" 2 ist_tag
G -C "$R" push -q origin refs/tags/v1.1.0
erwarte "tag auf origin an anderem Commit → Widerspruch" 2 ist_tag
G -C "$R" push -q origin ":refs/tags/v1.1.0"; G -C "$R" tag -d v1.1.0 >/dev/null
G -C "$R" tag -a v1.1.0 -m x "$REL"; G -C "$R" push -q origin refs/tags/v1.1.0

# --- pakete: Signaturschlüssel nur über den Agenten (P1), Sicherung des alten Index (P2) ---------------------------
echo "== pakete"
mkdir -p "$OUT/pakete"
for a in arm64 amd64 armhf; do echo "$a" > "$OUT/pakete/dvhub-1.1.0-$a.tar.gz"; done
jq -n --arg s "$REL" --arg h1 "$(sha256 "$OUT/pakete/dvhub-1.1.0-arm64.tar.gz")" --arg h2 "$(sha256 "$OUT/pakete/dvhub-1.1.0-amd64.tar.gz")" \
  --arg h3 "$(sha256 "$OUT/pakete/dvhub-1.1.0-armhf.tar.gz")" \
  '{version:"1.1.0",channel:"stable",tag:"v1.1.0",git_sha:$s,artifacts:{arm64:{sha256:$h1},amd64:{sha256:$h2},armhf:{sha256:$h3}}}' > "$OUT/pakete/release.json"
bash() { printf '%s\n' "$@" > "$T/publish-args"; }
pakete_veroeffentlichen >/dev/null 2>&1
unset -f bash
grep -qx -- --key "$T/publish-args" && [ "$(sed -n '/^--key$/{n;p;}' "$T/publish-args")" = "$OUT/signkey" ] \
  && ok "publish-release bekommt --key (Kopie der .pub)" || no "publish-release ohne --key: $(tr '\n' ' ' < "$T/publish-args")"
cmp -s "$OUT/signkey" "$T/rel.pub" && cmp -s "$OUT/signkey.pub" "$T/rel.pub" && ok "signkey und signkey.pub = öffentlicher Schlüssel" || no "signkey ist nicht die .pub"
# Sicherung: alter Index signiert, Signatur fehlt → Abbruch ohne Sicherung
I=$NETZ/dl.test/channels/index-stable.json
ssh-keygen -Y sign -q -f "$T/rel" -n dvhub-release-index "$I"
mv "$I.sig" "$T/alt.sig"
erwarte "Sicherung: .sig nicht ladbar → Abbruch" 1 index_sichern
[ -e "$OUT/index-vorher/index-stable.json" ] && no "halbe Sicherung liegt da" || ok "keine halbe Sicherung"
echo "kaputt" > "$I.sig"
erwarte "Sicherung: Signatur ungültig → Abbruch" 1 index_sichern
cp "$T/alt.sig" "$I.sig"
erwarte "Sicherung: signiertes Paar gesichert" 0 index_sichern
printf '{"latest":"1.1.0","releases":[]}\n' > "$I"
erwarte "Sicherung bleibt bei Wiederholung (Index schon neu)" 0 index_sichern
[ "$(jq -r .latest "$OUT/index-vorher/index-stable.json")" = 1.0.12 ] && ok "gesichert ist weiter der alte Index (1.0.12)" || no "Sicherung überschrieben"
jq --arg h "$(jq -r .artifacts.arm64.sha256 "$OUT/pakete/release.json")" --arg h2 "$(jq -r .artifacts.amd64.sha256 "$OUT/pakete/release.json")" \
  --arg h3 "$(jq -r .artifacts.armhf.sha256 "$OUT/pakete/release.json")" \
  -n '{latest:"1.1.0",releases:[{version:"1.1.0",artifacts:{arm64:{sha256:$h},amd64:{sha256:$h2},armhf:{sha256:$h3}}}]}' > "$I"
erwarte "pakete erledigt (Index nennt 1.1.0 mit diesen Prüfsummen)" 0 ist_pakete
jq '.releases[0].artifacts.armhf.sha256 = "x"' "$I" > "$I.neu" && mv "$I.neu" "$I"
erwarte "Index nennt 1.1.0 mit anderer Prüfsumme → Widerspruch" 2 ist_pakete

# --- apt: Arbeitskopie, lokales Abbild erst nach dem Hochladen (P2) -----------------------------------------------
echo "== apt"
mkdir -p "$APT_REPO/dists/stable" "$OUT/deb" "$NETZ/apt.test/dists/stable/main/binary-arm64" "$NETZ/apt.test/dists/stable/main/binary-amd64"
echo alt > "$APT_REPO/dists/stable/InRelease"; cp "$APT_REPO/dists/stable/InRelease" "$NETZ/apt.test/dists/stable/InRelease"
for a in arm64 amd64; do echo "deb $a" > "$OUT/deb/dvhub_1.1.0_$a.deb"; : > "$NETZ/apt.test/dists/stable/main/binary-$a/Packages"; done
erwarte "apt offen (stable ohne 1.1.0)" 1 ist_apt
cat > "$R/packaging/deb/paketquelle.sh" <<'K'
#!/bin/sh
while [ $# -gt 0 ]; do case "$1" in --repo) r=$2; shift 2;; *) shift;; esac; done
echo neu > "$r/dists/stable/InRelease"
K
printf '#!/bin/sh\necho "Upload gescheitert" >&2; exit 1\n' > "$R/packaging/deb/veroeffentlichen.sh"
chmod +x "$R/packaging/deb/"*.sh
erwarte "schritt_apt: Upload scheitert → Abbruch" 1 schritt_apt
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = alt ] && ok "lokales Abbild unverändert nach gescheitertem Upload" || no "lokales Abbild schon verändert"
printf '#!/bin/sh\nwhile [ $# -gt 0 ]; do case "$1" in --repo) r=$2; shift 2;; *) shift;; esac; done\ncp "$r/dists/stable/InRelease" "%s"\n' \
  "$NETZ/apt.test/dists/stable/InRelease" > "$R/packaging/deb/veroeffentlichen.sh"
erwarte "schritt_apt: Wiederholung lädt hoch" 0 schritt_apt
[ "$(cat "$APT_REPO/dists/stable/InRelease")" = neu ] && ok "lokales Abbild = ausgelieferter Stand" || no "lokales Abbild nicht übernommen"
for a in arm64 amd64; do printf 'Package: dvhub\nVersion: 1.1.0\nSHA256: %s\n' "$(sha256 "$OUT/deb/dvhub_1.1.0_$a.deb")" > "$NETZ/apt.test/dists/stable/main/binary-$a/Packages"; done
erwarte "apt erledigt (beide Architekturen, gleiche .deb)" 0 ist_apt
printf 'Package: dvhub\nVersion: 1.1.0\nSHA256: x\n' > "$NETZ/apt.test/dists/stable/main/binary-amd64/Packages"
erwarte "apt nennt 1.1.0 mit anderer Datei → Widerspruch" 2 ist_apt

# --- docker: fertig während eines Abbruchs (P2), Lauf-Suche mit Wiederholung von Hand (P2) -------------------------
echo "== docker"
jq -n --arg s "$REL" '{"linux/amd64":{config:{Labels:{"org.opencontainers.image.revision":$s}}},"linux/arm64":{config:{Labels:{"org.opencontainers.image.revision":$s}}}}' > "$T/hub.json"
erwarte "docker erledigt (Hub :1.1.0 = Release-Commit, beide Architekturen)" 0 ist_docker
jq '."linux/arm64".config.Labels."org.opencontainers.image.revision" = "anders"' "$T/hub.json" > "$T/hub2.json" && mv "$T/hub2.json" "$T/hub.json"
erwarte "Hub :1.1.0 mit anderem Stand → Widerspruch" 2 ist_docker
jq -n --arg s "$REL" '[
  {databaseId:1, headSha:$s, headBranch:"v1.1.0", event:"push", status:"completed", conclusion:"failure", createdAt:"2026-12-20T10:00:00Z"},
  {databaseId:2, headSha:$s, headBranch:"v1.1.0", event:"workflow_dispatch", status:"in_progress", conclusion:"", createdAt:"2026-12-20T11:00:00Z"},
  {databaseId:3, headSha:$s, headBranch:"release/1.1", event:"workflow_dispatch", status:"completed", conclusion:"success", createdAt:"2026-12-20T12:00:00Z"},
  {databaseId:4, headSha:"anders", headBranch:"v1.1.0", event:"push", status:"completed", conclusion:"success", createdAt:"2026-12-20T13:00:00Z"}]' > "$T/runs.json"
[ "$(container_lauf)" = "2 in_progress " ] && ok "Lauf-Suche: jüngster Lauf zum Tag (von Hand wiederholt), nicht der rote Tag-Push" || no "Lauf-Suche: '$(container_lauf)'"
jq 'map(select(.databaseId == 1))' "$T/runs.json" > "$T/r1.json" && mv "$T/r1.json" "$T/runs.json"
erwarte "nur ein roter Lauf → Abbruch mit Hinweis zum Wiederholen" 1 schritt_docker

# --- forgejo -----------------------------------------------------------------------------------------------------
echo "== forgejo"
G -C "$R" fetch -q origin
erwarte "forgejo offen" 1 ist_forgejo
G -C "$R" push -q forgejo origin/main:refs/heads/main refs/tags/v1.1.0
erwarte "forgejo erledigt" 0 ist_forgejo

echo "== $pass OK, $fail ROT"
[ "$fail" = 0 ]
