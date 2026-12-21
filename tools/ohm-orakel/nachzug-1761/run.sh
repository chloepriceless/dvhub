#!/bin/bash
# Orakel für EOS #1761 (Reserve als Aufschlag auf die Last), Stand 20.12.2026. Bild eos-1761:48cbfce5 aus Dockerfile.orakel:
#   Kontext = src.tar aus `git -C ~/Projects/Akkudoktor-EOS archive 3f332dda src`, darauf
#   `git diff 463796c2 48cbfce5 -- src` mit `git apply --exclude=src/akkudoktoreos/server/dash/translations/de.json` (de.json gibt
#   es in v0.4.2 nicht; die übrigen Main-Commits zwischen v0.4.2 und 463796c2 sind NICHT im Bild).
# Eingaben: die 24 Repo-Aufnahmen (testdata/ohm-engine, ohm-engine-pv) und `gen_margin_cases.py` (lm-*); danach conv.py.
# run.sh IN OUT [FALL...]  -- Aufnahme im Image ${ORAKEL_BILD:-eos-1761:48cbfce5} (Colima eos-test, ohne Netz)
set -u
export DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock
H=$(cd "$(dirname "$0")" && pwd); IN=$1; OUT=$2; shift 2; N=ohmneu-$$
docker create --init --name "$N" --network none --pull never --cpus 4 --memory 8g --user 0 -w /tmp \
  -e HOME=/tmp/h -e NUMBA_CACHE_DIR=/tmp/numba-cache -e PYTHONDONTWRITEBYTECODE=1 \
  --entrypoint /work/.venv/bin/python ${ORAKEL_BILD:-eos-1761:48cbfce5} /o/capture2.py /o/in /o/out "$@" >/dev/null || exit 9
S=$(mktemp -d "$H/stage.XXXX") && [ -d "$S" ] || { docker rm "$N" >/dev/null; exit 9; }
mkdir -p "$S/o/in" "$S/o/out" && cp "$H/capture2.py" "$S/o/" || { docker rm "$N" >/dev/null; rm -rf "$S"; exit 9; }
ls "$IN"/*.json >/dev/null 2>&1 && cp "$IN"/*.json "$S/o/in/" || { echo "run.sh: keine Eingaben in $IN" >&2; docker rm "$N" >/dev/null; rm -rf "$S"; exit 9; }
docker cp -q "$S/o" "$N:/" || { docker rm "$N" >/dev/null; exit 9; }
docker start -a "$N"; rc=$?
mkdir -p "$OUT" && docker cp -q "$N:/o/out/." "$OUT/" || { echo "run.sh: Ergebnisse nicht abgeholt" >&2; rc=9; }
docker rm "$N" >/dev/null; rm -rf "$S"; exit $rc
