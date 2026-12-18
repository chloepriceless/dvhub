#!/bin/sh
# Gemeinsame Umgebung der Paritäts-Werkzeuge (P4: Python-Referenz „EOS 0.4.0rc3 + unsere Änderungen“).
#
#   . parity/p4env.sh            # in sh-Skripten: setzt die Variablen unten, legt den Quell-Schnappschuss an
#   parity/p4env.sh --src        # gibt den Pfad der Referenzquelle aus (für die Python-Skripte)
#   parity/p4env.sh --show       # zeigt alle Werte
#   parity/p4env.sh --stamp-mac  # Stempel-Text für Mac-Läufe (request/run_reference.py)
#
# Alles lässt sich per Umgebungsvariable überschreiben:
#   P4_BASE         Datenablage außerhalb des Repos      (~/Projects/eos-bench/native/p4)
#   EOS_REF_REPO    Git-Worktree der Python-Referenz      (~/Projects/eos-rc3-plus-eigene)
#   EOS_REF_COMMIT  Referenz-Commit                       (db8aa0a7, Zweig dvhub/rc3-plus-eigene)
#   EOS_REF_SRC     Referenzquelle (…/src). Standard: schreibgeschützter Schnappschuss des Commits unter
#                   $P4_BASE/ref-src/<commit>/src (git archive). Der Worktree selbst wird nie benutzt,
#                   damit laufende Arbeiten dort (ungespeicherte Änderungen) keine Referenzdaten verfälschen.
#                   Bewusst den lebenden Stand nehmen: EOS_REF_SRC=~/Projects/eos-rc3-plus-eigene/src.
#   EOS_PY_IMG      Python-Image linux/arm64 für die bit-sensiblen Läufe (python:3.13.15-slim, per Digest)
#   EOS_PYDEPS      Abhängigkeiten dazu (rc3-uv.lock + time-machine 3.6.0, aarch64-manylinux)
#   EOS_VENV        Mac-venv für Anfrage/Lösung (rc3-uv.lock), nie eine Arbeitsbereichs-.venv
#   EOS_PYDEPS_MAC  time-machine für die Mac-venv
#   P4_DATA         Ablage der erzeugten Referenzdaten, je Referenz getrennt ($P4_BASE/data/<commit, 8 Zeichen>;
#                   mit frei gesetzter EOS_REF_SRC $P4_BASE/data/custom-<Prüfsumme des Inhalts>, also nach jeder
#                   Änderung der Quelle eine neue Ablage). Jede Ablage trägt REFERENCE.json; p4_stamp bricht ab,
#                   wenn ein Ordner zu einer anderen Referenz gehört oder ein Voll-Lauf dort abbrach (sonst würden
#                   alte Läufe übersprungen und unter dem neuen Stand verglichen).
P4_BASE=${P4_BASE:-$HOME/Projects/eos-bench/native/p4}
EOS_REF_REPO=${EOS_REF_REPO:-$HOME/Projects/eos-rc3-plus-eigene}
EOS_REF_COMMIT=${EOS_REF_COMMIT:-db8aa0a7}
EOS_PY_IMG=${EOS_PY_IMG:-python@sha256:7c61056e61ac89e852de05f3dc6fa51a6dd2181797bceed46aa725dd7cb2cd3b}
EOS_PYDEPS=${EOS_PYDEPS:-$P4_BASE/pydeps-rc3-linux-aarch64}
EOS_VENV=${EOS_VENV:-$HOME/.cache/eos-venv-p4-rc3}
EOS_PYDEPS_MAC=${EOS_PYDEPS_MAC:-$P4_BASE/pydeps-tm-darwin}

# Commit auf 8 Zeichen vereinheitlichen (gleiche Ablage für db8aa0a7 und die volle Prüfsumme).
p4_ref_short() {
  full=$(git -C "$EOS_REF_REPO" rev-parse --verify -q "$EOS_REF_COMMIT^{commit}") \
    || { echo "p4env: Commit $EOS_REF_COMMIT fehlt in $EOS_REF_REPO" >&2; exit 1; }
  printf '%s\n' "$full" | cut -c1-8
}

p4_ref_src() {
  if [ -n "${EOS_REF_SRC:-}" ]; then
    printf '%s\n' "$EOS_REF_SRC"
    return
  fi
  dir="$P4_BASE/ref-src/$P4_REF_ID"
  if [ ! -d "$dir/src" ]; then
    rm -rf "$dir.tmp"
    mkdir -p "$dir.tmp"
    git -C "$EOS_REF_REPO" archive "$EOS_REF_COMMIT" src | tar -x -C "$dir.tmp"
    chmod -R a-w "$dir.tmp/src"
    mv "$dir.tmp" "$dir"
  fi
  printf '%s\n' "$dir/src"
}

# Inhalts-Prüfsumme einer frei gesetzten Quelle: geänderte Dateien → neue Ablage (keine alten Läufe).
p4_src_hash() {
  (cd "$EOS_REF_SRC" && find . -type f ! -name '*.pyc' ! -path '*/__pycache__/*' -print0 | LC_ALL=C sort -z \
    | xargs -0 shasum -a 256 | shasum -a 256 | cut -c1-12)
}

# Inhalt einer Paketablage: Namen der *.dist-info (Paket + Version), sortiert, als Prüfsumme.
p4_dist_hash() {
  for d in "$@"; do
    find "$d" -maxdepth 4 -type d -name '*.dist-info' 2>/dev/null | sed 's#.*/##'
  done | LC_ALL=C sort | shasum -a 256 | cut -c1-16
}

# Text des Stempels. Linux-Läufe (Kern, E2E, Kompat): Image + pydeps; mit --mac (Anfrage, Lösung, NumPy):
# venv + time-machine. ref_commit ist der volle Commit oder bei frei gesetzter Quelle custom:<Prüfsumme>.
# Die Paketstände gehen als Prüfsumme der installierten dist-info ein (ein in place umgebautes venv oder
# pydeps ergibt einen anderen Stempel).
p4_stamp_text() {
  if [ "${1:-}" = --mac ]; then
    printf '{"ref_commit": "%s", "ref_src": "%s", "venv": "%s", "pydeps_mac": "%s", "packages_sha256_16": "%s"}' \
      "$P4_REF_FULL" "$EOS_REF_SRC" "$EOS_VENV" "$EOS_PYDEPS_MAC" "$(p4_dist_hash "$EOS_VENV/lib" "$EOS_PYDEPS_MAC")"
  else
    printf '{"ref_commit": "%s", "ref_src": "%s", "py_image": "%s", "pydeps": "%s", "packages_sha256_16": "%s"}' \
      "$P4_REF_FULL" "$EOS_REF_SRC" "$EOS_PY_IMG" "$EOS_PYDEPS" "$(p4_dist_hash "$EOS_PYDEPS")"
  fi
}

# Datei atomar ersetzen (parallele Läufe lesen nie eine halbe Datei).
p4_write() {
  tmp="$1.tmp.$$"
  printf '%s\n' "$2" > "$tmp" && mv -f "$tmp" "$1"
}

# Herkunft der Referenzdaten in jedem Ausgabe-/Fixture-Ordner (REFERENCE.json).
#   p4_stamp DIR [--mac]            prüfen; schreibt nur, wenn noch keiner da ist; Rückgabe 1, wenn DIR eine
#                                   andere Referenz trägt oder als unvollständig markiert ist (dann neu erzeugen)
#   p4_stamp DIR --begin [--mac]    vor einer vollständigen Neuerzeugung: als unvollständig markieren
#   p4_stamp DIR --replace [--mac]  nach einer erfolgreichen vollständigen Neuerzeugung: neu stempeln
p4_stamp() {
  out=$1
  shift
  mode=check
  kind=""
  for a in "$@"; do
    case "$a" in
      --replace) mode=replace ;;
      --begin) mode=begin ;;
      --mac) kind=--mac ;;
      *) echo "p4_stamp: unbekannt: $a" >&2; return 2 ;;
    esac
  done
  mkdir -p "$out"
  new=$(p4_stamp_text $kind)
  case $mode in
    begin) p4_write "$out/REFERENCE.json" "{\"unvollstaendig\": true, \"ziel\": $new}"; return ;;
    replace) p4_write "$out/REFERENCE.json" "$new"; return ;;
  esac
  if [ ! -e "$out/REFERENCE.json" ]; then
    p4_write "$out/REFERENCE.json" "$new"
    return
  fi
  if [ "$(cat "$out/REFERENCE.json")" != "$new" ]; then
    echo "p4env: $out gehört zu einer anderen Referenz (oder ein Voll-Lauf brach ab):" >&2
    echo "  vorhanden: $(cat "$out/REFERENCE.json")" >&2
    echo "  jetzt:     $new" >&2
    echo "  Andere Ablage (P4_DATA, CORE_OUT, …) oder den Ordner vollständig neu erzeugen." >&2
    return 1
  fi
}

if [ -n "${EOS_REF_SRC:-}" ]; then
  [ -d "$EOS_REF_SRC" ] || { echo "p4env: EOS_REF_SRC fehlt: $EOS_REF_SRC" >&2; exit 1; }
  h=$(p4_src_hash) || exit 1
  P4_REF_ID=custom-$h
  P4_REF_FULL=custom:$h
else
  P4_REF_ID=$(p4_ref_short) || exit 1
  P4_REF_FULL=$(git -C "$EOS_REF_REPO" rev-parse --verify -q "$EOS_REF_COMMIT^{commit}") || exit 1
fi
P4_DATA=${P4_DATA:-$P4_BASE/data/$P4_REF_ID}
EOS_REF_SRC=$(p4_ref_src) || exit 1

case "${1:-}" in
  --src) printf '%s\n' "$EOS_REF_SRC" ;;
  --stamp-mac) p4_stamp_text --mac; printf '\n' ;;
  --show) printf 'P4_BASE=%s\nEOS_REF_REPO=%s\nEOS_REF_COMMIT=%s\nP4_REF_ID=%s\nP4_DATA=%s\nEOS_REF_SRC=%s\nEOS_PY_IMG=%s\nEOS_PYDEPS=%s\nEOS_VENV=%s\nEOS_PYDEPS_MAC=%s\n' \
    "$P4_BASE" "$EOS_REF_REPO" "$EOS_REF_COMMIT" "$P4_REF_ID" "$P4_DATA" "$EOS_REF_SRC" "$EOS_PY_IMG" "$EOS_PYDEPS" "$EOS_VENV" "$EOS_PYDEPS_MAC" ;;
esac
