#!/bin/sh
# test-in-builder.sh: in-builder.sh entfernt die Wegwerf-Datenbank samt ihrem namenlosen Volume (docker rm -f -v), sonst
# bleibt bei jedem Neuanlegen eines zurück (23.12.2026: 35 Stück, 18 GB). docker ist eine Attrappe, die nur mitschreibt.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=$(mktemp -d) && [ -d "$T" ] || { echo "ROT: kein Arbeitsordner"; exit 1; }; trap 'rm -rf "$T"' EXIT
mkdir -p "$T/bin" "$T/repo/scripts"; cp "$ROOT/scripts/in-builder.sh" "$T/repo/scripts/"
cat > "$T/bin/docker" <<'X'
#!/bin/sh
echo "$*" >> "$DOCKER_LOG"
case "$*" in "inspect -f"*) echo false ;; esac
X
chmod +x "$T/bin/docker"
DOCKER_LOG=$T/log PATH="$T/bin:$PATH" DOCKER_HOST=unix://$T/kein.sock DVHUB_RS_TARGET=host DVHUB_RS_WEGWERF=1 \
  sh "$T/repo/scripts/in-builder.sh" true </dev/null >"$T/aus" 2>&1 || { echo "ROT: Lauf gescheitert: $(tail -n 3 "$T/aus")"; exit 1; }
z=$(grep -E '^rm .*pg-wegwerf-repo$' "$T/log")
case " $z " in
  *" -v "*) echo "ok Wegwerf-Datenbank wird samt Volume entfernt ($z)"; echo "ERGEBNIS test-in-builder.sh: OK" ;;
  *) echo "ROT: Volume bleibt zurück: ${z:-kein rm}"; exit 1 ;;
esac
