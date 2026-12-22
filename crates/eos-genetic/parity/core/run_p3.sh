#!/bin/sh
# P3: Rust im Release-Profil (festes Rechenprofil) gegen die Python-Referenz, Kosten je Plan.
# Seit #1518 ist das Release-Profil auch das Profil der Referenz: P3 erwartet gleiche Kosten.
#   parity/core/run_p3.sh  → $P3_OUT/p3-rust.jsonl, Auswertung über p3_report.py
# Referenzen vorher: CORE_OUT=$P4_DATA/p3 parity/core/run_p2_batch.sh parity/core/p3-jobs.txt 6
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
CRATE=$(cd "$HERE/../.." && pwd)
. "$HERE/../p4env.sh"
P3=${P3_OUT:-$P4_DATA/p3}
[ -s "$P3/REFERENCE.json" ] && echo "Referenz: $(cat "$P3/REFERENCE.json")" >&2
DIRS=$(cd "$P3" && for d in */; do [ -s "$d/result.json" ] && printf ' /p3/%s' "${d%/}"; done)
EOS_EXTRA_MOUNTS="-v $P3:/p3:ro" "$CRATE/build-in-docker.sh" sh -c \
  "set -e; cargo build --release --bin eos-genetic-parity -q; for d in $DIRS; do EOS_GENETIC_THREADS=1 ./target/release/eos-genetic-parity run \$d; done" > "$P3/p3-rust.jsonl"
# Jede Referenz muss eine Rust-Zeile haben (sonst fehlt ein Fall still).
[ "$(wc -l < "$P3/p3-rust.jsonl")" -eq "$(echo $DIRS | wc -w)" ] || { echo "P3: Rust-Ergebnisse unvollständig" >&2; exit 1; }
python3 "$HERE/p3_report.py" "$P3"
