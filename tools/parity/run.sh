#!/bin/sh
# tools/parity/run.sh <node-url> <rust-url> [weitere bank.mjs-Optionen]
# Vergleicht zwei laufende Instanzen (nur 127.0.0.1/localhost). Bericht unter $PARITY_RUN_DIR/bank-<zeit>/bericht.md.
# Beispiel: tools/parity/run.sh http://127.0.0.1:19411 http://127.0.0.1:19421 --schreiben
# Exit 0 = grün, 1 = Abweichung, 2 = Bank konnte nicht laufen.
set -eu
[ $# -ge 2 ] || { echo "usage: $0 <node-url> <rust-url> [--schreiben] [--nur REGEX] [--out DIR]" >&2; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
NODE=${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}
A=$1; B=$2; shift 2
exec "$NODE" "$HERE/bank.mjs" --a "$A" --b "$B" "$@"
