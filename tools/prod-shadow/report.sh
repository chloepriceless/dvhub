#!/bin/sh
# Tagesbericht Prod-Schatten (nur lesen, nichts an der Anlage): Zählerstände der Netzfilter sichern, dann auswerten.
#   report.sh [START_MS] [END_MS]        Ausgabe: Text auf stdout und out/bericht-<Datum>.txt
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
{ nft list table inet dvhub_rs_shadow 2>/dev/null; nft list table inet dvhub_rs_shadow_svc 2>/dev/null; } > "$D/out/nft.txt" 2>/dev/null
python3 -I "$D/bin/compare.py" "$D/out" "$@" | tee "$D/out/bericht-$(date +%Y%m%d).txt"
