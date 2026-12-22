#!/bin/bash
# Prüfhelfer für die Aufträge des OHMRAKEL-Nachzugs (Orakel: Python Akkudoktor-EOS main d461b80d). Aus dem Wurzelordner des Worktrees:
#   tools/ohm-orakel/nachzug-d461b80d/pruefe.sh MODUS [ARG]
# Umgebung wie üblich: CARGO_BUILD_JOBS=4 DVHUB_RS_TARGET_VOL=rs-target-<worktree>; DVHUB_RS_WEGWERF=0 spart den Wegwerf-Postgres.
#   planung-alt            kein alter Planungsfall (160 von fab6332f) weicht ab (Auflösung `resolve`, ohm_planning_fixtures)
#   planung-neu REGEX      kein neuer Fall, dessen Name auf REGEX passt (egrep, ganzer Name), weicht ab
#   loesung ARG            Suche kalt/warm4 (ohm_nachzug_loesung); ARG = @alt | @neu | a,b (Namensteile)
#   ausgabe ARG            Dienst-Antworten der Fälle ohne Wärme (nachzug_ausgabe_*); ARG = a,b (Namensteile)
#   waerme-ausgabe N       Wärme-Ausgaben über den Dienst und mit Anwesenheit: je Test mindestens N Fälle gleich
#   suche                  Wärmesuche (ohm_thermal_suche, kalt/warm4 aller Wärmefälle)
#   kernel                 Kernebene #1631 A/B/E (ohm_nachzug_kernel)
#   dienst MAXABW          waerme_ueber_den_dienst: höchstens MAXABW abweichende Läufe
#   alt                    planung-alt, loesung @alt, suche, kernel, waerme-ausgabe 61 (nach Auftrag 01 grün zu halten)
#   n1699                  die neuen Fälle des Nachzugs d461b80d (n1699-*): Auflösung, Lösung kalt/warm4, Dienst-Ausgabe
set -u
cd "$(dirname "$0")/../../.." || exit 9
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}
T="timeout 2400 scripts/in-builder.sh cargo test -p dvhub-optimizer"
planung_rot() {
  mkdir -p target; rm -f target/ohm-plan-diff.log
  $T --test ohm_planning_fixtures planung_faelle_gleich > target/ohm-plan-lauf.log 2>&1
  if [ ! -s target/ohm-plan-diff.log ] && ! grep -q "test result: ok" target/ohm-plan-lauf.log; then
    echo "KOMPILIER-/TESTFEHLER"; grep -E "^error|^ *--> |panicked" target/ohm-plan-lauf.log | head -12 >&2; return 0
  fi
  # Zwei Formen: "<fall>.json.gz: N Abweichungen" und "<fall>.json.gz: Python-Fehler = …" (Python lehnte ab, Rust nicht gleich).
  [ -f target/ohm-plan-diff.log ] && sed -n -e 's/^── \([^.]*\)\.json\.gz: [0-9]* Abweichungen.*/\1/p' -e 's/^── \([^.]*\)\.json\.gz: Python-Fehler = .*/\1/p' target/ohm-plan-diff.log
  # Läuft der Test rot, ohne dass ein Fall erkannt wurde, gilt das als Fehler statt als grün.
  if grep -q "test result: FAILED" target/ohm-plan-lauf.log && ! grep -qE "^── [^.]*\.json\.gz: ([0-9]* Abweichungen|Python-Fehler = )" target/ohm-plan-diff.log 2>/dev/null; then
    echo "KOMPILIER-/TESTFEHLER"; grep -E "panicked" target/ohm-plan-lauf.log | head -12 >&2
  fi
}
# Einzelheiten zu roten Fällen (erste Abweichungen je Fall) nach stderr – damit der Arbeiter sieht, WAS abweicht.
details() { while read -r f; do [ -n "$f" ] && grep -A5 "^── $f\.json" target/ohm-plan-diff.log 2>/dev/null; done >&2; }
mit_umgebung() { DVHUB_RS_DOCKER_ARGS="-e OHM_FAELLE=$1" $T "${@:2}" -- --nocapture 2>&1; }
gleich_min() { # TEXT N: alle "gleich=<n>" in TEXT mindestens N
  local n ok=1; [ "$(printf '%s\n' "$1" | grep -c 'OHM-WAERME-AUSGABE-.*gleich=')" -ge 2 ] || return 1
  for n in $(printf '%s\n' "$1" | grep 'OHM-WAERME-AUSGABE-.*gleich=' | sed -n 's/.*gleich=\([0-9]*\).*/\1/p'); do [ "$n" -ge "$2" ] || ok=0; done; [ $ok = 1 ]; }
case ${1:-} in
  planung-alt) alle=$(planung_rot); [ "$alle" = KOMPILIER-/TESTFEHLER ] && { echo "ROT planung-alt: Test läuft nicht (siehe Fehler oben)"; exit 1; }; rot=$(echo "$alle" | grep -vxFf testdata/ohm-nachzug/neue-faelle.txt); [ -z "$rot" ] && echo "GRÜN planung-alt" || { echo "ROT planung-alt:"; echo "$rot"; echo "$rot" | details; exit 1; };;
  planung-neu) alle=$(planung_rot); [ "$alle" = KOMPILIER-/TESTFEHLER ] && { echo "ROT planung-neu: Test läuft nicht (siehe Fehler oben)"; exit 1; }; rot=$(echo "$alle" | grep -xE "$2"); [ -z "$rot" ] && echo "GRÜN planung-neu $2" || { echo "ROT planung-neu:"; echo "$rot"; echo "$rot" | details; exit 1; };;
  loesung) mit_umgebung "$2" --test ohm_nachzug_loesung | tail -25; [ "${PIPESTATUS[0]}" = 0 ];;
  ausgabe) out=$(mit_umgebung "$2" --test ohm_planning_fixtures nachzug_ausgabe); echo "$out" | grep -E "AUSGABE-DIFF|OHM-NACHZUG-AUSGABE|test result"; echo "$out" | grep -q "test result: ok. 1 passed";;
  waerme-ausgabe) out=$($T --test ohm_planning_fixtures waerme_ausgabe -- --nocapture 2>&1); echo "$out" | grep -E "AUSGABE-DIFF|OHM-WAERME-AUSGABE" | head -20; gleich_min "$out" "$2";;
  suche) $T --test ohm_thermal_suche 2>&1 | grep -E "^test |test result|OHM-|DIFF" | head -20; [ "${PIPESTATUS[0]}" = 0 ];;
  kernel) $T --test ohm_nachzug_kernel -- --nocapture 2>&1 | grep -E "KERNEL|test result" ; [ "${PIPESTATUS[0]}" = 0 ];;
  dienst) out=$($T --test ohm_planning_fixtures waerme_ueber_den_dienst -- --nocapture 2>&1); echo "$out" | grep -E "OHM-WAERME-DIENST abgelehnt"; n=$(echo "$out" | sed -n 's/^OHM-WAERME-DIENST abgelehnt_mit_anbieter=[0-9]* gleich=[0-9]* gelaufen=[0-9]* abweichend=\([0-9]*\).*/\1/p' | head -1); [ -n "$n" ] && [ "$n" -le "$2" ];;
  n1699) "$0" planung-neu 'n1699-.*' && "$0" loesung n1699 && "$0" ausgabe n1699;;
  alt) "$0" planung-alt && "$0" loesung @alt && "$0" suche && "$0" kernel && "$0" waerme-ausgabe 61;;
  *) sed -n 2,15p "$0"; exit 9;;
esac
