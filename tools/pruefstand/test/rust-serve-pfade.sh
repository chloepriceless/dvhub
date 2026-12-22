#!/bin/sh
# Test (Runde 7, Koordinator): rust-serve.sh muss LAUT scheitern, wenn Config/Datenpfad im Container nicht lesbar ist.
# Colima teilt nur /Users; ein Pfad unter /private/tmp kam früher still als leeres Verzeichnis an, dvhub lief mit leerer
# Config. Startet keine Container (PRUEFSTAND_NUR_PRUEFEN=1), braucht nur Docker und das Bau-Image.
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
RS="$ROOT/tools/pruefstand/rust-serve.sh"
fail=0
ok() { printf 'ok   %s\n' "$1"; }
bad() { printf 'FEHL %s\n' "$1"; fail=1; }

# 1) Config außerhalb der Colima-Freigabe (/private/tmp): muss scheitern, mit Pfad in der Meldung.
TMPD=$(mktemp -d /private/tmp/rs-pruefstand-test.XXXXXX)
echo '{"httpPort":8080}' > "$TMPD/config.json"
mkdir -p "$TMPD/data" && echo x > "$TMPD/data/marke"
out=$(PRUEFSTAND_NUR_PRUEFEN=1 PRUEFSTAND_MOUNTS="$TMPD" PRUEFSTAND_ENV="DV_DATA_DIR=$TMPD/data" \
  "$RS" start rs-pfadtest 18731 --config "$TMPD/config.json" 2>&1); rc=$?
if [ $rc -ne 0 ] && printf '%s' "$out" | grep -q "im Container nicht lesbar" && printf '%s' "$out" | grep -q "$TMPD/config.json"; then
  ok "Config unter /private/tmp scheitert laut (rc=$rc)"
else
  bad "Config unter /private/tmp: rc=$rc, Ausgabe: $out"
fi
"$RS" stop rs-pfadtest

# 2) Fehlender Pfad (auch auf dem Mac nicht da): scheitert vor jedem Container.
out=$(PRUEFSTAND_NUR_PRUEFEN=1 "$RS" start rs-pfadtest 18731 --config "$ROOT/gibt-es-nicht/config.json" 2>&1); rc=$?
if [ $rc -ne 0 ] && printf '%s' "$out" | grep -q "gibt-es-nicht/config.json"; then ok "fehlende Config scheitert (rc=$rc)"; else bad "fehlende Config: rc=$rc, $out"; fi
"$RS" stop rs-pfadtest

# 3) Rig unter dem Worktree (geteilt): Prüfung besteht, Datenpfad aus PRUEFSTAND_ENV und --config= werden erkannt.
mkdir -p "$ROOT/.cache" # fehlt in einem frischen Worktree
RIG=$(mktemp -d "$ROOT/.cache/rs-pruefstand-rig.XXXXXX")
echo '{"httpPort":8080}' > "$RIG/config.json"; mkdir -p "$RIG/data" && echo x > "$RIG/data/marke"
out=$(PRUEFSTAND_NUR_PRUEFEN=1 PRUEFSTAND_RW="$RIG/data" PRUEFSTAND_MOUNTS="$RIG/config.json" \
  PRUEFSTAND_ENV="TZ=Europe/Berlin DV_DATA_DIR=$RIG/data" "$RS" start rs-pfadtest 18731 --config="$RIG/config.json" 2>&1); rc=$?
if [ $rc -eq 0 ] && printf '%s' "$out" | grep -q "Pfade im Container lesbar"; then ok "Rig unter dem Worktree besteht"; else bad "Rig unter dem Worktree: rc=$rc, $out"; fi

# 4) Datenpfad außerhalb der Freigabe bei sonst gültiger Config: scheitert.
out=$(PRUEFSTAND_NUR_PRUEFEN=1 PRUEFSTAND_MOUNTS="$RIG/config.json:$TMPD/data" PRUEFSTAND_ENV="DV_DATA_DIR=$TMPD/data" \
  "$RS" start rs-pfadtest 18731 --config "$RIG/config.json" 2>&1); rc=$?
if [ $rc -ne 0 ] && printf '%s' "$out" | grep -q "$TMPD/data"; then ok "Datenpfad unter /private/tmp scheitert laut"; else bad "Datenpfad /private/tmp: rc=$rc, $out"; fi
"$RS" stop rs-pfadtest

rm -rf "$TMPD" "$RIG"
[ $fail -eq 0 ] && echo "rust-serve-pfade: alle grün" || { echo "rust-serve-pfade: ROT"; exit 1; }
