#!/bin/sh
# Lösungs-/Plan-Referenzen neu erzeugen (Mac-venv $EOS_VENV, Quelle $EOS_REF_SRC, time-machine
# $EOS_PYDEPS_MAC, frisches HOME je Lauf; siehe parity/p4env.sh). Ausgabe parity/fixtures/solution/.
#   parity/solution/run_reference.sh [--only NAME]
# Teil-Lauf (--only) nur gegen dieselbe Referenz wie die übrigen Fixtures; ein Voll-Lauf markiert den
# Ordner bis zum Erfolg als unvollständig und stempelt danach neu.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/../p4env.sh"
FIX="$HERE/../fixtures/solution"
case $# in
  0) p4_stamp "$FIX" --begin --mac ;;
  2) [ "$1" = --only ] || { echo "Aufruf: $0 [--only NAME]" >&2; exit 2; }; p4_stamp "$FIX" --mac ;;
  *) echo "Aufruf: $0 [--only NAME]" >&2; exit 2 ;;
esac
H=$(mktemp -d)
mkdir -p "$P4_DATA/solution/logs"
cd "$H"
env -u VIRTUAL_ENV HOME="$H" PYTHONPATH="$EOS_REF_SRC:$EOS_PYDEPS_MAC" PYTHONNOUSERSITE=1 PYTHONDONTWRITEBYTECODE=1 \
  SOLUTION_LOG_DIR="$P4_DATA/solution/logs" EOS_BENCH_DIR="${EOS_BENCH_DIR:-$HOME/Projects/eos-bench}" "$EOS_VENV/bin/python" "$HERE/dump_reference.py" "$@"
rm -rf "$H"
[ $# -eq 0 ] && p4_stamp "$FIX" --replace --mac
exit 0
