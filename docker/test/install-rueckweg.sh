#!/bin/bash
# install-rueckweg.sh — docker/install.sh wählt compose.yml und .env-Vorgaben passend zum Image-Tag (ohne Netz, ohne
# Docker: curl und docker sind Attrappen, die nur mitschreiben). Rückweg auf 1.0.x braucht die compose.yml von 1.0.x
# (mit EOS-Container), der Hinweis zum API-Token den Befehl, den das Image kennt (1.0.x: node, 1.1: jq).
#   docker/test/install-rueckweg.sh [installer]   (Vorgabe: docker/install.sh dieses Repos)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
INST=${1:-$ROOT/docker/install.sh}
W=$(mktemp -d "${TMPDIR:-/tmp}/install-rueckweg.XXXXXX"); trap 'rm -rf "$W"' EXIT
mkdir -p "$W/bin" "$W/anlage"
cat > "$W/bin/curl" <<'K'
#!/bin/sh
# Attrappe: merkt die URL, legt eine passende Datei an (-o DATEI).
out=""; url=""
while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift 2;; -*) shift;; *) url=$1; shift;; esac; done
echo "$url" >> "$LOG"
case "$url" in */.env.example) printf 'DB_ADMIN_PASSWORD=\nDVHUB_DB_PASSWORD=\nDVHUB_TAG=\n' ;; *) echo "# $url" ;; esac > "${out:-/dev/stdout}"
K
cat > "$W/bin/docker" <<'K'
#!/bin/sh
case "$*" in
  "compose version --short") echo 2.30.0 ;;
  "compose ps -q dvhub") echo cid ;;
  inspect*) echo healthy ;;
esac
exit 0
K
printf '#!/bin/sh\necho 127.0.0.1\n' > "$W/bin/hostname"; printf '#!/bin/sh\nexit 0\n' > "$W/bin/sleep"
chmod +x "$W/bin/"*
pass=0 fail=0
ok() { echo "OK   $*"; pass=$((pass + 1)); }
no() { echo "ROT  $*"; fail=$((fail + 1)); }
lauf() { # <args...> → Ausgabe in $W/aus, URLs in $W/urls, Rückgabewert in $RC
  : > "$W/urls"
  env -u DVHUB_REPO_RAW PATH="$W/bin:$PATH" LOG="$W/urls" sh "$INST" --dir "$W/anlage" "$@" > "$W/aus" 2>&1; RC=$?
}
compose_von() { grep '/docker/compose.yml$' "$W/urls" | head -1 | sed 's,^https://raw.githubusercontent.com/chloepriceless/dvhub/,,; s,/docker/compose.yml$,,'; }

lauf --tag 1.0.12
[ "$RC" = 0 ] && ok "--tag 1.0.12: Installer fertig" || no "--tag 1.0.12: Installer rc $RC"
[ "$(compose_von)" = v1.0.12 ] && ok "--tag 1.0.12: compose.yml aus v1.0.12" || no "--tag 1.0.12: compose.yml aus $(compose_von)"
grep -q '/v1.0.12/docker/.env.example$' "$W/urls" && ok "--tag 1.0.12: .env-Vorgaben aus v1.0.12" || no "--tag 1.0.12: .env-Vorgaben nicht aus v1.0.12"
grep -q '^DVHUB_TAG=1.0.12$' "$W/anlage/.env" && ok ".env: DVHUB_TAG=1.0.12" || no ".env ohne DVHUB_TAG=1.0.12"
grep -q 'exec dvhub node -p' "$W/aus" && ok "1.0.12: Token-Hinweis mit node" || no "1.0.12: Token-Hinweis $(grep API-Token "$W/aus")"

lauf
[ "$(compose_von)" = v1.0.12 ] && ok "erneut ohne --tag: bleibt bei compose.yml aus v1.0.12" || no "erneut ohne --tag: compose.yml aus $(compose_von)"

lauf --tag latest
[ "$RC" = 0 ] && ok "--tag latest: Installer fertig" || no "--tag latest: Installer rc $RC"
[ "$(compose_von)" = main ] && ok "--tag latest: compose.yml aus main (1.1)" || no "--tag latest: compose.yml aus $(compose_von)"
grep -q 'exec dvhub jq -r .apiToken' "$W/aus" && ok "1.1: Token-Hinweis mit jq" || no "1.1: Token-Hinweis $(grep API-Token "$W/aus")"

lauf --tag 1.0
[ "$RC" != 0 ] && grep -q 'feste Version' "$W/aus" && ok "--tag 1.0 abgelehnt (keine feste Version)" || no "--tag 1.0 nicht abgelehnt"

echo "== $pass OK, $fail ROT"
[ "$fail" = 0 ]
