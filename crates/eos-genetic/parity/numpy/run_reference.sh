#!/bin/sh
# NumPy-/Endwert-Referenzen neu erzeugen (Mac-venv $EOS_VENV, Referenzquelle $EOS_REF_SRC, siehe p4env.sh).
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/../p4env.sh"
p4_stamp "$HERE/../fixtures/numpy" --begin --mac
H=$(mktemp -d)
cd "$H"
HOME="$H" PYTHONPATH="$EOS_REF_SRC" PYTHONDONTWRITEBYTECODE=1 "$EOS_VENV/bin/python" -I "$HERE/dump_reference.py"
rm -rf "$H"
p4_stamp "$HERE/../fixtures/numpy" --replace --mac
