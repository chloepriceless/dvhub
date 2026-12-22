#!/bin/sh
# tools/parity/bank.sh [node|rust] [bank.mjs-Optionen]
# Ganzer Lauf: Prüfstand hoch (stack.mjs: DB-Kopien, Attrappe, A = Node 84694cce, B = Node oder Rust), Bank mit
# Schreibfolge, Prüfstand runter. Seed (Schema + Vorlage-Datenverzeichnis) wird einmal je PARITY_RUN_DIR angelegt.
#   tools/parity/bank.sh node              Nachweis Node gegen Node (muss grün sein)
#   PARITY_RUST_CMD="/pfad/dvhub serve" tools/parity/bank.sh rust
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
NODE=${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}
B=${1:-node}; [ $# -gt 0 ] && shift
export PARITY_RUN_DIR=${PARITY_RUN_DIR:-${TMPDIR:-/tmp}/dvhub-parity}
[ -d "$PARITY_RUN_DIR/vorlage-data" ] || nice -n 15 "$NODE" "$HERE/stack.mjs" seed
nice -n 15 "$NODE" "$HERE/stack.mjs" up --b "$B" --settle-s "${PARITY_SETTLE_S:-75}" >/dev/null
rc=0
"$HERE/run.sh" http://127.0.0.1:19411 http://127.0.0.1:19421 --schreiben --out "$PARITY_RUN_DIR/bank-$B-$(date +%Y%m%d-%H%M%S)" "$@" || rc=$?
"$NODE" "$HERE/stack.mjs" down
if [ "$B" = rust ]; then "$NODE" "$HERE/schreib-vergleich.mjs" "$PARITY_RUN_DIR" || rc=$?; fi
exit $rc
