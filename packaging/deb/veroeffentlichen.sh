#!/usr/bin/env bash
# veroeffentlichen.sh — lädt eine fertige Paketquelle (paketquelle.sh) auf apt.dvhub.de. Nur mit Christins Freigabe.
#   packaging/deb/veroeffentlichen.sh --repo DIR --keyring dvhub-archive-keyring.gpg [--ziel root@HOST]
# Der neue Stand entsteht neben dem alten (gleiche Dateien als Hardlink) und wird in einem Schritt umgeschaltet. Die
# letzten drei Stände bleiben liegen; zurück: auf dem Server den Link /root/dvhub-apt/www/aktuell umsetzen.
set -euo pipefail
REPO="" KEYRING="" ZIEL=${DVHUB_APT_ZIEL:-}
while [ $# -gt 0 ]; do case "$1" in --repo) REPO=$2; shift 2;; --keyring) KEYRING=$2; shift 2;; --ziel) ZIEL=$2; shift 2;;
  *) sed -n 2,5p "$0" >&2; exit 2;; esac; done
[ -n "$ZIEL" ] && [ -f "$KEYRING" ] && [ -d "$REPO/dists" ] || { echo "veroeffentlichen: --repo, --keyring und --ziel nötig" >&2; exit 2; }
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
# Nichts hochladen, was nicht mit dem erwarteten Schlüssel signiert ist oder dessen Pakete nicht zur Liste passen.
for d in "$REPO"/dists/*/; do
  gpgv --keyring "$KEYRING" "$d/InRelease" 2>/dev/null || { echo "veroeffentlichen: Signatur von $d stimmt nicht" >&2; exit 1; }
  # Jede ausgelieferte Liste muss zur signierten Fassung passen (auch Packages.gz), sonst scheitert apt beim Kunden.
  gpgv --keyring "$KEYRING" --output - "$d/InRelease" 2>/dev/null | awk '/^SHA256:/{s=1;next} /^[^ ]/{s=0} s{print $1" "$3}' > "$T/soll"
  [ -s "$T/soll" ] || { echo "veroeffentlichen: keine Prüfsummen in $d/InRelease" >&2; exit 1; }
  while read -r h f; do
    [ -f "$d/$f" ] && [ "$(shasum -a 256 "$d/$f" | cut -d' ' -f1)" = "$h" ] || { echo "veroeffentlichen: $d$f passt nicht zur Signatur" >&2; exit 1; }
  done < "$T/soll"
  while read -r f; do awk -v f="$f" '$2==f{ok=1} END{exit !ok}' "$T/soll" || { echo "veroeffentlichen: $d$f ist nicht signiert" >&2; exit 1; }
  done < <(cd "$d" && find . -type f ! -name InRelease ! -name Release ! -name Release.gpg ! -name .DS_Store | sed 's,^\./,,')
  [ ! -f "$d/Release.gpg" ] || gpgv --keyring "$KEYRING" "$d/Release.gpg" "$d/Release" 2>/dev/null || { echo "veroeffentlichen: $d/Release stimmt nicht" >&2; exit 1; }
  for p in "$d"main/binary-*/Packages; do
    awk '/^Filename: /{f=$2} /^SHA256: /{print $2"  "f}' "$p" | (cd "$REPO" && while read -r h f; do
      [ "$(shasum -a 256 "$f" | cut -d' ' -f1)" = "$h" ] || { echo "veroeffentlichen: $f passt nicht zur Liste" >&2; exit 1; }; done)
  done
done
cmp -s "$KEYRING" "$REPO/dvhub-archive-keyring.gpg" || { echo "veroeffentlichen: anderer Schlüssel in $REPO" >&2; exit 1; }
N=r-$(date -u +%Y%m%d%H%M%S); W=/root/dvhub-apt/www
ssh -o BatchMode=yes "$ZIEL" "set -e; cd $W; if [ -e aktuell ]; then cp -al \"\$(readlink aktuell)\" $N; else mkdir $N; fi"
rsync -rt --exclude=.DS_Store --chmod=Du=rwx,Dgo=rx,Fu=rw,Fgo=r "$REPO/" "$ZIEL:$W/$N/"
ssh -o BatchMode=yes "$ZIEL" "set -e; cd $W; ln -sfn $N aktuell.neu; mv -T aktuell.neu aktuell; ls -1d r-* | head -n -3 | xargs -r rm -rf --; readlink aktuell"
