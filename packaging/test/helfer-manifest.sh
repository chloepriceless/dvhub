#!/usr/bin/env bash
# helfer-manifest.sh: verify_tree aus packaging/dvhub-release gegen ein kleines Paket mit Datei und Symlink, wie es die
# 1.0.x-Pakete haben (node_modules/.bin). Leere Felder im Manifest (Symlink ohne sha256/size/mode) dürfen das Ziel nicht
# verschieben (Rückweg einer git-Box auf 1.0.12, 18.12.2026). Braucht GNU-Werkzeuge (Bau-Container oder Linux).
set -euo pipefail
H="$(dirname "$0")/../dvhub-release"
MANIFEST=.dvhub-release.json
eval "$(sed -n '/^sha_of()/,/^}/p; /^man_tsv()/,/^}/p; /^verify_tree()/,/^}/p; /^parse_v()/,/^}/p; /^vcmp()/,/^}/p; /^armv6_sperrt()/p; /^idx_art()/p; /^is_legacy()/p; /^legacy_capable()/p; /^legacy_target()/,/^}/p' "$H")"
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
mkdir -p "$d/r/lib/uuid/bin" "$d/r/lib/.bin"; printf 'x\n' > "$d/r/lib/uuid/bin/uuid"; chmod 0755 "$d/r/lib/uuid/bin/uuid"
ln -s ../uuid/bin/uuid "$d/r/lib/.bin/uuid"
sha=$(sha256sum "$d/r/lib/uuid/bin/uuid" | cut -d' ' -f1)
cat > "$d/r/$MANIFEST" <<JSON
{
  "format": 1,
  "name": "dvhub",
  "files": [
    {
      "path": "lib/.bin/uuid",
      "type": "symlink",
      "target": "../uuid/bin/uuid"
    },
    {
      "path": "lib/uuid/bin/uuid",
      "sha256": "$sha",
      "size": 2,
      "mode": "0755"
    }
  ]
}
JSON
VT_ERR=""
verify_tree "$d/r" "$(man_tsv "$d/r/$MANIFEST")" || { echo "verify_tree: $VT_ERR" >&2; exit 1; }
ln -sfn ../uuid/bin/anders "$d/r/lib/.bin/uuid"
if verify_tree "$d/r" "$(man_tsv "$d/r/$MANIFEST")"; then echo "verify_tree nimmt einen falschen Symlink an" >&2; exit 1; fi
# Rückweg auf 1.0.x (legacy_target): nur eine frühere git-Box mit Node, und dann das neueste 1.0.x mit Paket für ARCH.
ARCH=arm64; INSTALL_DIR=$d/opt; mkdir -p "$INSTALL_DIR"
INDEX_TSV=$(printf 'R\t1.1.0\nR\t1.0.12\nR\t1.0.9\nR\t1.0.13\nA\t1.1.0\tarm64\tu\nA\t1.0.12\tarm64\tu\nA\t1.0.9\tarm64\tu\nA\t1.0.13\tamd64\tu\n')
mkdir -p "$d/bin"; printf '#!/bin/sh\n' > "$d/bin/node"; chmod +x "$d/bin/node"
[ -z "$(PATH="$d/bin:$PATH" legacy_target 1.1.0)" ] || { echo "frische 1.1-Box ohne .legacy-git bekommt einen 1.0.x-Rückweg" >&2; exit 1; }
mkdir "$INSTALL_DIR/.legacy-git"
[ "$(PATH="$d/bin:$PATH" legacy_target 1.1.0)" = 1.0.12 ] || { echo "legacy_target: $(PATH="$d/bin:$PATH" legacy_target 1.1.0) statt 1.0.12" >&2; exit 1; }
[ -z "$(PATH="$d/bin:$PATH" legacy_target 1.0.12)" ] || { echo "eine 1.0.x-Box bekommt einen 1.0.x-Rückweg" >&2; exit 1; }
if command -v node >/dev/null 2>&1; then :; else
  [ -z "$(legacy_target 1.1.0)" ] || { echo "Box ohne Node bekommt einen 1.0.x-Rückweg" >&2; exit 1; }
fi
echo "helfer-manifest: OK"
